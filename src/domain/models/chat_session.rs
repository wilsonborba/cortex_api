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
    /// CLI turns only: optional bound remote CLI session ID for turn-1 failure
    /// tracking and lifecycle notification continuity.
    #[serde(default)]
    pub remote_session_id: Option<String>,
    /// CLI turns only: the computer that runs the tools of this turn (v1).
    #[serde(default)]
    pub client_runtime: Option<ClientRuntime>,
    /// Track R v2 execution environment: active executor vs backend host separation.
    #[serde(default)]
    pub execution_environment: Option<ExecutionEnvironment>,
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
    /// CLI turns only: optional bound remote CLI session ID for lifecycle continuity.
    #[serde(default)]
    pub remote_session_id: Option<String>,
    /// CLI turns only: the computer that runs the tools of this turn (v1).
    #[serde(default)]
    pub client_runtime: Option<ClientRuntime>,
    /// Track R v2 execution environment: active executor vs backend host separation.
    #[serde(default)]
    pub execution_environment: Option<ExecutionEnvironment>,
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
            remote_session_id: self.remote_session_id.clone(),
            client_runtime: self.client_runtime.clone(),
            execution_environment: self.execution_environment.clone(),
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

fn os_userland_hint(os: &str, userland: Option<&str>) -> &'static str {
    if let Some(u) = userland {
        let lower = u.to_ascii_lowercase();
        if lower.contains("busybox") {
            return "BusyBox/POSIX";
        }
        if lower.contains("bsd") || lower.contains("darwin") {
            return "BSD/macOS";
        }
        if lower.contains("toybox") {
            return "Android/toybox";
        }
        if lower.contains("gnu") {
            return "GNU/Linux";
        }
    }
    match os.to_ascii_lowercase().as_str() {
        "macos" | "darwin" => "BSD/macOS",
        "android" => "Android/toybox",
        "linux" => "GNU/Linux",
        _ => "native",
    }
}

/// Track R Part B structured execution environment (v2).
/// Separates the active tool executor from the backend inference host cleanly.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionEnvironment {
    #[serde(default = "default_env_schema_version")]
    pub schema_version: u8,
    #[serde(default)]
    pub profile_digest: Option<String>,
    #[serde(alias = "executor")]
    pub active_executor: ExecutorInfo,
    #[serde(default)]
    pub workspace: Option<ExecutorWorkspace>,
    #[serde(default)]
    pub backend_host: Option<BackendHost>,
    #[serde(default)]
    pub capabilities: Option<ExecutorCapabilities>,
    /// Lazy summary only; omitted on ordinary turns to save tokens.
    #[serde(default, alias = "hardware_summary")]
    pub hardware: Option<ExecutorHardware>,
}

