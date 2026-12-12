use crate::core::config::Config;
use serde::{Deserialize, Serialize};

/// Stable, allowlisted model IDs accepted by the public chat API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelProfile {
    #[serde(rename = "cortex-t0")]
    CortexT0,
    #[serde(rename = "bonsai25-uncensored")]
    Bonsai25Uncensored,
    #[serde(rename = "bonsai25-official")]
    Bonsai25Official,
}

impl ModelProfile {
    pub const fn id(self) -> &'static str {
        match self {
            Self::CortexT0 => "cortex-t0",
            Self::Bonsai25Uncensored => "bonsai25-uncensored",
            Self::Bonsai25Official => "bonsai25-official",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "cortex-t0" => Some(Self::CortexT0),
            "bonsai25-uncensored" => Some(Self::Bonsai25Uncensored),
            "bonsai25-official" => Some(Self::Bonsai25Official),
            _ => None,
        }
    }

    pub const fn tier(self) -> &'static str {
        match self {
            Self::CortexT0 => "t0",
            Self::Bonsai25Uncensored | Self::Bonsai25Official => "t1",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::CortexT0 => "Cortex T0",
            Self::Bonsai25Uncensored => "Bonsai 2.5 27B Uncensored",
            Self::Bonsai25Official => "Bonsai 2.5 27B Official",
        }
    }

    pub const fn capabilities(self) -> &'static [&'static str] {
        match self {
            Self::CortexT0 => &["text", "vision", "prompted-json", "tool-calls"],
            Self::Bonsai25Uncensored | Self::Bonsai25Official => {
                &["text", "vision", "prompted-json", "tool-calls"]
            }
        }
    }

    pub const fn uses_prism(self) -> bool {
        !matches!(self, Self::CortexT0)
    }

    /// Distinct runtime aliases let readiness checks reject a swapped model.
    pub const fn runtime_alias(self) -> Option<&'static str> {
        match self {
            Self::CortexT0 => None,
            Self::Bonsai25Uncensored => Some("bonsai25-uncensored"),
            Self::Bonsai25Official => Some("bonsai25-official"),
        }
    }

    pub const fn artifact_filename(self) -> Option<&'static str> {
        match self {
            Self::CortexT0 => None,
            Self::Bonsai25Uncensored => Some("bonsai25-atomicchat-uncensored-PTQ1_0.gguf"),
            Self::Bonsai25Official => Some("bonsai25-official-PTQ1_0-mtp.gguf"),
        }
    }

    pub const fn artifact_sha256(self) -> Option<&'static str> {
        match self {
            Self::CortexT0 => None,
            Self::Bonsai25Uncensored => {
                Some("f6b5f856c3981ff5ba1db1ce13cdf1ca85f2f701d26ce287e03983b659b681b4")
            }
            Self::Bonsai25Official => {
                Some("e0fc5f3d47b9c926d52677d303b19df356a2376614b3e1cb9973865fc04ca431")
            }
        }
    }

    pub const fn uses_mtp(self) -> bool {
        matches!(self, Self::Bonsai25Official)
    }

    pub const fn context_tokens(self, config: &Config) -> u64 {
        match self {
            Self::CortexT0 => config.model_context_tokens,
            Self::Bonsai25Uncensored | Self::Bonsai25Official => {
                if config.model_context_tokens < 8192 {
                    if config.model_context_tokens < config.bonsai_context_tokens {
                        config.model_context_tokens
                    } else {
                        config.bonsai_context_tokens
                    }
                } else {
                    config.bonsai_context_tokens
                }
            }
        }
    }

    pub const fn max_output_tokens(self, config: &Config) -> u64 {
        match self {
            Self::CortexT0 => config.answer_token_reserve,
            Self::Bonsai25Uncensored | Self::Bonsai25Official => 2048,
        }
    }

    /// The longest question this profile accepts in a turn without tools or
    /// workspace context, counted with the published estimate rule. It is
    /// exactly what the input guard accepts (cortex_api#159).
    pub fn max_input_tokens(self, config: &Config) -> u64 {
        config
            .answer_budget(
                self.context_tokens(config),
                self.max_output_tokens(config),
                true,
                crate::domain::models::tools::answer_call_tokens(config, false, false),
            )
            .saturating_sub(config.estimate_fixed_tokens(&config.system_instruction))
            .saturating_sub(config.chat_template_token_reserve)
            .saturating_sub(config.estimate_tokens(crate::domain::models::context::QUESTION_LABEL))
    }

    pub const fn legacy_default() -> Self {
        Self::CortexT0
    }

    /// Track R capability profile driving token budget calibration, schema
    /// compaction, repair retries, and explicit task-state tracking.
    pub const fn capability_profile(self) -> ModelCapabilityProfile {
        match self {
            Self::CortexT0 => ModelCapabilityProfile {
                model_id: "cortex-t0",
                context_tokens: 32_768,
                max_output_tokens: 2048,
                default_bytes_per_token: 2,
                supports_native_tools: true,
                parallel_tool_calls: false,
                max_tool_iterations: 32,
                max_repair_retries_per_turn: 1,
                compact_tool_schemas: false,
                requires_explicit_task_state: false,
                requires_json_mode_for_structured_output: false,
            },
            Self::Bonsai25Uncensored | Self::Bonsai25Official => ModelCapabilityProfile {
                model_id: self.id(),
                context_tokens: 32_768,
                max_output_tokens: 2048,
                default_bytes_per_token: 3,
                supports_native_tools: true,
                parallel_tool_calls: false,
                max_tool_iterations: 8,
                max_repair_retries_per_turn: 2,
                compact_tool_schemas: true,
                requires_explicit_task_state: true,
                requires_json_mode_for_structured_output: true,
            },
        }
    }

    pub fn calibrated_config(self, base: &Config) -> Config {
        let effective_ctx = self.context_tokens(base);
        let caps = self.capability_profile();
        let mut cfg = base.clone();
        cfg.model_context_tokens = effective_ctx;
        cfg.apply_proportional_budgets(effective_ctx);
        if base.bench_ablation.measured_bpt_calibration {
            cfg.token_estimate_bytes_per_token = base
                .token_estimate_bytes_per_token
                .max(caps.default_bytes_per_token);
        }
        cfg
    }
}

