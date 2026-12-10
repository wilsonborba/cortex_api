//! Owner-scoped immutable source prefixes; changing summary content is a
//! registered private CouchDB document, never a relational text/JSON payload.
use super::{chats::Chats, remote_documents::RemoteDocuments};
use crate::domain::models::storage::{AppUser, StorageError};
use chrono::{DateTime, Utc};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Clone, FromRow)]
pub struct SourceExchange {
    pub input_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub input: String,
    pub output: String,
}
#[derive(Clone)]
pub struct HistorySummary {
    pub through_input_id: Uuid,
    pub covered_turn_count: u64,
    pub text: String,
}
#[derive(Clone)]
pub struct HistorySummaries {
    pub chats: Chats,
    pub documents: RemoteDocuments,
}
impl HistorySummaries {
    pub async fn latest(
        &self,
        scope: &AppUser,
        session: Uuid,
        before_output: Option<Uuid>,
        keep_recent: usize,
    ) -> Result<Option<HistorySummary>, StorageError> {
        let row:Option<(Uuid,Uuid,i64,i32)>=sqlx::query_as(
            "WITH eligible AS (
              SELECT i.input_id,i.created_at FROM chats c JOIN chat_inputs i USING(session_id)
              JOIN chat_outputs o USING(input_id,session_id)
              WHERE c.session_id=$1 AND c.app_id=$2 AND c.user_id=$3 AND o.status='done'
              AND ($4::uuid IS NULL OR EXISTS(SELECT 1 FROM chat_outputs source JOIN chat_inputs boundary USING(input_id,session_id)
                WHERE source.output_id=$4 AND source.session_id=c.session_id AND (i.created_at,i.input_id)<(boundary.created_at,boundary.input_id)))
            ), cutoff AS (SELECT * FROM eligible ORDER BY created_at DESC,input_id DESC OFFSET $5 LIMIT 1)
            SELECT s.document_id,s.through_input_id,s.covered_turn_count,s.schema_version
            FROM chat_history_summary_links s JOIN eligible e ON e.input_id=s.through_input_id CROSS JOIN cutoff
            WHERE s.session_id=$1 AND (e.created_at,e.input_id)<=(cutoff.created_at,cutoff.input_id)
              AND s.covered_turn_count=(SELECT count(*) FROM eligible prefix WHERE (prefix.created_at,prefix.input_id)<=(e.created_at,e.input_id))
            ORDER BY e.created_at DESC,e.input_id DESC LIMIT 1"
        ).bind(session).bind(&scope.app_id).bind(&scope.user_id).bind(before_output)
         .bind(i64::try_from(keep_recent).map_err(|_|StorageError::Database)?)
         .fetch_optional(&self.chats.pool).await?;
        let Some((document, through, count, version)) = row else {
            return Ok(None);
        };
        let text = self
            .documents
            .read_history_summary(document, version)
            .await
            .map_err(|_| StorageError::Database)?;
        Ok(Some(HistorySummary {
            through_input_id: through,
            covered_turn_count: count as u64,
            text,
        }))
    }

    /// Only completed owner/app-scoped public exchanges, after a checkpoint and
    /// before a continuation source. No private thinking or future input enters.
    pub async fn tail(
        &self,
        scope: &AppUser,
        session: Uuid,
        before_output: Option<Uuid>,
        after_input: Option<Uuid>,
        limit: usize,
        oldest_first: bool,
        keep_recent: usize,
    ) -> Result<Vec<SourceExchange>, StorageError> {
        let order = if oldest_first { "ASC" } else { "DESC" };
        let query=format!(
            "WITH eligible AS (
              SELECT i.input_id,i.created_at,i.text AS input,o.text AS output FROM chats c
              JOIN chat_inputs i USING(session_id) JOIN chat_outputs o USING(input_id,session_id)
              WHERE c.session_id=$1 AND c.app_id=$2 AND c.user_id=$3 AND o.status='done'
              AND ($4::uuid IS NULL OR EXISTS(SELECT 1 FROM chat_outputs source JOIN chat_inputs boundary USING(input_id,session_id)
                WHERE source.output_id=$4 AND source.session_id=c.session_id AND (i.created_at,i.input_id)<(boundary.created_at,boundary.input_id)))
            ), cutoff AS (SELECT input_id,created_at FROM eligible ORDER BY created_at DESC,input_id DESC OFFSET $8 LIMIT 1)
            SELECT e.input_id,e.created_at,e.input,e.output FROM eligible e
            WHERE ($5::uuid IS NULL OR EXISTS(SELECT 1 FROM eligible boundary WHERE boundary.input_id=$5 AND (e.created_at,e.input_id)>(boundary.created_at,boundary.input_id)))
              AND (NOT $7 OR EXISTS(SELECT 1 FROM cutoff WHERE (e.created_at,e.input_id)<=(cutoff.created_at,cutoff.input_id)))
            ORDER BY e.created_at {order},e.input_id {order} LIMIT $6"
        );
        Ok(sqlx::query_as(&query)
            .bind(session)
            .bind(&scope.app_id)
            .bind(&scope.user_id)
            .bind(before_output)
            .bind(after_input)
            .bind(i64::try_from(limit).map_err(|_| StorageError::Database)?)
            .bind(oldest_first)
            .bind(i64::try_from(keep_recent).map_err(|_| StorageError::Database)?)
            .fetch_all(&self.chats.pool)
            .await?)
    }

    pub async fn save(
        &self,
        scope: &AppUser,
        session: Uuid,
        through: Uuid,
        covered: u64,
        model: &str,
        text: &str,
    ) -> Result<HistorySummary, StorageError> {
        if self.chats.history_head(scope, session).await?.is_none() {
            return Err(StorageError::NotFound);
        }
        let document = RemoteDocuments::reserve(&self.chats.pool)
            .await
            .map_err(|_| StorageError::Database)?;
        let mut tx = self.chats.pool.begin().await?;
        let owned:Option<Uuid>=sqlx::query_scalar("SELECT session_id FROM chats WHERE session_id=$1 AND app_id=$2 AND user_id=$3 FOR UPDATE")
            .bind(session).bind(&scope.app_id).bind(&scope.user_id).fetch_optional(&mut *tx).await?;
        if owned.is_none() {
            return Err(StorageError::NotFound);
        }
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM chat_inputs i JOIN chat_outputs o USING(input_id,session_id) JOIN chat_inputs boundary ON boundary.session_id=i.session_id JOIN chat_outputs boundary_output ON boundary_output.input_id=boundary.input_id AND boundary_output.session_id=boundary.session_id AND boundary_output.status='done' WHERE i.session_id=$1 AND boundary.input_id=$2 AND o.status='done' AND (i.created_at,i.input_id)<=(boundary.created_at,boundary.input_id)")
            .bind(session).bind(through).fetch_one(&mut *tx).await?;
        if u64::try_from(count).ok() != Some(covered) {
            return Err(StorageError::Database);
        }
        let inserted=sqlx::query("INSERT INTO chat_history_summary_links(document_id,session_id,through_input_id,covered_turn_count,model_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT(session_id,through_input_id) DO NOTHING")
            .bind(document).bind(session).bind(through).bind(count).bind(model).execute(&mut *tx).await?.rows_affected();
        if inserted == 0 {
            let (existing,version,existing_count):(Uuid,i32,i64)=sqlx::query_as("SELECT document_id,schema_version,covered_turn_count FROM chat_history_summary_links WHERE session_id=$1 AND through_input_id=$2")
                .bind(session).bind(through).fetch_one(&mut *tx).await?;
            if existing_count != count {
                return Err(StorageError::Database);
            }
            let text = self
                .documents
                .read_history_summary(existing, version)
                .await
                .map_err(|_| StorageError::Database)?;
            return Ok(HistorySummary {
                through_input_id: through,
                covered_turn_count: covered,
                text,
            });
        } // unused reservation expires; the persisted checkpoint wins
        self.documents
            .store_history_summary(&mut tx, document, text)
            .await
            .map_err(|_| StorageError::Database)?;
        tx.commit().await?;
        Ok(HistorySummary {
            through_input_id: through,
            covered_turn_count: covered,
            text: text.to_owned(),
        })
    }
}
