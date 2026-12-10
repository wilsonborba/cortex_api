//! Public provider identity and request-scoped BYOK credentials. Credentials
//! deliberately implement neither Debug nor Serialize and never enter storage.
use std::sync::Arc;
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct ProviderRequest {
    pub model: String,
    key: Arc<Zeroizing<String>>,
}
impl ProviderRequest {
    pub fn openrouter(model: String, key: String) -> Option<Self> {
        if !valid_model_id(&model)
            || key.is_empty()
            || key.len() > 512
            || !key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return None;
        }
        Some(Self {
            model,
            key: Arc::new(Zeroizing::new(key)),
        })
    }
    pub fn key(&self) -> &str {
        self.key.as_str()
    }
}
pub fn valid_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 200
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._:+-".contains(&byte))
}

#[derive(Clone, serde::Serialize)]
pub struct ProviderModel {
    pub id: String,
    pub name: String,
    pub provider: &'static str,
    pub context_tokens: u64,
    pub max_output_tokens: u64,
    /// Upstream advertised context; Cortex's usable budget can be smaller.
    pub provider_context_tokens: u64,
    pub provider_max_output_tokens: Option<u64>,
    pub capabilities: Vec<&'static str>,
    pub supports_parallel_tool_control: bool,
    pub reasoning_effort_control: bool,
    pub reasoning_efforts: Option<Vec<String>>,
    pub reasoning_mandatory: bool,
    pub prompt_usd_per_token: Option<f64>,
    pub completion_usd_per_token: Option<f64>,
}
impl ProviderModel {
    pub fn supports_tools(&self) -> bool {
        self.capabilities.contains(&"tool-calls")
    }
    pub fn supports_images(&self) -> bool {
        self.capabilities.contains(&"vision")
    }
    pub fn supports_reasoning(&self) -> bool {
        self.capabilities.contains(&"reasoning")
    }
    pub fn select_reasoning_effort(&self, requested: &'static str) -> Option<&'static str> {
        (self.supports_reasoning()
            && self.reasoning_effort_control
            && self
                .reasoning_efforts
                .as_ref()
                .is_none_or(|efforts| efforts.iter().any(|effort| effort == requested))
            && !(self.reasoning_mandatory && requested == "none"))
            .then_some(requested)
    }
}
#[derive(Clone)]
pub struct ProviderSelection {
    pub request: ProviderRequest,
    pub model: Arc<ProviderModel>,
    pub reasoning_effort: Option<&'static str>,
    continuation:
        Arc<std::sync::Mutex<std::collections::HashMap<uuid::Uuid, ProviderContinuation>>>,
}
/// Provider-only continuation data. No Debug/Serialize implementation; never
/// enters tool requests, journals, chat records or public diagnostic events.
pub const DEFERRED_TOOL_RESULT: &str = "Not executed: Cortex deferred this parallel request to keep actions sequential. Request it again after reading the completed result if it is still needed.";
#[derive(Clone)]
pub struct ProviderWireCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}
#[derive(Clone)]
pub struct ProviderContinuation {
    pub calls: Vec<ProviderWireCall>,
    pub selected_argument_bytes: usize,
    pub assistant_content: String,
    pub reasoning: Option<String>,
    pub reasoning_details: Vec<serde_json::Value>,
}
impl ProviderContinuation {
    fn bytes(&self) -> usize {
        128 + self
            .calls
            .iter()
            .map(|call| call.id.len() + call.name.len() + call.arguments.len() + 64)
            .sum::<usize>()
            + self.assistant_content.len()
            + if self.reasoning_details.is_empty() {
                self.reasoning.as_ref().map_or(0, String::len)
            } else {
                self.reasoning_details
                    .iter()
                    .map(|detail| detail.to_string().len())
                    .sum()
            }
    }
    fn context_bytes(&self) -> usize {
        self.bytes()
            .saturating_sub(self.selected_argument_bytes)
            .saturating_add(
                self.calls
                    .len()
                    .saturating_sub(1)
                    .saturating_mul(DEFERRED_TOOL_RESULT.len() + 64),
            )
    }
}
impl ProviderSelection {
    pub fn new(request: ProviderRequest, model: Arc<ProviderModel>) -> Self {
        Self {
            request,
            model,
            reasoning_effort: None,
            continuation: Default::default(),
        }
    }
    pub fn retain_tools(&self, ids: &[uuid::Uuid]) {
        self.continuation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|id, _| ids.contains(id));
    }
    pub fn remember_tool(
        &self,
        id: uuid::Uuid,
        state: ProviderContinuation,
    ) -> Result<(), ProviderFailure> {
        let mut cache = self
            .continuation
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.calls.is_empty()
            || state
                .calls
                .iter()
                .any(|call| call.id.is_empty() || call.id.len() > 256)
        {
            return Err(ProviderFailure::Protocol);
        }
        if cache.len() >= 64
            || cache
                .values()
                .map(ProviderContinuation::bytes)
                .sum::<usize>()
                .saturating_add(state.bytes())
                > 128 * 1024
        {
            return Err(ProviderFailure::ContextLimit);
        }
        cache.insert(id, state);
        Ok(())
    }
    pub fn tool_continuation(&self, id: uuid::Uuid) -> Option<ProviderContinuation> {
        self.continuation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .cloned()
    }
    pub fn deferred_count(&self, id: uuid::Uuid) -> usize {
        self.continuation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .map_or(0, |state| state.calls.len().saturating_sub(1))
    }
    pub fn continuation_bytes(&self, id: uuid::Uuid) -> u64 {
        self.continuation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .map_or(0, |state| state.context_bytes() as u64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFailure {
    Unauthorized,
    InsufficientCredits,
    RateLimited,
    Unavailable,
    Protocol,
    UnsupportedModel,
    ContextLimit,
    OutputLimit,
}
impl ProviderFailure {
    pub fn process(self) -> crate::core::process_numbers::ProcessNumber {
        use crate::core::process_numbers;
        match self {
            Self::Unauthorized => process_numbers::PROVIDER_UNAUTHORIZED,
            Self::InsufficientCredits => process_numbers::PROVIDER_CREDITS,
            Self::RateLimited => process_numbers::PROVIDER_RATE_LIMIT,
            Self::Unavailable => process_numbers::PROVIDER_UNAVAILABLE,
            Self::Protocol => process_numbers::PROVIDER_PROTOCOL,
            Self::UnsupportedModel => process_numbers::PROVIDER_MODEL,
            Self::ContextLimit => process_numbers::INPUT_TOKEN_LIMIT,
            Self::OutputLimit => process_numbers::PROVIDER_OUTPUT_LIMIT,
        }
    }
    pub fn from_status(status: u16) -> Self {
        match status {
            401 | 403 => Self::Unauthorized,
            400 | 422 => Self::Protocol,
            404 => Self::UnsupportedModel,
            402 => Self::InsufficientCredits,
            429 => Self::RateLimited,
            _ => Self::Unavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equivalent_reasoning_fields_are_counted_once_as_sent_on_the_wire() {
        let mut state = ProviderContinuation {
            calls: vec![ProviderWireCall {
                id: "call".into(),
                name: "view_file".into(),
                arguments: "{}".into(),
            }],
            selected_argument_bytes: 2,
            assistant_content: String::new(),
            reasoning: Some("duplicate fallback".repeat(1000)),
            reasoning_details: vec![
                serde_json::json!({"type":"reasoning.text","text":"private fixture"}),
            ],
        };
        let with_both = state.context_bytes();
        state.reasoning = None;
        assert_eq!(with_both, state.context_bytes());
        state.reasoning_details.clear();
        assert!(state.context_bytes() < with_both);
    }
}
