use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cortex_api::{
    core::process_numbers::{FILE_NOT_FOUND, TEMPORARY_UNAVAILABLE},
    dal::remote::fsm::{
        AndroidApkReleaseConfig, AndroidReleaseState, RedactedSecret, sanitize_apk_filename,
        valid_fsm_media_key,
    },
    presentation::{android_downloads, with_response_contract},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tower::ServiceExt;

async fn spawn_mock_fsm(
    expected_path: String,
    expected_token: String,
    status_line: &'static str,
    content_type: &'static str,
    etag: Option<String>,
    content_length_override: Option<usize>,
    body: Vec<u8>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let n = socket.read(&mut buf).await.unwrap();
        let req_text = String::from_utf8_lossy(&buf[..n]);
        let authorized = req_text
            .lines()
            .next()
            .is_some_and(|l| l.starts_with(&format!("GET {expected_path} HTTP/")))
            && req_text.lines().any(|l| {
                l.eq_ignore_ascii_case(&format!("authorization: Bearer {expected_token}"))
            });
        if !authorized {
            let reply =
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            socket.write_all(reply.as_bytes()).await.unwrap();
            return;
        }
        let declared_len = content_length_override.unwrap_or(body.len());
        let mut head = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {declared_len}\r\nConnection: close\r\n",
        );
        if let Some(tag) = etag {
            head.push_str(&format!("ETag: {tag}\r\n"));
        }
        head.push_str("\r\n");
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(&body).await.unwrap();
    });
    format!("http://{addr}")
}

fn sample_release(
    fsm_url: String,
    expected_sha256: String,
    expected_size_bytes: u64,
) -> AndroidApkReleaseConfig {
    AndroidApkReleaseConfig {
        fsm_url,
        fsm_app_name: "cortex".to_owned(),
        fsm_api_key: RedactedSecret::new("fsm-test-secret".to_owned()),
        apk_fsm_key: "0123456789abcdef0123456789abcdef".to_owned(),
        version: "2.3.2+1".to_owned(),
        filename: "cortex-2.3.2+1-release.apk".to_owned(),
        expected_sha256,
        expected_size_bytes,
        timeout: std::time::Duration::from_secs(10),
    }
}

#[test]
fn release_key_and_filename_helpers_enforce_bounds() {
    assert!(valid_fsm_media_key("0123456789abcdef0123456789abcdef"));
    assert!(!valid_fsm_media_key("short"));
    assert!(!valid_fsm_media_key("../bad"));
    assert_eq!(
        sanitize_apk_filename("../../evil/cortex-v2.apk"),
        "cortex-v2.apk"
    );
    assert_eq!(
        sanitize_apk_filename("not-an-apk.txt"),
        "cortex-android.apk"
    );

    let versioned = "cortex-2.3.2+1-release.apk";
    assert_eq!(sanitize_apk_filename(versioned), versioned);
    assert_eq!(
        sanitize_apk_filename(&format!("\"{versioned}\"\r\n")),
        versioned
    );
    assert_eq!(
        sanitize_apk_filename(&format!("../../{versioned}")),
        versioned
    );
    assert_eq!(
        sanitize_apk_filename(&format!("{versioned}\r\nX-Test: bad")),
        "cortex-android.apk"
    );
    let secret = RedactedSecret::new("super-secret-value");
    assert_eq!(format!("{secret:?}"), "[REDACTED]");
}

