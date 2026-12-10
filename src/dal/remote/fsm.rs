use axum::body::Body;
use futures_util::TryStreamExt;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fmt, io};

const EXPECTED_APK_MIME: &str = "application/vnd.android.package-archive";
const ANDROID_RELEASE_ALBUM: &str = "android-release";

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
pub struct FsmServiceConfig {
    pub fsm_url: String,
    pub fsm_app_name: String,
    pub fsm_api_key: RedactedSecret,
    pub timeout: std::time::Duration,
}

impl FsmServiceConfig {
    pub fn from_env() -> Option<Self> {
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
        if app_name.is_empty() {
            return None;
        }
        Some(Self {
            fsm_url: url_trimmed.trim_end_matches('/').to_owned(),
            fsm_app_name: app_name,
            fsm_api_key: RedactedSecret::new(api_key),
            timeout: std::time::Duration::from_secs(300),
        })
    }

    pub fn media_url_for_key(&self, key: &str) -> Result<String, FsmReadError> {
        if !valid_fsm_media_key(key) || self.fsm_app_name.is_empty() {
            return Err(FsmReadError::NotFound);
        }
        Ok(format!(
            "{}/{}/media/{}",
            self.fsm_url.trim_end_matches('/'),
            self.fsm_app_name,
            key
        ))
    }

    pub fn upload_url(&self) -> String {
        format!(
            "{}/{}/media",
            self.fsm_url.trim_end_matches('/'),
            self.fsm_app_name
        )
    }

