//! Structured per-session execution ledger strictly separated from Hippocampus
//! conversational memory. Tracks active executor, tool outcomes, file states,
//! failures, pending actions, and grounded evidence facts across turns.
use crate::domain::models::{
    chat_session::{ClientRuntime, ExecutionEnvironment},
    events::{TaskStep, TaskStepStatus},
    tools::{
        CommandOutcomeKind, ToolName, ToolRequest, classify_command_output, parse_command_streams,
    },
};
use serde::{Deserialize, Serialize};

pub const LEDGER_SCHEMA_VERSION: u16 = 1;
pub const MAX_COMPLETED_ACTIONS: usize = 8;
pub const MAX_FILE_STATES: usize = 12;
pub const MAX_FAILED_OPERATIONS: usize = 4;
pub const MAX_PENDING_ACTIONS: usize = 4;
pub const MAX_EVIDENCE_FACTS: usize = 6;
pub const MAX_ACTIVE_PROCESSES: usize = 8;
pub const MAX_COMPLETED_TURN_SUMMARIES: usize = 4;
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
pub struct ActiveProcessEntry {
    pub process_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    pub command: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub status: String,
    pub started_at: String,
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
    #[serde(default)]
    pub task_steps: Vec<TaskStep>,
    #[serde(default)]
    pub active_processes: Vec<ActiveProcessEntry>,
    #[serde(default)]
    pub completed_turn_summaries: Vec<String>,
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
            task_steps: Vec::new(),
            active_processes: Vec::new(),
            completed_turn_summaries: Vec::new(),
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
        ToolName::ProcessStatus | ToolName::ProcessStop => request
            .arguments
            .get("process_id")
            .and_then(|v| v.as_str())
            .map(|id| clip(id, 48))
            .unwrap_or_else(|| clip(&request.arguments.to_string(), 48)),
        ToolName::ListAccountConversations => request
            .arguments
            .get("origin")
            .and_then(|v| v.as_str())
            .map(|o| clip(o, 24))
            .unwrap_or_else(|| "all".to_owned()),
        ToolName::ListAccountFiles => "account_files".to_owned(),
        ToolName::SearchMemory | ToolName::WebSearch => request
            .arguments
            .get("query")
            .and_then(|v| v.as_str())
            .map(|q| clip(q, 64))
            .unwrap_or_else(|| clip(&request.arguments.to_string(), 64)),
        ToolName::InvokeSubagent | ToolName::RequestDecision => {
            clip(&request.arguments.to_string(), 96)
        }
    }
}

fn split_plan_steps(question: &str) -> Vec<TaskStep> {
    let trimmed = question.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let normalized = trimmed
        .replace("; then ", " |STEP| ")
        .replace(", then ", " |STEP| ")
        .replace(" and then ", " |STEP| ")
        .replace("; ", " |STEP| ");
    let mut parts: Vec<String> = normalized
        .split("|STEP|")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clip(s, 72))
        .collect();
    if parts.len() < 2 {
        let with_breaks = trimmed
            .split_whitespace()
            .enumerate()
            .fold(String::new(), |mut acc, (idx, tok)| {
                let is_marker = tok.len() == 2
                    && tok.as_bytes()[0].is_ascii_digit()
                    && matches!(tok.as_bytes()[1], b'.' | b')');
                if is_marker && idx > 0 {
                    acc.push('\n');
                } else if !acc.is_empty() {
                    acc.push(' ');
                }
                acc.push_str(tok);
                acc
            });
        let source = if trimmed.lines().count() > 1 {
            trimmed.to_owned()
        } else {
            with_breaks
        };
        let numbered: Vec<String> = source
            .lines()
            .map(str::trim)
            .filter(|l| {
                (l.len() > 3
                    && l.as_bytes()[0].is_ascii_digit()
                    && matches!(l.as_bytes()[1], b'.' | b')'))
                    || l.starts_with("- ")
            })
            .map(|l| {
                let text = l
                    .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ')' || c == '-')
                    .trim();
                clip(text, 72)
            })
            .filter(|s| !s.is_empty())
            .collect();
        if numbered.len() >= 2 {
            parts = numbered;
        }
    }
    if parts.len() < 2 {
        return Vec::new();
    }
    parts
        .into_iter()
        .take(6)
        .enumerate()
        .map(|(idx, title)| TaskStep {
            id: format!("step_{}", idx + 1),
            title,
            status: if idx == 0 {
                TaskStepStatus::InProgress
            } else {
                TaskStepStatus::Pending
            },
        })
        .collect()
}

