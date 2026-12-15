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
        "/cortex/albums/android-release".into(),
        "fsm-test-secret".to_owned(), "200 OK", "application/json", None, None,
        serde_json::to_vec(&serde_json::json!({"items":[{"key":key,"checksum_sha256":sha,"size_bytes":len,"content_type":"application/vnd.android.package-archive","filename":"release.apk"}]})).unwrap(),
    ).await;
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
        "/cortex/albums/android-release".into(),
        "fsm-test-secret".to_owned(), "200 OK", "application/json", None, None,
        serde_json::to_vec(&serde_json::json!({"items":[{"key":key,"checksum_sha256":sha,"size_bytes":len,"content_type":"application/vnd.android.package-archive","filename":"release.apk"}]})).unwrap(),
    ).await;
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
        "/cortex/albums/android-release".into(),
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

#[test]
fn release_input_validation_rejects_bad_versions_and_channels() {
    use cortex_api::domain::services::android_releases::AndroidReleaseService;
    assert_eq!(
        AndroidReleaseService::validate_version("v2.5.2").unwrap(),
        "2.5.2"
    );
    assert_eq!(
        AndroidReleaseService::validate_version("2.5.3+11").unwrap(),
        "2.5.3+11"
    );
    assert!(AndroidReleaseService::validate_version("").is_err());
    assert!(AndroidReleaseService::validate_version("../bad").is_err());
    assert!(AndroidReleaseService::validate_optional_channel(Some("stable".into())).is_ok());
    assert!(AndroidReleaseService::validate_optional_channel(Some("bad channel!".into())).is_err());
}

