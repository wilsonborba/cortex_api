//! Domain service for Cortex Android APK releases:
//! coordinates FSM media storage with PostgreSQL + CouchDB release records.
use crate::dal::{
    local::android_releases::{
        AndroidReleaseRecord, AndroidReleaseStore, NewAndroidRelease, ReleaseStoreError,
        UpdateAndroidRelease,
    },
    remote::fsm::{
        FsmApkMetadata, FsmApkStream, FsmMediaClient, FsmReadError, FsmServiceConfig,
        sanitize_apk_filename,
    },
};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct CreateAndroidReleaseInput {
    pub version: String,
    pub filename: Option<String>,
    pub bytes: Vec<u8>,
    pub activate: bool,
    pub version_code: Option<u64>,
    pub min_sdk: Option<u64>,
    pub release_notes: Option<String>,
    pub channel: Option<String>,
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AndroidReleaseServiceError {
    InvalidData,
    NotFound,
    Conflict,
    Unavailable,
}

impl From<ReleaseStoreError> for AndroidReleaseServiceError {
    fn from(value: ReleaseStoreError) -> Self {
        match value {
            ReleaseStoreError::NotFound => Self::NotFound,
            ReleaseStoreError::Conflict => Self::Conflict,
            ReleaseStoreError::InvalidData => Self::InvalidData,
            ReleaseStoreError::Unavailable => Self::Unavailable,
        }
    }
}

impl From<FsmReadError> for AndroidReleaseServiceError {
    fn from(value: FsmReadError) -> Self {
        match value {
            FsmReadError::NotFound => Self::NotFound,
            FsmReadError::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(Clone)]
pub struct AndroidReleaseService {
    store: AndroidReleaseStore,
    fsm: Option<FsmMediaClient>,
    github_release_api_url: Option<String>,
}

impl AndroidReleaseService {
    pub fn new(store: AndroidReleaseStore, fsm_config: Option<FsmServiceConfig>) -> Self {
        Self {
            store,
            fsm: fsm_config.map(FsmMediaClient::new),
            github_release_api_url: None,
        }
    }

    pub fn with_github_release_api_url(mut self, api_url: impl Into<String>) -> Self {
        let trimmed = api_url.into().trim().to_owned();
        self.github_release_api_url = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub fn github_release_api_url(&self) -> Option<&str> {
        self.github_release_api_url.as_deref()
    }

    pub fn store(&self) -> &AndroidReleaseStore {
        &self.store
    }

    pub fn validate_version(raw: &str) -> Result<String, AndroidReleaseServiceError> {
        let trimmed = raw.trim().trim_start_matches('v').trim();
        if trimmed.is_empty()
            || trimmed.len() > 64
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        {
            return Err(AndroidReleaseServiceError::InvalidData);
        }
        Ok(trimmed.to_owned())
    }

    pub fn validate_optional_channel(
        raw: Option<String>,
    ) -> Result<Option<String>, AndroidReleaseServiceError> {
        let Some(raw) = raw else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed.len() > 32
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(AndroidReleaseServiceError::InvalidData);
        }
        Ok(Some(trimmed.to_owned()))
    }

    pub fn validate_optional_notes(
        raw: Option<String>,
    ) -> Result<Option<String>, AndroidReleaseServiceError> {
        let Some(raw) = raw else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed.len() > 8192 {
            return Err(AndroidReleaseServiceError::InvalidData);
        }
        Ok(Some(trimmed.to_owned()))
    }

    fn validate_apk_bytes(bytes: &[u8]) -> Result<(), AndroidReleaseServiceError> {
        // Every APK is a ZIP archive starting with local file header PK\x03\x04.
        if bytes.len() < 4 || &bytes[..4] != b"PK\x03\x04" {
            return Err(AndroidReleaseServiceError::InvalidData);
        }
        Ok(())
    }

    fn require_fsm(&self) -> Result<&FsmMediaClient, AndroidReleaseServiceError> {
        self.fsm
            .as_ref()
            .ok_or(AndroidReleaseServiceError::Unavailable)
    }

    pub async fn create(
        &self,
        input: CreateAndroidReleaseInput,
    ) -> Result<AndroidReleaseRecord, AndroidReleaseServiceError> {
        let version = Self::validate_version(&input.version)?;
        Self::validate_apk_bytes(&input.bytes)?;
        let channel = Self::validate_optional_channel(input.channel)?;
        let release_notes = Self::validate_optional_notes(input.release_notes)?;
        if self.store.version_exists(&version).await? {
            return Err(AndroidReleaseServiceError::Conflict);
        }
        let fsm = self.require_fsm()?;
        let requested_name = input
            .filename
            .as_deref()
            .map(sanitize_apk_filename)
            .unwrap_or_else(|| format!("cortex-android-{version}.apk"));
        let (uploaded, newly_created) = fsm
            .upload_apk(&requested_name, input.bytes)
            .await
            .map_err(|_| AndroidReleaseServiceError::Unavailable)?;

        let created = self
            .store
            .create(NewAndroidRelease {
                version,
                filename: requested_name,
                sha256: uploaded.sha256,
                size_bytes: uploaded.size_bytes,
                fsm_key: uploaded.key.clone(),
                is_active: input.activate,
                version_code: input.version_code,
                min_sdk: input.min_sdk,
                release_notes,
                channel,
                created_by: input.created_by,
            })
            .await;

        match created {
            Ok(record) => Ok(record),
            Err(err) => {
                if newly_created {
                    let _ = fsm.delete_media(&uploaded.key).await;
                }
                Err(err.into())
            }
        }
    }

    pub async fn list(&self) -> Result<Vec<AndroidReleaseRecord>, AndroidReleaseServiceError> {
        self.store.list().await.map_err(Into::into)
    }

    pub async fn get(
        &self,
        release_id: Uuid,
    ) -> Result<AndroidReleaseRecord, AndroidReleaseServiceError> {
        self.store.get(release_id).await.map_err(Into::into)
    }

    pub async fn update(
        &self,
        release_id: Uuid,
        patch: UpdateAndroidRelease,
    ) -> Result<AndroidReleaseRecord, AndroidReleaseServiceError> {
        let version = patch
            .version
            .map(|v| Self::validate_version(&v))
            .transpose()?;
        let filename = patch.filename.map(|f| sanitize_apk_filename(&f));
        let channel = match patch.channel {
            Some(opt) => Some(Self::validate_optional_channel(opt)?),
            None => None,
        };
        let release_notes = match patch.release_notes {
            Some(opt) => Some(Self::validate_optional_notes(opt)?),
            None => None,
        };
        self.store
            .update(
                release_id,
                UpdateAndroidRelease {
                    version,
                    filename,
                    is_active: patch.is_active,
                    version_code: patch.version_code,
                    min_sdk: patch.min_sdk,
                    release_notes,
                    channel,
                },
            )
            .await
            .map_err(Into::into)
    }

    pub async fn delete(&self, release_id: Uuid) -> Result<(), AndroidReleaseServiceError> {
        let (fsm_key, unreferenced) = self.store.delete(release_id).await?;
        if unreferenced && let Some(fsm) = &self.fsm {
            let _ = fsm.delete_media(&fsm_key).await;
        }
        Ok(())
    }

    pub async fn active_availability(
        &self,
    ) -> Result<Option<(AndroidReleaseRecord, FsmApkMetadata)>, AndroidReleaseServiceError> {
        let Some(record) = self.store.get_active().await? else {
            return Ok(None);
        };
        let fsm = self.require_fsm()?;
        match fsm
            .probe_key(
                &record.fsm_key,
                &record.sha256,
                record.size_bytes,
                &record.filename,
            )
            .await
        {
            Ok(meta) => Ok(Some((record, meta))),
            Err(FsmReadError::NotFound) => Ok(None),
            Err(FsmReadError::Unavailable) => Err(AndroidReleaseServiceError::Unavailable),
        }
    }

    pub async fn active_stream(&self) -> Result<FsmApkStream, AndroidReleaseServiceError> {
        let record = self
            .store
            .get_active()
            .await?
            .ok_or(AndroidReleaseServiceError::NotFound)?;
        let fsm = self.require_fsm()?;
        fsm.stream_key(
            &record.fsm_key,
            &record.sha256,
            record.size_bytes,
            &record.filename,
        )
        .await
        .map_err(Into::into)
    }
}
