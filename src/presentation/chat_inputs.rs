use crate::{
    core::process_numbers::{self, ProcessNumber},
    domain::{
        models::{
            chat_runtime::{Turn, TurnRequest},
            chat_session::{NewChat, NextInput},
        },
        services::chat_runtime::{ChatRuntime, Finished},
    },
    presentation::{
        UserId,
        identity::CallerContext,
        response::{self, Envelope},
    },
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
    routing::{get, post},
};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Arc;
use uuid::Uuid;
pub fn router(runtime: Arc<ChatRuntime>) -> Router {
    Router::new()
        .route("/chats", post(create))
        .route("/chats/{session_id}/inputs", post(next))
        .route(
            "/chats/{session_id}/outputs/{output_id}/work",
            get(super::public_work::get),
        )
        .route(
            "/chats/{session_id}/outputs/{output_id}/events",
            get(events),
        )
        .route(
            "/chats/{session_id}/outputs/{output_id}",
            axum::routing::patch(control),
        )
        .route(
            "/chats/{session_id}/outputs/{output_id}/tool-results",
            post(tool_result),
        )
        .route(
            "/chats/{session_id}/outputs/{output_id}/tool-progress",
            post(tool_progress),
        )
        .with_state(runtime)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatOriginQuery {
    #[serde(default)]
    chat_origin: crate::domain::models::storage::ChatOrigin,
}
fn status(process: ProcessNumber) -> StatusCode {
    let unavailable = [
        process_numbers::SECURITY_UNAVAILABLE,
        process_numbers::HISTORY_FAILED,
        process_numbers::TEMPORARY_UNAVAILABLE,
        process_numbers::MEMORY_LOAD_FAILED,
        process_numbers::HEAVY_LOAD,
        process_numbers::QUEUE_FAULT,
        process_numbers::OLLAMA_FAILED,
        process_numbers::PERSONA_UNAVAILABLE,
    ];
    if process.number == process_numbers::OUTPUT_NOT_RUNNING.number {
        return StatusCode::CONFLICT;
    }
    match process.number {
        n if n == process_numbers::CHAT_NOT_FOUND.number
            || n == process_numbers::FILE_NOT_FOUND.number
            || n == process_numbers::OUTPUT_NOT_FOUND.number
            || n == process_numbers::PERSONA_NOT_FOUND.number =>
        {
            StatusCode::NOT_FOUND
        }
        n if unavailable.iter().any(|p| p.number == n) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    }
}
async fn respond(
    runtime: &Arc<ChatRuntime>,
    turn: Turn,
    stream: bool,
    message: &'static str,
    accepted_tools: Option<&'static str>,
) -> Response {
    if stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(runtime.start(turn, Some(tx)));
        let mut response = super::events::sse(rx).into_response();
        if let Some(protocol) = accepted_tools {
            response.headers_mut().insert(
                "x-cortex-tools-accepted",
                protocol.parse().expect("static header"),
            );
        }
        return response;
    }
    let Ok(Finished { ids, error, output }) = runtime.start(turn, None).await else {
        return response::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            process_numbers::SERVER_ERROR,
        );
    };
    // Rejected in Accept: nothing was saved and no id exists (9.1).
    let (Some(ids), Some(output)) = (ids, output) else {
        let process = error.unwrap_or(process_numbers::SERVER_ERROR);
        return response::error(status(process), process);
    };
    let mut data = json!({
        "session_id": ids.session_id,
        "input_id": ids.input_id,
        "output_id": ids.output_id,
        "status": output.status.name(),
        "text": output.text,
        "thinking_text": output.thinking_text,
        "memory_id": output.memory_id,
        "sources": output.sources,
        "memories": output.memories,
    });
    if let Some(process) = error {
        data["error_number"] = process.number.into();
    }
    let mut response = (StatusCode::CREATED, Envelope::new(message, data)).into_response();
    if let Some(protocol) = accepted_tools {
        response.headers_mut().insert(
            "x-cortex-tools-accepted",
            protocol.parse().expect("static header"),
        );
    }
    response
}

#[derive(Debug, Clone, Copy)]
struct InvalidToolProtocol;

