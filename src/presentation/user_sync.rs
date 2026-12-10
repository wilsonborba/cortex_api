use crate::{
    core::process_numbers::{self, ProcessNumber},
    domain::{
        models::settings::UserChatDefaultsPatch,
        services::user_sync::{UserSyncEvent, UserSyncHub},
    },
    presentation::{
        UserId,
        response::{self, Envelope},
    },
};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{
        Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::get,
};
use futures_util::{Stream, stream};
use serde::Deserialize;
use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsQuery {
    pub after_id: Option<u64>,
}

pub fn router(sync: UserSyncHub) -> Router {
    Router::new()
        .route("/me/settings", get(get_settings).patch(patch_settings))
        .route("/me/events", get(events))
        .with_state(sync)
}

fn failure(process: ProcessNumber) -> Response {
    let status = match process.number {
        n if n == process_numbers::INVALID_DATA.number
            || n == process_numbers::PROVIDER_MODEL.number =>
        {
            StatusCode::BAD_REQUEST
        }
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    response::error(status, process)
}

async fn get_settings(
    UserId(user): UserId,
    State(sync): State<UserSyncHub>,
) -> Result<Envelope<impl serde::Serialize>, Response> {
    sync.get_defaults(&user)
        .await
        .map(|defaults| Envelope::new("Settings loaded", defaults))
        .map_err(failure)
}

async fn patch_settings(
    UserId(user): UserId,
    State(sync): State<UserSyncHub>,
    Json(patch): Json<UserChatDefaultsPatch>,
) -> Result<Envelope<impl serde::Serialize>, Response> {
    sync.patch_defaults(&user, &patch)
        .await
        .map(|defaults| Envelope::new("Settings saved", defaults))
        .map_err(failure)
}

fn to_sse_event(event: UserSyncEvent) -> Event {
    let name = match &event.kind {
        crate::domain::services::user_sync::UserSyncEventKind::ChatDeleted { .. } => "chat_deleted",
        crate::domain::services::user_sync::UserSyncEventKind::SettingsUpdated { .. } => {
            "settings_updated"
        }
    };
    Event::default()
        .id(event.id.to_string())
        .event(name)
        .json_data(Envelope::new("User sync event", event))
        .expect("sync event serializes")
}

struct SyncStreamState {
    user: String,
    last_id: u64,
    buffer: VecDeque<UserSyncEvent>,
    rx: broadcast::Receiver<UserSyncEvent>,
}

async fn events(
    UserId(user): UserId,
    State(sync): State<UserSyncHub>,
    Query(query): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = sync.subscribe();
    let replay: VecDeque<UserSyncEvent> = sync.replay_after(&user, query.after_id).into();
    let state = SyncStreamState {
        user,
        last_id: query.after_id.unwrap_or(0),
        buffer: replay,
        rx,
    };
    let stream = stream::unfold(state, |mut st| async move {
        loop {
            if let Some(item) = st.buffer.pop_front() {
                if item.id > st.last_id {
                    st.last_id = item.id;
                    return Some((Ok(to_sse_event(item)), st));
                }
                continue;
            }
            match st.rx.recv().await {
                Ok(item) if item.user_id == st.user && item.id > st.last_id => {
                    st.last_id = item.id;
                    return Some((Ok(to_sse_event(item)), st));
                }
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}
