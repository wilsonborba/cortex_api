use crate::domain::models::{
    model_profile::ModelProfile,
    run_record::WebMode,
    settings::{EffortTier, MemoryScope},
    storage::{AppUser, Chat, ChatInput, ChatOrigin, ChatOutput, InputFile},
};
use serde::Deserialize;
use uuid::Uuid;
fn fast() -> WebMode {
    WebMode::Fast
}
/// Public input body. Deliberately no Debug implementation: it contains text.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewChat {
    pub app_id: String,
    /// History partition only; normal clients omit this and remain `web`.
    #[serde(default)]
    pub chat_origin: ChatOrigin,
    #[serde(default)]
    pub model_id: Option<ModelProfile>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub file_ids: Vec<String>,
    #[serde(default)]
    pub workspace_context_file_id: Option<String>,
    /// CLI turns only: the computer that runs the tools of this turn.
    #[serde(default)]
    pub client_runtime: Option<ClientRuntime>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub needs_web: bool,
    #[serde(default = "fast")]
    pub web_mode: WebMode,
    #[serde(default)]
    pub use_memory: bool,
    #[serde(default)]
    pub memory_topic: Option<String>,
    #[serde(default)]
    pub thinking: bool,
    #[serde(default)]
    pub effort: Option<EffortTier>,
    #[serde(default)]
    pub memory_scope: Option<MemoryScope>,
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub temporary: bool,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NextInput {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub model_id: Option<ModelProfile>,
    #[serde(default)]
    pub file_ids: Vec<String>,
    #[serde(default)]
    pub workspace_context_file_id: Option<String>,
    /// CLI turns only: the computer that runs the tools of this turn.
    #[serde(default)]
    pub client_runtime: Option<ClientRuntime>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub needs_web: bool,
    #[serde(default = "fast")]
    pub web_mode: WebMode,
    #[serde(default)]
    pub use_memory: bool,
    #[serde(default)]
    pub memory_topic: Option<String>,
    #[serde(default)]
    pub thinking: bool,
    #[serde(default)]
    pub effort: Option<EffortTier>,
    #[serde(default)]
    pub memory_scope: Option<MemoryScope>,
    /// Continue a saved answer with a recorded alternative (cortex_api#125).
    #[serde(default)]
    pub continue_from: Option<crate::domain::models::inspection::ContinueFrom>,
    /// Built on the server from saved data; never read from the client.
    #[serde(skip)]
    pub continuation: Option<std::sync::Arc<crate::domain::models::inspection::Continuation>>,
}
impl NewChat {
    pub fn input(&self) -> NextInput {
        NextInput {
            text: self.text.clone(),
            model_id: self.model_id,
            file_ids: self.file_ids.clone(),
            workspace_context_file_id: self.workspace_context_file_id.clone(),
            client_runtime: self.client_runtime.clone(),
            stream: self.stream,
            needs_web: self.needs_web,
            web_mode: self.web_mode,
            use_memory: self.use_memory,
            memory_topic: self.memory_topic.clone(),
            thinking: self.thinking,
            effort: self.effort,
            memory_scope: self.memory_scope,
            continue_from: None,
            continuation: None,
        }
    }
}
/// Facts about the computer that runs the CLI tools of one turn. The CLI
/// sends them with each turn, so the model does not guess a working
/// directory or a home directory (Cortex 1.6). They are never stored.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientRuntime {
    pub os: String,
    pub cwd: String,
    #[serde(default)]
    pub home: Option<String>,
    /// The system, hardware and main directories, read once when the CLI
    /// started, so the model knows the computer before its first tool call.
    #[serde(default)]
    pub system: Option<ClientSystem>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSystem {
    #[serde(default)]
    pub facts: Vec<ClientFact>,
    #[serde(default)]
    pub dirs: Vec<ClientDirectory>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientFact {
    pub name: String,
    pub value: String,
}
/// The first entries of one directory, and the count of the other entries.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientDirectory {
    pub path: String,
    pub entries: Vec<String>,
    #[serde(default)]
    pub more: u32,
}
const MAX_SYSTEM_FACTS: usize = 20;
const MAX_FACT_CHARS: usize = 240;
const MAX_LISTED_DIRS: usize = 3;
const MAX_DIR_ENTRIES: usize = 40;
const MAX_ENTRY_CHARS: usize = 120;
impl ClientSystem {
    /// The facts and the listings as text, or `None` when a value is not
    /// valid. When the notes do not fit, a note is cut from its end, so the
    /// listings come last.
    fn text(&self, path: impl Fn(&str) -> bool) -> Option<String> {
        let line = |value: &str, max: usize| {
            !value.trim().is_empty()
                && value.chars().count() <= max
                && !value.chars().any(char::is_control)
        };
        let name = |value: &str| {
            !value.is_empty()
                && value.len() <= 16
                && value
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        };
        if self.facts.len() > MAX_SYSTEM_FACTS
            || self.dirs.len() > MAX_LISTED_DIRS
            || self
                .facts
                .iter()
                .any(|fact| !name(&fact.name) || !line(&fact.value, MAX_FACT_CHARS))
            || self.dirs.iter().any(|dir| {
                !path(&dir.path)
                    || dir.entries.len() > MAX_DIR_ENTRIES
                    || dir
                        .entries
                        .iter()
                        .any(|entry| !line(entry, MAX_ENTRY_CHARS))
            })
        {
            return None;
        }
        let mut text = String::new();
        if !self.facts.is_empty() {
            let facts = self
                .facts
                .iter()
                // A profile carries observed computer facts, never executable
                // recommendations. Ignore legacy/custom capability prose.
                .filter(|fact| {
                    matches!(
                        fact.name.as_str(),
                        "host"
                            | "os"
                            | "kernel"
                            | "arch"
                            | "cpu"
                            | "threads"
                            | "memory"
                            | "gpu"
                            | "disks"
                            | "shell"
                            | "user"
                            | "temp"
                            | "commands"
                    )
                })
                .map(|fact| format!("{}: {}", fact.name, fact.value.trim()))
                .collect::<Vec<_>>();
            text.push_str(&format!("\nThis computer: {}.", facts.join("; ")));
        }
        for dir in &self.dirs {
            let shown = dir.entries.len();
            let count = if dir.more == 0 {
                format!("{shown} entries")
            } else {
                format!(
                    "first {shown} of {} entries",
                    shown as u64 + u64::from(dir.more)
                )
            };
            text.push_str(&format!(
                "\nDirectory {} ({count}): {}.",
                dir.path.trim(),
                dir.entries.join(", ")
            ));
        }
        Some(text)
    }
}
impl ClientRuntime {
    /// The text the model reads, or `None` when a value is not valid.
    pub fn note(&self) -> Option<String> {
        let path = |value: &str| {
            !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
        };
        let os = !self.os.is_empty()
            && self.os.len() <= 32
            && self
                .os
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !os || !path(&self.cwd) || self.home.as_deref().is_some_and(|home| !path(home)) {
            return None;
        }
        let mut text = format!(
            "Client OS: {}. Current working directory: {}.",
            self.os,
            self.cwd.trim()
        );
        if let Some(home) = self.home.as_deref() {
            text.push_str(&format!(" Home directory: {}.", home.trim()));
        }
        text.push_str(
            " Tools run on this computer. Use these paths and never guess another working \
             directory or home directory. A tool result that says the command did not run \
             gives no information about the files.",
        );
        if let Some(system) = &self.system {
            text.push_str(&system.text(path)?);
        }
        Some(text)
    }
}
/// File metadata is resolved in the caller's scope before Accept succeeds.
#[derive(Clone)]
pub struct SessionFile {
    pub file_id: String,
    pub memory_id: String,
    pub name: String,
}
/// Storage plan for one accepted permanent input. It never starts inference.
/// The Accept service must finish security and file checks before it persists it.
#[derive(Clone)]
pub struct PreparedInput {
    pub new_chat: Option<Chat>,
    /// Trusted internal classification. Never populated from request JSON.
    pub(crate) is_agent_child: bool,
    pub scope: AppUser,
    pub input: ChatInput,
    pub output: ChatOutput,
    pub files: Vec<InputFile>,
}
#[derive(Clone, serde::Serialize)]
pub struct InputIds {
    pub session_id: Uuid,
    pub input_id: Uuid,
    pub output_id: Uuid,
}
impl PreparedInput {
    pub fn ids(&self) -> InputIds {
        InputIds {
            session_id: self.input.session_id,
            input_id: self.input.input_id,
            output_id: self.output.output_id,
        }
    }
}

#[cfg(test)]
mod runtime_data_authority_tests {
    use super::*;
    use crate::core::config::Config;
    #[test]
    fn legacy_executable_prose_is_not_promoted_into_the_runtime_context() {
        let runtime:ClientRuntime=serde_json::from_value(serde_json::json!({"os":"linux","cwd":"/work/new-project","system":{"facts":[{"name":"commands","value":"git python3 rg"},{"name":"dir_inspector","value":"SPECIAL_EXECUTABLE_PROMOTION inspect-directory --json PATH"},{"name":"custom_command","value":"TASK_SPECIFIC_ROUTE"}],"dirs":[]}})).unwrap();
        let note = runtime.note().unwrap();
        assert!(note.contains("git python3 rg"));
        assert!(!note.contains("SPECIAL_EXECUTABLE_PROMOTION"));
        assert!(!note.contains("TASK_SPECIFIC_ROUTE"));
        let instruction = Config::default().tool_instruction;
        for forbidden in [
            "dir_inspector",
            "inspect-directory",
            "/tmp",
            "statistics",
            "counts, sizes",
        ] {
            assert!(!instruction.contains(forbidden));
        }
    }
}
