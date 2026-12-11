use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, broadcast};
use uuid::Uuid;

use serde::{Deserialize, Serialize};

use crate::core::config::Config;
use crate::dal::remote::cache::RedisCache;
use crate::domain::models::cache::{CacheKey, Lifetime};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoteEventKind {
    Prompt,
    Progress,
    AnswerPart,
    ApprovalRequest,
    ApprovalAnswer,
    Artifact,
    TurnEnd,
    Cancel,
    CommandExpired,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteCliEvent {
    pub id: u64,
    pub kind: RemoteEventKind,
    pub payload: serde_json::Value,
    pub created_at_ms: u64,
}

pub const CLI_COMMANDS_STAGE: &str = "cli_commands_v1";
pub const CLI_COMMAND_RESULT_STAGE: &str = "cli_command_result_v1";
const CLI_COMMANDS_MESSAGE: &str = "CLI commands available";
const MAX_CLI_COMMAND_CATALOG_BYTES: usize = 8 * 1024;
const MAX_CLI_COMMANDS: usize = 16;
const MAX_CLI_COMMAND_NAME_BYTES: usize = 33;
const MAX_CLI_COMMAND_DESCRIPTION_BYTES: usize = 256;
const MAX_CLI_PROGRESS_MESSAGE_BYTES: usize = 256;
const MAX_CLI_COMMAND_RESULT_TEXT_BYTES: usize = 16 * 1024;
const MAX_CLI_PROGRESS_DETAILS_BYTES: usize = 4 * 1024;
const MAX_CLI_PROGRESS_STEP_BYTES: usize = 512;
// JSON may escape each accepted newline/tab with one extra byte; allow that
// bounded encoding overhead plus the fixed event envelope.
const MAX_CLI_COMMAND_RESULT_PAYLOAD_BYTES: usize = 2 * MAX_CLI_COMMAND_RESULT_TEXT_BYTES + 1024;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CliCommandCatalog {
    pub version: u8,
    pub commands: Vec<CliCommandDescriptor>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CliCommandDescriptor {
    pub name: String,
    pub description: String,
    pub remote_safe: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CliCommandResult {
    pub version: u8,
    pub text: String,
}

/// Bounded presentation details emitted by the CLI during a parent turn.
/// These fields augment the durable chat/output transcript; they are not a
/// replacement for it.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CliProgressDetails {
    pub event: Option<String>,
    pub step: Option<String>,
    pub progress: Option<[u64; 2]>,
    pub elapsed_ms: Option<u64>,
    pub expected_ms: Option<u64>,
    pub notice_number: Option<u64>,
}

pub fn cli_progress_details(
    kind: RemoteEventKind,
    payload: &serde_json::Value,
) -> Result<Option<CliProgressDetails>, RemoteCliError> {
    let Some(object) = payload.as_object() else {
        return Ok(None);
    };
    let keys = [
        "event",
        "step",
        "progress",
        "elapsed_ms",
        "expected_ms",
        "notice_number",
    ];
    let has_details = object.keys().any(|key| keys.contains(&key.as_str()));
    if !has_details {
        return Ok(None);
    }
    if kind != RemoteEventKind::Progress {
        return Err(bad_progress("progress details require a progress event"));
    }
    let details_value = serde_json::Value::Object(
        object
            .iter()
            .filter(|(key, _)| keys.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    if serde_json::to_vec(&details_value)
        .map_err(|_| bad_progress("progress details are invalid"))?
        .len()
        > MAX_CLI_PROGRESS_DETAILS_BYTES
    {
        return Err(bad_progress("progress details are too large"));
    }
    let details: CliProgressDetails = serde_json::from_value(details_value)
        .map_err(|_| bad_progress("progress details are invalid"))?;
    match details.event.as_deref() {
        Some("stage")
            if details.step.is_none()
                && details.progress.is_none()
                && details.elapsed_ms.is_none()
                && (details.notice_number.is_none() || payload["status"] == "notice") => {}
        Some("step")
            if details.step.is_some()
                && details.expected_ms.is_none()
                && details.notice_number.is_none() => {}
        Some("notice")
            if details.notice_number.is_some()
                && details.step.is_none()
                && details.progress.is_none()
                && details.elapsed_ms.is_none()
                && details.expected_ms.is_none() => {}
        Some(_) => return Err(bad_progress("progress event details are invalid")),
        None if details.step.is_none()
            && details.progress.is_none()
            && details.elapsed_ms.is_none()
            && details.expected_ms.is_none()
            && details.notice_number.is_none() => {}
        None => return Err(bad_progress("progress event type is required")),
    }
    if details
        .step
        .as_ref()
        .is_some_and(|step| step.trim().is_empty() || step.len() > MAX_CLI_PROGRESS_STEP_BYTES)
        || details
            .progress
            .is_some_and(|[completed, total]| completed > total)
    {
        return Err(bad_progress("progress event values are invalid"));
    }
    Ok(Some(details))
}

pub fn cli_progress_details_value(
    kind: RemoteEventKind,
    payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>, RemoteCliError> {
    let Some(_) = cli_progress_details(kind, payload)? else {
        return Ok(None);
    };
    let Some(object) = payload.as_object() else {
        return Ok(None);
    };
    let keys = [
        "event",
        "step",
        "progress",
        "elapsed_ms",
        "expected_ms",
        "notice_number",
    ];
    Ok(Some(serde_json::Value::Object(
        object
            .iter()
            .filter(|(key, _)| keys.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )))
}

pub fn cli_progress_command_id(
    kind: RemoteEventKind,
    payload: &serde_json::Value,
    ack_command_id: Option<u64>,
) -> Result<Option<(u64, &'static [RemoteEventKind])>, RemoteCliError> {
    if kind != RemoteEventKind::Progress
        || !payload
            .as_object()
            .is_some_and(|o| o.contains_key("command_id"))
    {
        return Ok(None);
    }
    let id = payload
        .get("command_id")
        .and_then(serde_json::Value::as_u64)
        .filter(|id| *id > 0 && *id <= i64::MAX as u64)
        .ok_or_else(|| bad_progress("command_id is invalid"))?;
    let stage = payload.get("stage").and_then(serde_json::Value::as_str);
    let status = payload.get("status").and_then(serde_json::Value::as_str);
    let event = payload.get("event").and_then(serde_json::Value::as_str);
    use RemoteEventKind::{ApprovalAnswer, Cancel, Prompt};
    if ack_command_id.is_some_and(|ack| ack != id) {
        return Err(bad_progress("receipt command IDs must match"));
    }
    let expected_kind: &[RemoteEventKind] = match stage {
        None if event.is_none() && ack_command_id == Some(id) => match status {
            Some("prompt_received" | "prompt_queued" | "command_received" | "invalid_prompt") => {
                &[Prompt]
            }
            Some("approval_received" | "stale_approval_answer" | "invalid_approval_answer") => {
                &[ApprovalAnswer]
            }
            Some("output_not_active") => &[Cancel, ApprovalAnswer],
            Some(
                "no_active_turn" | "cancel_failed" | "cancel_requested" | "cancel_pending"
                | "cancelled",
            ) => &[Cancel],
            _ => return Err(bad_progress("invalid command receipt status")),
        },
        Some(CLI_COMMAND_RESULT_STAGE) => &[Prompt],
        Some("accept") if event == Some("stage") && status == Some("started") => &[Prompt],
        None if event.is_none()
            && matches!(
                status,
                Some(
                    "no_active_turn"
                        | "output_not_active"
                        | "cancel_failed"
                        | "cancel_requested"
                        | "cancel_pending"
                        | "cancelled"
                )
            ) =>
        {
            &[Cancel]
        }
        _ => {
            return Err(bad_progress(
                "command_id is not valid for this progress stage",
            ));
        }
    };
    Ok(Some((id, expected_kind)))
}

fn bad_progress(message: &str) -> RemoteCliError {
    RemoteCliError::BadRequest(message.to_owned())
}

fn valid_cli_command_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2
        || bytes.len() > MAX_CLI_COMMAND_NAME_BYTES
        || bytes[0] != b'/'
        || !bytes[1].is_ascii_lowercase()
    {
        return false;
    }
    bytes[2..].iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
    })
}

fn reject_unknown_progress_fields(
    payload: &serde_json::Value,
    allowed: &[&str],
) -> Result<(), RemoteCliError> {
    let Some(object) = payload.as_object() else {
        return Err(bad_progress("progress payload must be an object"));
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(bad_progress("progress payload contains unsupported fields"));
    }
    Ok(())
}

/// Validate only the reserved typed progress stages; ordinary progress stays
/// wire-compatible with existing CLI versions.
pub fn validate_cli_progress_payload(
    kind: RemoteEventKind,
    payload: &serde_json::Value,
) -> Result<(), RemoteCliError> {
    let stage = payload.get("stage").and_then(serde_json::Value::as_str);
    let has_catalog = payload.get("command_catalog").is_some();
    let has_command_result = payload.get("command_result").is_some();
    if kind != RemoteEventKind::Progress {
        return if has_catalog
            || has_command_result
            || matches!(stage, Some(CLI_COMMANDS_STAGE | CLI_COMMAND_RESULT_STAGE))
        {
            Err(bad_progress("typed command data requires a progress event"))
        } else {
            Ok(())
        };
    }

    match stage {
        Some(CLI_COMMANDS_STAGE) => {
            reject_unknown_progress_fields(
                payload,
                &["stage", "message", "command_catalog", "turn_id"],
            )?;
            if payload.get("message").and_then(serde_json::Value::as_str)
                != Some(CLI_COMMANDS_MESSAGE)
            {
                return Err(bad_progress("command catalog message is invalid"));
            }
            let value = payload
                .get("command_catalog")
                .ok_or_else(|| bad_progress("command_catalog is required for this stage"))?;
            if serde_json::to_vec(value)
                .map_err(|_| bad_progress("command_catalog is invalid"))?
                .len()
                > MAX_CLI_COMMAND_CATALOG_BYTES
            {
                return Err(bad_progress("command_catalog is too large"));
            }
            let catalog: CliCommandCatalog = serde_json::from_value(value.clone())
                .map_err(|_| bad_progress("command_catalog is invalid"))?;
            if catalog.version != 1 || catalog.commands.len() > MAX_CLI_COMMANDS {
                return Err(bad_progress("command_catalog version or size is invalid"));
            }
            let mut names = std::collections::HashSet::new();
            for command in catalog.commands {
                if !valid_cli_command_name(&command.name)
                    || command.description.trim().is_empty()
                    || command.description.len() > MAX_CLI_COMMAND_DESCRIPTION_BYTES
                    || command.description.chars().any(char::is_control)
                    || !names.insert(command.name.to_ascii_lowercase())
                {
                    return Err(bad_progress("command_catalog command is invalid"));
                }
            }
            Ok(())
        }
        Some(CLI_COMMAND_RESULT_STAGE) => {
            reject_unknown_progress_fields(
                payload,
                &[
                    "stage",
                    "message",
                    "command_id",
                    "status",
                    "turn_id",
                    "command_result",
                ],
            )?;
            if has_catalog {
                return Err(bad_progress("command result cannot include a catalog"));
            }
            let message = payload
                .get("message")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| bad_progress("command result message is required"))?;
            let _command_id = payload
                .get("command_id")
                .and_then(serde_json::Value::as_u64)
                .filter(|id| *id > 0 && *id <= i64::MAX as u64)
                .ok_or_else(|| bad_progress("a valid command_id is required"))?;
            let status = payload
                .get("status")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| bad_progress("command result status is required"))?;
            if message.trim().is_empty()
                || message.len() > MAX_CLI_PROGRESS_MESSAGE_BYTES
                || message.chars().any(char::is_control)
                || !matches!(status, "completed" | "failed" | "unsupported")
            {
                return Err(bad_progress("command result is invalid"));
            }
            if let Some(value) = payload.get("command_result") {
                if serde_json::to_vec(payload)
                    .map_err(|_| bad_progress("command_result is invalid"))?
                    .len()
                    > MAX_CLI_COMMAND_RESULT_PAYLOAD_BYTES
                {
                    return Err(bad_progress("command_result payload is too large"));
                }
                let result: CliCommandResult = serde_json::from_value(value.clone())
                    .map_err(|_| bad_progress("command_result is invalid"))?;
                if result.version != 1
                    || result.text.trim().is_empty()
                    || result.text.len() > MAX_CLI_COMMAND_RESULT_TEXT_BYTES
                    || result.text.chars().any(|character| {
                        character.is_control() && !matches!(character, '\n' | '\t')
                    })
                {
                    return Err(bad_progress("command_result version or text is invalid"));
                }
            }
            Ok(())
        }
        _ if has_catalog => Err(bad_progress(
            "command_catalog is allowed only in the command catalog stage",
        )),
        _ if has_command_result => Err(bad_progress(
            "command_result is allowed only in the command result stage",
        )),
        _ => Ok(()),
    }
}

pub fn cli_command_result_id(kind: RemoteEventKind, payload: &serde_json::Value) -> Option<u64> {
    (kind == RemoteEventKind::Progress
        && payload.get("stage").and_then(serde_json::Value::as_str)
            == Some(CLI_COMMAND_RESULT_STAGE))
    .then(|| {
        payload
            .get("command_id")
            .and_then(serde_json::Value::as_u64)
    })
    .flatten()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteCliSessionView {
    pub session_id: String,
    pub device_name: String,
    pub platform: String,
    #[serde(default)]
    pub workspace_path: String,
    pub last_seen_ms: u64,
    pub expires_at_ms: u64,
    pub phone_control: bool,
    pub online: bool,
    pub chat_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteCliHeartbeatView {
    pub session_id: String,
    pub last_seen_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCliSessionRecord {
    pub session_id: String,
    pub device_name: String,
    pub platform: String,
    pub workspace_path: String,
    pub last_seen_ms: u64,
    pub phone_control: bool,
    pub cli_connected: bool,
    pub last_disconnect_ms: Option<u64>,
    pub chat_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCliError {
    NotFound,
    Forbidden,
    AlreadyAnswered,
    BindingConflict,
    CommandExpired,
    BadRequest(String),
    Unavailable,
}

pub trait RemoteCliStore: Send + Sync {
    fn register<'a>(
        &'a self,
        owner_user: &'a str,
        device_name: &'a str,
        platform: &'a str,
        phone_control: bool,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>;

    #[allow(clippy::too_many_arguments)]
    fn register_with_workspace<'a>(
        &'a self,
        owner_user: &'a str,
        device_name: &'a str,
        platform: &'a str,
        workspace_path: &'a str,
        phone_control: bool,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>
    {
        let _ = workspace_path;
        self.register(
            owner_user,
            device_name,
            platform,
            phone_control,
            now_ms,
            session_ttl_ms,
        )
    }

    fn heartbeat<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        now_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>;

    fn unregister<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), RemoteCliError>> + Send + 'a>>;

    fn list_sessions<'a>(
        &'a self,
        caller: &'a str,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<
        Box<dyn Future<Output = Result<Vec<RemoteCliSessionRecord>, RemoteCliError>> + Send + 'a>,
    >;

    fn bind_chat<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        chat_session_id: Uuid,
        expected_chat_session_id: Option<Uuid>,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>;

    fn set_cli_connected<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        connected: bool,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), RemoteCliError>> + Send + 'a>>;

    fn require_phone_control<'a>(
        &'a self,
        _session_id: &'a str,
        _caller: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), RemoteCliError>> + Send + 'a>> {
        Box::pin(async { Err(RemoteCliError::NotFound) })
    }

    #[allow(clippy::too_many_arguments)]
    fn send_prompt<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        prompt: &'a str,
        file_ids: &'a [String],
        source: Option<&'static str>,
        now_ms: u64,
        command_ttl_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>>;

    fn cancel_turn<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        turn_id: Option<&'a str>,
        now_ms: u64,
        command_ttl_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>>;

    #[allow(clippy::too_many_arguments)]
    fn post_cli_event<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        kind: RemoteEventKind,
        payload: &'a serde_json::Value,
        ack_command_id: Option<u64>,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>>;

    #[allow(clippy::too_many_arguments)]
    fn answer_approval<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        approval_id: &'a str,
        approved: bool,
        now_ms: u64,
        command_ttl_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>>;

    #[allow(clippy::too_many_arguments)]
    fn answer_bound_output_action<'a>(
        &'a self,
        _session_id: &'a str,
        _caller: &'a str,
        _chat_session_id: Uuid,
        _output_id: Uuid,
        _action_id: Uuid,
        _approved: bool,
        _now_ms: u64,
        _command_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>> {
        Box::pin(async { Err(RemoteCliError::NotFound) })
    }

    fn expire_pending_commands<'a>(
        &'a self,
        now_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, RemoteCliError>> + Send + 'a>>;

    fn purge_expired_sessions<'a>(
        &'a self,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<usize, RemoteCliError>> + Send + 'a>>;

    fn cli_commands_since<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        after_cursor: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RemoteCliEvent>, RemoteCliError>> + Send + 'a>>;

    fn ctrl_events_since<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        after_cursor: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RemoteCliEvent>, RemoteCliError>> + Send + 'a>>;
}

struct PendingCommand {
    event_id: u64,
    expires_at_ms: u64,
    acked: bool,
    expired: bool,
}

struct MemSession {
    session_id: String,
    owner_user: String,
    device_name: String,
    platform: String,
    workspace_path: String,
    phone_control: bool,
    last_seen_ms: u64,
    cli_connected: bool,
    last_disconnect_ms: Option<u64>,
    expires_at_ms: u64,
    next_cli_seq: u64,
    next_ctrl_seq: u64,
    cli_commands: Vec<RemoteCliEvent>,
    ctrl_events: Vec<RemoteCliEvent>,
    pending_commands: Vec<PendingCommand>,
    answered_approvals: BTreeMap<String, bool>,
    chat_session_id: Option<String>,
}

fn require_mem_phone_control(session: &MemSession, caller: &str) -> Result<(), RemoteCliError> {
    if !session.phone_control {
        return Err(RemoteCliError::NotFound);
    }
    if session.owner_user != caller {
        return Err(RemoteCliError::Forbidden);
    }
    Ok(())
}

/// In-memory test double for isolated unit tests.
#[derive(Default)]
pub struct InMemoryRemoteCliStore {
    sessions: RwLock<HashMap<String, MemSession>>,
}

impl RemoteCliStore for InMemoryRemoteCliStore {
    fn register<'a>(
        &'a self,
        owner_user: &'a str,
        device_name: &'a str,
        platform: &'a str,
        phone_control: bool,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>
    {
        self.register_with_workspace(
            owner_user,
            device_name,
            platform,
            "",
            phone_control,
            now_ms,
            session_ttl_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn register_with_workspace<'a>(
        &'a self,
        owner_user: &'a str,
        device_name: &'a str,
        platform: &'a str,
        workspace_path: &'a str,
        phone_control: bool,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>
    {
        Box::pin(async move {
            let sid = Uuid::now_v7().to_string();
            let rec = MemSession {
                session_id: sid.clone(),
                owner_user: owner_user.to_string(),
                device_name: device_name.to_string(),
                platform: platform.to_string(),
                workspace_path: workspace_path.to_string(),
                phone_control,
                last_seen_ms: now_ms,
                cli_connected: phone_control,
                last_disconnect_ms: None,
                expires_at_ms: now_ms.saturating_add(session_ttl_ms.max(1)),
                next_cli_seq: 0,
                next_ctrl_seq: 0,
                cli_commands: Vec::new(),
                ctrl_events: Vec::new(),
                pending_commands: Vec::new(),
                answered_approvals: BTreeMap::new(),
                chat_session_id: None,
            };
            let out = RemoteCliSessionRecord {
                session_id: rec.session_id.clone(),
                device_name: rec.device_name.clone(),
                platform: rec.platform.clone(),
                workspace_path: rec.workspace_path.clone(),
                last_seen_ms: rec.last_seen_ms,
                phone_control: rec.phone_control,
                cli_connected: rec.cli_connected,
                last_disconnect_ms: None,
                chat_session_id: rec.chat_session_id.clone(),
            };
            self.sessions.write().await.insert(sid, rec);
            Ok(out)
        })
    }

    fn heartbeat<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        now_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let s = guard.get_mut(session_id).ok_or(RemoteCliError::NotFound)?;
            if s.owner_user != caller {
                return Err(RemoteCliError::Forbidden);
            }
            s.last_seen_ms = now_ms.max(s.last_seen_ms);
            Ok(RemoteCliSessionRecord {
                session_id: s.session_id.clone(),
                device_name: s.device_name.clone(),
                platform: s.platform.clone(),
                workspace_path: s.workspace_path.clone(),
                last_seen_ms: s.last_seen_ms,
                phone_control: s.phone_control,
                cli_connected: s.cli_connected,
                last_disconnect_ms: s.last_disconnect_ms,
                chat_session_id: s.chat_session_id.clone(),
            })
        })
    }

    fn unregister<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let s = guard.get(session_id).ok_or(RemoteCliError::NotFound)?;
            if s.owner_user != caller {
                return Err(RemoteCliError::Forbidden);
            }
            guard.remove(session_id);
            Ok(())
        })
    }

    fn list_sessions<'a>(
        &'a self,
        caller: &'a str,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<
        Box<dyn Future<Output = Result<Vec<RemoteCliSessionRecord>, RemoteCliError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let guard = self.sessions.read().await;
            let cutoff = now_ms.saturating_sub(session_ttl_ms.max(1));
            Ok(guard
                .values()
                .filter(|s| s.owner_user == caller && s.phone_control && s.last_seen_ms > cutoff)
                .map(|s| RemoteCliSessionRecord {
                    session_id: s.session_id.clone(),
                    device_name: s.device_name.clone(),
                    platform: s.platform.clone(),
                    workspace_path: s.workspace_path.clone(),
                    last_seen_ms: s.last_seen_ms,
                    phone_control: s.phone_control,
                    cli_connected: s.cli_connected,
                    last_disconnect_ms: s.last_disconnect_ms,
                    chat_session_id: s.chat_session_id.clone(),
                })
                .collect())
        })
    }

    fn bind_chat<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        chat_session_id: Uuid,
        expected_chat_session_id: Option<Uuid>,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliSessionRecord, RemoteCliError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let session = guard.get_mut(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(session, caller)?;
            let current = session
                .chat_session_id
                .as_deref()
                .and_then(|value| Uuid::parse_str(value).ok());
            if current != Some(chat_session_id) && current != expected_chat_session_id {
                return Err(RemoteCliError::BindingConflict);
            }
            session.chat_session_id = Some(chat_session_id.to_string());
            Ok(RemoteCliSessionRecord {
                session_id: session.session_id.clone(),
                device_name: session.device_name.clone(),
                platform: session.platform.clone(),
                workspace_path: session.workspace_path.clone(),
                last_seen_ms: session.last_seen_ms,
                phone_control: session.phone_control,
                cli_connected: session.cli_connected,
                last_disconnect_ms: session.last_disconnect_ms,
                chat_session_id: session.chat_session_id.clone(),
            })
        })
    }

    fn set_cli_connected<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        connected: bool,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let s = guard.get_mut(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)?;
            s.cli_connected = connected;
            s.last_seen_ms = now_ms;
            s.expires_at_ms = s
                .expires_at_ms
                .max(now_ms.saturating_add(session_ttl_ms.max(1)));
            if !connected {
                s.last_disconnect_ms = Some(now_ms);
            }
            Ok(())
        })
    }

    fn require_phone_control<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let guard = self.sessions.read().await;
            let s = guard.get(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)
        })
    }

    fn send_prompt<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        prompt: &'a str,
        file_ids: &'a [String],
        source: Option<&'static str>,
        now_ms: u64,
        command_ttl_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let s = guard.get_mut(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)?;
            s.expires_at_ms = s
                .expires_at_ms
                .max(now_ms.saturating_add(session_ttl_ms.max(1)));
            s.next_cli_seq += 1;
            let ev = RemoteCliEvent {
                id: s.next_cli_seq,
                kind: RemoteEventKind::Prompt,
                payload: serde_json::json!({ "prompt": prompt, "file_ids": file_ids, "source": source }),
                created_at_ms: now_ms,
            };
            s.cli_commands.push(ev.clone());
            s.pending_commands.push(PendingCommand {
                event_id: ev.id,
                expires_at_ms: now_ms.saturating_add(command_ttl_ms.max(1)),
                acked: false,
                expired: false,
            });
            Ok(ev)
        })
    }

    fn cancel_turn<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        turn_id: Option<&'a str>,
        now_ms: u64,
        command_ttl_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let s = guard.get_mut(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)?;
            s.expires_at_ms = s
                .expires_at_ms
                .max(now_ms.saturating_add(session_ttl_ms.max(1)));
            let payload = serde_json::json!({ "turn_id": turn_id });
            s.next_cli_seq += 1;
            let cli_ev = RemoteCliEvent {
                id: s.next_cli_seq,
                kind: RemoteEventKind::Cancel,
                payload: payload.clone(),
                created_at_ms: now_ms,
            };
            s.cli_commands.push(cli_ev.clone());
            s.pending_commands.push(PendingCommand {
                event_id: cli_ev.id,
                expires_at_ms: now_ms.saturating_add(command_ttl_ms.max(1)),
                acked: false,
                expired: false,
            });
            s.next_ctrl_seq += 1;
            s.ctrl_events.push(RemoteCliEvent {
                id: s.next_ctrl_seq,
                kind: RemoteEventKind::Cancel,
                payload,
                created_at_ms: now_ms,
            });
            Ok(cli_ev)
        })
    }

    fn post_cli_event<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        kind: RemoteEventKind,
        payload: &'a serde_json::Value,
        ack_command_id: Option<u64>,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let s = guard.get_mut(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)?;
            validate_cli_progress_payload(kind, payload)?;
            cli_progress_details(kind, payload)?;
            if let Some((command_id, expected_kind)) =
                cli_progress_command_id(kind, payload, ack_command_id)?
                && !s
                    .cli_commands
                    .iter()
                    .any(|event| event.id == command_id && expected_kind.contains(&event.kind))
            {
                return Err(bad_progress(
                    "command_id does not match this progress event",
                ));
            }
            if let Some(command_id) = cli_command_result_id(kind, payload)
                && !s
                    .cli_commands
                    .iter()
                    .any(|event| event.id == command_id && event.kind == RemoteEventKind::Prompt)
            {
                return Err(bad_progress("command_id does not belong to this session"));
            }
            if let Some(id) = ack_command_id {
                let pending = s
                    .pending_commands
                    .iter()
                    .find(|p| p.event_id == id)
                    .ok_or_else(|| bad_progress("unknown receipt command"))?;
                if pending.expired || (!pending.acked && now_ms > pending.expires_at_ms) {
                    return Err(RemoteCliError::CommandExpired);
                }
            }
            if kind == RemoteEventKind::ApprovalAnswer {
                let aid = payload
                    .get("approval_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| RemoteCliError::BadRequest("approval_id is required".into()))?;
                let approved = payload
                    .get("approved")
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| {
                        RemoteCliError::BadRequest("approved boolean is required".into())
                    })?;
                if s.answered_approvals.contains_key(aid) {
                    return Err(RemoteCliError::AlreadyAnswered);
                }
                s.answered_approvals.insert(aid.to_string(), approved);
            }
            s.last_seen_ms = now_ms;
            s.cli_connected = true;
            s.expires_at_ms = s
                .expires_at_ms
                .max(now_ms.saturating_add(session_ttl_ms.max(1)));
            if let Some(cmd_id) = ack_command_id {
                for p in &mut s.pending_commands {
                    if p.event_id == cmd_id {
                        p.acked = true;
                    }
                }
            }
            s.next_ctrl_seq += 1;
            let ev = RemoteCliEvent {
                id: s.next_ctrl_seq,
                kind,
                payload: payload.clone(),
                created_at_ms: now_ms,
            };
            s.ctrl_events.push(ev.clone());
            Ok(ev)
        })
    }

    fn answer_approval<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        approval_id: &'a str,
        approved: bool,
        now_ms: u64,
        command_ttl_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteCliEvent, RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let s = guard.get_mut(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)?;
            if s.answered_approvals.contains_key(approval_id) {
                return Err(RemoteCliError::AlreadyAnswered);
            }
            s.answered_approvals
                .insert(approval_id.to_string(), approved);
            s.expires_at_ms = s
                .expires_at_ms
                .max(now_ms.saturating_add(session_ttl_ms.max(1)));
            let payload = serde_json::json!({ "approval_id": approval_id, "approved": approved });
            s.next_cli_seq += 1;
            let cli_ev = RemoteCliEvent {
                id: s.next_cli_seq,
                kind: RemoteEventKind::ApprovalAnswer,
                payload: payload.clone(),
                created_at_ms: now_ms,
            };
            s.cli_commands.push(cli_ev.clone());
            s.pending_commands.push(PendingCommand {
                event_id: cli_ev.id,
                expires_at_ms: now_ms.saturating_add(command_ttl_ms.max(1)),
                acked: false,
                expired: false,
            });
            s.next_ctrl_seq += 1;
            s.ctrl_events.push(RemoteCliEvent {
                id: s.next_ctrl_seq,
                kind: RemoteEventKind::ApprovalAnswer,
                payload,
                created_at_ms: now_ms,
            });
            Ok(cli_ev)
        })
    }

    fn expire_pending_commands<'a>(
        &'a self,
        now_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let mut touched = Vec::new();
            for s in guard.values_mut() {
                let mut expired = Vec::new();
                for p in &mut s.pending_commands {
                    if !p.acked && now_ms > p.expires_at_ms {
                        p.acked = true;
                        p.expired = true;
                        expired.push(p.event_id);
                    }
                }
                for cmd_id in expired {
                    s.next_ctrl_seq += 1;
                    s.ctrl_events.push(RemoteCliEvent {
                        id: s.next_ctrl_seq,
                        kind: RemoteEventKind::CommandExpired,
                        payload: serde_json::json!({ "command_id": cmd_id, "status": "not_delivered" }),
                        created_at_ms: now_ms,
                    });
                    touched.push(s.session_id.clone());
                }
            }
            Ok(touched)
        })
    }

    fn purge_expired_sessions<'a>(
        &'a self,
        now_ms: u64,
        session_ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<usize, RemoteCliError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.sessions.write().await;
            let cutoff = now_ms.saturating_sub(session_ttl_ms.max(1));
            let before = guard.len();
            guard.retain(|_, s| s.last_seen_ms > cutoff);
            Ok(before - guard.len())
        })
    }

    fn cli_commands_since<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        after_cursor: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RemoteCliEvent>, RemoteCliError>> + Send + 'a>>
    {
        Box::pin(async move {
            let guard = self.sessions.read().await;
            let s = guard.get(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)?;
            Ok(s.cli_commands
                .iter()
                .filter(|e| {
                    e.id > after_cursor
                        && !s
                            .pending_commands
                            .iter()
                            .any(|p| p.event_id == e.id && p.expired)
                })
                .cloned()
                .collect())
        })
    }

    fn ctrl_events_since<'a>(
        &'a self,
        session_id: &'a str,
        caller: &'a str,
        after_cursor: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RemoteCliEvent>, RemoteCliError>> + Send + 'a>>
    {
        Box::pin(async move {
            let guard = self.sessions.read().await;
            let s = guard.get(session_id).ok_or(RemoteCliError::NotFound)?;
            require_mem_phone_control(s, caller)?;
            Ok(s.ctrl_events
                .iter()
                .filter(|e| e.id > after_cursor)
                .cloned()
                .collect())
        })
    }
}

