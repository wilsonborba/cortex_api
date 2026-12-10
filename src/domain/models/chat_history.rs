use crate::domain::models::{
    events::{Memory, Source},
    storage::{Chat, ChatInput, ChatOrigin, ChatOutput},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageQuery {
    pub before: Option<Uuid>,
    pub limit: Option<u32>,
    #[serde(default)]
    pub chat_origin: ChatOrigin,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    pub status: Option<ListStatus>,
    #[serde(default)]
    pub chat_origin: ChatOrigin,
    #[serde(default)]
    pub top_level_only: bool,
    #[serde(default)]
    pub remote_controlled_only: bool,
}
/// `GET /chats?status=running`: chats with a running output (10.4.4).
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum ListStatus {
    Running,
}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ChatPatch {
    Title { title: String },
    Pin { is_pinned: bool },
}
#[derive(Serialize)]
pub struct OutputDetails {
    #[serde(flatten)]
    pub output: ChatOutput,
    pub sources: Vec<Source>,
    pub memories: Vec<Memory>,
    /// Bounded scalar metadata recovered from a fully matched persisted run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<OutputRunMetadata>,
    /// Source answer when this answer continues a saved answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continued_from: Option<crate::domain::models::inspection::ContinuedFrom>,
}
#[derive(Serialize)]
pub struct OutputRunMetadata {
    /// Existing typed operational phases, owner-checked with the run identity.
    pub stages: Vec<crate::domain::models::run_record::StageRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_cost: Option<OutputProviderCost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_number: Option<u16>,
    pub total_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<OutputTokenCounts>,
}
#[derive(Serialize)]
pub struct OutputProviderCost {
    /// Provider-reported USD, rounded to the nearest billionth of a dollar.
    pub usd: Option<String>,
    pub complete: bool,
}
#[derive(Serialize)]
pub struct OutputTokenCounts {
    pub input: u64,
    pub output: u64,
    pub total: u64,
}
#[derive(Serialize)]
pub struct ChatWithMemory {
    #[serde(flatten)]
    pub chat: Chat,
    pub memory_node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_override: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_scope_override: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_override: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_web_override: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_mode_override: Option<String>,
}
#[derive(Clone, Serialize)]
pub struct AttachmentRef {
    pub file_id: String,
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}
#[derive(Serialize)]
pub struct ChatPage {
    pub chat: ChatWithMemory,
    pub inputs: Vec<ChatInput>,
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub input_attachments: std::collections::HashMap<Uuid, Vec<AttachmentRef>>,
    /// Verified remote origins only; absent legacy/local origins stay unknown.
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub input_origins: std::collections::HashMap<Uuid, String>,
    pub outputs: Vec<OutputDetails>,
}
