use crate::{
    core::config::Config,
    domain::{
        models::{
            driver::*,
            run_record::ModelCall,
            usage::{Pending, Usage},
        },
        services::balancer::{Permit, Scheduler},
    },
};
use chrono::Utc;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Instant;
use tokio::sync::{mpsc, watch};
#[derive(Deserialize)]
struct Running {
    name: String,
    context_length: Option<u64>,
}
#[derive(Deserialize)]
struct RunningModels {
    models: Vec<Running>,
}
#[derive(Default, Deserialize)]
struct Message {
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_calls: Vec<ProviderToolCall>,
}
#[derive(Deserialize)]
struct ProviderToolCall {
    function: ProviderFunction,
}
#[derive(Deserialize)]
struct ProviderFunction {
    name: String,
    arguments: Value,
}
#[derive(Default, Deserialize)]
struct Frame {
    message: Option<Message>,
    /// Text of a raw `/api/generate` frame (continuations).
    response: Option<String>,
    #[serde(default)]
    done: bool,
    error: Option<String>,
    prompt_eval_count: Option<u64>,
    eval_count: Option<u64>,
    eval_duration: Option<u64>,
    logprobs: Option<Value>,
}
#[derive(Clone)]
pub struct Ollama {
    client: reqwest::Client,
    config: Config,
    queue: Scheduler,
    prism_supervisor: Option<std::sync::Arc<super::prism_supervisor::PrismSupervisor>>,
}
struct Collected {
    text: String,
    prompt: Option<u64>,
    tokens: Option<u64>,
    eval_ns: Option<u64>,
    first_ms: Option<u64>,
    sent: bool,
    inspection: crate::domain::models::inspection::InspectionCapture,
    inspection_limit: usize,
    probabilities: bool,
    option_rejected: bool,
    tool_request: Option<crate::domain::models::tools::ToolRequest>,
    recoverable_tool_error: bool,
}
impl Ollama {
    pub fn new(config: Config, queue: Scheduler) -> Self {
        Self {
            client: reqwest::Client::builder()
                .use_rustls_tls()
                .connect_timeout(config.ollama_connect_timeout)
                .build()
                .expect("Ollama client"),
            config,
            queue,
            prism_supervisor: None,
        }
    }
    pub fn with_prism_supervisor(
        mut self,
        supervisor: std::sync::Arc<super::prism_supervisor::PrismSupervisor>,
    ) -> Self {
        self.prism_supervisor = Some(supervisor);
        self
    }
    async fn post(&self, path: &str, body: &Value) -> Result<reqwest::Response, DriverError> {
        self.post_to(&self.config.ollama_url, path, body).await
    }
    async fn post_to(
        &self,
        base: &str,
        path: &str,
        body: &Value,
    ) -> Result<reqwest::Response, DriverError> {
        let response = self
            .client
            .post(format!("{}{path}", base.trim_end_matches('/')))
            .json(body)
            .send()
            .await
            .map_err(|_| DriverError::Ollama)?;
        if !response.status().is_success() {
            return Err(DriverError::Ollama);
        }
        Ok(response)
    }
    async fn running_models(&self) -> Result<RunningModels, DriverError> {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let response = self
                .client
                .get(format!(
                    "{}/api/ps",
                    self.config.ollama_url.trim_end_matches('/')
                ))
                .send()
                .await
                .map_err(|_| DriverError::Ollama)?;
            if !response.status().is_success() {
                return Err(DriverError::Ollama);
            }
            let bytes = response.bytes().await.map_err(|_| DriverError::Ollama)?;
            if bytes.len() > 64 * 1024 {
                return Err(DriverError::Ollama);
            }
            serde_json::from_slice(&bytes).map_err(|_| DriverError::Ollama)
        })
        .await
        .map_err(|_| DriverError::Ollama)?
    }
    async fn prepare(
        &self,
        _permit: &Permit,
        model: &str,
        context_tokens: u32,
        events: &mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<u64, DriverError> {
        if let Some(supervisor) = &self.prism_supervisor {
            supervisor.stop().await?;
        }
        let response = self
            .client
            .get(format!(
                "{}/api/ps",
                self.config.ollama_url.trim_end_matches('/')
            ))
            .send()
            .await
            .map_err(|_| DriverError::Ollama)?;
        if !response.status().is_success() {
            return Err(DriverError::Ollama);
        }
        let loaded: RunningModels = response.json().await.map_err(|_| DriverError::Ollama)?;
        if loaded.models.len() == 1
            && loaded.models[0].name == model
            && loaded.models[0].context_length == Some(u64::from(context_tokens))
        {
            let _ = events.send(DriverEvent::ModelReady {
                model: model.into(),
                load_ms: 0,
            });
            return Ok(0);
        }
        let start = Instant::now();
        let _ = events.send(DriverEvent::ModelLoading {
            model: model.into(),
        });
        for previous in loaded.models {
            self.post(
                "/api/generate",
                &json!({"model":previous.name,"keep_alive":0,"stream":false}),
            )
            .await?;
        }
        let response=self.post("/api/generate",&json!({"model":model,"keep_alive":self.config.ollama_keep_alive,"stream":false,"options":{"num_ctx":context_tokens}})).await?;
        let value: Value = response.json().await.map_err(|_| DriverError::Ollama)?;
        if value.get("error").is_some_and(|v| !v.is_null()) {
            return Err(DriverError::Ollama);
        }
        let load_ms = start.elapsed().as_millis() as u64;
        let _ = events.send(DriverEvent::ModelReady {
            model: model.into(),
            load_ms,
        });
        Ok(load_ms)
    }
    pub async fn release_models_for_local_job(&self, _permit: &Permit) -> Result<(), DriverError> {
        if let Some(supervisor) = &self.prism_supervisor {
            supervisor.stop().await?;
        }
        self.unload_models(None).await
    }
    /// Unload local Ollama models while preserving a same-profile Prism server.
    pub async fn release_models_for_prism_transition(
        &self,
        _permit: &Permit,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), DriverError> {
        self.unload_models(Some(cancel)).await
    }
    async fn unload_models(
        &self,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<(), DriverError> {
        const SETTLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
        let deadline = tokio::time::Instant::now() + SETTLE_LIMIT;
        let mut cancellation_requested = cancel.as_ref().is_some_and(|receiver| *receiver.borrow());
        if cancellation_requested {
            return Err(DriverError::Cancelled);
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let models = tokio::time::timeout(left, self.running_models())
            .await
            .map_err(|_| DriverError::Ollama)??;
        cancellation_requested |= cancel.as_ref().is_some_and(|receiver| *receiver.borrow());
        for model in models.models {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(DriverError::Ollama);
            }
            tokio::time::timeout(
                left,
                self.post(
                    "/api/generate",
                    &json!({"model":model.name,"keep_alive":0,"stream":false}),
                ),
            )
            .await
            .map_err(|_| DriverError::Ollama)??;
        }
        loop {
            cancellation_requested |= cancel.as_ref().is_some_and(|receiver| *receiver.borrow());
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(DriverError::Ollama);
            }
            let remaining = tokio::time::timeout(left, self.running_models())
                .await
                .map_err(|_| DriverError::Ollama)??;
            cancellation_requested |= cancel.as_ref().is_some_and(|receiver| *receiver.borrow());
            if remaining.models.is_empty() {
                return if cancellation_requested {
                    Err(DriverError::Cancelled)
                } else {
                    Ok(())
                };
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(DriverError::Ollama);
            }
            tokio::time::sleep(POLL_INTERVAL.min(left)).await;
        }
    }
    fn frame(
        &self,
        line: &[u8],
        collected: &mut Collected,
        role: &str,
        events: &mpsc::UnboundedSender<DriverEvent>,
        start: Instant,
        allow_tools: bool,
    ) -> Result<bool, DriverError> {
        let frame: Frame = serde_json::from_slice(line).map_err(|_| DriverError::Ollama)?;
        if role == "answer" {
            collected
                .inspection
                .push(frame.logprobs.as_ref(), collected.inspection_limit);
        }
        if let Some(error) = frame.error {
            collected.option_rejected =
                collected.text.is_empty() && probability_option_error(&error);
            return Err(DriverError::Ollama);
        }
        if let Some(prompt) = frame.prompt_eval_count {
            collected.prompt = Some(prompt);
        }
        if let Some(tokens) = frame.eval_count {
            collected.tokens = Some(tokens);
        }
        if let Some(eval_ns) = frame.eval_duration {
            collected.eval_ns = Some(eval_ns);
        }
        let content = if let Some(message) = frame.message {
            if !message.tool_calls.is_empty() {
                if !allow_tools || collected.tool_request.is_some() {
                    return Err(DriverError::InvalidInput);
                }
                let count = message.tool_calls.len();
                if count > 1 {
                    tracing::warn!(
                        tool_calls = count,
                        "ollama emitted multiple tool calls; selecting the first valid call"
                    );
                }
                let mut selected = None;
                let mut first_validation_error = None;
                for call in message.tool_calls {
                    let name = call.function.name;
                    match crate::domain::models::tools::ToolRequest::from_provider_value_detailed(
                        &name,
                        call.function.arguments,
                    ) {
                        Ok(req) => {
                            selected = Some(req);
                            break;
                        }
                        Err(val_err) => {
                            tracing::warn!(
                                tool_name = %name,
                                issue = %val_err.issue,
                                "ignoring invalid tool call from ollama"
                            );
                            if first_validation_error.is_none() {
                                first_validation_error = Some(val_err);
                            }
                        }
                    }
                }
                if let Some(req) = selected {
                    collected.tool_request = Some(req);
                } else {
                    if let Some(val_err) = first_validation_error {
                        let _ = events.send(DriverEvent::ToolValidationError(val_err));
                    }
                    collected.recoverable_tool_error = true;
                }
            }
            Some(message.content)
        } else {
            frame.response
        };
        if let Some(content) = content
            && !content.is_empty()
        {
            if collected.first_ms.is_none() {
                collected.first_ms = Some(start.elapsed().as_millis() as u64);
            }
            collected.text.push_str(&content);
            let _ = events.send(DriverEvent::Token {
                role: role.into(),
                text: content,
            });
        }
        Ok(frame.done)
    }
    async fn generate(
        &self,
        base: &str,
        model: &str,
        input: &CallInput,
        events: &mpsc::UnboundedSender<DriverEvent>,
        collected: &mut Collected,
        start: Instant,
    ) -> Result<(), DriverError> {
        let result = self
            .generate_attempt(base, model, input, events, collected, start)
            .await;
        if result.is_err()
            && collected.option_rejected
            && collected.text.is_empty()
            && collected.probabilities
            && input.role == "answer"
        {
            collected.probabilities = false;
            self.generate_attempt(base, model, input, events, collected, start)
                .await
        } else {
            result
        }
    }
    async fn generate_attempt(
        &self,
        base: &str,
        model: &str,
        input: &CallInput,
        events: &mpsc::UnboundedSender<DriverEvent>,
        collected: &mut Collected,
        start: Instant,
    ) -> Result<(), DriverError> {
        collected.sent = true;
        let options = json!({"num_ctx":input.context_tokens,"temperature":input.temperature,"num_predict":input.max_tokens});
        // A continuation (cortex_api#125) must extend the saved prefix. Chat
        // templates close the assistant turn, so a raw ChatML prompt is used.
        let (path, mut body) = match &input.prefix {
            Some(prefix) => (
                "/api/generate",
                json!({"model":model,"prompt":chatml(&input.system,&input.conversation_history,&input.prompt,prefix),"raw":true,"stream":true,"keep_alive":self.config.ollama_keep_alive,"options":options}),
            ),
            None => {
                let mut messages = vec![];
                if !input.system.is_empty() {
                    messages.push(json!({"role":"system","content":input.system}));
                }
                for exchange in &input.conversation_history {
                    messages.push(json!({"role":"user","content":exchange.input}));
                    messages.push(json!({"role":"assistant","content":exchange.output}));
                }
                messages.push(json!({"role":"user","content":input.prompt,"images":input.images}));
                for exchange in &input.tool_history {
                    messages.push(json!({"role":"assistant","content":"","tool_calls":[{"function":{"name":exchange.request.name.as_str(),"arguments":exchange.request.arguments}}]}));
                    messages.push(json!({"role":"tool","tool_name":exchange.request.name.as_str(),"content":exchange.output}));
                }
                (
                    "/api/chat",
                    json!({"model":model,"messages":messages,"stream":true,"keep_alive":self.config.ollama_keep_alive,"options":options}),
                )
            }
        };
        if input.allow_tools
            && matches!(input.role.as_str(), "answer" | "tool_verify")
            && input.prefix.is_none()
        {
            // Tool-call argument objects are provider-complete, never streamed fragments.
            body["stream"] = json!(false);
            let mut schema_opts = input.tool_schema_options;
            schema_opts.decisions = input.allow_decisions;
            body["tools"] = crate::domain::models::tools::provider_definitions_with_options(schema_opts);
            body["parallel_tool_calls"] = json!(false);
            collected.probabilities = false;
        }
        if input.role == "answer" && collected.probabilities {
            body["logprobs"] = json!(true);
            body["top_logprobs"] = json!(crate::domain::models::inspection::ALTERNATIVES);
        }
        let url = format!("{}{path}", base.trim_end_matches('/'));
        let response = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|_| DriverError::Ollama)?;
        let response = if !response.status().is_success() {
            let status = response.status();
            let error = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(Value::as_str)
                        .map(str::to_lowercase)
                })
                .unwrap_or_default();
            if input.role == "answer"
                && matches!(status.as_u16(), 400 | 422 | 500 | 501)
                && error.contains("logprob")
                && [
                    "unsupported",
                    "not supported",
                    "unknown",
                    "invalid",
                    "not implemented",
                ]
                .iter()
                .any(|w| error.contains(w))
            {
                body.as_object_mut().unwrap().remove("logprobs");
                body.as_object_mut().unwrap().remove("top_logprobs");
                collected.probabilities = false;
                self.post_to(base, path, &body).await?
            } else {
                return Err(DriverError::Ollama);
            }
        } else {
            response
        };
        let mut stream = response.bytes_stream();
        let mut buffer = vec![];
        while let Some(chunk) = stream.next().await {
            buffer.extend_from_slice(&chunk.map_err(|_| DriverError::Ollama)?);
            if buffer.len() > self.config.ollama_max_frame_bytes {
                return Err(DriverError::Ollama);
            }
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<_> = buffer.drain(..=end).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                if self.frame(
                    &line,
                    collected,
                    &input.role,
                    events,
                    start,
                    input.allow_tools,
                )? {
                    return Ok(());
                }
            }
        }
        if !buffer.iter().all(u8::is_ascii_whitespace)
            && self.frame(
                &buffer,
                collected,
                &input.role,
                events,
                start,
                input.allow_tools,
            )?
        {
            return Ok(());
        }
        Err(DriverError::Ollama)
    }
}
/// ChatML prompt that ends inside the assistant turn, so the model continues
/// `prefix`. The configured Qwen text and vision models use ChatML.
fn chatml(
    system: &str,
    conversation_history: &[crate::domain::models::context::Exchange],
    prompt: &str,
    prefix: &str,
) -> String {
    let mut text = String::new();
    if !system.is_empty() {
        text.push_str(&format!("<|im_start|>system\n{system}<|im_end|>\n"));
    }
    for exchange in conversation_history {
        text.push_str(&format!(
            "<|im_start|>user\n{}<|im_end|>\n<|im_start|>assistant\n{}<|im_end|>\n",
            exchange.input, exchange.output
        ));
    }
    text.push_str(&format!(
        "<|im_start|>user\n{prompt}<|im_end|>\n<|im_start|>assistant\n{prefix}"
    ));
    text
}
fn probability_option_error(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("logprob")
        && [
            "unsupported",
            "not supported",
            "unknown",
            "invalid",
            "not implemented",
        ]
        .iter()
        .any(|w| error.contains(w))
}
async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow() {
            return;
        }
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
impl ModelDriver for Ollama {
    fn call<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        mut cancel: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            if !input.temperature.is_finite()
                || input.temperature < 0.0
                || input.max_tokens == 0
                || u64::from(input.max_tokens) > self.config.model_context_tokens
                || (!output.is_vision() && !input.images.is_empty())
                || (input.allow_tools && !matches!(input.role.as_str(), "answer" | "tool_verify"))
            {
                return Err(DriverError::InvalidInput);
            }
            let _ = events.send(DriverEvent::Waiting);
            // Remote vision is another Ollama URL; it does not use the MSI queue (7.10.5).
            let remote = match (&self.config.vision_location, output.is_vision()) {
                (crate::core::config::JobLocation::Remote(url), true) => Some(url.clone()),
                _ => None,
            };
            let permit = if remote.is_none() {
                Some(
                    tokio::select! {biased;_=cancelled(&mut cancel)=>return Err(DriverError::Cancelled),permit=self.queue.acquire(output.actor.clone(),output.output_id)=>permit.map_err(DriverError::Queue)?},
                )
            } else {
                None
            };
            let base = remote.unwrap_or_else(|| self.config.ollama_url.clone());
            let started_at = Utc::now();
            let start = Instant::now();
            let model = output.name(&self.config);
            let mut load_ms = 0;
            let mut collected = Collected {
                text: String::new(),
                prompt: None,
                tokens: None,
                eval_ns: None,
                first_ms: None,
                sent: false,
                inspection: Default::default(),
                inspection_limit: input.max_tokens as usize,
                probabilities: true,
                option_rejected: false,
                tool_request: None,
                recoverable_tool_error: false,
            };
            let mut result = tokio::select! {biased;_=cancelled(&mut cancel)=>Err(DriverError::Cancelled),result=async{if let Some(permit)=&permit{load_ms=self.prepare(permit,model,input.context_tokens,&events).await?;}self.generate(&base,model,&input,&events,&mut collected,start).await}=>result};
            if result.is_ok()
                && collected.tool_request.is_none()
                && !collected.recoverable_tool_error
                && let Some((xml_name, xml_args, cleaned)) =
                    crate::domain::models::tools::extract_xml_tool_call(&collected.text)
            {
                collected.text = cleaned;
                if !input.allow_tools {
                    result = Err(DriverError::InvalidInput);
                } else {
                    match crate::domain::models::tools::ToolRequest::from_provider_detailed(
                        &xml_name, &xml_args,
                    ) {
                        Ok(req) => collected.tool_request = Some(req),
                        Err(val_err) => {
                            let _ = events.send(DriverEvent::ToolValidationError(val_err));
                            collected.recoverable_tool_error = true;
                        }
                    }
                }
            }
            if result.is_ok() && collected.recoverable_tool_error && collected.tool_request.is_none() {
                result = Err(DriverError::InvalidInput);
            }
            let finished_at = Utc::now();
            let input_tokens = collected.prompt.unwrap_or_else(|| {
                if collected.sent {
                    let history_tokens: u64 = input
                        .conversation_history
                        .iter()
                        .map(|ex| {
                            self.config.estimate_tokens(&ex.input)
                                + self.config.estimate_tokens(&ex.output)
                        })
                        .sum();
                    self.config.estimate_tokens(&input.system)
                        + history_tokens
                        + self.config.estimate_tokens(&input.prompt)
                        + self.config.chat_template_token_reserve
                } else {
                    0
                }
            });
            let usage_measured = collected.prompt.is_some() && collected.tokens.is_some();
            let output_tokens = collected
                .tokens
                .unwrap_or_else(|| self.config.estimate_tokens(&collected.text));
            let images = if collected.sent {
                input.images.len() as u32
            } else {
                0
            };
            let usage = ModelCall {
                provider_cost_nanodollars: None,
                images: Some(images),
                audio: None,
                role: input.role.clone(),
                model: model.into(),
                input_tokens,
                output_tokens,
                time_to_first_token_ms: collected.first_ms,
                total_ms: start.elapsed().as_millis() as u64,
                started_at,
                finished_at,
            };
            let used = Usage {
                input: input_tokens,
                output: output_tokens,
                images: u64::from(images),
                audio: 0,
            };
            let _ = match permit {
                Some(permit) => permit.finish(used, finished_at).await,
                None => {
                    self.queue
                        .record_remote(output.actor.clone(), output.output_id, used, finished_at)
                        .await
                }
            };
            let tokens_per_second = collected
                .eval_ns
                .filter(|ns| *ns > 0)
                .map(|ns| output_tokens as f64 * 1_000_000_000.0 / ns as f64);
            let inspection = (input.role == "answer").then(|| {
                collected
                    .inspection
                    .finish(model, &collected.text, collected.probabilities)
            });
            Ok(CallOutcome {
                inspection,
                text: collected.text,
                usage,
                error: result.err(),
                load_ms,
                tokens_per_second,
                tool_request: collected.tool_request,
                usage_measured,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::{
        identity::Caller,
        model_profile::ModelProfile,
        tools::ToolName,
        usage::{CallUsage, LedgerUnavailable, Share, WaitingCall},
    };
    use chrono::DateTime;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct EmptyLedger;
    impl crate::domain::models::usage::UsageLedger for EmptyLedger {
        fn share<'a>(
            &'a self,
            _: &'a str,
            _: DateTime<Utc>,
        ) -> Pending<'a, Result<Share, LedgerUnavailable>> {
            Box::pin(async {
                Ok(Share {
                    usage: Usage::default(),
                    weight: 1.0,
                    loyalty: None,
                })
            })
        }
        fn record<'a>(&'a self, _: CallUsage) -> Pending<'a, Result<(), LedgerUnavailable>> {
            Box::pin(async { Ok(()) })
        }
        fn waiting<'a>(
            &'a self,
            _: Vec<WaitingCall>,
        ) -> Pending<'a, Result<(), LedgerUnavailable>> {
            Box::pin(async { Ok(()) })
        }
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end;
        loop {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF before headers");
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let headers = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
        let content_length = headers
            .lines()
            .find_map(|line| {
                line.strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_length {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF before body");
            raw.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    #[tokio::test]
    async fn selects_first_valid_tool_call_and_preserves_usage_when_ollama_returns_multiple() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let (status, body) = if index == 0 {
                    (
                        "200 OK",
                        json!({"models": [{"name": "hf.co/ThalisAI/Qwen3-VL-8B-Instruct-heretic:Q8_0", "context_length": 8192}]}),
                    )
                } else {
                    let body_start = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(req.len());
                    let parsed: Value = serde_json::from_str(&req[body_start..]).unwrap();
                    assert_eq!(parsed["parallel_tool_calls"], false);
                    assert_eq!(parsed["stream"], false);
                    (
                        "200 OK",
                        json!({
                            "model": "hf.co/ThalisAI/Qwen3-VL-8B-Instruct-heretic:Q8_0",
                            "done": true,
                            "prompt_eval_count": 42,
                            "eval_count": 19,
                            "eval_duration": 1000000000u64,
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [
                                    {
                                        "function": {
                                            "name": "run_command",
                                            "arguments": {"cwd": "/Users/admin", "argv": ["find", "/tmp", "-size", "+100M"]}
                                        }
                                    },
                                    {
                                        "function": {
                                            "name": "run_command",
                                            "arguments": {"cwd": "/Users/admin", "argv": ["find", "/Users/admin/.cache", "-size", "+100M"]}
                                        }
                                    }
                                ]
                            }
                        }),
                    )
                };
                let body_bytes = body.to_string();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_bytes.len(),
                    body_bytes
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let config = Config {
            ollama_url: format!("http://{addr}"),
            ..Config::default()
        };
        let queue = Scheduler::new(Arc::new(EmptyLedger));
        let driver = Ollama::new(config.clone(), queue);
        let output = OutputModel::for_profile(
            &Caller {
                app_id: "test".into(),
                user_id: Some("user".into()),
                is_admin: false,
            },
            uuid::Uuid::now_v7(),
            ModelProfile::CortexT0,
            false,
        );
        let (tx, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let outcome = driver
            .call(
                &output,
                CallInput {
                    role: "tool_verify".into(),
                    system: "sys".into(),
                    conversation_history: vec![],
                    prompt: "check /tmp and ~/.cache".into(),
                    prefix: None,
                    images: vec![],
                    temperature: 0.2,
                    context_tokens: 8192,
                    max_tokens: 512,
                    allow_tools: true,
                    allow_decisions: false,
                    tool_schema_options: Default::default(),
                    tool_history: vec![],
                },
                tx,
                cancel_rx,
            )
            .await
            .unwrap();
        assert_eq!(outcome.error, None);
        assert!(outcome.usage_measured);
        assert_eq!(outcome.usage.input_tokens, 42);
        assert_eq!(outcome.usage.output_tokens, 19);
        let req = outcome.tool_request.expect("first valid tool call");
        assert_eq!(req.name, ToolName::RunCommand);
        assert_eq!(req.arguments["argv"][1], "/tmp");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_tool_call_surfaces_validation_event_and_role_separated_history() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let (status, body) = if index == 0 {
                    (
                        "200 OK",
                        json!({"models": [{"name": "hf.co/ThalisAI/Qwen3-VL-8B-Instruct-heretic:Q8_0", "context_length": 8192}]}),
                    )
                } else {
                    let body_start = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(req.len());
                    let parsed: Value = serde_json::from_str(&req[body_start..]).unwrap();
                    let msgs = parsed["messages"].as_array().unwrap();
                    assert_eq!(msgs[0]["role"], "system");
                    assert_eq!(msgs[1]["role"], "user");
                    assert_eq!(msgs[1]["content"], "Earlier user prompt");
                    assert_eq!(msgs[2]["role"], "assistant");
                    assert_eq!(msgs[2]["content"], "Earlier assistant reply");
                    assert_eq!(msgs[3]["role"], "user");
                    (
                        "200 OK",
                        json!({
                            "model": "hf.co/ThalisAI/Qwen3-VL-8B-Instruct-heretic:Q8_0",
                            "done": true,
                            "prompt_eval_count": 30,
                            "eval_count": 10,
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [
                                    {
                                        "function": {
                                            "name": "run_command",
                                            "arguments": {"cwd": "/tmp"}
                                        }
                                    }
                                ]
                            }
                        }),
                    )
                };
                let body_bytes = body.to_string();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_bytes.len(),
                    body_bytes
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let config = Config {
            ollama_url: format!("http://{addr}"),
            ..Config::default()
        };
        let queue = Scheduler::new(Arc::new(EmptyLedger));
        let driver = Ollama::new(config.clone(), queue);
        let output = OutputModel::for_profile(
            &Caller {
                app_id: "test".into(),
                user_id: Some("user".into()),
                is_admin: false,
            },
            uuid::Uuid::now_v7(),
            ModelProfile::CortexT0,
            false,
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let outcome = driver
            .call(
                &output,
                CallInput {
                    role: "answer".into(),
                    system: "sys".into(),
                    conversation_history: vec![crate::domain::models::context::Exchange {
                        input: "Earlier user prompt".into(),
                        output: "Earlier assistant reply".into(),
                    }],
                    prompt: "Run command".into(),
                    prefix: None,
                    images: vec![],
                    temperature: 0.2,
                    context_tokens: 8192,
                    max_tokens: 512,
                    allow_tools: true,
                    allow_decisions: false,
                    tool_schema_options: Default::default(),
                    tool_history: vec![],
                },
                tx,
                cancel_rx,
            )
            .await
            .expect("returns recoverable CallOutcome instead of Err(InvalidInput)");
        assert_eq!(outcome.error, Some(DriverError::InvalidInput));
        assert!(outcome.tool_request.is_none());
        let mut saw_validation = false;
        while let Ok(ev) = rx.try_recv() {
            if let DriverEvent::ToolValidationError(err) = ev {
                assert_eq!(err.tool_name, "run_command");
                assert!(err.issue.contains("argv"));
                saw_validation = true;
            }
        }
        assert!(saw_validation);
        server.await.unwrap();
    }
}
