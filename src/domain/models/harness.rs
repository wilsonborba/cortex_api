use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Compact per-file descriptor persisted in Redis session manifest cache.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileManifestEntry {
    pub file_id: String,
    pub memory_id: String,
    pub filename: String,
    pub content_type: String,
    pub summary: String,
    pub chunk_count: u32,
    pub has_image: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionFileManifest {
    pub session_id: Uuid,
    pub files: Vec<FileManifestEntry>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileArtifactChunk {
    pub index: u32,
    pub label: String,
    pub text: String,
}

/// Derived chunk artifact stored in CouchDB (`file_artifacts` schema v1).
/// Raw binary uploads remain in FSM; conversation recall stays separated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileArtifactDocument {
    pub schema_version: u32,
    pub session_id: String,
    pub file_id: String,
    pub filename: String,
    pub content_type: String,
    pub summary: String,
    pub chunks: Vec<FileArtifactChunk>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow, PartialEq, Eq)]
pub struct HarnessPlanRecord {
    pub plan_id: Uuid,
    pub session_id: Uuid,
    pub user_id: String,
    pub effort: String,
    pub status: String,
    pub goal: String,
    pub current_stage: String,
    pub verification_status: String,
    pub critic_status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow, PartialEq, Eq)]
pub struct HarnessSubtaskRecord {
    pub subtask_id: Uuid,
    pub plan_id: Uuid,
    pub step_order: i32,
    pub kind: String,
    pub status: String,
    pub target_ref: String,
    pub summary: String,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
