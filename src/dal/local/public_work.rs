//! Permanent, owner/app-scoped public execution observations. PostgreSQL keeps
//! identity/order/version evidence; registered immutable payloads live in Couch.
use super::{chats::Chats, remote_documents::RemoteDocuments};
use crate::domain::models::{
    public_work::{PublicWorkPayload, VERSION},
    storage::{AppUser, StorageError},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone)]
pub struct PublicWorkStore {
    pub chats: Chats,
    pub documents: RemoteDocuments,
}

#[derive(Serialize)]
pub struct WorkRecord {
    pub event_id: Uuid,
    pub sequence: i64,
    pub call_id: Uuid,
    pub kind: String,
    pub tool_name: String,
    pub recorded_at: DateTime<Utc>,
    pub payload: PublicWorkPayload,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct WorkAction {
    pub sequence: i64,
    pub call_id: Uuid,
    pub executor_session_id: Uuid,
    pub tool_name: String,
    pub action_id: Uuid,
    pub approved: Option<bool>,
    pub answered_at: Option<DateTime<Utc>>,
    pub claimed_at: Option<DateTime<Utc>>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub proposed_at: DateTime<Utc>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct WorkChild {
    pub parent_call_id: Uuid,
    pub child_session_id: Uuid,
    pub child_output_id: Uuid,
    pub executor_session_id: Uuid,
    pub child_id: Uuid,
    pub orchestration_status: String,
    pub output_status: String,
}

#[derive(Serialize)]
pub struct WorkPage {
    pub schema_version: i32,
    pub view_only: bool,
    pub app_id: String,
    pub session_id: Uuid,
    pub output_id: Uuid,
    pub output_status: String,
    pub records: Vec<WorkRecord>,
    pub actions: Vec<WorkAction>,
    pub children: Vec<WorkChild>,
    pub children_limited: bool,
    pub next_after: Option<i64>,
    pub next_actions_after: Option<i64>,
    pub limited: bool,
    pub actions_limited: bool,
    pub legacy_proposals_limited: bool,
    pub legacy_results_unavailable: bool,
}

#[derive(sqlx::FromRow)]
struct WorkRef {
    sequence: i64,
    document_id: Uuid,
    call_id: Uuid,
    kind: String,
    tool_name: String,
    payload_digest: String,
    schema_version: i32,
    recorded_at: DateTime<Utc>,
}

fn digest(payload: &PublicWorkPayload) -> Result<String, StorageError> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(payload).map_err(|_| StorageError::Database)?)
    ))
}

