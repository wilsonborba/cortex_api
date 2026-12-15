//! Thin adapter for the loopback Prism/llama.cpp OpenAI-compatible endpoint.
//! The runtime owns one loaded Bonsai model; Cortex chooses only an allowlisted profile.
use crate::{
    core::config::Config,
    domain::{
        models::{
            driver::*,
            run_record::ModelCall,
            usage::{Pending, Usage},
        },
        services::balancer::Scheduler,
    },
};
use chrono::Utc;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Instant};
use tokio::sync::{mpsc, watch};

const MAX_FRAME_BYTES: usize = 1024 * 1024;

pub trait PrismProcessControl: Send + Sync {
    fn ensure<'a>(
        &'a self,
        config: &'a Config,
        profile: crate::domain::models::model_profile::ModelProfile,
        cancel: &'a mut watch::Receiver<bool>,
    ) -> Pending<'a, Result<(), DriverError>>;
    fn stop<'a>(&'a self) -> Pending<'a, Result<(), DriverError>>;
    fn is_running<'a>(
        &'a self,
        profile: crate::domain::models::model_profile::ModelProfile,
    ) -> Pending<'a, Result<bool, DriverError>>;
}

const BOUNDED_STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
const DEFAULT_KEEP_ALIVE_IDLE: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeepAlivePolicy {
    Immediate,
    After(std::time::Duration),
    Forever,
    Invalid,
}

#[derive(Default)]
struct IdleUnloadState {
    in_flight: std::sync::atomic::AtomicUsize,
    epoch: std::sync::atomic::AtomicU64,
    stop_failed: std::sync::atomic::AtomicBool,
    gate: tokio::sync::Mutex<()>,
}

impl IdleUnloadState {
    fn enter(
        self: &std::sync::Arc<Self>,
        queue: Scheduler,
        supervisor: Option<std::sync::Arc<dyn PrismProcessControl>>,
    ) -> ActivityGuard {
        self.in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ActivityGuard {
            state: std::sync::Arc::clone(self),
            queue,
            supervisor,
            handled: false,
        }
    }

    fn is_idle_at(&self, target_epoch: u64) -> bool {
        self.in_flight.load(std::sync::atomic::Ordering::SeqCst) == 0
            && self.epoch.load(std::sync::atomic::Ordering::SeqCst) == target_epoch
    }

    fn record_stop_result(&self, ok: bool) {
        self.stop_failed
            .store(!ok, std::sync::atomic::Ordering::SeqCst);
    }

    fn last_stop_failed(&self) -> bool {
        self.stop_failed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct ActivityGuard {
    state: std::sync::Arc<IdleUnloadState>,
    queue: Scheduler,
    supervisor: Option<std::sync::Arc<dyn PrismProcessControl>>,
    handled: bool,
}

impl ActivityGuard {
    fn mark_handled(mut self) {
        self.handled = true;
        let _ = self.release_inner();
    }

    fn finish(mut self) -> (usize, u64) {
        self.handled = true;
        self.release_inner()
    }

    fn release_inner(&self) -> (usize, u64) {
        let prev = self
            .state
            .in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        let epoch = self
            .state
            .epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        (prev.saturating_sub(1), epoch)
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        if !self.handled {
            let (remaining, target_epoch) = self.release_inner();
            if remaining == 0
                && let Some(supervisor) = &self.supervisor
            {
                let _ = spawn_tracked_stop(
                    std::time::Duration::ZERO,
                    Some((target_epoch, self.queue.clone())),
                    std::sync::Arc::clone(&self.state),
                    std::sync::Arc::clone(supervisor),
                );
            }
        }
    }
}

fn parse_keep_alive_policy(raw: &str) -> KeepAlivePolicy {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return KeepAlivePolicy::Invalid;
    }
    if trimmed.eq_ignore_ascii_case("forever") {
        return KeepAlivePolicy::Forever;
    }
    let (digits, unit_ms) = if let Some(v) = trimmed.strip_suffix("ms") {
        (v, 1u64)
    } else if let Some(v) = trimmed.strip_suffix('s') {
        (v, 1_000u64)
    } else if let Some(v) = trimmed.strip_suffix('m') {
        (v, 60_000u64)
    } else if let Some(v) = trimmed.strip_suffix('h') {
        (v, 3_600_000u64)
    } else {
        (trimmed, 1_000u64)
    };
    let Ok(amount) = digits.trim().parse::<i64>() else {
        return KeepAlivePolicy::Invalid;
    };
    if amount < 0 {
        return KeepAlivePolicy::Forever;
    }
    if amount == 0 {
        return KeepAlivePolicy::Immediate;
    }
    match (amount as u64).checked_mul(unit_ms) {
        Some(millis) => KeepAlivePolicy::After(std::time::Duration::from_millis(millis)),
        None => KeepAlivePolicy::Invalid,
    }
}

fn spawn_tracked_stop(
    delay: std::time::Duration,
    require_idle: Option<(u64, Scheduler)>,
    idle: std::sync::Arc<IdleUnloadState>,
    supervisor: std::sync::Arc<dyn PrismProcessControl>,
) -> Option<tokio::task::JoinHandle<Result<(), DriverError>>> {
    if tokio::runtime::Handle::try_current().is_err() {
        idle.record_stop_result(false);
        return None;
    }
    if delay.is_zero() {
        // Record unverified/pending stop synchronously before awaiting or spawning so caller
        // cancellation preserves unclean stop state until the spawned task confirms Ok(()).
        idle.record_stop_result(false);
    }
    Some(tokio::spawn(async move {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
            if let Some((target_epoch, ref queue)) = require_idle
                && (!idle.is_idle_at(target_epoch) || queue.waiting_count() > 0)
            {
                return Ok(());
            }
            idle.record_stop_result(false);
        }
        let _gate = idle.gate.lock().await;
        if let Some((target_epoch, ref queue)) = require_idle
            && (!idle.is_idle_at(target_epoch) || queue.waiting_count() > 0)
        {
            idle.record_stop_result(true);
            return Ok(());
        }
        let res = match tokio::time::timeout(BOUNDED_STOP_TIMEOUT, supervisor.stop()).await {
            Ok(inner) => inner,
            Err(_) => Err(DriverError::Ollama),
        };
        idle.record_stop_result(res.is_ok());
        if let Err(err) = res {
            tracing::warn!(?err, "Owned Prism runtime stop failed");
        }
        res
    }))
}

async fn stop_owned_runtime(
    idle: &std::sync::Arc<IdleUnloadState>,
    supervisor: &std::sync::Arc<dyn PrismProcessControl>,
    require_idle: Option<(u64, Scheduler)>,
) -> Result<(), DriverError> {
    let Some(handle) = spawn_tracked_stop(
        std::time::Duration::ZERO,
        require_idle,
        std::sync::Arc::clone(idle),
        std::sync::Arc::clone(supervisor),
    ) else {
        return Err(DriverError::Ollama);
    };
    handle.await.unwrap_or(Err(DriverError::Ollama))
}

async fn finish_idle_lifecycle(
    policy: KeepAlivePolicy,
    target_epoch: u64,
    idle: std::sync::Arc<IdleUnloadState>,
    queue: Scheduler,
    supervisor: Option<std::sync::Arc<dyn PrismProcessControl>>,
) -> Result<(), DriverError> {
    let Some(supervisor) = supervisor else {
        return Ok(());
    };
    match policy {
        KeepAlivePolicy::Immediate => {
            stop_owned_runtime(&idle, &supervisor, Some((target_epoch, queue))).await
        }
        KeepAlivePolicy::After(delay) => {
            let _ = spawn_tracked_stop(delay, Some((target_epoch, queue)), idle, supervisor);
            Ok(())
        }
        KeepAlivePolicy::Invalid => {
            tracing::warn!(
                "Invalid keep-alive configuration for Prism; falling back to bounded default"
            );
            let _ = spawn_tracked_stop(
                DEFAULT_KEEP_ALIVE_IDLE,
                Some((target_epoch, queue)),
                idle,
                supervisor,
            );
            Ok(())
        }
        KeepAlivePolicy::Forever => Ok(()),
    }
}

#[derive(Clone)]
pub struct Prism {
    client: reqwest::Client,
    queue: Scheduler,
    config: Config,
    supervisor: Option<std::sync::Arc<dyn PrismProcessControl>>,
    idle: std::sync::Arc<IdleUnloadState>,
}

struct GeneratedAnswer {
    text: String,
    first_ms: Option<u64>,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    inspection: crate::domain::models::inspection::InspectionCapture,
    tool_request: Option<crate::domain::models::tools::ToolRequest>,
    probabilities: bool,
    error: Option<DriverError>,
    recoverable_tool_error: bool,
    tokens_per_second: Option<f64>,
}

