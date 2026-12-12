use crate::domain::models::run_record::WebMode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Deterministic effort level for answer execution and verification.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EffortTier {
    #[default]
    Low,
    Medium,
    High,
}

impl EffortTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Memory recall isolation mode per account default, chat override, or turn.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Off,
    #[default]
    Local,
    Global,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Local => "local",
            Self::Global => "global",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "local" => Some(Self::Local),
            "global" => Some(Self::Global),
            _ => None,
        }
    }
}

/// Normalized account-wide defaults stored in `user_chat_defaults`.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow, PartialEq, Eq)]
pub struct UserChatDefaults {
    /// The user UUID (gateway `x-uuid`); the column stays `user_id`.
    #[serde(rename = "user_uuid_id", alias = "user_id")]
    pub user_id: String,
    pub effort: String,
    pub memory_scope: String,
    pub thinking: bool,
    pub needs_web: bool,
    pub web_mode: String,
    pub cli_auto_update: bool,
    /// Optional model preference; credentials remain device-local.
    pub model_id: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl UserChatDefaults {
    pub fn with_default_values(user_id: impl Into<String>) -> Self {
        Self {
            user_id: user_id.into(),
            effort: EffortTier::Low.as_str().into(),
            memory_scope: MemoryScope::Local.as_str().into(),
            thinking: false,
            needs_web: false,
            web_mode: "fast".into(),
            cli_auto_update: false,
            model_id: None,
            updated_at: Utc::now(),
        }
    }

    pub fn effort_tier(&self) -> EffortTier {
        EffortTier::parse(&self.effort).unwrap_or(EffortTier::Low)
    }

    pub fn scope(&self) -> MemoryScope {
        MemoryScope::parse(&self.memory_scope).unwrap_or(MemoryScope::Local)
    }

    pub fn web_mode_enum(&self) -> WebMode {
        match self.web_mode.as_str() {
            "medium" => WebMode::Medium,
            "deep" => WebMode::Deep,
            _ => WebMode::Fast,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserChatDefaultsPatch {
    pub effort: Option<EffortTier>,
    pub memory_scope: Option<MemoryScope>,
    pub thinking: Option<bool>,
    pub needs_web: Option<bool>,
    pub web_mode: Option<WebMode>,
    pub cli_auto_update: Option<bool>,
    #[serde(default, with = "double_option")]
    pub model_id: Option<Option<String>>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSettingsOverrides {
    #[serde(default, with = "double_option")]
    pub effort_override: Option<Option<EffortTier>>,
    #[serde(default, with = "double_option")]
    pub memory_scope_override: Option<Option<MemoryScope>>,
    #[serde(default, with = "double_option")]
    pub thinking_override: Option<Option<bool>>,
    #[serde(default, with = "double_option")]
    pub needs_web_override: Option<Option<bool>>,
    #[serde(default, with = "double_option")]
    pub web_mode_override: Option<Option<WebMode>>,
}

mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        T: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Deserialize::deserialize(deserializer).map(Some)
    }

    pub fn serialize<T, S>(value: &Option<Option<T>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: Serialize,
        S: Serializer,
    {
        match value {
            Some(Some(inner)) => inner.serialize(serializer),
            Some(None) => serializer.serialize_none(),
            None => serializer.serialize_none(),
        }
    }
}

/// Resolved settings for one turn after applying account defaults, private
/// chat overrides, and explicit per-turn flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveTurnSettings {
    pub effort: EffortTier,
    pub memory_scope: MemoryScope,
    pub explicit_global_memory: bool,
    pub thinking: bool,
    pub needs_web: bool,
    pub web_mode: WebMode,
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_turn_settings(
    defaults: &UserChatDefaults,
    chat_effort_override: Option<&str>,
    chat_memory_scope_override: Option<&str>,
    chat_thinking_override: Option<bool>,
    chat_needs_web_override: Option<bool>,
    chat_web_mode_override: Option<&str>,
    req_effort: Option<EffortTier>,
    req_memory_scope: Option<MemoryScope>,
    legacy_use_memory: bool,
    req_thinking: Option<bool>,
    req_needs_web: Option<bool>,
    req_web_mode: Option<WebMode>,
) -> EffectiveTurnSettings {
    let effort = req_effort
        .or_else(|| chat_effort_override.and_then(EffortTier::parse))
        .unwrap_or_else(|| defaults.effort_tier());
    let (memory_scope, explicit_global_memory) = match req_memory_scope {
        Some(scope) => (scope, scope == MemoryScope::Global),
        None if legacy_use_memory => (MemoryScope::Global, true),
        None => {
            let resolved = chat_memory_scope_override
                .and_then(MemoryScope::parse)
                .unwrap_or_else(|| defaults.scope());
            (resolved, resolved == MemoryScope::Global)
        }
    };
    let thinking = req_thinking
        .or(chat_thinking_override)
        .unwrap_or(defaults.thinking);
    let needs_web = req_needs_web
        .or(chat_needs_web_override)
        .unwrap_or(defaults.needs_web);
    let web_mode = req_web_mode
        .or_else(|| {
            chat_web_mode_override.map(|v| match v {
                "medium" => WebMode::Medium,
                "deep" => WebMode::Deep,
                _ => WebMode::Fast,
            })
        })
        .unwrap_or_else(|| defaults.web_mode_enum());

    EffectiveTurnSettings {
        effort,
        memory_scope,
        explicit_global_memory,
        thinking,
        needs_web,
        web_mode,
    }
}

#[cfg(test)]
mod account_model_tests {
    use super::*;
    #[test]
    fn omission_preserves_model_null_clears_and_legacy_defaults_remain_identical() {
        let old: UserChatDefaultsPatch = serde_json::from_str(r#"{"thinking":true}"#).unwrap();
        assert_eq!(old.model_id, None);
        let clear: UserChatDefaultsPatch = serde_json::from_str(r#"{"model_id":null}"#).unwrap();
        assert_eq!(clear.model_id, Some(None));
        let set: UserChatDefaultsPatch =
            serde_json::from_str(r#"{"model_id":"openrouter:openai/gpt-4.1-mini"}"#).unwrap();
        assert_eq!(
            set.model_id.as_ref().unwrap().as_deref(),
            Some("openrouter:openai/gpt-4.1-mini")
        );
        let defaults = UserChatDefaults::with_default_values("fixture");
        assert_eq!(defaults.model_id, None);
        assert_eq!(defaults.memory_scope, "local");
        assert_eq!(defaults.effort, "low");
    }
}

/// A model supplied by this request wins. An external account preference never
/// falls back to a local model when this device supplied no provider credential.
pub fn default_model_profile(
    default: Option<&str>,
    explicit: Option<crate::domain::models::model_profile::ModelProfile>,
    has_provider: bool,
) -> Result<
    Option<crate::domain::models::model_profile::ModelProfile>,
    crate::core::process_numbers::ProcessNumber,
> {
    if explicit.is_some() || has_provider {
        return Ok(explicit);
    }
    match default {
        None => Ok(None),
        Some(id) if id.starts_with("openrouter:") => {
            Err(crate::core::process_numbers::PROVIDER_UNAUTHORIZED)
        }
        Some(id) => crate::domain::models::model_profile::ModelProfile::from_id(id)
            .map(Some)
            .ok_or(crate::core::process_numbers::PROVIDER_MODEL),
    }
}
#[cfg(test)]
mod model_default_resolution_tests {
    use super::*;
    use crate::domain::models::model_profile::ModelProfile;
    #[test]
    fn no_missing_key_or_retired_default_can_select_another_model() {
        assert_eq!(default_model_profile(None, None, false).unwrap(), None);
        assert_eq!(
            default_model_profile(Some("cortex-t0"), None, false).unwrap(),
            Some(ModelProfile::CortexT0)
        );
        assert!(default_model_profile(Some("openrouter:example/model"), None, false).is_err());
        assert!(default_model_profile(Some("retired-profile"), None, false).is_err());
        assert_eq!(
            default_model_profile(
                Some("openrouter:example/model"),
                Some(ModelProfile::CortexT0),
                false
            )
            .unwrap(),
            Some(ModelProfile::CortexT0)
        );
        assert_eq!(
            default_model_profile(Some("openrouter:example/model"), None, true).unwrap(),
            None
        );
    }
}
