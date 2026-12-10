use crate::{
    core::process_numbers::{self, ProcessNumber},
    dal::{local::chats::Chats, remote::cache::RedisCache},
    domain::models::settings::{UserChatDefaults, UserChatDefaultsPatch},
};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use uuid::Uuid;

const RECENT_EVENT_LIMIT: usize = 64;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UserSyncEventKind {
    ChatDeleted {
        session_id: Uuid,
    },
    SettingsUpdated {
        scope: String,
        session_id: Option<Uuid>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct UserSyncEvent {
    pub id: u64,
    #[serde(skip_serializing)]
    pub user_id: String,
    #[serde(flatten)]
    pub kind: UserSyncEventKind,
}

#[derive(Default)]
struct SyncState {
    next_id: u64,
    recent: VecDeque<UserSyncEvent>,
}

/// Real-time per-user synchronization hub for deletion and settings updates.
#[derive(Clone)]
pub struct UserSyncHub {
    chats: Chats,
    config: crate::core::config::Config,
    cache: Option<RedisCache>,
    sender: broadcast::Sender<UserSyncEvent>,
    state: Arc<Mutex<SyncState>>,
}

impl UserSyncHub {
    pub fn new(chats: Chats, cache: Option<RedisCache>) -> Self {
        let (sender, _) = broadcast::channel(128);
        Self {
            chats,
            config: crate::core::config::Config::default(),
            cache,
            sender,
            state: Arc::new(Mutex::new(SyncState::default())),
        }
    }

    pub fn with_model_config(mut self, config: crate::core::config::Config) -> Self {
        self.config = config;
        self
    }

    pub fn cache(&self) -> Option<&RedisCache> {
        self.cache.as_ref()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<UserSyncEvent> {
        self.sender.subscribe()
    }

    pub fn publish(&self, user_id: &str, kind: UserSyncEventKind) -> UserSyncEvent {
        let event = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.next_id = guard.next_id.saturating_add(1);
            let event = UserSyncEvent {
                id: guard.next_id,
                user_id: user_id.to_owned(),
                kind,
            };
            if guard.recent.len() >= RECENT_EVENT_LIMIT {
                guard.recent.pop_front();
            }
            guard.recent.push_back(event.clone());
            event
        };
        let _ = self.sender.send(event.clone());
        event
    }

    pub fn replay_after(&self, user_id: &str, after_id: Option<u64>) -> Vec<UserSyncEvent> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let min_id = after_id.unwrap_or(0);
        guard
            .recent
            .iter()
            .filter(|event| event.user_id == user_id && event.id > min_id)
            .cloned()
            .collect()
    }

    pub async fn get_defaults(&self, user_id: &str) -> Result<UserChatDefaults, ProcessNumber> {
        self.chats
            .user_defaults(user_id)
            .await
            .map_err(|_| process_numbers::HISTORY_FAILED)
    }

    pub async fn patch_defaults(
        &self,
        user_id: &str,
        patch: &UserChatDefaultsPatch,
    ) -> Result<UserChatDefaults, ProcessNumber> {
        if let Some(Some(id)) = patch.model_id.as_ref() {
            if !crate::domain::models::provider::valid_model_id(id) {
                return Err(process_numbers::INVALID_DATA);
            }
            let found = if id.starts_with("openrouter:") {
                crate::dal::remote::openrouter::catalog(&self.config)
                    .await
                    .map_err(|_| process_numbers::PROVIDER_UNAVAILABLE)?
                    .iter()
                    .any(|model| model.id == *id)
            } else {
                crate::domain::models::model_catalog::ModelsData::from(&self.config)
                    .models
                    .iter()
                    .any(|model| model.id == id)
            };
            if !found {
                return Err(process_numbers::PROVIDER_MODEL);
            }
        }
        let updated = self
            .chats
            .upsert_user_defaults(user_id, patch)
            .await
            .map_err(|_| process_numbers::HISTORY_FAILED)?;
        self.publish(
            user_id,
            UserSyncEventKind::SettingsUpdated {
                scope: "defaults".into(),
                session_id: None,
            },
        );
        Ok(updated)
    }
}