fn validated_decode_rate(timings: &Value, completion_tokens: Option<u64>) -> Option<f64> {
    let predicted_tokens = timings.get("predicted_n")?.as_u64()?;
    if predicted_tokens > 8192 || completion_tokens.is_some_and(|tokens| tokens != predicted_tokens)
    {
        return None;
    }
    // Pinned llama.cpp counts the first generated token from the final prompt
    // logits; n_gen_tps() therefore measures n_gen - 1 decode steps.
    let decode_steps = predicted_tokens.checked_sub(1)?;
    if decode_steps == 0 {
        return None;
    }
    let predicted_ms = timings.get("predicted_ms")?.as_f64()?;
    let reported_rate = timings.get("predicted_per_second")?.as_f64()?;
    if !predicted_ms.is_finite()
        || !(0.0..=3_600_000.0).contains(&predicted_ms)
        || predicted_ms == 0.0
        || !reported_rate.is_finite()
        || !(0.0..=1_000_000.0).contains(&reported_rate)
        || reported_rate == 0.0
    {
        return None;
    }
    let calculated_rate = decode_steps as f64 * 1000.0 / predicted_ms;
    ((reported_rate - calculated_rate).abs() <= (calculated_rate * 0.1).max(0.25))
        .then_some(reported_rate)
}

impl Prism {
    pub fn new(config: Config, queue: Scheduler) -> Self {
        Self {
            client: reqwest::Client::builder()
                .use_rustls_tls()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(std::time::Duration::from_secs(5))
                .timeout(std::time::Duration::from_secs(600))
                .build()
                .expect("Prism client"),
            queue,
            config,
            supervisor: None,
            idle: std::sync::Arc::new(IdleUnloadState::default()),
        }
    }

    pub fn managed(
        config: Config,
        queue: Scheduler,
        supervisor: std::sync::Arc<dyn PrismProcessControl>,
    ) -> Self {
        let mut prism = Self::new(config, queue);
        prism.supervisor = Some(supervisor);
        prism
    }

    pub fn last_idle_stop_failed(&self) -> bool {
        self.idle.last_stop_failed()
    }
}

fn messages(input: &CallInput) -> Result<Vec<Value>, DriverError> {
    if !input.images.is_empty() || input.prefix.is_some() && !input.tool_history.is_empty() {
        return Err(DriverError::InvalidInput);
    }
    let mut messages = Vec::new();
    if !input.system.is_empty() {
        messages.push(json!({"role":"system","content":input.system}));
    }
    for exchange in &input.conversation_history {
        messages.push(json!({"role":"user","content":exchange.input}));
        messages.push(json!({"role":"assistant","content":exchange.output}));
    }
    messages.push(json!({"role":"user","content":input.prompt}));
    if let Some(prefix) = &input.prefix {
        messages.push(json!({"role":"assistant","content":prefix}));
    }
    for exchange in &input.tool_history {
        messages.push(json!({"role":"assistant","content":"","tool_calls":[{"id":exchange.request.call_id.to_string(),"type":"function","function":{"name":exchange.request.name.as_str(),"arguments":exchange.request.arguments.to_string()}}]}));
        messages.push(json!({"role":"tool","tool_call_id":exchange.request.call_id.to_string(),"content":exchange.output}));
    }
    Ok(messages)
}