fn requested_tool_protocol(
    headers: &HeaderMap,
) -> Result<Option<&'static str>, InvalidToolProtocol> {
    let Some(value) = headers.get("x-cortex-tools") else {
        return Ok(None);
    };
    match value.to_str().ok() {
        Some("") => Ok(None),
        Some("mapped-v1") => Ok(Some("mapped-v1")),
        Some("mapped-v2") => Ok(Some("mapped-v2")),
        // mapped-v2 plus request_decision (Cortex 1.8).
        Some("mapped-v3") => Ok(Some("mapped-v3")),
        _ => Err(InvalidToolProtocol),
    }
}
fn requested_provider(
    headers: &HeaderMap,
) -> Result<Option<crate::domain::models::provider::ProviderRequest>, ProcessNumber> {
    let names = [
        "x-cortex-provider",
        "x-cortex-provider-model",
        "x-cortex-provider-key",
    ];
    if names.iter().all(|name| !headers.contains_key(*name)) {
        return Ok(None);
    }
    if names
        .iter()
        .any(|name| headers.get_all(*name).iter().count() != 1)
    {
        return Err(process_numbers::INVALID_DATA);
    }
    let value = |name| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .ok_or(process_numbers::INVALID_DATA)
    };
    if value("x-cortex-provider")? != "openrouter" {
        return Err(process_numbers::PROVIDER_MODEL);
    }
    crate::domain::models::provider::ProviderRequest::openrouter(
        value("x-cortex-provider-model")?.to_owned(),
        value("x-cortex-provider-key")?.to_owned(),
    )
    .map(Some)
    .ok_or(process_numbers::INVALID_DATA)
}

async fn create(
    State(runtime): State<Arc<ChatRuntime>>,
    context: CallerContext,
    headers: HeaderMap,
    Json(body): Json<NewChat>,
) -> Result<Response, Response> {
    // A LAN backend may call without x-uuid; it uses only A2A memory (21.3).
    let caller = context
        .for_app(&body.app_id, false)
        .map_err(IntoResponse::into_response)?;
    if body.temporary && body.chat_origin != crate::domain::models::storage::ChatOrigin::Web {
        return Err(response::error(
            StatusCode::BAD_REQUEST,
            process_numbers::INVALID_DATA,
        ));
    }
    let stream = body.stream;
    let accepted_tools = requested_tool_protocol(&headers)
        .map_err(|_| response::error(StatusCode::BAD_REQUEST, process_numbers::INVALID_DATA))?;
    let tools_requested = accepted_tools.is_some();
    if tools_requested && (!stream || caller.user_id.is_none()) {
        return Err(response::error(
            StatusCode::BAD_REQUEST,
            process_numbers::INVALID_DATA,
        ));
    }
    let provider = requested_provider(&headers)
        .map_err(|process| response::error(StatusCode::BAD_REQUEST, process))?;
    if provider.is_some() && caller.user_id.is_none() {
        return Err(response::error(
            StatusCode::UNAUTHORIZED,
            process_numbers::PROVIDER_UNAUTHORIZED,
        ));
    }
    let mut turn = Turn::new(caller, TurnRequest::New(body));
    turn.provider_request = provider;
    turn.tools_enabled = tools_requested;
    turn.tools_protocol_v2 = matches!(accepted_tools, Some("mapped-v2" | "mapped-v3"));
    turn.decision_tool = accepted_tools == Some("mapped-v3");
    let external = turn.provider_request.is_some();
    let mut response = respond(&runtime, turn, stream, "Chat created", accepted_tools).await;
    if external {
        response
            .headers_mut()
            .insert("x-cortex-provider-accepted", "openrouter".parse().unwrap());
    }
    Ok(response)
}
async fn next(
    State(runtime): State<Arc<ChatRuntime>>,
    context: CallerContext,
    headers: HeaderMap,
    Path(session): Path<Uuid>,
    Query(query): Query<ChatOriginQuery>,
    Json(body): Json<NextInput>,
) -> Result<Response, Response> {
    let failure = |process: ProcessNumber| response::error(status(process), process);
    // The app comes from the chat, never from the input body (21.2).
    context.check_peer().map_err(IntoResponse::into_response)?;
    let user = context.user().to_owned();
    let mut body = body;
    let app = match runtime.chats.owned_chat(&user, session).await {
        Ok(Some(chat)) => {
            if chat.chat_origin != query.chat_origin {
                return Err(failure(process_numbers::CHAT_NOT_FOUND));
            }
            let scope = crate::domain::models::storage::AppUser {
                app_id: chat.app_id.clone(),
                user_id: user.clone(),
            };
            body = runtime
                .prepare_continuation(&scope, session, body)
                .await
                .map_err(failure)?;
            chat.app_id
        }
        Ok(None) if query.chat_origin == crate::domain::models::storage::ChatOrigin::Cli => {
            return Err(failure(process_numbers::CHAT_NOT_FOUND));
        }
        // Temporary chats save no inspection data, so they cannot continue.
        Ok(None) if body.continue_from.is_some() => {
            runtime
                .temporary
                .app_of(&user, session)
                .await
                .map_err(failure)?;
            return Err(failure(process_numbers::INVALID_DATA));
        }
        Ok(None) => runtime
            .temporary
            .app_of(&user, session)
            .await
            .map_err(failure)?,
        Err(_) => return Err(failure(process_numbers::HISTORY_FAILED)),
    };
    let caller = context
        .for_app(&app, false)
        .map_err(IntoResponse::into_response)?;
    let stream = body.stream;
    let accepted_tools = requested_tool_protocol(&headers)
        .map_err(|_| response::error(StatusCode::BAD_REQUEST, process_numbers::INVALID_DATA))?;
    let tools_requested = accepted_tools.is_some();
    if tools_requested && (!stream || caller.user_id.is_none()) {
        return Err(response::error(
            StatusCode::BAD_REQUEST,
            process_numbers::INVALID_DATA,
        ));
    }
    let provider = requested_provider(&headers)
        .map_err(|process| response::error(StatusCode::BAD_REQUEST, process))?;
    if provider.is_some() && caller.user_id.is_none() {
        return Err(response::error(
            StatusCode::UNAUTHORIZED,
            process_numbers::PROVIDER_UNAUTHORIZED,
        ));
    }
    let mut turn = Turn::new(caller, TurnRequest::Next(session, body));
    turn.provider_request = provider;
    turn.tools_enabled = tools_requested;
    turn.tools_protocol_v2 = matches!(accepted_tools, Some("mapped-v2" | "mapped-v3"));
    turn.decision_tool = accepted_tools == Some("mapped-v3");
    let external = turn.provider_request.is_some();
    let mut response = respond(&runtime, turn, stream, "Input accepted", accepted_tools).await;
    if external {
        response
            .headers_mut()
            .insert("x-cortex-provider-accepted", "openrouter".parse().unwrap());
    }
    Ok(response)
}