    pub fn album_url(&self, album: &str) -> String {
        format!(
            "{}/{}/albums/{}",
            self.fsm_url.trim_end_matches('/'),
            self.fsm_app_name,
            album
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsmUploadedApk {
    pub key: String,
    pub filename: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsmWriteError {
    Unavailable,
}

#[derive(Deserialize)]
struct FsmMediaUploadResponse {
    key: Option<String>,
    checksum_sha256: Option<String>,
    size_bytes: Option<u64>,
    filename: Option<String>,
}

#[derive(Deserialize)]
struct FsmAlbumListResponse {
    items: Vec<FsmAlbumItem>,
}

#[derive(Deserialize)]
struct FsmAlbumItem {
    key: String,
    checksum_sha256: String,
    size_bytes: u64,
    content_type: String,
    filename: String,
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
pub struct FsmMediaClient {
    client: reqwest::Client,
    config: FsmServiceConfig,
}

impl FsmMediaClient {
    pub fn new(config: FsmServiceConfig) -> Self {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(config.timeout)
            .build()
            .expect("FSM media client");
        Self { client, config }
    }

    pub fn service_config(&self) -> &FsmServiceConfig {
        &self.config
    }

    async fn fetch_upstream(&self, fsm_key: &str) -> Result<reqwest::Response, FsmReadError> {
        let url = self.config.media_url_for_key(fsm_key)?;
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

    fn inspect_headers(
        response: &reqwest::Response,
        expected_sha256: &str,
        expected_size_bytes: u64,
        filename: &str,
    ) -> Result<FsmApkMetadata, FsmReadError> {
        let headers = response.headers();
        if !valid_sha256_hex(expected_sha256) || expected_size_bytes == 0 {
            return Err(FsmReadError::Unavailable);
        }
        let etag = headers
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .and_then(normalize_etag)
            .filter(|tag| *tag == expected_sha256)
            .ok_or(FsmReadError::Unavailable)?;
        let content_length = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|len| *len == expected_size_bytes)
            .ok_or(FsmReadError::Unavailable)?;
        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| valid_apk_mime(v))
            .ok_or(FsmReadError::Unavailable)?;
        Ok(FsmApkMetadata {
            content_type: content_type.to_owned(),
            filename: sanitize_apk_filename(filename),
            etag,
            size_bytes: content_length,
        })
    }

    pub async fn probe_key(
        &self,
        fsm_key: &str,
        expected_sha256: &str,
        expected_size_bytes: u64,
        filename: &str,
    ) -> Result<FsmApkMetadata, FsmReadError> {
        if !valid_fsm_media_key(fsm_key)
            || !valid_sha256_hex(expected_sha256)
            || expected_size_bytes == 0
        {
            return Err(FsmReadError::Unavailable);
        }
        // FSM GET media opens the backing Drive byte stream. Availability must
        // use the existing authenticated album index instead of opening an APK.
        // The timeout covers headers AND the bounded metadata body.
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let response = self
                .client
                .get(self.config.album_url(ANDROID_RELEASE_ALBUM))
                .bearer_auth(self.config.fsm_api_key.expose())
                .send()
                .await
                .map_err(|_| FsmReadError::Unavailable)?;
            match response.status() {
                reqwest::StatusCode::OK => {}
                reqwest::StatusCode::NOT_FOUND => return Err(FsmReadError::NotFound),
                _ => return Err(FsmReadError::Unavailable),
            }
            const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;
            if response
                .content_length()
                .is_some_and(|n| n > MAX_INDEX_BYTES as u64)
            {
                return Err(FsmReadError::Unavailable);
            }
            let mut stream = response.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream
                .try_next()
                .await
                .map_err(|_| FsmReadError::Unavailable)?
            {
                if bytes.len().saturating_add(chunk.len()) > MAX_INDEX_BYTES {
                    return Err(FsmReadError::Unavailable);
                }
                bytes.extend_from_slice(&chunk);
            }
            let body: FsmAlbumListResponse =
                serde_json::from_slice(&bytes).map_err(|_| FsmReadError::Unavailable)?;
            let mut matches = body.items.into_iter().filter(|item| item.key == fsm_key);
            let item = matches.next().ok_or(FsmReadError::NotFound)?;
            if matches.next().is_some()
                || !item.checksum_sha256.eq_ignore_ascii_case(expected_sha256)
                || item.size_bytes != expected_size_bytes
                || !valid_apk_mime(&item.content_type)
            {
                return Err(FsmReadError::Unavailable);
            }
            Ok(FsmApkMetadata {
                content_type: item.content_type,
                filename: sanitize_apk_filename(filename),
                etag: expected_sha256.to_ascii_lowercase(),
                size_bytes: item.size_bytes,
            })
        })
        .await
        .map_err(|_| FsmReadError::Unavailable)?
    }

    pub async fn stream_key(
        &self,
        fsm_key: &str,
        expected_sha256: &str,
        expected_size_bytes: u64,
        filename: &str,
    ) -> Result<FsmApkStream, FsmReadError> {
        let response = self.fetch_upstream(fsm_key).await?;
        let metadata =
            Self::inspect_headers(&response, expected_sha256, expected_size_bytes, filename)?;
        let stream = response.bytes_stream().map_err(io::Error::other);
        Ok(FsmApkStream {
            metadata,
            body: Body::from_stream(stream),
        })
    }

    async fn find_album_item(
        &self,
        sha256: &str,
        size_bytes: u64,
    ) -> Result<Option<FsmUploadedApk>, FsmWriteError> {
        let response = self
            .client
            .get(self.config.album_url(ANDROID_RELEASE_ALBUM))
            .bearer_auth(self.config.fsm_api_key.expose())
            .send()
            .await
            .map_err(|_| FsmWriteError::Unavailable)?;
        if !response.status().is_success() {
            return Err(FsmWriteError::Unavailable);
        }
        let body: FsmAlbumListResponse = response
            .json()
            .await
            .map_err(|_| FsmWriteError::Unavailable)?;
        let mut matches = body.items.into_iter().filter(|item| {
            item.checksum_sha256.eq_ignore_ascii_case(sha256)
                && item.size_bytes == size_bytes
                && valid_apk_mime(&item.content_type)
                && valid_fsm_media_key(&item.key)
        });
        let Some(item) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(FsmWriteError::Unavailable);
        }
        Ok(Some(FsmUploadedApk {
            key: item.key,
            filename: sanitize_apk_filename(&item.filename),
            sha256: item.checksum_sha256.to_ascii_lowercase(),
            size_bytes: item.size_bytes,
        }))
    }

    pub async fn upload_apk(
        &self,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<(FsmUploadedApk, bool), FsmWriteError> {
        let safe_name = sanitize_apk_filename(filename);
        let size_bytes = bytes.len() as u64;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        if let Some(existing) = self.find_album_item(&sha256, size_bytes).await? {
            return Ok((existing, false));
        }

        let file_part = reqwest::multipart::Part::bytes(bytes)
            .file_name(safe_name.clone())
            .mime_str(EXPECTED_APK_MIME)
            .map_err(|_| FsmWriteError::Unavailable)?;
        let form = reqwest::multipart::Form::new()
            .text("album", ANDROID_RELEASE_ALBUM)
            .text("force", "false")
            .part("file", file_part);
        let response = self
            .client
            .post(self.config.upload_url())
            .bearer_auth(self.config.fsm_api_key.expose())
            .multipart(form)
            .send()
            .await
            .map_err(|_| FsmWriteError::Unavailable)?;
        if response.status().is_success() {
            if let Ok(parsed) = response.json::<FsmMediaUploadResponse>().await
                && let Some(key) = parsed.key
                && valid_fsm_media_key(&key)
                && parsed
                    .checksum_sha256
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&sha256))
                && parsed.size_bytes == Some(size_bytes)
            {
                return Ok((
                    FsmUploadedApk {
                        key,
                        filename: parsed
                            .filename
                            .as_deref()
                            .map(sanitize_apk_filename)
                            .unwrap_or(safe_name),
                        sha256,
                        size_bytes,
                    },
                    true,
                ));
            }
        } else if response.status() != reqwest::StatusCode::CONFLICT {
            return Err(FsmWriteError::Unavailable);
        }

        self.find_album_item(&sha256, size_bytes)
            .await?
            .map(|item| (item, false))
            .ok_or(FsmWriteError::Unavailable)
    }