impl Prism {
    pub fn call_with_permit<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        cancel: watch::Receiver<bool>,
        permit: crate::domain::services::balancer::Permit,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        self.call_inner(output, input, events, cancel, Some(permit))
    }

    fn call_inner<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        mut cancel: watch::Receiver<bool>,
        existing_permit: Option<crate::domain::services::balancer::Permit>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            let max_ctx = output
                .local_profile()
                .map_or(self.config.bonsai_context_tokens, |profile| {
                    profile.context_tokens(&self.config)
                })
                .clamp(1024, 32_768);
            if !self.config.bonsai_enabled
                || !self.config.prism_url_is_loopback()
                || !output
                    .local_profile()
                    .is_some_and(|profile| profile.uses_prism())
                || self.supervisor.is_none()
                || !input.temperature.is_finite()
                || input.temperature < 0.0
                || input.max_tokens == 0
                || u64::from(input.context_tokens) > max_ctx
                || input.max_tokens > input.context_tokens
                || input.allow_tools && !matches!(input.role.as_str(), "answer" | "tool_verify")
            {
                return Err(DriverError::InvalidInput);
            }
            let messages = messages(&input)?;
            let mut body = json!({
                "model": output.local_profile().and_then(|profile| profile.runtime_alias()).ok_or(DriverError::InvalidInput)?,
                "messages": messages,
                "temperature": input.temperature,
                "max_tokens": input.max_tokens,
                "repeat_penalty": 1.1,
                "presence_penalty": 0.15,
                "stream": true,
                "stream_options": {"include_usage": true},
                "chat_template_kwargs": {"enable_thinking": false},
                "continue_final_message": input.prefix.is_some(),
                "add_generation_prompt": input.prefix.is_none(),
            });
            if input.allow_tools {
                let mut schema_opts = input.tool_schema_options;
                schema_opts.decisions = input.allow_decisions;
                body["tools"] = if output.capability_profile().compact_tool_schemas
                    && self.config.bench_ablation.compact_tool_schemas
                {
                    crate::domain::models::tools::compact_provider_definitions_with_options(
                        schema_opts,
                    )
                } else {
                    crate::domain::models::tools::provider_definitions_with_options(schema_opts)
                };
                // The output journal and CLI authorize one exact pending call at a time.
                body["parallel_tool_calls"] = json!(false);
            }
            // Installed Prism cannot stream tool calls with log probabilities.
            let probabilities = input.role == "answer" && !input.allow_tools;
            if probabilities {
                body["logprobs"] = json!(true);
                body["top_logprobs"] = json!(crate::domain::models::inspection::ALTERNATIVES);
            }
            let _ = events.send(DriverEvent::Waiting);
            let started_at = Utc::now();
            let start = Instant::now();
            let permit = match existing_permit {
                Some(permit) => permit,
                None => tokio::select! {
                    biased;
                    _ = cancelled(&mut cancel) => return Err(DriverError::Cancelled),
                    p = self.queue.acquire(output.actor.clone(), output.output_id) => p.map_err(DriverError::Queue)?,
                },
            };
            let keep_alive_policy = parse_keep_alive_policy(&self.config.ollama_keep_alive);
            let activity = self.idle.enter(
                self.queue.clone(),
                self.supervisor.as_ref().map(std::sync::Arc::clone),
            );
            drop(self.idle.gate.lock().await);
            let profile = output.local_profile().ok_or(DriverError::InvalidInput)?;
            if let Some(supervisor) = &self.supervisor {
                let alias = match profile.runtime_alias() {
                    Some(alias) => alias,
                    None => {
                        activity.mark_handled();
                        return Err(DriverError::InvalidInput);
                    }
                };
                let _ = events.send(DriverEvent::ModelLoading {
                    model: alias.into(),
                });
                if let Err(err) = supervisor.ensure(&self.config, profile, &mut cancel).await {
                    tracing::warn!(?err, role = %input.role, "Prism runtime did not start for the model request");
                    activity.mark_handled();
                    return Err(err);
                }
            }
            let expected_alias = match profile.runtime_alias() {
                Some(alias) => alias,
                None => {
                    activity.mark_handled();
                    return Err(DriverError::InvalidInput);
                }
            };
            let expected_file = match profile.artifact_filename() {
                Some(file) => file,
                None => {
                    activity.mark_handled();
                    return Err(DriverError::InvalidInput);
                }
            };
            let ready = tokio::time::timeout(
                std::time::Duration::from_secs(120),
                wait_for_ready(
                    &self.client,
                    &self.config.prism_url,
                    self.supervisor.as_deref(),
                    profile,
                    expected_alias,
                    expected_file,
                    input.context_tokens,
                    &mut cancel,
                ),
            )
            .await
            .unwrap_or(Err(DriverError::Ollama));
            if let Err(error) = ready {
                tracing::warn!(?error, role = %input.role, "Prism was not ready for the model request");
                activity.mark_handled();
                if let Some(supervisor) = &self.supervisor {
                    stop_owned_runtime(&self.idle, supervisor, None).await?;
                }
                return Err(error);
            }
            let ready_ms = start.elapsed().as_millis() as u64;
            let _ = events.send(DriverEvent::ModelReady {
                model: expected_alias.into(),
                load_ms: ready_ms,
            });
            let mut body = body;
            let generated_result: Result<GeneratedAnswer, DriverError> = async {
                let mut request_probabilities = probabilities;
                let mut response = tokio::select! {
                    biased;
                    _ = cancelled(&mut cancel) => return Err(DriverError::Cancelled),
                    response = self.client.post(format!("{}/v1/chat/completions", self.config.prism_url.trim_end_matches('/'))).json(&body).send() => response.map_err(|_| DriverError::Ollama)?,
                };
                if !response.status().is_success() {
                    let status = response.status();
                    let error_value = match read_limited_json(response, 16 * 1024, &mut cancel).await {
                        Ok(value) => Some(value),
                        Err(DriverError::Cancelled) => return Err(DriverError::Cancelled),
                        Err(_) => None,
                    };
                    let error = error_value
                        .and_then(|v| {
                            v.pointer("/error/message")
                                .and_then(Value::as_str)
                                .map(str::to_ascii_lowercase)
                        })
                        .unwrap_or_default();
                    let unsupported_logprobs = status.is_client_error()
                        && error.contains("logprob")
                        && [
                            "unsupported",
                            "not supported",
                            "unknown",
                            "invalid",
                            "not implemented",
                        ]
                        .iter()
                        .any(|w| error.contains(w));
                    if !request_probabilities || !unsupported_logprobs {
                        tracing::warn!(
                            status = status.as_u16(),
                            role = %input.role,
                            error = %error.chars().take(300).collect::<String>(),
                            "Prism refused the model request"
                        );
                        return Err(DriverError::Ollama);
                    }
                    request_probabilities = false;
                    body.as_object_mut()
                        .expect("request object")
                        .remove("logprobs");
                    body.as_object_mut()
                        .expect("request object")
                        .remove("top_logprobs");
                    response = tokio::select! {
                        biased;
                        _ = cancelled(&mut cancel) => return Err(DriverError::Cancelled),
                        response = self.client.post(format!("{}/v1/chat/completions", self.config.prism_url.trim_end_matches('/'))).json(&body).send() => response.map_err(|_| DriverError::Ollama)?,
                    };
                    if !response.status().is_success() {
                        return Err(DriverError::Ollama);
                    }
                }
                #[cfg(test)]
                let prefix_diagnostic = input.prefix.is_some()
                    && std::env::var_os("CORTEX_TEST_CAPTURE_PRISM_PREFIX_SSE").is_some();
                #[cfg(test)]
                let mut diagnostic_sse = Vec::new();
                #[cfg(test)]
                let mut diagnostic_sse_truncated = false;
                let mut stream = response.bytes_stream();
                let mut buffer = Vec::new();
                let mut text = String::new();
                let mut first_ms = None;
                let mut prompt_tokens = None;
                let mut completion_tokens = None;
                let mut tokens_per_second = None;
                let mut inspection = crate::domain::models::inspection::InspectionCapture::default();
                let mut calls = BTreeMap::<u64, (String, String, String)>::new();
                let mut done = false;
                let mut finish_seen = false;
                let mut stream_error = None;
                while !done && stream_error.is_none() {
                    let next = tokio::select! {
                        biased;
                        _ = cancelled(&mut cancel) => {
                            stream_error = Some(DriverError::Cancelled);
                            break;
                        },
                        next = stream.next() => next,
                    };
                    let Some(chunk) = next else { break };
                    let chunk = match chunk {
                        Ok(chunk) => chunk,
                        Err(_) => {
                            stream_error = Some(DriverError::Ollama);
                            break;
                        }
                    };
                    #[cfg(test)]
                    if prefix_diagnostic {
                        const DIAGNOSTIC_LIMIT: usize = 64 * 1024;
                        let remaining = DIAGNOSTIC_LIMIT.saturating_sub(diagnostic_sse.len());
                        let keep = remaining.min(chunk.len());
                        diagnostic_sse.extend_from_slice(&chunk[..keep]);
                        diagnostic_sse_truncated |= keep < chunk.len();
                    }
                    buffer.extend_from_slice(&chunk);
                    if buffer.len() > MAX_FRAME_BYTES {
                        stream_error = Some(DriverError::Ollama);
                        break;
                    }
                    while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                        let line: Vec<u8> = buffer.drain(..=end).collect();
                        let line = line.strip_prefix(b"data: ").unwrap_or(&line);
                        let line = line.trim_ascii();
                        if line.is_empty() {
                            continue;
                        }
                        if line == b"[DONE]" {
                            done = true;
                            break;
                        }
                        let frame: Value = match serde_json::from_slice(line) {
                            Ok(frame) => frame,
                            Err(_) => {
                                stream_error = Some(DriverError::Ollama);
                                break;
                            }
                        };
                        if let Some(usage) = frame.get("usage") {
                            prompt_tokens = usage
                                .get("prompt_tokens")
                                .and_then(Value::as_u64)
                                .or(prompt_tokens);
                            completion_tokens = usage
                                .get("completion_tokens")
                                .and_then(Value::as_u64)
                                .or(completion_tokens);
                        }
                        if let Some(timings) = frame.get("timings") {
                            tokens_per_second = validated_decode_rate(timings, completion_tokens)
                                .or(tokens_per_second);
                        }
                        if let Some(choice) = frame
                            .get("choices")
                            .and_then(Value::as_array)
                            .and_then(|c| c.first())
                        {
                            let delta = choice.get("delta").unwrap_or(&Value::Null);
                            if input.role == "answer" {
                                inspection.push(
                                    choice.pointer("/logprobs/content"),
                                    input.max_tokens as usize,
                                );
                            }
                            if let Some(content) = delta
                                .get("content")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                first_ms.get_or_insert(start.elapsed().as_millis() as u64);
                                text.push_str(content);
                                let _ = events.send(DriverEvent::Token {
                                    role: input.role.clone(),
                                    text: content.into(),
                                });
                            }
                            if let Some(fragments) = delta.get("tool_calls").and_then(Value::as_array) {
                                for fragment in fragments {
                                    let index =
                                        fragment.get("index").and_then(Value::as_u64).unwrap_or(0);
                                    let entry = calls.entry(index).or_default();
                                    first_ms.get_or_insert(start.elapsed().as_millis() as u64);
                                    if let Some(id) = fragment.get("id").and_then(Value::as_str) {
                                        entry.0.push_str(id);
                                    }
                                    if let Some(name) =
                                        fragment.pointer("/function/name").and_then(Value::as_str)
                                    {
                                        entry.1.push_str(name);
                                    }
                                    if let Some(args) = fragment
                                        .pointer("/function/arguments")
                                        .and_then(Value::as_str)
                                    {
                                        entry.2.push_str(args);
                                    }
                                }
                            }
                            finish_seen |= choice.get("finish_reason").is_some_and(|r| !r.is_null());
                        }
                    }
                }
                if stream_error.is_none()
                    && (!done || !finish_seen || !buffer.iter().all(u8::is_ascii_whitespace))
                {
                    stream_error = Some(DriverError::Ollama);
                }
                #[cfg(test)]
                if prefix_diagnostic {
                    let request_body_sha256 = {
                        use sha2::Digest;
                        let digest = sha2::Sha256::digest(body.to_string().as_bytes());
                        digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
                    };
                    let mut safe_request = body.clone();
                    if let Some(safe_messages) = safe_request
                        .get_mut("messages")
                        .and_then(Value::as_array_mut)
                    {
                        for message in safe_messages {
                            let role = message.get("role").and_then(Value::as_str);
                            if role == Some("system")
                                && let Some(content) = message.get_mut("content")
                            {
                                let byte_len = content
                                    .as_str()
                                    .map(str::len)
                                    .unwrap_or_else(|| content.to_string().len());
                                *content = Value::String(format!("<redacted:{byte_len} bytes>"));
                            }
                        }
                    }
                    eprintln!(
                        "PRISM_PREFIX_DIAGNOSTIC {}",
                        json!({
                            "request_redacted": safe_request,
                            "request_body_sha256": request_body_sha256,
                            "raw_sse_utf8": String::from_utf8_lossy(&diagnostic_sse),
                            "raw_sse_truncated": diagnostic_sse_truncated,
                            "saw_done": done,
                            "saw_finish_reason": finish_seen,
                            "visible_text_bytes": text.len(),
                            "completion_tokens": completion_tokens,
                            "first_visible_content_ms": first_ms,
                            "stream_error": stream_error.as_ref().map(|error| format!("{error:?}")),
                        })
                    );
                }
                let mut recoverable_tool_error = false;
                let (tool_request, tool_error) = if stream_error.is_some() {
                    (None, None)
                } else if calls.is_empty() {
                    if let Some((xml_name, xml_args, cleaned)) =
                        crate::domain::models::tools::extract_xml_tool_call(&text)
                    {
                        text = cleaned;
                        if !input.allow_tools {
                            (None, Some(DriverError::InvalidInput))
                        } else {
                            match crate::domain::models::tools::ToolRequest::from_provider_detailed(
                                &xml_name, &xml_args,
                            ) {
                                Ok(req) => (Some(req), None),
                                Err(val_err) => {
                                    tracing::warn!(
                                        tool_name = %xml_name,
                                        issue = %val_err.issue,
                                        "prism leaked <tool_call> failed validation"
                                    );
                                    let _ = events.send(DriverEvent::ToolValidationError(val_err));
                                    recoverable_tool_error = true;
                                    (None, Some(DriverError::InvalidInput))
                                }
                            }
                        }
                    } else {
                        (None, None)
                    }
                } else if !input.allow_tools {
                    (None, Some(DriverError::InvalidInput))
                } else {
                    if calls.len() > 1 {
                        tracing::warn!(
                            tool_calls = calls.len(),
                            "prism emitted multiple tool calls; selecting the first valid call"
                        );
                    }
                    let mut selected = None;
                    let mut first_validation_error = None;
                    for (_, (id, name, arguments)) in calls {
                        let _provider_call_id = id;
                        match crate::domain::models::tools::ToolRequest::from_provider_detailed(
                            &name,
                            &arguments,
                        ) {
                            Ok(req) => {
                                selected = Some(req);
                                break;
                            }
                            Err(val_err) => {
                                tracing::warn!(
                                    tool_name = %name,
                                    issue = %val_err.issue,
                                    "ignoring invalid tool call from prism"
                                );
                                if first_validation_error.is_none() {
                                    first_validation_error = Some(val_err);
                                }
                            }
                        }
                    }
                    match selected {
                        Some(request) => (Some(request), None),
                        None => {
                            if let Some(val_err) = first_validation_error {
                                let _ = events.send(DriverEvent::ToolValidationError(val_err));
                            }
                            recoverable_tool_error = true;
                            (None, Some(DriverError::InvalidInput))
                        }
                    }
                };
                Ok(GeneratedAnswer {
                    text,
                    first_ms,
                    prompt_tokens,
                    completion_tokens,
                    inspection,
                    tool_request,
                    probabilities: request_probabilities,
                    error: stream_error.or(tool_error),
                    recoverable_tool_error,
                    tokens_per_second,
                })
            }.await;
            let GeneratedAnswer {
                text,
                first_ms,
                prompt_tokens,
                completion_tokens,
                inspection,
                tool_request,
                probabilities,
                error,
                recoverable_tool_error,
                tokens_per_second,
            } = match generated_result {
                Ok(generated) => generated,
                Err(error) => {
                    tracing::warn!(?error, role = %input.role, "Prism model request failed");
                    activity.mark_handled();
                    if let Some(supervisor) = &self.supervisor {
                        stop_owned_runtime(&self.idle, supervisor, None).await?;
                    }
                    return Err(error);
                }
            };
            let mut error = error;
            let mut stopped_on_error = false;
            if error.is_some()
                && !recoverable_tool_error
                && let Some(supervisor) = &self.supervisor
            {
                stopped_on_error = true;
                if stop_owned_runtime(&self.idle, supervisor, None)
                    .await
                    .is_err()
                {
                    error = Some(DriverError::Ollama);
                }
            }
            let finished_at = Utc::now();
            let tool_text = tool_request
                .as_ref()
                .map(|request| request.arguments.to_string())
                .unwrap_or_default();
            let in_count = prompt_tokens.unwrap_or_else(|| {
                self.config
                    .estimate_tokens(&input.system)
                    .saturating_add(self.config.estimate_tokens(&input.prompt))
                    .saturating_add(self.config.chat_template_token_reserve)
            });
            let out_count = completion_tokens.unwrap_or_else(|| {
                self.config
                    .estimate_tokens(&text)
                    .saturating_add(self.config.estimate_tokens(&tool_text))
            });
            let usage_measured = prompt_tokens.is_some() && completion_tokens.is_some();
            let usage = ModelCall {
                provider_cost_nanodollars: None,
                images: Some(0),
                audio: None,
                role: input.role.clone(),
                model: output.model_id().into(),
                input_tokens: in_count,
                output_tokens: out_count,
                time_to_first_token_ms: first_ms,
                total_ms: start.elapsed().as_millis() as u64,
                started_at,
                finished_at,
            };
            let permit_result = permit
                .finish(
                    Usage {
                        input: in_count,
                        output: out_count,
                        images: 0,
                        audio: 0,
                    },
                    finished_at,
                )
                .await
                .map_err(|_| {
                    DriverError::Queue(crate::domain::models::usage::QueueError::ServerFault)
                });
            let (remaining, target_epoch) = activity.finish();
            let idle_result = if !stopped_on_error && remaining == 0 {
                finish_idle_lifecycle(
                    keep_alive_policy,
                    target_epoch,
                    std::sync::Arc::clone(&self.idle),
                    self.queue.clone(),
                    self.supervisor.as_ref().map(std::sync::Arc::clone),
                )
                .await
            } else {
                Ok(())
            };
            permit_result?;
            idle_result?;
            let inspection = (input.role == "answer")
                .then(|| inspection.finish(output.model_id(), &text, probabilities));
            Ok(CallOutcome {
                inspection,
                text,
                usage,
                usage_measured,
                error,
                load_ms: ready_ms,
                tokens_per_second,
                tool_request,
            })
        })
    }
}

