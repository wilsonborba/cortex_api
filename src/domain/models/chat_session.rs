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
