//! Scalar, owner-bound provider usage. Credentials and prompts never enter SQL.
use crate::{dal::remote::runs::RunStoreError, domain::models::run_record::RunRecord};
use sqlx::PgPool;
#[derive(Clone)]
pub struct ProviderUsage {
    pub pool: PgPool,
}
impl ProviderUsage {
    pub async fn save(&self, record: &RunRecord) -> Result<(), RunStoreError> {
        if !record
            .calls
            .iter()
            .any(|call| call.model.starts_with("openrouter:"))
        {
            return Ok(());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| RunStoreError::Unavailable)?;
        let owned:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_outputs o JOIN chats c USING(session_id) WHERE o.output_id=$1 AND o.session_id=$2 AND c.app_id=$3 AND c.user_id=$4)")
            .bind(record.output_id).bind(record.session_id).bind(&record.app_id).bind(&record.user_id).fetch_one(&mut *tx).await.map_err(|_|RunStoreError::Unavailable)?;
        if !owned {
            return Err(RunStoreError::InvalidRecord);
        }
        sqlx::query("DELETE FROM provider_call_usage WHERE output_id=$1")
            .bind(record.output_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| RunStoreError::Unavailable)?;
        for (index, call) in record
            .calls
            .iter()
            .enumerate()
            .filter(|(_, call)| call.model.starts_with("openrouter:"))
        {
            sqlx::query("INSERT INTO provider_call_usage(output_id,call_index,model_id,role,input_tokens,output_tokens,cost_nanodollars) VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(record.output_id).bind(i32::try_from(index).map_err(|_|RunStoreError::InvalidRecord)?)
                .bind(&call.model).bind(&call.role).bind(i64::try_from(call.input_tokens).map_err(|_|RunStoreError::InvalidRecord)?)
                .bind(i64::try_from(call.output_tokens).map_err(|_|RunStoreError::InvalidRecord)?)
                .bind(call.provider_cost_nanodollars.map(i64::try_from).transpose().map_err(|_|RunStoreError::InvalidRecord)?)
                .execute(&mut *tx).await.map_err(|_|RunStoreError::Unavailable)?;
        }
        tx.commit().await.map_err(|_| RunStoreError::Unavailable)
    }
    pub async fn enrich(&self, records: &mut [RunRecord]) -> Result<(), RunStoreError> {
        let ids: Vec<_> = records
            .iter()
            .filter(|record| {
                record
                    .calls
                    .iter()
                    .any(|call| call.model.starts_with("openrouter:"))
            })
            .map(|record| record.output_id)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let rows:Vec<(uuid::Uuid,i32,String,String,i64,i64,Option<i64>)>=sqlx::query_as("SELECT output_id,call_index,model_id,role,input_tokens,output_tokens,cost_nanodollars FROM provider_call_usage WHERE output_id=ANY($1)")
            .bind(&ids).fetch_all(&self.pool).await.map_err(|_|RunStoreError::Unavailable)?;
        for (output, index, model, role, input, tokens, cost) in rows {
            if let Some(record) = records.iter_mut().find(|record| record.output_id == output)
                && let Some(call) = record.calls.get_mut(index as usize)
                && call.model == model
                && call.role == role
                && call.input_tokens == input as u64
                && call.output_tokens == tokens as u64
            {
                call.provider_cost_nanodollars = cost.and_then(|value| u64::try_from(value).ok());
            }
        }
        Ok(())
    }
}