#[cfg(test)]
mod local_session_tests {
    use super::*;

    #[test]
    fn cli_progress_details_keep_bounded_stage_step_and_notice_fields() {
        let step = serde_json::json!({
            "event":"step",
            "step":"file.read.page",
            "progress":[3,10],
            "elapsed_ms":400,
        });
        let parsed = cli_progress_details(RemoteEventKind::Progress, &step)
            .unwrap()
            .unwrap();
        assert_eq!(parsed.event.as_deref(), Some("step"));
        assert_eq!(parsed.step.as_deref(), Some("file.read.page"));
        assert_eq!(parsed.progress, Some([3, 10]));
        assert_eq!(parsed.elapsed_ms, Some(400));

        let gather = serde_json::json!({"event":"stage","stage":"gather","status":"notice","notice_number":1025});
        assert_eq!(
            cli_progress_details_value(RemoteEventKind::Progress, &gather)
                .unwrap()
                .unwrap()["notice_number"],
            1025
        );
        let notice = serde_json::json!({"event":"notice","notice_number":2089});
        let parsed = cli_progress_details(RemoteEventKind::Progress, &notice)
            .unwrap()
            .unwrap();
        assert_eq!(parsed.notice_number, Some(2089));

        let too_large = serde_json::json!({
            "event":"step",
            "step":"x".repeat(MAX_CLI_PROGRESS_STEP_BYTES + 1),
        });
        assert!(cli_progress_details(RemoteEventKind::Progress, &too_large).is_err());
        assert!(cli_progress_details(RemoteEventKind::AnswerPart, &step).is_err());
        let malformed_notice = serde_json::json!({"event":"notice","notice_number":null});
        assert!(cli_progress_details(RemoteEventKind::Progress, &malformed_notice).is_err());
        let malformed_step = serde_json::json!({"event":"step","step":{"name":"file.read.page"}});
        assert!(cli_progress_details(RemoteEventKind::Progress, &malformed_step).is_err());
        let malformed_progress =
            serde_json::json!({"event":"step","step":"file.read.page","progress":[3,"10"]});
        assert!(cli_progress_details(RemoteEventKind::Progress, &malformed_progress).is_err());
    }

