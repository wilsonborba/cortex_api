//! Fixed-endpoint OpenRouter adapter. Authentication is request-scoped; raw
//! upstream bodies, headers and private reasoning are never logged or emitted.
use crate::{
    core::config::Config,
    domain::models::{
        driver::DriverError,
        provider::{
            ProviderFailure, ProviderModel, ProviderRequest, ProviderSelection, valid_model_id,
        },
    },
};
use futures_util::StreamExt;
use serde_json::Value;
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const ORIGIN: &str = "https://openrouter.ai/api/v1";
const MAX_CATALOG_BYTES: usize = 8 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 65536;
type CatalogCache = Option<(Instant, Arc<Vec<Value>>)>;
static CATALOG: OnceLock<Mutex<CatalogCache>> = OnceLock::new();

fn client() -> Result<reqwest::Client, DriverError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|_| DriverError::Provider(ProviderFailure::Unavailable))
}

/// Non-generating authentication check. No upstream account metadata is exposed.
pub async fn validate_key(key: &str) -> Result<(), DriverError> {
    validate_key_at(&format!("{ORIGIN}/key"), key).await
}
async fn validate_key_at(url: &str, key: &str) -> Result<(), DriverError> {
    let request = ProviderRequest::openrouter("validation/only".into(), key.to_owned())
        .ok_or(DriverError::Provider(ProviderFailure::Unauthorized))?;
    let response = client()?
        .get(url)
        .bearer_auth(request.key())
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|_| DriverError::Provider(ProviderFailure::Unavailable))?;
    if !response.status().is_success() {
        return Err(DriverError::Provider(ProviderFailure::from_status(
            response.status().as_u16(),
        )));
    }
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| DriverError::Provider(ProviderFailure::Unavailable))?;
        if bytes.len().saturating_add(chunk.len()) > 65536 {
            return Err(DriverError::Provider(ProviderFailure::Protocol));
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| DriverError::Provider(ProviderFailure::Protocol))?;
    if !value["data"].is_object() {
        return Err(DriverError::Provider(ProviderFailure::Protocol));
    }
    Ok(())
}

async fn catalog_values() -> Result<Arc<Vec<Value>>, DriverError> {
    let mut cache = CATALOG.get_or_init(|| Mutex::new(None)).lock().await;
    if let Some((at, values)) = cache
        .as_ref()
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(900))
    {
        let _ = at;
        return Ok(values.clone());
    }
    let response = client()?
        .get(format!("{ORIGIN}/models"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| DriverError::Provider(ProviderFailure::Unavailable))?;
    if !response.status().is_success() {
        return Err(DriverError::Provider(ProviderFailure::from_status(
            response.status().as_u16(),
        )));
    }
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| DriverError::Provider(ProviderFailure::Unavailable))?;
        if bytes.len().saturating_add(chunk.len()) > MAX_CATALOG_BYTES {
            return Err(DriverError::Provider(ProviderFailure::Protocol));
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| DriverError::Provider(ProviderFailure::Protocol))?;
    let values = Arc::new(
        value["data"]
            .as_array()
            .filter(|rows| rows.len() <= 5000)
            .ok_or(DriverError::Provider(ProviderFailure::Protocol))?
            .clone(),
    );
    *cache = Some((Instant::now(), values.clone()));
    Ok(values)
}

fn price(value: &Value) -> Option<f64> {
    value
        .as_str()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
}
fn parse_model(config: &Config, value: &Value) -> Option<ProviderModel> {
    let id = value["id"].as_str().filter(|id| valid_model_id(id))?;
    let context = value["context_length"]
        .as_u64()
        .filter(|n| *n >= 512 && *n <= 10_000_000)?;
    let modalities = |kind: &str, expected: &str| {
        value["architecture"][kind]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(expected)))
    };
    if !modalities("input_modalities", "text") || !modalities("output_modalities", "text") {
        return None;
    }
    let parameter = |expected: &str| {
        value["supported_parameters"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(expected)))
    };
    let mut capabilities = vec!["text"];
    if modalities("input_modalities", "image") {
        capabilities.push("vision");
    }
    if parameter("tools") {
        capabilities.push("tool-calls");
    }
    if parameter("reasoning") {
        capabilities.push("reasoning");
    }
    let usable_context = context.min(config.openrouter_context_tokens);
    let provider_max_output = value["top_provider"]["max_completion_tokens"]
        .as_u64()
        .filter(|n| *n > 0);
    let output = provider_max_output
        .unwrap_or(2048)
        .min(usable_context)
        .min(config.answer_token_reserve);
    if output == 0 {
        return None;
    }
    Some(ProviderModel {
        id: format!("openrouter:{id}"),
        name: value["name"]
            .as_str()
            .unwrap_or(id)
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect(),
        provider: "openrouter",
        context_tokens: usable_context,
        provider_context_tokens: context,
        provider_max_output_tokens: provider_max_output,
        max_output_tokens: output,
        capabilities,
        supports_parallel_tool_control: parameter("parallel_tool_calls"),
        reasoning_effort_control: value["reasoning"].get("supported_efforts").is_some(),
        reasoning_efforts: value["reasoning"]["supported_efforts"]
            .as_array()
            .map(|efforts| {
                efforts
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|effort| {
                        matches!(
                            *effort,
                            "max" | "xhigh" | "high" | "medium" | "low" | "minimal" | "none"
                        )
                    })
                    .map(str::to_owned)
                    .collect()
            }),
        reasoning_mandatory: value["reasoning"]["mandatory"].as_bool().unwrap_or(false),
        prompt_usd_per_token: price(&value["pricing"]["prompt"]),
        completion_usd_per_token: price(&value["pricing"]["completion"]),
    })
}
pub async fn catalog(config: &Config) -> Result<Vec<ProviderModel>, DriverError> {
    Ok(catalog_values()
        .await?
        .iter()
        .filter_map(|value| parse_model(config, value))
        .collect())
}
pub async fn resolve(
    config: &Config,
    request: &ProviderRequest,
) -> Result<ProviderSelection, DriverError> {
    let id = format!("openrouter:{}", request.model);
    let model = catalog(config)
        .await?
        .into_iter()
        .find(|model| model.id == id)
        .ok_or(DriverError::Provider(ProviderFailure::UnsupportedModel))?;
    Ok(ProviderSelection::new(request.clone(), Arc::new(model)))
}