/// x-uuid must own the chat and the output (10.4.5). Returns true for a
/// temporary chat.
pub(crate) async fn owned_output(
    runtime: &ChatRuntime,
    context: &CallerContext,
    user: &str,
    session: Uuid,
    output: Uuid,
) -> Result<bool, ProcessNumber> {
    match runtime.chats.owned_chat(user, session).await {
        Ok(Some(chat)) => {
            let scope = crate::domain::models::storage::AppUser {
                app_id: chat.app_id,
                user_id: user.into(),
            };
            match runtime.chats.output(&scope, output).await {
                Ok(Some(o)) if o.session_id == session => Ok(false),
                Ok(_) => Err(process_numbers::OUTPUT_NOT_FOUND),
                Err(_) => Err(process_numbers::HISTORY_FAILED),
            }
        }
        Ok(None) => {
            let app = runtime.temporary.app_of(user, session).await?;
            let caller = context
                .for_app(&app, true)
                .map_err(|_| process_numbers::CHAT_NOT_FOUND)?;
            let chat = runtime.temporary.get(&caller, session).await?;
            if chat.outputs.iter().any(|o| o.output.output_id == output) {
                Ok(true)
            } else {
                Err(process_numbers::OUTPUT_NOT_FOUND)
            }
        }
        Err(_) => Err(process_numbers::HISTORY_FAILED),
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsQuery {
    after: Option<u64>,
}
fn sse_event(event: &crate::domain::models::replay::StoredEvent) -> Event {
    Event::default()
        .id(event.id.to_string())
        .event(event.name.clone())
        .json_data(&event.body)
        .expect("event data serializes")
}
fn last(event: &crate::domain::models::replay::StoredEvent) -> bool {
    matches!(event.name.as_str(), "done" | "error")
}
/// Saved events after `after` (from event 1 without it), then the new events.
async fn events(
    State(runtime): State<Arc<ChatRuntime>>,
    UserId(user): UserId,
    context: CallerContext,
    Path((session, output)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<EventsQuery>,
) -> Result<Response, Response> {
    let failure = |process: ProcessNumber| response::error(status(process), process);
    let accepted_tools = requested_tool_protocol(&headers)
        .map_err(|_| response::error(StatusCode::BAD_REQUEST, process_numbers::INVALID_DATA))?;
    // Temporary chats have no reconnect (10.4.8).
    if owned_output(&runtime, &context, &user, session, output)
        .await
        .map_err(failure)?
    {
        return Err(failure(process_numbers::EVENTS_UNAVAILABLE));
    }
    // Subscribe before reading the journal, so no event falls between them.
    let live = runtime.controls.get(output).map(|c| c.live.subscribe());
    let mut saved = VecDeque::new();
    let mut after = query.after.unwrap_or(0);
    let high_water = match runtime.journal.high_water(output).await {
        Ok(Some(cursor)) => cursor,
        Ok(None) if live.is_some() => 0,
        Ok(None) => {
            return Err(response::error(
                StatusCode::NOT_FOUND,
                process_numbers::EVENTS_UNAVAILABLE,
            ));
        }
        Err(_) => {
            return Err(response::error(
                StatusCode::SERVICE_UNAVAILABLE,
                process_numbers::EVENTS_UNAVAILABLE,
            ));
        }
    };
    let requested_after = after;
    let replay_after = after.min(high_water);
    after = replay_after;
    loop {
        if after >= high_water {
            break;
        }
        match runtime.journal.after(output, after).await {
            Ok(Some(page)) if !page.is_empty() => {
                let mut reached_boundary = false;
                for event in page {
                    if event.id > high_water {
                        reached_boundary = true;
                        break;
                    }
                    after = event.id;
                    saved.push_back(event);
                }
                if reached_boundary || after >= high_water {
                    break;
                }
            }
            Ok(Some(_)) if after >= high_water => break,
            Ok(Some(_)) => {
                return Err(response::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    process_numbers::EVENTS_UNAVAILABLE,
                ));
            }
            Ok(None) if live.is_some() && after >= high_water => break,
            // Expired after one hour: the answer is in the history (10.4.6).
            Ok(None) => {
                return Err(response::error(
                    StatusCode::NOT_FOUND,
                    process_numbers::EVENTS_UNAVAILABLE,
                ));
            }
            Err(_) => {
                return Err(response::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    process_numbers::EVENTS_UNAVAILABLE,
                ));
            }
        }
    }
    let ended = saved.iter().any(last);
    let live = if ended { None } else { live };
    let boundary = Event::default().event("replay_boundary").json_data(serde_json::json!({
        "message": "Replay boundary",
        "data": { "protocol_version": 1, "session_id": session, "output_id": output, "replay_through": high_water }
    })).expect("boundary serializes");
    let live_after = requested_after.max(high_water);
    let body = stream::unfold(
        (Some(boundary), saved, live, live_after, false),
        |(mut boundary, mut saved, mut live, after, done)| async move {
            if done {
                return None;
            }
            if let Some(event) = boundary.take() {
                return Some((
                    Ok::<_, std::convert::Infallible>(event),
                    (boundary, saved, live, after, done),
                ));
            }
            if let Some(event) = saved.pop_front() {
                let done = last(&event);
                return Some((
                    Ok::<_, std::convert::Infallible>(sse_event(&event)),
                    (boundary, saved, live, after, done),
                ));
            }
            loop {
                match live.as_mut()?.recv().await {
                    Ok(event) if event.id > after => {
                        let done = last(&event);
                        let id = event.id;
                        return Some((Ok(sse_event(&event)), (boundary, saved, live, id, done)));
                    }
                    Ok(_) => continue,
                    // A slow reader lost live events; it can reconnect with `after`.
                    Err(_) => return None,
                }
            }
        },
    );
    let mut response = Sse::new(body).into_response();
    if let Some(protocol) = accepted_tools {
        response.headers_mut().insert(
            "x-cortex-tools-accepted",
            protocol.parse().expect("static header"),
        );
    }
    Ok(response)
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputPatch {
    status: Option<String>,
    thinking: Option<bool>,
    execution: Option<crate::domain::models::events::ExecutionState>,
    steer: Option<crate::domain::models::events::SteerCommand>,
}
/// `{"status": "cancelled"}` stops the output (10.5). `{"thinking": false}`
/// ends thinking and goes to the final answer (11). `execution` (`paused` |
/// `running`) and `steer` control mid-execution tool boundaries.
async fn control(
    State(runtime): State<Arc<ChatRuntime>>,
    UserId(user): UserId,
    context: CallerContext,
    Path((session, output)): Path<(Uuid, Uuid)>,
    Json(patch): Json<OutputPatch>,
) -> Result<Envelope<serde_json::Value>, Response> {
    let failure = |process: ProcessNumber| response::error(status(process), process);
    enum Action {
        Cancel,
        StopThinking,
        ExecutionOrSteer {
            execution: Option<crate::domain::models::events::ExecutionState>,
            steer: Option<crate::domain::models::events::SteerCommand>,
        },
    }
    let action = match (
        patch.status.as_deref(),
        patch.thinking,
        patch.execution,
        patch.steer,
    ) {
        (Some("cancelled"), None, None, None) => Action::Cancel,
        (None, Some(false), None, None) => Action::StopThinking,
        (None, None, execution, steer) if execution.is_some() || steer.is_some() => {
            Action::ExecutionOrSteer { execution, steer }
        }
        _ => return Err(failure(process_numbers::INVALID_DATA)),
    };
    let temporary = owned_output(&runtime, &context, &user, session, output)
        .await
        .map_err(failure)?;
    let control = runtime
        .controls
        .get(output)
        .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_RUNNING))?;
    let mut data = json!({"session_id": session, "output_id": output});
    match action {
        Action::Cancel => {
            control.request_cancel();
            runtime
                .agent_runs
                .store
                .cancel_output_actions(&user, session, output, chrono::Utc::now())
                .await
                .map_err(|_| failure(process_numbers::REMOTE_CLI_UNAVAILABLE))?;
            Ok(Envelope::new("Output cancel sent", data))
        }
        Action::StopThinking => {
            let _ = control.stop_thinking.send(true);
            Ok(Envelope::new("Thinking stop sent", data))
        }
        Action::ExecutionOrSteer { execution, steer } => {
            if let Some(cmd) = &steer {
                if !control.push_steer(cmd.clone()) {
                    return Err(failure(process_numbers::INVALID_DATA));
                }
                if !temporary
                    && let Ok(Some(chat)) = runtime.chats.owned_chat(&user, session).await
                {
                    let scope = crate::domain::models::storage::AppUser {
                        app_id: chat.app_id.clone(),
                        user_id: user.clone(),
                    };
                    let mode_str = match cmd.mode {
                        crate::domain::models::events::SteerMode::InjectNextStep => {
                            "inject_next_step"
                        }
                        crate::domain::models::events::SteerMode::ReplanAbortPending => {
                            "replan_abort_pending"
                        }
                    };
                    let audit_text = format!("[steer:{mode_str}] {}", cmd.text.trim());
                    let _ = runtime
                        .chats
                        .record_steer_input(&scope, session, &chat.model_id, &audit_text)
                        .await;
                }
                if matches!(
                    cmd.mode,
                    crate::domain::models::events::SteerMode::ReplanAbortPending
                ) {
                    let _ = runtime
                        .agent_runs
                        .store
                        .cancel_output_actions(&user, session, output, chrono::Utc::now())
                        .await;
                }
                data["steer_accepted"] = json!(true);
            }
            if let Some(state) = execution {
                control.set_execution_state(state);
                control.emit_execution_state_commentary(state);
                data["execution"] = json!(state);
            }
            Ok(Envelope::new("Output execution control updated", data))
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolResultBody {
    call_id: Uuid,
    name: crate::domain::models::tools::ToolName,
    result: ToolResultValue,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum ToolResultValue {
    Output(ToolOutputValue),
    ContextRequired(ToolContextRequiredValue),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolOutputValue {
    output: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolContextRequiredValue {
    context_required: ContextRequiredValue,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextRequiredValue {
    workspace_context_file_id: Uuid,
    action_digest: String,
}

async fn tool_result(
    State(runtime): State<Arc<ChatRuntime>>,
    UserId(user): UserId,
    context: CallerContext,
    Path((session, output)): Path<(Uuid, Uuid)>,
    Json(body): Json<ToolResultBody>,
) -> Result<Response, Response> {
    let failure = |process: ProcessNumber| response::error(status(process), process);
    let temporary = owned_output(&runtime, &context, &user, session, output)
        .await
        .map_err(failure)?;
    let control = runtime
        .controls
        .get(output)
        .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_RUNNING))?;
    let pending = control
        .tools
        .pending()
        .filter(|pending| pending.call_id == body.call_id && pending.name == body.name)
        .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_RUNNING))?;
    let (result, accepted_data) = match body.result {
        ToolResultValue::Output(value) => {
            if value.output.len() > crate::domain::models::tools::MAX_RESULT_BYTES {
                return Err(failure(process_numbers::INVALID_DATA));
            }
            if !temporary {
                let chat = runtime
                    .chats
                    .owned_chat(&user, session)
                    .await
                    .map_err(|_| failure(process_numbers::HISTORY_FAILED))?
                    .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_FOUND))?;
                if let Some(store) = runtime.public_work_store() {
                    let provider = control.provider_request();
                    let request = crate::domain::models::tools::ToolRequest {
                        call_id: pending.call_id,
                        name: pending.name,
                        arguments: pending.arguments.clone(),
                        reason: None,
                    };
                    let payload = crate::domain::models::public_work::PublicWorkPayload::observed(
                        &request,
                        &value.output,
                        provider.as_ref().map(|provider| provider.key()),
                    );
                    store
                        .append(
                            &crate::domain::models::storage::AppUser {
                                app_id: chat.app_id,
                                user_id: user.clone(),
                            },
                            session,
                            output,
                            body.call_id,
                            "observed",
                            body.name.as_str(),
                            &payload,
                        )
                        .await
                        .map_err(|_| failure(process_numbers::EVENT_JOURNAL_UNAVAILABLE))?;
                }
            }
            (
                crate::domain::models::tools::ToolResult::output(
                    body.call_id,
                    body.name,
                    value.output,
                ),
                json!({"session_id": session, "output_id": output, "call_id": body.call_id}),
            )
        }
        ToolResultValue::ContextRequired(value) => {
            let request = value.context_required;
            let digest = &request.action_digest;
            if !control.tools_protocol_v2()
                || digest.len() != 64
                || !digest
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            {
                return Err(failure(process_numbers::INVALID_DATA));
            }
            let expected = crate::domain::models::tools::action_digest(
                body.call_id,
                body.name,
                &pending.arguments,
            );
            if digest != &expected {
                return Err(failure(process_numbers::OUTPUT_NOT_RUNNING));
            }
            let app = if temporary {
                runtime
                    .temporary
                    .app_of(&user, session)
                    .await
                    .map_err(failure)?
            } else {
                runtime
                    .chats
                    .owned_chat(&user, session)
                    .await
                    .map_err(|_| failure(process_numbers::HISTORY_FAILED))?
                    .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_FOUND))?
                    .app_id
            };
            let caller = context
                .for_app(&app, true)
                .map_err(IntoResponse::into_response)?;
            let (snapshot, context_digest) =
                crate::domain::services::chat_runtime::load_workspace_context_file(
                    &runtime,
                    &caller,
                    request.workspace_context_file_id,
                )
                .await
                .map_err(failure)?;
            (
                crate::domain::models::tools::ToolResult::context_required(
                    body.call_id,
                    body.name,
                    snapshot,
                    expected.clone(),
                    context_digest.clone(),
                ),
                json!({"protocol_version":1,"session_id":session,"output_id":output,"call_id":body.call_id,"name":body.name.as_str(),"disposition":"context_required","action_digest":expected,"context_digest":context_digest}),
            )
        }
    };
    let accepted = match control.queue_tool_result(session, output, result) {
        Ok(accepted) => accepted,
        Err(crate::domain::services::output_controls::ToolQueueError::Unavailable) => {
            return Err(response::error(
                StatusCode::SERVICE_UNAVAILABLE,
                process_numbers::REMOTE_CLI_UNAVAILABLE,
            ));
        }
        Err(_) => return Err(failure(process_numbers::OUTPUT_NOT_RUNNING)),
    };
    if !accepted.await.unwrap_or(false) {
        return Err(response::error(
            StatusCode::SERVICE_UNAVAILABLE,
            process_numbers::EVENT_JOURNAL_UNAVAILABLE,
        ));
    }
    Ok((
        StatusCode::ACCEPTED,
        Envelope::new("Tool result accepted", accepted_data),
    )
        .into_response())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolProgressBody {
    call_id: Uuid,
    name: crate::domain::models::tools::ToolName,
}

