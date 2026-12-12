use crate::domain::models::tools::{ToolExchange, ToolRequest, ToolValidationError};
use crate::{
    core::config::Config,
    domain::models::{
        identity::Caller,
        model_profile::ModelProfile,
        run_record::ModelCall,
        usage::{Pending, QueueError},
    },
};
use tokio::sync::{mpsc, watch};
#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelKind {
    Text,
    Vision,
}
#[derive(Clone)]
enum ModelSource {
    Local(ModelProfile),
    OpenRouter(std::sync::Arc<crate::domain::models::provider::ProviderSelection>),
}
#[derive(Clone)]
pub struct OutputModel {
    pub output_id: uuid::Uuid,
    pub actor: String,
    source: ModelSource,
    kind: ModelKind,
}
impl OutputModel {
    pub fn new(caller: &Caller, output_id: uuid::Uuid, has_images: bool) -> Self {
        Self::for_profile(
            caller,
            output_id,
            ModelProfile::legacy_default(),
            has_images,
        )
    }
    pub fn for_profile(
        caller: &Caller,
        output_id: uuid::Uuid,
        profile: ModelProfile,
        has_images: bool,
    ) -> Self {
        Self {
            output_id,
            actor: caller.balancer_identity(),
            source: ModelSource::Local(profile),
            kind: if has_images {
                ModelKind::Vision
            } else {
                ModelKind::Text
            },
        }
    }
    pub fn for_provider(
        caller: &Caller,
        output_id: uuid::Uuid,
        selection: crate::domain::models::provider::ProviderSelection,
    ) -> Self {
        Self {
            output_id,
            actor: caller.balancer_identity(),
            source: ModelSource::OpenRouter(std::sync::Arc::new(selection)),
            kind: ModelKind::Text,
        }
    }
    pub fn provider(&self) -> Option<&crate::domain::models::provider::ProviderSelection> {
        match &self.source {
            ModelSource::OpenRouter(selection) => Some(selection),
            _ => None,
        }
    }
    pub fn local_profile(&self) -> Option<ModelProfile> {
        match &self.source {
            ModelSource::Local(profile) => Some(*profile),
            _ => None,
        }
    }
    pub fn capability_profile(
        &self,
    ) -> crate::domain::models::model_profile::ModelCapabilityProfile {
        match &self.source {
            ModelSource::Local(profile) => profile.capability_profile(),
            ModelSource::OpenRouter(selection) => {
                crate::domain::models::model_profile::ModelCapabilityProfile {
                    model_id: "openrouter",
                    context_tokens: selection.model.context_tokens,
                    max_output_tokens: selection.model.max_output_tokens,
                    default_bytes_per_token: 3,
                    supports_native_tools: selection.model.supports_tools(),
                    parallel_tool_calls: false,
                    max_tool_iterations: 12,
                    max_repair_retries_per_turn: 2,
                    compact_tool_schemas: false,
                    requires_explicit_task_state: false,
                    requires_json_mode_for_structured_output: false,
                }
            }
        }
    }
    pub fn calibrated_config(&self, base: &Config) -> Config {
        match &self.source {
            ModelSource::Local(profile) => profile.calibrated_config(base),
            ModelSource::OpenRouter(_) => {
                let effective_ctx = self.context_tokens(base);
                let mut cfg = base.clone();
                cfg.model_context_tokens = effective_ctx;
                cfg.apply_proportional_budgets(effective_ctx);
                cfg
            }
        }
    }
    pub fn name<'a>(&'a self, config: &'a Config) -> &'a str {
        match &self.source {
            ModelSource::OpenRouter(selection) => &selection.request.model,
            ModelSource::Local(_) => match self.kind {
                ModelKind::Text => &config.text_model,
                ModelKind::Vision => &config.vision_model,
            },
        }
    }
    pub fn model_id(&self) -> &str {
        match &self.source {
            ModelSource::Local(profile) => profile.id(),
            ModelSource::OpenRouter(selection) => &selection.model.id,
        }
    }
    pub fn context_tokens(&self, config: &Config) -> u64 {
        match &self.source {
            ModelSource::Local(profile) => profile.context_tokens(config),
            ModelSource::OpenRouter(selection) => selection.model.context_tokens,
        }
    }
    pub fn max_output_tokens(&self, config: &Config) -> u64 {
        match &self.source {
            ModelSource::Local(profile) => profile.max_output_tokens(config),
            ModelSource::OpenRouter(selection) => selection.model.max_output_tokens,
        }
    }
    pub fn supports_images(&self) -> bool {
        self.kind == ModelKind::Vision
            && match &self.source {
                ModelSource::Local(profile) => *profile == ModelProfile::CortexT0,
                ModelSource::OpenRouter(selection) => selection.model.supports_images(),
            }
    }
    pub fn is_vision(&self) -> bool {
        self.kind == ModelKind::Vision
    }
    pub fn with_images(mut self, has_images: bool) -> Self {
        self.kind = if has_images {
            ModelKind::Vision
        } else {
            ModelKind::Text
        };
        self
    }
    pub fn with_profile(mut self, profile: ModelProfile, has_images: bool) -> Self {
        self.source = ModelSource::Local(profile);
        self.with_images(has_images)
    }
}
#[derive(Clone)]
pub struct CallInput {
    pub role: String,
    pub system: String,
    pub conversation_history: Vec<crate::domain::models::context::Exchange>,
    pub prompt: String,
    pub images: Vec<String>,
    pub temperature: f64,
    pub max_tokens: u32,
    /// Provider context window for this request, bounded by the caller's budget.
    pub context_tokens: u32,
    /// Saved answer prefix. The model continues it as its own message.
    pub prefix: Option<String>,
    /// Only the explicitly opted-in CLI answer path receives these tools.
    pub allow_tools: bool,
    /// Offer request_decision too (tool protocol mapped-v3, Cortex 1.8).
    pub allow_decisions: bool,
    pub tool_schema_options: crate::domain::models::tools::ToolSchemaOptions,
    /// Provider-native assistant tool call and exact CLI result pairs.
    pub tool_history: Vec<ToolExchange>,
}
#[derive(Clone)]
pub enum DriverEvent {
    Waiting,
    ModelLoading { model: String },
    ModelReady { model: String, load_ms: u64 },
    Token { role: String, text: String },
    ToolValidationError(ToolValidationError),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverError {
    Queue(QueueError),
    Ollama,
    InvalidInput,
    Cancelled,
    ToolTurnTimeout,
    ToolIdleTimeout,
    ToolNoProgress,
    Provider(crate::domain::models::provider::ProviderFailure),
}
pub struct CallOutcome {
    pub inspection: Option<crate::domain::models::inspection::AnswerInspection>,
    pub text: String,
    pub usage: ModelCall,
    /// True only when the provider returned both prompt and completion token counts.
    pub usage_measured: bool,
    pub error: Option<DriverError>,
    pub load_ms: u64,
    pub tokens_per_second: Option<f64>,
    pub tool_request: Option<ToolRequest>,
}
pub trait ModelDriver: Send + Sync {
    fn call<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        cancel: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>>;
}
