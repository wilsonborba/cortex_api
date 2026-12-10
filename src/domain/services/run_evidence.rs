use crate::{
    dal::remote::runs::{RunStore, RunStoreError},
    domain::models::{
        pipeline::PipelineResult,
        run_evidence::RunIdentity,
        run_record::{RunCounts, RunRecord},
    },
};
use std::sync::Arc;
#[derive(Clone)]
pub struct RunEvidence {
    store: Arc<RunStore>,
    provider_usage: Option<crate::dal::local::provider_usage::ProviderUsage>,
}
impl RunEvidence {
    pub fn new(store: Arc<RunStore>) -> Self {
        Self {
            store,
            provider_usage: None,
        }
    }
    pub fn with_provider_usage(mut self, pool: sqlx::PgPool) -> Self {
        self.provider_usage = Some(crate::dal::local::provider_usage::ProviderUsage { pool });
        self
    }
    /// Save orchestration uses the same path for permanent and temporary outputs.
    /// Only typed metadata is copied; stage data and source text are never read.
    pub async fn save<T>(
        &self,
        identity: RunIdentity,
        result: &PipelineResult<T>,
        counts: RunCounts,
        total_ms: u64,
    ) -> Result<(), RunStoreError> {
        let last = result.stages.last().ok_or(RunStoreError::InvalidRecord)?;
        let record = RunRecord {
            session_id: identity.session_id,
            output_id: identity.output_id,
            app_id: identity.app_id,
            user_id: identity.user_id,
            created_at: identity.created_at,
            mode: identity.mode,
            total_ms,
            stages: result.stages.iter().map(|s| s.record()).collect(),
            calls: last.output.calls.clone(),
            counts,
        };
        if let Some(usage) = self.provider_usage.as_ref() {
            usage.save(&record).await?;
        } else if record
            .calls
            .iter()
            .any(|call| call.model.starts_with("openrouter:"))
        {
            return Err(RunStoreError::InvalidRecord);
        }
        self.store.put(&record).await
    }
    pub async fn get_many(&self, ids: &[uuid::Uuid]) -> Result<Vec<RunRecord>, RunStoreError> {
        let mut records = self.store.get_many(ids).await?;
        if let Some(usage) = self.provider_usage.as_ref() {
            usage.enrich(&mut records).await?;
        }
        Ok(records)
    }
}