/// Controlled ablation switches (`CORTEX_BENCH_ABLATION=A..G`, default `F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessAblationLevel {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessAblationProfile {
    pub level: HarnessAblationLevel,
    pub use_persistent_ledger: bool,
    pub hierarchical_tool_discovery: bool,
    pub command_doc_cache: bool,
    pub active_command_probe: bool,
    pub measured_bpt_calibration: bool,
    pub compact_tool_schemas: bool,
    pub task_state_ledger: bool,
    pub max_iterations_boost: usize,
}

impl Default for HarnessAblationProfile {
    fn default() -> Self {
        Self::for_level(HarnessAblationLevel::F)
    }
}

impl HarnessAblationProfile {
    pub fn from_env() -> Self {
        match std::env::var("CORTEX_BENCH_ABLATION")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("A") | Some("a") => Self::for_level(HarnessAblationLevel::A),
            Some("B") | Some("b") => Self::for_level(HarnessAblationLevel::B),
            Some("C") | Some("c") => Self::for_level(HarnessAblationLevel::C),
            Some("D") | Some("d") => Self::for_level(HarnessAblationLevel::D),
            Some("E") | Some("e") => Self::for_level(HarnessAblationLevel::E),
            Some("G") | Some("g") => Self::for_level(HarnessAblationLevel::G),
            _ => Self::for_level(HarnessAblationLevel::F),
        }
    }

    pub const fn for_level(level: HarnessAblationLevel) -> Self {
        match level {
            HarnessAblationLevel::A => Self {
                level,
                use_persistent_ledger: false,
                hierarchical_tool_discovery: false,
                command_doc_cache: false,
                active_command_probe: false,
                measured_bpt_calibration: false,
                compact_tool_schemas: false,
                task_state_ledger: false,
                max_iterations_boost: 0,
            },
            HarnessAblationLevel::B => Self {
                level,
                use_persistent_ledger: true,
                hierarchical_tool_discovery: false,
                command_doc_cache: false,
                active_command_probe: false,
                measured_bpt_calibration: false,
                compact_tool_schemas: false,
                task_state_ledger: true,
                max_iterations_boost: 0,
            },
            HarnessAblationLevel::C => Self {
                level,
                use_persistent_ledger: true,
                hierarchical_tool_discovery: true,
                command_doc_cache: false,
                active_command_probe: false,
                measured_bpt_calibration: false,
                compact_tool_schemas: true,
                task_state_ledger: true,
                max_iterations_boost: 0,
            },
            HarnessAblationLevel::D => Self {
                level,
                use_persistent_ledger: true,
                hierarchical_tool_discovery: true,
                command_doc_cache: true,
                active_command_probe: true,
                measured_bpt_calibration: false,
                compact_tool_schemas: true,
                task_state_ledger: true,
                max_iterations_boost: 0,
            },
            HarnessAblationLevel::E => Self {
                level,
                use_persistent_ledger: true,
                hierarchical_tool_discovery: true,
                command_doc_cache: true,
                active_command_probe: true,
                measured_bpt_calibration: true,
                compact_tool_schemas: true,
                task_state_ledger: true,
                max_iterations_boost: 0,
            },
            HarnessAblationLevel::F => Self {
                level,
                use_persistent_ledger: true,
                hierarchical_tool_discovery: true,
                command_doc_cache: true,
                active_command_probe: true,
                measured_bpt_calibration: true,
                compact_tool_schemas: true,
                task_state_ledger: true,
                max_iterations_boost: 0,
            },
            HarnessAblationLevel::G => Self {
                level,
                use_persistent_ledger: true,
                hierarchical_tool_discovery: true,
                command_doc_cache: true,
                active_command_probe: true,
                measured_bpt_calibration: true,
                compact_tool_schemas: true,
                task_state_ledger: true,
                max_iterations_boost: 2,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCapabilityProfile {
    pub model_id: &'static str,
    pub context_tokens: u64,
    pub max_output_tokens: u64,
    pub default_bytes_per_token: u64,
    pub supports_native_tools: bool,
    pub parallel_tool_calls: bool,
    pub max_tool_iterations: usize,
    pub max_repair_retries_per_turn: usize,
    pub compact_tool_schemas: bool,
    pub requires_explicit_task_state: bool,
    pub requires_json_mode_for_structured_output: bool,
}

impl Default for ModelProfile {
    /// Newly created chats use the owner-selected default T1 profile.
    fn default() -> Self {
        Self::Bonsai25Uncensored
    }
}

impl std::fmt::Display for ModelProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

#[cfg(test)]
mod tests {
    use super::ModelProfile;

    #[test]
    fn public_ids_are_allowlisted_and_stable() {
        assert_eq!(
            ModelProfile::from_id("cortex-t0"),
            Some(ModelProfile::CortexT0)
        );
        assert_eq!(
            ModelProfile::from_id("bonsai25-uncensored"),
            Some(ModelProfile::Bonsai25Uncensored)
        );
        assert_eq!(
            ModelProfile::from_id("bonsai25-official"),
            Some(ModelProfile::Bonsai25Official)
        );
        assert_eq!(ModelProfile::from_id("/arbitrary/model.gguf"), None);
    }

    #[test]
    fn new_and_legacy_defaults_are_distinct() {
        assert_eq!(ModelProfile::default(), ModelProfile::Bonsai25Uncensored);
        assert_eq!(ModelProfile::legacy_default(), ModelProfile::CortexT0);
    }

    #[test]
    fn bonsai_capability_profile_spec_settings() {
        let caps = ModelProfile::Bonsai25Uncensored.capability_profile();
        assert_eq!(caps.context_tokens, 32_768);
        assert_eq!(caps.max_output_tokens, 2048);
        assert_eq!(caps.default_bytes_per_token, 3);
        assert_eq!(caps.max_tool_iterations, 8);
        assert_eq!(caps.max_repair_retries_per_turn, 2);
        assert!(caps.compact_tool_schemas);
        assert!(caps.requires_explicit_task_state);
        assert!(!caps.parallel_tool_calls);

        let base = crate::core::config::Config::default();
        let cal = ModelProfile::Bonsai25Uncensored.calibrated_config(&base);
        assert_eq!(cal.token_estimate_bytes_per_token, 3);
        assert_eq!(ModelProfile::Bonsai25Uncensored.context_tokens(&base), 32_768);
        assert_eq!(ModelProfile::CortexT0.context_tokens(&base), 32_768);
    }

    #[test]
    fn ablation_profiles_toggle_features_deterministically() {
        use super::{HarnessAblationLevel, HarnessAblationProfile};
        let a = HarnessAblationProfile::for_level(HarnessAblationLevel::A);
        let b = HarnessAblationProfile::for_level(HarnessAblationLevel::B);
        let c = HarnessAblationProfile::for_level(HarnessAblationLevel::C);
        let d = HarnessAblationProfile::for_level(HarnessAblationLevel::D);
        let e = HarnessAblationProfile::for_level(HarnessAblationLevel::E);
        let f = HarnessAblationProfile::for_level(HarnessAblationLevel::F);
        let g = HarnessAblationProfile::for_level(HarnessAblationLevel::G);
        assert!(!a.use_persistent_ledger && !a.command_doc_cache && !a.measured_bpt_calibration);
        assert!(b.use_persistent_ledger && b.task_state_ledger && !b.compact_tool_schemas);
        assert!(c.use_persistent_ledger && c.compact_tool_schemas && c.hierarchical_tool_discovery && !c.command_doc_cache);
        assert!(d.use_persistent_ledger && d.command_doc_cache && d.active_command_probe && !d.measured_bpt_calibration);
        assert!(e.use_persistent_ledger && e.measured_bpt_calibration);
        assert!(f.use_persistent_ledger && f.active_command_probe && f.max_iterations_boost == 0);
        assert!(g.use_persistent_ledger && g.max_iterations_boost == 2);
    }
}