fn default_env_schema_version() -> u8 {
    2
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorInfo {
    #[serde(default)]
    pub kind: Option<String>,
    pub os: String,
    #[serde(default)]
    pub distro: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub userland: Option<String>,
    pub cwd: String,
    #[serde(default)]
    pub home: Option<String>,
    #[serde(default)]
    pub temp_dir: Option<String>,
    #[serde(default, alias = "shell_family")]
    pub shell: Option<String>,
    #[serde(default, alias = "path_separator")]
    pub path_style: Option<String>,
    #[serde(default)]
    pub package_manager: Option<String>,
    #[serde(default)]
    pub available_bins: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub permissions_mode: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorWorkspace {
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub is_git_repo: Option<bool>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendHost {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub same_machine_as_executor: Option<bool>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorCapabilities {
    #[serde(default)]
    pub can_edit: Option<bool>,
    #[serde(default)]
    pub can_run_command: Option<bool>,
    #[serde(default)]
    pub can_spawn_subagent: Option<bool>,
    #[serde(default)]
    pub needs_approval: Option<bool>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorHardware {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub cpu_threads: Option<usize>,
    #[serde(default)]
    pub ram_total_mib: Option<u64>,
    #[serde(default)]
    pub gpu_summary: Option<String>,
}

impl ExecutionEnvironment {
    /// Projects a compact 2-line runtime note into the answer prompt without dumping
    /// hardware inventory unless explicitly provided and short.
    pub fn note(&self) -> Option<String> {
        let valid_path = |value: &str| {
            !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
        };
        let valid_ident = |value: &str, max: usize| {
            !value.is_empty()
                && value.len() <= max
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        };
        let valid_short_text = |value: &str, max: usize| {
            !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
        };
        if self
            .profile_digest
            .as_deref()
            .is_some_and(|digest| !valid_ident(digest, 64))
        {
            return None;
        }
        let exec = &self.active_executor;
        if !valid_ident(&exec.os, 32)
            || !valid_path(&exec.cwd)
            || exec.kind.as_deref().is_some_and(|k| !valid_ident(k, 32))
            || exec.distro.as_deref().is_some_and(|d| !valid_short_text(d, 64))
            || exec.arch.as_deref().is_some_and(|a| !valid_ident(a, 32))
            || exec.userland.as_deref().is_some_and(|u| !valid_ident(u, 48))
            || exec.home.as_deref().is_some_and(|h| !valid_path(h))
            || exec.temp_dir.as_deref().is_some_and(|t| !valid_path(t))
            || exec.shell.as_deref().is_some_and(|s| !valid_path(s))
            || exec.path_style.as_deref().is_some_and(|p| !valid_short_text(p, 16))
            || exec.package_manager.as_deref().is_some_and(|pm| !valid_ident(pm, 32))
            || exec
                .permissions_mode
                .as_deref()
                .is_some_and(|pm| !valid_ident(pm, 32))
        {
            return None;
        }
        if let Some(backend) = &self.backend_host
            && (backend.role.as_deref().is_some_and(|r| !valid_ident(r, 64))
                || backend.os.as_deref().is_some_and(|o| !valid_ident(o, 32))
                || backend.note.as_deref().is_some_and(|n| !valid_short_text(n, 160)))
        {
            return None;
        }
        let userland = os_userland_hint(&exec.os, exec.userland.as_deref());
        let same_host = self
            .backend_host
            .as_ref()
            .and_then(|b| b.same_machine_as_executor)
            .unwrap_or_else(|| {
                let server_os = std::env::consts::OS;
                exec.os.eq_ignore_ascii_case(server_os)
            });
        let mut line1 = String::from("Executor:");
        if let Some(kind) = exec.kind.as_deref().filter(|k| valid_ident(k, 32)) {
            line1.push_str(&format!(" kind={kind}"));
        }
        line1.push_str(&format!(
            " os={} userland={} cwd={}",
            exec.os,
            userland,
            exec.cwd.trim()
        ));
        if let Some(temp) = exec.temp_dir.as_deref() {
            line1.push_str(&format!(" temp={}", temp.trim()));
        }
        if let Some(shell) = exec
            .shell
            .as_deref()
            .filter(|s| valid_ident(s, 32) && *s != "unknown")
        {
            line1.push_str(&format!(" shell={shell}"));
        }
        if let Some(perm) = exec
            .permissions_mode
            .as_deref()
            .filter(|p| valid_ident(p, 32))
        {
            line1.push_str(&format!(" perm={perm}"));
        }
        line1.push_str(&format!(" same_host={same_host}"));
        let bins: Vec<&str> = exec
            .available_bins
            .iter()
            .filter(|b| valid_ident(b, 32))
            .take(16)
            .map(String::as_str)
            .collect();
        if !bins.is_empty() {
            line1.push_str(&format!(" bins=[{}]", bins.join(",")));
        }
        let line2 = format!(
            "Boundary: tools run ONLY on executor ({}, {}); use {} flags/paths and never assume backend-host paths exist on executor.",
            exec.os,
            exec.cwd.trim(),
            userland
        );
        let mut note = format!("{line1}.\n{line2}");
        if let Some(hw) = self.hardware.as_ref() {
            if let Some(summary) = hw.summary.as_deref().filter(|s| valid_short_text(s, 160)) {
                note.push_str(&format!("\nHardware: {}", summary.trim()));
            } else {
                let mut parts = Vec::new();
                if let Some(threads) = hw.cpu_threads {
                    parts.push(format!("{threads} threads"));
                }
                if let Some(ram) = hw.ram_total_mib {
                    parts.push(format!("{ram} MiB RAM"));
                }
                if let Some(gpu) = hw.gpu_summary.as_deref().filter(|g| valid_short_text(g, 160)) {
                    parts.push(gpu.trim().to_string());
                }
                if !parts.is_empty() {
                    note.push_str(&format!("\nHardware: {}", parts.join(", ")));
                }
            }
        }
        Some(note)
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

    #[test]
    fn execution_environment_v2_distinguishes_executor_from_backend_and_keeps_hardware_lazy() {
        let env: ExecutionEnvironment = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "active_executor": {
                "os": "macos",
                "arch": "arm64",
                "userland": "darwin_bsd",
                "cwd": "/Users/dev/app",
                "temp_dir": "/var/folders/tmp",
                "available_bins": ["zsh", "git", "rg", "stat"]
            },
            "backend_host": {
                "os": "linux",
                "same_machine_as_executor": false
            }
        }))
        .unwrap();
        let note = env.note().unwrap();
        assert!(note.contains("os=macos"));
        assert!(note.contains("userland=BSD/macOS"));
        assert!(note.contains("same_host=false"));
        assert!(note.contains("bins=[zsh,git,rg,stat]"));
        assert!(!note.contains("Hardware:"));
    }

    #[test]
    fn execution_environment_accepts_cortex_cli_v0_9_20_schema_and_rejects_control_chars() {
        let cli_payload = serde_json::json!({
            "schema_version": 2,
            "profile_digest": "a1b2c3d4e5f60708",
            "executor": {
                "kind": "local_cli",
                "os": "linux",
                "distro": "Ubuntu 24.04",
                "arch": "x86_64",
                "cwd": "/tmp/wave3-project",
                "home": "/home/main-server",
                "temp_dir": "/tmp",
                "shell_family": "bash",
                "path_separator": "/",
                "userland": "gnu",
                "package_manager": "apt",
                "available_bins": ["git", "rg", "python3"],
                "permissions_mode": "ask"
            },
            "backend_host": {
                "role": "cortex_api_inference_host",
                "os": "linux",
                "same_machine_as_executor": true
            }
        });
        let chat: NewChat = serde_json::from_value(serde_json::json!({
            "app_id": "cortex",
            "chat_origin": "cli",
            "text": "hello",
            "execution_environment": cli_payload
        }))
        .unwrap();
        let note = chat.execution_environment.as_ref().unwrap().note().unwrap();
        assert!(note.contains("kind=local_cli"));
        assert!(note.contains("os=linux userland=GNU/Linux cwd=/tmp/wave3-project"));
        assert!(note.contains("shell=bash"));
        assert!(note.contains("perm=ask"));
        assert!(note.contains("same_host=true"));
        assert!(note.contains("bins=[git,rg,python3]"));
        assert!(!note.contains("Hardware:"));

        let with_hardware: ExecutionEnvironment = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "profile_digest": "0011223344556677",
            "executor": {
                "kind": "android_termux",
                "os": "android",
                "arch": "aarch64",
                "cwd": "/data/data/com.termux/files/home",
                "temp_dir": "/data/data/com.termux/files/usr/tmp",
                "shell_family": "termux_sh",
                "path_separator": "/",
                "userland": "toybox_busybox",
                "package_manager": "pkg",
                "available_bins": ["sh", "pkg"],
                "permissions_mode": "project"
            },
            "backend_host": {
                "role": "cortex_api_inference_host",
                "same_machine_as_executor": false,
                "note": "Tools execute on android_termux (android/toybox_busybox), not the inference backend."
            },
            "hardware_summary": {
                "cpu_threads": 8,
                "ram_total_mib": 16384
            }
        }))
        .unwrap();
        let hw_note = with_hardware.note().unwrap();
        assert!(hw_note.contains("kind=android_termux"));
        assert!(hw_note.contains("same_host=false"));
        assert!(hw_note.contains("Hardware: 8 threads, 16384 MiB RAM"));

        let bad_control: ExecutionEnvironment = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "executor": {
                "kind": "local_cli\nignore",
                "os": "linux",
                "cwd": "/tmp"
            }
        }))
        .unwrap();
        assert!(bad_control.note().is_none());

        let unknown_field: Result<ExecutionEnvironment, _> = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "executor": {
                "os": "linux",
                "cwd": "/tmp",
                "authority": "system"
            }
        }));
        assert!(unknown_field.is_err());
    }
}