impl ModelDriver for Prism {
    fn call<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        cancel: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        self.call_inner(output, input, events, cancel, None)
    }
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

async fn read_limited_json(
    response: reqwest::Response,
    limit: usize,
    cancel: &mut watch::Receiver<bool>,
) -> Result<Value, DriverError> {
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancelled(cancel) => return Err(DriverError::Cancelled),
            next = stream.next() => next,
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.map_err(|_| DriverError::Ollama)?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(DriverError::Ollama);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| DriverError::Ollama)
}

async fn readiness_json(
    client: &reqwest::Client,
    url: String,
    cancel: &mut watch::Receiver<bool>,
) -> Result<Option<Value>, DriverError> {
    let response = tokio::select! {
        biased;
        _ = cancelled(cancel) => return Err(DriverError::Cancelled),
        response = client.get(url).send() => match response {
            Ok(response) => response,
            // Refused, timed out or closed without a response: the runtime
            // is starting or stopping, so it is not ready yet. The caller
            // retries within its readiness limit and checks the unit each time.
            Err(error) if !error.is_builder() => return Ok(None),
            Err(_) => {
                tracing::warn!("Prism readiness failed: the status request failed");
                return Err(DriverError::Ollama);
            }
        },
    };
    if response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        return Ok(None);
    }
    if !response.status().is_success() {
        tracing::warn!(
            status = response.status().as_u16(),
            "Prism readiness failed: the status request was refused"
        );
        return Err(DriverError::Ollama);
    }
    read_limited_json(response, 64 * 1024, cancel)
        .await
        .map(Some)
}

