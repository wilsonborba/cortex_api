use serde::{Deserialize, Serialize};
/// Only the context encoder serializes this text. Never log it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextText {
    pub label: String,
    pub source: Option<String>,
    pub text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceContextSource {
    pub path: String,
    pub scope: String,
    pub text: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceContextSnapshot {
    pub sources: Vec<WorkspaceContextSource>,
    pub context: ContextText,
    /// Digest of the normalized schema-1 source list, not a temporary file ID.
    pub digest: String,
}
#[derive(Clone)]
pub struct Exchange {
    pub input: String,
    pub output: String,
}
/// Inputs are already ranked by their source. Personas contain only schema
/// fields marked in_context. History has only input and final answer text.
#[derive(Default)]
pub struct ContextInput {
    pub context_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub question: String,
    pub thinking: bool,
    pub history: Vec<Exchange>, // newest first
    pub self_persona: Option<ContextText>,
    pub bot_persona: Option<ContextText>,
    pub named_personas: Vec<ContextText>,
    pub files: Vec<ContextText>,
    /// Canonical excerpts explicitly attached to this input, allocated before history.
    pub current_attachments: Vec<ContextText>,
    /// Required caller-selected project instructions, inserted before ranked files.
    pub workspace_context: Option<ContextText>,
    pub memories: Vec<ContextText>,
    pub web: Vec<ContextText>,
    /// Tokens the later model call adds to the assembled system text and
    /// prompt: the role instruction and the tool schemas. Assembly keeps
    /// room for them, so the call keeps its output reserve.
    pub call_tokens: u64,
}
/// The label before the question at the end of every prompt.
pub const QUESTION_LABEL: &str = "\nQuestion: ";

#[derive(Clone)]
pub struct AssembledContext {
    pub question: String,
    pub system: String,
    pub prompt: String,
    pub system_personas: Vec<ContextText>,
    pub texts: Vec<ContextText>,
    /// Required caller selected workspace context retained for later tool turns.
    pub workspace_context: Option<ContextText>,
    pub history: Vec<Exchange>,
    pub estimated_input_tokens: u64,
    pub reserved_output_tokens: u64,
    pub reserved_notes_tokens: u64,
}
