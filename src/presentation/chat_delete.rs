use crate::{
    core::process_numbers,
    dal::remote::cache::RedisCache,
    domain::{
        models::cache::CacheKey,
        services::{
            chat_delete::ChatDelete,
            user_sync::{UserSyncEventKind, UserSyncHub},
        },
    },
    presentation::{
        UserId,
        response::{self, Envelope},
    },
};
use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
    routing::delete,
};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone)]
struct DeleteState {
    service: ChatDelete,
    cache: Option<RedisCache>,
    sync: Option<UserSyncHub>,
}

pub fn router(state: ChatDelete) -> Router {
    router_with_sync(state, None, None)
}

pub fn router_with_sync(
    service: ChatDelete,
    cache: Option<RedisCache>,
    sync: Option<UserSyncHub>,
) -> Router {
    Router::new()
        .route("/chats/{session_id}", delete(remove))
        .with_state(DeleteState {
            service,
            cache,
            sync,
        })
}

async fn remove(
    UserId(user): UserId,
    State(state): State<DeleteState>,
    Path(session): Path<Uuid>,
) -> Result<Envelope<Value>, Response> {
    let (tree_ids, _) = state
        .service
        .history
        .repo
        .tree_session_and_remote_ids(session)
        .await
        .unwrap_or_else(|_| (vec![session], vec![]));
    state
        .service
        .delete(&user, session)
        .await
        .map_err(|process| {
            let status = match process.number {
                n if n == process_numbers::CHAT_NOT_FOUND.number => StatusCode::NOT_FOUND,
                n if n == process_numbers::CHAT_DELETE_FAILED.number
                    || n == process_numbers::HISTORY_FAILED.number =>
                {
                    StatusCode::SERVICE_UNAVAILABLE
                }
                _ => StatusCode::BAD_REQUEST,
            };
            response::error(status, process)
        })?;
    if let Some(cache) = &state.cache {
        for id in &tree_ids {
            let sid = id.to_string();
            let _ = cache.remove(&CacheKey::History(sid.clone())).await;
            let _ = cache.remove(&CacheKey::ChatFilesManifest(sid)).await;
        }
    }
    if let Some(sync) = &state.sync {
        for id in &tree_ids {
            sync.publish(&user, UserSyncEventKind::ChatDeleted { session_id: *id });
        }
    }
    Ok(Envelope::new(
        "Chat deleted",
        json!({"session_id": session}),
    ))
}