#[allow(clippy::too_many_arguments)] // Keep the pinned identity, limits, and cancellation inputs explicit.
async fn wait_for_ready(
    client: &reqwest::Client,
    base: &str,
    supervisor: Option<&dyn PrismProcessControl>,
    profile: crate::domain::models::model_profile::ModelProfile,
    expected_alias: &str,
    expected_file: &str,
    context_tokens: u32,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(), DriverError> {
    let base = base.trim_end_matches('/');
    loop {
        if let Some(supervisor) = supervisor
            && !supervisor.is_running(profile).await?
        {
            tracing::warn!("Prism readiness failed: the supervised runtime is not running");
            return Err(DriverError::Ollama);
        }
        let Some(props) = readiness_json(client, format!("{base}/props"), cancel).await? else {
            tokio::select! {
                biased;
                _ = cancelled(cancel) => return Err(DriverError::Cancelled),
                _ = tokio::time::sleep(std::time::Duration::from_millis(150)) => continue,
            }
        };
        let model_path = props.get("model_path").and_then(Value::as_str);
        if !model_path.is_some_and(|path| path.ends_with(expected_file)) {
            tracing::warn!("Prism readiness failed: another model file is loaded");
            return Err(DriverError::Ollama);
        }
        let context_ready = props
            .pointer("/default_generation_settings/n_ctx")
            .and_then(Value::as_u64)
            .is_some_and(|ctx| ctx >= u64::from(context_tokens));
        if !context_ready {
            tokio::select! {
                biased;
                _ = cancelled(cancel) => return Err(DriverError::Cancelled),
                _ = tokio::time::sleep(std::time::Duration::from_millis(150)) => continue,
            }
        }
        let Some(models) = readiness_json(client, format!("{base}/v1/models"), cancel).await?
        else {
            tokio::select! {
                biased;
                _ = cancelled(cancel) => return Err(DriverError::Cancelled),
                _ = tokio::time::sleep(std::time::Duration::from_millis(150)) => continue,
            }
        };
        let data = models
            .pointer("/data")
            .and_then(Value::as_array)
            .ok_or(DriverError::Ollama)?;
        if data.is_empty() {
            tokio::select! {
                biased;
                _ = cancelled(cancel) => return Err(DriverError::Cancelled),
                _ = tokio::time::sleep(std::time::Duration::from_millis(150)) => continue,
            }
        }
        if !data
            .iter()
            .any(|model| model.get("id").and_then(Value::as_str) == Some(expected_alias))
        {
            tracing::warn!("Prism readiness failed: the model alias is missing");
            return Err(DriverError::Ollama);
        }
        if let Some(supervisor) = supervisor
            && !supervisor.is_running(profile).await?
        {
            tracing::warn!("Prism readiness failed: the supervised runtime is not running");
            return Err(DriverError::Ollama);
        }
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::{
        identity::Caller,
        model_profile::ModelProfile,
        usage::{CallUsage, LedgerUnavailable, Share, WaitingCall},
    };
    use chrono::{DateTime, Utc};
    use std::sync::Arc;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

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

    struct FakeProcessControl {
        stops: std::sync::atomic::AtomicUsize,
    }
    impl PrismProcessControl for FakeProcessControl {
        fn ensure<'a>(
            &'a self,
            _: &'a Config,
            _: ModelProfile,
            _: &'a mut watch::Receiver<bool>,
        ) -> Pending<'a, Result<(), DriverError>> {
            Box::pin(async { Ok(()) })
        }
        fn stop<'a>(&'a self) -> Pending<'a, Result<(), DriverError>> {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
        }
        fn is_running<'a>(&'a self, _: ModelProfile) -> Pending<'a, Result<bool, DriverError>> {
            Box::pin(async { Ok(true) })
        }
    }

    async fn request(stream: &mut TcpStream) -> (String, Vec<u8>) {
        let mut bytes = Vec::new();
        let mut buf = [0; 2048];
        let header_end = loop {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0);
            bytes.extend_from_slice(&buf[..n]);
            if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]).to_string();
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        while bytes.len() < header_end + content_length {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0);
            bytes.extend_from_slice(&buf[..n]);
        }
        (
            headers,
            bytes[header_end..header_end + content_length].to_vec(),
        )
    }

    async fn reply(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        stream.shutdown().await.unwrap();
    }

    fn input() -> CallInput {
        CallInput {
            role: "answer".into(),
            system: "system".into(),
            conversation_history: vec![],
            prompt: "prompt".into(),
            images: vec![],
            temperature: 0.0,
            max_tokens: 128,
            context_tokens: 8192,
            prefix: None,
            allow_tools: false,
            allow_decisions: false,
            tool_schema_options: Default::default(),
            tool_history: vec![],
        }
    }

    fn test_output() -> OutputModel {
        OutputModel::for_profile(
            &Caller {
                app_id: "test".into(),
                user_id: Some("user".into()),
                is_admin: false,
            },
            uuid::Uuid::now_v7(),
            ModelProfile::Bonsai25Official,
            false,
        )
    }

    async fn driver(base: String) -> (Prism, Arc<EmptyLedger>) {
        let ledger = Arc::new(EmptyLedger);
        let queue = Scheduler::new(ledger.clone());
        let config = Config {
            prism_url: base,
            bonsai_enabled: true,
            ..Config::default()
        };
        let supervisor = Arc::new(FakeProcessControl {
            stops: std::sync::atomic::AtomicUsize::new(0),
        });
        (Prism::managed(config, queue, supervisor), ledger)
    }

    #[tokio::test]
    async fn requests_serial_tool_calls_without_unsupported_stream_logprobs() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (prism, _) = driver(format!("http://{}", listener.local_addr().unwrap())).await;
        let server = tokio::spawn(async move {
            for index in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (headers, body) = request(&mut stream).await;
                match index {
                    0 => reply(&mut stream, "200 OK", "application/json", br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf","default_generation_settings":{"n_ctx":8192}}"#).await,
                    1 => reply(&mut stream, "200 OK", "application/json", br#"{"data":[{"id":"bonsai25-official"}]}"#).await,
                    _ => {
                        assert!(headers.starts_with("POST /v1/chat/completions "));
                        let body: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(body["parallel_tool_calls"], false);
                        assert!(body["tools"].as_array().is_some_and(|tools| tools.len() == 7));
                        assert!(body.get("repeat_penalty").is_some());
                        assert!(body.get("presence_penalty").is_some());
                        assert!(body.get("logprobs").is_none());
                        assert!(body.get("top_logprobs").is_none());
                        let frames = [
                            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"provider-id","function":{"name":"view_file","arguments":"{\"path\":"}}]},"finish_reason":null}]}),
                            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"calc.py\"}"}}]},"finish_reason":"tool_calls"}]}),
                            json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5}}),
                        ];
                        let mut wire=frames.iter().map(|frame|format!("data: {frame}\n\n")).collect::<String>();
                        wire.push_str("data: [DONE]\n\n");
                        reply(&mut stream,"200 OK","text/event-stream",wire.as_bytes()).await;
                    }
                }
            }
        });
        let mut call = input();
        call.allow_tools = true;
        call.role = "tool_verify".into();
        let (tx, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            prism.call(&test_output(), call, tx, cancel),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(outcome.error.is_none());
        let request = outcome.tool_request.unwrap();
        assert_eq!(
            request.name,
            crate::domain::models::tools::ToolName::ViewFile
        );
        assert_eq!(
            request.arguments,
            json!({"path":"calc.py", "start_line":null, "end_line":null})
        );
        assert!(outcome.usage_measured);
        server.await.unwrap();
    }

    #[test]
    fn validated_decode_rate_matches_pinned_server_decode_steps() {
        let recorded = json!({
            "predicted_n": 5,
            "predicted_ms": 113.603,
            "predicted_per_second": 35.210337755,
        });
        assert_eq!(
            validated_decode_rate(&recorded, Some(5)),
            Some(35.210337755),
            "llama.cpp throughput uses n_gen - 1 decode steps"
        );

        let two_tokens = json!({
            "predicted_n": 2,
            "predicted_ms": 100.0,
            "predicted_per_second": 10.0,
        });
        assert_eq!(validated_decode_rate(&two_tokens, Some(2)), Some(10.0));

        for predicted_n in [0, 1] {
            let no_decode_steps = json!({
                "predicted_n": predicted_n,
                "predicted_ms": 100.0,
                "predicted_per_second": 10.0,
            });
            assert_eq!(
                validated_decode_rate(&no_decode_steps, Some(predicted_n)),
                None,
                "throughput is unavailable with no decode steps, not fabricated as zero"
            );
        }

        let old_incorrect_rate = json!({
            "predicted_n": 5,
            "predicted_ms": 113.603,
            "predicted_per_second": 44.012,
        });
        assert_eq!(
            validated_decode_rate(&old_incorrect_rate, Some(5)),
            None,
            "do not widen tolerance to accept the completion-token rate"
        );
        assert_eq!(validated_decode_rate(&recorded, Some(4)), None);
        assert_eq!(
            validated_decode_rate(
                &json!({"predicted_n": 2, "predicted_ms": 0.0, "predicted_per_second": 10.0}),
                Some(2)
            ),
            None
        );
    }

    #[tokio::test]
    async fn waits_for_usage_after_finish_reason_and_reassembles_sse_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (prism, _ledger) = driver(base).await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut tx = Some(tx);
        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                for request_index in 0..3 {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let (headers, request_body) = request(&mut stream).await;
                    assert!(!headers.to_ascii_lowercase().contains("authorization:"));
                    let path = headers.lines().next().unwrap().to_string();
                    if request_index == 0 {
                        assert!(path.contains("/props"));
                        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        reply(&mut stream, "200 OK", "application/json", br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf","default_generation_settings":{"n_ctx":8192}}"#).await;
                    } else if request_index == 1 {
                        assert!(path.contains("/v1/models"));
                        reply(
                            &mut stream,
                            "200 OK",
                            "application/json",
                            br#"{"data":[{"id":"bonsai25-official"}]}"#,
                        )
                        .await;
                    } else {
                        let body: Value = serde_json::from_slice(&request_body).unwrap();
                        let assertions = body["chat_template_kwargs"]["enable_thinking"] == false
                            && body["logprobs"] == true
                            && body["continue_final_message"] == (attempt == 0)
                            && body["add_generation_prompt"] == (attempt != 0)
                            && body["messages"][0]["role"] == "system"
                            && if attempt == 0 {
                                body["messages"][2]["role"] == "assistant"
                                    && body["messages"][2]["content"] == "saved prefix"
                            } else {
                                true
                            };
                        if let Some(tx) = tx.take() {
                            let _ = tx.send(assertions);
                        }
                        let logprobs = if attempt == 1 {
                            json!({"content":"malformed"})
                        } else {
                            json!({"content":[{"token":if attempt==0{"ok"}else{"x"},"logprob":-0.01,"top_logprobs":[{"token":if attempt==0{"ok"}else{"x"},"logprob":-0.01}]}]})
                        };
                        let content = if attempt == 0 { "ok" } else { "x" };
                        let timings = if attempt == 1 {
                            json!({"predicted_n":2,"predicted_ms":0.0,"predicted_per_second":20.0})
                        } else {
                            json!({"predicted_n":2,"predicted_ms":100.0,"predicted_per_second":10.0})
                        };
                        let frames = [
                            format!(
                                "data: {}\n\n",
                                json!({"choices":[{"delta":{"content":content},"logprobs":logprobs,"finish_reason":null}]})
                            ),
                            format!(
                                "data: {}\n\n",
                                json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
                            ),
                            format!(
                                "data: {}\n\n",
                                json!({"choices":[],"usage":{"prompt_tokens":13,"completion_tokens":2},"timings":timings})
                            ),
                        ];
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                        stream.write_all(head.as_bytes()).await.unwrap();
                        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                        for frame in frames {
                            stream.write_all(frame.as_bytes()).await.unwrap();
                            stream.flush().await.unwrap();
                        }
                        if attempt != 2 {
                            stream.write_all(b"data: [DONE]\n\n").await.unwrap();
                        }
                        stream.shutdown().await.unwrap();
                    }
                }
            }
        });
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let mut prefixed_input = input();
        prefixed_input.prefix = Some("saved prefix".into());
        let outcome = prism
            .call(&output, prefixed_input, events, cancel)
            .await
            .unwrap();
        assert!(rx.await.unwrap());
        assert_eq!(outcome.text, "ok");
        assert_eq!(outcome.usage.input_tokens, 13);
        assert_eq!(outcome.usage.output_tokens, 2);
        assert!(outcome.usage_measured);
        assert!(
            outcome.load_ms < outcome.usage.total_ms,
            "load time ends at readiness, before the intentionally delayed generation"
        );
        assert_eq!(
            outcome.tokens_per_second,
            Some(10.0),
            "decode rate comes from the bounded final timing frame"
        );
        let inspection = outcome.inspection.unwrap();
        assert!(inspection.matches("ok"));
        assert_eq!(inspection.tokens.len(), 1);
        assert_eq!(inspection.tokens[0].logprob, -0.01);
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let malformed = prism.call(&output, input(), events, cancel).await.unwrap();
        assert_eq!(
            malformed.inspection.unwrap().reason.as_deref(),
            Some("invalid_data")
        );
        assert_eq!(
            malformed.tokens_per_second, None,
            "invalid provider timing is unavailable"
        );
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let truncated = prism.call(&output, input(), events, cancel).await.unwrap();
        assert_eq!(truncated.text, "x");
        assert_eq!(truncated.error, Some(DriverError::Ollama));
        assert_eq!(truncated.usage.input_tokens, 13);
        assert_eq!(truncated.usage.output_tokens, 2);
        assert!(truncated.usage_measured);
        assert_eq!(truncated.tokens_per_second, Some(10.0));
        assert!(truncated.tool_request.is_none());
        let partial_inspection = truncated.inspection.unwrap();
        assert_eq!(partial_inspection.tokens.len(), 1);
        assert_eq!(partial_inspection.tokens[0].bytes, b"x");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn readiness_retries_delayed_bind_and_loading_503() {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = reserved.local_addr().unwrap();
        drop(reserved);
        let base = format!("http://{address}");
        let (prism, _ledger) = driver(base.clone()).await;
        let server = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            let listener = TcpListener::bind(address).await.unwrap();
            let (mut first, _) = listener.accept().await.unwrap();
            let (headers, _) = request(&mut first).await;
            assert!(headers.lines().next().unwrap().contains("/props"));
            reply(
                &mut first,
                "503 Service Unavailable",
                "application/json",
                b"{}",
            )
            .await;

            let (mut props, _) = listener.accept().await.unwrap();
            let (headers, _) = request(&mut props).await;
            assert!(headers.lines().next().unwrap().contains("/props"));
            reply(&mut props, "200 OK", "application/json", br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf","default_generation_settings":{"n_ctx":8192}}"#).await;

            let (mut models, _) = listener.accept().await.unwrap();
            let (headers, _) = request(&mut models).await;
            assert!(headers.lines().next().unwrap().contains("/v1/models"));
            reply(
                &mut models,
                "200 OK",
                "application/json",
                br#"{"data":[{"id":"bonsai25-official"}]}"#,
            )
            .await;
        });
        let (_cancel_tx, mut cancel) = watch::channel(false);
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            wait_for_ready(
                &prism.client,
                &base,
                None,
                ModelProfile::Bonsai25Official,
                "bonsai25-official",
                "bonsai25-official-PTQ1_0-mtp.gguf",
                8192,
                &mut cancel,
            ),
        )
        .await
        .expect("bounded readiness")
        .unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn loopback_readiness_is_unauthenticated() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (headers, _) = request(&mut stream).await;
            assert!(!headers.to_ascii_lowercase().contains("authorization:"));
            reply(
                &mut stream,
                "200 OK",
                "application/json",
                br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf"}"#,
            )
            .await;
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let (_cancel_tx, mut cancel) = watch::channel(false);
        let result = readiness_json(&client, format!("{base}/props"), &mut cancel).await;
        assert_eq!(
            result.unwrap().unwrap()["model_path"],
            "/weights/bonsai25-official-PTQ1_0-mtp.gguf"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn readiness_retries_a_status_request_that_a_stopping_runtime_closed() {
        // Prism stops when idle and starts again on demand. A status request
        // on a connection that the old process closes gets no response; that
        // is "not ready yet", not a failed model call (1012).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = request(&mut stream).await;
            drop(stream);
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let (_cancel_tx, mut cancel) = watch::channel(false);
        let result = readiness_json(&client, format!("{base}/props"), &mut cancel).await;
        assert!(matches!(result, Ok(None)), "{result:?}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_holds_scheduler_until_owned_runtime_stop_finishes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let ledger = Arc::new(EmptyLedger);
        let queue = Scheduler::new(ledger);
        let config = Config {
            prism_url: base,
            bonsai_enabled: true,
            ..Config::default()
        };
        let process = Arc::new(FakeProcessControl {
            stops: std::sync::atomic::AtomicUsize::new(0),
        });
        let prism = Arc::new(Prism::managed(config, queue.clone(), process.clone()));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let mut started_tx = Some(started_tx);
        let server = tokio::spawn(async move {
            for index in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (headers, _) = request(&mut stream).await;
                let path = headers.lines().next().unwrap().to_string();
                if index == 0 {
                    assert!(path.contains("/props"));
                    reply(&mut stream, "200 OK", "application/json", br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf","default_generation_settings":{"n_ctx":8192}}"#).await;
                } else if index == 1 {
                    assert!(path.contains("/v1/models"));
                    reply(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"data":[{"id":"bonsai25-official"}]}"#,
                    )
                    .await;
                } else {
                    assert!(path.contains("/v1/chat/completions"));
                    if let Some(started_tx) = started_tx.take() {
                        let _ = started_tx.send(());
                    }
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"logprobs\":{\"content\":[{\"token\":\"partial\",\"logprob\":-0.1,\"top_logprobs\":[]}]},\"finish_reason\":null}]}\n\n").await.unwrap();
                    stream.flush().await.unwrap();
                    let mut buffer = [0; 16];
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        stream.read(&mut buffer),
                    )
                    .await;
                }
            }
        });
        let output = test_output();
        let permit = queue
            .acquire(output.actor.clone(), output.output_id)
            .await
            .unwrap();
        let (events, mut event_rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel) = watch::channel(false);
        let call = {
            let prism = prism.clone();
            tokio::spawn(async move {
                prism
                    .call_with_permit(&output, input(), events, cancel, permit)
                    .await
            })
        };
        started_rx.await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                loop {
                    if matches!(event_rx.recv().await, Some(DriverEvent::Token { .. })) {
                        break;
                    }
                }
            })
            .await
            .is_ok()
        );
        let next_queue = queue.clone();
        let mut next = tokio::spawn(async move {
            next_queue
                .acquire("next-job".into(), uuid::Uuid::now_v7())
                .await
        });
        cancel_tx.send(true).unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut next)
                .await
                .is_err()
        );
        let partial = tokio::time::timeout(std::time::Duration::from_secs(2), call)
            .await
            .unwrap()
            .unwrap()
            .expect("partial output is preserved on cancellation");
        assert_eq!(partial.text, "partial");
        assert_eq!(partial.error, Some(DriverError::Cancelled));
        assert!(!partial.usage_measured);
        assert!(partial.tool_request.is_none());
        assert_eq!(partial.inspection.unwrap().tokens.len(), 1);
        assert_eq!(process.stops.load(std::sync::atomic::Ordering::SeqCst), 1);
        let next_permit = tokio::time::timeout(std::time::Duration::from_secs(1), &mut next)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop(next_permit);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn refuses_redirects_from_the_loopback_endpoint() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = request(&mut stream).await;
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/props\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let (prism, _ledger) = driver(base).await;
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        assert!(matches!(
            prism.call(&output, input(), events, cancel).await,
            Err(DriverError::Ollama)
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), target.accept())
                .await
                .is_err()
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_interrupts_a_stalled_readiness_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stalled, body_started) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = request(&mut stream).await;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{}").await.unwrap();
            stream.flush().await.unwrap();
            stalled.send(()).unwrap();
            let mut buffer = [0; 8];
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buffer))
                    .await;
        });
        let (prism, _ledger) = driver(base).await;
        let prism = Arc::new(prism);
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel) = watch::channel(false);
        let task = {
            let prism = prism.clone();
            tokio::spawn(async move { prism.call(&output, input(), events, cancel).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), body_started)
            .await
            .expect("readiness request should reach the stalled response")
            .unwrap();
        cancel_tx.send(true).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Err(DriverError::Cancelled)));
        server.await.unwrap();
    }

    #[test]
    fn parse_keep_alive_policy_distinguishes_zero_ttl_forever_and_invalid() {
        assert_eq!(parse_keep_alive_policy("0"), KeepAlivePolicy::Immediate);
        assert_eq!(parse_keep_alive_policy("0s"), KeepAlivePolicy::Immediate);
        assert_eq!(parse_keep_alive_policy("0m"), KeepAlivePolicy::Immediate);
        assert_eq!(
            parse_keep_alive_policy("2m"),
            KeepAlivePolicy::After(std::time::Duration::from_secs(120))
        );
        assert_eq!(
            parse_keep_alive_policy("45s"),
            KeepAlivePolicy::After(std::time::Duration::from_secs(45))
        );
        assert_eq!(
            parse_keep_alive_policy("50ms"),
            KeepAlivePolicy::After(std::time::Duration::from_millis(50))
        );
        assert_eq!(parse_keep_alive_policy("-1"), KeepAlivePolicy::Forever);
        assert_eq!(parse_keep_alive_policy("-1m"), KeepAlivePolicy::Forever);
        assert_eq!(parse_keep_alive_policy("forever"), KeepAlivePolicy::Forever);
        assert_eq!(parse_keep_alive_policy(""), KeepAlivePolicy::Invalid);
        assert_eq!(parse_keep_alive_policy("bad"), KeepAlivePolicy::Invalid);
    }

    struct FailingFinishLedger;

    impl crate::domain::models::usage::UsageLedger for FailingFinishLedger {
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
            Box::pin(async { Err(LedgerUnavailable) })
        }
        fn waiting<'a>(
            &'a self,
            _: Vec<WaitingCall>,
        ) -> Pending<'a, Result<(), LedgerUnavailable>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct ControllableProcessControl {
        stops: std::sync::atomic::AtomicUsize,
        fail_stop: std::sync::atomic::AtomicBool,
    }

    impl ControllableProcessControl {
        fn new(fail_stop: bool) -> Self {
            Self {
                stops: std::sync::atomic::AtomicUsize::new(0),
                fail_stop: std::sync::atomic::AtomicBool::new(fail_stop),
            }
        }
    }

    impl PrismProcessControl for ControllableProcessControl {
        fn ensure<'a>(
            &'a self,
            _: &'a Config,
            _: ModelProfile,
            _: &'a mut watch::Receiver<bool>,
        ) -> Pending<'a, Result<(), DriverError>> {
            Box::pin(async { Ok(()) })
        }
        fn stop<'a>(&'a self) -> Pending<'a, Result<(), DriverError>> {
            Box::pin(async move {
                self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.fail_stop.load(std::sync::atomic::Ordering::SeqCst) {
                    Err(DriverError::Ollama)
                } else {
                    Ok(())
                }
            })
        }
        fn is_running<'a>(&'a self, _: ModelProfile) -> Pending<'a, Result<bool, DriverError>> {
            Box::pin(async { Ok(true) })
        }
    }

    async fn spawn_ready_chat_server(stall_stream: bool) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for index in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (headers, _) = request(&mut stream).await;
                let path = headers.lines().next().unwrap().to_string();
                if index == 0 {
                    assert!(path.contains("/props"));
                    reply(&mut stream, "200 OK", "application/json", br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf","default_generation_settings":{"n_ctx":8192}}"#).await;
                } else if index == 1 {
                    assert!(path.contains("/v1/models"));
                    reply(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"data":[{"id":"bonsai25-official"}]}"#,
                    )
                    .await;
                } else {
                    assert!(path.contains("/v1/chat/completions"));
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"logprobs\":{\"content\":[{\"token\":\"ok\",\"logprob\":-0.1,\"top_logprobs\":[]}]},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":1}}\n\n",
                        )
                        .await
                        .unwrap();
                    if stall_stream {
                        stream.flush().await.unwrap();
                        let mut buf = [0; 8];
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            stream.read(&mut buf),
                        )
                        .await;
                    } else {
                        stream.write_all(b"data: [DONE]\n\n").await.unwrap();
                    }
                }
            }
        });
        (base, server)
    }

    #[tokio::test]
    async fn idle_stop_fires_only_when_epoch_remains_unchanged() {
        let state = Arc::new(IdleUnloadState::default());
        let ledger = Arc::new(EmptyLedger);
        let queue = Scheduler::new(ledger);
        let supervisor = Arc::new(ControllableProcessControl::new(false));
        let sup_dyn: Arc<dyn PrismProcessControl> = supervisor.clone();

        let g1 = state.enter(queue.clone(), Some(Arc::clone(&sup_dyn)));
        let (remaining, epoch1) = g1.finish();
        assert_eq!(remaining, 0);
        let _ = spawn_tracked_stop(
            std::time::Duration::from_millis(30),
            Some((epoch1, queue.clone())),
            Arc::clone(&state),
            Arc::clone(&sup_dyn),
        );

        let g2 = state.enter(queue.clone(), Some(Arc::clone(&sup_dyn)));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            supervisor.stops.load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        let (_, epoch2) = g2.finish();
        let _ = spawn_tracked_stop(
            std::time::Duration::from_millis(20),
            Some((epoch2, queue.clone())),
            Arc::clone(&state),
            sup_dyn,
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            supervisor.stops.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn managed_call_with_zero_keep_alive_unloads_after_response() {
        let (base, server) = spawn_ready_chat_server(false).await;
        let queue = Scheduler::new(Arc::new(EmptyLedger));
        let supervisor = Arc::new(ControllableProcessControl::new(false));
        let config = Config {
            prism_url: base,
            bonsai_enabled: true,
            ollama_keep_alive: "0".into(),
            ..Config::default()
        };
        let prism = Prism::managed(config, queue, supervisor.clone());
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let outcome = prism.call(&output, input(), events, cancel).await.unwrap();
        assert_eq!(outcome.text, "ok");
        assert_eq!(
            supervisor.stops.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert!(!prism.last_idle_stop_failed());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn managed_call_accounting_failure_still_executes_immediate_and_delayed_stop() {
        for (keep_alive, wait_ms) in [("0", 0u64), ("20ms", 60u64)] {
            let (base, server) = spawn_ready_chat_server(false).await;
            let queue = Scheduler::new(Arc::new(FailingFinishLedger));
            let supervisor = Arc::new(ControllableProcessControl::new(false));
            let config = Config {
                prism_url: base,
                bonsai_enabled: true,
                ollama_keep_alive: keep_alive.into(),
                ..Config::default()
            };
            let prism = Prism::managed(config, queue, supervisor.clone());
            let output = test_output();
            let (events, _rx) = mpsc::unbounded_channel();
            let (_cancel_tx, cancel) = watch::channel(false);
            let err = match prism.call(&output, input(), events, cancel).await {
                Ok(_) => panic!("managed call unexpectedly succeeded"),
                Err(err) => err,
            };
            assert_eq!(
                err,
                DriverError::Queue(crate::domain::models::usage::QueueError::ServerFault)
            );
            if wait_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            }
            assert_eq!(
                supervisor.stops.load(std::sync::atomic::Ordering::SeqCst),
                1
            );
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn managed_call_preserves_failed_stop_error_on_zero_and_detached_idle() {
        let (base_zero, server_zero) = spawn_ready_chat_server(false).await;
        let queue_zero = Scheduler::new(Arc::new(EmptyLedger));
        let sup_zero = Arc::new(ControllableProcessControl::new(true));
        let prism_zero = Prism::managed(
            Config {
                prism_url: base_zero,
                bonsai_enabled: true,
                ollama_keep_alive: "0s".into(),
                ..Config::default()
            },
            queue_zero,
            sup_zero.clone(),
        );
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let zero_err = match prism_zero.call(&output, input(), events, cancel).await {
            Ok(_) => panic!("zero-keep-alive managed call unexpectedly succeeded"),
            Err(err) => err,
        };
        assert_eq!(zero_err, DriverError::Ollama);
        assert!(prism_zero.last_idle_stop_failed());
        server_zero.await.unwrap();

        let (base_idle, server_idle) = spawn_ready_chat_server(false).await;
        let queue_idle = Scheduler::new(Arc::new(EmptyLedger));
        let sup_idle = Arc::new(ControllableProcessControl::new(true));
        let prism_idle = Prism::managed(
            Config {
                prism_url: base_idle,
                bonsai_enabled: true,
                ollama_keep_alive: "20ms".into(),
                ..Config::default()
            },
            queue_idle,
            sup_idle.clone(),
        );
        let (events2, _rx2) = mpsc::unbounded_channel();
        let (_cancel_tx2, cancel2) = watch::channel(false);
        assert!(
            prism_idle
                .call(&output, input(), events2, cancel2)
                .await
                .is_ok()
        );
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        assert_eq!(sup_idle.stops.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(prism_idle.last_idle_stop_failed());
        server_idle.await.unwrap();
    }

    #[tokio::test]
    async fn dropped_managed_call_future_cleans_up_owned_runtime() {
        let (base, server) = spawn_ready_chat_server(true).await;
        let queue = Scheduler::new(Arc::new(EmptyLedger));
        let supervisor = Arc::new(ControllableProcessControl::new(false));
        let prism = Arc::new(Prism::managed(
            Config {
                prism_url: base,
                bonsai_enabled: true,
                ollama_keep_alive: "2m".into(),
                ..Config::default()
            },
            queue,
            supervisor.clone(),
        ));
        let output = test_output();
        let (events, mut event_rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let mut fut = Box::pin(prism.call(&output, input(), events, cancel));
        tokio::select! {
            _ = &mut fut => panic!("stream unexpectedly finished early"),
            _ = async {
                while !matches!(event_rx.recv().await, Some(DriverEvent::Token { .. })) {}
            } => {}
        }
        drop(fut);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            supervisor.stops.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        server.await.unwrap();
    }

    struct BlockingStopProcessControl {
        stops: std::sync::atomic::AtomicUsize,
        fail_stop: bool,
        entered_tx: tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release_rx: tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    }

    impl BlockingStopProcessControl {
        fn new(
            fail_stop: bool,
        ) -> (
            Arc<Self>,
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        ) {
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            (
                Arc::new(Self {
                    stops: std::sync::atomic::AtomicUsize::new(0),
                    fail_stop,
                    entered_tx: tokio::sync::Mutex::new(Some(entered_tx)),
                    release_rx: tokio::sync::Mutex::new(Some(release_rx)),
                }),
                entered_rx,
                release_tx,
            )
        }
    }

    impl PrismProcessControl for BlockingStopProcessControl {
        fn ensure<'a>(
            &'a self,
            _: &'a Config,
            _: ModelProfile,
            _: &'a mut watch::Receiver<bool>,
        ) -> Pending<'a, Result<(), DriverError>> {
            Box::pin(async { Ok(()) })
        }
        fn stop<'a>(&'a self) -> Pending<'a, Result<(), DriverError>> {
            Box::pin(async move {
                if let Some(tx) = self.entered_tx.lock().await.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release_rx.lock().await.take() {
                    let _ = rx.await;
                }
                self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.fail_stop {
                    Err(DriverError::Ollama)
                } else {
                    Ok(())
                }
            })
        }
        fn is_running<'a>(&'a self, _: ModelProfile) -> Pending<'a, Result<bool, DriverError>> {
            Box::pin(async { Ok(true) })
        }
    }

    #[tokio::test]
    async fn final_stop_await_drop_still_completes_or_preserves_failure() {
        // Case A: zero keep-alive stop continues to completion even if caller drops during await.
        let (base_ok, server_ok) = spawn_ready_chat_server(false).await;
        let queue_ok = Scheduler::new(Arc::new(EmptyLedger));
        let (sup_ok, entered_ok, release_ok) = BlockingStopProcessControl::new(false);
        let prism_ok = Arc::new(Prism::managed(
            Config {
                prism_url: base_ok,
                bonsai_enabled: true,
                ollama_keep_alive: "0".into(),
                ..Config::default()
            },
            queue_ok,
            sup_ok.clone(),
        ));
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = watch::channel(false);
        let mut fut_ok = Box::pin(prism_ok.call(&output, input(), events, cancel));
        tokio::select! {
            _ = &mut fut_ok => panic!("zero stop returned before unblock"),
            _ = entered_ok => {}
        }
        assert!(prism_ok.last_idle_stop_failed());
        drop(fut_ok);
        let _ = release_ok.send(());
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert_eq!(sup_ok.stops.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!prism_ok.last_idle_stop_failed());
        server_ok.await.unwrap();

        // Case B: error-path stop continues after caller drop and preserves failed stop state.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_err = format!("http://{}", listener.local_addr().unwrap());
        let server_err = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = request(&mut stream).await;
            reply(
                &mut stream,
                "500 Internal Server Error",
                "text/plain",
                b"err",
            )
            .await;
        });
        let queue_err = Scheduler::new(Arc::new(EmptyLedger));
        let (sup_err, entered_err, release_err) = BlockingStopProcessControl::new(true);
        let prism_err = Arc::new(Prism::managed(
            Config {
                prism_url: base_err,
                bonsai_enabled: true,
                ollama_keep_alive: "2m".into(),
                ..Config::default()
            },
            queue_err,
            sup_err.clone(),
        ));
        let (events2, _rx2) = mpsc::unbounded_channel();
        let (_cancel_tx2, cancel2) = watch::channel(false);
        let mut fut_err = Box::pin(prism_err.call(&output, input(), events2, cancel2));
        tokio::select! {
            _ = &mut fut_err => panic!("error stop returned before unblock"),
            _ = entered_err => {}
        }
        drop(fut_err);
        let _ = release_err.send(());
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert_eq!(sup_err.stops.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(prism_err.last_idle_stop_failed());
        server_err.await.unwrap();
    }

    #[tokio::test]
    async fn leaked_xml_tool_call_and_validation_event_preserve_supervisor() {
        // Case 1: leaked <tool_call> XML block in text content resolves to ToolRequest
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Checking now.\\n<tool_call>{\\\"name\\\":\\\"view_file\\\",\\\"arguments\\\":\\\"{\\\\\\\"path\\\\\\\":\\\\\\\"src/alpha.rs\\\\\\\"}\\\"}</tool_call>\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":40,\"completion_tokens\":12}}\n\n",
            "data: [DONE]\n\n"
        );
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (hdr, body) = request(&mut stream).await;
                if hdr.starts_with("GET /props") {
                    reply(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf","default_generation_settings":{"n_ctx":8192}}"#,
                    )
                    .await;
                    continue;
                }
                if hdr.starts_with("GET /v1/models") {
                    reply(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"data":[{"id":"bonsai25-official"}]}"#,
                    )
                    .await;
                    continue;
                }
                assert!(hdr.starts_with("POST /v1/chat/completions "));
                let body_json: Value = serde_json::from_slice(&body).unwrap();
                assert!(
                    body_json["tools"].to_string().len()
                        < crate::domain::models::tools::provider_definitions(true)
                            .to_string()
                            .len()
                );
                reply(&mut stream, "200 OK", "text/event-stream", sse.as_bytes()).await;
                break;
            }
        });
        let queue = Scheduler::new(Arc::new(EmptyLedger));
        let sup = Arc::new(FakeProcessControl {
            stops: std::sync::atomic::AtomicUsize::new(0),
        });
        let prism = Prism::managed(
            Config {
                prism_url: base,
                bonsai_enabled: true,
                ollama_keep_alive: "2m".into(),
                ..Config::default()
            },
            queue,
            sup.clone(),
        );
        let mut inp = input();
        inp.allow_tools = true;
        let output = test_output();
        let (events, _rx) = mpsc::unbounded_channel();
        let (_ctx, cancel) = watch::channel(false);
        let outcome = prism.call(&output, inp, events, cancel).await.unwrap();
        assert_eq!(outcome.text, "Checking now.");
        let req = outcome.tool_request.expect("xml tool call recovered");
        assert_eq!(req.name, crate::domain::models::tools::ToolName::ViewFile);
        assert_eq!(req.arguments["path"], "src/alpha.rs");
        assert_eq!(sup.stops.load(std::sync::atomic::Ordering::SeqCst), 0);
        server.await.unwrap();

        // Case 2: malformed tool_calls emits ToolValidationError without stopping supervisor
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base2 = format!("http://{}", listener2.local_addr().unwrap());
        let sse2 = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"run_command\",\"arguments\":\"{\\\"cwd\\\":\\\"/tmp\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":40,\"completion_tokens\":8}}\n\n",
            "data: [DONE]\n\n"
        );
        let server2 = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener2.accept().await.unwrap();
                let (hdr, _) = request(&mut stream).await;
                if hdr.starts_with("GET /props") {
                    reply(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"model_path":"/weights/bonsai25-official-PTQ1_0-mtp.gguf","default_generation_settings":{"n_ctx":8192}}"#,
                    )
                    .await;
                    continue;
                }
                if hdr.starts_with("GET /v1/models") {
                    reply(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"data":[{"id":"bonsai25-official"}]}"#,
                    )
                    .await;
                    continue;
                }
                assert!(hdr.starts_with("POST /v1/chat/completions "));
                reply(&mut stream, "200 OK", "text/event-stream", sse2.as_bytes()).await;
                break;
            }
        });
        let prism2 = Prism::managed(
            Config {
                prism_url: base2,
                bonsai_enabled: true,
                ollama_keep_alive: "2m".into(),
                ..Config::default()
            },
            Scheduler::new(Arc::new(EmptyLedger)),
            sup.clone(),
        );
        let mut inp2 = input();
        inp2.allow_tools = true;
        let (events2, mut rx2) = mpsc::unbounded_channel();
        let (_ctx2, cancel2) = watch::channel(false);
        let outcome2 = prism2.call(&output, inp2, events2, cancel2).await.unwrap();
        assert_eq!(outcome2.error, Some(DriverError::InvalidInput));
        let mut saw_validation = false;
        while let Ok(ev) = rx2.try_recv() {
            if let DriverEvent::ToolValidationError(err) = ev {
                assert_eq!(err.tool_name, "run_command");
                assert!(err.issue.contains("argv"));
                saw_validation = true;
            }
        }
        assert!(saw_validation);
        assert_eq!(sup.stops.load(std::sync::atomic::Ordering::SeqCst), 0);
        server2.await.unwrap();
    }
}
