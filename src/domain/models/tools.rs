use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use uuid::Uuid;

const MAX_ARGUMENT_BYTES: usize = 16 * 1024;
const MAX_VIEW_FILE_LINES: u32 = 500;
pub const MAX_RESULT_BYTES: usize = 32 * 1024;

/// Provider-neutral tool schemas shared by every model adapter. The decision
/// tool is offered only to clients that negotiated tool protocol mapped-v3.
/// Tokens of the tool schemas sent with an answer call. They are a fixed
/// text that Cortex writes (cortex_api#159).
pub fn provider_definition_tokens(config: &crate::core::config::Config, decisions: bool) -> u64 {
    config.estimate_fixed_tokens(&provider_definitions(decisions).to_string())
}

/// Tokens an answer call adds to an assembled context: the final instruction
/// and, when the turn offers tools, the tool instruction and the schemas.
/// Context assembly and the input guard reserve them (cortex_api#159, #160).
pub fn answer_call_tokens(
    config: &crate::core::config::Config,
    tools: bool,
    decisions: bool,
) -> u64 {
    let instruction =
        config.estimate_fixed_tokens(&format!("\n{}", config.thinking_final_instruction));
    let tools = if tools {
        config
            .estimate_fixed_tokens(&format!("\n{}", config.tool_instruction))
            .saturating_add(provider_definition_tokens(config, decisions))
    } else {
        0
    };
    instruction.saturating_add(tools)
}

pub fn provider_definitions(decisions: bool) -> Value {
    let mut definitions = serde_json::json!([
        {"type":"function","function":{"name":"invoke_subagent","description":"Delegate a bounded task to a mapped child agent.","parameters":{"type":"object","properties":{"role":{"type":"string"},"task":{"type":"string"},"context":{"type":"string"}},"required":["role","task"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"view_file","description":"Read a bounded section of a workspace file.","parameters":{"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer","minimum":1},"end_line":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"grep_search","description":"Search selected workspace paths.","parameters":{"type":"object","properties":{"query":{"type":"string"},"paths":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":32},"max_results":{"type":"integer","minimum":1,"maximum":100}},"required":["query","paths"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"replace_file_content","description":"Request an exact workspace file edit; the CLI must obtain approval first. Set reason to one short sentence that tells the user why the edit is needed.","parameters":{"type":"object","properties":{"path":{"type":"string"},"find":{"type":"string"},"replace":{"type":"string"},"reason":{"type":"string","maxLength":300}},"required":["path","find","replace"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"run_command","description":"Request a command executed directly as argv in cwd, without shell parsing or wildcard expansion. Explicitly select a shell with its command-string flag if required. The CLI obtains approval for the exact argv first. Return bounded measurements needed to answer the request. Set reason to one short public sentence explaining the action.","parameters":{"type":"object","properties":{"cwd":{"type":"string"},"argv":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":64},"reason":{"type":"string","maxLength":300}},"required":["cwd","argv"],"additionalProperties":false}}}
    ]);
    if decisions && let Some(list) = definitions.as_array_mut() {
        list.push(decision_definition());
    }
    definitions
}

/// Cortex 1.8: the model asks the user to decide. The user sees the
/// recommended option with its reason, the alternative and a free text field.
fn decision_definition() -> Value {
    serde_json::json!({"type":"function","function":{"name":"request_decision","description":"Ask the user to decide when a requirement is ambiguous or when the choice changes the result in a way the user cares about. Do not ask about minor details that you can decide yourself. Give the option you recommend with a short reason, and one reasonable alternative. The user can also type a different instruction. The result is the user's answer; follow it.","parameters":{"type":"object","properties":{"question":{"type":"string","maxLength":300},"recommended":{"type":"string","maxLength":200},"recommended_reason":{"type":"string","maxLength":300},"alternative":{"type":"string","maxLength":200}},"required":["question","recommended","recommended_reason","alternative"],"additionalProperties":false}}})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolError {
    InvalidRequest,
    InvalidResult,
    NoPendingCall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolName {
    InvokeSubagent,
    ViewFile,
    GrepSearch,
    ReplaceFileContent,
    RunCommand,
    RequestDecision,
}

impl ToolName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvokeSubagent => "invoke_subagent",
            Self::ViewFile => "view_file",
            Self::GrepSearch => "grep_search",
            Self::ReplaceFileContent => "replace_file_content",
            Self::RunCommand => "run_command",
            Self::RequestDecision => "request_decision",
        }
    }
}