use crate::domain::{
    models::{
        driver::{CallInput, CallOutcome, DriverEvent, OutputModel},
        run_record::ModelCall,
        tools::ToolRequest,
        usage::Usage,
    },
    services::balancer::Scheduler,
};
use serde_json::json;
use std::collections::BTreeMap;
use tokio::sync::{mpsc, watch};

fn authorize(
    request: reqwest::RequestBuilder,
    key: &str,
) -> Result<reqwest::RequestBuilder, DriverError> {
    let mut value =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| protocol())?;
    value.set_sensitive(true);
    Ok(request.header(reqwest::header::AUTHORIZATION, value))
}
fn protocol() -> DriverError {
    DriverError::Provider(ProviderFailure::Protocol)
}
fn failure_from_error_value(status: u16, error: Option<&Value>) -> ProviderFailure {
    if status == 402 {
        if let Some(metadata) = error.and_then(|err| err.get("metadata")) {
            if metadata.get("reason").and_then(Value::as_str)
                == Some("in_flight_budget_exhausted")
                || metadata.get("limit_source").and_then(Value::as_str)
                    == Some("openrouter_in_flight_budget")
            {
                return ProviderFailure::RateLimited;
            }
        }
    }
    ProviderFailure::from_status(status)
}
async fn read_bounded_error_body(response: reqwest::Response, max_bytes: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let Ok(chunk) = chunk else {
            return None;
        };
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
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
fn messages(output: &OutputModel, input: &CallInput) -> Result<Vec<Value>, DriverError> {
    if input.prefix.is_some() {
        return Err(DriverError::Provider(ProviderFailure::UnsupportedModel));
    }
    let mut content = vec![json!({"type":"text","text":input.prompt})];
    for image in &input.images {
        let mime = if image.starts_with("iVBOR") {
            "image/png"
        } else if image.starts_with("/9j/") {
            "image/jpeg"
        } else if image.starts_with("R0lG") {
            "image/gif"
        } else if image.starts_with("UklGR") {
            "image/webp"
        } else {
            return Err(DriverError::Provider(ProviderFailure::UnsupportedModel));
        };
        content.push(
            json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{image}")}}),
        );
    }
    let mut messages = vec![json!({"role":"system","content":input.system})];
    for exchange in &input.conversation_history {
        messages.push(json!({"role":"user","content":exchange.input}));
        messages.push(json!({"role":"assistant","content":exchange.output}));
    }
    messages.push(json!({"role":"user","content":if input.images.is_empty() { json!(input.prompt) } else { json!(content) }}));
    let selection = output.provider().ok_or_else(protocol)?;
    for exchange in &input.tool_history {
        if let Some(state) = selection.tool_continuation(exchange.request.call_id) {
            let mut assistant = json!({"role":"assistant","content":state.assistant_content,"tool_calls":state.calls.iter().map(|call|json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments}})).collect::<Vec<_>>()});
            if !state.reasoning_details.is_empty() {
                assistant["reasoning_details"] = json!(state.reasoning_details);
            } else if let Some(reasoning) = state.reasoning {
                assistant["reasoning"] = json!(reasoning);
            }
            messages.push(assistant);
            for (index, call) in state.calls.iter().enumerate() {
                messages.push(json!({"role":"tool","tool_call_id":call.id,"content":if index==0 {exchange.output.as_str()} else {crate::domain::models::provider::DEFERRED_TOOL_RESULT}}));
            }
        } else {
            messages.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":exchange.request.call_id.to_string(),"type":"function","function":{"name":exchange.request.name.as_str(),"arguments":exchange.request.arguments.to_string()}}]}));
            messages.push(json!({"role":"tool","tool_call_id":exchange.request.call_id.to_string(),"content":exchange.output}));
        }
    }
    Ok(messages)
}
fn request_body(output: &OutputModel, input: &CallInput) -> Result<Value, DriverError> {
    let selection = output.provider().ok_or_else(protocol)?;
    if input.max_tokens == 0
        || u64::from(input.max_tokens) > selection.model.max_output_tokens
        || u64::from(input.context_tokens) > selection.model.context_tokens
        || input.allow_tools
            && (!selection.model.supports_tools()
                || !matches!(input.role.as_str(), "answer" | "tool_verify"))
        || !input.images.is_empty() && !selection.model.supports_images()
    {
        tracing::warn!(role=%input.role,max_tokens=input.max_tokens,model_max=selection.model.max_output_tokens,context_tokens=input.context_tokens,model_context=selection.model.context_tokens,tools=input.allow_tools,images=input.images.len(),"OpenRouter request exceeds selected capabilities");
        return Err(DriverError::Provider(ProviderFailure::UnsupportedModel));
    }
    let mut body = json!({"model":selection.request.model,"messages":messages(output,input)?,"max_tokens":input.max_tokens,
        "stream":true,"provider":{"require_parameters":true}});
    // Temperature is intentionally omitted: several reasoning models disallow it.
    if input.allow_tools {
        let mut schema_opts = input.tool_schema_options;
        schema_opts.decisions = input.allow_decisions;
        body["tools"] =
            crate::domain::models::tools::provider_definitions_with_options(schema_opts);
        if selection.model.supports_parallel_tool_control {
            body["parallel_tool_calls"] = json!(false);
        }
    }
    if selection.model.supports_reasoning() {
        let mut reasoning = json!({"exclude": !input.allow_tools});
        if let Some(effort) = selection.reasoning_effort {
            reasoning["effort"] = json!(effort);
        }
        body["reasoning"] = reasoning;
    }
    selection.retain_tools(
        &input
            .tool_history
            .iter()
            .map(|exchange| exchange.request.call_id)
            .collect::<Vec<_>>(),
    );
    Ok(body)
}

