use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use uuid::Uuid;

const MAX_ARGUMENT_BYTES: usize = 16 * 1024;
const MAX_VIEW_FILE_LINES: u32 = 500;
pub const MAX_RESULT_BYTES: usize = 32 * 1024;

/// Server-executed read/discovery tools that run directly on behalf of the
/// authenticated caller without leaving the server or waiting on CLI input.
pub trait ServerToolExecutor: Send + Sync {
    fn execute<'a>(
        &'a self,
        request: &'a ToolRequest,
    ) -> crate::domain::models::usage::Pending<'a, Result<String, String>>;
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ToolSchemaOptions {
    pub decisions: bool,
    pub account_tools: bool,
    pub web_search: bool,
}

/// Provider-neutral tool schemas shared by every model adapter. The decision
/// tool is offered only to clients that negotiated tool protocol mapped-v3.
/// Tokens of the tool schemas sent with an answer call. They are a fixed
/// text that Cortex writes (cortex_api#159).
pub fn provider_definition_tokens(config: &crate::core::config::Config, decisions: bool) -> u64 {
    config.estimate_fixed_tokens(&provider_definitions(decisions).to_string())
}

pub fn provider_definition_tokens_with_options(
    config: &crate::core::config::Config,
    opts: ToolSchemaOptions,
) -> u64 {
    config.estimate_fixed_tokens(&provider_definitions_with_options(opts).to_string())
}

pub fn compact_provider_definition_tokens(
    config: &crate::core::config::Config,
    decisions: bool,
) -> u64 {
    config.estimate_fixed_tokens(&compact_provider_definitions(decisions).to_string())
}

pub fn compact_provider_definition_tokens_with_options(
    config: &crate::core::config::Config,
    opts: ToolSchemaOptions,
) -> u64 {
    config.estimate_fixed_tokens(&compact_provider_definitions_with_options(opts).to_string())
}

/// Tokens an answer call adds to an assembled context: the final instruction
/// and, when the turn offers tools, the tool instruction and the schemas.
/// Context assembly and the input guard reserve them (cortex_api#159, #160).
pub fn answer_call_tokens(
    config: &crate::core::config::Config,
    tools: bool,
    decisions: bool,
) -> u64 {
    answer_call_tokens_with_options(
        config,
        tools,
        ToolSchemaOptions {
            decisions,
            account_tools: false,
            web_search: false,
        },
    )
}

pub fn answer_call_tokens_with_options(
    config: &crate::core::config::Config,
    tools: bool,
    opts: ToolSchemaOptions,
) -> u64 {
    let instruction =
        config.estimate_fixed_tokens(&format!("\n{}", config.thinking_final_instruction));
    let tools = if tools {
        config
            .estimate_fixed_tokens(&format!("\n{}", config.tool_instruction))
            .saturating_add(provider_definition_tokens_with_options(config, opts))
    } else {
        0
    };
    instruction.saturating_add(tools)
}

pub fn provider_definitions(decisions: bool) -> Value {
    provider_definitions_with_options(ToolSchemaOptions {
        decisions,
        account_tools: false,
        web_search: false,
    })
}

