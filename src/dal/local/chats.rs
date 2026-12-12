use crate::domain::models::storage::*;
use sqlx::PgPool;
use uuid::Uuid;
#[derive(Clone)]
pub struct Chats {
    pub pool: PgPool,
}
fn inserted(rows: u64) -> Result<(), StorageError> {
    if rows == 1 {
        Ok(())
    } else {
        Err(StorageError::NotFound)
    }
}
impl Chats {
    pub async fn insert_chat(&self, c: &Chat) -> Result<(), StorageError> {
        sqlx::query("INSERT INTO chats(session_id,app_id,user_id,title,is_pinned,created_at,updated_at,persona_id,model_id,chat_origin) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)").bind(c.session_id).bind(&c.app_id).bind(&c.user_id).bind(&c.title).bind(c.is_pinned).bind(c.created_at).bind(c.updated_at).bind(&c.persona_id).bind(&c.model_id).bind(c.chat_origin).execute(&self.pool).await?;
        Ok(())
    }
    pub async fn chat(&self, s: &AppUser, id: Uuid) -> Result<Option<Chat>, StorageError> {
        Ok(
            sqlx::query_as("SELECT * FROM chats WHERE session_id=$1 AND app_id=$2 AND user_id=$3")
                .bind(id)
                .bind(&s.app_id)
                .bind(&s.user_id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }
    pub async fn insert_input(&self, s: &AppUser, i: &ChatInput) -> Result<(), StorageError> {
        inserted(sqlx::query("INSERT INTO chat_inputs(input_id,session_id,text,needs_web,web_mode,use_memory,memory_topic,thinking,created_at,model_id) SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10 FROM chats WHERE session_id=$2 AND app_id=$11 AND user_id=$12").bind(i.input_id).bind(i.session_id).bind(&i.text).bind(i.needs_web).bind(&i.web_mode).bind(i.use_memory).bind(&i.memory_topic).bind(i.thinking).bind(i.created_at).bind(&i.model_id).bind(&s.app_id).bind(&s.user_id).execute(&self.pool).await?.rows_affected())
    }
    pub async fn record_steer_input(
        &self,
        scope: &AppUser,
        session: Uuid,
        model_id: &str,
        text: &str,
    ) -> Result<Uuid, StorageError> {
        let input_id = Uuid::now_v7();
        let input = ChatInput {
            input_id,
            session_id: session,
            text: text.to_owned(),
            needs_web: false,
            web_mode: "fast".into(),
            use_memory: false,
            memory_topic: None,
            thinking: false,
            model_id: model_id.to_owned(),
            created_at: chrono::Utc::now(),
        };
        self.insert_input(scope, &input).await?;
        Ok(input_id)
    }

    pub async fn input(&self, s: &AppUser, id: Uuid) -> Result<Option<ChatInput>, StorageError> {
        Ok(sqlx::query_as("SELECT i.* FROM chat_inputs i JOIN chats c USING(session_id) WHERE i.input_id=$1 AND c.app_id=$2 AND c.user_id=$3").bind(id).bind(&s.app_id).bind(&s.user_id).fetch_optional(&self.pool).await?)
    }
    pub async fn insert_file(&self, s: &AppUser, f: &InputFile) -> Result<(), StorageError> {
        inserted(sqlx::query("INSERT INTO chat_input_files(input_id,file_id,memory_id,position) SELECT $1,$2,$3,$4 FROM chat_inputs i JOIN chats c USING(session_id) WHERE i.input_id=$1 AND c.app_id=$5 AND c.user_id=$6").bind(f.input_id).bind(&f.file_id).bind(&f.memory_id).bind(f.position).bind(&s.app_id).bind(&s.user_id).execute(&self.pool).await?.rows_affected())
    }
    pub async fn files(&self, s: &AppUser, id: Uuid) -> Result<Vec<InputFile>, StorageError> {
        Ok(sqlx::query_as("SELECT f.* FROM chat_input_files f JOIN chat_inputs i USING(input_id) JOIN chats c USING(session_id) WHERE f.input_id=$1 AND c.app_id=$2 AND c.user_id=$3 ORDER BY f.position").bind(id).bind(&s.app_id).bind(&s.user_id).fetch_all(&self.pool).await?)
    }
    pub async fn page_origins(
        &self,
        scope: &AppUser,
        session: Uuid,
        inputs: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, String>, StorageError> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT origin.input_id, origin.origin FROM chat_input_origins origin
             JOIN chat_inputs input USING(input_id) JOIN chats chat USING(session_id)
             WHERE chat.session_id=$1 AND chat.app_id=$2 AND chat.user_id=$3
             AND input.input_id=ANY($4)",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .bind(inputs)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn page_files(
        &self,
        scope: &AppUser,
        session: Uuid,
        inputs: &[Uuid],
    ) -> Result<Vec<InputFile>, StorageError> {
        Ok(sqlx::query_as(
            "SELECT f.* FROM chat_input_files f JOIN chat_inputs i USING(input_id)
                           JOIN chats c USING(session_id) WHERE i.session_id=$1 AND c.app_id=$2
                           AND c.user_id=$3 AND f.input_id=ANY($4) ORDER BY f.input_id, f.position",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .bind(inputs)
        .fetch_all(&self.pool)
        .await?)
    }
    pub async fn insert_output(&self, s: &AppUser, o: &ChatOutput) -> Result<(), StorageError> {
        inserted(sqlx::query("INSERT INTO chat_outputs(output_id,input_id,session_id,status,text,thinking_text,memory_id,created_at,finished_at) SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9 FROM chat_inputs i JOIN chats c USING(session_id) WHERE i.input_id=$2 AND i.session_id=$3 AND c.app_id=$10 AND c.user_id=$11").bind(o.output_id).bind(o.input_id).bind(o.session_id).bind(&o.status).bind(&o.text).bind(&o.thinking_text).bind(&o.memory_id).bind(o.created_at).bind(o.finished_at).bind(&s.app_id).bind(&s.user_id).execute(&self.pool).await?.rows_affected())
    }
    pub async fn output(&self, s: &AppUser, id: Uuid) -> Result<Option<ChatOutput>, StorageError> {
        Ok(sqlx::query_as("SELECT o.* FROM chat_outputs o JOIN chats c USING(session_id) WHERE o.output_id=$1 AND c.app_id=$2 AND c.user_id=$3").bind(id).bind(&s.app_id).bind(&s.user_id).fetch_optional(&self.pool).await?)
    }
    pub async fn insert_source(&self, s: &AppUser, v: &OutputSource) -> Result<(), StorageError> {
        inserted(sqlx::query("INSERT INTO chat_output_sources(output_id,position,title,url) SELECT $1,$2,$3,$4 FROM chat_outputs o JOIN chats c USING(session_id) WHERE o.output_id=$1 AND c.app_id=$5 AND c.user_id=$6").bind(v.output_id).bind(v.position).bind(&v.title).bind(&v.url).bind(&s.app_id).bind(&s.user_id).execute(&self.pool).await?.rows_affected())
    }
    pub async fn sources(&self, s: &AppUser, id: Uuid) -> Result<Vec<OutputSource>, StorageError> {
        Ok(sqlx::query_as("SELECT v.* FROM chat_output_sources v JOIN chat_outputs o USING(output_id) JOIN chats c USING(session_id) WHERE v.output_id=$1 AND c.app_id=$2 AND c.user_id=$3 ORDER BY position").bind(id).bind(&s.app_id).bind(&s.user_id).fetch_all(&self.pool).await?)
    }
    pub async fn insert_memory(&self, s: &AppUser, v: &OutputMemory) -> Result<(), StorageError> {
        inserted(sqlx::query("INSERT INTO chat_output_memories(output_id,position,memory_id,title) SELECT $1,$2,$3,$4 FROM chat_outputs o JOIN chats c USING(session_id) WHERE o.output_id=$1 AND c.app_id=$5 AND c.user_id=$6").bind(v.output_id).bind(v.position).bind(&v.memory_id).bind(&v.title).bind(&s.app_id).bind(&s.user_id).execute(&self.pool).await?.rows_affected())
    }
    pub async fn memories(&self, s: &AppUser, id: Uuid) -> Result<Vec<OutputMemory>, StorageError> {
        Ok(sqlx::query_as("SELECT v.* FROM chat_output_memories v JOIN chat_outputs o USING(output_id) JOIN chats c USING(session_id) WHERE v.output_id=$1 AND c.app_id=$2 AND c.user_id=$3 ORDER BY position").bind(id).bind(&s.app_id).bind(&s.user_id).fetch_all(&self.pool).await?)
    }
}

impl Chats {
    /// Called after Accept. The complete write either commits or rolls back.
    pub async fn save_accepted(
        &self,
        prepared: &crate::domain::models::chat_session::PreparedInput,
    ) -> Result<(), StorageError> {
        let mut transaction = self.pool.begin().await?;
        if let Some(chat) = &prepared.new_chat {
            sqlx::query("INSERT INTO chats(session_id,app_id,user_id,title,is_pinned,created_at,updated_at,persona_id,model_id,chat_origin,is_agent_child) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)").bind(chat.session_id).bind(&chat.app_id).bind(&chat.user_id).bind(&chat.title).bind(chat.is_pinned).bind(chat.created_at).bind(chat.updated_at).bind(&chat.persona_id).bind(&chat.model_id).bind(chat.chat_origin).bind(prepared.is_agent_child).execute(&mut *transaction).await?;
        }
        let input = &prepared.input;
        let scope = &prepared.scope;
        let output = &prepared.output;
        let updated=sqlx::query("UPDATE chats SET updated_at=GREATEST(updated_at,$4),model_id=$5 WHERE session_id=$1 AND app_id=$2 AND user_id=$3").bind(input.session_id).bind(&scope.app_id).bind(&scope.user_id).bind(input.created_at).bind(&input.model_id).execute(&mut *transaction).await?.rows_affected();
        inserted(updated)?;
        sqlx::query("INSERT INTO chat_inputs(input_id,session_id,text,needs_web,web_mode,use_memory,memory_topic,thinking,created_at,model_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)").bind(input.input_id).bind(input.session_id).bind(&input.text).bind(input.needs_web).bind(&input.web_mode).bind(input.use_memory).bind(&input.memory_topic).bind(input.thinking).bind(input.created_at).bind(&input.model_id).execute(&mut *transaction).await?;
        sqlx::query("INSERT INTO chat_outputs(output_id,input_id,session_id,status,text,thinking_text,memory_id,created_at,finished_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)").bind(output.output_id).bind(output.input_id).bind(output.session_id).bind(&output.status).bind(&output.text).bind(&output.thinking_text).bind(&output.memory_id).bind(output.created_at).bind(output.finished_at).execute(&mut *transaction).await?;
        for file in &prepared.files {
            sqlx::query("INSERT INTO chat_input_files(input_id,file_id,memory_id,position) VALUES($1,$2,$3,$4)").bind(file.input_id).bind(&file.file_id).bind(&file.memory_id).bind(file.position).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
        Ok(())
    }
}

impl Chats {
    pub async fn history_head(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<Option<i64>, StorageError> {
        Ok(sqlx::query_scalar("SELECT (SELECT count(*) FROM chat_outputs o WHERE o.session_id=c.session_id AND o.status='done') FROM chats c WHERE c.session_id=$1 AND c.app_id=$2 AND c.user_id=$3").bind(session).bind(&scope.app_id).bind(&scope.user_id).fetch_optional(&self.pool).await?)
    }
    /// Eligible completed turns before a continuation's source input. Later
    /// turns are intentionally outside its context and are not reported omitted.
    pub async fn history_count_before_output(
        &self,
        scope: &AppUser,
        session: Uuid,
        output: Uuid,
    ) -> Result<u64, StorageError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM chats c
             JOIN chat_inputs boundary ON boundary.session_id=c.session_id
             JOIN chat_outputs source ON source.input_id=boundary.input_id AND source.session_id=c.session_id
             JOIN chat_inputs i ON i.session_id=c.session_id
             JOIN chat_outputs o ON o.input_id=i.input_id AND o.session_id=c.session_id
             WHERE c.session_id=$1 AND c.app_id=$2 AND c.user_id=$3 AND source.output_id=$4
             AND o.status='done' AND (i.created_at,i.input_id)<(boundary.created_at,boundary.input_id)"
        ).bind(session).bind(&scope.app_id).bind(&scope.user_id).bind(output).fetch_one(&self.pool).await?;
        Ok(count as u64)
    }

    pub async fn recent_history(
        &self,
        scope: &AppUser,
        session: Uuid,
        limit: usize,
    ) -> Result<Vec<crate::domain::models::history::HistoryExchange>, StorageError> {
        let limit = i64::try_from(limit).map_err(|_| StorageError::Database)?;
        Ok(sqlx::query_as("SELECT i.input_id,i.text AS input,o.text AS output FROM chat_inputs i JOIN chat_outputs o USING(input_id,session_id) JOIN chats c USING(session_id) WHERE c.session_id=$1 AND c.app_id=$2 AND c.user_id=$3 AND o.status='done' ORDER BY i.created_at DESC,i.input_id DESC LIMIT $4").bind(session).bind(&scope.app_id).bind(&scope.user_id).bind(limit).fetch_all(&self.pool).await?)
    }
    pub async fn all_chat_files(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<Vec<crate::domain::models::history::ChatFile>, StorageError> {
        Ok(sqlx::query_as("SELECT f.file_id,f.memory_id FROM chat_input_files f JOIN chat_inputs i USING(input_id) JOIN chats c USING(session_id) WHERE c.session_id=$1 AND c.app_id=$2 AND c.user_id=$3 GROUP BY f.file_id,f.memory_id ORDER BY min(i.created_at),f.file_id,f.memory_id").bind(session).bind(&scope.app_id).bind(&scope.user_id).fetch_all(&self.pool).await?)
    }
    pub async fn finish_output(
        &self,
        scope: &AppUser,
        output: &crate::domain::models::history::FinishedOutput,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        let rows=sqlx::query("UPDATE chat_outputs o SET status=$4,text=$5,thinking_text=$6,memory_id=$7,finished_at=$8 FROM chats c WHERE o.session_id=c.session_id AND o.session_id=$1 AND o.output_id=$2 AND c.app_id=$3 AND c.user_id=$9 AND o.status='running'").bind(output.session_id).bind(output.output_id).bind(&scope.app_id).bind(output.status.name()).bind(&output.text).bind(&output.thinking_text).bind(&output.memory_id).bind(output.finished_at).bind(&scope.user_id).execute(&mut *tx).await?.rows_affected();
        inserted(rows)?;
        for (position, source) in output.sources.iter().enumerate() {
            sqlx::query(
                "INSERT INTO chat_output_sources(output_id,position,title,url) VALUES($1,$2,$3,$4)",
            )
            .bind(output.output_id)
            .bind(i32::try_from(position).map_err(|_| StorageError::Database)?)
            .bind(&source.title)
            .bind(&source.url)
            .execute(&mut *tx)
            .await?;
        }
        for (position, memory) in output.memories.iter().enumerate() {
            sqlx::query("INSERT INTO chat_output_memories(output_id,position,memory_id,title) VALUES($1,$2,$3,$4)").bind(output.output_id).bind(i32::try_from(position).map_err(|_|StorageError::Database)?).bind(&memory.id).bind(&memory.title).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct AccountConversationRow {
    pub session_id: Uuid,
    pub title: String,
    pub origin: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub remote_shared: bool,
    pub message_count: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct AccountFileRow {
    pub file_id: String,
    pub memory_id: String,
    pub session_id: Uuid,
    pub chat_title: String,
    pub origin: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Chats {
    /// List caller-owned top-level conversations across origins cleanly.
    pub async fn list_account_conversations(
        &self,
        user: &str,
        origin_filter: Option<&str>,
        limit: i64,
    ) -> Result<Vec<AccountConversationRow>, StorageError> {
        let clamped = limit.clamp(1, 50);
        Ok(sqlx::query_as(
            "SELECT c.session_id,
                    c.title,
                    c.chat_origin::text AS origin,
                    c.updated_at,
                    (c.remote_shared_at IS NOT NULL) AS remote_shared,
                    (SELECT COUNT(*) FROM chat_inputs i WHERE i.session_id = c.session_id) AS message_count
             FROM chats c
             WHERE c.user_id = $1
               AND c.is_agent_child = false
               AND (
                   $2::text IS NULL
                   OR $2 = 'all'
                   OR c.chat_origin::text = $2
                   OR ($2 = 'android' AND c.remote_shared_at IS NOT NULL)
               )
             ORDER BY c.is_pinned DESC, c.updated_at DESC, c.session_id DESC
             LIMIT $3",
        )
        .bind(user)
        .bind(origin_filter)
        .bind(clamped)
        .fetch_all(&self.pool)
        .await?)
    }

    /// List caller-owned attached and stored files across chats cleanly.
    pub async fn list_account_files(
        &self,
        user: &str,
        limit: i64,
    ) -> Result<Vec<AccountFileRow>, StorageError> {
        let clamped = limit.clamp(1, 50);
        Ok(sqlx::query_as(
            "SELECT f.file_id,
                    f.memory_id,
                    c.session_id,
                    c.title AS chat_title,
                    c.chat_origin::text AS origin,
                    MAX(i.created_at) AS created_at
             FROM chat_input_files f
             JOIN chat_inputs i USING (input_id)
             JOIN chats c USING (session_id)
             WHERE c.user_id = $1
               AND c.is_agent_child = false
             GROUP BY f.file_id, f.memory_id, c.session_id, c.title, c.chat_origin
             ORDER BY MAX(i.created_at) DESC, f.file_id DESC
             LIMIT $2",
        )
        .bind(user)
        .bind(clamped)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The app comes from the owned chat, not from a caller override.
    pub async fn owned_chat(
        &self,
        user: &str,
        session: Uuid,
    ) -> Result<Option<Chat>, StorageError> {
        Ok(
            sqlx::query_as("SELECT * FROM chats WHERE session_id=$1 AND user_id=$2")
                .bind(session)
                .bind(user)
                .fetch_optional(&self.pool)
                .await?,
        )
    }
    pub async fn mark_remote_shared(
        &self,
        scope: &AppUser,
        session: Uuid,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE chats SET remote_shared_at = COALESCE(remote_shared_at, $4) WHERE session_id=$1 AND app_id=$2 AND user_id=$3")
            .bind(session)
            .bind(&scope.app_id)
            .bind(&scope.user_id)
            .bind(at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_chats(
        &self,
        user: &str,
        origin: crate::domain::models::storage::ChatOrigin,
        top_level_only: bool,
        remote_controlled_only: bool,
    ) -> Result<Vec<Chat>, StorageError> {
        Ok(sqlx::query_as("SELECT * FROM chats WHERE user_id=$1 AND chat_origin=$2 AND ($3=false OR is_agent_child=false) AND ($4=false OR remote_shared_at IS NOT NULL) ORDER BY is_pinned DESC,updated_at DESC,session_id DESC").bind(user).bind(origin).bind(top_level_only).bind(remote_controlled_only).fetch_all(&self.pool).await?)
    }
    /// Exchange and file memories of the chat (19.3).
    pub async fn exchange_memory_ids(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<Vec<String>, StorageError> {
        Ok(sqlx::query_scalar("SELECT DISTINCT o.memory_id FROM chat_outputs o JOIN chats c USING(session_id) WHERE c.session_id=$1 AND c.app_id=$2 AND c.user_id=$3 AND o.memory_id IS NOT NULL ORDER BY o.memory_id").bind(session).bind(&scope.app_id).bind(&scope.user_id).fetch_all(&self.pool).await?)
    }
    pub async fn chat_memory_ids(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<Vec<String>, StorageError> {
        Ok(sqlx::query_scalar(
            "WITH RECURSIVE tree AS (
                SELECT $1::uuid AS session_id
                UNION
                SELECT ch.child_chat_session_id
                FROM (
                  SELECT parent_chat_session_id,child_chat_session_id FROM remote_cli_children
                  UNION SELECT parent_chat_session_id,child_chat_session_id FROM chat_output_work_child_chats
                ) ch
                JOIN tree t ON ch.parent_chat_session_id = t.session_id
                WHERE ch.child_chat_session_id IS NOT NULL
            )
            SELECT o.memory_id
            FROM chat_outputs o
            JOIN chats c USING(session_id)
            JOIN tree t ON t.session_id = c.session_id
            WHERE c.app_id=$2 AND c.user_id=$3 AND o.memory_id IS NOT NULL
            UNION
            SELECT f.memory_id
            FROM chat_input_files f
            JOIN chat_inputs i USING(input_id)
            JOIN chats c USING(session_id)
            JOIN tree t ON t.session_id = c.session_id
            WHERE c.app_id=$2 AND c.user_id=$3
            ORDER BY 1",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .fetch_all(&self.pool)
        .await?)
    }
    /// Hard delete. Removes any bound remote control sessions, child agent
    /// chats, and all chat rows atomically in one transaction (13.5).
    pub async fn delete_chat(&self, scope: &AppUser, session: Uuid) -> Result<u64, StorageError> {
        let mut tx = self.pool.begin().await?;
        let tree_ids: Vec<Uuid> = sqlx::query_scalar(
            "WITH RECURSIVE tree AS (
                SELECT $1::uuid AS session_id
                UNION
                SELECT ch.child_chat_session_id
                FROM (
                  SELECT parent_chat_session_id,child_chat_session_id FROM remote_cli_children
                  UNION SELECT parent_chat_session_id,child_chat_session_id FROM chat_output_work_child_chats
                ) ch
                JOIN tree t ON ch.parent_chat_session_id = t.session_id
                WHERE ch.child_chat_session_id IS NOT NULL
            )
            SELECT c.session_id
            FROM tree t
            JOIN chats c ON c.session_id = t.session_id
            WHERE c.app_id = $2 AND c.user_id = $3",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .fetch_all(&mut *tx)
        .await?;
        if tree_ids.is_empty() {
            return Ok(0);
        }
        sqlx::query(
            "DELETE FROM remote_cli_sessions
             WHERE owner_user = $1 AND chat_session_id = ANY($2)",
        )
        .bind(&scope.user_id)
        .bind(&tree_ids)
        .execute(&mut *tx)
        .await?;
        let deleted = sqlx::query(
            "DELETE FROM chats WHERE session_id = ANY($1) AND app_id = $2 AND user_id = $3",
        )
        .bind(&tree_ids)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(deleted)
    }
    pub async fn running_chats(
        &self,
        user: &str,
        origin: crate::domain::models::storage::ChatOrigin,
        top_level_only: bool,
        remote_controlled_only: bool,
    ) -> Result<Vec<Chat>, StorageError> {
        Ok(sqlx::query_as("SELECT c.* FROM chats c WHERE c.user_id=$1 AND c.chat_origin=$2 AND ($3=false OR c.is_agent_child=false) AND ($4=false OR c.remote_shared_at IS NOT NULL) AND EXISTS(SELECT 1 FROM chat_outputs o WHERE o.session_id=c.session_id AND o.status='running') ORDER BY c.is_pinned DESC,c.updated_at DESC,c.session_id DESC").bind(user).bind(origin).bind(top_level_only).bind(remote_controlled_only).fetch_all(&self.pool).await?)
    }
    pub async fn page_inputs(
        &self,
        scope: &AppUser,
        session: Uuid,
        before: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<ChatInput>, StorageError> {
        if let Some(cursor) = before {
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_inputs i JOIN chats c USING(session_id) WHERE i.input_id=$1 AND i.session_id=$2 AND c.app_id=$3 AND c.user_id=$4)").bind(cursor).bind(session).bind(&scope.app_id).bind(&scope.user_id).fetch_one(&self.pool).await?;
            if !exists {
                return Err(StorageError::NotFound);
            }
        }
        Ok(sqlx::query_as("SELECT i.* FROM chat_inputs i JOIN chats c USING(session_id) WHERE i.session_id=$1 AND c.app_id=$2 AND c.user_id=$3 AND ($4::uuid IS NULL OR (i.created_at,i.input_id)<(SELECT b.created_at,b.input_id FROM chat_inputs b WHERE b.input_id=$4 AND b.session_id=$1)) ORDER BY i.created_at DESC,i.input_id DESC LIMIT $5").bind(session).bind(&scope.app_id).bind(&scope.user_id).bind(before).bind(i64::from(limit)).fetch_all(&self.pool).await?)
    }
    pub async fn output_for_input(
        &self,
        scope: &AppUser,
        input: Uuid,
    ) -> Result<Option<ChatOutput>, StorageError> {
        Ok(sqlx::query_as("SELECT o.* FROM chat_outputs o JOIN chats c USING(session_id) WHERE o.input_id=$1 AND c.app_id=$2 AND c.user_id=$3").bind(input).bind(&scope.app_id).bind(&scope.user_id).fetch_optional(&self.pool).await?)
    }
    pub async fn patch_chat(
        &self,
        scope: &AppUser,
        session: Uuid,
        patch: &crate::domain::models::chat_history::ChatPatch,
    ) -> Result<Chat, StorageError> {
        use crate::domain::models::chat_history::ChatPatch;
        let (title, pin) = match patch {
            ChatPatch::Title { title } => (Some(title), None),
            ChatPatch::Pin { is_pinned } => (None, Some(*is_pinned)),
        };
        sqlx::query_as("UPDATE chats SET title=COALESCE($4,title),is_pinned=COALESCE($5,is_pinned) WHERE session_id=$1 AND app_id=$2 AND user_id=$3 RETURNING *").bind(session).bind(&scope.app_id).bind(&scope.user_id).bind(title).bind(pin).fetch_optional(&self.pool).await?.ok_or(StorageError::NotFound)
    }
}

pub type ChatSettingsOverrideRow = (
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<bool>,
    Option<String>,
);

impl Chats {
    pub async fn user_defaults(
        &self,
        user: &str,
    ) -> Result<crate::domain::models::settings::UserChatDefaults, StorageError> {
        let row: Option<crate::domain::models::settings::UserChatDefaults> = sqlx::query_as(
            "SELECT user_id, effort, memory_scope, thinking, needs_web, web_mode, cli_auto_update, model_id, updated_at
             FROM user_chat_defaults
             WHERE user_id = $1",
        )
        .bind(user)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.unwrap_or_else(|| {
            crate::domain::models::settings::UserChatDefaults::with_default_values(user)
        }))
    }

    pub async fn upsert_user_defaults(
        &self,
        user: &str,
        patch: &crate::domain::models::settings::UserChatDefaultsPatch,
    ) -> Result<crate::domain::models::settings::UserChatDefaults, StorageError> {
        let current = self.user_defaults(user).await?;
        let effort = patch
            .effort
            .map(|v| v.as_str().to_owned())
            .unwrap_or(current.effort);
        let memory_scope = patch
            .memory_scope
            .map(|v| v.as_str().to_owned())
            .unwrap_or(current.memory_scope);
        let thinking = patch.thinking.unwrap_or(current.thinking);
        let needs_web = patch.needs_web.unwrap_or(current.needs_web);
        let web_mode = patch
            .web_mode
            .map(|v| match v {
                crate::domain::models::run_record::WebMode::Fast => "fast".to_owned(),
                crate::domain::models::run_record::WebMode::Medium => "medium".to_owned(),
                crate::domain::models::run_record::WebMode::Deep => "deep".to_owned(),
            })
            .unwrap_or(current.web_mode);
        let cli_auto_update = patch.cli_auto_update.unwrap_or(current.cli_auto_update);
        let model_id = patch.model_id.clone().unwrap_or(current.model_id);
        Ok(sqlx::query_as(
            "INSERT INTO user_chat_defaults (user_id, effort, memory_scope, thinking, needs_web, web_mode, cli_auto_update, model_id, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())
             ON CONFLICT (user_id) DO UPDATE SET
                effort = EXCLUDED.effort,
                memory_scope = EXCLUDED.memory_scope,
                thinking = EXCLUDED.thinking,
                needs_web = EXCLUDED.needs_web,
                web_mode = EXCLUDED.web_mode,
                cli_auto_update = EXCLUDED.cli_auto_update,
                model_id = EXCLUDED.model_id,
                updated_at = now()
             RETURNING user_id, effort, memory_scope, thinking, needs_web, web_mode, cli_auto_update, model_id, updated_at",
        )
        .bind(user)
        .bind(&effort)
        .bind(&memory_scope)
        .bind(thinking)
        .bind(needs_web)
        .bind(&web_mode)
        .bind(cli_auto_update)
        .bind(model_id)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn chat_settings_overrides(
        &self,
        scope: &AppUser,
        session: Uuid,
    ) -> Result<ChatSettingsOverrideRow, StorageError> {
        let row: Option<ChatSettingsOverrideRow> = sqlx::query_as(
            "SELECT effort_override, memory_scope_override, thinking_override, needs_web_override, web_mode_override
             FROM chats
             WHERE session_id = $1 AND app_id = $2 AND user_id = $3",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .fetch_optional(&self.pool)
        .await?;
        row.ok_or(StorageError::NotFound)
    }

    pub async fn patch_chat_settings(
        &self,
        scope: &AppUser,
        session: Uuid,
        patch: &crate::domain::models::settings::ChatSettingsOverrides,
    ) -> Result<(), StorageError> {
        let current = self.chat_settings_overrides(scope, session).await?;
        let effort = match patch.effort_override {
            Some(Some(v)) => Some(v.as_str().to_owned()),
            Some(None) => None,
            None => current.0,
        };
        let memory_scope = match patch.memory_scope_override {
            Some(Some(v)) => Some(v.as_str().to_owned()),
            Some(None) => None,
            None => current.1,
        };
        let thinking = patch.thinking_override.unwrap_or(current.2);
        let needs_web = patch.needs_web_override.unwrap_or(current.3);
        let web_mode = match patch.web_mode_override {
            Some(Some(v)) => Some(match v {
                crate::domain::models::run_record::WebMode::Fast => "fast".to_owned(),
                crate::domain::models::run_record::WebMode::Medium => "medium".to_owned(),
                crate::domain::models::run_record::WebMode::Deep => "deep".to_owned(),
            }),
            Some(None) => None,
            None => current.4,
        };
        let rows = sqlx::query(
            "UPDATE chats SET
                effort_override = $4,
                memory_scope_override = $5,
                thinking_override = $6,
                needs_web_override = $7,
                web_mode_override = $8,
                updated_at = now()
             WHERE session_id = $1 AND app_id = $2 AND user_id = $3",
        )
        .bind(session)
        .bind(&scope.app_id)
        .bind(&scope.user_id)
        .bind(effort)
        .bind(memory_scope)
        .bind(thinking)
        .bind(needs_web)
        .bind(web_mode)
        .execute(&self.pool)
        .await?
        .rows_affected();
        inserted(rows)
    }

    pub async fn set_input_effort_and_scope(
        &self,
        input_id: Uuid,
        effort: &str,
        memory_scope: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE chat_inputs SET effort = $2, memory_scope = $3 WHERE input_id = $1")
            .bind(input_id)
            .bind(effort)
            .bind(memory_scope)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn tree_session_and_remote_ids(
        &self,
        session: Uuid,
    ) -> Result<(Vec<Uuid>, Vec<Uuid>), StorageError> {
        let tree_ids: Vec<Uuid> = sqlx::query_scalar(
            "WITH RECURSIVE tree AS (
                SELECT $1::uuid AS session_id
                UNION
                SELECT ch.child_chat_session_id
                FROM (
                  SELECT parent_chat_session_id,child_chat_session_id FROM remote_cli_children
                  UNION SELECT parent_chat_session_id,child_chat_session_id FROM chat_output_work_child_chats
                ) ch
                JOIN tree t ON ch.parent_chat_session_id = t.session_id
                WHERE ch.child_chat_session_id IS NOT NULL
            )
            SELECT session_id FROM tree",
        )
        .bind(session)
        .fetch_all(&self.pool)
        .await?;
        let remote_ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT session_id FROM remote_cli_sessions WHERE chat_session_id = ANY($1)",
        )
        .bind(&tree_ids)
        .fetch_all(&self.pool)
        .await?;
        Ok((tree_ids, remote_ids))
    }

    pub async fn upsert_harness_plan(
        &self,
        plan: &crate::domain::models::harness::HarnessPlanRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO harness_plans (plan_id, session_id, user_id, effort, status, goal, current_stage, verification_status, critic_status, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (plan_id) DO UPDATE SET
                status = EXCLUDED.status,
                current_stage = EXCLUDED.current_stage,
                verification_status = EXCLUDED.verification_status,
                critic_status = EXCLUDED.critic_status,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(plan.plan_id)
        .bind(plan.session_id)
        .bind(&plan.user_id)
        .bind(&plan.effort)
        .bind(&plan.status)
        .bind(&plan.goal)
        .bind(&plan.current_stage)
        .bind(&plan.verification_status)
        .bind(&plan.critic_status)
        .bind(plan.created_at)
        .bind(plan.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn upsert_harness_subtask(
        &self,
        subtask: &crate::domain::models::harness::HarnessSubtaskRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO harness_subtasks (subtask_id, plan_id, step_order, kind, status, target_ref, summary, attempts, last_error, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (subtask_id) DO UPDATE SET
                status = EXCLUDED.status,
                summary = EXCLUDED.summary,
                attempts = EXCLUDED.attempts,
                last_error = EXCLUDED.last_error,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(subtask.subtask_id)
        .bind(subtask.plan_id)
        .bind(subtask.step_order)
        .bind(&subtask.kind)
        .bind(&subtask.status)
        .bind(&subtask.target_ref)
        .bind(&subtask.summary)
        .bind(subtask.attempts)
        .bind(&subtask.last_error)
        .bind(subtask.created_at)
        .bind(subtask.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod agent_child_visibility_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires the explicitly approved cortex_api_test database"]
    async fn accepted_agent_child_is_filtered_before_remote_binding_and_survives_session_cleanup() {
        use crate::{
            core::config::Config,
            dal::local::database::{self, Target},
            domain::{
                models::{chat_session::NewChat, identity::Caller, storage::ChatOrigin},
                services::chat_session,
            },
        };
        use sqlx::postgres::PgPoolOptions;
        use uuid::Uuid;

        dotenvy::dotenv().ok();
        let admin = database::connect(Target::Test).await.unwrap();
        let schema = format!("test_agent_child_visibility_{}", Uuid::now_v7().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let options = database::options(Target::Test)
            .unwrap()
            .options([("search_path", schema.as_str())]);
        let pool = PgPoolOptions::new()
            .max_connections(3)
            .connect_with(options)
            .await
            .unwrap();

        async {
            sqlx::migrate!().run(&pool).await.unwrap();
            let caller = Caller {
                app_id: "cortex".into(),
                user_id: Some("child-owner".into()),
                is_admin: false,
            };
            let body: NewChat = serde_json::from_value(serde_json::json!({
                "app_id":"cortex",
                "chat_origin":"cli",
                "text":"Internal child task",
            }))
            .unwrap();
            let now = chrono::Utc::now();
            let mut prepared = chat_session::new_permanent(
                &Config::default(),
                &caller,
                body,
                &[],
                now,
            )
            .unwrap();
            // This is the trusted internal bit copied from Turn by the child
            // runtime before save_accepted begins; no public request field can set it.
            prepared.is_agent_child = true;
            let session_id = prepared.input.session_id;
            let chats = Chats { pool: pool.clone() };
            chats.save_accepted(&prepared).await.unwrap();

            let marker: bool = sqlx::query_scalar(
                "SELECT is_agent_child FROM chats WHERE session_id = $1",
            )
            .bind(session_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(marker);
            assert!(chats
                .list_chats("child-owner", ChatOrigin::Cli, false, false)
                .await
                .unwrap()
                .iter()
                .any(|chat| chat.session_id == session_id));
            assert!(!chats
                .list_chats("child-owner", ChatOrigin::Cli, true, false)
                .await
                .unwrap()
                .iter()
                .any(|chat| chat.session_id == session_id));

            let remote_session = Uuid::now_v7();
            sqlx::query("INSERT INTO remote_cli_sessions(session_id,owner_user,device_name,platform,last_seen_at,created_at) VALUES($1,'child-owner','fixture','test',now(),now())")
                .bind(remote_session)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM remote_cli_sessions WHERE session_id = $1")
                .bind(remote_session)
                .execute(&pool)
                .await
                .unwrap();
            let marker_after_unbound_session_cleanup: bool = sqlx::query_scalar(
                "SELECT is_agent_child FROM chats WHERE session_id = $1",
            )
            .bind(session_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(marker_after_unbound_session_cleanup);
        }
        .await;

        pool.close().await;
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await
            .unwrap();
    }
}