async fn tool_progress(
    State(runtime): State<Arc<ChatRuntime>>,
    UserId(user): UserId,
    context: CallerContext,
    Path((session, output)): Path<(Uuid, Uuid)>,
    Json(body): Json<ToolProgressBody>,
) -> Result<Response, Response> {
    let failure = |process: ProcessNumber| response::error(status(process), process);
    owned_output(&runtime, &context, &user, session, output)
        .await
        .map_err(failure)?;
    let control = runtime
        .controls
        .get(output)
        .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_RUNNING))?;
    if !control.tools_protocol_v2() {
        return Err(failure(process_numbers::OUTPUT_NOT_RUNNING));
    }
    let pending = control
        .tools
        .pending()
        .filter(|pending| pending.call_id == body.call_id && pending.name == body.name)
        .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_RUNNING))?;
    // A question to the user has no output action: it waits for an answer,
    // and the turn deadline still applies (Cortex 1.8).
    let (state, remaining_ms) =
        if let Some(waiting_state) = nonexecuting_approval_state(pending.name) {
            let remaining_ms = control.remaining_ms(runtime.config.worker_timeout);
            if remaining_ms == 0 {
                return Err(failure(process_numbers::TOOL_TURN_TIMEOUT));
            }
            (waiting_state, remaining_ms)
        } else {
            action_progress(&runtime, &control, &user, session, output, &body, &pending)
                .await
                .map_err(failure)?
        };
    if matches!(
        state,
        "awaiting_approval" | "awaiting_decision" | "awaiting_delegation"
    ) {
        let hold = std::time::Duration::from_millis(remaining_ms.min(600_000));
        let _ = control.mark_approval_wait(body.call_id, hold);
    }
    if !control.mark_tool_progress(body.call_id) {
        return Err(failure(process_numbers::OUTPUT_NOT_RUNNING));
    }
    Ok((
        StatusCode::OK,
        Envelope::new(
            "Tool progress accepted",
            json!({
                "protocol_version": 1,
                "session_id": session,
                "output_id": output,
                "call_id": body.call_id,
                "name": body.name.as_str(),
                "state": state,
                "remaining_ms": remaining_ms,
            }),
        ),
    )
        .into_response())
}