pub fn provider_definitions_with_options(opts: ToolSchemaOptions) -> Value {
    let mut definitions = serde_json::json!([
        {"type":"function","function":{"name":"invoke_subagent","description":"Delegate a bounded task to a mapped child agent.","parameters":{"type":"object","properties":{"role":{"type":"string"},"task":{"type":"string"},"context":{"type":"string"}},"required":["role","task"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"view_file","description":"Read a bounded section of a workspace file.","parameters":{"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer","minimum":1},"end_line":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"grep_search","description":"Search selected workspace paths.","parameters":{"type":"object","properties":{"query":{"type":"string"},"paths":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":32},"max_results":{"type":"integer","minimum":1,"maximum":100}},"required":["query","paths"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"replace_file_content","description":"Request an exact workspace file edit; the CLI must obtain approval first. Set reason to one short sentence that tells the user why the edit is needed.","parameters":{"type":"object","properties":{"path":{"type":"string"},"find":{"type":"string"},"replace":{"type":"string"},"reason":{"type":"string","maxLength":300}},"required":["path","find","replace"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"run_command","description":"Execute exact argv in cwd without shell expansion. Use background=true and wait_ms for servers. Set reason to one public sentence.","parameters":{"type":"object","properties":{"cwd":{"type":"string"},"argv":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":64},"background":{"type":"boolean"},"wait_ms":{"type":"integer","minimum":0,"maximum":60000},"reason":{"type":"string","maxLength":300}},"required":["cwd","argv"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"process_status","description":"Check PID and recent output of a background process.","parameters":{"type":"object","properties":{"process_id":{"type":"string"}},"required":["process_id"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"process_stop","description":"Stop a running background process.","parameters":{"type":"object","properties":{"process_id":{"type":"string"}},"required":["process_id"],"additionalProperties":false}}}
    ]);
    if let Some(list) = definitions.as_array_mut() {
        if opts.account_tools {
            list.push(serde_json::json!({"type":"function","function":{"name":"list_account_conversations","description":"List conversations owned by the current user across CLI, Web, and Android.","parameters":{"type":"object","properties":{"origin":{"type":"string","enum":["all","cli","web","android"]},"limit":{"type":"integer","minimum":1,"maximum":50}},"additionalProperties":false}}}));
            list.push(serde_json::json!({"type":"function","function":{"name":"list_account_files","description":"List stored and attached files owned by the current user across chats.","parameters":{"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":50}},"additionalProperties":false}}}));
            list.push(serde_json::json!({"type":"function","function":{"name":"search_memory","description":"Search the current user's Hippocampus memory records honoring scope (local or global).","parameters":{"type":"object","properties":{"query":{"type":"string"},"scope":{"type":"string","enum":["auto","local","global"]},"limit":{"type":"integer","minimum":1,"maximum":20}},"required":["query"],"additionalProperties":false}}}));
        }
        if opts.web_search {
            list.push(serde_json::json!({"type":"function","function":{"name":"web_search","description":"Search public web sources and return verified titles, URLs, and snippets.","parameters":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":10}},"required":["query"],"additionalProperties":false}}}));
        }
        if opts.decisions {
            list.push(decision_definition());
        }
    }
    definitions
}

/// Track R compact tool schemas for limited-context models (e.g. 8K Bonsai).
/// Preserves every parameter type, constraint, and required field while trimming prose.
pub fn compact_provider_definitions(decisions: bool) -> Value {
    compact_provider_definitions_with_options(ToolSchemaOptions {
        decisions,
        account_tools: false,
        web_search: false,
    })
}

pub fn compact_provider_definitions_with_options(opts: ToolSchemaOptions) -> Value {
    let mut definitions = serde_json::json!([
        {"type":"function","function":{"name":"invoke_subagent","description":"Delegate bounded task to child agent.","parameters":{"type":"object","properties":{"role":{"type":"string"},"task":{"type":"string"},"context":{"type":"string"}},"required":["role","task"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"view_file","description":"Read lines of a workspace file.","parameters":{"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer","minimum":1},"end_line":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"grep_search","description":"Search query across workspace paths.","parameters":{"type":"object","properties":{"query":{"type":"string"},"paths":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":32},"max_results":{"type":"integer","minimum":1,"maximum":100}},"required":["query","paths"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"replace_file_content","description":"Exact string replace in workspace file (approved by CLI).","parameters":{"type":"object","properties":{"path":{"type":"string"},"find":{"type":"string"},"replace":{"type":"string"},"reason":{"type":"string","maxLength":300}},"required":["path","find","replace"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"run_command","description":"Run exact argv array in absolute cwd. Wrap shell pipelines in ['sh','-c','...']. Set background=true for servers and optional wait_ms to confirm startup.","parameters":{"type":"object","properties":{"cwd":{"type":"string"},"argv":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":64},"background":{"type":"boolean"},"wait_ms":{"type":"integer","minimum":0,"maximum":60000},"reason":{"type":"string","maxLength":300}},"required":["cwd","argv"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"process_status","description":"Check PID and output of a background process.","parameters":{"type":"object","properties":{"process_id":{"type":"string"}},"required":["process_id"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"process_stop","description":"Stop a background process by process_id.","parameters":{"type":"object","properties":{"process_id":{"type":"string"}},"required":["process_id"],"additionalProperties":false}}}
    ]);
    if let Some(list) = definitions.as_array_mut() {
        if opts.account_tools {
            list.push(serde_json::json!({"type":"function","function":{"name":"list_account_conversations","description":"List user's conversations.","parameters":{"type":"object","properties":{"origin":{"type":"string","enum":["all","cli","web","android"]},"limit":{"type":"integer","minimum":1,"maximum":50}},"additionalProperties":false}}}));
            list.push(serde_json::json!({"type":"function","function":{"name":"list_account_files","description":"List user's stored/attached files.","parameters":{"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":50}},"additionalProperties":false}}}));
            list.push(serde_json::json!({"type":"function","function":{"name":"search_memory","description":"Search user's Hippocampus memories.","parameters":{"type":"object","properties":{"query":{"type":"string"},"scope":{"type":"string","enum":["auto","local","global"]},"limit":{"type":"integer","minimum":1,"maximum":20}},"required":["query"],"additionalProperties":false}}}));
        }
        if opts.web_search {
            list.push(serde_json::json!({"type":"function","function":{"name":"web_search","description":"Search public web sources.","parameters":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":10}},"required":["query"],"additionalProperties":false}}}));
        }
        if opts.decisions {
            list.push(serde_json::json!({"type":"function","function":{"name":"request_decision","description":"Ask user to choose when ambiguous.","parameters":{"type":"object","properties":{"question":{"type":"string","maxLength":300},"recommended":{"type":"string","maxLength":200},"recommended_reason":{"type":"string","maxLength":300},"alternative":{"type":"string","maxLength":200}},"required":["question","recommended","recommended_reason","alternative"],"additionalProperties":false}}}));
        }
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
    ProcessStatus,
    ProcessStop,
    ListAccountConversations,
    ListAccountFiles,
    SearchMemory,
    WebSearch,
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
            Self::ProcessStatus => "process_status",
            Self::ProcessStop => "process_stop",
            Self::ListAccountConversations => "list_account_conversations",
            Self::ListAccountFiles => "list_account_files",
            Self::SearchMemory => "search_memory",
            Self::WebSearch => "web_search",
            Self::RequestDecision => "request_decision",
        }
    }

    pub const fn is_server_executed(self) -> bool {
        matches!(
            self,
            Self::ListAccountConversations
                | Self::ListAccountFiles
                | Self::SearchMemory
                | Self::WebSearch
        )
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    background: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wait_ms: Option<u64>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProcessControlArgs {
    #[serde(default)]
    process_id: Option<String>,
    #[serde(default)]
    pid: Option<u64>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ListAccountConversationsArgs {
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    limit: Option<u8>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ListAccountFilesArgs {
    #[serde(default)]
    limit: Option<u8>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SearchMemoryArgs {
    query: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    limit: Option<u8>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WebSearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<u8>,
}

fn bounded_string(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains('\0')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolValidationError {
    pub tool_name: String,
    pub issue: String,
    pub repair_hint: String,
}

fn tool_repair_hint(name: &str) -> &'static str {
    match name {
        "invoke_subagent" => "Provide {\"role\": \"...\", \"task\": \"...\", optional \"context\": \"...\"}.",
        "view_file" => "Provide {\"path\": \"...\", optional \"start_line\": 1, \"end_line\": 500} (max 500 lines).",
        "grep_search" => "Provide {\"query\": \"...\", \"paths\": [\"...\"], optional \"max_results\": 50}.",
        "replace_file_content" => "Provide {\"path\": \"...\", \"find\": \"...\", \"replace\": \"...\", optional \"reason\": \"...\"}.",
        "run_command" => "Provide {\"cwd\": \"...\", \"argv\": [\"cmd\", \"arg1\"], optional \"background\": true, optional \"wait_ms\": 1000, optional \"reason\": \"...\"}.",
        "process_status" => "Provide {\"process_id\": \"...\"}.",
        "process_stop" => "Provide {\"process_id\": \"...\"}.",
        "list_account_conversations" => "Provide optional {\"origin\": \"all\"|\"cli\"|\"web\"|\"android\", \"limit\": 20}.",
        "list_account_files" => "Provide optional {\"limit\": 20}.",
        "search_memory" => "Provide {\"query\": \"...\", optional \"scope\": \"auto\"|\"local\"|\"global\", \"limit\": 10}.",
        "web_search" => "Provide {\"query\": \"...\", optional \"limit\": 5}.",
        "request_decision" => "Provide {\"question\": \"...\", \"recommended\": \"...\", \"recommended_reason\": \"...\", \"alternative\": \"...\"}.",
        _ => "Use a declared tool name from the tool schemas.",
    }
}

/// Extracts a leaked `<tool_call>{"name":...,"arguments":...}</tool_call>` block if present.
/// Returns `(tool_name, raw_arguments_json, visible_text_without_tag)`.
pub fn extract_xml_tool_call(text: &str) -> Option<(String, String, String)> {
    let start = text.find("<tool_call>")?;
    let after_open = &text[start + "<tool_call>".len()..];
    let end_rel = after_open.find("</tool_call>")?;
    let inner = after_open[..end_rel].trim();
    let val: Value = serde_json::from_str(inner).ok()?;
    let name = val.get("name").and_then(Value::as_str)?.trim().to_owned();
    let args = val.get("arguments").cloned().unwrap_or(Value::Null);
    let raw_args = match args {
        Value::String(s) => s,
        other => other.to_string(),
    };
    let before = text[..start].trim_end();
    let after = after_open[end_rel + "</tool_call>".len()..].trim_start();
    let visible = match (before.is_empty(), after.is_empty()) {
        (true, true) => String::new(),
        (false, true) => before.to_owned(),
        (true, false) => after.to_owned(),
        (false, false) => format!("{before}\n{after}"),
    };
    Some((name, raw_args, visible))
}

impl ToolRequest {
    pub fn from_provider(name: &str, arguments: Value) -> Result<Self, ToolError> {
        Self::from_provider_value_detailed(name, arguments).map_err(|_| ToolError::InvalidRequest)
    }

    pub fn from_provider_detailed(
        name: &str,
        raw_arguments: &str,
    ) -> Result<Self, ToolValidationError> {
        if raw_arguments.len() > MAX_ARGUMENT_BYTES {
            return Err(ToolValidationError {
                tool_name: name.to_owned(),
                issue: format!("arguments exceed {MAX_ARGUMENT_BYTES} bytes"),
                repair_hint: tool_repair_hint(name).to_owned(),
            });
        }
        let parsed: Value = serde_json::from_str(raw_arguments).map_err(|e| ToolValidationError {
            tool_name: name.to_owned(),
            issue: format!("arguments are not valid JSON: {e}"),
            repair_hint: tool_repair_hint(name).to_owned(),
        })?;
        Self::from_provider_value_detailed(name, parsed)
    }

    pub fn from_provider_value_detailed(
        name: &str,
        mut arguments: Value,
    ) -> Result<Self, ToolValidationError> {
        // Safely unwrap double-encoded JSON arguments produced by smaller models.
        if let Value::String(inner) = &arguments
            && let Ok(unwrapped) = serde_json::from_str::<Value>(inner.trim())
            && unwrapped.is_object()
        {
            arguments = unwrapped;
        }
        let err = |issue: String| ToolValidationError {
            tool_name: name.to_owned(),
            issue,
            repair_hint: tool_repair_hint(name).to_owned(),
        };
        if arguments.to_string().len() > MAX_ARGUMENT_BYTES {
            return Err(err(format!("arguments exceed {MAX_ARGUMENT_BYTES} bytes")));
        }
        if !arguments.is_object() {
            return Err(err("arguments must be a JSON object".into()));
        }
        let reason = match name {
            "run_command" | "replace_file_content" => {
                take_reason(&mut arguments).map_err(|_| {
                    err("invalid 'reason' field (must be a non-control string <= 300 chars)".into())
                })?
            }
            _ => None,
        };
        let (name, arguments) = match name {
            "invoke_subagent" => {
                let args: SubagentArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                if !bounded_string(&args.role, 80)
                    || !bounded_string(&args.task, 8 * 1024)
                    || args.context.as_ref().is_some_and(|s| s.len() > 8 * 1024)
                {
                    return Err(err("role/task/context empty or exceeds length limits".into()));
                }
                (
                    ToolName::InvokeSubagent,
                    serde_json::to_value(args).map_err(|e| err(e.to_string()))?,
                )
            }
            "view_file" => {
                let args: ViewFileArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                let first_line = args.start_line.unwrap_or(1);
                if !bounded_string(&args.path, 1024) {
                    return Err(err("'path' must be a non-empty string <= 1024 bytes".into()));
                }
                if args.start_line == Some(0)
                    || args.end_line == Some(0)
                    || args.end_line.is_some_and(|end| {
                        end < first_line || end.saturating_sub(first_line) >= MAX_VIEW_FILE_LINES
                    })
                {
                    return Err(err(format!(
                        "line range invalid or exceeds {MAX_VIEW_FILE_LINES} lines"
                    )));
                }
                (
                    ToolName::ViewFile,
                    serde_json::to_value(args).map_err(|e| err(e.to_string()))?,
                )
            }
            "grep_search" => {
                let args: GrepArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                if !bounded_string(&args.query, 4096)
                    || args.paths.is_empty()
                    || args.paths.len() > 32
                    || args.paths.iter().any(|s| !bounded_string(s, 1024))
                    || args.max_results.is_some_and(|n| n == 0 || n > 100)
                {
                    return Err(err("query or paths invalid/empty or max_results out of 1..=100".into()));
                }
                (
                    ToolName::GrepSearch,
                    serde_json::to_value(args).map_err(|e| err(e.to_string()))?,
                )
            }
            "replace_file_content" => {
                let args: ReplaceArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                if !bounded_string(&args.path, 1024)
                    || args.find.is_empty()
                    || args.find.len() > 16 * 1024
                    || args.replace.len() > 16 * 1024
                {
                    return Err(err("path/find empty or find/replace exceeds 16KB".into()));
                }
                (
                    ToolName::ReplaceFileContent,
                    serde_json::to_value(args).map_err(|e| err(e.to_string()))?,
                )
            }
            "run_command" => {
                let args: CommandArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                if !bounded_string(&args.cwd, 1024)
                    || args.argv.is_empty()
                    || args.argv[0].trim().is_empty()
                    || args.argv.len() > 64
                    || args.argv.iter().any(|s| s.len() > 4096 || s.contains('\0'))
                    || args.wait_ms.is_some_and(|ms| ms > 60_000)
                {
                    return Err(err("cwd invalid, argv empty/invalid, or wait_ms > 60000".into()));
                }
                (
                    ToolName::RunCommand,
                    serde_json::to_value(args).map_err(|e| err(e.to_string()))?,
                )
            }
            "process_status" | "process_stop" => {
                let args: ProcessControlArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                let id = args
                    .process_id
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .or_else(|| args.pid.filter(|&p| p > 0).map(|p| p.to_string()))
                    .ok_or_else(|| err("process_id (or pid) must be non-empty".into()))?;
                if !bounded_string(&id, 64)
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err(err("process_id invalid".into()));
                }
                let tool = if name == "process_status" {
                    ToolName::ProcessStatus
                } else {
                    ToolName::ProcessStop
                };
                (tool, serde_json::json!({"process_id": id}))
            }
            "list_account_conversations" => {
                let args: ListAccountConversationsArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                let origin = args
                    .origin
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "all".to_owned());
                if !matches!(origin.as_str(), "all" | "cli" | "web" | "android") {
                    return Err(err("origin must be one of all, cli, web, android".into()));
                }
                let limit = args.limit.unwrap_or(20);
                if limit == 0 || limit > 50 {
                    return Err(err("limit must be between 1 and 50".into()));
                }
                (
                    ToolName::ListAccountConversations,
                    serde_json::json!({"origin": origin, "limit": limit}),
                )
            }
            "list_account_files" => {
                let args: ListAccountFilesArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                let limit = args.limit.unwrap_or(20);
                if limit == 0 || limit > 50 {
                    return Err(err("limit must be between 1 and 50".into()));
                }
                (ToolName::ListAccountFiles, serde_json::json!({"limit": limit}))
            }
            "search_memory" => {
                let args: SearchMemoryArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                if !bounded_string(&args.query, 512) {
                    return Err(err("'query' must be non-empty <= 512 bytes".into()));
                }
                let scope = args
                    .scope
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "auto".to_owned());
                if !matches!(scope.as_str(), "auto" | "local" | "global") {
                    return Err(err("scope must be auto, local, or global".into()));
                }
                let limit = args.limit.unwrap_or(8);
                if limit == 0 || limit > 20 {
                    return Err(err("limit must be between 1 and 20".into()));
                }
                (
                    ToolName::SearchMemory,
                    serde_json::json!({"query": args.query.trim(), "scope": scope, "limit": limit}),
                )
            }
            "web_search" => {
                let args: WebSearchArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
                if !bounded_string(&args.query, 512) {
                    return Err(err("'query' must be non-empty <= 512 bytes".into()));
                }
                let limit = args.limit.unwrap_or(5);
                if limit == 0 || limit > 10 {
                    return Err(err("limit must be between 1 and 10".into()));
                }
                (
                    ToolName::WebSearch,
                    serde_json::json!({"query": args.query.trim(), "limit": limit}),
                )
            }
            "request_decision" => {
                let args: DecisionArgs =
                    serde_json::from_value(arguments).map_err(|e| err(e.to_string()))?;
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
                    return Err(err("decision text field empty, too long, or contains control chars".into()));
                }
                (
                    ToolName::RequestDecision,
                    serde_json::to_value(args).map_err(|e| err(e.to_string()))?,
                )
            }
            _ => return Err(err(format!("unknown tool name '{name}'"))),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandOutcomeKind {
    Success,
    NoMatches,
    InvalidArguments,
    PermissionDenied,
    MissingCommand,
    Timeout,
    ProcessRunning,
    Failed,
}

impl CommandOutcomeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::NoMatches => "no_matches",
            Self::InvalidArguments => "invalid_arguments",
            Self::PermissionDenied => "permission_denied",
            Self::MissingCommand => "missing_command",
            Self::Timeout => "timeout",
            Self::ProcessRunning => "process_running",
            Self::Failed => "failed",
        }
    }

    pub const fn counts_as_failure(self) -> bool {
        !matches!(
            self,
            Self::Success | Self::NoMatches | Self::ProcessRunning
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub outcome_kind: CommandOutcomeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommandStreams {
    pub exit_code: Option<i32>,
    pub status: Option<String>,
    pub outcome_kind: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub pid: Option<i64>,
    pub process_id: Option<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub port: Option<u16>,
}

pub fn parse_command_streams(output: &str) -> ParsedCommandStreams {
    let trimmed = output.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed)
        && (obj.contains_key("exit_code")
            || obj.contains_key("status")
            || obj.contains_key("outcome_kind")
            || obj.contains_key("stdout")
            || obj.contains_key("stderr")
            || obj.contains_key("pid"))
    {
        let exit_code = obj
            .get("exit_code")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
            .and_then(|v| i32::try_from(v).ok());
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let outcome_kind = obj
            .get("outcome_kind")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let stdout = obj
            .get("stdout")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let stderr = obj
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let pid = obj
            .get("pid")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()));
        let process_id = obj
            .get("process_id")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| pid.filter(|&p| p > 0).map(|p| p.to_string()));
        let command = obj
            .get("command")
            .and_then(|v| {
                v.as_str().map(str::to_owned).or_else(|| {
                    v.as_array().map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                })
            })
            .filter(|s| !s.trim().is_empty());
        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let port = obj
            .get("port")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
            .and_then(|v| u16::try_from(v).ok());
        return ParsedCommandStreams {
            exit_code,
            status,
            outcome_kind,
            stdout,
            stderr,
            pid,
            process_id,
            command,
            cwd,
            port,
        };
    }
    let (exit_code, stdout, stderr) = parse_exit_and_streams_legacy(output);
    let pid = stdout
        .lines()
        .chain(stderr.lines())
        .chain(output.lines())
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("pid:")
                .or_else(|| trimmed.strip_prefix("pid="))
                .and_then(|rest| rest.trim().split_whitespace().next())
                .and_then(|tok| tok.parse::<i64>().ok())
        });
    ParsedCommandStreams {
        exit_code,
        status: None,
        outcome_kind: None,
        stdout,
        stderr,
        pid,
        process_id: pid.filter(|&p| p > 0).map(|p| p.to_string()),
        command: None,
        cwd: None,
        port: None,
    }
}

pub fn summarize_failure_detail(output: &str) -> Option<String> {
    let streams = parse_command_streams(output);
    let source = if !streams.stderr.trim().is_empty() {
        streams.stderr
    } else if !streams.stdout.trim().is_empty() {
        streams.stdout
    } else {
        output.to_owned()
    };
    let line = source
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(str::to_owned)?;
    let mut end = line.len().min(120);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    Some(line[..end].to_owned())
}

fn parse_exit_and_streams_legacy(output: &str) -> (Option<i32>, String, String) {
    let mut exit_code = None;
    let mut body = output;
    for prefix in ["exit code: ", "exit_code: "] {
        if let Some(rest) = output.strip_prefix(prefix) {
            if let Some((first, tail)) = rest.split_once('\n') {
                exit_code = first.trim().parse::<i32>().ok();
                body = tail;
            } else {
                exit_code = rest.trim().parse::<i32>().ok();
                body = "";
            }
            break;
        }
    }
    if let Some(after_stdout) = body.strip_prefix("stdout:\n") {
        if let Some((out, err)) = after_stdout.split_once("\nstderr:\n") {
            return (exit_code, out.to_owned(), err.to_owned());
        }
        return (exit_code, after_stdout.to_owned(), String::new());
    }
    if let Some((before_err, err)) = body.split_once("\nstderr:\n") {
        let out = before_err.strip_prefix("stdout:").unwrap_or(before_err);
        return (exit_code, out.trim().to_owned(), err.to_owned());
    }
    (exit_code, body.to_owned(), String::new())
}

fn is_no_match_probe_program(request: &ToolRequest) -> bool {
    if request.name != ToolName::RunCommand {
        return false;
    }
    let Some(argv) = request.arguments.get("argv").and_then(Value::as_array) else {
        return false;
    };
    let Some(first) = argv.first().and_then(Value::as_str) else {
        return false;
    };
    let base = std::path::Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first);
    let candidate = if matches!(base, "sh" | "bash" | "zsh" | "dash")
        && argv.get(1).and_then(Value::as_str).is_some_and(|f| f == "-c" || f == "-lc")
    {
        argv.get(2)
            .and_then(Value::as_str)
            .and_then(|script| script.split_whitespace().next())
            .and_then(|tok| std::path::Path::new(tok).file_name().and_then(|s| s.to_str()).or(Some(tok)))
            .unwrap_or("")
    } else {
        base
    };
    matches!(
        candidate,
        "lsof" | "grep" | "rg" | "pgrep" | "find" | "test" | "diff" | "["
    )
}

/// Structured classification of tool and command outputs, separating exit-1 probe
/// `NoMatches` and active background `ProcessRunning` receipts from real errors.
pub fn classify_command_output(request: &ToolRequest, output: &str) -> ParsedCommandOutput {
    let streams = parse_command_streams(output);
    let exit_code = streams.exit_code;
    let stdout = streams.stdout;
    let stderr = streams.stderr;
    let trimmed = output.trim();
    if trimmed.starts_with("Not executed:")
        || trimmed.starts_with("Error:")
        || trimmed.starts_with("Read failed:")
        || trimmed.starts_with("Edit failed:")
        || trimmed.starts_with("Search failed:")
        || trimmed.starts_with("Action cancelled")
        || trimmed.starts_with("Execution outcome uncertain")
        || trimmed.starts_with("The approved action may have a partial effect.")
        || trimmed.starts_with("terminated by signal: ")
    {
        let lower = trimmed.to_ascii_lowercase();
        let kind = if lower.contains("timed out") || lower.contains("deadline exceeded") {
            CommandOutcomeKind::Timeout
        } else if lower.contains("permission denied") || lower.contains("operation not permitted") {
            CommandOutcomeKind::PermissionDenied
        } else {
            CommandOutcomeKind::Failed
        };
        return ParsedCommandOutput {
            exit_code,
            stdout,
            stderr,
            outcome_kind: kind,
        };
    }

    if request.name != ToolName::RunCommand && request.name != ToolName::ProcessStatus {
        return ParsedCommandOutput {
            exit_code,
            stdout,
            stderr,
            outcome_kind: CommandOutcomeKind::Success,
        };
    }

    let explicit_failed = streams.outcome_kind.as_deref() == Some("failed")
        || (streams.status.as_deref() == Some("exited") && exit_code.is_none_or(|c| c != 0))
        || exit_code.is_some_and(|c| c != 0);

    let combined_lower = format!("{}\n{}", stdout, stderr).to_ascii_lowercase();
    let background_req = request
        .arguments
        .get("background")
        .and_then(Value::as_bool)
        == Some(true);
    if !explicit_failed
        && (streams.status.as_deref() == Some("running")
            || streams.outcome_kind.as_deref() == Some("process_running")
            || combined_lower.contains("status: running")
            || combined_lower.contains("status=running")
            || combined_lower.starts_with("background process started")
            || (background_req && (streams.pid.is_some() || combined_lower.contains("pid"))))
    {
        return ParsedCommandOutput {
            exit_code,
            stdout,
            stderr,
            outcome_kind: CommandOutcomeKind::ProcessRunning,
        };
    }

    if let Some(code) = exit_code {
        if code == 0 {
            return ParsedCommandOutput {
                exit_code: Some(0),
                stdout,
                stderr,
                outcome_kind: CommandOutcomeKind::Success,
            };
        }
        if (code == 1 && stderr.trim().is_empty() && is_no_match_probe_program(request))
            || streams.outcome_kind.as_deref() == Some("no_matches")
        {
            return ParsedCommandOutput {
                exit_code: Some(code),
                stdout,
                stderr,
                outcome_kind: CommandOutcomeKind::NoMatches,
            };
        }
        let err_lower = if stderr.trim().is_empty() {
            stdout.to_ascii_lowercase()
        } else {
            stderr.to_ascii_lowercase()
        };
        let kind = if code == 127 || err_lower.contains("command not found") {
            CommandOutcomeKind::MissingCommand
        } else if err_lower.contains("timed out") || err_lower.contains("deadline exceeded") {
            CommandOutcomeKind::Timeout
        } else if err_lower.contains("permission denied")
            || err_lower.contains("operation not permitted")
            || err_lower.contains("eacces")
            || err_lower.contains("eperm")
        {
            CommandOutcomeKind::PermissionDenied
        } else if err_lower.contains("illegal option")
            || err_lower.contains("invalid option")
            || err_lower.contains("unrecognized option")
            || err_lower.contains("unknown option")
            || err_lower.contains("usage:")
        {
            CommandOutcomeKind::InvalidArguments
        } else {
            CommandOutcomeKind::Failed
        };
        return ParsedCommandOutput {
            exit_code: Some(code),
            stdout,
            stderr,
            outcome_kind: kind,
        };
    }

    if explicit_failed {
        return ParsedCommandOutput {
            exit_code,
            stdout,
            stderr,
            outcome_kind: CommandOutcomeKind::Failed,
        };
    }

    ParsedCommandOutput {
        exit_code: None,
        stdout,
        stderr,
        outcome_kind: CommandOutcomeKind::Success,
    }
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
    approval_wait_tx: tokio::sync::watch::Sender<Option<(Uuid, tokio::time::Instant)>>,
    deadline: Arc<Mutex<tokio::time::Instant>>,
    evidence_verification_required: Arc<std::sync::atomic::AtomicBool>,
    evidence_verification_handled: Arc<std::sync::atomic::AtomicBool>,
    execution_tx: tokio::sync::watch::Sender<crate::domain::models::events::ExecutionState>,
    steer_queue: Arc<Mutex<std::collections::VecDeque<crate::domain::models::events::SteerCommand>>>,
    abort_pending_tx: tokio::sync::watch::Sender<bool>,
    ledger: Arc<Mutex<Option<crate::domain::models::execution_ledger::ExecutionLedger>>>,
}

impl ToolControl {
    pub fn new(result_tx: mpsc::UnboundedSender<ToolResult>) -> Self {
        let now = tokio::time::Instant::now();
        let (progress_tx, _) = tokio::sync::watch::channel(None);
        let (approval_wait_tx, _) = tokio::sync::watch::channel(None);
        let (execution_tx, _) = tokio::sync::watch::channel(
            crate::domain::models::events::ExecutionState::Running,
        );
        let (abort_pending_tx, _) = tokio::sync::watch::channel(false);
        Self {
            evidence_verification_required: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            evidence_verification_handled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pending: Arc::new(Mutex::new(None)),
            result_tx,
            progress_tx,
            approval_wait_tx,
            deadline: Arc::new(Mutex::new(now + std::time::Duration::from_secs(900))),
            execution_tx,
            steer_queue: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            abort_pending_tx,
            ledger: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_execution_state(&self, state: crate::domain::models::events::ExecutionState) {
        self.execution_tx.send_replace(state);
    }

    pub fn execution_state(&self) -> crate::domain::models::events::ExecutionState {
        *self.execution_tx.borrow()
    }

    pub fn execution_receiver(
        &self,
    ) -> tokio::sync::watch::Receiver<crate::domain::models::events::ExecutionState> {
        self.execution_tx.subscribe()
    }

    pub fn push_steer(&self, cmd: crate::domain::models::events::SteerCommand) -> bool {
        let trimmed = cmd.text.trim();
        if trimmed.is_empty()
            || cmd.text.len() > 2000
            || cmd.text.chars().any(|c| c.is_control() && c != '\n')
        {
            return false;
        }
        let abort_pending = matches!(
            cmd.mode,
            crate::domain::models::events::SteerMode::ReplanAbortPending
        );
        {
            let mut queue = self.steer_queue.lock().unwrap_or_else(|e| e.into_inner());
            if queue.len() >= 16 {
                queue.pop_front();
            }
            queue.push_back(cmd);
        }
        if abort_pending {
            let _ = self.abort_pending_tx.send(true);
        }
        true
    }

    pub fn drain_steers(&self) -> Vec<crate::domain::models::events::SteerCommand> {
        let mut queue = self.steer_queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.drain(..).collect()
    }

    pub fn abort_pending_receiver(&self) -> tokio::sync::watch::Receiver<bool> {
        self.abort_pending_tx.subscribe()
    }

    pub fn clear_abort_pending(&self) {
        let _ = self.abort_pending_tx.send(false);
    }

    pub fn set_ledger(&self, ledger: crate::domain::models::execution_ledger::ExecutionLedger) {
        *self.ledger.lock().unwrap_or_else(|e| e.into_inner()) = Some(ledger);
    }

    pub fn take_ledger(&self) -> Option<crate::domain::models::execution_ledger::ExecutionLedger> {
        self.ledger.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn snapshot_ledger(
        &self,
    ) -> Option<crate::domain::models::execution_ledger::ExecutionLedger> {
        self.ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update_ledger<F>(&self, f: F)
    where
        F: FnOnce(&mut crate::domain::models::execution_ledger::ExecutionLedger),
    {
        let mut guard = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
        let ledger = guard.get_or_insert_with(Default::default);
        f(ledger);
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

    pub fn approval_wait_receiver(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<(Uuid, tokio::time::Instant)>> {
        self.approval_wait_tx.subscribe()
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

    /// Extends the idle wait while a human approval prompt is active for `call_id`.
    pub fn mark_approval_wait(&self, call_id: Uuid, hold_until: tokio::time::Instant) -> bool {
        if self
            .pending()
            .is_none_or(|pending| pending.call_id != call_id)
        {
            return false;
        }
        self.approval_wait_tx
            .send_replace(Some((call_id, hold_until)));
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

#[cfg(test)]
mod harness_tool_tests {
    use super::*;

    #[test]
    fn compact_definitions_save_tokens_while_preserving_tool_count() {
        let cfg = crate::core::config::Config::default();
        let full = provider_definitions(true);
        let compact = compact_provider_definitions(true);
        assert_eq!(
            full.as_array().unwrap().len(),
            compact.as_array().unwrap().len()
        );
        assert!(
            compact_provider_definition_tokens(&cfg, true)
                < provider_definition_tokens(&cfg, true)
        );
    }

    #[test]
    fn from_provider_detailed_unwraps_double_encoded_json_and_reports_field_errors() {
        let double_encoded = serde_json::json!(r#"{"cwd":"/tmp","argv":["pwd"]}"#).to_string();
        let ok = ToolRequest::from_provider_detailed("run_command", &double_encoded).unwrap();
        assert_eq!(ok.name, ToolName::RunCommand);
        assert_eq!(ok.arguments["cwd"], "/tmp");

        let err = ToolRequest::from_provider_detailed("run_command", r#"{"cwd":"/tmp"}"#).unwrap_err();
        assert_eq!(err.tool_name, "run_command");
        assert!(err.issue.contains("argv"));
        assert!(err.repair_hint.contains("argv"));

        let unknown = ToolRequest::from_provider_detailed("nonexistent_tool", "{}").unwrap_err();
        assert!(unknown.issue.contains("unknown tool name"));
    }

    #[test]
    fn extract_xml_tool_call_parses_leaked_block() {
        let leaked = "Sure, checking now.\n<tool_call>{\"name\":\"view_file\",\"arguments\":{\"path\":\"src/alpha.rs\"}}</tool_call>";
        let (name, args, visible) = extract_xml_tool_call(leaked).unwrap();
        assert_eq!(name, "view_file");
        let req = ToolRequest::from_provider_detailed(&name, &args).unwrap();
        assert_eq!(req.arguments["path"], "src/alpha.rs");
        assert_eq!(visible, "Sure, checking now.");
    }

    #[test]
    fn command_background_process_tools_and_outcome_classification() {
        let bg = ToolRequest::from_provider(
            "run_command",
            serde_json::json!({"cwd": "/tmp", "argv": ["python3", "-m", "http.server", "8000"], "background": true, "wait_ms": 1500}),
        )
        .unwrap();
        assert_eq!(bg.name, ToolName::RunCommand);
        assert_eq!(bg.arguments["background"], true);
        assert_eq!(bg.arguments["wait_ms"], 1500);

        let bg_out = classify_command_output(&bg, "exit code: 0\nstatus: running\npid: 43210\n");
        assert_eq!(bg_out.outcome_kind, CommandOutcomeKind::ProcessRunning);
        assert!(!bg_out.outcome_kind.counts_as_failure());

        let lsof_req = ToolRequest::from_provider(
            "run_command",
            serde_json::json!({"cwd": "/tmp", "argv": ["lsof", "-i", ":8000"]}),
        )
        .unwrap();
        let probe = classify_command_output(&lsof_req, "exit code: 1\nstdout:\n\nstderr:\n");
        assert_eq!(probe.outcome_kind, CommandOutcomeKind::NoMatches);
        assert_eq!(probe.exit_code, Some(1));
        assert!(!probe.outcome_kind.counts_as_failure());

        let bad_flag = classify_command_output(
            &lsof_req,
            "exit code: 2\nstdout:\n\nstderr:\nlsof: illegal option -- Z\n",
        );
        assert_eq!(bad_flag.outcome_kind, CommandOutcomeKind::InvalidArguments);
        assert!(bad_flag.outcome_kind.counts_as_failure());

        let st = ToolRequest::from_provider("process_status", serde_json::json!({"pid": 43210})).unwrap();
        assert_eq!(st.name, ToolName::ProcessStatus);
        assert_eq!(st.arguments["process_id"], "43210");
        let stop = ToolRequest::from_provider("process_stop", serde_json::json!({"process_id": "43210"})).unwrap();
        assert_eq!(stop.name, ToolName::ProcessStop);

        let failed_json = serde_json::json!({
            "exit_code": 1,
            "status": "exited",
            "outcome_kind": "failed",
            "pid": 54321,
            "stdout": "",
            "stderr": "OSError: [Errno 48] Address already in use",
            "command": "python3 -m http.server 8000",
            "cwd": "/tmp",
            "port": 8000
        })
        .to_string();
        let failed_parsed = classify_command_output(&bg, &failed_json);
        assert_eq!(failed_parsed.outcome_kind, CommandOutcomeKind::Failed);
        assert_eq!(failed_parsed.exit_code, Some(1));
        assert!(failed_parsed.outcome_kind.counts_as_failure());
        assert!(failed_parsed.stderr.contains("Address already in use"));

        let running_json = serde_json::json!({
            "exit_code": null,
            "status": "running",
            "outcome_kind": "process_running",
            "pid": 54322,
            "stdout": "Serving HTTP on 0.0.0.0 port 8000",
            "stderr": "",
            "command": "python3 -m http.server 8000",
            "cwd": "/tmp",
            "port": 8000
        })
        .to_string();
        let running_parsed = classify_command_output(&bg, &running_json);
        assert_eq!(running_parsed.outcome_kind, CommandOutcomeKind::ProcessRunning);
        assert!(!running_parsed.outcome_kind.counts_as_failure());
    }
}