impl ExecutionLedger {
    /// Start a new non-steering turn: archive any finished prior-turn steps into
    /// compact turn summaries and clear per-turn task_steps and pending_actions,
    /// while preserving durable session state (active_processes, executor, file_state).
    pub fn begin_turn(&mut self, question: &str) {
        let next_obj = clip(question, 220);
        if !self.objective.is_empty() && self.objective != next_obj {
            let has_finished = self.task_steps.iter().any(|s| {
                matches!(
                    s.status,
                    TaskStepStatus::Completed | TaskStepStatus::Failed | TaskStepStatus::Cancelled
                )
            });
            if has_finished {
                let done = self
                    .task_steps
                    .iter()
                    .filter(|s| s.status == TaskStepStatus::Completed)
                    .count();
                let summary = format!("{} ({done}/{})", clip(&self.objective, 90), self.task_steps.len());
                if self.completed_turn_summaries.last().map(String::as_str) != Some(summary.as_str()) {
                    self.completed_turn_summaries.push(summary);
                    while self.completed_turn_summaries.len() > MAX_COMPLETED_TURN_SUMMARIES {
                        self.completed_turn_summaries.remove(0);
                    }
                }
            }
            self.task_steps.clear();
        }
        self.pending_actions.clear();
        self.failed_operations.retain(|f| !f.resolved);
        self.set_objective(question);
    }

    pub fn set_objective(&mut self, question: &str) {
        let clipped = clip(question, 220);
        if !clipped.is_empty() {
            if self.objective != clipped && self.task_steps.is_empty() {
                self.task_steps = split_plan_steps(question);
            }
            self.objective = clipped;
        }
    }

    pub fn task_progress(&self) -> Option<(usize, usize, Vec<TaskStep>)> {
        if self.task_steps.len() < 2 {
            return None;
        }
        let completed = self
            .task_steps
            .iter()
            .filter(|s| s.status == TaskStepStatus::Completed)
            .count();
        Some((completed, self.task_steps.len(), self.task_steps.clone()))
    }

