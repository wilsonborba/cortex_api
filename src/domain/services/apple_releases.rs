use crate::dal::{
    local::apple_releases::{AppleRelease, AppleReleaseSource},
    remote::{
        apple_artifacts::{AppleArtifactError, AppleArtifacts},
        fsm::FsmServiceConfig,
    },
};
use std::sync::Arc;

#[derive(Clone)]
pub struct AppleReleaseReader {
    source: AppleReleaseSource,
    artifacts: Option<AppleArtifacts>,
}
impl AppleReleaseReader {
    pub fn from_env() -> Self {
        Self::new(AppleReleaseSource::from_env(), FsmServiceConfig::from_env())
    }
    pub fn new(source: AppleReleaseSource, fsm: Option<FsmServiceConfig>) -> Self {
        Self {
            source,
            artifacts: fsm.and_then(AppleArtifacts::new),
        }
    }
    pub fn release(&self, platform: &str) -> Result<Option<&AppleRelease>, AppleArtifactError> {
        match &self.source {
            AppleReleaseSource::Unconfigured => Ok(None),
            AppleReleaseSource::Invalid => Err(AppleArtifactError),
            AppleReleaseSource::Configured(releases) => Ok(releases.get(platform)),
        }
    }
    pub async fn ready(&self, release: &AppleRelease) -> bool {
        match release {
            AppleRelease::Ios(_) => true,
            AppleRelease::MacosArm64(r) | AppleRelease::MacosX64(r) => match &self.artifacts {
                Some(artifacts) => artifacts.ready(r).await,
                None => false,
            },
        }
    }
    pub async fn bytes(
        &self,
        release: &AppleRelease,
    ) -> Result<axum::body::Body, AppleArtifactError> {
        let release = match release {
            AppleRelease::MacosArm64(r) | AppleRelease::MacosX64(r) => r,
            _ => return Err(AppleArtifactError),
        };
        self.artifacts
            .as_ref()
            .ok_or(AppleArtifactError)?
            .stream(Arc::new(release.clone()))
            .await
    }
}