#[tokio::test]
#[ignore = "requires the explicitly approved cortex_api_test database"]
async fn admin_apk_crud_persists_to_postgres_couchdb_and_fsm_and_drives_public_download() {
    use axum::{
        Router,
        extract::Multipart,
        routing::{get, post},
    };
    use cortex_api::{
        core::process_numbers::{
            ADMIN_REQUIRED, ANDROID_RELEASE_CONFLICT, ANDROID_RELEASE_NOT_FOUND,
        },
        dal::{
            local::{
                android_releases::{AndroidReleaseStore, ReleaseStoreError},
                database::{self, Target},
            },
            remote::{fsm::FsmServiceConfig, runs::RunDatabase},
        },
        domain::services::android_releases::AndroidReleaseService,
    };
    use serde_json::json;
    use sqlx::postgres::PgPoolOptions;
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };
    use uuid::Uuid;

    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    let schema = format!("test_android_rel_{}", Uuid::now_v7().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = database::options(Target::Test)
        .unwrap()
        .options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();

    #[derive(Clone)]
    struct StoredMedia {
        bytes: Vec<u8>,
        filename: String,
        sha256: String,
    }
    let fsm_items: Arc<Mutex<HashMap<String, StoredMedia>>> = Arc::default();
    let fsm_deletes: Arc<Mutex<Vec<String>>> = Arc::default();
    let items_post = fsm_items.clone();
    let items_album = fsm_items.clone();
    let items_get = fsm_items.clone();
    let items_del = fsm_items.clone();
    let deletes_log = fsm_deletes.clone();

    let mock_fsm = Router::new()
        .route(
            "/cortex/media",
            post(move |mut mp: Multipart| {
                let store = items_post.clone();
                async move {
                    let mut filename = "app.apk".to_owned();
                    let mut data = Vec::new();
                    while let Some(field) = mp.next_field().await.unwrap() {
                        if field.name() == Some("file") {
                            if let Some(name) = field.file_name() {
                                filename = name.to_owned();
                            }
                            data = field.bytes().await.unwrap().to_vec();
                        }
                    }
                    let sha = format!("{:x}", Sha256::digest(&data));
                    let key = sha[..32].to_owned();
                    let size = data.len() as u64;
                    store.lock().unwrap().insert(
                        key.clone(),
                        StoredMedia {
                            bytes: data,
                            filename: filename.clone(),
                            sha256: sha.clone(),
                        },
                    );
                    (
                        StatusCode::CREATED,
                        axum::Json(json!({
                            "key": key,
                            "checksum_sha256": sha,
                            "size_bytes": size,
                            "filename": filename,
                        })),
                    )
                }
            }),
        )
        .route(
            "/cortex/albums/android-release",
            get(move || {
                let store = items_album.clone();
                async move {
                    let items: Vec<Value> = store
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(k, v)| {
                            json!({
                                "key": k,
                                "checksum_sha256": v.sha256,
                                "size_bytes": v.bytes.len(),
                                "content_type": "application/vnd.android.package-archive",
                                "filename": v.filename,
                            })
                        })
                        .collect();
                    axum::Json(json!({ "items": items }))
                }
            }),
        )
        .route(
            "/cortex/media/{key}",
            get(
                move |axum::extract::Path(key): axum::extract::Path<String>| {
                    let store = items_get.clone();
                    async move {
                        let guard = store.lock().unwrap();
                        let Some(item) = guard.get(&key) else {
                            return axum::response::Response::builder()
                                .status(StatusCode::NOT_FOUND)
                                .body(Body::empty())
                                .unwrap();
                        };
                        axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(
                                header::CONTENT_TYPE,
                                "application/vnd.android.package-archive",
                            )
                            .header(header::CONTENT_LENGTH, item.bytes.len().to_string())
                            .header(header::ETAG, format!("\"{}\"", item.sha256))
                            .body(Body::from(item.bytes.clone()))
                            .unwrap()
                    }
                },
            )
            .delete(
                move |axum::extract::Path(key): axum::extract::Path<String>| {
                    let store = items_del.clone();
                    let deletes = deletes_log.clone();
                    async move {
                        deletes.lock().unwrap().push(key.clone());
                        store.lock().unwrap().remove(&key);
                        axum::Json(json!({ "deleted": true }))
                    }
                },
            ),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fsm_addr = listener.local_addr().unwrap();
    let fsm_task = tokio::spawn(async move {
        axum::serve(listener, mock_fsm).await.unwrap();
    });

    async {
        let store = AndroidReleaseStore::new(pool.clone(), RunDatabase::Test).unwrap();
        store.initialize().await.unwrap();
        let fsm_cfg = FsmServiceConfig {
            fsm_url: format!("http://{fsm_addr}"),
            fsm_app_name: "cortex".to_owned(),
            fsm_api_key: RedactedSecret::new("fsm-test-secret".to_owned()),
            timeout: std::time::Duration::from_secs(10),
        };
        let service = AndroidReleaseService::new(store.clone(), Some(fsm_cfg));
        let app = with_response_contract(android_downloads::router_with_service(service.clone()));

        // Verify zero JSON/JSONB/array columns exist in android_releases schema.
        let forbidden_cols: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_schema = $1 AND (data_type IN ('json', 'jsonb', 'ARRAY') OR udt_name LIKE '\\_%')",
        )
        .bind(&schema)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(forbidden_cols, 0);

        // Negative CouchDB schema check: undeclared field must be rejected before CouchDB write.
        let bad_doc_id = Uuid::new_v4();
        sqlx::query("INSERT INTO android_release_document_cleanup VALUES ($1, now())")
            .bind(bad_doc_id)
            .execute(&pool)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let schema_err = store
            .store_doc(
                &mut tx,
                bad_doc_id,
                &json!({
                    "version": "9.9.9",
                    "filename": "bad.apk",
                    "sha256": "a".repeat(64),
                    "size_bytes": 10,
                    "fsm_key": "0123456789abcdef0123456789abcdef",
                    "undeclared_extra": true
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(schema_err, ReleaseStoreError::InvalidData);
        tx.rollback().await.unwrap();
        assert!(!store.has_document(bad_doc_id).await.unwrap());

        // 1. Non-admin access rejected 403 on all CRUD endpoints.
        for (method, uri) in [
            ("GET", "/admin/downloads/android"),
            ("POST", "/admin/downloads/android"),
            ("GET", "/admin/downloads/android/00000000-0000-0000-0000-000000000001"),
            ("PATCH", "/admin/downloads/android/00000000-0000-0000-0000-000000000001"),
            ("DELETE", "/admin/downloads/android/00000000-0000-0000-0000-000000000001"),
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("x-access-level", "3")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
            let body: Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), 8192).await.unwrap()).unwrap();
            assert_eq!(body["data"]["error_number"], ADMIN_REQUIRED.number);
        }

        // 2. Empty DB returns available=false on public route.
        let avail_empty = app
            .clone()
            .oneshot(Request::builder().uri("/downloads/android").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(avail_empty.status(), StatusCode::OK);
        let avail_empty_json: Value =
            serde_json::from_slice(&to_bytes(avail_empty.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(avail_empty_json["data"]["available"], false);

        // Helper to build multipart POST body.
        fn multipart_apk(
            boundary: &str,
            fields: &[(&str, &str)],
            filename: &str,
            bytes: &[u8],
        ) -> Vec<u8> {
            let mut body = Vec::new();
            for (k, v) in fields {
                body.extend_from_slice(
                    format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                        .as_bytes(),
                );
            }
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/vnd.android.package-archive\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(bytes);
            body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            body
        }

        // 3. Invalid non-APK bytes rejected 400.
        let bad_body = multipart_apk("BND1", &[("version", "2.5.2")], "bad.apk", b"not-a-zip");
        let bad_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/admin/downloads/android")
                    .header("x-access-level", "1")
                    .header("content-type", "multipart/form-data; boundary=BND1")
                    .body(Body::from(bad_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // 4. Admin uploads v2.5.2 (active=true) and public routes immediately serve it.
        let apk_252 = b"PK\x03\x04cortex-apk-2.5.2".to_vec();
        let sha_252 = format!("{:x}", Sha256::digest(&apk_252));
        let post_252 = multipart_apk(
            "BND252",
            &[
                ("version", "2.5.2"),
                ("version_code", "10"),
                ("min_sdk", "26"),
                ("release_notes", "Initial dynamic release"),
                ("channel", "stable"),
            ],
            "cortex-2.5.2.apk",
            &apk_252,
        );
        let create_252 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/admin/downloads/android")
                    .header("x-access-level", "1")
                    .header("x-uuid", "admin-uuid-1")
                    .header("content-type", "multipart/form-data; boundary=BND252")
                    .body(Body::from(post_252))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_252.status(), StatusCode::CREATED);
        let created_252: Value =
            serde_json::from_slice(&to_bytes(create_252.into_body(), 16384).await.unwrap())
                .unwrap();
        let id_252 = created_252["data"]["release_id"].as_str().unwrap().to_owned();
        assert_eq!(created_252["data"]["is_active"], true);
        assert_eq!(created_252["data"]["sha256"], sha_252);
        assert_eq!(created_252["data"]["version_code"], 10);

        let pub_avail = app
            .clone()
            .oneshot(Request::builder().uri("/downloads/android").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(pub_avail.status(), StatusCode::OK);
        let pub_avail_json: Value =
            serde_json::from_slice(&to_bytes(pub_avail.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(pub_avail_json["data"]["available"], true);
        assert_eq!(pub_avail_json["data"]["version"], "2.5.2");
        assert_eq!(pub_avail_json["data"]["sha256"], sha_252);

        let pub_apk = app
            .clone()
            .oneshot(Request::builder().uri("/downloads/android/apk").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(pub_apk.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(pub_apk.into_body(), 8192).await.unwrap().as_ref(),
            apk_252.as_slice()
        );

        // 5. Upload v2.5.3 inactive -> active stays 2.5.2.
        let apk_253 = b"PK\x03\x04cortex-apk-2.5.3-newer".to_vec();
        let sha_253 = format!("{:x}", Sha256::digest(&apk_253));
        let post_253 = multipart_apk(
            "BND253",
            &[
                ("version", "2.5.3"),
                ("version_code", "11"),
                ("activate", "false"),
            ],
            "cortex-2.5.3.apk",
            &apk_253,
        );
        let create_253 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/admin/downloads/android")
                    .header("x-access-level", "1")
                    .header("content-type", "multipart/form-data; boundary=BND253")
                    .body(Body::from(post_253))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_253.status(), StatusCode::CREATED);
        let created_253: Value =
            serde_json::from_slice(&to_bytes(create_253.into_body(), 16384).await.unwrap())
                .unwrap();
        let id_253 = created_253["data"]["release_id"].as_str().unwrap().to_owned();
        assert_eq!(created_253["data"]["is_active"], false);

        // 6. PATCH v2.5.3 to activate and update notes/clear min_sdk -> public switches to 2.5.3.
        let patch_253 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/admin/downloads/android/{id_253}"))
                    .header("x-access-level", "1")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "is_active": true,
                            "release_notes": "Promoted 2.5.3",
                            "min_sdk": null
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(patch_253.status(), StatusCode::OK);
        let patched_253: Value =
            serde_json::from_slice(&to_bytes(patch_253.into_body(), 16384).await.unwrap())
                .unwrap();
        assert_eq!(patched_253["data"]["is_active"], true);
        assert_eq!(patched_253["data"]["release_notes"], "Promoted 2.5.3");
        assert!(patched_253["data"]["min_sdk"].is_null());

        let pub_avail_253 = app
            .clone()
            .oneshot(Request::builder().uri("/downloads/android").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let pub_avail_253_json: Value =
            serde_json::from_slice(&to_bytes(pub_avail_253.into_body(), 8192).await.unwrap())
                .unwrap();
        assert_eq!(pub_avail_253_json["data"]["version"], "2.5.3");
        assert_eq!(pub_avail_253_json["data"]["sha256"], sha_253);

        // 7. Deleting active 2.5.3 returns 409; deleting inactive 2.5.2 cleans PG, CouchDB, and FSM.
        let del_active = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/admin/downloads/android/{id_253}"))
                    .header("x-access-level", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_active.status(), StatusCode::CONFLICT);
        let del_active_json: Value =
            serde_json::from_slice(&to_bytes(del_active.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(del_active_json["data"]["error_number"], ANDROID_RELEASE_CONFLICT.number);

        let del_inactive = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/admin/downloads/android/{id_252}"))
                    .header("x-access-level", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_inactive.status(), StatusCode::OK);
        assert_eq!(fsm_deletes.lock().unwrap().len(), 1);

        let get_deleted = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/admin/downloads/android/{id_252}"))
                    .header("x-access-level", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_deleted.status(), StatusCode::NOT_FOUND);
        let get_deleted_json: Value =
            serde_json::from_slice(&to_bytes(get_deleted.into_body(), 8192).await.unwrap())
                .unwrap();
        assert_eq!(get_deleted_json["data"]["error_number"], ANDROID_RELEASE_NOT_FOUND.number);

        // Clean up active test record's CouchDB doc before dropping schema.
        let _ = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/admin/downloads/android/{id_253}"))
                    .header("x-access-level", "1")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"is_active": false}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let _ = app
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/admin/downloads/android/{id_253}"))
                    .header("x-access-level", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        // Verify GitHub Releases fallback & proxy stream when DB has no active release.
        let gh_apk_bytes = b"PK\x03\x04cortex-github-fallback-apk-bytes".to_vec();
        let gh_sha = format!("{:x}", Sha256::digest(&gh_apk_bytes));
        let gh_apk_for_srv = gh_apk_bytes.clone();
        let gh_sha_for_srv = gh_sha.clone();
        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let mock_gh = axum::Router::new()
            .route(
                "/repos/wilsonborba/cortex/releases/latest",
                axum::routing::get({
                    let base = format!("http://{gh_addr}");
                    let len = gh_apk_for_srv.len();
                    let digest = format!("sha256:{gh_sha_for_srv}");
                    move || {
                        let base = base.clone();
                        let digest = digest.clone();
                        async move {
                            axum::Json(json!({
                                "tag_name": "v2.6.1",
                                "assets": [
                                    {
                                        "name": "cortex-android.apk",
                                        "size": len,
                                        "digest": digest,
                                        "browser_download_url": format!("{base}/download/cortex-android.apk")
                                    }
                                ]
                            }))
                        }
                    }
                }),
            )
            .route(
                "/download/cortex-android.apk",
                axum::routing::get({
                    let bytes = gh_apk_for_srv.clone();
                    move |headers: axum::http::HeaderMap| {
                        let bytes = bytes.clone();
                        async move {
                            if headers.get(header::RANGE).is_some() {
                                axum::http::Response::builder()
                                    .status(StatusCode::PARTIAL_CONTENT)
                                    .header(header::CONTENT_RANGE, format!("bytes 0-3/{}", bytes.len()))
                                    .header(header::CONTENT_LENGTH, 4)
                                    .body(Body::from(bytes[..4].to_vec()))
                                    .unwrap()
                            } else {
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header(header::CONTENT_LENGTH, bytes.len())
                                    .body(Body::from(bytes))
                                    .unwrap()
                            }
                        }
                    }
                })
                .head({
                    let len = gh_apk_bytes.len();
                    move || async move {
                        axum::http::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_LENGTH, len)
                            .body(Body::empty())
                            .unwrap()
                    }
                }),
            );
        let gh_task = tokio::spawn(async move {
            axum::serve(gh_listener, mock_gh).await.unwrap();
        });
        let gh_app = with_response_contract(android_downloads::router_with_service(
            service.clone().with_github_release_api_url(format!(
                "http://{gh_addr}/repos/wilsonborba/cortex/releases/latest"
            )),
        ));
        let gh_avail = gh_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/downloads/android")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(gh_avail.status(), StatusCode::OK);
        let gh_avail_json: Value =
            serde_json::from_slice(&to_bytes(gh_avail.into_body(), 8192).await.unwrap())
                .unwrap();
        assert_eq!(gh_avail_json["data"]["available"], true);
        assert_eq!(gh_avail_json["data"]["version"], "2.6.1");
        assert_eq!(gh_avail_json["data"]["filename"], "cortex-android.apk");
        assert_eq!(gh_avail_json["data"]["sha256"], gh_sha);
        assert_eq!(
            gh_avail_json["data"]["download_path"],
            "/apps/cortex/v1/downloads/android/apk"
        );
        let gh_head = gh_app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::HEAD)
                    .uri("/downloads/android/apk")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(gh_head.status(), StatusCode::OK);
        assert!(to_bytes(gh_head.into_body(), 8192).await.unwrap().is_empty());
        let gh_dl = gh_app
            .oneshot(
                Request::builder()
                    .uri("/downloads/android/apk")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(gh_dl.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(gh_dl.into_body(), 8192).await.unwrap().as_ref(),
            gh_apk_bytes.as_slice()
        );
        gh_task.abort();

        // Verify migration 20 is cleanly reversible.
        sqlx::migrate!().undo(&pool, 19).await.unwrap();
        let remaining_tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.tables
             WHERE table_schema = $1 AND table_name IN ('android_releases', 'android_release_document_cleanup')",
        )
        .bind(&schema)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining_tables, 0);
        sqlx::migrate!().run(&pool).await.unwrap();
    }
    .await;

    fsm_task.abort();
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
}

#[tokio::test]
async fn availability_reads_only_bounded_album_metadata_and_rejects_bad_matches() {
    use cortex_api::dal::remote::fsm::{FsmApkClient, FsmReadError};
    let sha = "a".repeat(64);
    let item = serde_json::json!({"key":"0123456789abcdef0123456789abcdef","checksum_sha256":sha,"size_bytes":123,"content_type":"application/vnd.android.package-archive","filename":"release.apk"});
    let mut bad_hash = item.clone();
    bad_hash["checksum_sha256"] = serde_json::json!("b".repeat(64));
    for (body, expected) in [
        (serde_json::json!({"items":[]}), FsmReadError::NotFound),
        (
            serde_json::json!({"items":[item.clone(),item.clone()]}),
            FsmReadError::Unavailable,
        ),
        (
            serde_json::json!({"items":[bad_hash]}),
            FsmReadError::Unavailable,
        ),
    ] {
        let server = spawn_mock_fsm(
            "/cortex/albums/android-release".into(),
            "fsm-test-secret".into(),
            "200 OK",
            "application/json",
            None,
            None,
            serde_json::to_vec(&body).unwrap(),
        )
        .await;
        let client = FsmApkClient::new(sample_release(server, sha.clone(), 123));
        assert_eq!(client.probe().await.unwrap_err(), expected);
    }
    let server = spawn_mock_fsm(
        "/cortex/albums/android-release".into(),
        "fsm-test-secret".into(),
        "200 OK",
        "application/json",
        None,
        Some(2 * 1024 * 1024 + 1),
        Vec::new(),
    )
    .await;
    assert_eq!(
        FsmApkClient::new(sample_release(server, sha, 123))
            .probe()
            .await
            .unwrap_err(),
        FsmReadError::Unavailable
    );
}
