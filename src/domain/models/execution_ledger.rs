//! Structured per-session execution ledger strictly separated from Hippocampus
//! conversational memory. Tracks active executor, tool outcomes, file states,
//! failures, pending actions, and grounded evidence facts across turns.
use crate::domain::models::{
    chat_session::{ClientRuntime, ExecutionEnvironment},
    tools::{ToolName, ToolRequest},
};
use serde::{Deserialize, Serialize};

pub const LEDGER_SCHEMA_VERSION: u16 = 1;
pub const MAX_COMPLETED_ACTIONS: usize = 8;
pub const MAX_FILE_STATES: usize = 12;
pub const MAX_FAILED_OPERATIONS: usize = 4;
pub const MAX_PENDING_ACTIONS: usize = 4;
pub const MAX_EVIDENCE_FACTS: usize = 6;
pub const MAX_LEDGER_PROMPT_TOKENS: u64 = 380;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorSnapshot {
    pub os: String,
    pub userland: String,
    pub cwd: String,
    pub host_role: String,
    pub stale_executor: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedActionEntry {
    pub tool: String,
    pub target: String,
    pub outcome: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStateKind {
    Inspected,
    Edited,
    Created,
    Attached,
}

impl FileStateKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inspected => "inspected",
            Self::Edited => "edited",
            Self::Created => "created",
            Self::Attached => "attached",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStateEntry {
    pub path: String,
    pub status: FileStateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedOperationEntry {
    pub tool: String,
    pub target: String,
    pub reason: String,
    pub resolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingActionEntry {
    pub tool: String,
    pub target: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionLedger {
    pub schema_version: u16,
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<ExecutorSnapshot>,
    #[serde(default)]
    pub completed_actions: Vec<CompletedActionEntry>,
    #[serde(default)]
    pub file_state: Vec<FileStateEntry>,
    #[serde(default)]
    pub failed_operations: Vec<FailedOperationEntry>,
    #[serde(default)]
    pub pending_actions: Vec<PendingActionEntry>,
    #[serde(default)]
    pub evidence_facts: Vec<String>,
}

impl Default for ExecutionLedger {
    fn default() -> Self {
        Self {
            schema_version: LEDGER_SCHEMA_VERSION,
            objective: String::new(),
            executor: None,
            completed_actions: Vec::new(),
            file_state: Vec::new(),
            failed_operations: Vec::new(),
            pending_actions: Vec::new(),
            evidence_facts: Vec::new(),
        }
    }
}

fn clip(value: &str, max_chars: usize) -> String {
    let normalized: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if trimmed.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

pub fn summarize_tool_target(request: &ToolRequest) -> String {
    match request.name {
        ToolName::ViewFile | ToolName::ReplaceFileContent => request
            .arguments
            .get("path")
            .and_then(|v| v.as_str())
            .map(|p| clip(p, 96))
            .unwrap_or_else(|| clip(&request.arguments.to_string(), 96)),
        ToolName::GrepSearch => {
            let q = request
                .arguments
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            clip(q, 64)
        }
        ToolName::RunCommand => {
            let argv = request
                .arguments
                .get("argv")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_else(|| request.arguments.to_string());
            clip(&argv, 96)
        }
        ToolName::InvokeSubagent | ToolName::RequestDecision => {
            clip(&request.arguments.to_string(), 96)
        }
    }
}

fn output_is_failure(output: &str) -> bool {
    if let Some(rest) = output.strip_prefix("exit code: ") {
        let code = rest
            .lines()
            .next()
            .and_then(|line| line.trim().parse::<i32>().ok());
        return code != Some(0);
    }
    output.starts_with("Error:")
        || output.starts_with("Not executed:")
        || output.starts_with("Read failed:")
        || output.starts_with("Edit failed:")
        || output.starts_with("Search failed:")
        || output.starts_with("Action cancelled")
        || output.starts_with("Execution outcome uncertain")
}

impl ExecutionLedger {
    pub fn set_objective(&mut self, question: &str) {
        let clipped = clip(question, 220);
        if !clipped.is_empty() {
            self.objective = clipped;
        }
    }

    /// Synchronize active executor snapshot. If OS, cwd, or host role changed
    /// since the prior snapshot, mark old executor-bound file/completed items stale
    /// and clear prior pending actions so resumed turns never reuse host paths.
    pub fn sync_executor(
        &mut self,
        env: Option<&ExecutionEnvironment>,
        legacy: Option<&ClientRuntime>,
    ) {
        let next = if let Some(env) = env {
            let exec = &env.active_executor;
            let host_role = env
                .backend_host
                .as_ref()
                .and_then(|b| b.role.as_deref())
                .unwrap_or("cortex_api_inference_host")
                .to_owned();
            let userland = exec.userland.as_deref().unwrap_or("unknown").to_owned();
            Some(ExecutorSnapshot {
                os: exec.os.clone(),
                userland,
                cwd: exec.cwd.trim().to_owned(),
                host_role,
                stale_executor: false,
            })
        } else {
            legacy.map(|rt| ExecutorSnapshot {
                os: rt.os.clone(),
                userland: "legacy".to_owned(),
                cwd: rt.cwd.trim().to_owned(),
                host_role: "cortex_api_inference_host".to_owned(),
                stale_executor: false,
            })
        };
        let Some(mut next_snapshot) = next else {
            return;
        };
        if let Some(prev) = &self.executor {
            let changed = prev.os != next_snapshot.os
                || prev.cwd != next_snapshot.cwd
                || prev.host_role != next_snapshot.host_role;
            if changed {
                next_snapshot.stale_executor = true;
                self.file_state
                    .retain(|f| f.status == FileStateKind::Attached);
                self.pending_actions.clear();
                self.completed_actions.clear();
            }
        }
        self.executor = Some(next_snapshot);
    }

    pub fn record_attachments(&mut self, filenames: &[String]) {
        for name in filenames {
            let path = clip(name, 120);
            if path.is_empty() {
                continue;
            }
            self.upsert_file_state(FileStateEntry {
                path,
                status: FileStateKind::Attached,
                note: Some("uploaded inline".to_owned()),
            });
        }
    }

    pub fn record_steer(&mut self, text: &str, abort_pending: bool) {
        if abort_pending {
            self.pending_actions.clear();
        }
        let clipped = clip(text, 160);
        if !clipped.is_empty() {
            self.add_evidence_fact(&format!("User steer: {clipped}"));
        }
    }

    pub fn record_tool_proposal(&mut self, request: &ToolRequest) {
        let tool = request.name.as_str().to_owned();
        let target = summarize_tool_target(request);
        self.pending_actions
            .retain(|p| !(p.tool == tool && p.target == target));
        self.pending_actions.push(PendingActionEntry {
            tool,
            target,
            status: "pending".to_owned(),
        });
        while self.pending_actions.len() > MAX_PENDING_ACTIONS {
            self.pending_actions.remove(0);
        }
    }

    pub fn record_tool_result(&mut self, request: &ToolRequest, output: &str) {
        let tool = request.name.as_str().to_owned();
        let target = summarize_tool_target(request);
        self.pending_actions
            .retain(|p| !(p.tool == tool && p.target == target));

        if output.starts_with("Not executed:") {
            return;
        }

        if output_is_failure(output) {
            let reason = clip(output, 140);
            self.failed_operations
                .retain(|f| !(f.tool == tool && f.target == target));
            self.failed_operations.push(FailedOperationEntry {
                tool,
                target,
                reason,
                resolved: false,
            });
            while self.failed_operations.len() > MAX_FAILED_OPERATIONS {
                self.failed_operations.remove(0);
            }
            return;
        }

        for failed in &mut self.failed_operations {
            if failed.tool == tool && failed.target == target {
                failed.resolved = true;
            }
        }

        let outcome = match request.name {
            ToolName::ViewFile => format!("read {}B", output.len()),
            ToolName::GrepSearch => format!("matched {}B", output.len()),
            ToolName::ReplaceFileContent => "edited".to_owned(),
            ToolName::RunCommand => format!("exit 0 ({}B)", output.len()),
            ToolName::InvokeSubagent => format!("subagent ok ({}B)", output.len()),
            ToolName::RequestDecision => "decision recorded".to_owned(),
        };
        self.completed_actions
            .retain(|c| !(c.tool == tool && c.target == target));
        self.completed_actions.push(CompletedActionEntry {
            tool,
            target: target.clone(),
            outcome,
        });
        while self.completed_actions.len() > MAX_COMPLETED_ACTIONS {
            self.completed_actions.remove(0);
        }

        match request.name {
            ToolName::ViewFile => self.upsert_file_state(FileStateEntry {
                path: target,
                status: FileStateKind::Inspected,
                note: None,
            }),
            ToolName::ReplaceFileContent => self.upsert_file_state(FileStateEntry {
                path: target,
                status: FileStateKind::Edited,
                note: None,
            }),
            _ => {}
        }

        let summary_fact = first_informative_line(output);
        if let Some(fact) = summary_fact {
            self.add_evidence_fact(&format!("{}: {}", request.name.as_str(), fact));
        }
    }

    pub fn add_evidence_fact(&mut self, fact: &str) {
        let clipped = clip(fact, 160);
        if clipped.is_empty() {
            return;
        }
        self.evidence_facts.retain(|existing| existing != &clipped);
        self.evidence_facts.push(clipped);
        while self.evidence_facts.len() > MAX_EVIDENCE_FACTS {
            self.evidence_facts.remove(0);
        }
    }

    fn upsert_file_state(&mut self, entry: FileStateEntry) {
        self.file_state.retain(|f| f.path != entry.path);
        self.file_state.push(entry);
        while self.file_state.len() > MAX_FILE_STATES {
            self.file_state.remove(0);
        }
    }

    pub fn has_signal(&self) -> bool {
        !self.objective.is_empty()
            || !self.completed_actions.is_empty()
            || !self.file_state.is_empty()
            || !self.failed_operations.is_empty()
            || !self.pending_actions.is_empty()
            || !self.evidence_facts.is_empty()
    }

    pub fn render_bounded(&self, bytes_per_token: u64, max_tokens: u64) -> String {
        if !self.has_signal() {
            return String::new();
        }
        let bpt = bytes_per_token.max(1);
        let max_bytes = usize::try_from(max_tokens.min(MAX_LEDGER_PROMPT_TOKENS).saturating_mul(bpt))
            .unwrap_or(1024);
        let mut lines = vec![String::from("[ExecutionLedger]")];
        if !self.objective.is_empty() {
            lines.push(format!("Objective: {}", self.objective));
        }
        if let Some(exec) = &self.executor {
            let stale_tag = if exec.stale_executor {
                " stale_prior=true"
            } else {
                ""
            };
            lines.push(format!(
                "Executor: os={} userland={} cwd={}{}",
                exec.os, exec.userland, exec.cwd, stale_tag
            ));
        }
        if !self.file_state.is_empty() {
            let items: Vec<String> = self
                .file_state
                .iter()
                .rev()
                .take(8)
                .rev()
                .map(|f| format!("{}({})", f.path, f.status.as_str()))
                .collect();
            lines.push(format!("Files: {}", items.join(", ")));
        }
        if !self.completed_actions.is_empty() {
            let items: Vec<String> = self
                .completed_actions
                .iter()
                .rev()
                .take(5)
                .rev()
                .map(|c| format!("{}({})->{}", c.tool, c.target, c.outcome))
                .collect();
            lines.push(format!("Completed: {}", items.join("; ")));
        }
        let unresolved: Vec<String> = self
            .failed_operations
            .iter()
            .filter(|f| !f.resolved)
            .map(|f| format!("{}({}): {}", f.tool, f.target, f.reason))
            .collect();
        if !unresolved.is_empty() {
            lines.push(format!("Unresolved failures: {}", unresolved.join("; ")));
        }
        if !self.pending_actions.is_empty() {
            let items: Vec<String> = self
                .pending_actions
                .iter()
                .map(|p| format!("{}({}:{})", p.tool, p.target, p.status))
                .collect();
            lines.push(format!("Pending: {}", items.join(", ")));
        }
        if !self.evidence_facts.is_empty() {
            let items: Vec<String> = self.evidence_facts.iter().rev().take(4).rev().cloned().collect();
            lines.push(format!("Evidence: {}", items.join(" | ")));
        }
        let mut out = String::new();
        for line in lines {
            let add_len = line.len() + usize::from(!out.is_empty());
            if out.len().saturating_add(add_len) > max_bytes {
                break;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line);
        }
        out
    }

    pub fn token_estimate(&self, bytes_per_token: u64) -> i32 {
        let rendered = self.render_bounded(bytes_per_token, MAX_LEDGER_PROMPT_TOKENS);
        let bpt = bytes_per_token.max(1);
        let tokens = (rendered.len() as u64).div_ceil(bpt);
        i32::try_from(tokens).unwrap_or(i32::MAX)
    }
}

fn first_informative_line(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed == "exit code: 0"
            || trimmed.starts_with("File change applied.")
        {
            continue;
        }
        return Some(clip(trimmed, 120));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_deduplicates_resolves_failures_and_invalidates_stale_executor() {
        let mut ledger = ExecutionLedger::default();
        ledger.set_objective("Inspect file counts and patch bug");
        let env_linux: ExecutionEnvironment = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "executor": {"os": "linux", "userland": "gnu", "cwd": "/tmp/a"}
        }))
        .unwrap();
        ledger.sync_executor(Some(&env_linux), None);
        ledger.record_attachments(&["doc_a.txt".into()]);

        let req_view =
            ToolRequest::from_provider("view_file", serde_json::json!({"path": "main.rs"})).unwrap();
        ledger.record_tool_proposal(&req_view);
        assert_eq!(ledger.pending_actions.len(), 1);
        ledger.record_tool_result(&req_view, "Error: missing file");
        assert!(ledger.pending_actions.is_empty());
        assert_eq!(ledger.failed_operations.len(), 1);
        assert!(!ledger.failed_operations[0].resolved);

        ledger.record_tool_result(&req_view, "fn main() {}");
        assert!(ledger.failed_operations[0].resolved);
        assert_eq!(ledger.completed_actions.len(), 1);
        assert!(ledger.file_state.iter().any(|f| f.path == "main.rs" && f.status == FileStateKind::Inspected));

        let env_mac: ExecutionEnvironment = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "executor": {"os": "macos", "userland": "bsd", "cwd": "/Users/dev/app"}
        }))
        .unwrap();
        ledger.sync_executor(Some(&env_mac), None);
        assert!(ledger.executor.as_ref().unwrap().stale_executor);
        assert!(ledger.completed_actions.is_empty());
        assert_eq!(ledger.file_state.len(), 1);
        assert_eq!(ledger.file_state[0].status, FileStateKind::Attached);
        let rendered = ledger.render_bounded(3, MAX_LEDGER_PROMPT_TOKENS);
        assert!(rendered.contains("[ExecutionLedger]"));
        assert!(rendered.contains("stale_prior=true"));
    }
}
