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
    /// The client handles request_decision (tool protocol mapped-v3).
    pub decision_tool: bool,
    pub question: String,
    pub needs_web: bool,
    pub web_mode: WebMode,
    pub use_memory: bool,
    pub memory_scope: crate::domain::models::settings::MemoryScope,
    pub explicit_global_memory: bool,
    pub effort: crate::domain::models::settings::EffortTier,
    pub memory_topic: Option<String>,
    pub thinking: bool,
    /// The chat bot persona (23.5). Temporary chats use it but never change it.
    pub persona_id: Option<String>,
    /// Base64 images of this input; they select the vision model (2.6).
    pub images: Vec<String>,
    pub model: OutputModel,
    pub history: Vec<Exchange>,
    /// Completed SQL turns eligible for this request, before cache limiting.
    pub history_total_count: u64,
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
    /// Set only from the negotiated mapped-v3 header (Cortex 1.8).
    pub decision_tool: bool,
    pub request: Arc<TurnRequest>,
    /// Request-scoped BYOK selection; never serialized into chat/storage DTOs.
    pub provider_request: Option<crate::domain::models::provider::ProviderRequest>,
    pub accepted: Option<Arc<AcceptedTurn>>,
    /// Server-populated snapshot inherited from the bound active parent output.
    /// Public chat request bodies cannot set this field.
    pub inherited_workspace_context:
        Option<crate::domain::models::context::WorkspaceContextSnapshot>,
    pub files: Vec<ContextText>,
    pub current_attachments: Vec<ContextText>,
    pub memories: Vec<ContextText>,
    pub references: Vec<Memory>,
    pub web: Vec<ContextText>,
    pub sources: Vec<Source>,
    pub pages_read: u32,
    pub file_count: u32,
    pub file_pages: u32,
    pub harness_plan_id: Option<Uuid>,
    pub execution_ledger: Option<crate::domain::models::execution_ledger::ExecutionLedger>,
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
            decision_tool: false,
            request: Arc::new(request),
            provider_request: None,
            accepted: None,
            inherited_workspace_context: None,
            files: vec![],
            current_attachments: vec![],
            memories: vec![],
            references: vec![],
            web: vec![],
            sources: vec![],
            pages_read: 0,
            file_count: 0,
            file_pages: 0,
            harness_plan_id: None,
            execution_ledger: None,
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
            accepted
                .model
                .local_profile()
                .is_some_and(|profile| profile.uses_prism())
                && !accepted.images.is_empty()
        })
    }
    fn merge_gather(previous: &Self, files: Self, memory: Self, web: Self) -> Self {
        let mut data = previous.clone();
        // Files first, because the user sent them (7.2). Recalled file memories
        // are appended without duplicating or overwriting attached files (#147).
        data.files = files.files;
        data.current_attachments = files.current_attachments;
        data.file_count = files.file_count;
        data.file_pages = files.file_pages;
        data.harness_plan_id = files.harness_plan_id;
        data.execution_ledger = files.execution_ledger;
        for recalled in memory.files {
            if !data.files.iter().any(|existing| {
                existing.label == recalled.label && existing.source == recalled.source
            }) {
                data.files.push(recalled);
            }
        }
        data.memories = memory.memories;
        data.personas = memory.personas;
        data.references = memory.references;
        data.web = web.web;
        data.sources = web.sources;
        data.pages_read = web.pages_read;
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::{
        chat_session::NewChat, context::ContextText, identity::Caller, pipeline::PipelineData,
    };

    #[test]
    fn merge_gather_preserves_current_attachments_and_harness_plan_id() {
        let caller = Caller {
            app_id: "cortex".into(),
            user_id: Some("owner".into()),
            is_admin: false,
        };
        let new_chat: NewChat = serde_json::from_value(serde_json::json!({
            "app_id": "cortex",
            "text": "Read attached files"
        }))
        .unwrap();
        let req = TurnRequest::New(new_chat);
        let previous = Turn::new(caller, req);
        let mut files = previous.clone();
        let plan_id = uuid::Uuid::now_v7();
        files.harness_plan_id = Some(plan_id);
        files.current_attachments = vec![ContextText {
            label: "Current uploaded attachment (already inline; NOT a local disk file): note.doc".into(),
            source: Some("f1#chunk=1".into()),
            text: "APOLLO-8841".into(),
        }];
        let memory = previous.clone();
        let web = previous.clone();
        let merged = Turn::merge_gather(&previous, files, memory, web);
        assert_eq!(merged.current_attachments.len(), 1);
        assert_eq!(merged.current_attachments[0].text, "APOLLO-8841");
        assert_eq!(merged.harness_plan_id, Some(plan_id));
    }
}
