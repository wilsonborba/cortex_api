use crate::domain::models::{
    chat_session::{InputIds, NewChat, NextInput},
    context::{AssembledContext, ContextText, Exchange},
    driver::OutputModel,
    events::{Memory, Source},
    identity::Caller,
    run_record::WebMode,
    thinking::ThinkingResult,
};
use std::sync::Arc;
use uuid::Uuid;
/// One input of `POST /chats` or `POST /chats/{session_id}/inputs`.
pub enum TurnRequest {
    New(NewChat),
    Next(Uuid, NextInput),
}
/// Facts fixed by Accept. Later stages only read them.
pub struct AcceptedTurn {
    pub ids: InputIds,
    pub temporary: bool,
    pub tools_enabled: bool,
    pub tools_protocol_v2: bool,
    pub question: String,
    pub needs_web: bool,
    pub web_mode: WebMode,
    pub use_memory: bool,
    pub memory_topic: Option<String>,
    pub thinking: bool,
    /// The chat bot persona (23.5). Temporary chats use it but never change it.
    pub persona_id: Option<String>,
    /// Base64 images of this input; they select the vision model (2.6).
    pub images: Vec<String>,
    pub model: OutputModel,
    pub history: Vec<Exchange>,
    /// Temporary chat files. Permanent chat files are read in Gather.
    pub temporary_files: Vec<ContextText>,
    pub workspace_context: Option<ContextText>,
    pub workspace_context_snapshot:
        Option<crate::domain::models::context::WorkspaceContextSnapshot>,
    /// Saved prefix when this answer continues a saved answer (cortex_api#125).
    pub continuation: Option<Arc<crate::domain::models::inspection::Continuation>>,
}
impl AcceptedTurn {
    pub fn with_persona(self, persona_id: Option<String>) -> Self {
        Self { persona_id, ..self }
    }
    pub fn with_images(self, _caller: &Caller, images: Vec<String>) -> Self {
        Self {
            model: self.model.clone().with_images(!images.is_empty()),
            images,
            ..self
        }
    }
}
/// Data carried between stages. Full text never goes to logs or run records.
#[derive(Clone)]
pub struct Turn {
    pub caller: Caller,
    pub tools_enabled: bool,
    /// Set only by the server-side AgentRun child launcher.
    pub(crate) is_agent_child: bool,
    /// Set only from the negotiated mapped-v2 header or an internal bound child.
    pub tools_protocol_v2: bool,
    pub request: Arc<TurnRequest>,
    pub accepted: Option<Arc<AcceptedTurn>>,
    /// Server-populated snapshot inherited from the bound active parent output.
    /// Public chat request bodies cannot set this field.
    pub inherited_workspace_context:
        Option<crate::domain::models::context::WorkspaceContextSnapshot>,
    pub files: Vec<ContextText>,
    pub memories: Vec<ContextText>,
    pub references: Vec<Memory>,
    pub web: Vec<ContextText>,
    pub sources: Vec<Source>,
    pub pages_read: u32,
    pub context: Option<Arc<AssembledContext>>,
    pub used_memories: Vec<Memory>,
    pub thinking: Option<Arc<ThinkingResult>>,
    pub answer: String,
    pub inspection: Option<Arc<crate::domain::models::inspection::AnswerInspection>>,
    pub personas: crate::domain::services::personas::PersonaContext,
    pub token_budget: Option<Arc<crate::domain::models::thinking::TokenBudget>>,
}
impl Turn {
    pub fn new(caller: Caller, request: TurnRequest) -> Self {
        Self {
            caller,
            tools_enabled: false,
            is_agent_child: false,
            tools_protocol_v2: false,
            request: Arc::new(request),
            accepted: None,
            inherited_workspace_context: None,
            files: vec![],
            memories: vec![],
            references: vec![],
            web: vec![],
            sources: vec![],
            pages_read: 0,
            context: None,
            used_memories: vec![],
            thinking: None,
            answer: String::new(),
            inspection: None,
            personas: Default::default(),
            token_budget: None,
        }
    }
    pub fn accepted(&self) -> &AcceptedTurn {
        self.accepted.as_deref().expect("stage after Accept")
    }
}
impl crate::domain::models::pipeline::PipelineData for Turn {
    fn thinking(&self) -> bool {
        self.accepted.as_ref().is_some_and(|a| a.thinking)
    }
    fn files_before_other_gather(&self) -> bool {
        self.accepted.as_ref().is_some_and(|accepted| {
            accepted.model.profile().uses_prism() && !accepted.images.is_empty()
        })
    }
    fn merge_gather(previous: &Self, files: Self, memory: Self, web: Self) -> Self {
        let mut data = previous.clone();
        // Files first, because the user sent them (7.2). Recalled file memories
        // are file chunks too (8.5).
        data.files = files.files;
        data.files.extend(memory.files);
        data.memories = memory.memories;
        data.personas = memory.personas;
        data.references = memory.references;
        data.web = web.web;
        data.sources = web.sources;
        data.pages_read = web.pages_read;
        data
    }
}
