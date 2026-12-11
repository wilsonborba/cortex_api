use crate::{
    core::config::Config,
    dal::{local::chats::Chats, remote::cache::RedisCache},
    domain::models::{
        cache::{CacheError, CacheKey, Lifetime},
        history::*,
        storage::{AppUser, StorageError},
    },
};
use uuid::Uuid;
#[derive(Clone)]
pub struct History {
    repo: Chats,
    cache: RedisCache,
    limit: usize,
    lifetime: Lifetime,
    compactions: Option<crate::dal::local::history_summaries::HistorySummaries>,
}
impl History {
    pub fn new(repo: Chats, cache: RedisCache, config: &Config) -> Result<Self, CacheError> {
        Ok(Self {
            repo,
            cache,
            limit: config.history_cache_exchanges,
            lifetime: Lifetime::new(config.history_cache_ttl)?,
            compactions: None,
        })
    }
    pub fn with_compaction_documents(
        mut self,
        documents: crate::dal::local::remote_documents::RemoteDocuments,
    ) -> Self {
        self.compactions = Some(crate::dal::local::history_summaries::HistorySummaries {
            chats: self.repo.clone(),
            documents,
        });
        self
    }
    pub fn compactions(&self) -> Option<&crate::dal::local::history_summaries::HistorySummaries> {
        self.compactions.as_ref()
    }
    pub fn execution_ledgers(
        &self,
    ) -> Option<crate::dal::local::execution_ledgers::ExecutionLedgers> {
        self.compactions.as_ref().map(|compactions| {
            crate::dal::local::execution_ledgers::ExecutionLedgers {
                chats: compactions.chats.clone(),
                documents: compactions.documents.clone(),
            }
        })
    }
    pub async fn recent(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<Vec<HistoryExchange>, StorageError> {
        Ok(self.recent_with_count(scope, session).await?.exchanges)
    }
    pub async fn recent_with_count(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<RecentHistory, StorageError> {
        // Always check SQL ownership and the immutable-completion count first.
        // A slow old cache write cannot hide a more recent completed exchange.
        let count = self
            .repo
            .history_head(scope, session)
            .await?
            .ok_or(StorageError::NotFound)?;
        let key = CacheKey::History(session.to_string());
        if let Ok(Some(value)) = self.cache.get(&key).await
            && let Ok(cached) = serde_json::from_value::<CachedHistory>(value)
            && cached.session_id == session
            && cached.app_id == scope.app_id
            && cached.user_id == scope.user_id
            && cached.completed_count == count
            && cached.exchanges.len() <= self.limit
        {
            return Ok(RecentHistory {
                completed_count: count as u64,
                exchanges: cached.exchanges,
            });
        }
        let exchanges = self.repo.recent_history(scope, session, self.limit).await?;
        let cached = CachedHistory {
            session_id: session,
            app_id: scope.app_id.clone(),
            user_id: scope.user_id.clone(),
            completed_count: count,
            exchanges: exchanges.clone(),
        };
        let _ = self
            .cache
            .put(
                &key,
                &serde_json::to_value(cached).expect("history serializes"),
                self.lifetime,
            )
            .await;
        Ok(RecentHistory {
            completed_count: count as u64,
            exchanges,
        })
    }
    pub async fn files(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<Vec<ChatFile>, StorageError> {
        self.repo
            .history_head(scope, session)
            .await?
            .ok_or(StorageError::NotFound)?;
        self.repo.all_chat_files(scope, session).await
    }
    pub async fn save(&self, scope: &AppUser, output: &FinishedOutput) -> Result<(), StorageError> {
        self.repo.finish_output(scope, output).await?;
        let _ = self
            .cache
            .remove(&CacheKey::History(output.session_id.to_string()))
            .await;
        // Cache faults never undo the permanent SQL answer.
        let _ = self.recent(scope, output.session_id).await;
        Ok(())
    }

    pub fn cache(&self) -> &RedisCache {
        &self.cache
    }

    pub async fn load_file_manifest(
        &self,
        session: Uuid,
    ) -> Option<crate::domain::models::harness::SessionFileManifest> {
        let key = CacheKey::ChatFilesManifest(session.to_string());
        let value = self.cache.get(&key).await.ok().flatten()?;
        serde_json::from_value(value).ok().filter(
            |m: &crate::domain::models::harness::SessionFileManifest| m.session_id == session,
        )
    }

    pub async fn save_file_manifest(
        &self,
        manifest: &crate::domain::models::harness::SessionFileManifest,
    ) {
        let key = CacheKey::ChatFilesManifest(manifest.session_id.to_string());
        if let Ok(value) = serde_json::to_value(manifest) {
            let _ = self.cache.put(&key, &value, self.lifetime).await;
        }
    }

    pub async fn clear_chat_caches(&self, sessions: &[Uuid]) {
        for session in sessions {
            let id = session.to_string();
            let _ = self.cache.remove(&CacheKey::History(id.clone())).await;
            let _ = self.cache.remove(&CacheKey::ChatFilesManifest(id)).await;
        }
    }
}
