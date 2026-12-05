use axum::{
    Json, Router,
    body::Body,
    response::{IntoResponse, Response},
    routing::post,
};
use cortex_api::{
    core::config::Config,
    dal::remote::hippocampus::Hippocampus,
    domain::models::{extraction::DocumentFile, storage::AppUser},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

async fn fixture(
    delay: Duration,
    body_delay: bool,
    status: u16,
    body: &'static str,
) -> (Hippocampus, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        hippocampus_url: format!("http://{}", listener.local_addr().unwrap()),
        hippocampus_timeout: Duration::from_millis(40),
        hippocampus_file_timeout: Duration::from_millis(400),
        ..Default::default()
    };
    let app = Router::new()
        .route(
            "/api/v1/files",
            post(move || async move {
                if body_delay {
                    Response::builder()
                        .status(status)
                        .body(Body::from_stream(futures_util::stream::once(async move {
                            tokio::time::sleep(delay).await;
                            Ok::<_, std::io::Error>(body)
                        })))
                        .unwrap()
                } else {
                    tokio::time::sleep(delay).await;
                    (axum::http::StatusCode::from_u16(status).unwrap(), body).into_response()
                }
            }),
        )
        .route(
            "/api/v1/search",
            post(move || async move {
                tokio::time::sleep(delay).await;
                Json(json!({"data":[]}))
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Hippocampus::new(&config).unwrap(), task)
}
fn scope() -> AppUser {
    AppUser {
        app_id: "cortex".into(),
        user_id: "fixture-only".into(),
    }
}
fn file(mime: &str) -> DocumentFile {
    DocumentFile {
        name: "attachment".into(),
        content_type: mime.into(),
        bytes: Arc::new(b"fixture-only".to_vec()),
    }
}
const SAVED: &str = r#"{"data":{"memory_id":"memory-a","resource_id":"resource-a"}}"#;

#[tokio::test]
async fn image_and_pdf_save_outlive_read_deadline_without_extending_reads() {
    let (hippo, server) = fixture(Duration::from_millis(120), false, 201, SAVED).await;
    for mime in ["image/png", "application/pdf"] {
        assert_eq!(
            hippo.save_file(&scope(), &file(mime), "").await.unwrap(),
            "resource-a"
        );
    }
    assert!(hippo.search(&scope(), "fixture", None, 1).await.is_err());
    server.abort();
}

#[tokio::test]
async fn file_deadline_bounds_headers_and_response_body() {
    for body_delay in [false, true] {
        let (hippo, server) = fixture(Duration::from_millis(900), body_delay, 201, SAVED).await;
        assert!(
            tokio::time::timeout(
                Duration::from_millis(800),
                hippo.save_file(&scope(), &file("application/pdf"), "")
            )
            .await
            .expect("file deadline must expire first")
            .is_err()
        );
        server.abort();
    }
}

#[tokio::test]
async fn rejected_or_malformed_save_never_becomes_an_attachment_id() {
    for (status, body) in [
        (502, SAVED),
        (201, "not-json"),
        (201, r#"{"data":{"resource_id":"resource-a"}}"#),
        (201, r#"{"data":{"memory_id":"memory-a","resource_id":""}}"#),
    ] {
        let (hippo, server) = fixture(Duration::ZERO, false, status, body).await;
        assert!(
            hippo
                .save_file(&scope(), &file("image/png"), "")
                .await
                .is_err()
        );
        server.abort();
    }
}