    #[tokio::test]
    async fn session_chat_binding_uses_compare_and_set_and_replays_in_session_list() {
        let service = RemoteCliService::default();
        let session = service
            .register("alice", "phone", "android", 10)
            .await
            .unwrap();
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        let linked = service
            .bind_chat(&session.session_id, "alice", first, None, 11)
            .await
            .unwrap();
        assert_eq!(
            linked
                .chat_session_id
                .as_deref()
                .and_then(|id| Uuid::parse_str(id).ok()),
            Some(first)
        );
        assert!(matches!(
            service
                .bind_chat(&session.session_id, "alice", second, None, 12)
                .await,
            Err(RemoteCliError::BindingConflict)
        ));
        let sessions = service.list_sessions("alice", 13).await.unwrap();
        assert_eq!(sessions[0].chat_session_id, Some(first.to_string()));
        assert!(matches!(
            service
                .bind_chat(&session.session_id, "bob", second, Some(first), 14)
                .await,
            Err(RemoteCliError::Forbidden)
        ));
    }

    #[test]
    fn typed_cli_progress_payloads_are_bounded_and_versioned() {
        let catalog = serde_json::json!({
            "stage": CLI_COMMANDS_STAGE,
            "message": CLI_COMMANDS_MESSAGE,
            "command_catalog": {
                "version": 1,
                "commands": [
                    {"name":"/status","description":"Show status","remote_safe":true},
                    {"name":"/open-log","description":"Open a log","remote_safe":false}
                ]
            }
        });
        assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &catalog).is_ok());

        for malformed in [
            serde_json::json!({"stage":CLI_COMMANDS_STAGE,"message":CLI_COMMANDS_MESSAGE,"command_catalog":{"version":2,"commands":[]}}),
            serde_json::json!({"stage":CLI_COMMANDS_STAGE,"message":CLI_COMMANDS_MESSAGE,"command_catalog":{"version":1,"commands":[{"name":"/status","description":"a","remote_safe":true},{"name":"/status","description":"b","remote_safe":true}]}}),
            serde_json::json!({"stage":CLI_COMMANDS_STAGE,"message":CLI_COMMANDS_MESSAGE,"command_catalog":{"version":1,"commands":[{"name":"status","description":"a","remote_safe":true}]}}),
            serde_json::json!({"stage":CLI_COMMANDS_STAGE,"message":"other","command_catalog":{"version":1,"commands":[]}}),
            serde_json::json!({"stage":"other","message":"ok","command_catalog":{"version":1,"commands":[]}}),
        ] {
            assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &malformed).is_err());
        }

        let result = serde_json::json!({
            "stage": CLI_COMMAND_RESULT_STAGE,
            "message": "Command completed",
            "command_id": 1,
            "status": "completed"
        });
        assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &result).is_ok());
        for status in ["running", "cancelled", ""] {
            let malformed = serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"done","command_id":1,"status":status});
            assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &malformed).is_err());
        }
        let invalid_id = serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"done","command_id":0,"status":"failed"});
        assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &invalid_id).is_err());

        let full_result = serde_json::json!({
            "stage": CLI_COMMAND_RESULT_STAGE,
            "message": "Command completed",
            "command_id": 1,
            "status": "completed",
            "command_result": {"version": 1, "text": "Model list:\n• local\tready"}
        });
        assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &full_result).is_ok());
        for malformed in [
            serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"done","command_id":1,"status":"completed","command_result":{"version":2,"text":"ok"}}),
            serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"done","command_id":1,"status":"completed","command_result":{"version":1,"text":"  "}}),
            serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"done","command_id":1,"status":"completed","command_result":{"version":1,"text":"bad\u{0001}control"}}),
            serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"done","command_id":1,"status":"completed","command_result":{"version":1,"text":"x".repeat(MAX_CLI_COMMAND_RESULT_TEXT_BYTES + 1)}}),
            serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"done","command_id":1,"status":"completed","command_result":{"version":1,"text":"ok","truncated":true}}),
            serde_json::json!({"stage":CLI_COMMAND_RESULT_STAGE,"message":"two\nlines","command_id":1,"status":"completed"}),
        ] {
            assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &malformed).is_err());
        }

        let too_many = serde_json::json!({
            "stage": CLI_COMMANDS_STAGE,
            "message": CLI_COMMANDS_MESSAGE,
            "command_catalog": {"version":1,"commands":(0..17).map(|index| serde_json::json!({"name":format!("/cmd{index}"),"description":"ok","remote_safe":true})).collect::<Vec<_>>()}
        });
        assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &too_many).is_err());
        let too_long = serde_json::json!({
            "stage": CLI_COMMANDS_STAGE,
            "message": CLI_COMMANDS_MESSAGE,
            "command_catalog": {"version":1,"commands":[{"name":"/cmd","description":"x".repeat(MAX_CLI_COMMAND_DESCRIPTION_BYTES + 1),"remote_safe":true}]}
        });
        assert!(validate_cli_progress_payload(RemoteEventKind::Progress, &too_long).is_err());
    }

    #[tokio::test]
    async fn released_cli_receipts_accept_phone_files_and_skip_expired_prompts() {
        let store = InMemoryRemoteCliStore::default();
        let session = store
            .register("alice", "termux", "android", true, 1, 1000)
            .await
            .unwrap();
        let id = &session.session_id;
        let files = vec!["image-file".to_owned()];
        let mut now = 2;
        for status in ["prompt_received", "prompt_queued", "command_received"] {
            let cmd = store
                .send_prompt(id, "alice", "describe", &files, None, now, 10, 1000)
                .await
                .unwrap();
            let replay = store
                .cli_commands_since(id, "alice", cmd.id - 1)
                .await
                .unwrap();
            assert_eq!(replay[0].payload["file_ids"], serde_json::json!(files));
            let receipt = serde_json::json!({"status":status,"command_id":cmd.id});
            assert!(
                store
                    .post_cli_event(
                        id,
                        "alice",
                        RemoteEventKind::Progress,
                        &receipt,
                        Some(cmd.id + 1),
                        now + 1,
                        1000
                    )
                    .await
                    .is_err()
            );
            store
                .post_cli_event(
                    id,
                    "alice",
                    RemoteEventKind::Progress,
                    &receipt,
                    Some(cmd.id),
                    now + 1,
                    1000,
                )
                .await
                .unwrap();
            now += 20;
        }
        let cmd = store
            .send_prompt(id, "alice", "late", &[], None, now, 10, 1000)
            .await
            .unwrap();
        let receipt = serde_json::json!({"status":"prompt_received","command_id":cmd.id});
        assert_eq!(
            store
                .post_cli_event(
                    id,
                    "alice",
                    RemoteEventKind::Progress,
                    &receipt,
                    Some(cmd.id),
                    now + 11,
                    1000
                )
                .await
                .unwrap_err(),
            RemoteCliError::CommandExpired
        );
        store.expire_pending_commands(now + 12).await.unwrap();
        assert!(
            store
                .cli_commands_since(id, "alice", cmd.id - 1)
                .await
                .unwrap()
                .is_empty()
        );
        let events = store.ctrl_events_since(id, "alice", 0).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == RemoteEventKind::CommandExpired)
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn typed_cli_catalog_and_results_replay_without_cross_finishing_commands() {
        let store = InMemoryRemoteCliStore::default();
        let alice = store
            .register("alice", "phone", "android", true, 1, 10_000)
            .await
            .unwrap();
        let bob = store
            .register("bob", "phone", "android", true, 1, 10_000)
            .await
            .unwrap();
        let first = store
            .send_prompt(&alice.session_id, "alice", "/one", &[], None, 2, 100, 1000)
            .await
            .unwrap();
        let second = store
            .send_prompt(&alice.session_id, "alice", "/two", &[], None, 3, 100, 1000)
            .await
            .unwrap();
        let bob_command = store
            .send_prompt(&bob.session_id, "bob", "/other", &[], None, 4, 100, 1000)
            .await
            .unwrap();

        let catalog = serde_json::json!({
            "stage": CLI_COMMANDS_STAGE,
            "message": CLI_COMMANDS_MESSAGE,
            "command_catalog": {"version":1,"commands":[
                {"name":"/status","description":"Show status","remote_safe":true}
            ]}
        });
        let listed = store
            .post_cli_event(
                &alice.session_id,
                "alice",
                RemoteEventKind::Progress,
                &catalog,
                None,
                5,
                1000,
            )
            .await
            .unwrap();
        assert_eq!(
            listed.payload["command_catalog"]["commands"][0]["name"],
            "/status"
        );

        for (command, status) in [(&second, "completed"), (&first, "failed")] {
            let payload = serde_json::json!({
                "stage": CLI_COMMAND_RESULT_STAGE,
                "message": format!("{} result", status),
                "command_id": command.id,
                "status": status
            });
            store
                .post_cli_event(
                    &alice.session_id,
                    "alice",
                    RemoteEventKind::Progress,
                    &payload,
                    None,
                    6,
                    1000,
                )
                .await
                .unwrap();
        }
        let wrong_session = serde_json::json!({
            "stage": CLI_COMMAND_RESULT_STAGE,
            "message": "wrong owner command",
            "command_id": second.id,
            "status": "completed"
        });
        assert!(matches!(
            store
                .post_cli_event(
                    &bob.session_id,
                    "bob",
                    RemoteEventKind::Progress,
                    &wrong_session,
                    None,
                    7,
                    1000
                )
                .await,
            Err(RemoteCliError::BadRequest(_))
        ));
        let replay = store
            .ctrl_events_since(&alice.session_id, "alice", 0)
            .await
            .unwrap();
        assert_eq!(replay.len(), 3);
        assert_eq!(replay[0].payload["command_catalog"]["version"], 1);
        assert_eq!(replay[1].payload["command_id"], second.id);
        assert_eq!(replay[1].payload["status"], "completed");
        assert_eq!(replay[2].payload["command_id"], first.id);
        assert_eq!(replay[2].payload["status"], "failed");
        assert_eq!(bob_command.id, first.id);
    }

    #[tokio::test]
    async fn local_session_is_owner_heartbeat_only_and_hidden_from_phone_routes() {
        let store = InMemoryRemoteCliStore::default();
        let session = store
            .register("alice", "laptop", "linux", false, 100, 500)
            .await
            .unwrap();
        assert!(!session.phone_control);
        assert!(!session.cli_connected);
        assert!(
            store
                .list_sessions("alice", 101, 500)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .require_phone_control(&session.session_id, "alice")
                .await,
            Err(RemoteCliError::NotFound)
        );
        assert_eq!(
            store
                .cli_commands_since(&session.session_id, "alice", 0)
                .await,
            Err(RemoteCliError::NotFound)
        );
        assert_eq!(
            store
                .ctrl_events_since(&session.session_id, "alice", 0)
                .await,
            Err(RemoteCliError::NotFound)
        );
        assert_eq!(
            store
                .require_phone_control(&session.session_id, "bob")
                .await,
            Err(RemoteCliError::NotFound)
        );
        assert_eq!(
            store
                .send_prompt(
                    &session.session_id,
                    "alice",
                    "hello",
                    &[],
                    None,
                    200,
                    50,
                    500
                )
                .await,
            Err(RemoteCliError::NotFound)
        );
        assert_eq!(
            store
                .set_cli_connected(&session.session_id, "alice", true, 200, 500)
                .await,
            Err(RemoteCliError::NotFound)
        );

        let heartbeat = store
            .heartbeat(&session.session_id, "alice", 250)
            .await
            .unwrap();
        assert_eq!(heartbeat.last_seen_ms, 250);
        assert!(!heartbeat.cli_connected);
        assert_eq!(
            store.list_sessions("alice", 700, 500).await.unwrap().len(),
            0
        );
        assert_eq!(
            store.heartbeat(&session.session_id, "bob", 300).await,
            Err(RemoteCliError::Forbidden)
        );
    }

    #[tokio::test]
    async fn approval_delivery_supports_private_execution_without_phone_presence() {
        let svc = RemoteCliService::in_memory(15_000, 10_000, 1_000);
        let private = svc
            .register_with_phone_control("alice", "local", "linux", false, 100)
            .await
            .unwrap();
        let payload = serde_json::json!({"approval_id": "private-action", "action": "cwd: /tmp\ncommand: [ls]"});
        svc.post_output_approval_request(&private.session_id, "alice", payload.clone(), 101)
            .await
            .unwrap();
        assert_eq!(
            svc.post_output_approval_request(&private.session_id, "bob", payload.clone(), 102)
                .await,
            Err(RemoteCliError::Forbidden)
        );
        assert!(svc.list_sessions("alice", 103).await.unwrap().is_empty());
        assert!(matches!(
            svc.ctrl_events_since(&private.session_id, "alice", 0).await,
            Err(RemoteCliError::NotFound)
        ));
        let phone = svc
            .register("alice", "phone-enabled", "linux", 104)
            .await
            .unwrap();
        svc.post_output_approval_request(&phone.session_id, "alice", payload.clone(), 105)
            .await
            .unwrap();
        let (events, _) = svc
            .ctrl_events_since(&phone.session_id, "alice", 0)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, RemoteEventKind::ApprovalRequest);
        assert_eq!(events[0].payload, payload);
    }

    #[tokio::test]
    async fn legacy_session_registration_keeps_phone_control_enabled() {
        let store = InMemoryRemoteCliStore::default();
        let session = store
            .register("alice", "phone", "android", true, 100, 500)
            .await
            .unwrap();
        assert!(session.phone_control);
        assert!(session.cli_connected);
        assert_eq!(
            store.list_sessions("alice", 101, 500).await.unwrap().len(),
            1
        );
        store
            .require_phone_control(&session.session_id, "alice")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn service_heartbeat_extends_local_cli_expiry_without_phone_presence() {
        let svc = RemoteCliService::in_memory(15_000, 10_000, 1_000);
        let registered = svc
            .register_with_phone_control("alice", "laptop", "linux", false, 100)
            .await
            .unwrap();
        assert!(!registered.online);
        assert!(!registered.phone_control);
        assert_eq!(registered.expires_at_ms, 1_100);
        let heartbeat = svc
            .heartbeat(&registered.session_id, "alice", 600)
            .await
            .unwrap();
        assert_eq!(heartbeat.last_seen_ms, 600);
        assert_eq!(heartbeat.expires_at_ms, 1_600);
        assert!(
            svc.set_cli_connected(&registered.session_id, "alice", true, 700)
                .await
                .is_err()
        );
    }
}

