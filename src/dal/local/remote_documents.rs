//! Validated, immutable Remote payloads. PostgreSQL owns the event and the
//! cleanup queue, while CouchDB owns the versioned content.
use super::super::remote::runs::{RunDatabase, RunStore};
use crate::domain::services::remote_cli::RemoteCliError;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::HashMap;
use uuid::Uuid;
type Error = RemoteCliError;
const SCHEMA: &str = "remote_event";
const VERSION: i32 = 1;
#[derive(Clone)]
pub struct RemoteDocuments {
    couch: RunStore,
}
type Fields = HashMap<String, (String, bool, bool)>;

fn check_value(path: &str, value: &Value, fields: &Fields) -> Result<(), Error> {
    if !path.is_empty() {
        let (kind, _, nullable) = fields.get(path).ok_or(Error::Unavailable)?;
        if value.is_null() && *nullable {
            return Ok(());
        }
        let valid = match kind.as_str() {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "uint" => value.is_u64(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            _ => false,
        };
        if !valid {
            return Err(Error::Unavailable);
        }
    }
    if let Some(object) = value.as_object() {
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}.")
        };
        for (field, (_, required, _)) in fields {
            if *required
                && let Some(key) = field.strip_prefix(&prefix)
                && !key.contains(['.', '['])
                && !object.contains_key(key)
            {
                return Err(Error::Unavailable);
            }
        }
        for (key, v) in object {
            if key.contains(['.', '[', ']']) {
                return Err(Error::Unavailable);
            }
            check_value(&format!("{prefix}{key}"), v, fields)?;
        }
    } else if let Some(items) = value.as_array() {
        for item in items {
            check_value(&format!("{path}[]"), item, fields)?;
        }
    }
    Ok(())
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
        let rows:Vec<(String,String,bool,bool)>=sqlx::query_as("SELECT path,field_type,required,nullable FROM remote_payload_fields WHERE name=$1 AND version=$2")
            .bind(SCHEMA).bind(VERSION).fetch_all(&mut **tx).await.map_err(|_|Error::Unavailable)?;
        let fields = rows
            .into_iter()
            .map(|(k, t, r, n)| (k, (t, r, n)))
            .collect();
        if !payload.as_object().is_some_and(|obj| !obj.is_empty()) {
            return Err(Error::Unavailable);
        }
        check_value("", payload, &fields)?;
        // Removing this reservation locks it until commit. A rollback keeps it
        // available to the cleanup worker, including after a lost HTTP response.
        let claimed = sqlx::query("DELETE FROM remote_document_cleanup WHERE document_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(|_| Error::Unavailable)?
            .rows_affected();
        if claimed != 1 {
            return Err(Error::Unavailable);
        }
        let doc = json!({"schema_name":SCHEMA,"schema_version":VERSION,"payload":payload});
        let result = self
            .couch
            .request(reqwest::Method::PUT, &[&id.to_string()], Some(&doc))
            .await
            .map_err(|_| Error::Unavailable)?;
        if !result.status().is_success() {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
    pub async fn read(&self, id: Uuid, version: i32) -> Result<Value, Error> {
        let doc = self
            .couch
            .document(&[&id.to_string()])
            .await
            .map_err(|_| Error::Unavailable)?
            .ok_or(Error::Unavailable)?;
        if doc["schema_name"] != SCHEMA
            || doc["schema_version"] != version
            || version != VERSION
            || !doc["payload"].is_object()
        {
            return Err(Error::Unavailable);
        }
        Ok(doc["payload"].clone())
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