/// Questions and unstarted delegation approvals have no OS action claim. Their
/// exact pending call and owner are checked above; only the accepted turn lease
/// is refreshed, and no child/model/tool is dispatched by this heartbeat.
fn nonexecuting_approval_state(
    name: crate::domain::models::tools::ToolName,
) -> Option<&'static str> {
    use crate::domain::models::tools::ToolName;
    match name {
        ToolName::RequestDecision => Some("awaiting_decision"),
        ToolName::InvokeSubagent => Some("awaiting_delegation"),
        _ => None,
    }
}

/// The approval state of an action call and the time it may still wait.
async fn action_progress(
    runtime: &ChatRuntime,
    control: &crate::domain::services::output_controls::Control,
    user: &str,
    session: Uuid,
    output: Uuid,
    body: &ToolProgressBody,
    pending: &crate::domain::models::tools::PendingTool,
) -> Result<(&'static str, u64), ProcessNumber> {
    let action = runtime
        .agent_runs
        .store
        .output_action_for_call(user, session, output, body.call_id)
        .await
        .map_err(|_| process_numbers::OUTPUT_NOT_RUNNING)?;
    if action.tool_name != body.name.as_str()
        || action.chat_session_id != session
        || action.output_id != output
        || action.call_id != body.call_id
        || action.action_digest
            != crate::domain::models::tools::action_digest(
                body.call_id,
                body.name,
                &pending.arguments,
            )
    {
        return Err(process_numbers::OUTPUT_NOT_RUNNING);
    }
    let now = chrono::Utc::now();
    let state = match action.status(now) {
        "pending" => "awaiting_approval",
        "approved" | "claimed" => "running",
        _ => return Err(process_numbers::OUTPUT_NOT_RUNNING),
    };
    let mut remaining_ms = control.remaining_ms(runtime.config.worker_timeout);
    if remaining_ms == 0 {
        return Err(process_numbers::TOOL_TURN_TIMEOUT);
    }
    if state == "awaiting_approval" {
        let approval_ms = (action.expires_at - now)
            .to_std()
            .unwrap_or_default()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        remaining_ms = remaining_ms.min(approval_ms);
        if remaining_ms == 0 {
            return Err(process_numbers::OUTPUT_NOT_RUNNING);
        }
    }
    Ok((state, remaining_ms))
}

