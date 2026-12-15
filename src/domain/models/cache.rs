use std::{num::NonZeroU64, time::Duration};
#[derive(Debug, Clone)]
pub enum CacheKey {
    History(String),
    TemporaryChat(String),
    Events(String),
    Usage {
        user: String,
        hour: String,
    },
    Timing(String),
    Loyalty(String),
    WaitQueue(String),
    /// Memory overview of one app user (#121).
    MemoryOverview {
        app: String,
        user: String,
    },
    /// Active remote CLI presence lease (#132).
    RemoteCliPresence(String),
    /// Remote CLI command fan-out channel (#132).
    RemoteCliCliChannel(String),
    /// Remote CLI controller event fan-out channel (#132).
    RemoteCliCtrlChannel(String),
    /// Shared research rate-limit counter (#128).
    ResearchLimit(String),
    /// Shared research host/provider cooldown (#128).
    ResearchCooldown(String),
    /// Cached conditional web page metadata and body (#128).
    ResearchPageCache(String),
    /// Active conversation per-file manifest (#147).
    ChatFilesManifest(String),
    /// User-scoped realtime sync stream key (#147/#148).
    UserSync(String),
}
impl CacheKey {
    pub fn name(&self) -> String {
        match self {
            Self::History(id) => format!("cortex:chat:{id}:history"),
            Self::TemporaryChat(id) => format!("cortex:temp:{id}"),
            Self::Events(id) => format!("cortex:output:{id}:events"),
            Self::Usage { user, hour } => format!("cortex:usage:{user}:{hour}"),
            Self::Timing(kind) => format!("cortex:timing:{kind}"),
            Self::Loyalty(user) => format!("cortex:loyalty:{user}"),
            Self::WaitQueue(queue) => format!("cortex:queue:{queue}"),
            Self::MemoryOverview { app, user } => {
                format!("cortex:memory_overview:{app}:{user}")
            }
            Self::RemoteCliPresence(id) => format!("cortex:remote_cli:presence:{id}"),
            Self::RemoteCliCliChannel(id) => format!("cortex:remote_cli:cli:{id}"),
            Self::RemoteCliCtrlChannel(id) => format!("cortex:remote_cli:ctrl:{id}"),
            Self::ResearchLimit(scope) => format!("cortex:research:limit:{scope}"),
            Self::ResearchCooldown(scope) => format!("cortex:research:cooldown:{scope}"),
            Self::ResearchPageCache(key) => format!("cortex:research:page:{key}"),
            Self::ChatFilesManifest(id) => format!("cortex:chat:{id}:files"),
            Self::UserSync(user) => format!("cortex:user:{user}:sync"),
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub struct Lifetime(NonZeroU64);
impl Lifetime {
    pub fn new(duration: Duration) -> Result<Self, CacheError> {
        let millis = u64::try_from(duration.as_millis())
            .ok()
            .filter(|n| *n <= i64::MAX as u64)
            .and_then(NonZeroU64::new)
            .ok_or(CacheError::InvalidLifetime)?;
        Ok(Self(millis))
    }
    pub fn milliseconds(self) -> u64 {
        self.0.get()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheError {
    Unavailable,
    InvalidLifetime,
}
