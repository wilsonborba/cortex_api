//! Shared PostgreSQL-registry schema validation for private CouchDB payload documents.
use super::super::remote::runs::RunStore;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;
use uuid::Uuid;

pub type Fields = HashMap<String, (String, bool, bool)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentSchemaError {
    InvalidSchema,
    Unavailable,
}

fn check_value(path: &str, value: &Value, fields: &Fields) -> Result<(), DocumentSchemaError> {
    if !path.is_empty() {
        let (kind, _, nullable) = fields.get(path).ok_or(DocumentSchemaError::InvalidSchema)?;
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
            return Err(DocumentSchemaError::InvalidSchema);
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
                return Err(DocumentSchemaError::InvalidSchema);
            }
        }
        for (key, v) in object {
            if key.contains(['.', '[', ']']) {
                return Err(DocumentSchemaError::InvalidSchema);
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

pub async fn validate_and_store_document(
    couch: &RunStore,
    tx: &mut Transaction<'_, Postgres>,
    cleanup_table: &str,
    schema_name: &str,
    schema_version: i32,
    id: Uuid,
    payload: &Value,
) -> Result<(), DocumentSchemaError> {
    let rows: Vec<(String, String, bool, bool)> = sqlx::query_as(
        "SELECT path, field_type, required, nullable
         FROM remote_payload_fields
         WHERE name = $1 AND version = $2",
    )
    .bind(schema_name)
    .bind(schema_version)
    .fetch_all(&mut **tx)
    .await
    .map_err(|_| DocumentSchemaError::Unavailable)?;
    if rows.is_empty() {
        return Err(DocumentSchemaError::InvalidSchema);
    }
    let fields: Fields = rows
        .into_iter()
        .map(|(k, t, r, n)| (k, (t, r, n)))
        .collect();
    if payload.as_object().is_none_or(|obj| obj.is_empty()) {
        return Err(DocumentSchemaError::InvalidSchema);
    }
    check_value("", payload, &fields)?;

    let delete_sql = format!("DELETE FROM {cleanup_table} WHERE document_id = $1");
    let claimed = sqlx::query(&delete_sql)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(|_| DocumentSchemaError::Unavailable)?
        .rows_affected();
    if claimed != 1 {
        return Err(DocumentSchemaError::Unavailable);
    }

    let doc = json!({
        "schema_name": schema_name,
        "schema_version": schema_version,
        "payload": payload,
    });
    let result = couch
        .request(reqwest::Method::PUT, &[&id.to_string()], Some(&doc))
        .await
        .map_err(|_| DocumentSchemaError::Unavailable)?;
    if !result.status().is_success() {
        return Err(DocumentSchemaError::Unavailable);
    }
    Ok(())
}

pub async fn read_validated_document(
    couch: &RunStore,
    schema_name: &str,
    expected_version: i32,
    id: Uuid,
    stored_version: i32,
) -> Result<Value, DocumentSchemaError> {
    let doc = couch
        .document(&[&id.to_string()])
        .await
        .map_err(|_| DocumentSchemaError::Unavailable)?
        .ok_or(DocumentSchemaError::Unavailable)?;
    if doc["schema_name"] != schema_name
        || doc["schema_version"] != stored_version
        || stored_version != expected_version
        || !doc["payload"].is_object()
    {
        return Err(DocumentSchemaError::Unavailable);
    }
    Ok(doc["payload"].clone())
}
