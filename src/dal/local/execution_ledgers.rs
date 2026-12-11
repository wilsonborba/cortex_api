//! Owner/app-scoped persistent execution ledger storage.
//! PostgreSQL stores ownership, schema references, and token estimates while
//! CouchDB stores the schema-validated ledger payload (matching history_summaries).
use super::{chats::Chats, remote_documents::RemoteDocuments};
use crate::domain::models::{
    execution_ledger::ExecutionLedger,
    storage::{AppUser, StorageError},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ExecutionLedgers {
    pub chats: Chats,
    pub documents: RemoteDocuments,
}

impl ExecutionLedgers {
    pub async fn load(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<Option<ExecutionLedger>, StorageError> {
        let row: Option<(Uuid, i32)> = sqlx::query_as(
            "SELECT l.document_id, l.schema_version
             FROM chat_execution_ledgers l
             JOIN chats c USING (session_id)
             WHERE c.session_id = $1 AND c.app_id = $2 AND c.user_id = $3",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .fetch_optional(&self.chats.pool)
        .await?;
        let Some((document_id, version)) = row else {
            return Ok(None);
        };
        let ledger = self
            .documents
            .read_execution_ledger(document_id, version)
            .await
            .map_err(|_| StorageError::Database)?;
        Ok(Some(ledger))
    }

    pub async fn save(
        &self,
        scope: &AppUser,
        session: Uuid,
        ledger: &ExecutionLedger,
        bytes_per_token: u64,
    ) -> Result<(), StorageError> {
        if self.chats.history_head(scope, session).await?.is_none() {
            return Err(StorageError::NotFound);
        }
        let document_id = RemoteDocuments::reserve(&self.chats.pool)
            .await
            .map_err(|_| StorageError::Database)?;
        let mut tx = self.chats.pool.begin().await?;
        let owned: Option<Uuid> = sqlx::query_scalar(
            "SELECT session_id FROM chats WHERE session_id = $1 AND app_id = $2 AND user_id = $3 FOR UPDATE",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if owned.is_none() {
            return Err(StorageError::NotFound);
        }
        let previous_doc: Option<Uuid> = sqlx::query_scalar(
            "SELECT document_id FROM chat_execution_ledgers WHERE session_id = $1 FOR UPDATE",
        )
        .bind(session)
        .fetch_optional(&mut *tx)
        .await?;
        self.documents
            .store_execution_ledger(&mut tx, document_id, ledger)
            .await
            .map_err(|_| StorageError::Database)?;
        let token_estimate = ledger.token_estimate(bytes_per_token);
        let ledger_version = i16::try_from(ledger.schema_version).unwrap_or(1);
        sqlx::query(
            "INSERT INTO chat_execution_ledgers (session_id, document_id, ledger_version, token_estimate, updated_at)
             VALUES ($1, $2, $3, $4, now())
             ON CONFLICT (session_id) DO UPDATE SET
               document_id = EXCLUDED.document_id,
               ledger_version = EXCLUDED.ledger_version,
               token_estimate = EXCLUDED.token_estimate,
               updated_at = EXCLUDED.updated_at",
        )
        .bind(session)
        .bind(document_id)
        .bind(ledger_version)
        .bind(token_estimate)
        .execute(&mut *tx)
        .await?;
        if let Some(old_doc) = previous_doc
            && old_doc != document_id
        {
            sqlx::query(
                "INSERT INTO remote_document_cleanup VALUES ($1, now()) ON CONFLICT DO NOTHING",
            )
            .bind(old_doc)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
