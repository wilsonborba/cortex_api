use crate::{
    core::{config::Config, process_numbers},
    dal::{
        local::android_releases::{AndroidReleaseRecord, UpdateAndroidRelease},
        remote::fsm::{
            AndroidApkReleaseConfig, AndroidReleaseState, FsmApkClient, FsmApkMetadata,
            FsmReadError, sanitize_apk_filename,
        },
    },
    domain::services::android_releases::{
        AndroidReleaseService, AndroidReleaseServiceError, CreateAndroidReleaseInput,
    },
    presentation::{
        identity::AdminCaller,
        response::{self, Envelope},
    },
};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, State, multipart::MultipartRejection},
    handler::Handler,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

const ANDROID_APK_ASSET_NAME: &str = "cortex-android.apk";
const ANDROID_APK_CONTENT_TYPE: &str = "application/vnd.android.package-archive";
const PUBLIC_APK_DOWNLOAD_PATH: &str = "/apps/cortex/v1/downloads/android/apk";
const MAX_APK_UPLOAD_BYTES: usize = 200 * 1024 * 1024;
const MAX_APK_FORM_OVERHEAD: usize = 256 * 1024;

#[derive(Clone)]
struct GithubApkMeta {
    version: String,
    filename: String,
    size_bytes: u64,
    sha256: String,
    download_url: String,
}

#[derive(Deserialize)]
struct GithubReleaseResponse {
    tag_name: String,
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Deserialize)]
struct GithubReleaseAsset {
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

type GithubApkCacheEntry = (String, Instant, Option<GithubApkMeta>);

static GITHUB_APK_CACHE: OnceLock<Mutex<Option<GithubApkCacheEntry>>> = OnceLock::new();

fn github_http_client(timeout: Duration) -> Result<reqwest::Client, AndroidReleaseServiceError> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(6))
        .user_agent("cortex-api/2.8")
        .build()
        .map_err(|_| AndroidReleaseServiceError::Unavailable)
}

fn valid_hex_sha256(raw: &str) -> Option<String> {
    let hex = raw
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or(raw.trim())
        .to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

async fn github_apk_asset(
    api_url: &str,
) -> Result<Option<GithubApkMeta>, AndroidReleaseServiceError> {
    let api_url = api_url.trim();
    if api_url.is_empty() {
        return Ok(None);
    }
    let cache = GITHUB_APK_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((cached_url, cached_at, cached_meta)) = guard.as_ref()
        && cached_url == api_url
        && cached_at.elapsed() < Duration::from_secs(300)
    {
        return Ok(cached_meta.clone());
    }
    let client = github_http_client(Duration::from_secs(30))?;
    let release: GithubReleaseResponse = client
        .get(api_url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| AndroidReleaseServiceError::Unavailable)?
        .error_for_status()
        .map_err(|_| AndroidReleaseServiceError::Unavailable)?
        .json()
        .await
        .map_err(|_| AndroidReleaseServiceError::Unavailable)?;
    let version = release.tag_name.trim().trim_start_matches('v').to_owned();
    if version.is_empty() {
        return Ok(None);
    }
    let mut sum_by_name = HashMap::new();
    if let Some(sums_url) = release
        .assets
        .iter()
        .find(|asset| asset.name == "SHA256SUMS")
        .map(|asset| asset.browser_download_url.clone())
        && let Ok(resp) = client.get(&sums_url).send().await
        && let Ok(text) = resp.text().await
    {
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(hash), Some(name)) = (parts.next(), parts.next())
                && let Some(clean) = valid_hex_sha256(hash)
            {
                let filename = name.trim_start_matches("./").trim_start_matches('*');
                sum_by_name.insert(filename.to_owned(), clean);
            }
        }
    }
    let found = release.assets.into_iter().find_map(|asset| {
        if asset.name != ANDROID_APK_ASSET_NAME || asset.size == 0 {
            return None;
        }
        let sha256 = asset
            .digest
            .as_deref()
            .and_then(valid_hex_sha256)
            .or_else(|| sum_by_name.get(&asset.name).cloned())?;
        Some(GithubApkMeta {
            version: version.clone(),
            filename: sanitize_apk_filename(&asset.name),
            size_bytes: asset.size,
            sha256,
            download_url: asset.browser_download_url,
        })
    });
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((api_url.to_owned(), Instant::now(), found.clone()));
    }
    Ok(found)
}

