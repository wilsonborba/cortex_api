//! Finite, view-only replay of permanent public work. It never reconnects an
//! executor, submits a prompt, renews an ephemeral TTL or dispatches an action.
use crate::{
    core::process_numbers,
    domain::{
        models::storage::{AppUser, StorageError},
        services::chat_runtime::ChatRuntime,
    },
    presentation::{UserId, identity::CallerContext, response},
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
};
use serde::Deserialize;
use std::{convert::Infallible, sync::Arc};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkQuery {
    app_id: String,
    after: Option<i64>,
    after_actions: Option<i64>,
    limit: Option<usize>,
}

pub async fn get(
    State(runtime): State<Arc<ChatRuntime>>,
    UserId(user): UserId,
    context: CallerContext,
    Path((session, output)): Path<(Uuid, Uuid)>,
    Query(query): Query<WorkQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    if query.after.is_some_and(|v| v < 0)
        || query.after_actions.is_some_and(|v| v < 0)
        || query.limit.is_some_and(|v| v == 0 || v > 32)
    {
        return Err(response::error(
            StatusCode::BAD_REQUEST,
            process_numbers::INVALID_DATA,
        ));
    }
    let caller = context
        .for_app(&query.app_id, true)
        .map_err(|_| response::error(StatusCode::NOT_FOUND, process_numbers::OUTPUT_NOT_FOUND))?;
    if caller.user_id.as_deref() != Some(user.as_str()) {
        return Err(response::error(
            StatusCode::NOT_FOUND,
            process_numbers::OUTPUT_NOT_FOUND,
        ));
    }
    let scope = AppUser {
        app_id: query.app_id,
        user_id: user,
    };
    // SQL output identity is the permanent-history boundary. Temporary outputs
    // deliberately do not fall through to their cache-backed read endpoint.
    if runtime
        .chats
        .output(&scope, output)
        .await
        .map_err(|_| {
            response::error(
                StatusCode::SERVICE_UNAVAILABLE,
                process_numbers::HISTORY_FAILED,
            )
        })?
        .is_none_or(|row| row.session_id != session)
    {
        return Err(response::error(
            StatusCode::NOT_FOUND,
            process_numbers::OUTPUT_NOT_FOUND,
        ));
    }
    let store = runtime.public_work_store().ok_or_else(|| {
        response::error(
            StatusCode::SERVICE_UNAVAILABLE,
            process_numbers::HISTORY_FAILED,
        )
    })?;
    let page = store
        .page(
            &scope,
            session,
            output,
            query.after.unwrap_or(0),
            query.after_actions.unwrap_or(0),
            query.limit.unwrap_or(16),
        )
        .await
        .map_err(|error| match error {
            StorageError::NotFound => {
                response::error(StatusCode::NOT_FOUND, process_numbers::OUTPUT_NOT_FOUND)
            }
            _ => response::error(
                StatusCode::SERVICE_UNAVAILABLE,
                process_numbers::HISTORY_FAILED,
            ),
        })?;
    let wants_sse = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|part| part.trim() == "text/event-stream"));
    replay_response(page, wants_sse)
}

fn replay_response(
    page: crate::dal::local::public_work::WorkPage,
    wants_sse: bool,
) -> Result<Response, Response> {
    let mut result = if wants_sse {
        let event = Event::default()
            .event("public_work")
            .json_data(&page)
            .map_err(|_| {
                response::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    process_numbers::HISTORY_FAILED,
                )
            })?;
        Sse::new(futures_util::stream::once(async move {
            Ok::<_, Infallible>(event)
        }))
        .into_response()
    } else {
        axum::Json(response::Envelope::new("Saved public work", page)).into_response()
    };
    result
        .headers_mut()
        .insert("cache-control", "no-store".parse().expect("static header"));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dal::local::public_work::{WorkPage, WorkRecord},
        domain::models::public_work::PublicWorkPayload,
    };

    #[tokio::test]
    async fn json_and_sse_replay_share_redacted_view_only_payloads() {
        for sse in [false, true] {
            let page = WorkPage {
                schema_version: 1,
                view_only: true,
                app_id: "cortex".into(),
                session_id: Uuid::new_v4(),
                output_id: Uuid::new_v4(),
                output_status: "done".into(),
                records: vec![WorkRecord {
                    event_id: Uuid::new_v4(),
                    sequence: 1,
                    call_id: Uuid::new_v4(),
                    kind: "observed".into(),
                    tool_name: "replace_file_content".into(),
                    recorded_at: chrono::Utc::now(),
                    payload: PublicWorkPayload::new(
                        "Observed executor result",
                        "Updated settings.ini\n@@ -2,1 +2,1 @@\n-development\n+production\n{\"api_key\":\"PRIVATE-JSON-KEY\"}\nCookie: one=PRIVATE-A; two=PRIVATE-B\n-----BEGIN PRIVATE KEY-----\nPRIVATE-PEM-BODY\n-----END PRIVATE KEY-----\n\x1b]52;c;PRIVATE-CLIPBOARD\x07\nAuthorization: Bearer OPAQUE-STREAM-AUTH\nProxy-Authorization: Basic OPAQUE-STREAM-PROXY",
                        None,
                    ),
                }],
                actions: vec![],
                children: vec![],
                children_limited: false,
                next_after: None,
                next_actions_after: None,
                limited: false,
                actions_limited: false,
                legacy_proposals_limited: false,
                legacy_results_unavailable: false,
            };
            let reply = replay_response(page, sse).unwrap();
            assert_eq!(reply.headers()["cache-control"], "no-store");
            let body = axum::body::to_bytes(reply.into_body(), 128 * 1024)
                .await
                .unwrap();
            let text = std::str::from_utf8(&body).unwrap();
            assert!(text.contains("@@ -2,1 +2,1 @@") && text.contains("production"));
            assert!(text.contains("view_only"));
            for private in [
                "PRIVATE-JSON-KEY",
                "PRIVATE-A",
                "PRIVATE-B",
                "PRIVATE-PEM-BODY",
                "PRIVATE-CLIPBOARD",
                "OPAQUE-STREAM-AUTH",
                "OPAQUE-STREAM-PROXY",
            ] {
                assert!(!text.contains(private), "leaked {private}");
            }
            if sse {
                assert!(text.starts_with("event: public_work"));
            }
        }
    }
}