    pub fn finalize_task_steps(&mut self, succeeded: bool, cancelled: bool) {
        if self.task_steps.len() < 2 {
            return;
        }
        for step in &mut self.task_steps {
            if matches!(step.status, TaskStepStatus::InProgress | TaskStepStatus::Pending) {
                step.status = if cancelled {
                    TaskStepStatus::Cancelled
                } else if succeeded {
                    TaskStepStatus::Completed
                } else {
                    TaskStepStatus::Failed
                };
            }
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
                self.active_processes.clear();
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
        if let Some(idx) = self
            .task_steps
            .iter()
            .position(|s| s.status == TaskStepStatus::Pending)
            && !self
                .task_steps
                .iter()
                .any(|s| s.status == TaskStepStatus::InProgress)
        {
            self.task_steps[idx].status = TaskStepStatus::InProgress;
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

        let parsed = classify_command_output(request, output);
        let streams = parse_command_streams(output);
        if parsed.outcome_kind.counts_as_failure() {
            if matches!(request.name, ToolName::ProcessStatus | ToolName::ProcessStop)
                && let Some(pid_ref) = request.arguments.get("process_id").and_then(|v| v.as_str())
            {
                let lower = output.to_ascii_lowercase();
                if lower.contains("not found") || lower.contains("exited") || lower.contains("not running") {
                    self.active_processes.retain(|p| {
                        p.process_id != pid_ref && p.pid.map(|n| n.to_string()).as_deref() != Some(pid_ref)
                    });
                }
            }
            let reason = format!(
                "{}: {}",
                parsed.outcome_kind.as_str(),
                clip(
                    if parsed.stderr.trim().is_empty() {
                        output
                    } else {
                        &parsed.stderr
                    },
                    120
                )
            );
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
            if let Some(active) = self
                .task_steps
                .iter_mut()
                .find(|s| s.status == TaskStepStatus::InProgress)
            {
                active.status = TaskStepStatus::Failed;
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
            ToolName::RunCommand => match parsed.outcome_kind {
                CommandOutcomeKind::NoMatches => "no_matches (exit 1)".to_owned(),
                CommandOutcomeKind::ProcessRunning => {
                    if let Some(code) = parsed.exit_code {
                        format!("running (exit {code})")
                    } else {
                        "running".to_owned()
                    }
                }
                _ => format!("exit 0 ({}B)", output.len()),
            },
            ToolName::ProcessStatus => format!("{} ({}B)", parsed.outcome_kind.as_str(), output.len()),
            ToolName::ProcessStop => "stopped".to_owned(),
            ToolName::InvokeSubagent => format!("subagent ok ({}B)", output.len()),
            ToolName::RequestDecision => "decision recorded".to_owned(),
            ToolName::ListAccountConversations
            | ToolName::ListAccountFiles
            | ToolName::SearchMemory
            | ToolName::WebSearch => format!("ok ({}B)", output.len()),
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

        if let Some(idx) = self
            .task_steps
            .iter()
            .position(|s| matches!(s.status, TaskStepStatus::InProgress | TaskStepStatus::Failed))
        {
            self.task_steps[idx].status = TaskStepStatus::Completed;
            if let Some(next) = self
                .task_steps
                .iter_mut()
                .skip(idx + 1)
                .find(|s| s.status == TaskStepStatus::Pending)
            {
                next.status = TaskStepStatus::InProgress;
            }
        }

        match request.name {
            ToolName::RunCommand if parsed.outcome_kind == CommandOutcomeKind::ProcessRunning => {
                let req_cmd = request
                    .arguments
                    .get("argv")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let req_cwd = request
                    .arguments
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let pid = streams.pid;
                let process_id = streams
                    .process_id
                    .clone()
                    .or_else(|| pid.map(|p| p.to_string()))
                    .unwrap_or_else(|| clip(&req_cmd, 32));
                self.upsert_active_process(ActiveProcessEntry {
                    process_id,
                    pid,
                    command: clip(&streams.command.unwrap_or(req_cmd), 96),
                    cwd: clip(&streams.cwd.unwrap_or(req_cwd), 96),
                    port: streams.port,
                    status: "running".to_owned(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                });
            }
            ToolName::ProcessStatus => {
                if let Some(pid_ref) = request.arguments.get("process_id").and_then(|v| v.as_str()) {
                    if streams.status.as_deref() == Some("exited")
                        || output.to_ascii_lowercase().contains("exited")
                    {
                        self.active_processes.retain(|p| {
                            p.process_id != pid_ref
                                && p.pid.map(|n| n.to_string()).as_deref() != Some(pid_ref)
                        });
                    } else if parsed.outcome_kind == CommandOutcomeKind::ProcessRunning {
                        for proc_entry in &mut self.active_processes {
                            if proc_entry.process_id == pid_ref
                                || proc_entry.pid.map(|n| n.to_string()).as_deref() == Some(pid_ref)
                            {
                                proc_entry.status = "running".to_owned();
                                if proc_entry.port.is_none() {
                                    proc_entry.port = streams.port;
                                }
                            }
                        }
                    }
                }
            }
            ToolName::ProcessStop => {
                if let Some(pid_ref) = request.arguments.get("process_id").and_then(|v| v.as_str()) {
                    self.active_processes.retain(|p| {
                        p.process_id != pid_ref
                            && p.pid.map(|n| n.to_string()).as_deref() != Some(pid_ref)
                    });
                }
            }
            _ => {}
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

        let summary_fact = if !parsed.stdout.trim().is_empty() {
            first_informative_line(&parsed.stdout)
        } else if parsed.outcome_kind == CommandOutcomeKind::NoMatches {
            Some("no matching process or entries (exit 1)".to_owned())
        } else {
            first_informative_line(output)
        };
        if let Some(fact) = summary_fact {
            self.add_evidence_fact(&format!("{}: {}", request.name.as_str(), fact));
        }
    }

    fn upsert_active_process(&mut self, entry: ActiveProcessEntry) {
        self.active_processes.retain(|p| {
            p.process_id != entry.process_id
                && !(entry.pid.is_some() && p.pid == entry.pid)
        });
        self.active_processes.push(entry);
        while self.active_processes.len() > MAX_ACTIVE_PROCESSES {
            self.active_processes.remove(0);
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
            || !self.active_processes.is_empty()
            || !self.completed_turn_summaries.is_empty()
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
        if let Some((done, total, steps)) = self.task_progress() {
            let summary: Vec<String> = steps
                .iter()
                .map(|s| format!("{}:{:?}", s.id, s.status))
                .collect();
            lines.push(format!("Steps ({done}/{total}): {}", summary.join(", ")));
        }
        if !self.completed_turn_summaries.is_empty() {
            lines.push(format!(
                "Prior turns: {}",
                self.completed_turn_summaries.join("; ")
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
        if !self.active_processes.is_empty() {
            let items: Vec<String> = self
                .active_processes
                .iter()
                .map(|p| {
                    let port_tag = p.port.map_or_else(String::new, |port| format!(" port={port}"));
                    format!("id={}({}) {} cwd={}{}", p.process_id, p.status, p.command, p.cwd, port_tag)
                })
                .collect();
            lines.push(format!("Active background processes: {}", items.join("; ")));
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

    #[test]
    fn no_match_probe_and_multi_step_task_progress_are_tracked_cleanly() {
        let mut ledger = ExecutionLedger::default();
        ledger.set_objective("Reply with OK");
        assert!(ledger.task_progress().is_none(), "trivial 1-step task skips progress");

        let mut multi = ExecutionLedger::default();
        multi.set_objective("1) Check port 8000 with lsof 2) Start Python HTTP server in /tmp 3) Verify HTTP 200");
        let (done0, total, _) = multi.task_progress().expect("multi-step task emits progress");
        assert_eq!((done0, total), (0, 3));

        let lsof = ToolRequest::from_provider(
            "run_command",
            serde_json::json!({"cwd": "/tmp", "argv": ["lsof", "-i", ":8000"]}),
        )
        .unwrap();
        multi.record_tool_proposal(&lsof);
        multi.record_tool_result(&lsof, "exit code: 1\nstdout:\n\nstderr:\n");
        assert!(multi.failed_operations.is_empty(), "exit 1 NoMatches is not a failure");
        let (done1, _, steps) = multi.task_progress().unwrap();
        assert_eq!(done1, 1);
        assert_eq!(steps[0].status, TaskStepStatus::Completed);
        assert_eq!(steps[1].status, TaskStepStatus::InProgress);
    }

    #[test]
    fn active_processes_persist_on_start_ignore_exited_failures_and_clear_on_stop() {
        let mut ledger = ExecutionLedger::default();
        let bg = ToolRequest::from_provider(
            "run_command",
            serde_json::json!({"cwd": "/tmp/web", "argv": ["python3", "-m", "http.server", "8000"], "background": true}),
        )
        .unwrap();
        let failed_json = serde_json::json!({
            "exit_code": 1,
            "status": "exited",
            "outcome_kind": "failed",
            "pid": 9001,
            "stdout": "",
            "stderr": "OSError: [Errno 48] Address already in use",
            "port": 8000
        })
        .to_string();
        ledger.record_tool_result(&bg, &failed_json);
        assert!(ledger.active_processes.is_empty(), "exited failure never enters active_processes");
        assert_eq!(ledger.failed_operations.len(), 1);

        let running_json = serde_json::json!({
            "exit_code": null,
            "status": "running",
            "outcome_kind": "process_running",
            "pid": 9002,
            "stdout": "Serving HTTP on 0.0.0.0 port 8000",
            "stderr": "",
            "command": "python3 -m http.server 8000",
            "cwd": "/tmp/web",
            "port": 8000
        })
        .to_string();
        ledger.record_tool_result(&bg, &running_json);
        assert_eq!(ledger.active_processes.len(), 1);
        assert_eq!(ledger.active_processes[0].pid, Some(9002));
        assert_eq!(ledger.active_processes[0].port, Some(8000));
        assert!(ledger.render_bounded(3, MAX_LEDGER_PROMPT_TOKENS).contains("9002"));

        let stop = ToolRequest::from_provider("process_stop", serde_json::json!({"process_id": "9002"})).unwrap();
        ledger.record_tool_result(&stop, "exit code: 0\nstdout:\nstopped\nstderr:\n");
        assert!(ledger.active_processes.is_empty());
    }

    #[test]
    fn begin_turn_archives_finished_tasks_and_preserves_active_processes() {
        let mut ledger = ExecutionLedger::default();
        ledger.begin_turn("1) Check port 8000 with lsof 2) Start server in /tmp");
        assert_eq!(ledger.task_steps.len(), 2);
        let bg = ToolRequest::from_provider(
            "run_command",
            serde_json::json!({"cwd": "/tmp", "argv": ["python3", "-m", "http.server", "8000"], "background": true}),
        )
        .unwrap();
        ledger.record_tool_result(
            &bg,
            &serde_json::json!({
                "exit_code": null,
                "status": "running",
                "outcome_kind": "process_running",
                "pid": 44100,
                "stdout": "Serving HTTP",
                "stderr": "",
                "command": "python3 -m http.server 8000",
                "cwd": "/tmp",
                "port": 8000
            })
            .to_string(),
        );
        ledger.finalize_task_steps(true, false);
        assert!(ledger.task_progress().is_some_and(|(done, total, _)| done == 2 && total == 2));

        // Unrelated next turn must clear prior finished tasks while keeping live PID.
        ledger.begin_turn("Search GTA 6 release news");
        assert!(ledger.task_steps.is_empty(), "stale completed steps must not leak across turns");
        assert!(ledger.task_progress().is_none());
        assert_eq!(ledger.completed_turn_summaries.len(), 1);
        assert_eq!(ledger.active_processes.len(), 1);
        assert_eq!(ledger.active_processes[0].pid, Some(44100));
        let rendered = ledger.render_bounded(3, MAX_LEDGER_PROMPT_TOKENS);
        assert!(rendered.contains("Prior turns:"));
        assert!(!rendered.contains("Steps (2/2)"));
    }
}