async fn stream_github_apk(
    gh: &GithubApkMeta,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response, AndroidReleaseServiceError> {
    let client = github_http_client(Duration::from_secs(900))?;
    let req_method = if method == Method::HEAD {
        reqwest::Method::HEAD
    } else {
        reqwest::Method::GET
    };
    let mut req = client.request(req_method, &gh.download_url);
    let expected_etag = format!("\"{}\"", gh.sha256);
    let if_range_matches = headers
        .get(header::IF_RANGE)
        .is_none_or(|v| v.as_bytes() == expected_etag.as_bytes());
    if if_range_matches && let Some(range) = headers.get(header::RANGE) {
        req = req.header(header::RANGE, range);
    }
    let upstream = req
        .send()
        .await
        .map_err(|_| AndroidReleaseServiceError::Unavailable)?;
    if !upstream.status().is_success() {
        return Err(AndroidReleaseServiceError::Unavailable);
    }
    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::OK);
    let header_len = upstream
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| !(method == Method::HEAD && status == StatusCode::OK && n == 0));
    let content_length = header_len
        .or_else(|| {
            upstream
                .content_length()
                .filter(|&n| !(method == Method::HEAD && status == StatusCode::OK && n == 0))
        })
        .or_else(|| (status == StatusCode::OK).then_some(gh.size_bytes));
    let content_range = upstream.headers().get(header::CONTENT_RANGE).cloned();
    let mut response = if method == Method::HEAD {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from_stream(upstream.bytes_stream()))
    };
    *response.status_mut() = status;
    let out_headers = response.headers_mut();
    out_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(ANDROID_APK_CONTENT_TYPE),
    );
    out_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let safe_name = sanitize_apk_filename(&gh.filename);
    if let Ok(disposition) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\""))
    {
        out_headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{}\"", gh.sha256)) {
        out_headers.insert(header::ETAG, etag);
    }
    if let Some(len) = content_length {
        out_headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    if let Some(cr) = content_range
        && let Ok(value) = HeaderValue::from_bytes(cr.as_bytes())
    {
        out_headers.insert(header::CONTENT_RANGE, value);
    }
    out_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    out_headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    out_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct AndroidAvailabilityData {
    pub available: bool,
    pub version: Option<String>,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub sha256: Option<String>,
    pub download_path: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_sdk: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AndroidReleaseAdminView {
    pub release_id: Uuid,
    pub version: String,
    pub filename: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub fsm_key: String,
    pub is_active: bool,
    pub version_code: Option<u64>,
    pub min_sdk: Option<u64>,
    pub release_notes: Option<String>,
    pub channel: Option<String>,
    pub created_by: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub download_path: &'static str,
}

impl From<AndroidReleaseRecord> for AndroidReleaseAdminView {
    fn from(r: AndroidReleaseRecord) -> Self {
        Self {
            release_id: r.release_id,
            version: r.version,
            filename: r.filename,
            size_bytes: r.size_bytes,
            sha256: r.sha256,
            fsm_key: r.fsm_key,
            is_active: r.is_active,
            version_code: r.version_code,
            min_sdk: r.min_sdk,
            release_notes: r.release_notes,
            channel: r.channel,
            created_by: r.created_by,
            created_at: r.created_at,
            updated_at: r.updated_at,
            download_path: PUBLIC_APK_DOWNLOAD_PATH,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchAndroidReleaseRequest {
    pub version: Option<String>,
    pub filename: Option<String>,
    pub is_active: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_nullable_field")]
    pub version_code: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_nullable_field")]
    pub min_sdk: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_nullable_field")]
    pub release_notes: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable_field")]
    pub channel: Option<Option<String>>,
}

fn deserialize_nullable_field<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

#[derive(Clone)]
enum DownloadState {
    Unconfigured,
    Misconfigured,
    Configured(Box<FsmApkClient>),
}

impl From<AndroidReleaseState> for DownloadState {
    fn from(value: AndroidReleaseState) -> Self {
        match value {
            AndroidReleaseState::Unconfigured => Self::Unconfigured,
            AndroidReleaseState::Misconfigured => Self::Misconfigured,
            AndroidReleaseState::Configured(cfg) => {
                Self::Configured(Box::new(FsmApkClient::new(cfg)))
            }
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
        .route("/downloads/android", get(availability_legacy))
        .route("/downloads/android/apk", get(download_apk_legacy))
        .with_state(DownloadState::from(release_state))
}

pub fn router_with_service(service: AndroidReleaseService) -> Router {
    Router::new()
        .route("/downloads/android", get(availability_service))
        .route("/downloads/android/apk", get(download_apk_service))
        .route(
            "/admin/downloads/android",
            get(admin_list_releases).post(admin_create_release.layer(DefaultBodyLimit::max(
                MAX_APK_UPLOAD_BYTES + MAX_APK_FORM_OVERHEAD,
            ))),
        )
        .route(
            "/admin/downloads/android/{release_id}",
            get(admin_get_release)
                .patch(admin_update_release)
                .delete(admin_delete_release),
        )
        .with_state(service)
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
            version_code: None,
            min_sdk: None,
            release_notes: None,
            channel: None,
        },
    )
}

async fn availability_legacy(State(state): State<DownloadState>) -> Response {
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
                        version_code: None,
                        min_sdk: None,
                        release_notes: None,
                        channel: None,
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

async fn availability_service(State(service): State<AndroidReleaseService>) -> Response {
    match service.active_availability().await {
        Ok(Some((record, meta))) => Envelope::new(
            "Android APK availability",
            AndroidAvailabilityData {
                available: true,
                version: Some(record.version),
                filename: Some(meta.filename),
                size_bytes: Some(meta.size_bytes),
                sha256: Some(meta.etag),
                download_path: PUBLIC_APK_DOWNLOAD_PATH,
                version_code: record.version_code,
                min_sdk: record.min_sdk,
                release_notes: record.release_notes,
                channel: record.channel,
            },
        )
        .into_response(),
        Ok(None)
        | Err(AndroidReleaseServiceError::NotFound | AndroidReleaseServiceError::Unavailable) => {
            if let Some(api_url) = service.github_release_api_url() {
                match github_apk_asset(api_url).await {
                    Ok(Some(gh)) => Envelope::new(
                        "Android APK availability",
                        AndroidAvailabilityData {
                            available: true,
                            version: Some(gh.version),
                            filename: Some(gh.filename),
                            size_bytes: Some(gh.size_bytes),
                            sha256: Some(gh.sha256),
                            download_path: PUBLIC_APK_DOWNLOAD_PATH,
                            version_code: None,
                            min_sdk: None,
                            release_notes: None,
                            channel: None,
                        },
                    )
                    .into_response(),
                    Ok(None) => unavailable_envelope().into_response(),
                    Err(err) => service_error(err),
                }
            } else {
                unavailable_envelope().into_response()
            }
        }
        Err(err) => service_error(err),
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

fn service_error(error: AndroidReleaseServiceError) -> Response {
    match error {
        AndroidReleaseServiceError::InvalidData => {
            response::error(StatusCode::BAD_REQUEST, process_numbers::INVALID_DATA)
        }
        AndroidReleaseServiceError::NotFound => response::error(
            StatusCode::NOT_FOUND,
            process_numbers::ANDROID_RELEASE_NOT_FOUND,
        ),
        AndroidReleaseServiceError::Conflict => response::error(
            StatusCode::CONFLICT,
            process_numbers::ANDROID_RELEASE_CONFLICT,
        ),
        AndroidReleaseServiceError::Unavailable => response::error(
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

async fn download_apk_legacy(State(state): State<DownloadState>, method: Method) -> Response {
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

async fn download_apk_service(
    State(service): State<AndroidReleaseService>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if method == Method::HEAD {
        match service.active_availability().await {
            Ok(Some((_, meta))) => return build_binary_response(meta, Body::empty()),
            Ok(None)
            | Err(AndroidReleaseServiceError::NotFound | AndroidReleaseServiceError::Unavailable)
                if service.github_release_api_url().is_some() => {}
            Ok(None) => {
                return response::error(StatusCode::NOT_FOUND, process_numbers::FILE_NOT_FOUND);
            }
            Err(err) => return service_error(err),
        }
    } else {
        match service.active_stream().await {
            Ok(stream) => return build_binary_response(stream.metadata, stream.body),
            Err(AndroidReleaseServiceError::NotFound | AndroidReleaseServiceError::Unavailable)
                if service.github_release_api_url().is_some() => {}
            Err(AndroidReleaseServiceError::NotFound) => {
                return response::error(StatusCode::NOT_FOUND, process_numbers::FILE_NOT_FOUND);
            }
            Err(err) => return service_error(err),
        }
    }
    let Some(api_url) = service.github_release_api_url() else {
        return response::error(StatusCode::NOT_FOUND, process_numbers::FILE_NOT_FOUND);
    };
    let gh = match github_apk_asset(api_url).await {
        Ok(Some(gh)) => gh,
        Ok(None) => return response::error(StatusCode::NOT_FOUND, process_numbers::FILE_NOT_FOUND),
        Err(err) => return service_error(err),
    };
    match stream_github_apk(&gh, method, &headers).await {
        Ok(resp) => resp,
        Err(err) => service_error(err),
    }
}

fn invalid_data() -> Response {
    response::error(StatusCode::BAD_REQUEST, process_numbers::INVALID_DATA)
}

async fn admin_list_releases(
    AdminCaller(_): AdminCaller,
    State(service): State<AndroidReleaseService>,
) -> Response {
    match service.list().await {
        Ok(items) => {
            let views: Vec<AndroidReleaseAdminView> = items.into_iter().map(Into::into).collect();
            Envelope::new("Android releases loaded", views).into_response()
        }
        Err(err) => service_error(err),
    }
}

async fn admin_get_release(
    AdminCaller(_): AdminCaller,
    State(service): State<AndroidReleaseService>,
    Path(release_id): Path<Uuid>,
) -> Response {
    match service.get(release_id).await {
        Ok(record) => Envelope::new(
            "Android release loaded",
            AndroidReleaseAdminView::from(record),
        )
        .into_response(),
        Err(err) => service_error(err),
    }
}

async fn admin_create_release(
    AdminCaller(context): AdminCaller,
    State(service): State<AndroidReleaseService>,
    form: Result<Multipart, MultipartRejection>,
) -> Response {
    let mut form = match form {
        Ok(f) => f,
        Err(_) => return invalid_data(),
    };
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_upload_name: Option<String> = None;
    let mut filename_override: Option<String> = None;
    let mut version: Option<String> = None;
    let mut version_code: Option<u64> = None;
    let mut min_sdk: Option<u64> = None;
    let mut release_notes: Option<String> = None;
    let mut channel: Option<String> = None;
    let mut activate = true;

    loop {
        let field = match form.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                return response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE);
            }
            Err(_) => return invalid_data(),
        };
        match field.name().unwrap_or_default() {
            "file" if file_bytes.is_none() => {
                file_upload_name = field.file_name().map(str::to_owned);
                let bytes = match field.bytes().await {
                    Ok(b) => b,
                    Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                        return response::error(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            process_numbers::FILE_SIZE,
                        );
                    }
                    Err(_) => return invalid_data(),
                };
                if bytes.len() > MAX_APK_UPLOAD_BYTES {
                    return response::error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        process_numbers::FILE_SIZE,
                    );
                }
                file_bytes = Some(bytes.to_vec());
            }
            "version" if version.is_none() => {
                let Ok(v) = field.text().await else {
                    return invalid_data();
                };
                version = Some(v);
            }
            "filename" if filename_override.is_none() => {
                let Ok(v) = field.text().await else {
                    return invalid_data();
                };
                filename_override = Some(v);
            }
            "version_code" if version_code.is_none() => {
                let Ok(v) = field.text().await else {
                    return invalid_data();
                };
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    let Ok(parsed) = trimmed.parse::<u64>() else {
                        return invalid_data();
                    };
                    version_code = Some(parsed);
                }
            }
            "min_sdk" if min_sdk.is_none() => {
                let Ok(v) = field.text().await else {
                    return invalid_data();
                };
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    let Ok(parsed) = trimmed.parse::<u64>() else {
                        return invalid_data();
                    };
                    min_sdk = Some(parsed);
                }
            }
            "release_notes" if release_notes.is_none() => {
                let Ok(v) = field.text().await else {
                    return invalid_data();
                };
                release_notes = Some(v);
            }
            "channel" if channel.is_none() => {
                let Ok(v) = field.text().await else {
                    return invalid_data();
                };
                channel = Some(v);
            }
            "activate" => {
                let Ok(v) = field.text().await else {
                    return invalid_data();
                };
                match v.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => activate = true,
                    "false" | "0" | "no" => activate = false,
                    _ => return invalid_data(),
                }
            }
            _ => return invalid_data(),
        }
    }

    let (Some(bytes), Some(version)) = (file_bytes, version) else {
        return invalid_data();
    };
    let filename = filename_override
        .filter(|s| !s.trim().is_empty())
        .or(file_upload_name);
    match service
        .create(CreateAndroidReleaseInput {
            version,
            filename,
            bytes,
            activate,
            version_code,
            min_sdk,
            release_notes,
            channel,
            created_by: context.user_opt().map(str::to_owned),
        })
        .await
    {
        Ok(record) => (
            StatusCode::CREATED,
            Envelope::new(
                "Android release created",
                AndroidReleaseAdminView::from(record),
            ),
        )
            .into_response(),
        Err(err) => service_error(err),
    }
}

async fn admin_update_release(
    AdminCaller(_): AdminCaller,
    State(service): State<AndroidReleaseService>,
    Path(release_id): Path<Uuid>,
    Json(body): Json<PatchAndroidReleaseRequest>,
) -> Response {
    let patch = UpdateAndroidRelease {
        version: body.version,
        filename: body.filename,
        is_active: body.is_active,
        version_code: body.version_code,
        min_sdk: body.min_sdk,
        release_notes: body.release_notes,
        channel: body.channel,
    };
    match service.update(release_id, patch).await {
        Ok(record) => Envelope::new(
            "Android release updated",
            AndroidReleaseAdminView::from(record),
        )
        .into_response(),
        Err(err) => service_error(err),
    }
}

async fn admin_delete_release(
    AdminCaller(_): AdminCaller,
    State(service): State<AndroidReleaseService>,
    Path(release_id): Path<Uuid>,
) -> Response {
    match service.delete(release_id).await {
        Ok(()) => Envelope::new(
            "Android release deleted",
            serde_json::json!({ "release_id": release_id }),
        )
        .into_response(),
        Err(err) => service_error(err),
    }
}