    pub async fn delete_media(&self, fsm_key: &str) -> Result<(), FsmWriteError> {
        let Ok(url) = self.config.media_url_for_key(fsm_key) else {
            return Ok(());
        };
        let response = self
            .client
            .delete(url)
            .bearer_auth(self.config.fsm_api_key.expose())
            .send()
            .await
            .map_err(|_| FsmWriteError::Unavailable)?;
        if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(FsmWriteError::Unavailable)
        }
    }
}

#[derive(Clone)]
pub struct FsmApkClient {
    media: FsmMediaClient,
    config: AndroidApkReleaseConfig,
}

impl FsmApkClient {
    pub fn new(config: AndroidApkReleaseConfig) -> Self {
        let media = FsmMediaClient::new(FsmServiceConfig {
            fsm_url: config.fsm_url.clone(),
            fsm_app_name: config.fsm_app_name.clone(),
            fsm_api_key: config.fsm_api_key.clone(),
            timeout: config.timeout,
        });
        Self { media, config }
    }

    pub fn release_config(&self) -> &AndroidApkReleaseConfig {
        &self.config
    }

    /// Inspects the authenticated bounded album index without opening an APK stream.
    pub async fn probe(&self) -> Result<FsmApkMetadata, FsmReadError> {
        self.media
            .probe_key(
                &self.config.apk_fsm_key,
                &self.config.expected_sha256,
                self.config.expected_size_bytes,
                &self.config.filename,
            )
            .await
    }

    /// Opens an authenticated FSM byte stream after trusted header metadata verification.
    pub async fn stream(&self) -> Result<FsmApkStream, FsmReadError> {
        self.media
            .stream_key(
                &self.config.apk_fsm_key,
                &self.config.expected_sha256,
                self.config.expected_size_bytes,
                &self.config.filename,
            )
            .await
    }
}