#[derive(Default)]
struct StreamState {
    text: String,
    reasoning: String,
    reasoning_details: Vec<Value>,
    reasoning_bytes: usize,
    calls: BTreeMap<u64, (String, String, String)>,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    cost_nanodollars: Option<u64>,
    done: bool,
    finished: bool,
    tool_finish: bool,
    failure: Option<ProviderFailure>,
    first_ms: Option<u64>,
}
impl StreamState {
    fn frame(
        &mut self,
        data: &[u8],
        elapsed: u64,
        input: &CallInput,
        events: &mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<(), DriverError> {
        if data == b"[DONE]" {
            self.done = true;
            return Ok(());
        }
        let frame: Value = serde_json::from_slice(data).map_err(|_| protocol())?;
        if let Some(error) = frame.get("error") {
            let status = error["code"]
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .unwrap_or(502);
            self.failure = Some(failure_from_error_value(status, Some(error)));
            self.finished = true;
        }
        if let Some(usage) = frame.get("usage") {
            self.reasoning_tokens = usage
                .pointer("/completion_tokens_details/reasoning_tokens")
                .and_then(Value::as_u64)
                .or(self.reasoning_tokens);
            self.prompt_tokens = usage["prompt_tokens"]
                .as_u64()
                .filter(|n| *n <= 10_000_000)
                .or(self.prompt_tokens);
            self.completion_tokens = usage["completion_tokens"]
                .as_u64()
                .filter(|n| *n <= 10_000_000)
                .or(self.completion_tokens);
            self.cost_nanodollars = usage["cost"]
                .as_f64()
                .filter(|cost| cost.is_finite() && *cost >= 0.0 && *cost <= 1_000_000.0)
                .map(|cost| (cost * 1_000_000_000.0).round() as u64)
                .or(self.cost_nanodollars);
        }
        if let Some(choice) = frame["choices"]
            .as_array()
            .and_then(|choices| choices.first())
        {
            if let Some(content) = choice
                .pointer("/delta/content")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                if self.text.len().saturating_add(content.len()) > 1024 * 1024 {
                    return Err(protocol());
                }
                self.first_ms.get_or_insert(elapsed);
                self.text.push_str(content);
                let _ = events.send(DriverEvent::Token {
                    role: input.role.clone(),
                    text: content.into(),
                });
            }
            // Private reasoning/reasoning_details are never emitted as public tokens.
            if let Some(reasoning) = choice.pointer("/delta/reasoning").and_then(Value::as_str) {
                self.reasoning_bytes = self.reasoning_bytes.saturating_add(reasoning.len());
                if self.reasoning_bytes > 64 * 1024 {
                    return Err(DriverError::Provider(ProviderFailure::ContextLimit));
                }
                self.reasoning.push_str(reasoning);
            }
            if let Some(details) = choice
                .pointer("/delta/reasoning_details")
                .and_then(Value::as_array)
            {
                self.reasoning_bytes = self.reasoning_bytes.saturating_add(
                    details
                        .iter()
                        .map(|detail| detail.to_string().len())
                        .sum::<usize>(),
                );
                if self.reasoning_bytes > 64 * 1024 {
                    return Err(DriverError::Provider(ProviderFailure::ContextLimit));
                }
                self.reasoning_details.extend(details.iter().cloned());
            }
            if let Some(fragments) = choice
                .pointer("/delta/tool_calls")
                .and_then(Value::as_array)
            {
                if !fragments.is_empty() {
                    self.first_ms.get_or_insert(elapsed);
                }
                for fragment in fragments {
                    let index = fragment["index"].as_u64().ok_or_else(protocol)?;
                    if index >= 16 {
                        return Err(protocol());
                    } // bounded; only first is dispatched
                    let entry = self.calls.entry(index).or_default();
                    if let Some(id) = fragment["id"].as_str() {
                        entry.0.push_str(id);
                    }
                    if let Some(name) = fragment.pointer("/function/name").and_then(Value::as_str) {
                        entry.1.push_str(name);
                    }
                    if let Some(arguments) = fragment
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                    {
                        entry.2.push_str(arguments);
                    }
                    if entry.0.len() > 256 || entry.1.len() > 64 || entry.2.len() > 16 * 1024 {
                        return Err(protocol());
                    }
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.failure = match reason {
                    "stop" | "tool_calls" => self.failure,
                    "length" => Some(ProviderFailure::OutputLimit),
                    _ => Some(ProviderFailure::Protocol),
                };
                self.finished = true;
                self.tool_finish = reason == "tool_calls";
            }
        }
        Ok(())
    }
}

pub async fn call(
    output: &OutputModel,
    input: CallInput,
    events: mpsc::UnboundedSender<DriverEvent>,
    cancel: watch::Receiver<bool>,
    queue: &Scheduler,
) -> Result<CallOutcome, DriverError> {
    call_endpoint(
        output,
        input,
        events,
        cancel,
        queue,
        &format!("{ORIGIN}/chat/completions"),
    )
    .await
}
async fn call_endpoint(
    output: &OutputModel,
    input: CallInput,
    events: mpsc::UnboundedSender<DriverEvent>,
    mut cancel: watch::Receiver<bool>,
    queue: &Scheduler,
    endpoint: &str,
) -> Result<CallOutcome, DriverError> {
    let body = request_body(output, &input)?;
    let selection = output.provider().ok_or_else(protocol)?;
    let _ = events.send(DriverEvent::Waiting);
    let permit = tokio::select! { biased; _ = cancelled(&mut cancel) => return Err(DriverError::Cancelled),
    permit = queue.acquire(output.actor.clone(), output.output_id) => permit.map_err(DriverError::Queue)?, };
    let started_at = chrono::Utc::now();
    let start = Instant::now();
    let response = tokio::select! { biased; _ = cancelled(&mut cancel) => return Err(DriverError::Cancelled),
    response = authorize(client()?.post(endpoint).json(&body), selection.request.key())?.send() => response.map_err(|_| DriverError::Provider(ProviderFailure::Unavailable))?, };
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let failure = if status == 402 {
            let body = read_bounded_error_body(response, MAX_ERROR_BODY_BYTES).await;
            let parsed = body
                .as_deref()
                .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
            failure_from_error_value(status, parsed.as_ref().and_then(|value| value.get("error")))
        } else {
            ProviderFailure::from_status(status)
        };
        tracing::warn!(status, role=%input.role, model=%output.model_id(), "OpenRouter rejected the model request");
        return Err(DriverError::Provider(failure));
    }
    if response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        != Some("text/event-stream")
    {
        return Err(protocol());
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut state = StreamState::default();
    while !state.done {
        let next = tokio::select! { biased; _ = cancelled(&mut cancel) => return Err(DriverError::Cancelled), next = stream.next() => next, };
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.map_err(|_| DriverError::Provider(ProviderFailure::Unavailable))?;
        buffer.extend_from_slice(&chunk);
        if buffer.len() > 1024 * 1024 {
            return Err(protocol());
        }
        while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            let line = line.trim_ascii();
            // Comments and SSE control lines are transport metadata, not model text.
            if line.is_empty()
                || line.starts_with(b":")
                || line.starts_with(b"event:")
                || line.starts_with(b"id:")
                || line.starts_with(b"retry:")
            {
                continue;
            }
            let Some(data) = line.strip_prefix(b"data:") else {
                return Err(protocol());
            };
            state.frame(
                data.trim_ascii(),
                start.elapsed().as_millis() as u64,
                &input,
                &events,
            )?;
            if state.done {
                break;
            }
        }
    }
    if !state.done || !state.finished || !buffer.iter().all(u8::is_ascii_whitespace) {
        tracing::warn!(
            done = state.done,
            finished = state.finished,
            trailing_bytes = buffer.len(),
            "OpenRouter stream ended before its completion markers"
        );
        return Err(protocol());
    }
    if state.failure.is_none() && state.tool_finish != !state.calls.is_empty() {
        return Err(protocol());
    }
    let unavailable_usage =
        || DriverError::Provider(state.failure.unwrap_or(ProviderFailure::Protocol));
    let (prompt_tokens, completion_tokens) = (
        state.prompt_tokens.ok_or_else(unavailable_usage)?,
        state.completion_tokens.ok_or_else(unavailable_usage)?,
    );
    // Size/accounting diagnostics only: no credential, prompt, argument or
    // private reasoning content is formatted into a diagnostic.
    tracing::debug!(
        model = %output.model_id(),
        advertised_context_tokens = selection.model.provider_context_tokens,
        effective_context_tokens = selection.model.context_tokens,
        request_context_tokens = input.context_tokens,
        measured_input_tokens = prompt_tokens,
        measured_output_tokens = completion_tokens,
        measured_reasoning_tokens = state.reasoning_tokens,
        reasoning_text_bytes = state.reasoning.len(),
        reasoning_detail_bytes = state.reasoning_details.iter().map(|detail| detail.to_string().len()).sum::<usize>(),
        reasoning_detail_chunks = state.reasoning_details.len(),
        retained_native_exchanges = input.tool_history.len(),
        "OpenRouter completion accounting"
    );
    let tool_request = if state.failure.is_none() && !state.calls.is_empty() {
        if !input.allow_tools || state.calls.keys().next().copied() != Some(0) {
            return Err(protocol());
        }
        let mut parsed = Vec::new();
        let mut calls = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (_, (id, name, arguments)) in state.calls {
            if !seen.insert(id.clone()) {
                return Err(protocol());
            }
            let request = ToolRequest::from_provider_detailed(&name, &arguments).map_err(|err| {
                let _ = events.send(DriverEvent::ToolValidationError(err));
                protocol()
            })?;
            parsed.push(request);
            calls.push(crate::domain::models::provider::ProviderWireCall {
                id,
                name,
                arguments,
            });
        }
        let request = parsed.remove(0);
        selection
            .remember_tool(
                request.call_id,
                crate::domain::models::provider::ProviderContinuation {
                    calls,
                    selected_argument_bytes: request.arguments.to_string().len(),
                    assistant_content: state.text.clone(),
                    reasoning: (!state.reasoning.is_empty()).then_some(state.reasoning),
                    reasoning_details: state.reasoning_details,
                },
            )
            .map_err(DriverError::Provider)?;
        Some(request)
    } else {
        None
    };
    if state.failure.is_none()
        && tool_request.is_none()
        && (state.text.trim().is_empty() || state.text.trim_start().starts_with("<tool_call>"))
    {
        return Err(protocol());
    }
    let finished_at = chrono::Utc::now();
    permit
        .finish(
            Usage {
                input: prompt_tokens,
                output: completion_tokens,
                images: input.images.len() as u64,
                audio: 0,
            },
            finished_at,
        )
        .await
        .map_err(|_| DriverError::Queue(crate::domain::models::usage::QueueError::ServerFault))?;
    Ok(CallOutcome {
        inspection: None,
        text: state.text,
        usage: ModelCall {
            provider_cost_nanodollars: state.cost_nanodollars,
            images: Some(input.images.len() as u32),
            audio: None,
            role: input.role,
            model: output.model_id().into(),
            input_tokens: prompt_tokens,
            output_tokens: completion_tokens,
            time_to_first_token_ms: state.first_ms,
            total_ms: start.elapsed().as_millis() as u64,
            started_at,
            finished_at,
        },
        usage_measured: true,
        error: state.failure.map(DriverError::Provider),
        load_ms: 0,
        tokens_per_second: None,
        tool_request,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::{
        identity::Caller,
        usage::{CallUsage, LedgerUnavailable, Pending, Share, UsageLedger, WaitingCall},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    struct Ledger;
    impl UsageLedger for Ledger {
        fn share<'a>(
            &'a self,
            _: &'a str,
            _: chrono::DateTime<chrono::Utc>,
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
    fn config() -> Config {
        Config {
            model_context_tokens: 8192,
            answer_token_reserve: 1024,
            ..Config::default()
        }
    }
    fn model(tools: bool, reasoning: bool) -> OutputModel {
        let mut parameters = Vec::new();
        if tools {
            parameters.push("tools");
        }
        if reasoning {
            parameters.push("reasoning");
        }
        let metadata = parse_model(&config(), &json!({"id":"fixture/model","name":"Fixture","context_length":131072,
            "architecture":{"input_modalities":["text"],"output_modalities":["text"]},"supported_parameters":parameters,"reasoning":if reasoning {json!({"supported_efforts":["low","high"],"mandatory":true})} else {Value::Null},
            "top_provider":{"max_completion_tokens":32768},"pricing":{"prompt":"0.000001","completion":"0.000002"}})).unwrap();
        let request =
            ProviderRequest::openrouter("fixture/model".into(), "synthetic-key-DO-NOT-LOG".into())
                .unwrap();
        OutputModel::for_provider(
            &Caller {
                app_id: "cortex".into(),
                user_id: Some("fixture".into()),
                is_admin: false,
            },
            uuid::Uuid::now_v7(),
            {
                let mut selection = ProviderSelection::new(request, Arc::new(metadata));
                selection.reasoning_effort = reasoning.then_some("high");
                selection
            },
        )
    }
    fn input() -> CallInput {
        CallInput {
            role: "answer".into(),
            system: "System".into(),
            conversation_history: vec![],
            prompt: "Reply safely".into(),
            images: vec![],
            temperature: 0.0,
            max_tokens: 64,
            context_tokens: 8192,
            prefix: None,
            allow_tools: false,
            allow_decisions: false,
            tool_schema_options: Default::default(),
            tool_history: vec![],
        }
    }
    #[test]
    fn provider_wire_keeps_current_source_ids_exact_doc_and_csv_under_history_pressure() {
        use crate::domain::models::context::{ContextInput, ContextText, Exchange};
        for limit in [1600, 800] {
            for format in [
                crate::core::config::ContextFormat::Plain,
                crate::core::config::ContextFormat::Json,
                crate::core::config::ContextFormat::Toon,
            ] {
                let config = Config {
                    context_format: format,
                    model_context_tokens: limit,
                    answer_token_reserve: 64,
                    history_context_tokens: 4096,
                    ..Config::default()
                };
                let sentence = "This is a simple file created with Word 97-SR2.";
                let csv = "batch,units\nOriole,7\nHeron,11\n";
                let assembled = crate::domain::services::context::assemble(
                    &config,
                    ContextInput {
                        context_tokens: Some(limit),
                        question: "Quote the selected DOC and add units from the selected CSV"
                            .into(),
                        current_attachments: vec![
                            ContextText {
                                label: "Current attachment: original.doc".into(),
                                source: Some("owned-doc-id#chunk=1".into()),
                                text: sentence.into(),
                            },
                            ContextText {
                                label: "Current attachment: selected.csv".into(),
                                source: Some("owned-csv-id#chunk=1".into()),
                                text: csv.into(),
                            },
                        ],
                        history: vec![Exchange {
                            input: "Quote selected DOC CSV units".repeat(300),
                            output: "Unrelated historical invoice999".repeat(300),
                        }],
                        ..Default::default()
                    },
                )
                .unwrap();
                let mut call = input();
                call.prompt = assembled.prompt;
                call.system = assembled.system;
                call.context_tokens = limit as u32;
                let wire = messages(&model(false, false), &call).unwrap();
                let forwarded = wire[1]["content"].as_str().unwrap();
                assert!(forwarded.contains(sentence));
                assert!(
                    forwarded.contains("owned-doc-id#chunk=1")
                        && forwarded.contains("owned-csv-id#chunk=1")
                );
                // JSON/TOON escaping is data encoding; decode source payload from
                // the exact assembled DTO to verify every CSV byte is retained.
                assert!(call.prompt.contains("Oriole,7") && call.prompt.contains("Heron,11"));
                assert!(call.prompt.contains("Current attachment"));
                assert!(!forwarded.contains("Unrelated historical invoice999"));
            }
        }
    }
    async fn mock(status: u16, body: String) -> (String, tokio::task::JoinHandle<(String, Value)>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 2048];
            let end = loop {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break end + 4;
                }
            };
            let headers = String::from_utf8(bytes[..end].to_vec()).unwrap();
            let length = headers
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            while bytes.len() < end + length {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            let value = serde_json::from_slice(&bytes[end..end + length]).unwrap();
            socket.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).as_bytes()).await.unwrap();
            for chunk in body.as_bytes().chunks(13) {
                if socket.write_all(chunk).await.is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            (headers, value)
        });
        (format!("http://{address}/chat/completions"), task)
    }
    #[test]
    fn catalog_limits_capabilities_and_request_secrets_are_distinct() {
        let output = model(true, true);
        let selection = output.provider().unwrap();
        assert_eq!(output.model_id(), "openrouter:fixture/model");
        assert!(output.local_profile().is_none());
        assert_eq!(config().model_context_tokens, 8192);
        assert_eq!(output.context_tokens(&config()), 32768);
        assert!(config().answer_budget(32768, 1024, false, 0) > 8192);
        assert_eq!(selection.model.provider_context_tokens, 131072);
        assert_eq!(selection.model.max_output_tokens, 1024);
        assert_eq!(selection.model.provider_max_output_tokens, Some(32768));
        let body = request_body(&output, &input()).unwrap();
        assert_eq!(body["max_tokens"], input().max_tokens);
        assert!(body.get("tools").is_none());
        assert_eq!(body["reasoning"]["exclude"], true);
        assert!(!body.to_string().contains(selection.request.key()));
        let request = authorize(
            client()
                .unwrap()
                .post("https://openrouter.ai/api/v1/chat/completions"),
            selection.request.key(),
        )
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(
            request.headers()["authorization"],
            "Bearer synthetic-key-DO-NOT-LOG"
        );
        assert!(!format!("{request:?}").contains("synthetic-key-DO-NOT-LOG"));
        assert!(body.get("stream_options").is_none());
        let mut tools = input();
        tools.allow_tools = true;
        let supported = request_body(&model(true, false), &tools).unwrap();
        let mut verify_tools = tools.clone();
        verify_tools.role = "tool_verify".into();
        let verify_body = request_body(&model(true, false), &verify_tools).unwrap();
        assert!(verify_body.get("tools").is_some());
        assert!(supported.get("parallel_tool_calls").is_none());
        assert!(supported.get("stream_options").is_none());
        assert!(matches!(
            request_body(&model(false, false), &tools),
            Err(DriverError::Provider(ProviderFailure::UnsupportedModel))
        ));
        assert!(
            request_body(&model(true, false), &tools)
                .unwrap()
                .get("reasoning")
                .is_none()
        );
    }
    #[tokio::test]
    async fn streaming_comments_fragmentation_private_reasoning_and_usage() {
        let body=concat!(": OPENROUTER PROCESSING\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"PRIVATE-MARKER\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"safe answer\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":20,\"cost\":0.000004}}\n\n",
            "data: [DONE]\n\n").into();
        let (endpoint, server) = mock(200, body).await;
        let (events, mut receiver) = mpsc::unbounded_channel();
        let (_cancel, cancel) = watch::channel(false);
        let result = call_endpoint(
            &model(false, true),
            input(),
            events,
            cancel,
            &Scheduler::new(Arc::new(Ledger)),
            &endpoint,
        )
        .await
        .unwrap();
        assert_eq!(result.text, "safe answer");
        assert_eq!(result.usage.input_tokens, 10);
        assert_eq!(result.usage.output_tokens, 20);
        assert_eq!(result.usage.provider_cost_nanodollars, Some(4000));
        assert!(result.usage_measured);
        let (headers, request) = server.await.unwrap();
        assert!(
            headers
                .to_lowercase()
                .contains("authorization: bearer synthetic-key-do-not-log")
        );
        assert!(!request.to_string().contains("synthetic-key"));
        let mut public = String::new();
        while let Ok(event) = receiver.try_recv() {
            if let DriverEvent::Token { text, .. } = event {
                public.push_str(&text);
            }
        }
        assert_eq!(public, "safe answer");
        assert!(!public.contains("PRIVATE-MARKER"));
    }
    #[tokio::test]
    async fn output_limit_keeps_late_usage_and_cost_and_never_dispatches_truncated_tool_arguments()
    {
        for tool in [false, true] {
            let delta = if tool {
                json!({"tool_calls":[{"index":0,"id":"call_incomplete","function":{"name":"run_command","arguments":"{\"cwd\":\".\",\"argv\":["}}]})
            } else {
                json!({"content":"Partial public answer"})
            };
            let body = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":delta,"finish_reason":"length"}]}),
                json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":64,"cost":0.000001}})
            );
            let output = model(true, false);
            let (endpoint, server) = mock(200, body).await;
            let (events, _) = mpsc::unbounded_channel();
            let (_cancel, cancel) = watch::channel(false);
            let mut request = input();
            request.allow_tools = tool;
            let outcome = call_endpoint(
                &output,
                request,
                events,
                cancel,
                &Scheduler::new(Arc::new(Ledger)),
                &endpoint,
            )
            .await
            .unwrap();
            server.await.unwrap();
            assert_eq!(
                outcome.error,
                Some(DriverError::Provider(ProviderFailure::OutputLimit))
            );
            assert!(outcome.tool_request.is_none());
            assert!(outcome.usage_measured);
            assert_eq!(outcome.usage.input_tokens, 12);
            assert_eq!(outcome.usage.output_tokens, 64);
            assert_eq!(outcome.usage.provider_cost_nanodollars, Some(1000));
            assert_eq!(
                outcome.text,
                if tool { "" } else { "Partial public answer" }
            );
        }
    }

    #[tokio::test]
    async fn provider_error_bodies_never_enter_public_errors_or_tokens() {
        for status in [401, 402, 429, 500] {
            let (endpoint, server) = mock(
                status,
                "synthetic-key-DO-NOT-LOG private provider error body".into(),
            )
            .await;
            let (events, mut receiver) = mpsc::unbounded_channel();
            let (_cancel, cancel) = watch::channel(false);
            let error = call_endpoint(
                &model(false, false),
                input(),
                events,
                cancel,
                &Scheduler::new(Arc::new(Ledger)),
                &endpoint,
            )
            .await
            .err()
            .unwrap();
            assert_eq!(
                error,
                DriverError::Provider(ProviderFailure::from_status(status))
            );
            assert!(!format!("{error:?}").contains("synthetic-key"));
            assert!(
                std::iter::from_fn(|| receiver.try_recv().ok())
                    .all(|event| !matches!(event, DriverEvent::Token { .. }))
            );
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn http_402_distinguishes_in_flight_budget_from_credit_exhaustion_without_leaking() {
        let cases = [
            (
                json!({
                    "error": {
                        "code": 402,
                        "message": "SECRET-UPSTREAM-INFLIGHT-TEXT",
                        "metadata": {
                            "reason": "in_flight_budget_exhausted",
                            "limit_source": "openrouter_in_flight_budget"
                        }
                    }
                })
                .to_string(),
                ProviderFailure::RateLimited,
            ),
            (
                json!({
                    "error": {
                        "code": 402,
                        "message": "SECRET-UPSTREAM-LIMIT-SOURCE-ONLY",
                        "metadata": {
                            "limit_source": "openrouter_in_flight_budget"
                        }
                    }
                })
                .to_string(),
                ProviderFailure::RateLimited,
            ),
            (
                json!({
                    "error": {
                        "code": 402,
                        "message": "SECRET-UPSTREAM-CREDITS-TEXT",
                        "metadata": {
                            "limit_source": "openrouter_credits"
                        }
                    }
                })
                .to_string(),
                ProviderFailure::InsufficientCredits,
            ),
            (
                "SECRET-UPSTREAM-NON-JSON-402".to_string(),
                ProviderFailure::InsufficientCredits,
            ),
            (
                "x".repeat(MAX_ERROR_BODY_BYTES + 128),
                ProviderFailure::InsufficientCredits,
            ),
        ];
        for (body, expected) in cases {
            let (endpoint, server) = mock(402, body).await;
            let (events, mut receiver) = mpsc::unbounded_channel();
            let (_cancel, cancel) = watch::channel(false);
            let error = call_endpoint(
                &model(false, false),
                input(),
                events,
                cancel,
                &Scheduler::new(Arc::new(Ledger)),
                &endpoint,
            )
            .await
            .err()
            .unwrap();
            assert_eq!(error, DriverError::Provider(expected));
            assert!(!format!("{error:?}").contains("SECRET-UPSTREAM"));
            assert!(
                std::iter::from_fn(|| receiver.try_recv().ok())
                    .all(|event| !matches!(event, DriverEvent::Token { .. }))
            );
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn sse_402_error_frame_distinguishes_in_flight_budget_from_credits_without_leaking() {
        let cases = [
            (
                json!({
                    "error": {
                        "code": 402,
                        "message": "SECRET-SSE-INFLIGHT",
                        "metadata": {
                            "reason": "in_flight_budget_exhausted",
                            "limit_source": "openrouter_in_flight_budget"
                        }
                    }
                }),
                ProviderFailure::RateLimited,
            ),
            (
                json!({
                    "error": {
                        "code": 402,
                        "message": "SECRET-SSE-CREDITS",
                        "metadata": {
                            "limit_source": "openrouter_credits"
                        }
                    }
                }),
                ProviderFailure::InsufficientCredits,
            ),
        ];
        for (frame, expected) in cases {
            let body = format!("data: {frame}\n\ndata: [DONE]\n\n");
            let (endpoint, server) = mock(200, body).await;
            let (events, mut receiver) = mpsc::unbounded_channel();
            let (_cancel, cancel) = watch::channel(false);
            let error = call_endpoint(
                &model(false, false),
                input(),
                events,
                cancel,
                &Scheduler::new(Arc::new(Ledger)),
                &endpoint,
            )
            .await
            .err()
            .unwrap();
            assert_eq!(error, DriverError::Provider(expected));
            assert!(!format!("{error:?}").contains("SECRET-SSE"));
            assert!(
                std::iter::from_fn(|| receiver.try_recv().ok())
                    .all(|event| !matches!(event, DriverEvent::Token { .. }))
            );
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn parallel_requests_defer_without_dispatch_and_keep_private_resume_data_only_on_provider_wire()
     {
        let frames = [
            json!({"choices":[{"delta":{"reasoning":"PRIVATE-TRANSPORT-FIXTURE","reasoning_details":[{"type":"reasoning.encrypted","data":"OPAQUE-RESUME-FIXTURE","index":0}],"tool_calls":[
            {"index":0,"id":"call_first","function":{"name":"run_command","arguments":"{\"cwd\":\".\",\"argv\":[\"pwd\"]}"}},
            {"index":1,"id":"call_second","function":{"name":"run_command","arguments":"{\"cwd\":\".\",\"argv\":[\"ls\"]}"}}
        ]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":20,"cost":0.000004}}),
        ];
        let body = format!(
            "{}data: [DONE]\n\n",
            frames
                .iter()
                .map(|frame| format!("data: {frame}\n\n"))
                .collect::<String>()
        );
        let output = model(true, true);
        let (endpoint, server) = mock(200, body).await;
        let (events, mut receiver) = mpsc::unbounded_channel();
        let (_cancel, cancel) = watch::channel(false);
        let mut first = input();
        first.allow_tools = true;
        let outcome = call_endpoint(
            &output,
            first,
            events,
            cancel,
            &Scheduler::new(Arc::new(Ledger)),
            &endpoint,
        )
        .await
        .unwrap();
        server.await.unwrap();
        let request = outcome.tool_request.unwrap();
        assert_eq!(request.arguments, json!({"cwd":".","argv":["pwd"]}));
        assert_eq!(
            output.provider().unwrap().deferred_count(request.call_id),
            1
        );
        assert!(
            output
                .provider()
                .unwrap()
                .continuation_bytes(request.call_id)
                > "OPAQUE-RESUME-FIXTURE".len() as u64
        );
        let public = serde_json::to_string(&request).unwrap();
        assert!(!public.contains("OPAQUE"));
        assert!(!public.contains("call_second"));
        assert!(
            std::iter::from_fn(|| receiver.try_recv().ok())
                .all(|event| !matches!(event, DriverEvent::Token { .. }))
        );
        let mut next = input();
        next.allow_tools = true;
        next.tool_history = vec![crate::domain::models::tools::ToolExchange {
            request,
            output: "exit code: 0\nstdout:\nfixture".into(),
        }];
        let wire = request_body(&output, &next).unwrap();
        assert_eq!(wire["reasoning"]["exclude"], false);
        let messages = wire["messages"].as_array().unwrap();
        assert_eq!(messages[2]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(
            messages[2]["reasoning_details"][0]["data"],
            "OPAQUE-RESUME-FIXTURE"
        );
        assert!(messages[2].get("reasoning").is_none());
        assert_eq!(messages[3]["tool_call_id"], "call_first");
        assert_eq!(messages[3]["content"], "exit code: 0\nstdout:\nfixture");
        assert_eq!(messages[4]["tool_call_id"], "call_second");
        assert!(
            messages[4]["content"]
                .as_str()
                .unwrap()
                .starts_with("Not executed:")
        );
    }

    #[test]
    fn reasoning_effort_uses_the_advertised_controls() {
        let mut metadata = (*model(true, true).provider().unwrap().model).clone();
        metadata.reasoning_efforts = Some(vec!["low".into()]);
        assert_eq!(metadata.select_reasoning_effort("high"), None);
        assert_eq!(metadata.select_reasoning_effort("low"), Some("low"));
        metadata.reasoning_efforts = None;
        assert_eq!(metadata.select_reasoning_effort("high"), Some("high"));
        assert_eq!(metadata.select_reasoning_effort("none"), None);
        metadata.reasoning_effort_control = false;
        assert_eq!(metadata.select_reasoning_effort("high"), None);
    }

    #[test]
    fn tool_fragments_preserve_exact_arguments_and_reject_parallel_calls() {
        let mut state = StreamState::default();
        let (events, _) = mpsc::unbounded_channel();
        let mut call = input();
        call.allow_tools = true;
        for frame in [
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_fixture","function":{"name":"run_command","arguments":"{\"cwd\":\".\","}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"argv\":[\"pwd\"]}"}}]},"finish_reason":"tool_calls"}]}),
        ] {
            state
                .frame(frame.to_string().as_bytes(), 1, &call, &events)
                .unwrap();
        }
        let (_, (_, name, arguments)) = state.calls.pop_first().unwrap();
        let request =
            ToolRequest::from_provider(&name, serde_json::from_str(&arguments).unwrap()).unwrap();
        assert_eq!(request.arguments, json!({"cwd":".","argv":["pwd"]}));
        assert!(
            state
                .frame(
                    json!({"choices":[{"delta":{"tool_calls":[{"index":16}]}}]})
                        .to_string()
                        .as_bytes(),
                    2,
                    &call,
                    &events
                )
                .is_err()
        );
    }
}

#[cfg(test)]
mod key_validation_tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    #[tokio::test]
    async fn non_generating_key_check_uses_only_bound_auth_and_redacted_errors() {
        for status in [200, 401] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = vec![0; 8192];
                let n = socket.read(&mut bytes).await.unwrap();
                let text = String::from_utf8(bytes[..n].to_vec()).unwrap();
                assert!(text.starts_with("GET /key HTTP/1.1"));
                assert!(
                    text.to_lowercase()
                        .contains("authorization: bearer fixture-private-key")
                );
                assert!(!text.contains("model"));
                let body = if status == 200 {
                    r#"{"data":{"label":"PRIVATE-ACCOUNT-LABEL"}}"#
                } else {
                    r#"{"error":{"message":"PRIVATE-KEY-ERROR"}}"#
                };
                socket.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            });
            let result =
                validate_key_at(&format!("http://{address}/key"), "fixture-private-key").await;
            if status == 200 {
                assert!(result.is_ok());
            } else {
                assert!(matches!(
                    result,
                    Err(DriverError::Provider(ProviderFailure::Unauthorized))
                ));
            }
            task.await.unwrap();
        }
    }
}
