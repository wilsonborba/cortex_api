//! Validated, immutable Remote payloads. PostgreSQL owns the event and the
//! cleanup queue, while CouchDB owns the versioned content.
use super::super::remote::runs::{RunDatabase, RunStore};
use super::document_schema::{read_validated_document, validate_and_store_document};
use crate::domain::services::remote_cli::RemoteCliError;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::HashMap;
use uuid::Uuid;
type Error = RemoteCliError;
const SCHEMA: &str = "remote_event";
const VERSION: i32 = 1;
pub const SCHEMA_FILE_ARTIFACTS: &str = "file_artifacts";
pub const VERSION_FILE_ARTIFACTS: i32 = 1;
#[derive(Clone)]
pub struct RemoteDocuments {
    couch: RunStore,
}

impl RemoteDocuments {
    pub fn new(db: RunDatabase) -> Result<Self, Error> {
        let couch = RunStore::remote_payload_database(db).map_err(|_| Error::Unavailable)?;
        Ok(Self { couch })
    }
    pub async fn initialize(&self) -> Result<(), Error> {
        self.couch
            .ensure_private_database()
            .await
            .map_err(|_| Error::Unavailable)
    }
    pub async fn reserve(pool: &PgPool) -> Result<Uuid, Error> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO remote_document_cleanup VALUES($1,now()+interval '10 minutes')")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(id)
    }
    pub async fn store(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        payload: &Value,
    ) -> Result<(), Error> {
        validate_and_store_document(
            &self.couch,
            tx,
            "remote_document_cleanup",
            SCHEMA,
            VERSION,
            id,
            payload,
        )
        .await
        .map_err(|_| Error::Unavailable)
    }
    pub async fn read(&self, id: Uuid, version: i32) -> Result<Value, Error> {
        read_validated_document(&self.couch, SCHEMA, VERSION, id, version)
            .await
            .map_err(|_| Error::Unavailable)
    }

    pub async fn store_history_summary(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        summary: &str,
    ) -> Result<(), Error> {
        if summary.trim().is_empty() || summary.len() > 8192 {
            return Err(Error::Unavailable);
        }
        validate_and_store_document(
            &self.couch,
            tx,
            "remote_document_cleanup",
            "history_summary",
            1,
            id,
            &json!({"summary":summary}),
        )
        .await
        .map_err(|_| Error::Unavailable)
    }

    pub async fn read_history_summary(&self, id: Uuid, version: i32) -> Result<String, Error> {
        let payload = read_validated_document(&self.couch, "history_summary", 1, id, version)
            .await
            .map_err(|_| Error::Unavailable)?;
        if payload.as_object().is_none_or(|object| object.len() != 1) {
            return Err(Error::Unavailable);
        }
        payload["summary"]
            .as_str()
            .filter(|text| !text.trim().is_empty() && text.len() <= 8192)
            .map(str::to_owned)
            .ok_or(Error::Unavailable)
    }

    pub async fn store_public_work(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        payload: &crate::domain::models::public_work::PublicWorkPayload,
    ) -> Result<(), Error> {
        use crate::domain::models::public_work::{SCHEMA, VERSION};
        if !payload.valid() {
            return Err(Error::Unavailable);
        }
        validate_and_store_document(
            &self.couch,
            tx,
            "remote_document_cleanup",
            SCHEMA,
            VERSION,
            id,
            &serde_json::to_value(payload).map_err(|_| Error::Unavailable)?,
        )
        .await
        .map_err(|_| Error::Unavailable)
    }

    pub async fn read_public_work(
        &self,
        id: Uuid,
        version: i32,
    ) -> Result<crate::domain::models::public_work::PublicWorkPayload, Error> {
        use crate::domain::models::public_work::{PublicWorkPayload, SCHEMA, VERSION};
        let value = read_validated_document(&self.couch, SCHEMA, VERSION, id, version)
            .await
            .map_err(|_| Error::Unavailable)?;
        let payload: PublicWorkPayload =
            serde_json::from_value(value).map_err(|_| Error::Unavailable)?;
        if !payload.valid() {
            return Err(Error::Unavailable);
        }
        Ok(payload)
    }

    pub async fn store_execution_ledger(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        ledger: &crate::domain::models::execution_ledger::ExecutionLedger,
    ) -> Result<(), Error> {
        let encoded = serde_json::to_string(ledger).map_err(|_| Error::Unavailable)?;
        if encoded.len() > 32_768 {
            return Err(Error::Unavailable);
        }
        validate_and_store_document(
            &self.couch,
            tx,
            "remote_document_cleanup",
            "execution_ledger",
            1,
            id,
            &json!({"schema_version": u64::from(ledger.schema_version), "ledger": encoded}),
        )
        .await
        .map_err(|_| Error::Unavailable)
    }

    pub async fn read_execution_ledger(
        &self,
        id: Uuid,
        version: i32,
    ) -> Result<crate::domain::models::execution_ledger::ExecutionLedger, Error> {
        let payload = read_validated_document(&self.couch, "execution_ledger", 1, id, version)
            .await
            .map_err(|_| Error::Unavailable)?;
        let encoded = payload["ledger"].as_str().ok_or(Error::Unavailable)?;
        serde_json::from_str(encoded).map_err(|_| Error::Unavailable)
    }

    pub async fn upsert_chat_file_artifact(
        &self,
        pool: &PgPool,
        session_id: Uuid,
        file_id: &str,
        payload: &Value,
    ) -> Result<(), Error> {
        let id = Self::reserve(pool).await?;
        let mut tx = pool.begin().await.map_err(|_| Error::Unavailable)?;
        validate_and_store_document(
            &self.couch,
            &mut tx,
            "remote_document_cleanup",
            SCHEMA_FILE_ARTIFACTS,
            VERSION_FILE_ARTIFACTS,
            id,
            payload,
        )
        .await
        .map_err(|_| Error::Unavailable)?;
        sqlx::query(
            "INSERT INTO chat_file_artifact_links (document_id, session_id, file_id, schema_name, schema_version, updated_at)
             VALUES ($1, $2, $3, $4, $5, now())
             ON CONFLICT (session_id, file_id)
             DO UPDATE SET document_id = EXCLUDED.document_id, updated_at = now()",
        )
        .bind(id)
        .bind(session_id)
        .bind(file_id)
        .bind(SCHEMA_FILE_ARTIFACTS)
        .bind(VERSION_FILE_ARTIFACTS)
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Unavailable)?;
        tx.commit().await.map_err(|_| Error::Unavailable)?;
        Ok(())
    }

    pub async fn read_chat_file_artifact(
        &self,
        pool: &PgPool,
        session_id: Uuid,
        file_id: &str,
    ) -> Result<Option<Value>, Error> {
        let row: Option<(Uuid, i32)> = sqlx::query_as(
            "SELECT document_id, schema_version
             FROM chat_file_artifact_links
             WHERE session_id = $1 AND file_id = $2",
        )
        .bind(session_id)
        .bind(file_id)
        .fetch_optional(pool)
        .await
        .map_err(|_| Error::Unavailable)?;
        let Some((doc_id, version)) = row else {
            return Ok(None);
        };
        read_validated_document(
            &self.couch,
            SCHEMA_FILE_ARTIFACTS,
            VERSION_FILE_ARTIFACTS,
            doc_id,
            version,
        )
        .await
        .map(Some)
        .map_err(|_| Error::Unavailable)
    }
    pub async fn clean(&self, pool: &PgPool) -> Result<(), Error> {
        for _ in 0..64 {
            let mut tx = pool.begin().await.map_err(|_| Error::Unavailable)?;
            let id:Option<Uuid>=sqlx::query_scalar("SELECT document_id FROM remote_document_cleanup WHERE available_at<=now() ORDER BY available_at LIMIT 1 FOR UPDATE SKIP LOCKED").fetch_optional(&mut *tx).await.map_err(|_|Error::Unavailable)?;
            let Some(id) = id else {
                break;
            };
            self.couch
                .remove(id)
                .await
                .map_err(|_| Error::Unavailable)?;
            sqlx::query("DELETE FROM remote_document_cleanup WHERE document_id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|_| Error::Unavailable)?;
            tx.commit().await.map_err(|_| Error::Unavailable)?;
        }
        Ok(())
    }
    pub async fn verify_backfill(&self, pool: &PgPool) -> Result<usize, Error> {
        let rows:Vec<(Option<Uuid>,Option<i32>,Value)>=sqlx::query_as(
            "SELECT document_id,schema_version,jsonb_build_object('command_catalog',command_catalog,
             'command_result',command_result,'progress_details',progress_details)
             FROM remote_cli_events WHERE command_catalog IS NOT NULL OR command_result IS NOT NULL OR progress_details IS NOT NULL")
            .fetch_all(pool).await.map_err(|_|Error::Unavailable)?;
        let total = rows.len();
        for (id, version, mut source) in rows {
            source
                .as_object_mut()
                .ok_or(Error::Unavailable)?
                .retain(|_, v| !v.is_null());
            if self
                .read(
                    id.ok_or(Error::Unavailable)?,
                    version.ok_or(Error::Unavailable)?,
                )
                .await?
                != source
            {
                return Err(Error::Unavailable);
            }
        }
        Ok(total)
    }

    pub async fn read_many(&self, refs: &[(Uuid, i32)]) -> Result<HashMap<Uuid, Value>, Error> {
        let mut result = HashMap::with_capacity(refs.len());
        for batch in refs.chunks(100) {
            if batch.iter().any(|(_, v)| *v != VERSION) {
                return Err(Error::Unavailable);
            }
            let keys = batch.iter().map(|(id, _)| id).collect::<Vec<_>>();
            let response = self
                .couch
                .request(
                    reqwest::Method::POST,
                    &["_all_docs"],
                    Some(&json!({"keys":keys,"include_docs":true})),
                )
                .await
                .map_err(|_| Error::Unavailable)?;
            if !response.status().is_success() {
                return Err(Error::Unavailable);
            }
            let value: Value = response.json().await.map_err(|_| Error::Unavailable)?;
            let rows = value["rows"].as_array().ok_or(Error::Unavailable)?;
            if rows.len() != batch.len() {
                return Err(Error::Unavailable);
            }
            for ((id, version), row) in batch.iter().zip(rows) {
                let doc = &row["doc"];
                if doc["_id"] != id.to_string()
                    || doc["schema_version"] != *version
                    || doc["schema_name"] != SCHEMA
                    || !doc["payload"].is_object()
                {
                    return Err(Error::Unavailable);
                }
                result.insert(*id, doc["payload"].clone());
            }
        }
        Ok(result)
    }

    pub async fn backfill(&self, pool: &PgPool) -> Result<usize, Error> {
        use sqlx::Row;
        let mut count = 0;
        loop {
            let row=sqlx::query("SELECT session_id,seq FROM remote_cli_events WHERE document_id IS NULL AND (command_catalog IS NOT NULL OR command_result IS NOT NULL OR progress_details IS NOT NULL) LIMIT 1").fetch_optional(pool).await.map_err(|_|Error::Unavailable)?;
            let Some(row) = row else {
                break;
            };
            let sid: Uuid = row.get("session_id");
            let seq: i64 = row.get("seq");
            let id = Self::reserve(pool).await?;
            let mut tx = pool.begin().await.map_err(|_| Error::Unavailable)?;
            let payload:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('command_catalog',command_catalog,'command_result',command_result,'progress_details',progress_details) FROM remote_cli_events WHERE session_id=$1 AND seq=$2 AND document_id IS NULL FOR UPDATE").bind(sid).bind(seq).fetch_optional(&mut *tx).await.map_err(|_|Error::Unavailable)?;
            let Some(mut payload) = payload else {
                continue;
            };
            payload
                .as_object_mut()
                .ok_or(Error::Unavailable)?
                .retain(|_, v| !v.is_null());
            self.store(&mut tx, id, &payload).await?;
            if self.read(id, VERSION).await? != payload {
                return Err(Error::Unavailable);
            }
            sqlx::query("UPDATE remote_cli_events SET document_id=$3,schema_name=$4,schema_version=$5 WHERE session_id=$1 AND seq=$2").bind(sid).bind(seq).bind(id).bind(SCHEMA).bind(VERSION).execute(&mut *tx).await.map_err(|_|Error::Unavailable)?;
            tx.commit().await.map_err(|_| Error::Unavailable)?;
            count += 1;
        }
        Ok(count)
    }
}
