use crate::{
    core::{
        config::Config,
        process_numbers::{self, ProcessNumber},
    },
    domain::models::{
        chat_session::*, identity::Caller, model_profile::ModelProfile, run_record::WebMode,
        storage::*,
    },
};
use chrono::{DateTime, Utc};
use uuid::Uuid;
pub const MAX_ATTACHMENTS: usize = 10;

/// Keep Unicode characters intact. A word longer than the entire limit uses
/// the character limit, since it has no earlier word boundary.
pub fn title(config: &Config, text: &str, files: &[SessionFile]) -> String {
    if text.trim().is_empty() {
        return files.first().map(|f| f.name.clone()).unwrap_or_default();
    }
    let first = text.lines().next().unwrap_or_default().trim();
    let end = first
        .char_indices()
        .nth(config.chat_title_characters)
        .map(|(i, _)| i);
    let Some(end) = end else { return first.into() };
    let prefix = &first[..end];
    if first[end..].starts_with(char::is_whitespace) {
        return prefix.trim_end().into();
    }
    if let Some((boundary, _)) = prefix.char_indices().rfind(|(_, c)| c.is_whitespace()) {
        return prefix[..boundary].trim_end().into();
    }
    prefix.into()
}
pub(crate) fn prepare(
    config: &Config,
    scope: AppUser,
    session: Uuid,
    input: NextInput,
    files: &[SessionFile],
    now: DateTime<Utc>,
) -> Result<PreparedInput, ProcessNumber> {
    prepare_with_provider(config, scope, session, input, files, now, None)
}
fn prepare_with_provider(
    config: &Config,
    scope: AppUser,
    session: Uuid,
    input: NextInput,
    files: &[SessionFile],
    now: DateTime<Utc>,
    provider: Option<&crate::domain::models::provider::ProviderModel>,
) -> Result<PreparedInput, ProcessNumber> {
    let model_id = if let Some(provider) = provider {
        if input.model_id.is_some() {
            return Err(process_numbers::INVALID_DATA);
        }
        provider.id.clone()
    } else {
        let profile = input.model_id.unwrap_or_else(|| {
            if config.bonsai_enabled {
                ModelProfile::default()
            } else {
                ModelProfile::legacy_default()
            }
        });
        if profile.uses_prism() && !config.bonsai_enabled {
            return Err(process_numbers::MODEL_UNAVAILABLE);
        }
        profile.id().to_owned()
    };
    if (input.text.trim().is_empty() && input.file_ids.is_empty())
        || input.file_ids.len() != files.len()
        || input
            .file_ids
            .iter()
            .zip(files)
            .any(|(id, file)| id.is_empty() || id != &file.file_id)
        || files.len() > MAX_ATTACHMENTS
        || input
            .client_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.note().is_none())
        || input
            .execution_environment
            .as_ref()
            .is_some_and(|env| env.note().is_none())
    {
        return Err(process_numbers::INVALID_DATA);
    }
    let input_id = Uuid::now_v7();
    let output_id = Uuid::now_v7();
    let attachments = files
        .iter()
        .enumerate()
        .map(|(index, file)| InputFile {
            input_id,
            file_id: file.file_id.clone(),
            memory_id: file.memory_id.clone(),
            position: index as i32,
        })
        .collect();
    let web_mode = match input.web_mode {
        WebMode::Fast => "fast",
        WebMode::Medium => "medium",
        WebMode::Deep => "deep",
    };
    Ok(PreparedInput {
        new_chat: None,
        is_agent_child: false,
        scope,
        input: ChatInput {
            input_id,
            session_id: session,
            text: input.text,
            needs_web: input.needs_web,
            web_mode: web_mode.into(),
            use_memory: input.use_memory,
            memory_topic: input.memory_topic,
            thinking: input.thinking,
            model_id,
            created_at: now,
        },
        output: ChatOutput {
            output_id,
            input_id,
            session_id: session,
            status: "running".into(),
            text: String::new(),
            thinking_text: None,
            memory_id: None,
            created_at: now,
            finished_at: None,
        },
        files: attachments,
    })
}
pub fn new_permanent(
    config: &Config,
    caller: &Caller,
    body: NewChat,
    files: &[SessionFile],
    now: DateTime<Utc>,
) -> Result<PreparedInput, ProcessNumber> {
    new_permanent_with_provider(config, caller, body, files, now, None)
}
pub fn new_permanent_with_provider(
    config: &Config,
    caller: &Caller,
    body: NewChat,
    files: &[SessionFile],
    now: DateTime<Utc>,
    provider: Option<&crate::domain::models::provider::ProviderModel>,
) -> Result<PreparedInput, ProcessNumber> {
    if caller.app_id != body.app_id || !config.allowed_apps.contains(&body.app_id.as_str()) {
        return Err(process_numbers::UNKNOWN_APP);
    }
    // The temporary-chat service handles this branch. It must never reach SQL.
    if body.temporary {
        return Err(process_numbers::INVALID_DATA);
    }
    let session = Uuid::now_v7();
    let title = title(config, &body.text, files);
    let mut prepared = prepare_with_provider(
        config,
        caller.storage_scope(),
        session,
        body.input(),
        files,
        now,
        provider,
    )?;
    let model_id = prepared.input.model_id.clone();
    prepared.new_chat = Some(Chat {
        session_id: session,
        app_id: caller.app_id.clone(),
        user_id: caller.user_id.clone().unwrap_or_default(),
        chat_origin: body.chat_origin,
        title,
        persona_id: body.persona_id,
        model_id,
        is_pinned: false,
        created_at: now,
        updated_at: now,
    });
    Ok(prepared)
}
pub fn continue_permanent(
    config: &Config,
    caller: &Caller,
    chat: &Chat,
    body: NextInput,
    files: &[SessionFile],
    now: DateTime<Utc>,
) -> Result<PreparedInput, ProcessNumber> {
    continue_permanent_with_provider(config, caller, chat, body, files, now, None)
}
pub fn continue_permanent_with_provider(
    config: &Config,
    caller: &Caller,
    chat: &Chat,
    body: NextInput,
    files: &[SessionFile],
    now: DateTime<Utc>,
    provider: Option<&crate::domain::models::provider::ProviderModel>,
) -> Result<PreparedInput, ProcessNumber> {
    if chat.app_id != caller.app_id || chat.user_id != caller.user_id.as_deref().unwrap_or_default()
    {
        return Err(process_numbers::NOT_FOUND);
    }
    let mut body = body;
    if provider.is_none() && body.model_id.is_none() {
        body.model_id =
            Some(ModelProfile::from_id(&chat.model_id).ok_or(process_numbers::MODEL_UNAVAILABLE)?);
    }
    prepare_with_provider(
        config,
        caller.storage_scope(),
        chat.session_id,
        body,
        files,
        now,
        provider,
    )
}

