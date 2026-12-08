use crate::{
    core::{
        config::Config,
        process_numbers::{self, ProcessNumber},
    },
    dal::local::chats::Chats,
    domain::{
        models::{
            chat_history::{ChatPatch, ListQuery, PageQuery},
            settings::ChatSettingsOverrides,
        },
        services::{
            chat_history::ChatHistory,
            user_sync::{UserSyncEventKind, UserSyncHub},
        },
    },
    presentation::{
        UserId,
        response::{self, Envelope},
    },
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Response,
    routing::get,
};
use uuid::Uuid;

#[derive(Clone)]
struct ChatsState {
    history: ChatHistory,
    sync: Option<UserSyncHub>,
}

pub fn router(repo: Chats, config: Config) -> Router {
    router_with_runs(repo, config, None)
}
pub fn router_with_runs(
    repo: Chats,
    config: Config,
    runs: Option<crate::domain::services::run_evidence::RunEvidence>,
) -> Router {
    router_with_runs_and_sync(repo, config, runs, None)
}
pub fn router_with_runs_and_sync(
    repo: Chats,
    config: Config,
    runs: Option<crate::domain::services::run_evidence::RunEvidence>,
    sync: Option<UserSyncHub>,
) -> Router {
    Router::new()
        .route("/chats", get(list))
        .route("/chats/{session_id}", get(page).patch(patch))
        .route(
            "/chats/{session_id}/settings",
            axum::routing::patch(patch_settings),
        )
        .route("/chats/{session_id}/outputs/{output_id}", get(output))
        .route(
            "/chats/{session_id}/outputs/{output_id}/inspection",
            get(inspection),
        )
        .with_state(ChatsState {
            history: ChatHistory {
                repo,
                hippocampus: crate::dal::remote::hippocampus::Hippocampus::new(&config)
                    .expect("validated Hippocampus configuration"),
                runs,
                config,
            },
            sync,
        })
}
fn failure(process: ProcessNumber) -> Response {
    let status = match process.number {
        n if n == process_numbers::CHAT_NOT_FOUND.number
            || n == process_numbers::OUTPUT_NOT_FOUND.number =>
        {
            StatusCode::NOT_FOUND
        }
        n if n == process_numbers::HISTORY_FAILED.number => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    response::error(status, process)
}
async fn list(
    UserId(user): UserId,
    State(state): State<ChatsState>,
    Query(query): Query<ListQuery>,
) -> Result<Envelope<impl serde::Serialize>, Response> {
    state
        .history
        .list(&user, query)
        .await
        .map(|chats| Envelope::new("Chats loaded", chats))
        .map_err(failure)
}
async fn page(
    UserId(user): UserId,
    State(state): State<ChatsState>,
    Path(session): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Envelope<impl serde::Serialize>, Response> {
    state
        .history
        .page(&user, session, query)
        .await
        .map(|page| Envelope::new("Chat loaded", page))
        .map_err(failure)
}
async fn output(
    UserId(user): UserId,
    State(state): State<ChatsState>,
    Path((session, output)): Path<(Uuid, Uuid)>,
) -> Result<Envelope<impl serde::Serialize>, Response> {
    state
        .history
        .output(&user, session, output)
        .await
        .map(|output| Envelope::new("Output loaded", output))
        .map_err(failure)
}
async fn patch(
    UserId(user): UserId,
    State(state): State<ChatsState>,
    Path(session): Path<Uuid>,
    Json(patch): Json<ChatPatch>,
) -> Result<Envelope<impl serde::Serialize>, Response> {
    state
        .history
        .patch(&user, session, patch)
        .await
        .map(|chat| Envelope::new("Chat changed", chat))
        .map_err(failure)
}

async fn patch_settings(
    UserId(user): UserId,
    State(state): State<ChatsState>,
    Path(session): Path<Uuid>,
    Json(patch): Json<ChatSettingsOverrides>,
) -> Result<Envelope<serde_json::Value>, Response> {
    let overrides = state
        .history
        .patch_settings(&user, session, &patch)
        .await
        .map_err(failure)?;
    if let Some(sync) = &state.sync {
        sync.publish(
            &user,
            UserSyncEventKind::SettingsUpdated {
                scope: "chat".into(),
                session_id: Some(session),
            },
        );
    }
    Ok(Envelope::new(
        "Chat settings saved",
        serde_json::json!({
            "session_id": session,
            "effort_override": overrides.0,
            "memory_scope_override": overrides.1,
            "thinking_override": overrides.2,
            "needs_web_override": overrides.3,
            "web_mode_override": overrides.4,
        }),
    ))
}

async fn inspection(
    UserId(user): UserId,
    State(state): State<ChatsState>,
    Path((session, output)): Path<(Uuid, Uuid)>,
) -> Result<Envelope<impl serde::Serialize>, Response> {
    state
        .history
        .inspection(&user, session, output)
        .await
        .map(|data| Envelope::new("Answer inspection loaded", data))
        .map_err(failure)
}
