use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Multipart, Path, Query, State},
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cortex_api::{
    core::config::Config,
    dal::remote::{cache::RedisCache, hippocampus::Hippocampus},
    domain::models::extraction::AudioRange,
    domain::services::{
        extraction::DocumentExtractor, files::FileProxy, temporary::TemporaryChats,
    },
    presentation::{files::router, with_response_contract},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;
type Calls = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;
#[derive(Clone, Default)]
struct Double {
    calls: Calls,
    fail: Arc<AtomicBool>,
}
async fn save(State(d): State<Double>, mut form: Multipart) -> Response {
    let mut fields = HashMap::new();
    while let Some(field) = form.next_field().await.unwrap() {
        let name = field.name().unwrap().to_owned();
        if name == "file" {
            fields.insert("file_name".into(), field.file_name().unwrap().to_owned());
            fields.insert(
                "file".into(),
                String::from_utf8_lossy(&field.bytes().await.unwrap()).into(),
            );
        } else {
            fields.insert(name, field.text().await.unwrap());
        }
    }
    d.calls.lock().unwrap().push(("save".into(), fields));
    if d.fail.load(Ordering::SeqCst) {
        return (StatusCode::BAD_GATEWAY, Json(json!({"detail":"FSM down"}))).into_response();
    }
    (
        StatusCode::CREATED,
        Json(json!({"data":{"memory_id":"m-a","resource_id":"r-a"}})),
    )
        .into_response()
}
/// Only alice owns file r-a, linked to her file memory m-a.
async fn node(
    State(d): State<Double>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    d.calls
        .lock()
        .unwrap()
        .push((format!("node {id}"), q.clone()));
    if id != "resource:r-a" || q["user_uuid_id"] != "alice" {
        return (StatusCode::NOT_FOUND, Json(json!({"detail":"not found"}))).into_response();
    }
    Json(json!({"data":{"nodes":[
        {"id":"m-a","node_type":"memory","label":"a.txt","metadata":{"id":"m-a","workspace_id":"cortex","app_id":"cortex","user_uuid_id":"alice"}},
        {"id":"resource:r-a","node_type":"file","label":"a.txt","metadata":{}}],
        "edges":[{"source_id":"m-a","target_id":"resource:r-a","edge_type":"attachment"}],"truncated":false,
        "node":{"id":"resource:r-a"}}})).into_response()
}
async fn content(
    State(d): State<Double>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    d.calls
        .lock()
        .unwrap()
        .push((format!("content {id}"), q.clone()));
    if id != "r-a" || q["user_uuid_id"] != "alice" {
        return (StatusCode::NOT_FOUND, Json(json!({"detail":"not found"}))).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "text/plain"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename*=UTF-8''a.txt",
            ),
        ],
        "hello world",
    )
        .into_response()
}
async fn server() -> (Double, Config) {
    let double = Double::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        hippocampus_url: format!("http://{}", listener.local_addr().unwrap()),
        ..Default::default()
    };
    let app = Router::new()
        .route("/api/v1/files", post(save))
        .route("/api/v1/graph/nodes/{id}", get(node))
        .route("/api/v1/resources/{id}/content", get(content))
        .with_state(double.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (double, config)
}
/// Transcriber double: "spoken text" when the audio bytes start with "ok", failure otherwise.
struct Speech;
static SELECTED_INTERVALS: std::sync::OnceLock<Mutex<Vec<(u64, u64)>>> = std::sync::OnceLock::new();
fn selected_intervals() -> &'static Mutex<Vec<(u64, u64)>> {
    SELECTED_INTERVALS.get_or_init(|| Mutex::new(Vec::new()))
}
impl cortex_api::domain::services::transcription::AudioTranscriber for Speech {
    fn transcribe<'a>(
        &'a self,
        _: &'a cortex_api::domain::models::identity::Caller,
        _: &'a str,
        bytes: Arc<Vec<u8>>,
        _: &'a cortex_api::domain::services::events::EventSink,
    ) -> cortex_api::domain::models::usage::Pending<
        'a,
        Result<String, cortex_api::core::process_numbers::ProcessNumber>,
    > {
        Box::pin(async move {
            if bytes.starts_with(b"ok") {
                Ok("spoken text".into())
            } else if bytes.starts_with(b"silent") {
                Ok(String::new())
            } else {
                Err(cortex_api::core::process_numbers::AUDIO_FAILED)
            }
        })
    }
    fn transcribe_voice<'a>(
        &'a self,
        caller: &'a cortex_api::domain::models::identity::Caller,
        name: &'a str,
        bytes: Arc<Vec<u8>>,
        events: &'a cortex_api::domain::services::events::EventSink,
    ) -> cortex_api::domain::models::usage::Pending<
        'a,
        Result<
            cortex_api::domain::models::extraction::VoiceTranscript,
            cortex_api::core::process_numbers::ProcessNumber,
        >,
    > {
        use cortex_api::domain::models::extraction::{VoiceSegment, VoiceTranscript};
        Box::pin(async move {
            let text = self.transcribe(caller, name, bytes, events).await?;
            Ok(VoiceTranscript {
                segments: vec![VoiceSegment {
                    start_ms: 120,
                    end_ms: 1800,
                    text: text.clone(),
                }],
                text,
            })
        })
    }
    fn transcribe_selected<'a>(
        &'a self,
        _: &'a cortex_api::domain::models::identity::Caller,
        _: &'a str,
        _: Arc<Vec<u8>>,
        intervals: Vec<AudioRange>,
        _: &'a cortex_api::domain::services::events::EventSink,
    ) -> cortex_api::domain::models::usage::Pending<
        'a,
        Result<String, cortex_api::core::process_numbers::ProcessNumber>,
    > {
        *selected_intervals().lock().unwrap() = intervals
            .into_iter()
            .map(|range| (range.start_ms, range.end_ms))
            .collect();
        Box::pin(async { Ok("selected spoken text".into()) })
    }
}
fn app(config: &Config, cache: RedisCache) -> Router {
    app_with_transcriber(config, cache, Arc::new(Speech))
}
fn app_with_transcriber(
    config: &Config,
    cache: RedisCache,
    transcriber: Arc<dyn cortex_api::domain::services::transcription::AudioTranscriber>,
) -> Router {
    with_response_contract(router(FileProxy {
        hippocampus: Hippocampus::new(config).unwrap(),
        extractor: DocumentExtractor::new(config),
        transcriber,
        temporary: TemporaryChats::new(config, cache),
        config: config.clone(),
    }))
}
fn no_redis() -> RedisCache {
    RedisCache::new(None, Duration::from_millis(20))
}
/// Raw multipart body: `(name, file content type or None, value)`.
fn form(parts: &[(&str, Option<&str>, &str)]) -> Body {
    let mut body = String::new();
    for (name, kind, value) in parts {
        body += "--XB\r\n";
        match kind {
            Some(kind) => {
                body += &format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"a.txt\"\r\nContent-Type: {kind}\r\n\r\n"
                )
            }
            None => body += &format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"),
        }
        body += value;
        body += "\r\n";
    }
    body += "--XB--\r\n";
    Body::from(body)
}
async fn send(
    app: Router,
    req: axum::http::request::Builder,
    user: Option<&str>,
    body: Body,
) -> (StatusCode, Vec<u8>) {
    let mut req = req.extension(axum::extract::ConnectInfo(
        "203.0.113.1:1234".parse::<std::net::SocketAddr>().unwrap(),
    ));
    if let Some(user) = user {
        req = req.header("x-uuid", user);
    }
    let response = app.oneshot(req.body(body).unwrap()).await.unwrap();
    (
        response.status(),
        to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
}
async fn upload(
    app: Router,
    user: Option<&str>,
    parts: &[(&str, Option<&str>, &str)],
) -> (StatusCode, Value) {
    let (status, body) = send(
        app,
        Request::post("/files").header("content-type", "multipart/form-data; boundary=XB"),
        user,
        form(parts),
    )
    .await;
    (status, serde_json::from_slice(&body).unwrap())
}
async fn transcribe(
    app: Router,
    user: Option<&str>,
    config: &Config,
    parts: &[(&str, Option<&str>, &str)],
) -> (StatusCode, Value) {
    let (status, body) = send(
        app,
        Request::post("/voice/transcriptions")
            .header("content-type", "multipart/form-data; boundary=XB"),
        user,
        form(parts),
    )
    .await;
    assert!(body.len() <= config.file_bytes + config.file_form_overhead);
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn voice_transcription_returns_text_without_creating_a_file() {
    let (double, config) = server().await;
    let (status, body) = transcribe(
        app(&config, no_redis()),
        Some("alice"),
        &config,
        &[
            ("app_id", None, "annotations"),
            ("file", Some("audio/wav"), "ok audio"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["text"], "spoken text");
    assert_eq!(
        body["data"]["segments"],
        json!([{"start_ms":120,"end_ms":1800,"text":"spoken text"}])
    );
    assert!(double.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn voice_transcription_rejects_invalid_audio_and_empty_speech_explicitly() {
    let (_, config) = server().await;
    let (status, body) = transcribe(
        app(&config, no_redis()),
        Some("alice"),
        &config,
        &[
            ("app_id", None, "cortex"),
            ("file", Some("audio/wav"), "silent audio"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["data"]["error_number"], 1063);

    let (status, _) = transcribe(
        app(&config, no_redis()),
        Some("alice"),
        &config,
        &[
            ("app_id", None, "cortex"),
            ("file", Some("text/plain"), "not audio"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let (status, body) = transcribe(
        app(&config, no_redis()),
        Some("alice"),
        &config,
        &[
            ("app_id", None, "cortex"),
            ("file", Some("audio/wav"), "broken"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["data"]["error_number"], 1049);

    let (status, _) = transcribe(
        app(&config, no_redis()),
        None,
        &config,
        &[
            ("app_id", None, "cortex"),
            ("file", Some("audio/wav"), "ok audio"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut small = config.clone();
    small.file_bytes = 4;
    let (status, body) = transcribe(
        app(&small, no_redis()),
        Some("alice"),
        &small,
        &[
            ("app_id", None, "cortex"),
            ("file", Some("audio/wav"), "12345"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["data"]["error_number"], 1031);
}

struct PendingSpeech {
    started: tokio::sync::mpsc::UnboundedSender<()>,
    release: Arc<tokio::sync::Semaphore>,
    finished: tokio::sync::mpsc::UnboundedSender<()>,
}
impl cortex_api::domain::services::transcription::AudioTranscriber for PendingSpeech {
    fn transcribe<'a>(
        &'a self,
        _: &'a cortex_api::domain::models::identity::Caller,
        _: &'a str,
        _: Arc<Vec<u8>>,
        _: &'a cortex_api::domain::services::events::EventSink,
    ) -> cortex_api::domain::models::usage::Pending<
        'a,
        Result<String, cortex_api::core::process_numbers::ProcessNumber>,
    > {
        let started = self.started.clone();
        let release = self.release.clone();
        let finished = self.finished.clone();
        Box::pin(async move {
            let _ = started.send(());
            let permit = release.acquire().await.unwrap();
            permit.forget();
            let _ = finished.send(());
            Ok("finished after HTTP close".into())
        })
    }
}

#[tokio::test]
async fn voice_transcription_keeps_owned_work_alive_after_http_future_is_dropped() {
    let (_, config) = server().await;
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (finished_tx, mut finished_rx) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let worker = PendingSpeech {
        started: started_tx,
        release: release.clone(),
        finished: finished_tx,
    };
    let app = app_with_transcriber(&config, no_redis(), Arc::new(worker));
    let request = Request::post("/voice/transcriptions")
        .header("content-type", "multipart/form-data; boundary=XB")
        .header("x-uuid", "alice")
        .extension(axum::extract::ConnectInfo(
            "203.0.113.1:1234".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(form(&[
            ("app_id", None, "cortex"),
            ("file", Some("audio/wav"), "ok audio"),
        ]))
        .unwrap();
    let request_task = tokio::spawn(async move { app.oneshot(request).await });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    request_task.abort();
    let _ = request_task.await;
    release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(2), finished_rx.recv())
        .await
        .unwrap()
        .unwrap();
}
#[tokio::test]
async fn upload_sends_file_scope_and_text_in_one_call() {
    let (double, config) = server().await;
    let (status, body) = upload(
        app(&config, no_redis()),
        Some("alice"),
        &[
            ("app_id", None, "cortex"),
            ("file", Some("text/plain"), "hello world"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["data"]["file_id"], "r-a");
    let calls = double.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let (kind, f) = &calls[0];
    assert_eq!(kind, "save");
    assert_eq!(f["workspace_id"], "cortex");
    assert_eq!(f["app_id"], "cortex");
    assert_eq!(f["user_uuid_id"], "alice");
    assert_eq!(f["extracted_text"], "hello world");
    assert_eq!(f["file"], "hello world");
    assert_eq!(f["file_name"], "a.txt");
}
#[tokio::test]
async fn selected_upload_is_temporary_only_and_keeps_existing_unselected_contract() {
    let (double, config) = server().await;
    let (status, _) = upload(
        app(&config, no_redis()),
        Some("alice"),
        &[
            ("app_id", None, "cortex"),
            ("selection_kind", None, "passages"),
            ("selection_spec", None, "p1:1-3"),
            ("file", Some("text/plain"), "A😀\r\nB"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(double.calls.lock().unwrap().is_empty());

    let (status, _) = upload(
        app(&config, no_redis()),
        Some("alice"),
        &[
            ("app_id", None, "cortex"),
            ("temporary", None, "true"),
            ("selection_kind", None, "passages"),
            ("selection_spec", None, "p1:1-3"),
            ("file", Some("text/plain"), "A😀\r\nB"),
        ],
    )
    .await;
    // No Redis means no temporary save; selected content never falls back to
    // the permanent Hippocampus file writer.
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(double.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn selected_audio_passes_only_requested_intervals_to_transcriber() {
    let (double, config) = server().await;
    selected_intervals().lock().unwrap().clear();
    let (status, _) = upload(
        app(&config, no_redis()),
        Some("alice"),
        &[
            ("app_id", None, "cortex"),
            ("temporary", None, "true"),
            ("selection_kind", None, "intervals"),
            ("selection_spec", None, "ms:0-500,1000-1500"),
            ("file", Some("audio/ogg"), "synthetic audio"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        *selected_intervals().lock().unwrap(),
        [(0, 500), (1000, 1500)]
    );
    assert!(double.calls.lock().unwrap().is_empty());

    selected_intervals().lock().unwrap().clear();
    let (status, _) = upload(
        app(&config, no_redis()),
        Some("alice"),
        &[
            ("app_id", None, "cortex"),
            ("temporary", None, "true"),
            ("selection_kind", None, "intervals"),
            ("selection_spec", None, "ms:0-500,ms:1000-1500"),
            ("file", Some("audio/ogg"), "synthetic audio"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(selected_intervals().lock().unwrap().is_empty());
    assert!(double.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn unreadable_uploads_are_refused_before_hippocampus() {
    let (double, config) = server().await;
    for (kind, value, number) in [
        ("application/octet-stream", "\u{1}\u{2}binary", 1030),
        ("text/plain", "   ", 1032),
    ] {
        let (status, body) = upload(
            app(&config, no_redis()),
            Some("alice"),
            &[("app_id", None, "cortex"), ("file", Some(kind), value)],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["data"]["error_number"], number);
    }
    assert!(double.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn save_failure_is_a_file_not_saved_error() {
    let (double, config) = server().await;
    double.fail.store(true, Ordering::SeqCst);
    let (status, body) = upload(
        app(&config, no_redis()),
        Some("alice"),
        &[
            ("app_id", None, "cortex"),
            ("file", Some("text/plain"), "hello"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["data"]["error_number"], 1040);
    assert!(body["data"].get("file_id").is_none());
}
#[tokio::test]
async fn bad_forms_are_refused_before_hippocampus() {
    let (double, config) = server().await;
    let file = ("file", Some("text/plain"), "hello");
    for (user, parts, number) in [
        (Some("alice"), vec![file], 1003),
        (Some("alice"), vec![("app_id", None, "cortex")], 1003),
        (Some("alice"), vec![("app_id", None, "unknown"), file], 1009),
        (None, vec![("app_id", None, "cortex"), file], 1005),
        (
            Some("alice"),
            vec![("app_id", None, "cortex"), ("temporary", None, "yes"), file],
            1003,
        ),
    ] {
        let (status, body) = upload(app(&config, no_redis()), user, &parts).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{number}");
        assert_eq!(body["data"]["error_number"], number);
    }
    let small = Config {
        file_bytes: 4,
        ..config.clone()
    };
    let (status, body) = upload(
        app(&small, no_redis()),
        Some("alice"),
        &[("app_id", None, "cortex"), file],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["data"]["error_number"], 1031);
    assert!(double.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn download_checks_scope_first_and_other_user_gets_an_error() {
    let (double, config) = server().await;
    let (status, body) = send(
        app(&config, no_redis()),
        Request::get("/files/r-a/content?app_id=cortex"),
        Some("alice"),
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"hello world");
    {
        let calls = double.calls.lock().unwrap();
        assert_eq!(
            calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
            ["node resource:r-a", "content r-a"]
        );
        assert_eq!(calls[1].1["workspace_id"], "cortex");
        assert_eq!(calls[1].1["user_uuid_id"], "alice");
    }
    let (status, body) = send(
        app(&config, no_redis()),
        Request::get("/files/r-a/content?app_id=cortex"),
        Some("bob"),
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["data"]["error_number"],
        1041
    );
    // The content route is never called for a file outside the scope.
    assert_eq!(double.calls.lock().unwrap().len(), 3);
}
#[tokio::test]
async fn temporary_upload_with_redis_down_is_refused_and_not_sent_to_hippocampus() {
    let (double, config) = server().await;
    let (status, body) = upload(
        app(&config, no_redis()),
        Some("alice"),
        &[
            ("app_id", None, "cortex"),
            ("temporary", None, "true"),
            ("file", Some("text/plain"), "hello"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["data"]["error_number"], 1035);
    assert!(double.calls.lock().unwrap().is_empty());
}
#[tokio::test]
#[ignore = "requires CORTEX_TEST_REDIS_URL; only one unique cortex:temp UUID key is written"]
async fn temporary_upload_stays_in_redis() {
    dotenvy::dotenv().ok();
    let Some((url, cache)) = RedisCache::from_test_environment() else {
        eprintln!("Skipping temporary_upload_stays_in_redis: CORTEX_TEST_REDIS_URL is not set");
        return;
    };
    let (double, config) = server().await;
    let user = format!("test-{}", uuid::Uuid::new_v4());
    let (status, body) = upload(
        app(&config, cache),
        Some(&user),
        &[
            ("app_id", None, "cortex"),
            ("temporary", None, "true"),
            ("file", Some("text/plain"), "temporary text"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = body["data"]["file_id"].as_str().unwrap().to_owned();
    assert!(uuid::Uuid::parse_str(&id).is_ok());
    assert!(double.calls.lock().unwrap().is_empty());
    let mut redis = redis::Client::open(url.clone())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let key = cortex_api::domain::models::cache::CacheKey::TemporaryChat(id.clone()).name();
    let raw: String = redis::cmd("GET")
        .arg(&key)
        .query_async(&mut redis)
        .await
        .unwrap();
    let raw: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(raw["user_id"], user.as_str());
    assert_eq!(raw["file"]["pages"][0]["text"], "temporary text");
    let ttl: i64 = redis::cmd("PTTL")
        .arg(&key)
        .query_async(&mut redis)
        .await
        .unwrap();
    assert!((3_590_000..=3_600_000).contains(&ttl));
    let _: () = redis::cmd("DEL")
        .arg(&key)
        .query_async(&mut redis)
        .await
        .unwrap();

    let selected_user = format!("test-selected-{}", uuid::Uuid::new_v4());
    let (status, body) = upload(
        app(&config, RedisCache::new(Some(&url), Duration::from_secs(2))),
        Some(&selected_user),
        &[
            ("app_id", None, "cortex"),
            ("temporary", None, "true"),
            ("selection_kind", None, "passages"),
            ("selection_spec", None, "p1:0-6"),
            ("file", Some("text/plain"), "KEEP😀\r\nPRIVATE"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let selected_id = body["data"]["file_id"].as_str().unwrap().to_owned();
    let selected_key =
        cortex_api::domain::models::cache::CacheKey::TemporaryChat(selected_id).name();
    let raw: String = redis::cmd("GET")
        .arg(&selected_key)
        .query_async(&mut redis)
        .await
        .unwrap();
    let raw: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(raw["file"]["pages"][0]["text"], "KEEP😀");
    assert!(!raw.to_string().contains("PRIVATE"));
    assert!(double.calls.lock().unwrap().is_empty());
    let _: () = redis::cmd("DEL")
        .arg(&selected_key)
        .query_async(&mut redis)
        .await
        .unwrap();
}

#[tokio::test]
async fn audio_and_video_are_transcribed_and_failures_are_explicit() {
    let (double, config) = server().await;
    for kind in ["audio/ogg", "video/mp4"] {
        let (status, body) = upload(
            app(&config, no_redis()),
            Some("alice"),
            &[("app_id", None, "cortex"), ("file", Some(kind), "ok media")],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(
            double.calls.lock().unwrap().last().unwrap().1["extracted_text"],
            "spoken text"
        );
    }
    let saved = double.calls.lock().unwrap().len();
    for (bytes, number) in [("broken", 1049), ("silent", 1063)] {
        let (status, body) = upload(
            app(&config, no_redis()),
            Some("alice"),
            &[
                ("app_id", None, "cortex"),
                ("file", Some("video/mp4"), bytes),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["data"]["error_number"], number);
    }
    assert_eq!(double.calls.lock().unwrap().len(), saved);
}