#[tokio::test]
async fn unconfigured_and_misconfigured_states_fail_closed() {
    let unconf = with_response_contract(android_downloads::router_for_state(
        AndroidReleaseState::Unconfigured,
    ));
    let avail = unconf
        .clone()
        .oneshot(
            Request::builder()
                .uri("/downloads/android")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(avail.status(), StatusCode::OK);
    let json: Value =
        serde_json::from_slice(&to_bytes(avail.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(json["data"]["available"], false);
    assert_eq!(
        json["data"]["download_path"],
        "/apps/cortex/v1/downloads/android/apk"
    );

    let apk = unconf
        .oneshot(
            Request::builder()
                .uri("/downloads/android/apk")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(apk.status(), StatusCode::NOT_FOUND);
    let err_json: Value =
        serde_json::from_slice(&to_bytes(apk.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(err_json["data"]["error_number"], FILE_NOT_FOUND.number);

    let misconf = with_response_contract(android_downloads::router_for_state(
        AndroidReleaseState::Misconfigured,
    ));
    let misconf_avail = misconf
        .clone()
        .oneshot(
            Request::builder()
                .uri("/downloads/android")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(misconf_avail.status(), StatusCode::SERVICE_UNAVAILABLE);
    let misconf_apk = misconf
        .oneshot(
            Request::builder()
                .uri("/downloads/android/apk")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(misconf_apk.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn streams_verified_fsm_apk_and_supports_head_without_leaking_credentials() {
    let payload = b"PK\x03\x04mock-signed-apk-bytes".to_vec();
    let sha = format!("{:x}", Sha256::digest(&payload));
    let len = payload.len() as u64;
    let key = "0123456789abcdef0123456789abcdef";

    let fsm_for_probe = spawn_mock_fsm(
        format!("/cortex/media/{key}"),
        "fsm-test-secret".to_owned(),
        "200 OK",
        "application/vnd.android.package-archive",
        Some(sha.clone()),
        None,
        payload.clone(),
    )
    .await;
    let app_probe = with_response_contract(android_downloads::router_for_release(Some(
        sample_release(fsm_for_probe, sha.clone(), len),
    )));
    let avail = app_probe
        .oneshot(
            Request::builder()
                .uri("/downloads/android")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(avail.status(), StatusCode::OK);
    let avail_bytes = to_bytes(avail.into_body(), 8192).await.unwrap();
    let avail_text = String::from_utf8_lossy(&avail_bytes);
    assert!(!avail_text.contains("fsm-test-secret"));
    assert!(!avail_text.contains(key));
    let avail_json: Value = serde_json::from_slice(&avail_bytes).unwrap();
    assert_eq!(avail_json["data"]["available"], true);
    assert_eq!(avail_json["data"]["sha256"], sha);
    assert_eq!(avail_json["data"]["size_bytes"], len);

    let fsm_for_get = spawn_mock_fsm(
        format!("/cortex/media/{key}"),
        "fsm-test-secret".to_owned(),
        "200 OK",
        "application/vnd.android.package-archive",
        Some(sha.clone()),
        None,
        payload.clone(),
    )
    .await;
    let app_get = with_response_contract(android_downloads::router_for_release(Some(
        sample_release(fsm_for_get, sha.clone(), len),
    )));
    let get_resp = app_get
        .oneshot(
            Request::builder()
                .uri("/downloads/android/apk")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    assert_eq!(
        get_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/vnd.android.package-archive"
    );
    assert_eq!(
        get_resp.headers().get(header::CONTENT_DISPOSITION).unwrap(),
        "attachment; filename=\"cortex-2.3.2+1-release.apk\""
    );
    assert_eq!(
        get_resp
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );
    let streamed = to_bytes(get_resp.into_body(), 65536).await.unwrap();
    assert_eq!(streamed.as_ref(), payload.as_slice());

    let fsm_for_head = spawn_mock_fsm(
        format!("/cortex/media/{key}"),
        "fsm-test-secret".to_owned(),
        "200 OK",
        "application/vnd.android.package-archive",
        Some(sha.clone()),
        None,
        payload.clone(),
    )
    .await;
    let app_head = with_response_contract(android_downloads::router_for_release(Some(
        sample_release(fsm_for_head, sha, len),
    )));
    let head_resp = app_head
        .oneshot(
            Request::builder()
                .method(Method::HEAD)
                .uri("/downloads/android/apk")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert_eq!(
        head_resp.headers().get(header::CONTENT_LENGTH).unwrap(),
        &len.to_string()
    );
    assert!(
        to_bytes(head_resp.into_body(), 1024)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn metadata_mismatches_wrong_mime_and_fsm_404_fail_closed() {
    let payload = b"PK\x03\x04mock-signed-apk-bytes".to_vec();
    let sha = format!("{:x}", Sha256::digest(&payload));
    let len = payload.len() as u64;
    let key = "0123456789abcdef0123456789abcdef";

    // Upstream 404 -> availability 200 available=false, APK 404
    let fsm_404_avail = spawn_mock_fsm(
        format!("/cortex/media/{key}"),
        "fsm-test-secret".to_owned(),
        "404 Not Found",
        "application/json",
        None,
        None,
        b"missing".to_vec(),
    )
    .await;
    let app_404_avail = with_response_contract(android_downloads::router_for_release(Some(
        sample_release(fsm_404_avail, sha.clone(), len),
    )));
    let resp_404_avail = app_404_avail
        .oneshot(
            Request::builder()
                .uri("/downloads/android")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_404_avail.status(), StatusCode::OK);
    let json_404: Value =
        serde_json::from_slice(&to_bytes(resp_404_avail.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(json_404["data"]["available"], false);

    // Wrong MIME (text/plain) even with matching ETag and Content-Length -> 503 on both routes
    for path in ["/downloads/android", "/downloads/android/apk"] {
        let fsm_bad_mime = spawn_mock_fsm(
            format!("/cortex/media/{key}"),
            "fsm-test-secret".to_owned(),
            "200 OK",
            "text/plain",
            Some(sha.clone()),
            None,
            payload.clone(),
        )
        .await;
        let app_bad_mime = with_response_contract(android_downloads::router_for_release(Some(
            sample_release(fsm_bad_mime, sha.clone(), len),
        )));
        let resp = app_bad_mime
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let err: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(err["data"]["error_number"], TEMPORARY_UNAVAILABLE.number);
    }

    // Wrong Content-Length even with matching ETag and APK MIME -> 503
    let fsm_bad_size = spawn_mock_fsm(
        format!("/cortex/media/{key}"),
        "fsm-test-secret".to_owned(),
        "200 OK",
        "application/vnd.android.package-archive",
        Some(sha.clone()),
        Some((len + 10) as usize),
        payload.clone(),
    )
    .await;
    let app_bad_size = with_response_contract(android_downloads::router_for_release(Some(
        sample_release(fsm_bad_size, sha.clone(), len),
    )));
    let resp_bad_size = app_bad_size
        .oneshot(
            Request::builder()
                .uri("/downloads/android/apk")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bad_size.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Wrong ETag -> 503
    let fsm_bad_hash = spawn_mock_fsm(
        format!("/cortex/media/{key}"),
        "fsm-test-secret".to_owned(),
        "200 OK",
        "application/vnd.android.package-archive",
        Some("b".repeat(64)),
        None,
        payload,
    )
    .await;
    let app_bad_hash = with_response_contract(android_downloads::router_for_release(Some(
        sample_release(fsm_bad_hash, "a".repeat(64), len),
    )));
    let resp_bad_hash = app_bad_hash
        .oneshot(
            Request::builder()
                .uri("/downloads/android/apk")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bad_hash.status(), StatusCode::SERVICE_UNAVAILABLE);
}
