use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode},
    response::Response,
    routing::get,
};
use cortex_api::{
    dal::{
        local::apple_releases::{AppleReleaseManifest, AppleReleaseSource},
        remote::fsm::{FsmServiceConfig, RedactedSecret},
    },
    domain::services::apple_releases::AppleReleaseReader,
    presentation::apple_downloads,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;
const KEY: &str = "11111111111111111111111111111111";
fn mac(bytes: &[u8]) -> Value {
    json!({"platform":"macos-arm64","version":"2.9.0","build_number":22,"filename":"cortex-macos-universal.zip","size_bytes":bytes.len(),"sha256":format!("{:x}",Sha256::digest(bytes)),"fsm_key":KEY,"architectures":["arm64","x86_64"],"signing_team_id":"TESTTEAM01","signing_identity_sha256":"a".repeat(64),"notarization_id":"11111111-2222-4333-8444-555555555555","readiness_receipt_sha256":"b".repeat(64),"minimum_os_version":"10.15"})
}
fn source(releases: Vec<Value>) -> AppleReleaseSource {
    AppleReleaseSource::Configured(
        serde_json::from_value::<AppleReleaseManifest>(
            json!({"schema_version":1,"releases":releases}),
        )
        .unwrap()
        .validate()
        .unwrap(),
    )
}
async fn call(app: &Router, method: &str, path: &str) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}
#[tokio::test]
async fn no_release_means_unavailable_and_no_ipa_or_management_route() {
    let app = apple_downloads::router(AppleReleaseReader::new(
        AppleReleaseSource::Unconfigured,
        None,
    ));
    for platform in ["macos-arm64", "macos-x64", "ios"] {
        let response = call(&app, "GET", &format!("/downloads/{platform}")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["data"]["available"], false);
    }
    for path in [
        "/downloads/ios/zip",
        "/downloads/ios/ipa",
        "/downloads/unknown",
        "/admin/apple_releases",
    ] {
        assert_eq!(
            call(&app, "GET", path).await.status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        call(&app, "POST", "/downloads/macos-arm64").await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}
#[test]
fn release_manifest_rejects_unsafe_or_unproven_installability() {
    let valid = mac(b"fixture");
    for (key, value) in [
        ("filename", json!("../../bad.zip")),
        ("signing_team_id", json!("-")),
        ("readiness_receipt_sha256", json!("")),
        ("architectures", json!(["x86_64"])),
        ("size_bytes", json!(0)),
    ] {
        let mut release = valid.clone();
        release[key] = value;
        let manifest: AppleReleaseManifest =
            serde_json::from_value(json!({"schema_version":1,"releases":[release]})).unwrap();
        assert!(manifest.validate().is_none(), "{key}");
    }
    let duplicate: AppleReleaseManifest =
        serde_json::from_value(json!({"schema_version":1,"releases":[valid.clone(),valid]}))
            .unwrap();
    assert!(duplicate.validate().is_none());
    for url in [
        "https://evil.test/join/12345678",
        "http://testflight.apple.com/join/12345678",
        "https://testflight.apple.com@evil.test/join/12345678",
        "https://testflight.apple.com/join/12345678?redirect=evil",
        "https://testflight.apple.com/join/../12345678",
    ] {
        let manifest:AppleReleaseManifest=serde_json::from_value(json!({"schema_version":1,"releases":[{"platform":"ios","version":"2.9.0","build_number":22,"channel":"testflight","install_url":url,"readiness_receipt_sha256":"a".repeat(64),"verified_at":"2026-01-01T00:00:00Z"}]})).unwrap();
        assert!(manifest.validate().is_none(), "{url}");
    }
    assert!(
        serde_json::from_value::<AppleReleaseManifest>(
            json!({"schema_version":1,"releases":[],"arbitrary":true})
        )
        .is_err()
    );
}
#[tokio::test]
async fn approved_ios_channel_is_only_official_link_and_exposes_no_private_receipt() {
    let release = json!({"platform":"ios","version":"2.9.0","build_number":22,"channel":"testflight","install_url":"https://testflight.apple.com/join/1234ABCD","readiness_receipt_sha256":"a".repeat(64),"verified_at":"2026-01-01T00:00:00Z"});
    let app = apple_downloads::router(AppleReleaseReader::new(source(vec![release]), None));
    let response = call(&app, "GET", "/downloads/ios").await;
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["data"]["available"], true);
    assert_eq!(
        body["data"]["install_url"],
        "https://testflight.apple.com/join/1234ABCD"
    );
    assert!(body["data"].get("readiness_receipt_sha256").is_none());
}
#[tokio::test]
async fn fsm_metadata_stream_and_corrupt_terminal_chunk_are_verified_without_raw_exposure() {
    let bytes = Bytes::from_static(b"isolated ZIP byte fixture, not an actual signed application");
    let release = mac(&bytes);
    let corrupt = Arc::new(AtomicBool::new(false));
    let mode = corrupt.clone();
    let payload = bytes.clone();
    let expected = release["sha256"].as_str().unwrap().to_string();
    let upstream = Router::new().route(
        "/cortex/media/{key}",
        get(move |headers: HeaderMap| {
            let mode = mode.clone();
            let payload = payload.clone();
            let expected = expected.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer isolated-app-key");
                assert!(headers.get("x-uuid").is_none());
                let body = if mode.load(Ordering::SeqCst) {
                    Bytes::from(vec![b'x'; payload.len()])
                } else {
                    payload
                };
                Response::builder()
                    .header("content-type", "application/zip")
                    .header("content-length", body.len())
                    .header("etag", format!("\"{expected}\""))
                    .body(Body::from(body))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let config = FsmServiceConfig {
        fsm_url: format!("http://{address}"),
        fsm_app_name: "cortex".into(),
        fsm_api_key: RedactedSecret::new("isolated-app-key"),
        timeout: Duration::from_secs(10),
    };
    let app = apple_downloads::router(AppleReleaseReader::new(source(vec![release]), Some(config)));
    let response = call(&app, "GET", "/downloads/macos-arm64").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        body["data"]["download_path"],
        "/apps/cortex/v1/downloads/macos-arm64/zip"
    );
    assert!(body["data"].get("fsm_key").is_none());
    assert!(!body.to_string().contains("isolated-app-key"));
    let head = call(&app, "HEAD", "/downloads/macos-arm64/zip").await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()["content-type"], "application/zip");
    assert_eq!(
        axum::body::to_bytes(head.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .len(),
        0
    );
    let response = call(&app, "GET", "/downloads/macos-arm64/zip").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap(),
        bytes
    );
    corrupt.store(true, Ordering::SeqCst);
    let mut response = call(&app, "GET", "/downloads/macos-arm64/zip")
        .await
        .into_body()
        .into_data_stream();
    assert!(
        response.next().await.unwrap().is_err(),
        "exact-size corrupt terminal chunk must be withheld, not emitted before its hash check"
    );
    server.abort();
}

#[tokio::test]
async fn backend_version_is_runtime_package_metadata_without_release_configuration() {
    let app = cortex_api::presentation::version::router();
    let response = call(&app, "GET", "/version").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["message"]["code"], "version_retrieved");
    assert_eq!(body["data"]["app_id"], "cortex");
    assert_eq!(body["data"]["version"], env!("CARGO_PKG_VERSION"));
}