impl PublicWorkStore {
    /// Same (output, call, kind) and same already-redacted payload is a retry.
    /// A changed duplicate is rejected; it cannot replace an observed result.
    pub async fn append(
        &self,
        scope: &AppUser,
        session: Uuid,
        output: Uuid,
        call: Uuid,
        kind: &str,
        tool_name: &str,
        payload: &PublicWorkPayload,
    ) -> Result<Uuid, StorageError> {
        if scope.user_id.is_empty()
            || !matches!(
                kind,
                "proposal" | "observed" | "deferred" | "delivery" | "commentary"
            )
            || tool_name.is_empty()
            || tool_name.len() > 64
            || !payload.valid()
        {
            return Err(StorageError::Database);
        }
        let hash = digest(payload)?;
        // First check ownership without reserving or creating a Couch document.
        if self
            .chats
            .output(scope, output)
            .await?
            .is_none_or(|row| row.session_id != session)
        {
            return Err(StorageError::NotFound);
        }
        let document = RemoteDocuments::reserve(&self.chats.pool)
            .await
            .map_err(|_| StorageError::Database)?;
        let mut tx = self.chats.pool.begin().await?;
        let owned: Option<Uuid> = sqlx::query_scalar(
            "SELECT o.output_id FROM chat_outputs o JOIN chats c USING(session_id)
             WHERE o.output_id=$1 AND o.session_id=$2 AND c.app_id=$3 AND c.user_id=$4 FOR UPDATE OF o"
        ).bind(output).bind(session).bind(&scope.app_id).bind(&scope.user_id).fetch_optional(&mut *tx).await?;
        if owned.is_none() {
            return Err(StorageError::NotFound);
        }
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO chat_output_work_links(document_id,output_id,call_id,kind,tool_name,payload_digest)
             VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(output_id,call_id,kind) DO NOTHING RETURNING document_id"
        ).bind(document).bind(output).bind(call).bind(kind).bind(tool_name).bind(&hash).fetch_optional(&mut *tx).await?;
        if inserted.is_none() {
            let (existing, old_hash, old_tool): (Uuid,String,String) = sqlx::query_as(
                "SELECT document_id,payload_digest,tool_name FROM chat_output_work_links WHERE output_id=$1 AND call_id=$2 AND kind=$3"
            ).bind(output).bind(call).bind(kind).fetch_one(&mut *tx).await?;
            if old_hash != hash || old_tool != tool_name {
                return Err(StorageError::Database);
            }
            return Ok(existing); // unused reservation is reclaimed by the existing cleanup queue
        }
        self.documents
            .store_public_work(&mut tx, document, payload)
            .await
            .map_err(|_| StorageError::Database)?;
        tx.commit().await?;
        Ok(document)
    }

    pub async fn page(
        &self,
        scope: &AppUser,
        session: Uuid,
        output: Uuid,
        after: i64,
        actions_after: i64,
        limit: usize,
    ) -> Result<WorkPage, StorageError> {
        let row = self
            .chats
            .output(scope, output)
            .await?
            .filter(|row| row.session_id == session)
            .ok_or(StorageError::NotFound)?;
        let mut children: Vec<WorkChild> = sqlx::query_as(
            "SELECT w.parent_call_id,o.session_id AS child_session_id,w.child_output_id,w.executor_session_id,w.child_id,w.orchestration_status,o.status AS output_status
             FROM chat_output_work_children w JOIN chat_outputs o ON o.output_id=w.child_output_id JOIN chats c ON c.session_id=o.session_id
             WHERE w.parent_output_id=$1 AND c.app_id=$2 AND c.user_id=$3 ORDER BY w.created_at,w.child_output_id LIMIT 33"
        ).bind(output).bind(&scope.app_id).bind(&scope.user_id).fetch_all(&self.chats.pool).await?;
        let children_limited = children.len() > 32;
        children.truncate(32);
        let limit = limit.clamp(1, 32);
        let references: Vec<WorkRef> = sqlx::query_as(
            "SELECT sequence,document_id,call_id,kind,tool_name,payload_digest,schema_version,recorded_at
             FROM chat_output_work_links WHERE output_id=$1 AND sequence>$2 ORDER BY sequence LIMIT $3"
        ).bind(output).bind(after.max(0)).bind((limit+1) as i64).fetch_all(&self.chats.pool).await?;
        let mut records = vec![];
        // Reserve fixed envelope/identity overhead and a third of the page for
        // operational facts so neither independent cursor can be starved.
        let mut bytes = 1024
            + serde_json::to_vec(&children)
                .map_err(|_| StorageError::Database)?
                .len();
        let mut limited = false;
        for item in references {
            if records.len() >= limit {
                limited = true;
                break;
            }
            let payload = self
                .documents
                .read_public_work(item.document_id, item.schema_version)
                .await
                .map_err(|_| StorageError::Database)?;
            if digest(&payload)? != item.payload_digest {
                return Err(StorageError::Database);
            }
            let record = WorkRecord {
                event_id: item.document_id,
                sequence: item.sequence,
                call_id: item.call_id,
                kind: item.kind,
                tool_name: item.tool_name,
                recorded_at: item.recorded_at,
                payload,
            };
            let projected = serde_json::to_vec(&record)
                .map_err(|_| StorageError::Database)?
                .len()
                + 1;
            // A single maximally escaped payload can exceed the normal
            // two-thirds allocation. Still include it, with room for facts,
            // rather than returning an empty page with an unusable cursor.
            if !records.is_empty() && bytes + projected > 64 * 1024 {
                limited = true;
                break;
            }
            if bytes + projected > 94 * 1024 {
                return Err(StorageError::Database);
            }
            bytes += projected;
            records.push(record);
        }
        let next_after = limited
            .then(|| records.last().map(|record| record.sequence))
            .flatten();
        // These facts remain structural even after the executor session expires.
        let actions: Vec<WorkAction> = sqlx::query_as(
            "SELECT sequence,call_id,executor_session_id,tool_name,action_id,approved,answered_at,claimed_at,cancelled_at,proposed_at
             FROM chat_output_work_actions WHERE output_id=$1 AND sequence>$2 ORDER BY sequence LIMIT 257"
        ).bind(output).bind(actions_after.max(0)).fetch_all(&self.chats.pool).await?;
        let mut page_actions = vec![];
        let mut actions_limited = false;
        for action in actions {
            let projected = serde_json::to_vec(&action)
                .map_err(|_| StorageError::Database)?
                .len()
                + 1;
            if page_actions.len() >= 256 || bytes + projected > 96 * 1024 {
                actions_limited = true;
                limited = true;
                break;
            }
            bytes += projected;
            page_actions.push(action);
        }
        let actions = page_actions;
        let next_actions_after = actions_limited
            .then(|| actions.last().map(|action| action.sequence))
            .flatten();
        let has_observed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_output_work_links WHERE output_id=$1 AND kind='observed')")
            .bind(output).fetch_one(&self.chats.pool).await?;
        // Old control records may still contain their publicly displayed proposal.
        // They are labelled legacy and never presented as an observed OS result.
        let mut legacy_proposals_limited = false;
        if after == 0 && actions_after == 0 {
            let legacy: Vec<(Uuid,Uuid,String,DateTime<Utc>)> = sqlx::query_as(
                "SELECT a.action_id,a.call_id,a.tool_name,a.created_at FROM remote_cli_output_actions a
                 WHERE a.output_id=$1 AND NOT EXISTS(SELECT 1 FROM chat_output_work_links w WHERE w.output_id=a.output_id AND w.call_id=a.call_id AND w.kind='proposal')
                 ORDER BY a.created_at,a.action_id LIMIT 33"
            ).bind(output).fetch_all(&self.chats.pool).await?;
            for (event_id, call_id, tool_name, recorded_at) in legacy {
                let payload = PublicWorkPayload::new(
                    &format!("Legacy proposal · {tool_name}"),
                    "Proposal identity retained. Legacy argument/content text is withheld because structured sanitization was not recorded; actual result/diff is unavailable.",
                    None,
                );
                let record = WorkRecord {
                    event_id,
                    sequence: 0,
                    call_id,
                    kind: "legacy_proposal".into(),
                    tool_name,
                    recorded_at,
                    payload,
                };
                let projected = serde_json::to_vec(&record)
                    .map_err(|_| StorageError::Database)?
                    .len()
                    + 1;
                if bytes + projected > 96 * 1024 || records.len() >= 32 {
                    limited = true;
                    legacy_proposals_limited = true;
                    break;
                }
                bytes += projected;
                records.push(record);
            }
        }
        records.sort_by_key(|record| (record.sequence, record.recorded_at, record.event_id));
        Ok(WorkPage {
            schema_version: VERSION,
            view_only: true,
            app_id: scope.app_id.clone(),
            session_id: session,
            output_id: output,
            output_status: row.status,
            records,
            actions,
            children,
            children_limited,
            next_after,
            next_actions_after,
            limited,
            actions_limited,
            legacy_proposals_limited,
            legacy_results_unavailable: !has_observed,
        })
    }
}
