use axum::body::Body;
use futures_util::TryStreamExt;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG};
use std::{fmt, io};

const EXPECTED_APK_MIME: &str = "application/vnd.android.package-archive";

/// Secret wrapper that prevents credential leakage in debug logs.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Debug)]
pub enum AndroidReleaseState {
    Unconfigured,
    Misconfigured,
    Configured(AndroidApkReleaseConfig),
}

#[derive(Clone, Debug)]
pub struct AndroidApkReleaseConfig {
    pub fsm_url: String,
    pub fsm_app_name: String,
    pub fsm_api_key: RedactedSecret,
    pub apk_fsm_key: String,
    pub version: String,
    pub filename: String,
    pub expected_sha256: String,
    pub expected_size_bytes: u64,
    pub timeout: std::time::Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsmApkMetadata {
    pub content_type: String,
    pub filename: String,
    pub etag: String,
    pub size_bytes: u64,
}

pub struct FsmApkStream {
    pub metadata: FsmApkMetadata,
    pub body: Body,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsmReadError {
    NotFound,
    Unavailable,
}

pub fn valid_fsm_media_key(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn sanitize_apk_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() || !trimmed.ends_with(".apk") {
        "cortex-android.apk".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn normalize_etag(raw: &str) -> Option<String> {
    let clean = raw.trim().trim_matches('"').trim().to_ascii_lowercase();
    if clean.is_empty() { None } else { Some(clean) }
}

fn valid_apk_mime(raw: &str) -> bool {
    raw.split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(EXPECTED_APK_MIME))
}

fn read_nonempty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

impl AndroidApkReleaseConfig {
    /// Parses required FSM and verified APK release metadata; returns Unconfigured
    /// only when all release variables are absent, and fails closed as Misconfigured
    /// when a release pointer is partial or malformed.
    pub fn state_from_env() -> AndroidReleaseState {
        let release_vars = [
            read_nonempty_env("CORTEX_ANDROID_APK_FSM_KEY"),
            read_nonempty_env("CORTEX_ANDROID_APK_VERSION"),
            read_nonempty_env("CORTEX_ANDROID_APK_SHA256"),
            read_nonempty_env("CORTEX_ANDROID_APK_SIZE_BYTES"),
            read_nonempty_env("CORTEX_ANDROID_APK_FILENAME"),
        ];
        if release_vars.iter().all(Option::is_none) {
            return AndroidReleaseState::Unconfigured;
        }
        match Self::parse_from_env() {
            Some(cfg) => AndroidReleaseState::Configured(cfg),
            None => AndroidReleaseState::Misconfigured,
        }
    }

    fn parse_from_env() -> Option<Self> {
        let url_trimmed = read_nonempty_env("FSM_URL")?;
        let parsed = url::Url::parse(&url_trimmed).ok()?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        let app_name = read_nonempty_env("FSM_APP_NAME")?.to_ascii_lowercase();
        let api_key = read_nonempty_env("FSM_API_KEY")?;
        let apk_fsm_key = read_nonempty_env("CORTEX_ANDROID_APK_FSM_KEY")?;
        let version = read_nonempty_env("CORTEX_ANDROID_APK_VERSION")?;
        let expected_sha256 = read_nonempty_env("CORTEX_ANDROID_APK_SHA256")?.to_ascii_lowercase();
        let expected_size_bytes = read_nonempty_env("CORTEX_ANDROID_APK_SIZE_BYTES")?
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)?;
        if app_name.is_empty()
            || !valid_fsm_media_key(&apk_fsm_key)
            || !valid_sha256_hex(&expected_sha256)
        {
            return None;
        }
        let filename = read_nonempty_env("CORTEX_ANDROID_APK_FILENAME")
            .map(|v| sanitize_apk_filename(&v))
            .unwrap_or_else(|| "cortex-android.apk".to_owned());
        Some(Self {
            fsm_url: url_trimmed.trim_end_matches('/').to_owned(),
            fsm_app_name: app_name,
            fsm_api_key: RedactedSecret::new(api_key),
            apk_fsm_key,
            version,
            filename,
            expected_sha256,
            expected_size_bytes,
            timeout: std::time::Duration::from_secs(300),
        })
    }

    pub fn media_url(&self) -> Result<String, FsmReadError> {
        if !valid_fsm_media_key(&self.apk_fsm_key) || self.fsm_app_name.is_empty() {
            return Err(FsmReadError::NotFound);
        }
        Ok(format!(
            "{}/{}/media/{}",
            self.fsm_url.trim_end_matches('/'),
            self.fsm_app_name,
            self.apk_fsm_key
        ))
    }
}

#[derive(Clone)]
pub struct FsmApkClient {
    client: reqwest::Client,
    config: AndroidApkReleaseConfig,
}

impl FsmApkClient {
    pub fn new(config: AndroidApkReleaseConfig) -> Self {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(config.timeout)
            .build()
            .expect("FSM APK client");
        Self { client, config }
    }

    pub fn release_config(&self) -> &AndroidApkReleaseConfig {
        &self.config
    }

    async fn fetch_upstream(&self) -> Result<reqwest::Response, FsmReadError> {
        let url = self.config.media_url()?;
        let response = self
            .client
            .get(url)
            .bearer_auth(self.config.fsm_api_key.expose())
            .send()
            .await
            .map_err(|_| FsmReadError::Unavailable)?;
        match response.status() {
            reqwest::StatusCode::OK => Ok(response),
            reqwest::StatusCode::NOT_FOUND => Err(FsmReadError::NotFound),
            _ => Err(FsmReadError::Unavailable),
        }
    }

    /// Validates trusted Root-bound APK release metadata against FSM headers
    /// (ETag SHA-256, Content-Length, and APK Content-Type) without re-hashing
    /// bytes per request.
    fn inspect_headers(
        &self,
        response: &reqwest::Response,
    ) -> Result<FsmApkMetadata, FsmReadError> {
        let headers = response.headers();
        if !valid_sha256_hex(&self.config.expected_sha256) || self.config.expected_size_bytes == 0 {
            return Err(FsmReadError::Unavailable);
        }
        let etag = headers
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .and_then(normalize_etag)
            .filter(|tag| *tag == self.config.expected_sha256)
            .ok_or(FsmReadError::Unavailable)?;
        let content_length = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|len| *len == self.config.expected_size_bytes)
            .ok_or(FsmReadError::Unavailable)?;
        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| valid_apk_mime(v))
            .ok_or(FsmReadError::Unavailable)?;
        Ok(FsmApkMetadata {
            content_type: content_type.to_owned(),
            filename: sanitize_apk_filename(&self.config.filename),
            etag,
            size_bytes: content_length,
        })
    }

    /// Inspects FSM media status and headers without streaming the APK payload.
    pub async fn probe(&self) -> Result<FsmApkMetadata, FsmReadError> {
        let response = self.fetch_upstream().await?;
        let metadata = self.inspect_headers(&response)?;
        drop(response);
        Ok(metadata)
    }

    /// Opens an authenticated FSM byte stream after trusted header metadata verification.
    pub async fn stream(&self) -> Result<FsmApkStream, FsmReadError> {
        let response = self.fetch_upstream().await?;
        let metadata = self.inspect_headers(&response)?;
        let stream = response.bytes_stream().map_err(io::Error::other);
        Ok(FsmApkStream {
            metadata,
            body: Body::from_stream(stream),
        })
    }
}
