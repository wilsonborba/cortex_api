use crate::{
    core::process_numbers::ProcessNumber,
    domain::models::{pipeline::StageName, run_record::StageRecord, usage::Usage},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StepName {
    #[serde(rename = "web.queries")]
    WebQueries,
    #[serde(rename = "queue.wait")]
    QueueWait,
    #[serde(rename = "model.load")]
    ModelLoad,
    #[serde(rename = "model.ready")]
    ModelReady,
    #[serde(rename = "security.ok")]
    SecurityOk,
    #[serde(rename = "file.read.page")]
    FileReadPage,
    #[serde(rename = "file.ocr.page")]
    OcrPage,
    #[serde(rename = "file.transcribe")]
    Transcribe,
    #[serde(rename = "memory.search")]
    MemorySearch,
    #[serde(rename = "memory.found")]
    MemoriesFound,
    #[serde(rename = "web.search")]
    WebSearch,
    #[serde(rename = "web.page.read")]
    WebPageRead,
    #[serde(rename = "chunks.selected")]
    ChunksSelected,
    #[serde(rename = "context.budget")]
    ContextBudget,
    #[serde(rename = "history.compacting")]
    HistoryCompacting,
    #[serde(rename = "context.reduced")]
    ContextReduced,
    #[serde(rename = "tool.evidence.check")]
    ToolEvidenceCheck,
    #[serde(rename = "tool.verification.restricted")]
    ToolVerificationRestricted,
    #[serde(rename = "tool.repeat.blocked")]
    ToolRepeatBlocked,
    #[serde(rename = "tool.parallel.deferred")]
    ToolParallelDeferred,
    #[serde(rename = "thinking.step")]
    ThinkingStep,
    #[serde(rename = "thinking.stopped")]
    ThinkingStopped,
}
impl StepName {
    pub fn message(self) -> &'static str {
        match self {
            Self::WebQueries => "Preparing search queries",
            Self::QueueWait => "Waiting for the model",
            Self::ModelLoad => "Loading the model",
            Self::ModelReady => "The model is ready",
            Self::SecurityOk => "Security check OK",
            Self::FileReadPage => "Reading the file page",
            Self::OcrPage => "Reading the page image",
            Self::Transcribe => "Transcribing audio",
            Self::MemorySearch => "Searching your memory",
            Self::MemoriesFound => "Memories found",
            Self::WebSearch => "Searching the web",
            Self::WebPageRead => "Reading the web page",
            Self::ChunksSelected => "Text parts selected",
            Self::HistoryCompacting => "Summarizing earlier conversation",
            Self::ContextBudget => "Context fits the model budget",
            Self::ContextReduced => "Some earlier context did not fit; see context details",
            Self::ToolVerificationRestricted => "Verification action was not dispatched",
            Self::ToolEvidenceCheck => "Checking the answer against completed action results",
            Self::ToolRepeatBlocked => "Repeated action was not dispatched",
            Self::ToolParallelDeferred => "Additional parallel requests were deferred",
            Self::ThinkingStep => "Thinking step",
            Self::ThinkingStopped => "Thinking stopped by the user",
        }
    }
}
#[derive(Clone, Serialize)]
pub struct StepProgress {
    pub stage: StageName,
    pub step: StepName,
    pub params: BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<[u64; 2]>,
    pub elapsed_ms: u64,
}
impl StepProgress {
    pub fn new(stage: StageName, step: StepName) -> Self {
        Self {
            stage,
            step,
            params: Default::default(),
            progress: None,
            elapsed_ms: 0,
        }
    }
}
#[derive(Clone, Serialize)]
pub struct StageProgress {
    pub stage: StageName,
    pub status: String,
    pub time_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_number: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_number: Option<u16>,
    /// Present on the first stage event. Null means no completed runs exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_ms: Option<Option<u64>>,
    /// Present on the first stage event once the input is accepted and saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    /// Present on the first stage event once the input is accepted and saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_id: Option<Uuid>,
}
impl StageProgress {
    pub fn start(stage: StageName) -> Self {
        Self {
            stage,
            status: "started".into(),
            time_ms: 0,
            error_number: None,
            notice_number: None,
            expected_ms: None,
            session_id: None,
            output_id: None,
        }
    }
    pub fn end(stage: StageName, record: StageRecord) -> Self {
        Self {
            stage,
            status: record.status,
            time_ms: record.time_ms,
            error_number: record.error_number,
            notice_number: record.notice_number,
            expected_ms: None,
            session_id: None,
            output_id: None,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Source {
    pub title: String,
    pub url: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub title: String,
}
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingRole {
    Plan,
    Work,
    Check,
}
#[derive(Clone)]
pub enum CallStreamRole {
    /// Internal generated context; never a public token/thinking stream.
    Context,
    Answer,
    /// Prospective public answer, held until tool evidence verification completes.
    Draft,
    Thinking {
        role: ThinkingRole,
        round: u8,
    },
    Queries,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentarySource {
    HarnessGrounded,
    ModelIntent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Paused,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerMode {
    InjectNextStep,
    ReplanAbortPending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteerCommand {
    pub text: String,
    pub mode: SteerMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStepStatus {
    Completed,
    InProgress,
    Pending,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStep {
    pub id: String,
    pub title: String,
    pub status: TaskStepStatus,
}

#[derive(Clone)]
pub enum NativeEvent {
    Stage(StageProgress),
    Step(StepProgress),
    Commentary {
        text: String,
        source: CommentarySource,
        related_call_id: Option<Uuid>,
    },
    TaskProgress {
        completed: usize,
        total: usize,
        steps: Vec<TaskStep>,
    },
    Sources(Vec<Source>),
    Memories(Vec<Memory>),
    Thinking {
        role: ThinkingRole,
        round: u8,
        text: String,
    },
    ToolCall(crate::domain::models::tools::ToolRequest),
    ServerToolProposed {
        call_id: Uuid,
        name: crate::domain::models::tools::ToolName,
        summary: String,
        request: crate::domain::models::tools::ToolRequest,
    },
    ServerToolObserved {
        call_id: Uuid,
        name: crate::domain::models::tools::ToolName,
        summary: String,
        request: crate::domain::models::tools::ToolRequest,
        output: String,
    },
    ToolResultAccepted {
        session_id: Uuid,
        output_id: Uuid,
        call_id: Uuid,
        name: crate::domain::models::tools::ToolName,
    },
    ToolContextAccepted {
        session_id: Uuid,
        output_id: Uuid,
        call_id: Uuid,
        name: crate::domain::models::tools::ToolName,
        action_digest: String,
        context_digest: String,
    },
    Token(String),
    Notice(ProcessNumber),
    Error(ProcessNumber),
    Done {
        session_id: Uuid,
        output_id: Uuid,
        tokens: Usage,
        total_ms: u64,
    },
}
impl NativeEvent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Stage(_) => "stage",
            Self::Step(_) => "step",
            Self::Commentary { .. } => "commentary",
            Self::TaskProgress { .. } => "task_progress",
            Self::Sources(_) => "sources",
            Self::Memories(_) => "memories",
            Self::Thinking { .. } => "thinking",
            Self::ToolCall(_) => "tool_call",
            Self::ServerToolProposed { .. } => "server_tool_proposed",
            Self::ServerToolObserved { .. } => "server_tool_observed",
            Self::ToolResultAccepted { .. } => "tool_result_accepted",
            Self::ToolContextAccepted { .. } => "tool_context_accepted",
            Self::Token(_) => "token",
            Self::Notice(_) => "notice",
            Self::Error(_) => "error",
            Self::Done { .. } => "done",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Self::Stage(s) => {
                if s.status == "started" {
                    "Stage started"
                } else {
                    "Stage completed"
                }
            }
            Self::Step(s) => s.step.message(),
            Self::Commentary { .. } => "Execution commentary",
            Self::TaskProgress { .. } => "Task progress",
            Self::Sources(_) => "Sources found",
            Self::Memories(_) => "Memories used",
            Self::Thinking { .. } => "Thinking",
            Self::ToolCall(_) => "Tool requested",
            Self::ServerToolProposed { .. } => "Server tool proposed",
            Self::ServerToolObserved { .. } => "Server tool observed",
            Self::ToolResultAccepted { .. } => "Tool result accepted",
            Self::ToolContextAccepted { .. } => "Workspace context accepted; tool deferred",
            Self::Token(_) => "Answer text",
            Self::Notice(p) | Self::Error(p) => p.message,
            Self::Done { .. } => "Output complete",
        }
    }
    pub fn data(&self) -> serde_json::Value {
        use serde_json::{json, to_value};
        match self {
            Self::Stage(s) => to_value(s).expect("stage serializes"),
            Self::Step(s) => to_value(s).expect("step serializes"),
            Self::Commentary {
                text,
                source,
                related_call_id,
            } => json!({
                "text": text,
                "source": source,
                "related_call_id": related_call_id,
            }),
            Self::TaskProgress {
                completed,
                total,
                steps,
            } => json!({
                "completed": completed,
                "total": total,
                "steps": steps,
            }),
            Self::Sources(s) => json!({"sources":s}),
            Self::Memories(m) => json!({"memories":m}),
            Self::Thinking { role, round, text } => json!({"role":role,"round":round,"text":text}),
            Self::ToolCall(request) => to_value(request).expect("tool request serializes"),
            Self::ServerToolProposed {
                call_id,
                name,
                summary,
                ..
            } => json!({
                "call_id": call_id,
                "name": name.as_str(),
                "summary": summary,
            }),
            Self::ServerToolObserved {
                call_id,
                name,
                summary,
                ..
            } => json!({
                "call_id": call_id,
                "name": name.as_str(),
                "summary": summary,
            }),
            Self::ToolResultAccepted {
                session_id,
                output_id,
                call_id,
                name,
            } => {
                json!({"protocol_version":1,"session_id":session_id,"output_id":output_id,"call_id":call_id,"name":name.as_str()})
            }
            Self::ToolContextAccepted {
                session_id,
                output_id,
                call_id,
                name,
                action_digest,
                context_digest,
            } => {
                json!({"protocol_version":1,"session_id":session_id,"output_id":output_id,"call_id":call_id,"name":name.as_str(),"action_digest":action_digest,"context_digest":context_digest})
            }
            Self::Token(text) => json!({"text":text}),
            Self::Notice(p) => json!({"notice_number":p.number}),
            Self::Error(p) => json!({"error_number":p.number}),
            Self::Done {
                session_id,
                output_id,
                tokens,
                total_ms,
            } => {
                json!({"session_id":session_id,"output_id":output_id,"tokens":{"input":tokens.input,"output":tokens.output,"total":tokens.input.saturating_add(tokens.output)},"total_ms":total_ms})
            }
        }
    }
    pub fn public(&self) -> bool {
        !matches!(
            self,
            Self::Stage(StageProgress {
                stage: StageName::Save,
                ..
            }) | Self::Step(StepProgress {
                stage: StageName::Save,
                ..
            })
        )
    }
}
#[derive(Clone)]
pub struct OutputEvent {
    pub id: u64,
    pub event: NativeEvent,
}
