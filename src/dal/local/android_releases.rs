//! Normalized PostgreSQL index and schema-validated CouchDB metadata store
//! for Cortex Android APK releases. Zero JSON/JSONB/array columns in PostgreSQL.
use super::super::remote::runs::{RunDatabase, RunStore};
use super::document_schema::{
    DocumentSchemaError, read_validated_document, validate_and_store_document,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

const SCHEMA: &str = "android_release";
const VERSION: i32 = 1;
const CLEANUP_TABLE: &str = "android_release_document_cleanup";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AndroidReleaseRecord {
    pub release_id: Uuid,
    pub version: String,
    pub filename: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub fsm_key: String,
    pub is_active: bool,
    pub version_code: Option<u64>,
    pub min_sdk: Option<u64>,
    pub release_notes: Option<String>,
    pub channel: Option<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewAndroidRelease {
    pub version: String,
    pub filename: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub fsm_key: String,
    pub is_active: bool,
    pub version_code: Option<u64>,
    pub min_sdk: Option<u64>,
    pub release_notes: Option<String>,
    pub channel: Option<String>,
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateAndroidRelease {
    pub version: Option<String>,
    pub filename: Option<String>,
    pub is_active: Option<bool>,
    pub version_code: Option<Option<u64>>,
    pub min_sdk: Option<Option<u64>>,
    pub release_notes: Option<Option<String>>,
    pub channel: Option<Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseStoreError {
    NotFound,
    Conflict,
    InvalidData,
    Unavailable,
}

impl From<DocumentSchemaError> for ReleaseStoreError {
    fn from(value: DocumentSchemaError) -> Self {
        match value {
            DocumentSchemaError::InvalidSchema => Self::InvalidData,
            DocumentSchemaError::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(Clone)]
pub struct AndroidReleaseStore {
    pool: PgPool,
    couch: RunStore,
}

struct RowMeta {
    release_id: Uuid,
    version: String,
    fsm_key: String,
    sha256: String,
    size_bytes: u64,
    filename: String,
    is_active: bool,
    created_by: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    document_id: Uuid,
    schema_name: String,
    schema_version: i32,
}

struct ReleasePayloadInput<'a> {
    version: &'a str,
    filename: &'a str,
    sha256: &'a str,
    size_bytes: u64,
    fsm_key: &'a str,
    version_code: Option<u64>,
    min_sdk: Option<u64>,
    release_notes: Option<&'a str>,
    channel: Option<&'a str>,
}

impl AndroidReleaseStore {
    pub fn new(pool: PgPool, db: RunDatabase) -> Result<Self, ReleaseStoreError> {
        let couch =
            RunStore::android_release_database(db).map_err(|_| ReleaseStoreError::Unavailable)?;
        Ok(Self { pool, couch })
    }

    pub fn with_couch(pool: PgPool, couch: RunStore) -> Self {
        Self { pool, couch }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn initialize(&self) -> Result<(), ReleaseStoreError> {
        self.couch
            .ensure_private_database()
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)
    }

    async fn reserve(&self) -> Result<Uuid, ReleaseStoreError> {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO android_release_document_cleanup VALUES ($1, now() + interval '10 minutes')",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(|_| ReleaseStoreError::Unavailable)?;
        Ok(id)
    }

    pub async fn store_doc(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        payload: &Value,
    ) -> Result<(), ReleaseStoreError> {
        validate_and_store_document(&self.couch, tx, CLEANUP_TABLE, SCHEMA, VERSION, id, payload)
            .await
            .map_err(Into::into)
    }

    pub async fn has_document(&self, id: Uuid) -> Result<bool, ReleaseStoreError> {
        self.couch
            .document(&[&id.to_string()])
            .await
            .map(|doc| doc.is_some())
            .map_err(|_| ReleaseStoreError::Unavailable)
    }

    fn build_payload(fields: ReleasePayloadInput<'_>) -> Value {
        let mut obj = Map::new();
        obj.insert("version".into(), json!(fields.version));
        obj.insert("filename".into(), json!(fields.filename));
        obj.insert("sha256".into(), json!(fields.sha256));
        obj.insert("size_bytes".into(), json!(fields.size_bytes));
        obj.insert("fsm_key".into(), json!(fields.fsm_key));
        if let Some(code) = fields.version_code {
            obj.insert("version_code".into(), json!(code));
        }
        if let Some(sdk) = fields.min_sdk {
            obj.insert("min_sdk".into(), json!(sdk));
        }
        if let Some(notes) = fields.release_notes {
            obj.insert("release_notes".into(), json!(notes));
        }
        if let Some(ch) = fields.channel {
            obj.insert("channel".into(), json!(ch));
        }
        Value::Object(obj)
    }

    fn row_to_meta(row: sqlx::postgres::PgRow) -> Result<RowMeta, ReleaseStoreError> {
        let size_i64: i64 = row.get("size_bytes");
        let size_bytes = u64::try_from(size_i64).map_err(|_| ReleaseStoreError::Unavailable)?;
        Ok(RowMeta {
            release_id: row.get("release_id"),
            version: row.get("version"),
            fsm_key: row.get("fsm_key"),
            sha256: row.get("sha256"),
            size_bytes,
            filename: row.get("filename"),
            is_active: row.get("is_active"),
            created_by: row.get("created_by"),
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
            document_id: row.get("document_id"),
            schema_name: row.get("schema_name"),
            schema_version: row.get("schema_version"),
        })
    }

    async fn hydrate(&self, meta: RowMeta) -> Result<AndroidReleaseRecord, ReleaseStoreError> {
        if meta.schema_name != SCHEMA {
            return Err(ReleaseStoreError::Unavailable);
        }
        let payload = read_validated_document(
            &self.couch,
            SCHEMA,
            VERSION,
            meta.document_id,
            meta.schema_version,
        )
        .await?;
        let doc_version = payload["version"].as_str();
        let doc_filename = payload["filename"].as_str();
        let doc_sha = payload["sha256"].as_str();
        let doc_size = payload["size_bytes"].as_u64();
        let doc_fsm_key = payload["fsm_key"].as_str();
        if doc_version != Some(meta.version.as_str())
            || doc_filename != Some(meta.filename.as_str())
            || doc_sha != Some(meta.sha256.as_str())
            || doc_size != Some(meta.size_bytes)
            || doc_fsm_key != Some(meta.fsm_key.as_str())
        {
            return Err(ReleaseStoreError::Unavailable);
        }
        Ok(AndroidReleaseRecord {
            release_id: meta.release_id,
            version: meta.version,
            filename: meta.filename,
            sha256: meta.sha256,
            size_bytes: meta.size_bytes,
            fsm_key: meta.fsm_key,
            is_active: meta.is_active,
            version_code: payload.get("version_code").and_then(Value::as_u64),
            min_sdk: payload.get("min_sdk").and_then(Value::as_u64),
            release_notes: payload
                .get("release_notes")
                .and_then(Value::as_str)
                .map(str::to_owned),
            channel: payload
                .get("channel")
                .and_then(Value::as_str)
                .map(str::to_owned),
            created_by: meta.created_by,
            created_at: meta.created_at,
            updated_at: meta.updated_at,
        })
    }

    pub async fn version_exists(&self, version: &str) -> Result<bool, ReleaseStoreError> {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM android_releases WHERE version = $1)")
                .bind(version)
                .fetch_one(&self.pool)
                .await
                .map_err(|_| ReleaseStoreError::Unavailable)?;
        Ok(exists)
    }

    pub async fn create(
        &self,
        input: NewAndroidRelease,
    ) -> Result<AndroidReleaseRecord, ReleaseStoreError> {
        let size_i64 =
            i64::try_from(input.size_bytes).map_err(|_| ReleaseStoreError::InvalidData)?;
        let release_id = Uuid::now_v7();
        let doc_id = self.reserve().await?;
        let payload = Self::build_payload(ReleasePayloadInput {
            version: &input.version,
            filename: &input.filename,
            sha256: &input.sha256,
            size_bytes: input.size_bytes,
            fsm_key: &input.fsm_key,
            version_code: input.version_code,
            min_sdk: input.min_sdk,
            release_notes: input.release_notes.as_deref(),
            channel: input.channel.as_deref(),
        });
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        self.store_doc(&mut tx, doc_id, &payload).await?;
        if input.is_active {
            sqlx::query(
                "UPDATE android_releases SET is_active = false, updated_at = now() WHERE is_active",
            )
            .execute(&mut *tx)
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        }
        let row = sqlx::query(
            "INSERT INTO android_releases
             (release_id, version, fsm_key, sha256, size_bytes, filename, is_active, created_by, document_id, schema_name, schema_version)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             RETURNING release_id, version, fsm_key, sha256, size_bytes, filename, is_active, created_by, created_at, updated_at, document_id, schema_name, schema_version",
        )
        .bind(release_id)
        .bind(&input.version)
        .bind(&input.fsm_key)
        .bind(&input.sha256)
        .bind(size_i64)
        .bind(&input.filename)
        .bind(input.is_active)
        .bind(&input.created_by)
        .bind(doc_id)
        .bind(SCHEMA)
        .bind(VERSION)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_write_err)?;
        tx.commit()
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        let _ = self.clean().await;
        let meta = Self::row_to_meta(row)?;
        self.hydrate(meta).await
    }

    pub async fn list(&self) -> Result<Vec<AndroidReleaseRecord>, ReleaseStoreError> {
        let rows = sqlx::query(
            "SELECT release_id, version, fsm_key, sha256, size_bytes, filename, is_active, created_by, created_at, updated_at, document_id, schema_name, schema_version
             FROM android_releases
             ORDER BY is_active DESC, created_at DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ReleaseStoreError::Unavailable)?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let meta = Self::row_to_meta(row)?;
            records.push(self.hydrate(meta).await?);
        }
        Ok(records)
    }

    pub async fn get(&self, release_id: Uuid) -> Result<AndroidReleaseRecord, ReleaseStoreError> {
        let row = sqlx::query(
            "SELECT release_id, version, fsm_key, sha256, size_bytes, filename, is_active, created_by, created_at, updated_at, document_id, schema_name, schema_version
             FROM android_releases
             WHERE release_id = $1",
        )
        .bind(release_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ReleaseStoreError::Unavailable)?
        .ok_or(ReleaseStoreError::NotFound)?;
        let meta = Self::row_to_meta(row)?;
        self.hydrate(meta).await
    }

    pub async fn get_active(&self) -> Result<Option<AndroidReleaseRecord>, ReleaseStoreError> {
        let row = sqlx::query(
            "SELECT release_id, version, fsm_key, sha256, size_bytes, filename, is_active, created_by, created_at, updated_at, document_id, schema_name, schema_version
             FROM android_releases
             WHERE is_active = true
             LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ReleaseStoreError::Unavailable)?;
        match row {
            Some(row) => {
                let meta = Self::row_to_meta(row)?;
                Ok(Some(self.hydrate(meta).await?))
            }
            None => Ok(None),
        }
    }

    pub async fn update(
        &self,
        release_id: Uuid,
        patch: UpdateAndroidRelease,
    ) -> Result<AndroidReleaseRecord, ReleaseStoreError> {
        let new_doc_id = self.reserve().await?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        let row = sqlx::query(
            "SELECT release_id, version, fsm_key, sha256, size_bytes, filename, is_active, created_by, created_at, updated_at, document_id, schema_name, schema_version
             FROM android_releases
             WHERE release_id = $1
             FOR UPDATE",
        )
        .bind(release_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| ReleaseStoreError::Unavailable)?
        .ok_or(ReleaseStoreError::NotFound)?;

        let current_meta = Self::row_to_meta(row)?;
        let current = self.hydrate(current_meta).await?;
        let old_doc_id: Uuid =
            sqlx::query_scalar("SELECT document_id FROM android_releases WHERE release_id = $1")
                .bind(release_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| ReleaseStoreError::Unavailable)?;

        let version = patch.version.unwrap_or(current.version);
        let filename = patch.filename.unwrap_or(current.filename);
        let is_active = patch.is_active.unwrap_or(current.is_active);
        let version_code = patch.version_code.unwrap_or(current.version_code);
        let min_sdk = patch.min_sdk.unwrap_or(current.min_sdk);
        let release_notes = patch.release_notes.unwrap_or(current.release_notes);
        let channel = patch.channel.unwrap_or(current.channel);

        let payload = Self::build_payload(ReleasePayloadInput {
            version: &version,
            filename: &filename,
            sha256: &current.sha256,
            size_bytes: current.size_bytes,
            fsm_key: &current.fsm_key,
            version_code,
            min_sdk,
            release_notes: release_notes.as_deref(),
            channel: channel.as_deref(),
        });
        self.store_doc(&mut tx, new_doc_id, &payload).await?;

        if is_active && !current.is_active {
            sqlx::query(
                "UPDATE android_releases SET is_active = false, updated_at = now() WHERE is_active AND release_id <> $1",
            )
            .bind(release_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        }

        let updated_row = sqlx::query(
            "UPDATE android_releases
             SET version = $2, filename = $3, is_active = $4, document_id = $5,
                 schema_name = $6, schema_version = $7, updated_at = now()
             WHERE release_id = $1
             RETURNING release_id, version, fsm_key, sha256, size_bytes, filename, is_active, created_by, created_at, updated_at, document_id, schema_name, schema_version",
        )
        .bind(release_id)
        .bind(&version)
        .bind(&filename)
        .bind(is_active)
        .bind(new_doc_id)
        .bind(SCHEMA)
        .bind(VERSION)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_write_err)?;

        sqlx::query(
            "INSERT INTO android_release_document_cleanup VALUES ($1, now()) ON CONFLICT DO NOTHING",
        )
        .bind(old_doc_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| ReleaseStoreError::Unavailable)?;

        tx.commit()
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        let _ = self.clean().await;
        let meta = Self::row_to_meta(updated_row)?;
        self.hydrate(meta).await
    }

    pub async fn delete(&self, release_id: Uuid) -> Result<(String, bool), ReleaseStoreError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        let row = sqlx::query(
            "SELECT fsm_key, is_active FROM android_releases WHERE release_id = $1 FOR UPDATE",
        )
        .bind(release_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| ReleaseStoreError::Unavailable)?
        .ok_or(ReleaseStoreError::NotFound)?;

        let fsm_key: String = row.get("fsm_key");
        let is_active: bool = row.get("is_active");
        if is_active {
            return Err(ReleaseStoreError::Conflict);
        }

        sqlx::query("DELETE FROM android_releases WHERE release_id = $1")
            .bind(release_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;

        let remaining_refs: i64 =
            sqlx::query_scalar("SELECT count(*) FROM android_releases WHERE fsm_key = $1")
                .bind(&fsm_key)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| ReleaseStoreError::Unavailable)?;

        tx.commit()
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
        let _ = self.clean().await;
        Ok((fsm_key, remaining_refs == 0))
    }

    pub async fn clean(&self) -> Result<(), ReleaseStoreError> {
        for _ in 0..64 {
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|_| ReleaseStoreError::Unavailable)?;
            let id: Option<Uuid> = sqlx::query_scalar(
                "SELECT document_id FROM android_release_document_cleanup
                 WHERE available_at <= now()
                 ORDER BY available_at
                 LIMIT 1
                 FOR UPDATE SKIP LOCKED",
            )
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| ReleaseStoreError::Unavailable)?;
            let Some(id) = id else {
                break;
            };
            self.couch
                .remove(id)
                .await
                .map_err(|_| ReleaseStoreError::Unavailable)?;
            sqlx::query("DELETE FROM android_release_document_cleanup WHERE document_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|_| ReleaseStoreError::Unavailable)?;
            tx.commit()
                .await
                .map_err(|_| ReleaseStoreError::Unavailable)?;
        }
        Ok(())
    }
}

fn map_sqlx_write_err(err: sqlx::Error) -> ReleaseStoreError {
    if let sqlx::Error::Database(db_err) = &err
        && db_err.code().as_deref() == Some("23505")
    {
        return ReleaseStoreError::Conflict;
    }
    ReleaseStoreError::Unavailable
}
