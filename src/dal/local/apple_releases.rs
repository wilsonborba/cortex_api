//! Explicit operator release-source. No discovery, activation or runtime writes.
use serde::Deserialize;
use std::io::Read;
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppleReleaseManifest {
    pub schema_version: u32,
    pub releases: Vec<AppleRelease>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "platform", rename_all = "kebab-case", deny_unknown_fields)]
pub enum AppleRelease {
    MacosArm64(MacRelease),
    MacosX64(MacRelease),
    Ios(IosRelease),
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacRelease {
    pub version: String,
    pub build_number: u64,
    pub filename: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub fsm_key: String,
    pub architectures: Vec<String>,
    pub signing_team_id: String,
    pub signing_identity_sha256: String,
    pub notarization_id: uuid::Uuid,
    pub readiness_receipt_sha256: String,
    pub minimum_os_version: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IosRelease {
    pub version: String,
    pub build_number: u64,
    pub install_url: String,
    pub channel: IosChannel,
    pub readiness_receipt_sha256: String,
    pub verified_at: chrono::DateTime<chrono::Utc>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IosChannel {
    AppStore,
    Testflight,
}

#[derive(Clone, Default)]
pub enum AppleReleaseSource {
    #[default]
    Unconfigured,
    Invalid,
    Configured(BTreeMap<String, AppleRelease>),
}
fn version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}
fn sha(value: &str) -> bool {
    crate::dal::remote::fsm::valid_sha256_hex(value)
}
impl AppleReleaseManifest {
    pub fn validate(self) -> Option<BTreeMap<String, AppleRelease>> {
        if self.schema_version != 1 || self.releases.len() > 3 {
            return None;
        }
        let mut result = BTreeMap::new();
        for release in self.releases {
            let platform = match &release {
                AppleRelease::MacosArm64(r) | AppleRelease::MacosX64(r) => {
                    let platform = if matches!(&release, AppleRelease::MacosArm64(_)) {
                        "macos-arm64"
                    } else {
                        "macos-x64"
                    };
                    let required = if platform == "macos-arm64" {
                        "arm64"
                    } else {
                        "x86_64"
                    };
                    if !version(&r.version)
                        || r.build_number == 0
                        || r.size_bytes == 0
                        || r.size_bytes > 2 * 1024 * 1024 * 1024
                        || !sha(&r.sha256)
                        || !sha(&r.signing_identity_sha256)
                        || !sha(&r.readiness_receipt_sha256)
                        || !crate::dal::remote::fsm::valid_fsm_media_key(&r.fsm_key)
                        || r.filename.len() > 128
                        || !r.filename.ends_with(".zip")
                        || r.filename.starts_with('.')
                        || !r
                            .filename
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                        || r.signing_team_id.len() != 10
                        || !r
                            .signing_team_id
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                        || r.notarization_id.is_nil()
                        || !version(&r.minimum_os_version)
                        || !r.architectures.iter().any(|a| a == required)
                        || r.architectures.is_empty()
                        || r.architectures.len() > 2
                        || r.architectures
                            .iter()
                            .any(|a| a != "arm64" && a != "x86_64")
                    {
                        return None;
                    }
                    platform
                }
                AppleRelease::Ios(r) => {
                    let url = url::Url::parse(&r.install_url).ok()?;
                    let approved = match r.channel {
                        IosChannel::AppStore => {
                            url.host_str() == Some("apps.apple.com")
                                && url.path().split('/').any(|part| {
                                    part.starts_with("id")
                                        && part.len() > 2
                                        && part[2..].bytes().all(|b| b.is_ascii_digit())
                                })
                        }
                        IosChannel::Testflight => {
                            url.host_str() == Some("testflight.apple.com")
                                && url.path().strip_prefix("/join/").is_some_and(|code| {
                                    code.len() == 8
                                        && code.bytes().all(|b| b.is_ascii_alphanumeric())
                                })
                        }
                    };
                    if !approved
                        || url.scheme() != "https"
                        || !url.username().is_empty()
                        || url.password().is_some()
                        || url.port().is_some()
                        || url.query().is_some()
                        || url.fragment().is_some()
                        || !version(&r.version)
                        || r.build_number == 0
                        || !sha(&r.readiness_receipt_sha256)
                        || r.verified_at > chrono::Utc::now()
                    {
                        return None;
                    }
                    "ios"
                }
            };
            if result.insert(platform.into(), release).is_some() {
                return None;
            }
        }
        Some(result)
    }
}
impl AppleReleaseSource {
    pub fn from_env() -> Self {
        match std::env::var("CORTEX_APPLE_RELEASE_MANIFEST_PATH") {
            Ok(path) if !path.trim().is_empty() => Self::read(Path::new(&path)),
            _ => Self::Unconfigured,
        }
    }
    pub fn read(path: &Path) -> Self {
        let Ok(metadata) = path.symlink_metadata() else {
            return Self::Invalid;
        };
        if !metadata.is_file() || metadata.len() > 64 * 1024 {
            return Self::Invalid;
        }
        let manifest = std::fs::File::open(path)
            .ok()
            .and_then(|file| {
                let mut bytes = Vec::new();
                file.take(64 * 1024 + 1).read_to_end(&mut bytes).ok()?;
                if bytes.len() > 64 * 1024 {
                    return None;
                }
                serde_json::from_slice::<AppleReleaseManifest>(&bytes).ok()
            })
            .and_then(AppleReleaseManifest::validate);
        manifest.map(Self::Configured).unwrap_or(Self::Invalid)
    }
}