#[cfg(test)]
mod provider_identity_tests {
    use super::*;
    #[test]
    fn external_identity_is_prepared_directly_and_keeps_owner_scope() {
        use crate::domain::models::provider::ProviderModel;
        let model = ProviderModel {
            id: "openrouter:fixture/model".into(),
            name: "Fixture".into(),
            provider: "openrouter",
            context_tokens: 8192,
            max_output_tokens: 1024,
            provider_context_tokens: 32768,
            provider_max_output_tokens: Some(4096),
            capabilities: vec!["text"],
            supports_parallel_tool_control: false,
            reasoning_effort_control: false,
            reasoning_efforts: None,
            reasoning_mandatory: false,
            prompt_usd_per_token: None,
            completion_usd_per_token: None,
        };
        let caller = Caller {
            app_id: "cortex".into(),
            user_id: Some("owner".into()),
            is_admin: false,
        };
        let now = Utc::now();
        let body: NewChat = serde_json::from_value(
            serde_json::json!({"app_id":"cortex","chat_origin":"cli","text":"Question"}),
        )
        .unwrap();
        let prepared = new_permanent_with_provider(
            &Config::default(),
            &caller,
            body.clone(),
            &[],
            now,
            Some(&model),
        )
        .unwrap();
        assert_eq!(prepared.input.model_id, model.id);
        let chat = prepared.new_chat.unwrap();
        assert_eq!(chat.model_id, model.id);
        let next: NextInput =
            serde_json::from_value(serde_json::json!({"text":"Next question"})).unwrap();
        assert_eq!(
            continue_permanent_with_provider(
                &Config::default(),
                &caller,
                &chat,
                next.clone(),
                &[],
                now,
                Some(&model)
            )
            .unwrap()
            .input
            .model_id,
            model.id
        );
        let foreign = Caller {
            user_id: Some("other".into()),
            ..caller
        };
        assert!(
            continue_permanent_with_provider(
                &Config::default(),
                &foreign,
                &chat,
                next,
                &[],
                now,
                Some(&model)
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod profile_tests {
    use super::prepare;
    use crate::{
        core::config::Config,
        domain::models::{
            chat_session::NextInput, model_profile::ModelProfile, run_record::WebMode,
            storage::AppUser,
        },
    };
    use chrono::Utc;

    fn input(model_id: Option<ModelProfile>) -> NextInput {
        NextInput {
            text: "hello".into(),
            model_id,
            file_ids: vec![],
            workspace_context_file_id: None,
            remote_session_id: None,
            client_runtime: None,
            execution_environment: None,
            stream: false,
            needs_web: false,
            web_mode: WebMode::Fast,
            use_memory: false,
            memory_topic: None,
            thinking: false,
            effort: None,
            memory_scope: None,
            continue_from: None,
            continuation: None,
        }
    }

    #[test]
    fn omitted_profile_is_t0_when_disabled_and_uncensored_when_enabled() {
        let scope = AppUser {
            app_id: "test".into(),
            user_id: "user".into(),
        };
        let mut config = Config::default();
        let disabled = prepare(
            &config,
            scope.clone(),
            uuid::Uuid::now_v7(),
            input(None),
            &[],
            Utc::now(),
        )
        .unwrap();
        assert_eq!(disabled.input.model_id, "cortex-t0");
        let denied = prepare(
            &config,
            scope.clone(),
            uuid::Uuid::now_v7(),
            input(Some(ModelProfile::Bonsai25Uncensored)),
            &[],
            Utc::now(),
        );
        assert_eq!(
            denied.err().unwrap().number,
            crate::core::process_numbers::MODEL_UNAVAILABLE.number
        );
        config.bonsai_enabled = true;
        let enabled = prepare(
            &config,
            scope,
            uuid::Uuid::now_v7(),
            input(None),
            &[],
            Utc::now(),
        )
        .unwrap();
        assert_eq!(enabled.input.model_id, "bonsai25-uncensored");
    }
}