#[cfg(test)]
mod tool_protocol_tests {
    use super::*;

    #[test]
    fn provider_headers_require_one_explicit_complete_selection() {
        let mut headers = HeaderMap::new();
        assert!(requested_provider(&headers).unwrap().is_none());
        headers.insert("x-cortex-provider", "openrouter".parse().unwrap());
        assert!(requested_provider(&headers).is_err());
        headers.insert("x-cortex-provider-model", "fixture/model".parse().unwrap());
        headers.insert(
            "x-cortex-provider-key",
            "synthetic-provider-key".parse().unwrap(),
        );
        let request = requested_provider(&headers).unwrap().unwrap();
        assert_eq!(request.model, "fixture/model");
        assert_eq!(request.key(), "synthetic-provider-key");
        headers.append("x-cortex-provider-key", "another-key".parse().unwrap());
        assert!(requested_provider(&headers).is_err());
        headers.remove("x-cortex-provider-key");
        headers.insert(
            "x-cortex-provider-key",
            "synthetic-provider-key".parse().unwrap(),
        );
        headers.insert("x-cortex-provider", "unknown-provider".parse().unwrap());
        assert!(requested_provider(&headers).is_err());
    }

    #[test]
    fn mapped_protocol_is_explicit_and_unknown_values_are_rejected() {
        let headers = HeaderMap::new();
        assert_eq!(requested_tool_protocol(&headers).unwrap(), None);
        let mut headers = HeaderMap::new();
        headers.insert("x-cortex-tools", "".parse().unwrap());
        assert_eq!(requested_tool_protocol(&headers).unwrap(), None);
        headers.insert("x-cortex-tools", "mapped-v1".parse().unwrap());
        assert_eq!(
            requested_tool_protocol(&headers).unwrap(),
            Some("mapped-v1")
        );
        headers.insert("x-cortex-tools", "mapped-v2".parse().unwrap());
        assert_eq!(
            requested_tool_protocol(&headers).unwrap(),
            Some("mapped-v2")
        );
        // mapped-v3 adds request_decision (Cortex 1.8).
        headers.insert("x-cortex-tools", "mapped-v3".parse().unwrap());
        assert_eq!(
            requested_tool_protocol(&headers).unwrap(),
            Some("mapped-v3")
        );
        headers.insert("x-cortex-tools", "mapped-v4".parse().unwrap());
        assert!(requested_tool_protocol(&headers).is_err());
    }

    #[test]
    fn tool_result_accepts_only_one_strict_result_variant() {
        let call_id = Uuid::now_v7();
        let legacy =
            serde_json::json!({"call_id":call_id,"name":"view_file","result":{"output":"ok"}});
        assert!(serde_json::from_value::<ToolResultBody>(legacy).is_ok());
        let context_required = serde_json::json!({"call_id":call_id,"name":"view_file","result":{"context_required":{
            "workspace_context_file_id":Uuid::now_v7(),"action_digest":"a".repeat(64)
        }}});
        assert!(matches!(
            serde_json::from_value::<ToolResultBody>(context_required),
            Ok(ToolResultBody {
                result: ToolResultValue::ContextRequired(_),
                ..
            })
        ));
        let both = serde_json::json!({"call_id":call_id,"name":"view_file","result":{
            "output":"must not be ambiguous","context_required":{
                "workspace_context_file_id":Uuid::now_v7(),"action_digest":"a".repeat(64)
            }
        }});
        assert!(serde_json::from_value::<ToolResultBody>(both).is_err());
    }
}