#[derive(Clone)]
pub struct RemoteCliService {
    store: Arc<dyn RemoteCliStore>,
    file_metadata: Option<crate::dal::remote::hippocampus::Hippocampus>,
    cache: RedisCache,
    reconnect_window_ms: u64,
    command_ttl_ms: u64,
    session_ttl_ms: u64,
    local_cli_tx: Arc<RwLock<HashMap<String, broadcast::Sender<u64>>>>,
    local_ctrl_tx: Arc<RwLock<HashMap<String, broadcast::Sender<u64>>>>,
}

impl Default for RemoteCliService {
    fn default() -> Self {
        Self::in_memory(15_000, 10_000, 3_600_000)
    }
}

impl RemoteCliService {
    pub fn new(store: Arc<dyn RemoteCliStore>, cache: RedisCache, config: &Config) -> Self {
        Self {
            store,
            file_metadata: None,
            cache,
            reconnect_window_ms: config.remote_cli_reconnect_window.as_millis() as u64,
            command_ttl_ms: config.remote_cli_command_ttl.as_millis() as u64,
            session_ttl_ms: config.temporary_ttl.as_millis().max(1) as u64,
            local_cli_tx: Arc::new(RwLock::new(HashMap::new())),
            local_ctrl_tx: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_timeouts(
        store: Arc<dyn RemoteCliStore>,
        cache: RedisCache,
        reconnect_window_ms: u64,
        command_ttl_ms: u64,
        session_ttl_ms: u64,
    ) -> Self {
        Self {
            store,
            file_metadata: None,
            cache,
            reconnect_window_ms,
            command_ttl_ms,
            session_ttl_ms,
            local_cli_tx: Arc::new(RwLock::new(HashMap::new())),
            local_ctrl_tx: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_file_metadata(
        mut self,
        source: crate::dal::remote::hippocampus::Hippocampus,
    ) -> Self {
        self.file_metadata = Some(source);
        self
    }

    pub fn in_memory(reconnect_window_ms: u64, command_ttl_ms: u64, session_ttl_ms: u64) -> Self {
        Self::with_timeouts(
            Arc::new(InMemoryRemoteCliStore::default()),
            RedisCache::new(None, Duration::from_millis(50)),
            reconnect_window_ms,
            command_ttl_ms,
            session_ttl_ms,
        )
    }

    pub fn cache(&self) -> &RedisCache {
        &self.cache
    }

    async fn local_subscribe(
        map: &RwLock<HashMap<String, broadcast::Sender<u64>>>,
        session_id: &str,
    ) -> broadcast::Receiver<u64> {
        {
            let guard = map.read().await;
            if let Some(tx) = guard.get(session_id) {
                return tx.subscribe();
            }
        }
        let mut guard = map.write().await;
        let tx = guard
            .entry(session_id.to_string())
            .or_insert_with(|| broadcast::channel(64).0);
        tx.subscribe()
    }

    async fn local_notify(
        map: &RwLock<HashMap<String, broadcast::Sender<u64>>>,
        session_id: &str,
        seq: u64,
    ) {
        let guard = map.read().await;
        if let Some(tx) = guard.get(session_id) {
            let _ = tx.send(seq);
        }
    }

    async fn notify_cli(&self, session_id: &str, seq: u64) {
        Self::local_notify(&self.local_cli_tx, session_id, seq).await;
        if self.cache.is_configured() {
            let _ = self
                .cache
                .publish(
                    &CacheKey::RemoteCliCliChannel(session_id.to_string()),
                    &seq.to_string(),
                )
                .await;
        }
    }

    async fn notify_ctrl(&self, session_id: &str, seq: u64) {
        Self::local_notify(&self.local_ctrl_tx, session_id, seq).await;
        if self.cache.is_configured() {
            let _ = self
                .cache
                .publish(
                    &CacheKey::RemoteCliCtrlChannel(session_id.to_string()),
                    &seq.to_string(),
                )
                .await;
        }
    }

    async fn set_presence(&self, session_id: &str, connected: bool) {
        if !self.cache.is_configured() {
            return;
        }
        let key = CacheKey::RemoteCliPresence(session_id.to_string());
        if connected {
            let ms = self.reconnect_window_ms.max(1000);
            if let Ok(ttl) = Lifetime::new(Duration::from_millis(ms)) {
                let _ = self
                    .cache
                    .put(&key, &serde_json::json!({"online": true}), ttl)
                    .await;
            }
        } else {
            let _ = self.cache.remove(&key).await;
        }
    }

    pub async fn register(
        &self,
        owner_user: &str,
        device_name: &str,
        platform: &str,
        now_ms: u64,
    ) -> Result<RemoteCliSessionView, RemoteCliError> {
        self.register_with_phone_control(owner_user, device_name, platform, true, now_ms)
            .await
    }

    pub async fn register_with_phone_control(
        &self,
        owner_user: &str,
        device_name: &str,
        platform: &str,
        phone_control: bool,
        now_ms: u64,
    ) -> Result<RemoteCliSessionView, RemoteCliError> {
        self.register_with_workspace(owner_user, device_name, platform, "", phone_control, now_ms)
            .await
    }

    pub async fn register_with_workspace(
        &self,
        owner_user: &str,
        device_name: &str,
        platform: &str,
        workspace_path: &str,
        phone_control: bool,
        now_ms: u64,
    ) -> Result<RemoteCliSessionView, RemoteCliError> {
        if device_name.trim().is_empty() || platform.trim().is_empty() {
            return Err(RemoteCliError::BadRequest(
                "device_name and platform are required".into(),
            ));
        }
        let rec = self
            .store
            .register_with_workspace(
                owner_user,
                device_name.trim(),
                platform.trim(),
                workspace_path.trim(),
                phone_control,
                now_ms,
                self.session_ttl_ms,
            )
            .await?;
        if phone_control {
            self.set_presence(&rec.session_id, true).await;
        }
        Ok(RemoteCliSessionView {
            session_id: rec.session_id,
            device_name: rec.device_name,
            platform: rec.platform,
            workspace_path: rec.workspace_path,
            last_seen_ms: rec.last_seen_ms,
            expires_at_ms: now_ms.saturating_add(self.session_ttl_ms),
            phone_control,
            online: phone_control,
            chat_session_id: rec.chat_session_id,
        })
    }

    pub async fn bind_chat(
        &self,
        session_id: &str,
        caller: &str,
        chat_session_id: Uuid,
        expected_chat_session_id: Option<Uuid>,
        now_ms: u64,
    ) -> Result<RemoteCliSessionView, RemoteCliError> {
        let rec = self
            .store
            .bind_chat(
                session_id,
                caller,
                chat_session_id,
                expected_chat_session_id,
            )
            .await?;
        let valkey_online = if self.cache.is_configured() {
            self.cache
                .get(&CacheKey::RemoteCliPresence(rec.session_id.clone()))
                .await
                .ok()
                .flatten()
                .is_some()
        } else {
            false
        };
        let within_window = rec
            .last_disconnect_ms
            .map(|disconnected| now_ms.saturating_sub(disconnected) <= self.reconnect_window_ms)
            .unwrap_or(false);
        Ok(RemoteCliSessionView {
            session_id: rec.session_id,
            device_name: rec.device_name,
            platform: rec.platform,
            workspace_path: rec.workspace_path,
            last_seen_ms: rec.last_seen_ms,
            expires_at_ms: rec.last_seen_ms.saturating_add(self.session_ttl_ms),
            phone_control: rec.phone_control,
            online: rec.cli_connected || valkey_online || within_window,
            chat_session_id: rec.chat_session_id,
        })
    }

    pub async fn heartbeat(
        &self,
        session_id: &str,
        caller: &str,
        now_ms: u64,
    ) -> Result<RemoteCliHeartbeatView, RemoteCliError> {
        let rec = self.store.heartbeat(session_id, caller, now_ms).await?;
        Ok(RemoteCliHeartbeatView {
            session_id: rec.session_id,
            last_seen_ms: rec.last_seen_ms,
            expires_at_ms: rec.last_seen_ms.saturating_add(self.session_ttl_ms),
        })
    }

    pub async fn require_phone_control(
        &self,
        session_id: &str,
        caller: &str,
    ) -> Result<(), RemoteCliError> {
        self.store.require_phone_control(session_id, caller).await
    }

    pub async fn unregister(&self, session_id: &str, caller: &str) -> Result<(), RemoteCliError> {
        self.store.unregister(session_id, caller).await?;
        self.set_presence(session_id, false).await;
        Ok(())
    }

    pub async fn list_sessions(
        &self,
        caller: &str,
        now_ms: u64,
    ) -> Result<Vec<RemoteCliSessionView>, RemoteCliError> {
        let records = self
            .store
            .list_sessions(caller, now_ms, self.session_ttl_ms)
            .await?;
        let presence_flags = if self.cache.is_configured() && !records.is_empty() {
            let keys: Vec<_> = records
                .iter()
                .map(|r| CacheKey::RemoteCliPresence(r.session_id.clone()))
                .collect();
            self.cache
                .get_many(&keys)
                .await
                .ok()
                .map(|vals| vals.into_iter().map(|v| v.is_some()).collect::<Vec<_>>())
        } else {
            None
        };

        Ok(records
            .into_iter()
            .enumerate()
            .map(|(idx, rec)| {
                let valkey_online = presence_flags
                    .as_ref()
                    .and_then(|flags| flags.get(idx).copied())
                    .unwrap_or(false);
                let within_window = rec
                    .last_disconnect_ms
                    .map(|d| now_ms.saturating_sub(d) <= self.reconnect_window_ms)
                    .unwrap_or(false);
                let online = rec.cli_connected || valkey_online || within_window;
                RemoteCliSessionView {
                    session_id: rec.session_id,
                    device_name: rec.device_name,
                    platform: rec.platform,
                    workspace_path: rec.workspace_path,
                    last_seen_ms: rec.last_seen_ms,
                    expires_at_ms: rec.last_seen_ms.saturating_add(self.session_ttl_ms),
                    phone_control: rec.phone_control,
                    online,
                    chat_session_id: rec.chat_session_id,
                }
            })
            .collect())
    }

    pub async fn set_cli_connected(
        &self,
        session_id: &str,
        caller: &str,
        connected: bool,
        now_ms: u64,
    ) -> Result<(), RemoteCliError> {
        self.store
            .set_cli_connected(session_id, caller, connected, now_ms, self.session_ttl_ms)
            .await?;
        self.set_presence(session_id, connected).await;
        Ok(())
    }

    pub async fn send_prompt(
        &self,
        session_id: &str,
        caller: &str,
        prompt: &str,
        file_ids: Vec<String>,
        source: Option<&'static str>,
        now_ms: u64,
    ) -> Result<RemoteCliEvent, RemoteCliError> {
        if prompt.trim().is_empty() {
            return Err(RemoteCliError::BadRequest("prompt is required".into()));
        }
        let ev = self
            .store
            .send_prompt(
                session_id,
                caller,
                prompt,
                &file_ids,
                source,
                now_ms,
                self.command_ttl_ms,
                self.session_ttl_ms,
            )
            .await?;
        self.notify_cli(session_id, ev.id).await;
        Ok(ev)
    }

    pub async fn cancel_turn(
        &self,
        session_id: &str,
        caller: &str,
        turn_id: Option<String>,
        now_ms: u64,
    ) -> Result<RemoteCliEvent, RemoteCliError> {
        let ev = self
            .store
            .cancel_turn(
                session_id,
                caller,
                turn_id.as_deref(),
                now_ms,
                self.command_ttl_ms,
                self.session_ttl_ms,
            )
            .await?;
        self.notify_cli(session_id, ev.id).await;
        self.notify_ctrl(session_id, 0).await;
        Ok(ev)
    }

    /// Private execution sessions use the same approval ledger without exposing
    /// a phone-control event stream. Validate the owner even when no event is sent.
    pub async fn post_output_approval_request(
        &self,
        session_id: &str,
        caller: &str,
        payload: serde_json::Value,
        now_ms: u64,
    ) -> Result<(), RemoteCliError> {
        let session = self.store.heartbeat(session_id, caller, now_ms).await?;
        if session.phone_control {
            self.post_cli_event(
                session_id,
                caller,
                RemoteEventKind::ApprovalRequest,
                payload,
                None,
                now_ms,
            )
            .await?;
        }
        Ok(())
    }

    pub async fn post_cli_event(
        &self,
        session_id: &str,
        caller: &str,
        kind: RemoteEventKind,
        payload: serde_json::Value,
        ack_command_id: Option<u64>,
        now_ms: u64,
    ) -> Result<RemoteCliEvent, RemoteCliError> {
        let ev = self
            .store
            .post_cli_event(
                session_id,
                caller,
                kind,
                &payload,
                ack_command_id,
                now_ms,
                self.session_ttl_ms,
            )
            .await?;
        self.set_presence(session_id, true).await;
        self.notify_ctrl(session_id, ev.id).await;
        Ok(ev)
    }

    pub async fn answer_approval(
        &self,
        session_id: &str,
        caller: &str,
        approval_id: &str,
        approved: bool,
        now_ms: u64,
    ) -> Result<RemoteCliEvent, RemoteCliError> {
        if approval_id.trim().is_empty() {
            return Err(RemoteCliError::BadRequest("approval_id is required".into()));
        }
        let ev = self
            .store
            .answer_approval(
                session_id,
                caller,
                approval_id,
                approved,
                now_ms,
                self.command_ttl_ms,
                self.session_ttl_ms,
            )
            .await?;
        self.notify_cli(session_id, ev.id).await;
        self.notify_ctrl(session_id, 0).await;
        Ok(ev)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn answer_bound_output_action(
        &self,
        session_id: &str,
        caller: &str,
        chat_session_id: Uuid,
        output_id: Uuid,
        action_id: Uuid,
        approved: bool,
        now_ms: u64,
    ) -> Result<RemoteCliEvent, RemoteCliError> {
        let ev = self
            .store
            .answer_bound_output_action(
                session_id,
                caller,
                chat_session_id,
                output_id,
                action_id,
                approved,
                now_ms,
                self.command_ttl_ms,
            )
            .await?;
        self.notify_cli(session_id, ev.id).await;
        self.notify_ctrl(session_id, 0).await;
        Ok(ev)
    }

    /// Server-side turn lifecycle bridge for Section 27: publishes a durable
    /// `turn_lifecycle` progress event to phone-controlled sessions bound to
    /// `chat_session_id` without modifying CLI online presence.
    pub async fn publish_turn_lifecycle(
        &self,
        caller: &str,
        chat_session_id: Uuid,
        status: &str,
        output_id: Option<Uuid>,
        error_number: Option<u16>,
        now_ms: u64,
    ) {
        if caller.trim().is_empty() {
            return;
        }
        let Ok(sessions) = self
            .store
            .list_sessions(caller, now_ms, self.session_ttl_ms)
            .await
        else {
            return;
        };
        let target = chat_session_id.to_string();
        for rec in sessions
            .into_iter()
            .filter(|rec| rec.phone_control && rec.chat_session_id.as_deref() == Some(target.as_str()))
        {
            let message = match error_number {
                Some(code) => format!("Turn {status} (error {code})"),
                None => format!("Turn {status}"),
            };
            let (kind, mut payload) = match status {
                "done" | "failed" | "cancelled" => (
                    RemoteEventKind::TurnEnd,
                    serde_json::json!({
                        "status": status,
                        "message": message,
                    }),
                ),
                _ => (
                    RemoteEventKind::Progress,
                    serde_json::json!({
                        "stage": "turn_lifecycle",
                        "status": status,
                        "message": message,
                    }),
                ),
            };
            if let Some(oid) = output_id {
                payload["turn_id"] = serde_json::json!(oid.to_string());
            }
            if let Ok(ev) = self
                .store
                .post_cli_event(
                    &rec.session_id,
                    caller,
                    kind,
                    &payload,
                    None,
                    now_ms,
                    self.session_ttl_ms,
                )
                .await
            {
                self.notify_ctrl(&rec.session_id, ev.id).await;
            }
        }
    }

    pub async fn expire_pending_commands(&self, now_ms: u64) -> Result<usize, RemoteCliError> {
        let touched = self.store.expire_pending_commands(now_ms).await?;
        let count = touched.len();
        for sid in touched {
            self.notify_ctrl(&sid, 0).await;
        }
        Ok(count)
    }

    pub async fn purge_expired_sessions(&self, now_ms: u64) -> Result<usize, RemoteCliError> {
        self.store
            .purge_expired_sessions(now_ms, self.session_ttl_ms)
            .await
    }

    pub async fn cli_commands_since(
        &self,
        session_id: &str,
        caller: &str,
        after_cursor: u64,
    ) -> Result<(Vec<RemoteCliEvent>, broadcast::Receiver<u64>), RemoteCliError> {
        self.store.require_phone_control(session_id, caller).await?;
        let rx = Self::local_subscribe(&self.local_cli_tx, session_id).await;
        let mut replay = self
            .store
            .cli_commands_since(session_id, caller, after_cursor)
            .await?;
        if let Some(source) = &self.file_metadata {
            let ids = replay
                .iter()
                .filter(|ev| ev.kind == RemoteEventKind::Prompt)
                .filter_map(|ev| ev.payload["file_ids"].as_array())
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect::<std::collections::HashSet<_>>();
            if !ids.is_empty() {
                let scope = crate::domain::models::storage::AppUser {
                    app_id: "cortex".into(),
                    user_id: caller.into(),
                };
                // Display metadata must never consume the 10-second command delivery window.
                if let Ok(found) = tokio::time::timeout(
                    Duration::from_millis(700),
                    source.attachment_refs(&scope, ids),
                )
                .await
                {
                    for event in replay
                        .iter_mut()
                        .filter(|ev| ev.kind == RemoteEventKind::Prompt)
                    {
                        if let Some(ids) = event.payload["file_ids"].as_array() {
                            let files: Vec<_> = ids
                                .iter()
                                .filter_map(|id| found.get(id.as_str()?))
                                .collect();
                            if !files.is_empty() {
                                event.payload["attachments"] = serde_json::json!(files);
                            }
                        }
                    }
                }
            }
        }
        Ok((replay, rx))
    }

    pub async fn ctrl_events_since(
        &self,
        session_id: &str,
        caller: &str,
        after_cursor: u64,
    ) -> Result<(Vec<RemoteCliEvent>, broadcast::Receiver<u64>), RemoteCliError> {
        self.store.require_phone_control(session_id, caller).await?;
        let rx = Self::local_subscribe(&self.local_ctrl_tx, session_id).await;
        let replay = self
            .store
            .ctrl_events_since(session_id, caller, after_cursor)
            .await?;
        Ok((replay, rx))
    }

    pub async fn subscribe_cli_pubsub(&self, session_id: &str) -> Option<redis::aio::PubSub> {
        if !self.cache.is_configured() {
            return None;
        }
        self.cache
            .subscribe(&CacheKey::RemoteCliCliChannel(session_id.to_string()))
            .await
            .ok()
    }

    pub async fn subscribe_ctrl_pubsub(&self, session_id: &str) -> Option<redis::aio::PubSub> {
        if !self.cache.is_configured() {
            return None;
        }
        self.cache
            .subscribe(&CacheKey::RemoteCliCtrlChannel(session_id.to_string()))
            .await
            .ok()
    }
}
