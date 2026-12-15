//! Read only Cortex-scoped FSM media. No redirects or ambient proxy credentials.
use crate::dal::{
    local::apple_releases::MacRelease,
    remote::fsm::{FsmServiceConfig, normalize_etag},
};
use axum::body::{Body, Bytes};
use sha2::{Digest, Sha256};
use std::{io, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug)]
pub struct AppleArtifactError;

#[derive(Clone)]
pub struct AppleArtifacts {
    config: FsmServiceConfig,
    http: reqwest::Client,
}
impl AppleArtifacts {
    pub fn new(config: FsmServiceConfig) -> Option<Self> {
        Some(Self {
            config,
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .build()
                .ok()?,
        })
    }
    fn request(
        &self,
        method: reqwest::Method,
        release: &MacRelease,
    ) -> Result<reqwest::RequestBuilder, AppleArtifactError> {
        let url = self
            .config
            .media_url_for_key(&release.fsm_key)
            .map_err(|_| AppleArtifactError)?;
        Ok(self
            .http
            .request(method, url)
            .bearer_auth(self.config.fsm_api_key.expose()))
    }
    fn metadata(response: &reqwest::Response, release: &MacRelease) -> bool {
        response.status().is_success()
            && response
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                == Some(release.size_bytes)
            && response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .and_then(normalize_etag)
                .is_some_and(|hash| hash == release.sha256)
            && response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/zip"))
    }
    pub async fn ready(&self, release: &MacRelease) -> bool {
        let Ok(request) = self.request(reqwest::Method::HEAD, release) else {
            return false;
        };
        request
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .is_ok_and(|response| Self::metadata(&response, release))
    }
    pub async fn stream(&self, release: Arc<MacRelease>) -> Result<Body, AppleArtifactError> {
        let response = self
            .request(reqwest::Method::GET, &release)?
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|_| AppleArtifactError)?;
        if !Self::metadata(&response, &release) {
            return Err(AppleArtifactError);
        }
        struct State {
            response: reqwest::Response,
            release: Arc<MacRelease>,
            received: u64,
            hash: Sha256,
            done: bool,
        }
        let state = State {
            response,
            release,
            received: 0,
            hash: Sha256::new(),
            done: false,
        };
        let stream = futures_util::stream::try_unfold(state, |mut state| async move {
            if state.done {
                return Ok(None);
            }
            let fail = || io::Error::other("Artifact integrity verification failed");
            let chunk: Bytes = loop {
                match state.response.chunk().await.map_err(|_| fail())? {
                    Some(bytes) if !bytes.is_empty() => break bytes,
                    Some(_) => continue,
                    None => return Err(fail()),
                }
            };
            state.received = state
                .received
                .checked_add(chunk.len() as u64)
                .ok_or_else(fail)?;
            if state.received > state.release.size_bytes {
                return Err(fail());
            }
            state.hash.update(&chunk);
            if state.received == state.release.size_bytes {
                // Withhold final bytes until both digest and actual EOF prove
                // completeness, including corrupt/oversized terminal chunks.
                while let Some(extra) = state.response.chunk().await.map_err(|_| fail())? {
                    if !extra.is_empty() {
                        return Err(fail());
                    }
                }
                if format!("{:x}", state.hash.clone().finalize()) != state.release.sha256 {
                    return Err(fail());
                }
                state.done = true;
            }
            Ok(Some((chunk, state)))
        });
        Ok(Body::from_stream(stream))
    }
}