pub fn action_digest(call_id: Uuid, name: ToolName, arguments: &Value) -> String {
    // Cross-client protocol: canonical lowercase UUID text, a zero byte,
    // the snake_case tool name, a zero byte, then recursively key-sorted JSON.
    // JSON arrays keep their original order.
    let mut canonical_arguments = arguments.clone();
    canonical_arguments.sort_all_objects();
    let mut hasher = Sha256::new();
    hasher.update(call_id.to_string().as_bytes());
    hasher.update([0]);
    hasher.update(name.as_str().as_bytes());
    hasher.update([0]);
    hasher.update(canonical_arguments.to_string().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolRequest {
    pub call_id: Uuid,
    pub name: ToolName,
    pub arguments: Value,
    /// Why the model asks for this action (Cortex 1.7). It is not part of the
    /// arguments, so the CLI contract and the action digest do not change.
    #[serde(skip)]
    pub reason: Option<String>,
}

/// Longest reason the approval card shows.
pub const MAX_ACTION_REASON_CHARS: usize = 300;

/// Takes the optional `reason` out of an action's arguments. `Ok(None)` when
/// there is no reason or it is blank; an error when it is not a short string.
fn take_reason(arguments: &mut Value) -> Result<Option<String>, ToolError> {
    let Some(raw) = arguments
        .as_object_mut()
        .and_then(|map| map.remove("reason"))
    else {
        return Ok(None);
    };
    let Value::String(text) = raw else {
        return Err(ToolError::InvalidRequest);
    };
    let text = text.trim();
    if text.chars().count() > MAX_ACTION_REASON_CHARS || text.chars().any(char::is_control) {
        return Err(ToolError::InvalidRequest);
    }
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SubagentArgs {
    role: String,
    task: String,
    context: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ViewFileArgs {
    path: String,
    start_line: Option<u32>,
    end_line: Option<u32>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GrepArgs {
    query: String,
    paths: Vec<String>,
    max_results: Option<u8>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReplaceArgs {
    path: String,
    find: String,
    replace: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DecisionArgs {
    question: String,
    recommended: String,
    recommended_reason: String,
    alternative: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CommandArgs {
    cwd: String,
    argv: Vec<String>,
}

fn bounded_string(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains('\0')
}

impl ToolRequest {
    pub fn from_provider(name: &str, mut arguments: Value) -> Result<Self, ToolError> {
        if arguments.to_string().len() > MAX_ARGUMENT_BYTES {
            return Err(ToolError::InvalidRequest);
        }
        let reason = match name {
            "run_command" | "replace_file_content" => take_reason(&mut arguments)?,
            _ => None,
        };
        let (name, arguments) = match name {
            "invoke_subagent" => {
                let args: SubagentArgs =
                    serde_json::from_value(arguments).map_err(|_| ToolError::InvalidRequest)?;
                if !bounded_string(&args.role, 80)
                    || !bounded_string(&args.task, 8 * 1024)
                    || args.context.as_ref().is_some_and(|s| s.len() > 8 * 1024)
                {
                    return Err(ToolError::InvalidRequest);
                }
                (
                    ToolName::InvokeSubagent,
                    serde_json::to_value(args).map_err(|_| ToolError::InvalidRequest)?,
                )
            }
            "view_file" => {
                let args: ViewFileArgs =
                    serde_json::from_value(arguments).map_err(|_| ToolError::InvalidRequest)?;
                let first_line = args.start_line.unwrap_or(1);
                if !bounded_string(&args.path, 1024)
                    || args.start_line == Some(0)
                    || args.end_line == Some(0)
                    || args.end_line.is_some_and(|end| {
                        end < first_line || end.saturating_sub(first_line) >= MAX_VIEW_FILE_LINES
                    })
                {
                    return Err(ToolError::InvalidRequest);
                }
                (
                    ToolName::ViewFile,
                    serde_json::to_value(args).map_err(|_| ToolError::InvalidRequest)?,
                )
            }
            "grep_search" => {
                let args: GrepArgs =
                    serde_json::from_value(arguments).map_err(|_| ToolError::InvalidRequest)?;
                if !bounded_string(&args.query, 4096)
                    || args.paths.is_empty()
                    || args.paths.len() > 32
                    || args.paths.iter().any(|s| !bounded_string(s, 1024))
                    || args.max_results.is_some_and(|n| n == 0 || n > 100)
                {
                    return Err(ToolError::InvalidRequest);
                }
                (
                    ToolName::GrepSearch,
                    serde_json::to_value(args).map_err(|_| ToolError::InvalidRequest)?,
                )
            }
            "replace_file_content" => {
                let args: ReplaceArgs =
                    serde_json::from_value(arguments).map_err(|_| ToolError::InvalidRequest)?;
                if !bounded_string(&args.path, 1024)
                    || args.find.is_empty()
                    || args.find.len() > 16 * 1024
                    || args.replace.len() > 16 * 1024
                {
                    return Err(ToolError::InvalidRequest);
                }
                (
                    ToolName::ReplaceFileContent,
                    serde_json::to_value(args).map_err(|_| ToolError::InvalidRequest)?,
                )
            }
            "run_command" => {
                let args: CommandArgs =
                    serde_json::from_value(arguments).map_err(|_| ToolError::InvalidRequest)?;
                if !bounded_string(&args.cwd, 1024)
                    || args.argv.is_empty()
                    || args.argv[0].trim().is_empty()
                    || args.argv.len() > 64
                    || args.argv.iter().any(|s| s.len() > 4096 || s.contains('\0'))
                {
                    return Err(ToolError::InvalidRequest);
                }
                (
                    ToolName::RunCommand,
                    serde_json::to_value(args).map_err(|_| ToolError::InvalidRequest)?,
                )
            }
            "request_decision" => {
                let args: DecisionArgs =
                    serde_json::from_value(arguments).map_err(|_| ToolError::InvalidRequest)?;
                let short = |text: &str, max: usize| {
                    !text.trim().is_empty()
                        && text.chars().count() <= max
                        && !text.chars().any(|c| c.is_control() && c != '\n')
                };
                if !short(&args.question, 300)
                    || !short(&args.recommended, 200)
                    || !short(&args.recommended_reason, 300)
                    || !short(&args.alternative, 200)
                {
                    return Err(ToolError::InvalidRequest);
                }
                (
                    ToolName::RequestDecision,
                    serde_json::to_value(args).map_err(|_| ToolError::InvalidRequest)?,
                )
            }
            _ => return Err(ToolError::InvalidRequest),
        };
        Ok(Self {
            call_id: Uuid::now_v7(),
            name,
            arguments,
            reason,
        })
    }
}

#[derive(Debug, Clone)]
pub enum ToolResultPayload {
    Output(String),
    /// A typed request to add caller-owned workspace instructions and defer the
    /// pending action. This carries no file/command result text.
    ContextRequired {
        context: crate::domain::models::context::WorkspaceContextSnapshot,
        action_digest: String,
        context_digest: String,
    },
}

#[derive(Debug, Clone)]
pub struct ToolResult {
    pub call_id: Uuid,
    pub name: ToolName,
    pub payload: ToolResultPayload,
}

impl ToolResult {
    pub fn output(call_id: Uuid, name: ToolName, output: String) -> Self {
        Self {
            call_id,
            name,
            payload: ToolResultPayload::Output(output),
        }
    }

    pub fn context_required(
        call_id: Uuid,
        name: ToolName,
        context: crate::domain::models::context::WorkspaceContextSnapshot,
        action_digest: String,
        context_digest: String,
    ) -> Self {
        Self {
            call_id,
            name,
            payload: ToolResultPayload::ContextRequired {
                context,
                action_digest,
                context_digest,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolExchange {
    pub request: ToolRequest,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingTool {
    pub call_id: Uuid,
    pub name: ToolName,
    pub arguments: Value,
    pub reason: Option<String>,
}

#[derive(Clone)]
pub struct ToolControl {
    pending: Arc<Mutex<Option<PendingTool>>>,
    result_tx: mpsc::UnboundedSender<ToolResult>,
    progress_tx: tokio::sync::watch::Sender<Option<(Uuid, tokio::time::Instant)>>,
    deadline: Arc<Mutex<tokio::time::Instant>>,
    evidence_verification_required: Arc<std::sync::atomic::AtomicBool>,
    evidence_verification_handled: Arc<std::sync::atomic::AtomicBool>,
}

impl ToolControl {
    pub fn new(result_tx: mpsc::UnboundedSender<ToolResult>) -> Self {
        let now = tokio::time::Instant::now();
        let (progress_tx, _) = tokio::sync::watch::channel(None);
        Self {
            evidence_verification_required: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            evidence_verification_handled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pending: Arc::new(Mutex::new(None)),
            result_tx,
            progress_tx,
            deadline: Arc::new(Mutex::new(now + std::time::Duration::from_secs(900))),
        }
    }

    pub fn set_turn_deadline_after(&self, duration: std::time::Duration) {
        *self.deadline.lock().unwrap_or_else(|e| e.into_inner()) =
            tokio::time::Instant::now() + duration;
    }

    pub fn turn_deadline(&self) -> tokio::time::Instant {
        *self.deadline.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_evidence_verification_required(&self, required: bool) {
        self.evidence_verification_required
            .store(required, std::sync::atomic::Ordering::Release);
    }

    pub fn evidence_verification_required(&self) -> bool {
        self.evidence_verification_required
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn mark_evidence_verification_handled(&self) {
        self.evidence_verification_handled
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn evidence_verification_handled(&self) -> bool {
        self.evidence_verification_handled
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn remaining_ms(&self) -> u64 {
        self.turn_deadline()
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis()
            .min(u128::from(u64::MAX)) as u64
    }

    pub fn progress_receiver(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<(Uuid, tokio::time::Instant)>> {
        self.progress_tx.subscribe()
    }

    /// Refreshes the idle wait only while this exact call is still pending.
    pub fn mark_progress(&self, call_id: Uuid) -> bool {
        if self
            .pending()
            .is_none_or(|pending| pending.call_id != call_id)
        {
            return false;
        }
        self.progress_tx
            .send_replace(Some((call_id, tokio::time::Instant::now())));
        true
    }

    pub fn set_pending(&self, pending: PendingTool) -> bool {
        let mut slot = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return false;
        }
        *slot = Some(pending);
        true
    }

    pub fn pending(&self) -> Option<PendingTool> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn clear_pending(&self, call_id: Uuid) {
        let mut slot = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|pending| pending.call_id == call_id)
        {
            *slot = None;
        }
    }

    pub fn submit(&self, result: ToolResult) -> Result<(), ToolError> {
        if matches!(&result.payload, ToolResultPayload::Output(output) if output.len() > MAX_RESULT_BYTES)
        {
            return Err(ToolError::InvalidResult);
        }
        let mut slot = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if !slot
            .as_ref()
            .is_some_and(|pending| pending.call_id == result.call_id && pending.name == result.name)
        {
            return Err(ToolError::NoPendingCall);
        }
        *slot = None;
        self.result_tx
            .send(result)
            .map_err(|_| ToolError::NoPendingCall)
    }
}
