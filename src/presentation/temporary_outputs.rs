//! Accepted temporary result recovery and cleanup. These routes depend only on
//! the existing scoped cache and live controls, never durable chat/memory stores.
use crate::{
    core::process_numbers::{self, ProcessNumber},
    domain::{
        models::events::Source,
        services::{output_controls::OutputControls, temporary::TemporaryChats},
    },
    presentation::{
        identity::CallerContext,
        response::{self, Envelope},
    },
};
use axum::{
    Router,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Clone)]
struct TemporaryState {
    chats: TemporaryChats,
    controls: OutputControls,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeQuery {
    app_id: String,
}
#[derive(Serialize)]
struct TemporaryResult {
    temporary: bool,
    app_id: String,
    session_id: Uuid,
    output_id: Uuid,
    model_id: String,
    status: String,
    text: String,
    created_at: chrono::DateTime<chrono::Utc>,
    finished_at: Option<chrono::DateTime<chrono::Utc>>,
    sources: Vec<Source>,
}
pub fn router(chats: TemporaryChats, controls: OutputControls) -> Router {
    Router::new()
        .route(
            "/temporary/chats/{session_id}/outputs/{output_id}",
            get(read),
        )
        .route("/temporary/chats/{session_id}", delete(remove_chat))
        .route("/temporary/files/{file_id}", delete(remove_file))
        .with_state(TemporaryState { chats, controls })
        .layer(middleware::from_fn(no_store))
}
async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
fn failure(process: ProcessNumber) -> Response {
    let status = if [
        process_numbers::CHAT_NOT_FOUND.number,
        process_numbers::OUTPUT_NOT_FOUND.number,
        process_numbers::FILE_NOT_FOUND.number,
    ]
    .contains(&process.number)
    {
        StatusCode::NOT_FOUND
    } else if process.number == process_numbers::TEMPORARY_UNAVAILABLE.number {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_REQUEST
    };
    response::error(status, process)
}
async fn read(
    State(state): State<TemporaryState>,
    context: CallerContext,
    Path((session, output)): Path<(Uuid, Uuid)>,
    Query(query): Query<ScopeQuery>,
) -> Result<impl IntoResponse, Response> {
    let caller = context
        .for_app(&query.app_id, true)
        .map_err(IntoResponse::into_response)?;
    let chat = state.chats.get(&caller, session).await.map_err(failure)?;
    let record = chat
        .outputs
        .into_iter()
        .find(|record| record.output.output_id == output && record.output.session_id == session)
        .ok_or_else(|| failure(process_numbers::OUTPUT_NOT_FOUND))?;
    Ok(Envelope::new(
        "Temporary output loaded",
        TemporaryResult {
            temporary: true,
            app_id: caller.app_id,
            session_id: session,
            output_id: output,
            model_id: chat.model_id,
            status: record.output.status,
            text: record.output.text,
            created_at: record.output.created_at,
            finished_at: record.output.finished_at,
            sources: record.sources,
        },
    ))
}
async fn remove_chat(
    State(state): State<TemporaryState>,
    context: CallerContext,
    Path(session): Path<Uuid>,
    Query(query): Query<ScopeQuery>,
) -> Result<impl IntoResponse, Response> {
    let caller = context
        .for_app(&query.app_id, true)
        .map_err(IntoResponse::into_response)?;
    let pending = state
        .chats
        .delete_chat(&caller, session)
        .await
        .map_err(failure)?;
    for output in pending {
        if let Some(control) = state.controls.get(output) {
            control.request_cancel();
        }
    }
    Ok(Envelope::new(
        "Temporary chat removed",
        serde_json::json!({"temporary":true,"app_id":caller.app_id,"session_id":session}),
    ))
}
async fn remove_file(
    State(state): State<TemporaryState>,
    context: CallerContext,
    Path(file): Path<Uuid>,
    Query(query): Query<ScopeQuery>,
) -> Result<impl IntoResponse, Response> {
    let caller = context
        .for_app(&query.app_id, true)
        .map_err(IntoResponse::into_response)?;
    state
        .chats
        .delete_file(&caller, file)
        .await
        .map_err(failure)?;
    Ok(Envelope::new(
        "Temporary file removed",
        serde_json::json!({"temporary":true,"app_id":caller.app_id,"file_id":file}),
    ))
}
