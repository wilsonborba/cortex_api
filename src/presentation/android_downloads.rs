use crate::{
    core::{config::Config, process_numbers},
    dal::remote::fsm::{
        AndroidApkReleaseConfig, AndroidReleaseState, FsmApkClient, FsmApkMetadata, FsmReadError,
        sanitize_apk_filename,
    },
    presentation::response::{self, Envelope},
};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;

const ANDROID_APK_CONTENT_TYPE: &str = "application/vnd.android.package-archive";
const PUBLIC_APK_DOWNLOAD_PATH: &str = "/apps/cortex/v1/downloads/android/apk";

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct AndroidAvailabilityData {
    pub available: bool,
    pub version: Option<String>,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub sha256: Option<String>,
    pub download_path: &'static str,
}

#[derive(Clone)]
enum DownloadState {
    Unconfigured,
    Misconfigured,
    Configured(FsmApkClient),
}

impl From<AndroidReleaseState> for DownloadState {
    fn from(value: AndroidReleaseState) -> Self {
        match value {
            AndroidReleaseState::Unconfigured => Self::Unconfigured,
            AndroidReleaseState::Misconfigured => Self::Misconfigured,
            AndroidReleaseState::Configured(cfg) => Self::Configured(FsmApkClient::new(cfg)),
        }
    }
}

pub fn router(config: Config) -> Router {
    router_for_state(config.android_apk)
}

pub fn router_for_release(release: Option<AndroidApkReleaseConfig>) -> Router {
    let state = match release {
        Some(cfg) => AndroidReleaseState::Configured(cfg),
        None => AndroidReleaseState::Unconfigured,
    };
    router_for_state(state)
}

pub fn router_for_state(release_state: AndroidReleaseState) -> Router {
    Router::new()
        .route("/downloads/android", get(availability))
        .route("/downloads/android/apk", get(download_apk))
        .with_state(DownloadState::from(release_state))
}

fn unavailable_envelope() -> Envelope<AndroidAvailabilityData> {
    Envelope::new(
        "Android APK availability",
        AndroidAvailabilityData {
            available: false,
            version: None,
            filename: None,
            size_bytes: None,
            sha256: None,
            download_path: PUBLIC_APK_DOWNLOAD_PATH,
        },
    )
}

async fn availability(State(state): State<DownloadState>) -> Response {
    match &state {
        DownloadState::Unconfigured => unavailable_envelope().into_response(),
        DownloadState::Misconfigured => response::error(
            StatusCode::SERVICE_UNAVAILABLE,
            process_numbers::TEMPORARY_UNAVAILABLE,
        ),
        DownloadState::Configured(client) => match client.probe().await {
            Ok(meta) => {
                let cfg = client.release_config();
                Envelope::new(
                    "Android APK availability",
                    AndroidAvailabilityData {
                        available: true,
                        version: Some(cfg.version.clone()),
                        filename: Some(meta.filename),
                        size_bytes: Some(meta.size_bytes),
                        sha256: Some(meta.etag),
                        download_path: PUBLIC_APK_DOWNLOAD_PATH,
                    },
                )
                .into_response()
            }
            Err(FsmReadError::NotFound) => unavailable_envelope().into_response(),
            Err(FsmReadError::Unavailable) => response::error(
                StatusCode::SERVICE_UNAVAILABLE,
                process_numbers::TEMPORARY_UNAVAILABLE,
            ),
        },
    }
}

fn error_response(error: FsmReadError) -> Response {
    match error {
        FsmReadError::NotFound => {
            response::error(StatusCode::NOT_FOUND, process_numbers::FILE_NOT_FOUND)
        }
        FsmReadError::Unavailable => response::error(
            StatusCode::SERVICE_UNAVAILABLE,
            process_numbers::TEMPORARY_UNAVAILABLE,
        ),
    }
}

fn build_binary_response(meta: FsmApkMetadata, body: Body) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    let content_type = HeaderValue::from_str(&meta.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static(ANDROID_APK_CONTENT_TYPE));
    headers.insert(header::CONTENT_TYPE, content_type);
    let safe_name = sanitize_apk_filename(&meta.filename);
    if let Ok(disposition) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\""))
    {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    if let Ok(val) = HeaderValue::from_str(&format!("\"{}\"", meta.etag)) {
        headers.insert(header::ETAG, val);
    }
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.size_bytes));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn download_apk(State(state): State<DownloadState>, method: Method) -> Response {
    let client = match &state {
        DownloadState::Unconfigured => {
            return response::error(StatusCode::NOT_FOUND, process_numbers::FILE_NOT_FOUND);
        }
        DownloadState::Misconfigured => {
            return response::error(
                StatusCode::SERVICE_UNAVAILABLE,
                process_numbers::TEMPORARY_UNAVAILABLE,
            );
        }
        DownloadState::Configured(client) => client,
    };
    if method == Method::HEAD {
        return match client.probe().await {
            Ok(meta) => build_binary_response(meta, Body::empty()),
            Err(err) => error_response(err),
        };
    }
    match client.stream().await {
        Ok(stream) => build_binary_response(stream.metadata, stream.body),
        Err(err) => error_response(err),
    }
}
