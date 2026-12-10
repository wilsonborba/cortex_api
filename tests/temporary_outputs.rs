//! Scoped temporary cache recovery/cleanup. No SQL, permanent file, memory or
//! model writer is constructed; fixtures represent already accepted outputs.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use cortex_api::{
    core::config::Config,
    dal::remote::cache::RedisCache,
    domain::{
        models::{
            cache::CacheKey,
            chat_session::NewChat,
            context::ContextText,
            history::{FinishedOutput, FinishedStatus},
            identity::Caller,
            temporary::TemporaryFile,
        },
        services::{
            output_controls::{Control, OutputControls},
            temporary::TemporaryChats,
        },
    },
    presentation::temporary_outputs,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tower::ServiceExt;
use uuid::Uuid;
async fn request(app: &Router, method: Method, path: &str, user: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("x-uuid", user)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let status = response.status();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}
#[tokio::test]
#[ignore = "requires isolated CORTEX_TEST_REDIS_URL; only unique temporary UUID keys"]
async fn accepted_output_can_be_recovered_without_refresh_and_scoped_cleanup_is_final() {
    dotenvy::dotenv().ok();
    let (cache_url, cache) =
        RedisCache::from_test_environment().expect("isolated cache is required");
    let mut redis = redis::Client::open(cache_url)
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let config = Config {
        temporary_ttl: Duration::from_secs(60),
        ..Default::default()
    };
    let chats = TemporaryChats::new(&config, cache.clone());
    let controls = OutputControls::default();
    let app = temporary_outputs::router(chats.clone(), controls.clone());
    let actor = Caller {
        app_id: "annotations".into(),
        user_id: Some("temporary-fixture-owner".into()),
        is_admin: false,
    };
    let body:NewChat=serde_json::from_value(json!({"app_id":"annotations","chat_origin":"web","text":"PRIVATE NOTE SNAPSHOT and private question","temporary":true,"use_memory":false})).unwrap();
    let accepted = chats.start(&actor, body, chrono::Utc::now()).await.unwrap();
    let session = accepted.session_id;
    let output = accepted.outputs[0].output.output_id;
    let key = CacheKey::TemporaryChat(session.to_string());
    let path = format!("/temporary/chats/{session}/outputs/{output}?app_id=annotations");
    let delete = format!("/temporary/chats/{session}?app_id=annotations");
    let before: i64 = redis::cmd("PTTL")
        .arg(key.name())
        .query_async(&mut redis)
        .await
        .unwrap();
    assert_eq!(
        request(&app, Method::GET, &path, "foreign-owner").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, Method::DELETE, &delete, "foreign-owner")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &app,
            Method::GET,
            &path.replace("app_id=annotations", "app_id=cortex"),
            "temporary-fixture-owner"
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &app,
            Method::DELETE,
            &delete.replace("app_id=annotations", "app_id=cortex"),
            "temporary-fixture-owner"
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (status, running) = request(&app, Method::GET, &path, "temporary-fixture-owner").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(running["data"]["status"], "running");
    let done = FinishedOutput {
        session_id: session,
        output_id: output,
        status: FinishedStatus::Done,
        text: "Private draft result".into(),
        thinking_text: Some("PRIVATE THINKING MUST NOT LEAVE CACHE".into()),
        memory_id: None,
        sources: vec![],
        memories: vec![],
        finished_at: chrono::Utc::now(),
    };
    let snapshots = cortex_api::dal::remote::temporary::TemporaryStore::new(cache.clone());
    let stale = snapshots.get(session).await.unwrap().unwrap();
    chats.finish(&actor, &done).await.unwrap();
    assert!(
        !snapshots.remove(session, &stale).await.unwrap(),
        "a stale snapshot cannot remove a racing completion"
    );
    assert!(chats.get(&actor, session).await.is_ok());
    // Losing an earlier response does not require another generation: repeat the
    // same accepted IDs and obtain the existing terminal output.
    let (_, first) = request(&app, Method::GET, &path, "temporary-fixture-owner").await;
    drop(first);
    let (status, recovered) = request(&app, Method::GET, &path, "temporary-fixture-owner").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(recovered["data"]["status"], "done");
    assert_eq!(recovered["data"]["text"], "Private draft result");
    assert_eq!(recovered["data"]["app_id"], "annotations");
    assert_eq!(recovered["data"]["temporary"], true);
    assert!(recovered["data"].get("thinking_text").is_none());
    assert!(recovered["data"].get("inputs").is_none());
    assert!(!recovered.to_string().contains("PRIVATE NOTE SNAPSHOT"));
    let after: i64 = redis::cmd("PTTL")
        .arg(key.name())
        .query_async(&mut redis)
        .await
        .unwrap();
    assert!(
        after > 0 && after <= before,
        "reads/completion must not extend the original TTL"
    );
    assert_eq!(
        request(&app, Method::DELETE, &delete, "temporary-fixture-owner")
            .await
            .0,
        StatusCode::OK
    );
    assert!(cache.get(&key).await.unwrap().is_none());
    assert_eq!(
        request(&app, Method::DELETE, &delete, "temporary-fixture-owner")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, Method::GET, &path, "temporary-fixture-owner")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(chats.finish(&actor, &done).await.is_err());
    assert!(cache.get(&key).await.unwrap().is_none());
    // Uploaded temporary copies are independent of original permanent resources.
    let file = chats
        .save_file(
            &actor,
            TemporaryFile {
                file_id: Uuid::nil(),
                name: "selected-resource.txt".into(),
                content_type: "text/plain".into(),
                pages: vec![ContextText {
                    label: "Selected resource".into(),
                    source: None,
                    text: "PRIVATE RESOURCE COPY".into(),
                }],
                image: None,
            },
        )
        .await
        .unwrap();
    let file_path = format!("/temporary/files/{file}?app_id=annotations");
    assert_eq!(
        request(&app, Method::DELETE, &file_path, "foreign-owner")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(chats.file(&actor, file).await.is_ok());
    assert_eq!(
        request(
            &app,
            Method::DELETE,
            &file_path.replace("app_id=annotations", "app_id=cortex"),
            "temporary-fixture-owner"
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, Method::DELETE, &file_path, "temporary-fixture-owner")
            .await
            .0,
        StatusCode::OK
    );
    assert!(chats.file(&actor, file).await.is_err());
    assert_eq!(
        request(&app, Method::DELETE, &file_path, "temporary-fixture-owner")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let expiring = chats
        .start(
            &actor,
            serde_json::from_value(
                json!({"app_id":"annotations","temporary":true,"text":"Expiry-only note"}),
            )
            .unwrap(),
            chrono::Utc::now(),
        )
        .await
        .unwrap();
    let expiry_key = CacheKey::TemporaryChat(expiring.session_id.to_string());
    let _: bool = redis::cmd("PEXPIRE")
        .arg(expiry_key.name())
        .arg(1)
        .query_async(&mut redis)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    let path = format!(
        "/temporary/chats/{}/outputs/{}?app_id=annotations",
        expiring.session_id, expiring.outputs[0].output.output_id
    );
    assert_eq!(
        request(&app, Method::GET, &path, "temporary-fixture-owner")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    // Deleting a currently accepted output signals its real control without
    // requiring a permanent-history row or reviving a removed cache record.
    let active = chats
        .start(
            &actor,
            serde_json::from_value(
                json!({"app_id":"annotations","temporary":true,"text":"Cancellation fixture"}),
            )
            .unwrap(),
            chrono::Utc::now(),
        )
        .await
        .unwrap();
    let (cancel_tx, mut cancel) = tokio::sync::watch::channel(false);
    let (stop_tx, _) = tokio::sync::watch::channel(false);
    let (tools, _) = tokio::sync::mpsc::unbounded_channel();
    let control = Control::new(
        Arc::new(cancel_tx),
        Arc::new(stop_tx),
        tokio::sync::broadcast::channel(4).0,
        cortex_api::domain::models::tools::ToolControl::new(tools),
    );
    controls.open(active.outputs[0].output.output_id, control);
    assert_eq!(
        request(
            &app,
            Method::DELETE,
            &format!("/temporary/chats/{}?app_id=annotations", active.session_id),
            "temporary-fixture-owner"
        )
        .await
        .0,
        StatusCode::OK
    );
    cancel.changed().await.unwrap();
    assert!(*cancel.borrow());
    controls.close(active.outputs[0].output.output_id);
}
