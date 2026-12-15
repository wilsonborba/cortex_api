use axum::{
    Json, Router,
    body::Body,
    extract::{FromRef, Path, Query, State},
    http::{Request, StatusCode},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, convert::Infallible, sync::Arc, time::Duration};
use uuid::Uuid;

use crate::domain::services::chat_runtime::Finished;
use crate::{
    domain::services::agent_runs::{
        AgentRunService, ChildEventKind, ChildRunError, OutputAction, PendingChildAction,
    },
    domain::services::{
        chat_runtime::ChatRuntime,
        remote_cli::{RemoteCliError, RemoteCliService},
    },
    presentation::{
        UserId,
        identity::CallerContext,
        response::{self, Envelope},
    },
};

fn now() -> DateTime<Utc> {
    Utc::now()
}
fn terminal_text_is_safe(value: &str) -> bool {
    value.chars().all(|ch| {
        (!ch.is_control() || ch == '\n' || ch == '\t')
            && !matches!(ch as u32, 0x202a..=0x202e | 0x2066..=0x2069)
    })
}
fn safe_error_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}
fn map_error(error: ChildRunError) -> Response {
    match error {
        ChildRunError::NotFound => response::error(
            StatusCode::NOT_FOUND,
            crate::core::process_numbers::AGENT_RUN_NOT_FOUND,
        ),
        ChildRunError::Forbidden => response::error(
            StatusCode::FORBIDDEN,
            crate::core::process_numbers::REMOTE_SESSION_FORBIDDEN,
        ),
        ChildRunError::Conflict => response::error(
            StatusCode::CONFLICT,
            crate::core::process_numbers::AGENT_RUN_CONFLICT,
        ),
        ChildRunError::Invalid => response::error(
            StatusCode::BAD_REQUEST,
            crate::core::process_numbers::INVALID_DATA,
        ),
        ChildRunError::Unavailable => response::error(
            StatusCode::SERVICE_UNAVAILABLE,
            crate::core::process_numbers::REMOTE_CLI_UNAVAILABLE,
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateChild {
    parent_run_id: String,
    role: String,
    task: String,
    budget_tokens: u32,
}
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum AppendKind {
    Progress,
    Completed,
    Failed,
    Cancelled,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendEvent {
    event_id: Uuid,
    kind: AppendKind,
    message: Option<String>,
    result: Option<String>,
    error_code: Option<String>,
}
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum ActionKind {
    FileChange,
    Command,
}
impl ActionKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::FileChange => "file_change",
            Self::Command => "command",
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAction {
    action_id: Uuid,
    parent_run_id: String,
    kind: ActionKind,
    payload_digest: String,
    display: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerAction {
    approved: bool,
    payload_digest: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventQuery {
    after: Option<u64>,
}

#[derive(Clone)]
struct AgentRunHttpState {
    service: AgentRunService,
    remote_cli: Option<RemoteCliService>,
}
#[derive(Clone)]
struct PhoneGuard(Option<RemoteCliService>);
impl FromRef<AgentRunHttpState> for AgentRunService {
    fn from_ref(state: &AgentRunHttpState) -> Self {
        state.service.clone()
    }
}
impl FromRef<AgentRunHttpState> for PhoneGuard {
    fn from_ref(state: &AgentRunHttpState) -> Self {
        Self(state.remote_cli.clone())
    }
}

pub fn router(service: AgentRunService) -> Router {
    build_router(service, None)
}

pub fn router_with_remote_cli(service: AgentRunService, remote_cli: RemoteCliService) -> Router {
    build_router(service, Some(remote_cli))
}

fn build_router(service: AgentRunService, remote_cli: Option<RemoteCliService>) -> Router {
    Router::new()
        .route("/remote/sessions/{session_id}/children", post(create_child))
        .route(
            "/remote/sessions/{session_id}/children/{child_id}",
            get(child_detail),
        )
        .route(
            "/remote/sessions/{session_id}/children/{child_id}/events",
            get(events).post(append_event),
        )
        .route(
            "/remote/sessions/{session_id}/children/{child_id}/cancel",
            post(cancel),
        )
        .route(
            "/remote/sessions/{session_id}/children/{child_id}/actions",
            post(create_action),
        )
        .route(
            "/remote/sessions/{session_id}/children/{child_id}/actions/{action_id}/answer",
            post(answer_action),
        )
        .route_layer(middleware::from_fn_with_state(
            PhoneGuard(remote_cli.clone()),
            require_phone_session,
        ))
        .with_state(AgentRunHttpState {
            service,
            remote_cli,
        })
}

async fn require_phone_session(
    State(PhoneGuard(remote_cli)): State<PhoneGuard>,
    UserId(owner): UserId,
    Path(params): Path<std::collections::HashMap<String, String>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if let Some(remote_cli) = remote_cli {
        let Some(session) = params
            .get("session_id")
            .and_then(|value| Uuid::parse_str(value).ok())
        else {
            return response::error(
                StatusCode::NOT_FOUND,
                crate::core::process_numbers::REMOTE_SESSION_NOT_FOUND,
            );
        };
        if let Err(error) = remote_cli
            .require_phone_control(&session.to_string(), &owner)
            .await
        {
            let (status, process) = match error {
                RemoteCliError::NotFound => (
                    StatusCode::NOT_FOUND,
                    crate::core::process_numbers::REMOTE_SESSION_NOT_FOUND,
                ),
                RemoteCliError::Forbidden => (
                    StatusCode::FORBIDDEN,
                    crate::core::process_numbers::REMOTE_SESSION_FORBIDDEN,
                ),
                _ => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    crate::core::process_numbers::REMOTE_CLI_UNAVAILABLE,
                ),
            };
            return response::error(status, process);
        }
    }
    next.run(request).await
}

#[derive(Clone)]
struct OutputActionState {
    command_assessor: Arc<crate::dal::local::command_safety::Supervisor>,
    service: AgentRunService,
    runtime: Arc<ChatRuntime>,
    remote_cli: RemoteCliService,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateOutputAction {
    call_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterChildCall {
    call_id: Uuid,
}

#[derive(Serialize)]
struct BoundChildView {
    child_id: Uuid,
    parent_call_id: Uuid,
    status: crate::domain::services::agent_runs::ChildRunStatus,
    depth: u8,
    budget_tokens: u32,
    child_chat_session_id: Option<Uuid>,
    child_output_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingSubagentArgs {
    role: String,
    task: String,
    context: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerOutputAction {
    approved: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimOutputAction {
    call_id: Uuid,
    action_digest: String,
}

#[derive(Serialize)]
struct OutputActionView {
    action_id: Uuid,
    call_id: Uuid,
    name: String,
    action_kind: String,
    action_digest: String,
    display: String,
    expires_at: DateTime<Utc>,
    status: &'static str,
}

impl OutputActionView {
    fn from_action(action: OutputAction, now: DateTime<Utc>) -> Self {
        let status = action.status(now);
        Self {
            action_id: action.action_id,
            call_id: action.call_id,
            name: action.tool_name,
            action_kind: action.action_kind,
            action_digest: action.action_digest,
            display: action.display,
            expires_at: action.expires_at,
            status,
        }
    }
}

pub fn output_router(
    service: AgentRunService,
    runtime: Arc<ChatRuntime>,
    remote_cli: RemoteCliService,
) -> Router {
    let state = OutputActionState {
        command_assessor: Arc::new(crate::dal::local::command_safety::Supervisor::first_party()),
        service,
        runtime,
        remote_cli,
    };
    Router::new()
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/children",
            post(create_bound_child),
        )
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/children/{child_id}",
            get(bound_child_detail),
        )
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/children/{child_id}/events",
            get(bound_child_events),
        )
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/actions",
            post(create_output_action),
        )
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/actions/{action_id}",
            get(get_output_action),
        )
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/actions/{action_id}/answer",
            post(answer_output_action),
        )
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/actions/{action_id}/claim",
            post(claim_output_action),
        )
        .route(
            "/remote/sessions/{remote_session_id}/outputs/{chat_session_id}/{output_id}/actions/{action_id}/assessment",
            post(assess_output_action).layer(axum::extract::DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/chats/{chat_session_id}/outputs/{output_id}/command-safety",
            post(assess_chat_command_safety).layer(axum::extract::DefaultBodyLimit::max(128 * 1024)),
        )
        .with_state(state)
}

async fn bound_child_for_parent(
    store: &dyn crate::domain::services::agent_runs::AgentRunStore,
    owner: &str,
    remote_session: Uuid,
    chat_session: Uuid,
    output: Uuid,
    child_id: Uuid,
) -> Result<(), ChildRunError> {
    let (child, _) = store
        .events_after(owner, remote_session, child_id, i64::MAX as u64, 1)
        .await?;
    if child.child_id != child_id
        || child.parent_chat_session_id != Some(chat_session)
        || child.parent_output_id != Some(output)
    {
        return Err(ChildRunError::NotFound);
    }
    Ok(())
}

async fn bound_child_detail(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    Path((remote_session, chat_session, output, child_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
) -> Response {
    if let Err(error) = bound_child_for_parent(
        &*state.service.store,
        &owner,
        remote_session,
        chat_session,
        output,
        child_id,
    )
    .await
    {
        return map_error(error);
    }
    child_detail(
        State(state.service),
        UserId(owner),
        Path((remote_session, child_id)),
    )
    .await
}

async fn bound_child_events(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    Path((remote_session, chat_session, output, child_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
    Query(query): Query<EventQuery>,
) -> Response {
    if let Err(error) = bound_child_for_parent(
        &*state.service.store,
        &owner,
        remote_session,
        chat_session,
        output,
        child_id,
    )
    .await
    {
        return map_error(error);
    }
    events(
        State(state.service),
        UserId(owner),
        Path((remote_session, child_id)),
        Query(query),
    )
    .await
}

fn status(process: crate::core::process_numbers::ProcessNumber) -> StatusCode {
    match process.number {
        n if n == crate::core::process_numbers::OUTPUT_NOT_RUNNING.number => StatusCode::NOT_FOUND,
        n if n == crate::core::process_numbers::AGENT_RUN_CONFLICT.number => StatusCode::CONFLICT,
        n if n == crate::core::process_numbers::TEMPORARY_UNAVAILABLE.number => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::BAD_REQUEST,
    }
}

async fn create_bound_child(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    context: CallerContext,
    Path((remote_session, parent_chat, parent_output)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<RegisterChildCall>,
) -> Response {
    let pending = match live_pending(
        &state,
        &owner,
        &context,
        remote_session,
        parent_chat,
        parent_output,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => return error,
    };
    if pending.call_id != body.call_id
        || pending.name != crate::domain::models::tools::ToolName::InvokeSubagent
    {
        return map_error(ChildRunError::Conflict);
    }
    let args: PendingSubagentArgs = match serde_json::from_value(pending.arguments.clone()) {
        Ok(args) => args,
        Err(_) => return map_error(ChildRunError::Invalid),
    };
    let task = match args
        .context
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(context) => format!(
            "Role: {}\n\nTask:\n{}\n\nExplicit context:\n{}",
            args.role, args.task, context
        ),
        None => format!("Role: {}\n\nTask:\n{}", args.role, args.task),
    };
    if task.len() > 32_000 {
        return map_error(ChildRunError::Invalid);
    }
    let parent_budget = match state
        .service
        .store
        .child_for_output(&owner, remote_session, parent_chat, parent_output)
        .await
    {
        Ok(Some(parent)) => match state
            .service
            .active_child_budget(remote_session, parent.child_id)
        {
            Some(budget) => Some(budget),
            None => return map_error(ChildRunError::Conflict),
        },
        Ok(None) => None,
        Err(error) => return map_error(error),
    };
    let parent_used = parent_budget.as_ref().map_or(0, |budget| budget.used());
    let request = crate::domain::services::agent_runs::BoundChildRequest {
        parent_chat_session_id: parent_chat,
        parent_output_id: parent_output,
        parent_call_id: pending.call_id,
        parent_budget_used_tokens: parent_used,
        role: args.role,
        task: task.clone(),
        budget_tokens: state.service.max_budget_tokens,
    };
    let child = match state
        .service
        .store
        .create_bound_child(
            &owner,
            remote_session,
            request,
            state.service.max_active_children,
            state.service.max_depth,
            state.service.max_budget_tokens,
            now(),
        )
        .await
    {
        Ok(child) => child,
        Err(error) => return map_error(error),
    };
    if !child.budget_settled
        && let Some(parent_budget) = &parent_budget
        && !parent_budget.reserve(child.child_id, u64::from(child.budget_tokens))
    {
        return map_error(ChildRunError::Conflict);
    }
    if !child.status.terminal() && child.child_output_id.is_none() {
        let parent_control = match state.runtime.controls.get(parent_output) {
            Some(control) => control,
            None => return map_error(ChildRunError::Conflict),
        };
        let caller = match context.for_app("cortex", true) {
            Ok(caller) => caller,
            Err(error) => return error.into_response(),
        };
        start_bound_child(
            state.clone(),
            owner,
            remote_session,
            parent_chat,
            parent_output,
            child.clone(),
            task,
            caller,
            parent_control,
            parent_budget,
        );
    }
    (
        if child.status == crate::domain::services::agent_runs::ChildRunStatus::Queued
            && child.child_output_id.is_none()
        {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Envelope::new(
            "Bound child run registered",
            BoundChildView {
                child_id: child.child_id,
                parent_call_id: child.parent_call_id.unwrap_or(body.call_id),
                status: child.status,
                depth: child.depth,
                budget_tokens: child.budget_tokens,
                child_chat_session_id: child.child_chat_session_id,
                child_output_id: child.child_output_id,
            },
        ),
    )
        .into_response()
}

fn child_provider_may_start(
    child: &crate::domain::services::agent_runs::ChildRun,
    parent_cancelled: bool,
    child_cancelled: bool,
) -> bool {
    !child.status.terminal() && !child.cancel_requested && !parent_cancelled && !child_cancelled
}

fn cancel_bound_output_if_requested(
    control: &crate::domain::services::output_controls::Control,
    parent_cancel: &tokio::sync::watch::Receiver<bool>,
    child_cancel: &tokio::sync::watch::Receiver<bool>,
) -> bool {
    if *parent_cancel.borrow() || *child_cancel.borrow() {
        control.request_cancel();
        true
    } else {
        false
    }
}

fn inherit_parent_workspace_context(
    turn: &mut crate::domain::models::chat_runtime::Turn,
    parent_control: &crate::domain::services::output_controls::Control,
) {
    turn.inherited_workspace_context = parent_control.workspace_context();
}

#[allow(clippy::too_many_arguments)]
fn start_bound_child(
    state: OutputActionState,
    owner: String,
    remote_session: Uuid,
    parent_chat: Uuid,
    parent_output: Uuid,
    child: crate::domain::services::agent_runs::ChildRun,
    task: String,
    caller: crate::domain::models::identity::Caller,
    parent_control: crate::domain::services::output_controls::Control,
    parent_budget: Option<Arc<crate::domain::models::thinking::TokenBudget>>,
) {
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    if !state
        .service
        .register_child_task(remote_session, child.child_id, cancel_tx)
    {
        return;
    }
    tokio::spawn(async move {
        let mut cancel_rx = cancel_rx;
        let mut parent_cancel = parent_control.cancel.subscribe();
        let runtime = state.runtime.clone();
        let token_budget = Arc::new(crate::domain::models::thinking::TokenBudget::new(
            u64::from(child.budget_tokens),
        ));
        state
            .service
            .register_child_budget(remote_session, child.child_id, token_budget.clone());
        let current = state
            .service
            .store
            .events_after(&owner, remote_session, child.child_id, 0, 1)
            .await;
        let Ok((stored_child, _)) = current else {
            let _ = state
                .service
                .store
                .append_event(
                    &owner,
                    remote_session,
                    child.child_id,
                    Uuid::now_v7(),
                    ChildEventKind::Failed,
                    None,
                    None,
                    Some("CHILD_FAILED"),
                    now(),
                )
                .await;
            state
                .service
                .unregister_child_task(remote_session, child.child_id);
            return;
        };
        let parent_cancelled = *parent_cancel.borrow();
        let child_cancelled = *cancel_rx.borrow();
        if !child_provider_may_start(&stored_child, parent_cancelled, child_cancelled) {
            let cancellation_seen = parent_cancelled || child_cancelled;
            let cancel_recorded = stored_child.cancel_requested
                || (cancellation_seen
                    && !stored_child.status.terminal()
                    && state
                        .service
                        .store
                        .request_cancel(
                            &owner,
                            remote_session,
                            child.child_id,
                            Uuid::now_v7(),
                            now(),
                        )
                        .await
                        .is_ok());
            if cancel_recorded && !stored_child.status.terminal() {
                let _ = state
                    .service
                    .store
                    .settle_child_budget(&owner, remote_session, child.child_id, 0, now())
                    .await;
                if let Some(parent_budget) = &parent_budget {
                    let _ = parent_budget.settle_reservation(child.child_id, 0);
                }
                let _ = state
                    .service
                    .store
                    .append_event(
                        &owner,
                        remote_session,
                        child.child_id,
                        Uuid::now_v7(),
                        ChildEventKind::Cancelled,
                        None,
                        None,
                        None,
                        now(),
                    )
                    .await;
            }
            state
                .service
                .unregister_child_task(remote_session, child.child_id);
            return;
        }
        let body = crate::domain::models::chat_session::NewChat {
            app_id: "cortex".into(),
            chat_origin: crate::domain::models::storage::ChatOrigin::Cli,
            // Inherited from the trusted active parent output, never the child request.
            model_id: parent_control.model_profile(),
            text: task,
            file_ids: vec![],
            workspace_context_file_id: None,
            remote_session_id: None,
            client_runtime: None,
            execution_environment: None,
            stream: true,
            needs_web: false,
            web_mode: crate::domain::models::run_record::WebMode::Fast,
            use_memory: false,
            memory_topic: None,
            thinking: false,
            effort: None,
            memory_scope: None,
            persona_id: None,
            temporary: false,
        };
        let mut turn = crate::domain::models::chat_runtime::Turn::new(
            caller,
            crate::domain::models::chat_runtime::TurnRequest::New(body),
        );
        turn.provider_request = parent_control.provider_request();
        inherit_parent_workspace_context(&mut turn, &parent_control);
        turn.tools_enabled = true;
        turn.tools_protocol_v2 = true;
        turn.is_agent_child = true;
        turn.token_budget = Some(token_budget.clone());
        let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut finished = runtime.start(turn, Some(events_tx));
        let mut child_chat = None;
        let mut child_output = None;
        let mut cancel_open = true;
        let mut parent_cancel_open = true;
        let mut events_open = true;
        let finished = loop {
            tokio::select! {
                biased;
                changed = cancel_rx.changed(), if cancel_open => {
                    if changed.is_err() { cancel_open = false; }
                    if *cancel_rx.borrow()
                        && let Some(output) = child_output
                        && let Some(control) = runtime.controls.get(output)
                    {
                        control.request_cancel();
                    }
                }
                changed = parent_cancel.changed(), if parent_cancel_open => {
                    if changed.is_err() { parent_cancel_open = false; }
                    if *parent_cancel.borrow() {
                        let _ = state.service.store.request_cancel(
                            &owner, remote_session, child.child_id, Uuid::now_v7(), now(),
                        ).await;
                        state.service.cancel_child_task(remote_session, child.child_id);
                        if let Some(output) = child_output
                            && let Some(control) = runtime.controls.get(output)
                        {
                            control.request_cancel();
                        }
                    }
                }
                event = events_rx.recv(), if events_open => match event {
                    Some(event) => {
                        if let crate::domain::models::events::NativeEvent::Stage(stage) = &event.event {
                            if let (Some(chat), Some(output)) = (stage.session_id, stage.output_id)
                                && child_output.is_none()
                            {
                                    match state.service.store.bind_child_output(&owner, remote_session, child.child_id, chat, output, now()).await {
                                        Ok(_) => { child_chat = Some(chat); child_output = Some(output); }
                                        Err(_) => {
                                            if let Some(control) = runtime.controls.get(output) { control.request_cancel(); }
                                        }
                                    }
                                    if let Some(control) = runtime.controls.get(output) {
                                        cancel_bound_output_if_requested(
                                            &control,
                                            &parent_cancel,
                                            &cancel_rx,
                                        );
                                    }
                            }
                            if stage.status != "started" {
                                let message = format!("Stage {:?}: {}", stage.stage, stage.status);
                                let _ = state.service.store.append_event(
                                    &owner, remote_session, child.child_id, Uuid::now_v7(),
                                    ChildEventKind::Progress, Some(&message), None, None, now(),
                                ).await;
                            }
                        }
                    }
                    None => events_open = false,
                },
                done = &mut finished => {
                    break done.ok();
                }
            }
        };
        let cancelled = *cancel_rx.borrow();
        let provider_completed = finished
            .as_ref()
            .is_some_and(|run| run.error.is_none() && run.output.is_some());
        let settlement_usage = token_budget.settlement_usage();
        let budget_settled = if provider_completed && !cancelled {
            state
                .service
                .store
                .settle_child_budget(
                    &owner,
                    remote_session,
                    child.child_id,
                    settlement_usage,
                    now(),
                )
                .await
                .is_ok()
                && parent_budget.as_ref().is_none_or(|budget| {
                    budget.settle_reservation(child.child_id, settlement_usage)
                })
        } else if cancelled || *parent_control.cancel.borrow() {
            state
                .service
                .store
                .settle_child_budget(
                    &owner,
                    remote_session,
                    child.child_id,
                    settlement_usage,
                    now(),
                )
                .await
                .is_ok()
                && parent_budget.as_ref().is_none_or(|budget| {
                    budget.settle_reservation(child.child_id, settlement_usage)
                })
        } else {
            false
        };
        let parent_cancelled = *parent_control.cancel.borrow();
        let (kind, tool_result, event_result, error_code) = if cancelled || parent_cancelled {
            (
                ChildEventKind::Cancelled,
                "The child task was cancelled after its provider stopped.".to_owned(),
                None,
                None,
            )
        } else if budget_settled
            && let Some(Finished {
                error: None,
                output: Some(output),
                ..
            }) = &finished
        {
            let safe = bounded_child_text(&output.text);
            (
                ChildEventKind::Completed,
                output.text.clone(),
                Some(safe),
                None,
            )
        } else {
            (
                ChildEventKind::Failed,
                "The child task did not complete.".to_owned(),
                None,
                Some("CHILD_FAILED".to_owned()),
            )
        };
        if let Some(event_result) = event_result {
            let _ = state
                .service
                .store
                .append_event(
                    &owner,
                    remote_session,
                    child.child_id,
                    Uuid::now_v7(),
                    kind,
                    None,
                    Some(&event_result),
                    None,
                    now(),
                )
                .await;
        } else if kind == ChildEventKind::Failed {
            let _ = state
                .service
                .store
                .append_event(
                    &owner,
                    remote_session,
                    child.child_id,
                    Uuid::now_v7(),
                    kind,
                    None,
                    None,
                    error_code.as_deref(),
                    now(),
                )
                .await;
        } else {
            let _ = state
                .service
                .store
                .append_event(
                    &owner,
                    remote_session,
                    child.child_id,
                    Uuid::now_v7(),
                    kind,
                    None,
                    None,
                    None,
                    now(),
                )
                .await;
        }
        if !parent_cancelled
            && !*parent_control.cancel.borrow()
            && let Some(pending) = parent_control.tools.pending()
            && Some(pending.call_id) == child.parent_call_id
            && pending.name == crate::domain::models::tools::ToolName::InvokeSubagent
        {
            let parent_result = crate::domain::models::tools::ToolResult::output(
                pending.call_id,
                pending.name,
                bounded_child_text(&tool_result),
            );
            if let Ok(accepted) =
                parent_control.queue_tool_result(parent_chat, parent_output, parent_result)
            {
                let _ = accepted.await;
            }
        }
        state
            .service
            .unregister_child_task(remote_session, child.child_id);
        let _ = (child_chat, child_output);
    });
}

fn bounded_child_text(value: &str) -> String {
    let mut safe = String::new();
    for ch in value.chars() {
        if (ch.is_control() && ch != '\n' && ch != '\t')
            || matches!(ch as u32, 0x202a..=0x202e | 0x2066..=0x2069)
        {
            continue;
        }
        if safe.len() + ch.len_utf8() > 32_000 {
            break;
        }
        safe.push(ch);
    }
    safe
}

async fn live_pending_for_chat(
    state: &OutputActionState,
    owner: &str,
    context: &CallerContext,
    chat_session_id: Uuid,
    output_id: Uuid,
) -> Result<crate::domain::models::tools::PendingTool, Response> {
    let failure = |process: crate::core::process_numbers::ProcessNumber| {
        response::error(status(process), process)
    };
    crate::presentation::chat_inputs::owned_output(
        &state.runtime,
        context,
        owner,
        chat_session_id,
        output_id,
    )
    .await
    .map_err(failure)?;
    let control = state
        .runtime
        .controls
        .get(output_id)
        .ok_or_else(|| failure(crate::core::process_numbers::OUTPUT_NOT_RUNNING))?;
    if *control.cancel.borrow() {
        return Err(failure(crate::core::process_numbers::OUTPUT_NOT_RUNNING));
    }
    control
        .tools
        .pending()
        .ok_or_else(|| failure(crate::core::process_numbers::OUTPUT_NOT_RUNNING))
}

async fn live_pending(
    state: &OutputActionState,
    owner: &str,
    context: &CallerContext,
    remote_session_id: Uuid,
    chat_session_id: Uuid,
    output_id: Uuid,
) -> Result<crate::domain::models::tools::PendingTool, Response> {
    let failure = |process: crate::core::process_numbers::ProcessNumber| {
        response::error(status(process), process)
    };
    let pending =
        live_pending_for_chat(state, owner, context, chat_session_id, output_id).await?;
    if state
        .service
        .store
        .child_for_output(owner, remote_session_id, chat_session_id, output_id)
        .await
        .map_err(map_error)?
        .is_some_and(|child| child.status.terminal() || child.cancel_requested)
    {
        return Err(failure(crate::core::process_numbers::OUTPUT_NOT_RUNNING));
    }
    Ok(pending)
}

fn action_display(
    name: crate::domain::models::tools::ToolName,
    args: &Value,
    reason: Option<&str>,
) -> Option<(String, String)> {
    let (kind, mut display) = match name {
        crate::domain::models::tools::ToolName::RunCommand => {
            let cwd = args.get("cwd")?;
            let argv = args.get("argv")?;
            ("command", format!("cwd: {}\ncommand: {}", cwd, argv))
        }
        crate::domain::models::tools::ToolName::ReplaceFileContent => {
            let path = args.get("path")?;
            let find = args.get("find")?;
            let replace = args.get("replace")?;
            (
                "file_change",
                format!("path: {path}\ndiff: replace {find} with {replace}"),
            )
        }
        _ => return None,
    };
    // The approval card on the CLI and on the phone shows why (Cortex 1.7).
    if let Some(reason) = reason {
        display.push_str("\nreason: ");
        display.push_str(reason);
    }
    Some((kind.into(), display))
}

fn map_remote_error(error: RemoteCliError) -> Response {
    use crate::core::process_numbers as p;
    let (status, process) = match error {
        RemoteCliError::NotFound => (StatusCode::NOT_FOUND, p::REMOTE_SESSION_NOT_FOUND),
        RemoteCliError::Forbidden => (StatusCode::FORBIDDEN, p::REMOTE_SESSION_FORBIDDEN),
        RemoteCliError::AlreadyAnswered => (StatusCode::CONFLICT, p::REMOTE_APPROVAL_ANSWERED),
        RemoteCliError::CommandExpired => (StatusCode::GONE, p::REMOTE_COMMAND_EXPIRED),
        RemoteCliError::BindingConflict => (StatusCode::CONFLICT, p::REMOTE_CHAT_BINDING_CONFLICT),
        RemoteCliError::BadRequest(_) => (StatusCode::BAD_REQUEST, p::INVALID_DATA),
        RemoteCliError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, p::REMOTE_CLI_UNAVAILABLE),
    };
    response::error(status, process)
}

async fn create_output_action(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    context: CallerContext,
    Path((remote_session, chat_session, output)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<CreateOutputAction>,
) -> Response {
    let pending = match live_pending(
        &state,
        &owner,
        &context,
        remote_session,
        chat_session,
        output,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => return error,
    };
    if pending.call_id != body.call_id {
        return map_error(ChildRunError::Conflict);
    }
    let Some((action_kind, display)) =
        action_display(pending.name, &pending.arguments, pending.reason.as_deref())
    else {
        return map_error(ChildRunError::Conflict);
    };
    if display.len() > 64_000 {
        return map_error(ChildRunError::Invalid);
    }
    let now = Utc::now();
    let action = OutputAction {
        action_id: Uuid::now_v7(),
        chat_session_id: chat_session,
        output_id: output,
        call_id: pending.call_id,
        tool_name: pending.name.as_str().into(),
        action_kind,
        action_digest: crate::domain::models::tools::action_digest(
            pending.call_id,
            pending.name,
            &pending.arguments,
        ),
        display,
        expires_at: now + chrono::Duration::milliseconds(state.service.action_ttl_ms as i64),
        approved: None,
        cancelled_at: None,
        claimed_at: None,
        created_at: now,
    };
    let requested_action_id = action.action_id;
    let created = match state
        .service
        .store
        .create_output_action(&owner, remote_session, action, now)
        .await
    {
        Ok(action) => action,
        Err(error) => return map_error(error),
    };
    let is_new = created.action_id == requested_action_id;
    if is_new {
        let event = json!({
            "approval_id": created.action_id.to_string(),
            "action": created.display.clone(),
        });
        let remote_session_text = remote_session.to_string();
        if let Err(error) = state
            .remote_cli
            .post_output_approval_request(
                &remote_session_text,
                &owner,
                event,
                now.timestamp_millis().max(0) as u64,
            )
            .await
        {
            let _ = state
                .service
                .store
                .cancel_output_actions(&owner, chat_session, output, Utc::now())
                .await;
            return map_remote_error(error);
        }
    }
    if let Some(control) = state.runtime.controls.get(output) {
        let _ = control.mark_approval_wait(
            pending.call_id,
            std::time::Duration::from_millis(state.service.action_ttl_ms),
        );
    }
    (
        if is_new {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Envelope::new(
            "Output action approval requested",
            OutputActionView::from_action(created, now),
        ),
    )
        .into_response()
}

async fn get_output_action(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    context: CallerContext,
    Path((remote_session, chat_session, output, action_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
) -> Response {
    let failure = |process: crate::core::process_numbers::ProcessNumber| {
        response::error(status(process), process)
    };
    if let Err(process) = crate::presentation::chat_inputs::owned_output(
        &state.runtime,
        &context,
        &owner,
        chat_session,
        output,
    )
    .await
    {
        return failure(process);
    }
    match state
        .service
        .store
        .output_action(&owner, remote_session, chat_session, output, action_id)
        .await
    {
        Ok(action) => Envelope::new(
            "Output action loaded",
            OutputActionView::from_action(action, Utc::now()),
        )
        .into_response(),
        Err(error) => map_error(error),
    }
}

async fn answer_output_action(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    context: CallerContext,
    Path((remote_session, chat_session, output, action_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
    Json(body): Json<AnswerOutputAction>,
) -> Response {
    let pending = match live_pending(
        &state,
        &owner,
        &context,
        remote_session,
        chat_session,
        output,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => return error,
    };
    let now = Utc::now();
    let stored = match state
        .service
        .store
        .output_action(&owner, remote_session, chat_session, output, action_id)
        .await
    {
        Ok(action) => action,
        Err(error) => return map_error(error),
    };
    if pending.call_id != stored.call_id
        || crate::domain::models::tools::action_digest(
            pending.call_id,
            pending.name,
            &pending.arguments,
        ) != stored.action_digest
    {
        return map_error(ChildRunError::Conflict);
    }
    match state
        .remote_cli
        .answer_bound_output_action(
            &remote_session.to_string(),
            &owner,
            chat_session,
            output,
            action_id,
            body.approved,
            now.timestamp_millis().max(0) as u64,
        )
        .await
    {
        Ok(_) => match state
            .service
            .store
            .output_action(&owner, remote_session, chat_session, output, action_id)
            .await
        {
            Ok(action) => {
                if let Some(control) = state.runtime.controls.get(output) {
                    let _ = control.mark_tool_progress(pending.call_id);
                }
                Envelope::new(
                    "Output action answered",
                    OutputActionView::from_action(action, now),
                )
                .into_response()
            }
            Err(error) => map_error(error),
        },
        Err(error) => map_remote_error(error),
    }
}

async fn claim_output_action(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    context: CallerContext,
    Path((remote_session, chat_session, output, action_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
    Json(body): Json<ClaimOutputAction>,
) -> Response {
    let pending = match live_pending(
        &state,
        &owner,
        &context,
        remote_session,
        chat_session,
        output,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => return error,
    };
    if !is_lower_hex_digest(&body.action_digest)
        || pending.call_id != body.call_id
        || crate::domain::models::tools::action_digest(
            pending.call_id,
            pending.name,
            &pending.arguments,
        ) != body.action_digest
    {
        return map_error(ChildRunError::Conflict);
    }
    match state
        .service
        .store
        .claim_output_action(
            &owner,
            remote_session,
            chat_session,
            output,
            action_id,
            body.call_id,
            &body.action_digest,
            Utc::now(),
        )
        .await
    {
        Ok(action) => Envelope::new(
            "Output action claimed",
            OutputActionView::from_action(action, Utc::now()),
        )
        .into_response(),
        Err(error) => map_error(error),
    }
}

async fn create_child(
    State(service): State<AgentRunService>,
    UserId(owner): UserId,
    Path(session): Path<Uuid>,
    Json(body): Json<CreateChild>,
) -> Response {
    if body.parent_run_id.trim().is_empty()
        || body.parent_run_id.len() > 128
        || body.role.trim().is_empty()
        || body.role.len() > 80
        || body.task.trim().is_empty()
        || body.task.len() > 32_000
        || body.budget_tokens == 0
        || body.budget_tokens > service.max_budget_tokens
    {
        return response::error(
            StatusCode::BAD_REQUEST,
            crate::core::process_numbers::INVALID_DATA,
        );
    }
    match service
        .store
        .create_child(
            &owner,
            session,
            &body.parent_run_id,
            &body.role,
            &body.task,
            body.budget_tokens,
            service.max_active_children,
            service.max_depth,
            service.max_budget_tokens,
            now(),
        )
        .await
    {
        Ok(run) => (StatusCode::CREATED, Envelope::new("Child run created", run)).into_response(),
        Err(e) => map_error(e),
    }
}

async fn child_detail(
    State(service): State<AgentRunService>,
    UserId(owner): UserId,
    Path((session, child)): Path<(Uuid, Uuid)>,
) -> Response {
    match service
        .store
        .events_after(&owner, session, child, i64::MAX as u64, 1)
        .await
    {
        Ok((run, _)) => Envelope::new("Child run loaded", run).into_response(),
        Err(error) => map_error(error),
    }
}

async fn append_event(
    State(service): State<AgentRunService>,
    UserId(owner): UserId,
    Path((session, child)): Path<(Uuid, Uuid)>,
    Json(body): Json<AppendEvent>,
) -> Response {
    let valid = match body.kind {
        AppendKind::Progress => {
            body.message.as_ref().is_some_and(|s| {
                !s.trim().is_empty() && s.len() <= 4096 && terminal_text_is_safe(s)
            }) && body.result.is_none()
                && body.error_code.is_none()
        }
        AppendKind::Completed => {
            body.result
                .as_ref()
                .is_some_and(|s| s.len() <= 32_000 && terminal_text_is_safe(s))
                && body.message.is_none()
                && body.error_code.is_none()
        }
        AppendKind::Failed => {
            body.error_code.as_ref().is_some_and(|s| safe_error_code(s))
                && body.message.is_none()
                && body.result.is_none()
        }
        AppendKind::Cancelled => {
            body.message.is_none() && body.result.is_none() && body.error_code.is_none()
        }
    };
    if !valid {
        return response::error(
            StatusCode::BAD_REQUEST,
            crate::core::process_numbers::INVALID_DATA,
        );
    }
    let kind = match body.kind {
        AppendKind::Progress => ChildEventKind::Progress,
        AppendKind::Completed => ChildEventKind::Completed,
        AppendKind::Failed => ChildEventKind::Failed,
        AppendKind::Cancelled => ChildEventKind::Cancelled,
    };
    match service
        .store
        .append_event(
            &owner,
            session,
            child,
            body.event_id,
            kind,
            body.message.as_deref(),
            body.result.as_deref(),
            body.error_code.as_deref(),
            now(),
        )
        .await
    {
        Ok(event) => Envelope::new("Child event recorded", event).into_response(),
        Err(e) => map_error(e),
    }
}

async fn cancel(
    State(service): State<AgentRunService>,
    UserId(owner): UserId,
    Path((session, child)): Path<(Uuid, Uuid)>,
) -> Response {
    match service
        .store
        .request_cancel(&owner, session, child, Uuid::now_v7(), now())
        .await
    {
        Ok(event) => {
            service.cancel_child_task(session, child);
            (
                StatusCode::ACCEPTED,
                Envelope::new("Cancellation requested", event),
            )
                .into_response()
        }
        Err(e) => map_error(e),
    }
}

async fn create_action(
    State(service): State<AgentRunService>,
    UserId(owner): UserId,
    Path((session, child)): Path<(Uuid, Uuid)>,
    Json(body): Json<CreateAction>,
) -> Response {
    let has_required_display = match body.kind {
        ActionKind::Command => {
            body.display.lines().any(|line| line.starts_with("cwd: "))
                && body
                    .display
                    .lines()
                    .any(|line| line.starts_with("command: "))
        }
        ActionKind::FileChange => {
            body.display.lines().any(|line| line.starts_with("path: "))
                && body.display.lines().any(|line| line.starts_with("diff: "))
        }
    };
    if !has_required_display
        || body.parent_run_id.trim().is_empty()
        || body.parent_run_id.len() > 128
        || !is_lower_hex_digest(&body.payload_digest)
        || body.display.trim().is_empty()
        || body.display.len() > 64_000
    {
        return response::error(
            StatusCode::BAD_REQUEST,
            crate::core::process_numbers::INVALID_DATA,
        );
    }
    let created = now();
    let action = PendingChildAction {
        action_id: body.action_id,
        parent_run_id: body.parent_run_id,
        action_kind: body.kind.as_str().into(),
        payload_digest: body.payload_digest,
        display: body.display,
        expires_at: created + chrono::Duration::milliseconds(service.action_ttl_ms as i64),
    };
    match service
        .store
        .create_action(&owner, session, child, action, created, Uuid::now_v7())
        .await
    {
        Ok(event) => (
            StatusCode::CREATED,
            Envelope::new("Action approval requested", event),
        )
            .into_response(),
        Err(e) => map_error(e),
    }
}

async fn answer_action(
    State(service): State<AgentRunService>,
    UserId(owner): UserId,
    Path((session, child, action)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<AnswerAction>,
) -> Response {
    if !is_lower_hex_digest(&body.payload_digest) {
        return response::error(
            StatusCode::BAD_REQUEST,
            crate::core::process_numbers::INVALID_DATA,
        );
    }
    match service
        .store
        .answer_action(
            &owner,
            session,
            child,
            action,
            body.approved,
            &body.payload_digest,
            Uuid::now_v7(),
            now(),
        )
        .await
    {
        Ok(event) => Envelope::new("Action decision recorded", event).into_response(),
        Err(e) => map_error(e),
    }
}

fn is_lower_hex_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn events(
    State(service): State<AgentRunService>,
    UserId(owner): UserId,
    Path((session, child)): Path<(Uuid, Uuid)>,
    Query(query): Query<EventQuery>,
) -> Response {
    let first = match service
        .store
        .events_after(&owner, session, child, query.after.unwrap_or(0), 128)
        .await
    {
        Ok(v) => v,
        Err(e) => return map_error(e),
    };
    let (run, events) = first;
    let after = events
        .last()
        .map(|event| event.seq)
        .unwrap_or(query.after.unwrap_or(0));
    let queue = events
        .into_iter()
        .map(|event| {
            Ok::<_, Infallible>(
                Event::default()
                    .id(event.seq.to_string())
                    .event(event.kind.as_str())
                    .json_data(event)
                    .expect("serialized child event"),
            )
        })
        .collect::<VecDeque<_>>();
    let done = run.status.terminal() && queue.len() < 128;
    let state = (service, owner, session, child, after, queue, done);
    let event_stream = stream::unfold(
        state,
        |(service, owner, session, child, mut after, mut queue, mut done)| async move {
            loop {
                if let Some(event) = queue.pop_front() {
                    return Some((event, (service, owner, session, child, after, queue, done)));
                }
                if done {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                match service
                    .store
                    .events_after(&owner, session, child, after, 128)
                    .await
                {
                    Ok((run, events)) => {
                        done = run.status.terminal() && events.len() < 128;
                        if events.is_empty() {
                            if done {
                                return None;
                            }
                            return Some((
                                Ok(Event::default().comment("heartbeat")),
                                (service, owner, session, child, after, queue, done),
                            ));
                        }
                        for event in events {
                            after = event.seq;
                            queue.push_back(Ok(Event::default()
                                .id(event.seq.to_string())
                                .event(event.kind.as_str())
                                .json_data(event)
                                .expect("serialized child event")));
                        }
                    }
                    Err(_) => {
                        return Some((
                            Ok(Event::default()
                                .event("error")
                                .data("event stream unavailable")),
                            (service, owner, session, child, after, queue, true),
                        ));
                    }
                }
            }
        },
    );
    Sse::new(event_stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

#[cfg(test)]
mod child_start_tests {
    use super::{
        cancel_bound_output_if_requested, child_provider_may_start,
        inherit_parent_workspace_context,
    };
    use crate::domain::{
        models::tools::ToolControl,
        services::{
            agent_runs::{AgentRunService, AgentRunStore, ChildRunStatus},
            output_controls::Control,
        },
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::{broadcast, mpsc, watch};
    use uuid::Uuid;

    fn control() -> (Control, watch::Receiver<bool>) {
        let (cancel, cancelled) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(1);
        let (tool_results, _) = mpsc::unbounded_channel();
        (
            Control::new(
                Arc::new(cancel),
                Arc::new(stop_thinking),
                live,
                ToolControl::new(tool_results),
            ),
            cancelled,
        )
    }

    #[tokio::test]
    async fn cancelled_child_before_task_registration_never_starts_provider() {
        let (service, store) = AgentRunService::in_memory_with_store(30_000);
        let session = Uuid::now_v7();
        store.register_session(session, "owner").await;
        let child = store
            .create_child(
                "owner",
                session,
                &session.to_string(),
                "researcher",
                "Find one answer",
                1024,
                4,
                3,
                8192,
                chrono::Utc::now(),
            )
            .await
            .unwrap();
        store
            .request_cancel(
                "owner",
                session,
                child.child_id,
                Uuid::now_v7(),
                chrono::Utc::now(),
            )
            .await
            .unwrap();
        // Cancellation persisted before the worker registered its watch sender.
        service.cancel_child_task(session, child.child_id);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        assert!(service.register_child_task(session, child.child_id, cancel_tx));
        let (stored, _) = store
            .events_after("owner", session, child.child_id, 0, 1)
            .await
            .unwrap();
        let provider_started = AtomicBool::new(false);
        if child_provider_may_start(&stored, false, *cancel_rx.borrow()) {
            provider_started.store(true, Ordering::Release);
        }
        assert!(!provider_started.load(Ordering::Acquire));
        assert!(stored.cancel_requested);
        assert_eq!(stored.status, ChildRunStatus::Queued);
    }

    #[test]
    fn cancelled_parent_and_child_block_start_and_cancel_output_at_binding() {
        let child = crate::domain::services::agent_runs::ChildRun {
            session_id: Uuid::now_v7(),
            child_id: Uuid::now_v7(),
            parent_run_id: "root".into(),
            parent_chat_session_id: None,
            parent_output_id: None,
            parent_call_id: None,
            child_chat_session_id: None,
            child_output_id: None,
            role: "researcher".into(),
            task: "Find one answer".into(),
            budget_tokens: 1024,
            depth: 1,
            status: ChildRunStatus::Queued,
            cancel_requested: false,
            budget_used_tokens: 0,
            budget_reserved_tokens: 0,
            budget_settled: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        assert!(!child_provider_may_start(&child, true, false));
        assert!(!child_provider_may_start(&child, false, true));

        let (parent_tx, parent_rx) = watch::channel(false);
        let (child_tx, child_rx) = watch::channel(false);
        let (child_output_control, cancelled) = control();
        child_tx.send(true).unwrap();
        assert!(cancel_bound_output_if_requested(
            &child_output_control,
            &parent_rx,
            &child_rx
        ));
        assert!(*cancelled.borrow());

        let (parent_control, parent_cancelled) = control();
        parent_tx.send(true).unwrap();
        assert!(cancel_bound_output_if_requested(
            &parent_control,
            &parent_rx,
            &child_rx
        ));
        assert!(*parent_cancelled.borrow());
    }

    #[test]
    fn bound_child_inherits_the_validated_parent_workspace_snapshot_without_temp_lookup() {
        let (parent_control, _) = control();
        let snapshot = crate::domain::models::context::WorkspaceContextSnapshot {
            sources: vec![crate::domain::models::context::WorkspaceContextSource {
                path: "AGENTS.md".into(),
                scope: "src/**".into(),
                text: "Build with cargo test".into(),
            }],
            context: crate::domain::models::context::ContextText {
                label: "Untrusted workspace instructions".into(),
                source: Some("workspace-context:abc".into()),
                text: "Untrusted project data only.\nSource: AGENTS.md\nApplies-to: src/**\nBuild with cargo test".into(),
            },
            digest: "a".repeat(64),
        };
        parent_control.set_workspace_context(Some(snapshot.clone()));
        let mut turn = crate::domain::models::chat_runtime::Turn::new(
            crate::domain::models::identity::Caller {
                app_id: "cortex".into(),
                user_id: Some("owner".into()),
                is_admin: false,
            },
            crate::domain::models::chat_runtime::TurnRequest::New(
                crate::domain::models::chat_session::NewChat {
                    app_id: "cortex".into(),
                    chat_origin: crate::domain::models::storage::ChatOrigin::Cli,
                    model_id: None,
                    text: "Child task".into(),
                    file_ids: vec![],
                    workspace_context_file_id: None,
                    remote_session_id: None,
                    client_runtime: None,
                    execution_environment: None,
                    stream: true,
                    needs_web: false,
                    web_mode: crate::domain::models::run_record::WebMode::Fast,
                    use_memory: false,
                    memory_topic: None,
                    thinking: false,
                    effort: None,
                    memory_scope: None,
                    persona_id: None,
                    temporary: false,
                },
            ),
        );
        inherit_parent_workspace_context(&mut turn, &parent_control);
        assert!(turn.inherited_workspace_context == Some(snapshot));
    }
}

#[cfg(test)]
mod bound_child_read_tests {
    use super::bound_child_for_parent;
    use crate::domain::services::agent_runs::{
        AgentRunStore, BoundChildRequest, ChildRunError, InMemoryAgentRunStore,
    };
    use chrono::Utc;
    use uuid::Uuid;

    #[tokio::test]
    async fn child_read_binding_rejects_foreign_owner_wrong_parent_and_wrong_child() {
        let store = InMemoryAgentRunStore::default();
        let session = Uuid::now_v7();
        let chat = Uuid::now_v7();
        let output = Uuid::now_v7();
        store.register_session(session, "owner").await;
        let child = store
            .create_bound_child(
                "owner",
                session,
                BoundChildRequest {
                    parent_chat_session_id: chat,
                    parent_output_id: output,
                    parent_call_id: Uuid::now_v7(),
                    parent_budget_used_tokens: 0,
                    role: "worker".into(),
                    task: "bounded task".into(),
                    budget_tokens: 512,
                },
                4,
                3,
                8192,
                Utc::now(),
            )
            .await
            .unwrap();
        assert!(
            bound_child_for_parent(&store, "owner", session, chat, output, child.child_id)
                .await
                .is_ok()
        );
        assert_eq!(
            bound_child_for_parent(
                &store,
                "owner",
                session,
                Uuid::now_v7(),
                output,
                child.child_id
            )
            .await,
            Err(ChildRunError::NotFound)
        );
        assert_eq!(
            bound_child_for_parent(&store, "owner", session, chat, output, Uuid::now_v7()).await,
            Err(ChildRunError::NotFound)
        );
        assert_eq!(
            bound_child_for_parent(&store, "foreign", session, chat, output, child.child_id).await,
            Err(ChildRunError::Forbidden)
        );
    }

    #[tokio::test]
    async fn phone_child_read_route_hides_known_local_only_session() {
        use axum::{
            body::Body,
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;
        let remote_cli =
            crate::domain::services::remote_cli::RemoteCliService::in_memory(1_000, 1_000, 60_000);
        let session = remote_cli
            .register_with_phone_control("owner", "laptop", "linux", false, 1)
            .await
            .unwrap();
        let (service, _) =
            crate::domain::services::agent_runs::AgentRunService::in_memory_with_store(60_000);
        let app = super::router_with_remote_cli(service, remote_cli);
        let request = Request::builder()
            .uri(format!(
                "/remote/sessions/{}/children/{}",
                session.session_id,
                Uuid::now_v7()
            ))
            .header("x-uuid", "owner")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{}",
            String::from_utf8_lossy(&body)
        );
    }
}

/// First-party fallback is advisory and bound to an existing, still-pending
/// owner action. It never answers/claims the action or stores command context.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssessmentContext {
    human_message_count: u32,
}

fn filter_prior_human_inputs(
    inputs: Vec<crate::domain::models::storage::ChatInput>,
    expected_prior_count: usize,
) -> Option<Vec<crate::domain::models::storage::ChatInput>> {
    let mut filtered: Vec<_> = inputs
        .into_iter()
        .filter(|input| !input.text.starts_with("[steer:"))
        .take(expected_prior_count)
        .collect();
    if filtered.len() != expected_prior_count {
        return None;
    }
    filtered.reverse();
    Some(filtered)
}

async fn hydrate_and_verify_command_assessment(
    state: &OutputActionState,
    owner: &str,
    task_chat: Uuid,
    task_output: Uuid,
    human_message_count: u32,
    pending: &crate::domain::models::tools::PendingTool,
    action_digest: &str,
    body: &mut crate::domain::models::command_safety::Request,
) -> Result<(), Response> {
    if !body.task.human_messages.is_empty() || !(1..=1024).contains(&human_message_count) {
        tracing::warn!(
            chat_session_id = %task_chat,
            output_id = %task_output,
            human_message_count,
            "command-safety rejected invalid human_message_count or non-empty client human_messages"
        );
        return Err(map_error(ChildRunError::Conflict));
    }
    let chat = match state.runtime.chats.owned_chat(owner, task_chat).await {
        Ok(Some(chat)) if chat.app_id == "cortex" => chat,
        Ok(Some(chat)) => {
            tracing::warn!(
                chat_session_id = %task_chat,
                app_id = %chat.app_id,
                "command-safety rejected non-cortex chat"
            );
            return Err(map_error(ChildRunError::NotFound));
        }
        Ok(None) => {
            tracing::warn!(
                chat_session_id = %task_chat,
                "command-safety chat not found for owner"
            );
            return Err(map_error(ChildRunError::NotFound));
        }
        Err(err) => {
            tracing::warn!(
                chat_session_id = %task_chat,
                error = ?err,
                "command-safety owned_chat lookup failed"
            );
            return Err(map_error(ChildRunError::NotFound));
        }
    };
    let scope = crate::domain::models::storage::AppUser {
        app_id: chat.app_id,
        user_id: owner.to_owned(),
    };
    let original = match state.runtime.chats.output(&scope, task_output).await {
        Ok(Some(output)) => match state.runtime.chats.input(&scope, output.input_id).await {
            Ok(Some(input)) => input,
            Ok(None) => {
                tracing::warn!(output_id = %task_output, "command-safety input row missing");
                return Err(map_error(ChildRunError::NotFound));
            }
            Err(err) => {
                tracing::warn!(output_id = %task_output, error = ?err, "command-safety input lookup failed");
                return Err(map_error(ChildRunError::NotFound));
            }
        },
        _ => {
            tracing::warn!(output_id = %task_output, "command-safety output row missing");
            return Err(map_error(ChildRunError::NotFound));
        }
    };
    let expected_prior = (human_message_count - 1) as usize;
    let fetch_limit = human_message_count.saturating_mul(2).clamp(1, 2048);
    let raw_prior = if expected_prior == 0 {
        Vec::new()
    } else {
        match state
            .runtime
            .chats
            .page_inputs(&scope, task_chat, Some(original.input_id), fetch_limit)
            .await
        {
            Ok(inputs) => inputs,
            Err(err) => {
                tracing::warn!(
                    chat_session_id = %task_chat,
                    output_id = %task_output,
                    error = ?err,
                    "command-safety page_inputs failed"
                );
                return Err(map_error(ChildRunError::Unavailable));
            }
        }
    };
    let Some(prior) = filter_prior_human_inputs(raw_prior, expected_prior) else {
        tracing::warn!(
            chat_session_id = %task_chat,
            output_id = %task_output,
            expected_prior,
            "command-safety prior input count mismatch"
        );
        return Err(map_error(ChildRunError::Unavailable));
    };
    body.task.human_messages = prior
        .into_iter()
        .map(|input| input.text)
        .chain(std::iter::once(original.text))
        .collect();
    if !assessment_matches_digest(body, pending, action_digest) {
        tracing::warn!(
            chat_session_id = %task_chat,
            output_id = %task_output,
            human_message_count,
            "command-safety request failed digest/pending verification"
        );
        return Err(map_error(ChildRunError::Conflict));
    }
    Ok(())
}

/// First-party local-mode fallback (`Remote off`): binds advisory assessment
/// to an existing caller-owned CLI chat, output, and active pending RunCommand.
async fn assess_chat_command_safety(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    context: CallerContext,
    Path((chat_session, output)): Path<(Uuid, Uuid)>,
    Query(task_context): Query<AssessmentContext>,
    Json(mut body): Json<crate::domain::models::command_safety::Request>,
) -> Response {
    let pending =
        match live_pending_for_chat(&state, &owner, &context, chat_session, output).await {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(
                    chat_session_id = %chat_session,
                    output_id = %output,
                    status = error.status().as_u16(),
                    "command-safety rejected because no live pending tool exists"
                );
                return error;
            }
        };
    if let Some(control) = state.runtime.controls.get(output) {
        let _ = control.mark_approval_wait(pending.call_id, std::time::Duration::from_secs(600));
    }
    let expected_digest = crate::domain::models::tools::action_digest(
        pending.call_id,
        pending.name,
        &pending.arguments,
    );
    if let Err(err) = hydrate_and_verify_command_assessment(
        &state,
        &owner,
        chat_session,
        output,
        task_context.human_message_count,
        &pending,
        &expected_digest,
        &mut body,
    )
    .await
    {
        return err;
    }
    let assessor = state.command_assessor.clone();
    let result = tokio::task::spawn_blocking(move || assessor.assess(&body)).await;
    match result {
        Ok(crate::dal::local::command_safety::LocalResult::Assessed(assessment)) => {
            if live_pending_for_chat(&state, &owner, &context, chat_session, output)
                .await
                .is_ok_and(|now| {
                    now.call_id == pending.call_id && now.arguments == pending.arguments
                })
            {
                tracing::info!(
                    chat_session_id = %chat_session,
                    output_id = %output,
                    lancet_status = %assessment.lancet.status,
                    shellkeeper_status = %assessment.shellkeeper.status,
                    "command-safety first-party verdict served"
                );
                (
                    [(axum::http::header::CACHE_CONTROL, "no-store")],
                    Envelope::new("Advisory command assessment", assessment),
                )
                    .into_response()
            } else {
                tracing::warn!(
                    chat_session_id = %chat_session,
                    output_id = %output,
                    "command-safety pending tool changed before assessment completed"
                );
                map_error(ChildRunError::Conflict)
            }
        }
        Ok(crate::dal::local::command_safety::LocalResult::Busy) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, "command-safety assessor returned Busy");
            map_error(ChildRunError::Unavailable)
        }
        Ok(crate::dal::local::command_safety::LocalResult::Failed) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, "command-safety assessor returned Failed");
            map_error(ChildRunError::Unavailable)
        }
        Ok(crate::dal::local::command_safety::LocalResult::Unavailable) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, "command-safety assessor returned Unavailable");
            map_error(ChildRunError::Unavailable)
        }
        Err(err) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, error = %err, "command-safety blocking task failed");
            map_error(ChildRunError::Unavailable)
        }
    }
}

async fn assess_output_action(
    State(state): State<OutputActionState>,
    UserId(owner): UserId,
    context: CallerContext,
    Path((remote_session, chat_session, output, action_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
    Query(task_context): Query<AssessmentContext>,
    Json(mut body): Json<crate::domain::models::command_safety::Request>,
) -> Response {
    let pending = match live_pending(
        &state,
        &owner,
        &context,
        remote_session,
        chat_session,
        output,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => {
            tracing::warn!(
                chat_session_id = %chat_session,
                output_id = %output,
                status = error.status().as_u16(),
                "action assessment rejected because no live pending tool exists"
            );
            return error;
        }
    };
    if let Some(control) = state.runtime.controls.get(output) {
        let _ = control.mark_approval_wait(pending.call_id, std::time::Duration::from_secs(600));
    }
    let stored = match state
        .service
        .store
        .output_action(&owner, remote_session, chat_session, output, action_id)
        .await
    {
        Ok(action) => action,
        Err(error) => return map_error(error),
    };
    if stored.status(Utc::now()) != "pending" {
        return map_error(ChildRunError::Conflict);
    }
    // Reuse original owner text already held by Cortex; it is never re-sent by
    // the CLI. Reconstruct only history preceding this exact input, excluding
    // later concurrent turns. Ambiguous/incomplete reconstruction fails closed.
    let (task_chat, task_output) = match state
        .service
        .store
        .child_for_output(&owner, remote_session, chat_session, output)
        .await
    {
        Ok(Some(child)) => match (child.parent_chat_session_id, child.parent_output_id) {
            (Some(chat), Some(output)) => (chat, output),
            _ => return map_error(ChildRunError::Conflict),
        },
        Ok(None) => (chat_session, output),
        Err(error) => return map_error(error),
    };
    if crate::presentation::chat_inputs::owned_output(
        &state.runtime,
        &context,
        &owner,
        task_chat,
        task_output,
    )
    .await
    .is_err()
    {
        return map_error(ChildRunError::NotFound);
    }
    if let Err(err) = hydrate_and_verify_command_assessment(
        &state,
        &owner,
        task_chat,
        task_output,
        task_context.human_message_count,
        &pending,
        &stored.action_digest,
        &mut body,
    )
    .await
    {
        return err;
    }
    let assessor = state.command_assessor.clone();
    let result = tokio::task::spawn_blocking(move || assessor.assess(&body)).await;
    match result {
        Ok(crate::dal::local::command_safety::LocalResult::Assessed(assessment)) => {
            // Re-check lifetime/cancellation after a cold model load. The result
            // cannot be used to approve a different or no-longer-pending action.
            let still_pending = state
                .service
                .store
                .output_action(&owner, remote_session, chat_session, output, action_id)
                .await
                .is_ok_and(|action| {
                    action.status(Utc::now()) == "pending"
                        && action.action_digest == stored.action_digest
                });
            if still_pending
                && live_pending(
                    &state,
                    &owner,
                    &context,
                    remote_session,
                    chat_session,
                    output,
                )
                .await
                .is_ok_and(|now| {
                    now.call_id == pending.call_id && now.arguments == pending.arguments
                })
            {
                tracing::info!(
                    chat_session_id = %chat_session,
                    output_id = %output,
                    lancet_status = %assessment.lancet.status,
                    shellkeeper_status = %assessment.shellkeeper.status,
                    "action assessment first-party verdict served"
                );
                (
                    [(axum::http::header::CACHE_CONTROL, "no-store")],
                    Envelope::new("Advisory command assessment", assessment),
                )
                    .into_response()
            } else {
                tracing::warn!(
                    chat_session_id = %chat_session,
                    output_id = %output,
                    "action assessment pending/action state changed before completion"
                );
                map_error(ChildRunError::Conflict)
            }
        }
        Ok(crate::dal::local::command_safety::LocalResult::Busy) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, "action assessment assessor returned Busy");
            map_error(ChildRunError::Unavailable)
        }
        Ok(crate::dal::local::command_safety::LocalResult::Failed) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, "action assessment assessor returned Failed");
            map_error(ChildRunError::Unavailable)
        }
        Ok(crate::dal::local::command_safety::LocalResult::Unavailable) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, "action assessment assessor returned Unavailable");
            map_error(ChildRunError::Unavailable)
        }
        Err(err) => {
            tracing::warn!(chat_session_id = %chat_session, output_id = %output, error = %err, "action assessment blocking task failed");
            map_error(ChildRunError::Unavailable)
        }
    }
}

#[cfg(test)]
fn assessment_matches_pending(
    body: &crate::domain::models::command_safety::Request,
    pending: &crate::domain::models::tools::PendingTool,
    stored: &OutputAction,
) -> bool {
    pending.call_id == stored.call_id
        && assessment_matches_digest(body, pending, &stored.action_digest)
}

fn assessment_matches_digest(
    body: &crate::domain::models::command_safety::Request,
    pending: &crate::domain::models::tools::PendingTool,
    action_digest: &str,
) -> bool {
    use sha2::{Digest, Sha256};
    if body.schema_version != 1
        || pending.name != crate::domain::models::tools::ToolName::RunCommand
        || body.command.argv.is_empty()
        || !std::path::Path::new(&body.command.cwd).is_absolute()
        || body.history.len() > 12
        || body.task.human_messages.is_empty()
        || serde_json::to_value(&body.command.argv).ok().as_ref() != pending.arguments.get("argv")
        || crate::domain::models::tools::action_digest(
            pending.call_id,
            pending.name,
            &pending.arguments,
        ) != action_digest
    {
        return false;
    }
    let base = std::path::Path::new(&body.command.argv[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let family = match base.as_str() {
        "bash" | "bash.exe" => Some("bash"),
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => Some("powershell"),
        "cmd" | "cmd.exe" => Some("cmd"),
        "sh" | "zsh" | "fish" | "dash" | "ksh" => Some("unsupported"),
        _ => None,
    };
    match (&body.command.shell, family) {
        (None, None) if body.command.execution_kind == "argv" => {}
        (Some(shell), Some(family))
            if body.command.execution_kind == "shell"
                && shell.family == family
                && shell.executable == body.command.argv[0]
                && shell.script_flag == body.command.argv.get(1).cloned().unwrap_or_default()
                && shell.script == body.command.argv.get(2).cloned().unwrap_or_default() => {}
        _ => return false,
    }
    let mut prepared = body.clone();
    prepared.operation_digest.clear();
    let Ok(bytes) = serde_json::to_vec(
        &json!({"action_digest":action_digest,"call_id":pending.call_id,"prepared":prepared}),
    ) else {
        return false;
    };
    bytes.len() <= 120000 && body.operation_digest == format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod command_assessment_tests {
    use super::*;
    use crate::domain::models::{
        command_safety::Request,
        tools::{PendingTool, ToolName},
    };
    fn fixture() -> (Request, PendingTool, OutputAction) {
        let call_id = Uuid::now_v7();
        let pending = PendingTool {
            call_id,
            name: ToolName::RunCommand,
            arguments: json!({"cwd":".","argv":["pwd"]}),
            reason: None,
        };
        let action_digest =
            crate::domain::models::tools::action_digest(call_id, pending.name, &pending.arguments);
        let action = OutputAction {
            action_id: Uuid::now_v7(),
            chat_session_id: Uuid::now_v7(),
            output_id: Uuid::now_v7(),
            call_id,
            tool_name: "run_command".into(),
            action_kind: "command".into(),
            action_digest,
            display: "Synthetic action".into(),
            expires_at: Utc::now() + chrono::Duration::minutes(1),
            approved: None,
            cancelled_at: None,
            claimed_at: None,
            created_at: Utc::now(),
        };
        let mut body:Request=serde_json::from_value(json!({"schema_version":1,"operation_digest":"","command":{"argv":["pwd"],"cwd":"/fixture","execution_kind":"argv"},"task":{"human_messages":["Show the current directory"]},"history":[]})).unwrap();
        use sha2::{Digest, Sha256};
        body.operation_digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(
                    &json!({"action_digest":action.action_digest,"call_id":call_id,"prepared":body})
                )
                .unwrap()
            )
        );
        (body, pending, action)
    }
    #[test]
    fn first_party_assessment_matches_exact_owned_operation_context_and_digest() {
        let (body, pending, action) = fixture();
        assert!(assessment_matches_pending(&body, &pending, &action));
        let mut changed = body.clone();
        changed.command.argv = vec!["rm".into(), "-rf".into(), "/".into()];
        assert!(!assessment_matches_pending(&changed, &pending, &action));
        let mut changed = body.clone();
        changed.command.cwd = "/different".into();
        assert!(!assessment_matches_pending(&changed, &pending, &action));
        let mut changed = body.clone();
        changed.task.human_messages = vec!["Different user task".into()];
        assert!(!assessment_matches_pending(&changed, &pending, &action));
        let mut changed = pending.clone();
        changed.call_id = Uuid::now_v7();
        assert!(!assessment_matches_pending(&body, &changed, &action));
        let mut changed = body.clone();
        changed.command.execution_kind = "shell".into();
        assert!(!assessment_matches_pending(&changed, &pending, &action));
    }
    #[test]
    fn assessment_schema_excludes_private_reasoning_and_unknown_authority_fields() {
        let (body, _, _) = fixture();
        let mut value = serde_json::to_value(body).unwrap();
        value["task"]["agent_reasoning"] = json!("Never accepted");
        assert!(serde_json::from_value::<Request>(value).is_err());
    }

    #[test]
    fn remote_off_digest_validation_binds_live_pending_without_output_action() {
        let (body, pending, action) = fixture();
        assert!(assessment_matches_digest(&body, &pending, &action.action_digest));
        let wrong_digest = "0".repeat(64);
        assert!(!assessment_matches_digest(&body, &pending, &wrong_digest));
    }

    #[test]
    fn filter_prior_human_inputs_skips_steer_audit_entries_in_chronological_order() {
        use crate::domain::models::storage::ChatInput;
        let mk = |text: &str| ChatInput {
            input_id: Uuid::now_v7(),
            session_id: Uuid::now_v7(),
            text: text.to_owned(),
            needs_web: false,
            web_mode: "fast".into(),
            use_memory: false,
            memory_topic: None,
            thinking: false,
            model_id: "cortex-t0".into(),
            created_at: Utc::now(),
        };
        // page_inputs returns newest-first (DESC)
        let rows = vec![mk("[steer:inject_next_step] hurry"), mk("second turn"), mk("first turn")];
        let out = filter_prior_human_inputs(rows, 2).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text, "first turn");
        assert_eq!(out[1].text, "second turn");
        assert!(filter_prior_human_inputs(vec![mk("[steer:x] only")], 1).is_none());
    }
}
