//! Isolated permanent-history fixtures. No model, OS action or real user data.
use cortex_api::{
    core::config::Config,
    dal::{
        local::{
            chats::Chats,
            database::{self, Target},
            public_work::PublicWorkStore,
            remote_documents::RemoteDocuments,
        },
        remote::runs::RunDatabase,
    },
    domain::{
        models::{
            chat_session::NewChat,
            identity::Caller,
            public_work::PublicWorkPayload,
            storage::{AppUser, StorageError},
        },
        services::chat_session,
    },
};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires approved isolated PostgreSQL and private test Couch"]
async fn public_work_is_owned_ordered_idempotent_bounded_and_deleted_with_history() {
    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    let schema = format!("test_public_work_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            database::options(Target::Test)
                .unwrap()
                .options([("search_path", schema.as_str())]),
        )
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();
    let documents = RemoteDocuments::new(RunDatabase::Test).unwrap();
    documents.initialize().await.unwrap();
    let chats = Chats { pool: pool.clone() };
    let store = PublicWorkStore {
        chats: chats.clone(),
        documents: documents.clone(),
    };
    let actor = Caller {
        app_id: "cortex".into(),
        user_id: Some("synthetic-public-work-owner".into()),
        is_admin: false,
    };
    let scope = actor.storage_scope();
    let turn=chat_session::new_permanent(&Config::default(),&actor,serde_json::from_value::<NewChat>(serde_json::json!({"app_id":"cortex","chat_origin":"cli","text":"Synthetic permanent public-work acceptance"})).unwrap(),&[],chrono::Utc::now()).unwrap();
    chats.save_accepted(&turn).await.unwrap();
    let session = turn.input.session_id;
    let output = turn.output.output_id;
    let call = Uuid::new_v4();
    let proposal = PublicWorkPayload::new(
        "Proposed · replace_file_content",
        "path: /synthetic/settings.ini\nfind: development\nreplace: production",
        None,
    );
    let id = store
        .append(
            &scope,
            session,
            output,
            call,
            "proposal",
            "replace_file_content",
            &proposal,
        )
        .await
        .unwrap();
    assert_eq!(
        id,
        store
            .append(
                &scope,
                session,
                output,
                call,
                "proposal",
                "replace_file_content",
                &proposal
            )
            .await
            .unwrap()
    );
    assert!(
        store
            .append(
                &scope,
                session,
                output,
                call,
                "proposal",
                "replace_file_content",
                &PublicWorkPayload::new("Changed", "must not overwrite", None)
            )
            .await
            .is_err()
    );
    for denied in [
        AppUser {
            app_id: "annotations".into(),
            user_id: scope.user_id.clone(),
        },
        AppUser {
            app_id: scope.app_id.clone(),
            user_id: "other-owner".into(),
        },
    ] {
        assert!(matches!(
            store.page(&denied, session, output, 0, 0, 16).await,
            Err(StorageError::NotFound)
        ));
        assert!(matches!(
            store
                .append(
                    &denied,
                    session,
                    output,
                    call,
                    "observed",
                    "replace_file_content",
                    &proposal
                )
                .await,
            Err(StorageError::NotFound)
        ));
    }
    assert!(matches!(
        store.page(&scope, Uuid::new_v4(), output, 0, 0, 16).await,
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        store
            .append(
                &scope,
                session,
                Uuid::new_v4(),
                call,
                "observed",
                "run_command",
                &proposal
            )
            .await,
        Err(StorageError::NotFound)
    )); // temporary cache IDs never become durable
    let observed = PublicWorkPayload::new(
        "Observed executor result · replace_file_content",
        "Updated /synthetic/settings.ini +1 -1\n@@ -2,1 +2,1 @@\n-development\n+production\n{\"api_key\":\"SYNTHETIC-PRIVATE-KEY\"}\nCookie: first=PRIVATE-A; second=PRIVATE-B\n-----BEGIN PRIVATE KEY-----\nPRIVATE-PEM-BODY\n-----END PRIVATE KEY-----",
        None,
    );
    store
        .append(
            &scope,
            session,
            output,
            call,
            "observed",
            "replace_file_content",
            &observed,
        )
        .await
        .unwrap();
    let page = store.page(&scope, session, output, 0, 0, 32).await.unwrap();
    let wire = serde_json::to_string(&page).unwrap();
    for secret in [
        "SYNTHETIC-PRIVATE-KEY",
        "PRIVATE-A",
        "PRIVATE-B",
        "PRIVATE-PEM-BODY",
    ] {
        assert!(!wire.contains(secret));
    }
    assert!(wire.contains("@@ -2,1 +2,1 @@") && wire.contains("production"));
    assert!(page.view_only && !page.legacy_results_unavailable);

    // Hold writer A's output lock before reserving a sequence; writer B must
    // wait rather than commit a later cursor past A's still-uncommitted row.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT output_id FROM chat_outputs WHERE output_id=$1 FOR UPDATE")
        .bind(output)
        .execute(&mut *tx)
        .await
        .unwrap();
    let a_id = RemoteDocuments::reserve(&pool).await.unwrap();
    let a_call = Uuid::new_v4();
    use sha2::{Digest, Sha256};
    let hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&proposal).unwrap())
    );
    sqlx::query("INSERT INTO chat_output_work_links(document_id,output_id,call_id,kind,tool_name,payload_digest) VALUES($1,$2,$3,'proposal','run_command',$4)").bind(a_id).bind(output).bind(a_call).bind(hash).execute(&mut *tx).await.unwrap();
    documents
        .store_public_work(&mut tx, a_id, &proposal)
        .await
        .unwrap();
    let other = store.clone();
    let other_scope = scope.clone();
    let b_call = Uuid::new_v4();
    let other_payload = proposal.clone();
    let mut pending = tokio::spawn(async move {
        other
            .append(
                &other_scope,
                session,
                output,
                b_call,
                "proposal",
                "run_command",
                &other_payload,
            )
            .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), &mut pending)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    let b_id = pending.await.unwrap().unwrap();
    let mut cursor = 0;
    let mut seen = vec![];
    loop {
        let page = store
            .page(&scope, session, output, cursor, 0, 1)
            .await
            .unwrap();
        assert!(!page.records.is_empty());
        for record in &page.records {
            seen.push(record.event_id);
        }
        if let Some(next) = page.next_after {
            assert!(next > cursor);
            cursor = next;
        } else {
            break;
        }
    }
    assert_eq!(seen.len(), 4);
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 4);
    assert!(
        seen.iter().position(|v| *v == a_id).unwrap()
            < seen.iter().position(|v| *v == b_id).unwrap()
    );
    // Multiple large records respect the projected byte budget and retain a cursor.
    for _ in 0..4 {
        store
            .append(
                &scope,
                session,
                output,
                Uuid::new_v4(),
                "observed",
                "run_command",
                &PublicWorkPayload::new("Observed", &"Thai ภาษาไทย ".repeat(6000), None),
            )
            .await
            .unwrap();
    }
    let page = store.page(&scope, session, output, 0, 0, 32).await.unwrap();
    assert!(page.limited && page.next_after.is_some());
    assert!(
        page.records
            .iter()
            .map(|r| serde_json::to_vec(&r.payload).unwrap().len())
            .sum::<usize>()
            <= 96 * 1024
    );

    // Escaping quotes/newlines must not turn the first large record into an
    // empty, cursorless page. Every stored observation remains reachable.
    let escaped_call = Uuid::new_v4();
    store
        .append(
            &scope,
            session,
            output,
            escaped_call,
            "observed",
            "run_command",
            &PublicWorkPayload::new("Escaped observation", &"\"\n".repeat(25_000), None),
        )
        .await
        .unwrap();
    let mut escaped_cursor = 0;
    let mut found_escaped = false;
    loop {
        let page = store
            .page(&scope, session, output, escaped_cursor, 0, 32)
            .await
            .unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= 96 * 1024);
        found_escaped |= page
            .records
            .iter()
            .any(|record| record.call_id == escaped_call);
        match page.next_after {
            Some(next) => {
                assert!(next > escaped_cursor);
                escaped_cursor = next;
            }
            None => break,
        }
    }
    assert!(found_escaped);

    // Simulate the pre-global-uniqueness source shape with two executor sessions
    // for the same logical call, then rerun only migration26's backfill.
    sqlx::raw_sql(include_str!(
        "../migrations/0026_permanent_public_work.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE remote_cli_output_actions DROP CONSTRAINT remote_cli_output_actions_output_id_call_id_key").execute(&pool).await.unwrap();
    let first_executor = Uuid::new_v4();
    let second_executor = Uuid::new_v4();
    for (executor, approved, claimed) in [
        (first_executor, Some(true), true),
        (second_executor, Some(false), false),
    ] {
        sqlx::query("INSERT INTO remote_cli_sessions(session_id,owner_user,device_name,platform,last_seen_at,created_at) VALUES($1,$2,'synthetic','test',now(),now())").bind(executor).bind(&scope.user_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO remote_cli_output_actions(session_id,action_id,chat_session_id,output_id,call_id,tool_name,action_kind,action_digest,display_text,expires_at,approved,answered_at,claimed_at,created_at) VALUES($1,$2,$3,$4,$5,'run_command','command',$6,'legacy display password=NEVER-REPLAY',now()+interval '1 minute',$7,now(),CASE WHEN $8 THEN now() END,now())").bind(executor).bind(Uuid::new_v4()).bind(session).bind(output).bind(call).bind("a".repeat(64)).bind(approved).bind(claimed).execute(&pool).await.unwrap();
    }
    sqlx::raw_sql(include_str!(
        "../migrations/0026_permanent_public_work.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let page = store.page(&scope, session, output, 0, 0, 16).await.unwrap();
    assert_eq!(page.actions.len(), 2);
    assert!(
        page.actions
            .iter()
            .any(|a| a.executor_session_id == first_executor
                && a.approved == Some(true)
                && a.claimed_at.is_some())
    );
    assert!(
        page.actions
            .iter()
            .any(|a| a.executor_session_id == second_executor
                && a.approved == Some(false)
                && a.claimed_at.is_none())
    );
    assert!(
        !serde_json::to_string(&page)
            .unwrap()
            .contains("NEVER-REPLAY")
    );
    assert!(page.legacy_results_unavailable);
    // Authenticated orchestration lineage survives executor expiry, including a
    // failed child and its separately recorded public result.
    let child = chat_session::new_permanent(
        &Config::default(), &actor,
        serde_json::from_value::<NewChat>(serde_json::json!({"app_id":"cortex","chat_origin":"cli","text":"Synthetic delegated validation"})).unwrap(),
        &[], chrono::Utc::now(),
    ).unwrap();
    chats.save_accepted(&child).await.unwrap();
    sqlx::query("UPDATE chats SET is_agent_child=true WHERE session_id=$1")
        .bind(child.input.session_id)
        .execute(&pool)
        .await
        .unwrap();
    chats
        .finish_output(
            &scope,
            &cortex_api::domain::models::history::FinishedOutput {
                session_id: child.input.session_id,
                output_id: child.output.output_id,
                status: cortex_api::domain::models::history::FinishedStatus::Failed,
                text: "Synthetic child failure; no actual command ran".into(),
                thinking_text: None,
                memory_id: None,
                sources: vec![],
                memories: vec![],
                finished_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
    let child_call = Uuid::new_v4();
    sqlx::query("INSERT INTO remote_cli_children(session_id,child_id,parent_run_id,role,task,budget_tokens,depth,status,created_at,updated_at,parent_chat_session_id,parent_output_id,parent_call_id,child_chat_session_id,child_output_id)
        VALUES($1,$2,$3,'validator','Synthetic delegated fixture',1024,1,'failed',now(),now(),$4,$5,$6,$7,$8)")
        .bind(first_executor).bind(Uuid::new_v4()).bind(output.to_string()).bind(session).bind(output).bind(child_call)
        .bind(child.input.session_id).bind(child.output.output_id).execute(&pool).await.unwrap();
    let child_document = store
        .append(
            &scope,
            child.input.session_id,
            child.output.output_id,
            Uuid::new_v4(),
            "observed",
            "run_command",
            &PublicWorkPayload::new(
                "Observed executor result",
                "exit code: 1\nstdout:\nSynthetic fixture\nstderr:\nmissing synthetic validator",
                None,
            ),
        )
        .await
        .unwrap();
    let parent_with_child = store.page(&scope, session, output, 0, 0, 16).await.unwrap();
    assert_eq!(parent_with_child.children.len(), 1);
    assert_eq!(parent_with_child.children[0].parent_call_id, child_call);
    assert_eq!(parent_with_child.children[0].output_status, "failed");

    let foreign_actor = Caller {
        app_id: "cortex".into(),
        user_id: Some("other-synthetic-owner".into()),
        is_admin: false,
    };
    let foreign = chat_session::new_permanent(&Config::default(), &foreign_actor,
        serde_json::from_value::<NewChat>(serde_json::json!({"app_id":"cortex","chat_origin":"cli","text":"Foreign synthetic fixture"})).unwrap(), &[], chrono::Utc::now()).unwrap();
    chats.save_accepted(&foreign).await.unwrap();
    for (parent_id, child_id) in [
        (output, foreign.output.output_id),
        (child.output.output_id, output),
    ] {
        assert!(sqlx::query("INSERT INTO chat_output_work_children(parent_output_id,parent_call_id,child_output_id,executor_session_id,child_id,orchestration_status,created_at) VALUES($1,$2,$3,$4,$5,'failed',now())")
            .bind(parent_id).bind(Uuid::new_v4()).bind(child_id).bind(first_executor).bind(Uuid::new_v4()).execute(&pool).await.is_err());
    }

    // More than one bounded action page remains reachable by its own cursor,
    // including legacy calls whose argument/result payload was never recorded.
    sqlx::query(
        "INSERT INTO remote_cli_output_actions(session_id,action_id,chat_session_id,output_id,call_id,tool_name,action_kind,action_digest,display_text,expires_at,created_at)
         SELECT $1,gen_random_uuid(),$2,$3,gen_random_uuid(),'run_command','command',repeat('a',64),'legacy metadata only',now()+interval '1 minute',now() FROM generate_series(1,258)"
    ).bind(first_executor).bind(session).bind(output).execute(&pool).await.unwrap();
    let first_actions = store.page(&scope, session, output, 0, 0, 16).await.unwrap();
    assert!(!first_actions.actions.is_empty() && first_actions.actions.len() <= 256);
    assert!(serde_json::to_vec(&first_actions).unwrap().len() <= 96 * 1024);
    assert!(first_actions.actions_limited);
    let action_cursor = first_actions.next_actions_after.unwrap();
    let remaining_actions = store
        .page(&scope, session, output, 0, action_cursor, 16)
        .await
        .unwrap();
    assert_eq!(
        remaining_actions.actions.len(),
        260 - first_actions.actions.len()
    );
    assert!(remaining_actions.next_actions_after.is_none());
    assert!(
        remaining_actions
            .actions
            .iter()
            .all(|action| action.sequence > action_cursor)
    );

    // Expiring/removing the remote executor cannot erase permanent history facts.
    sqlx::query("DELETE FROM remote_cli_sessions WHERE session_id IN ($1,$2)")
        .bind(first_executor)
        .bind(second_executor)
        .execute(&pool)
        .await
        .unwrap();
    let retained = store.page(&scope, session, output, 0, 0, 16).await.unwrap();
    assert_eq!(retained.actions.len(), first_actions.actions.len());
    assert_eq!(retained.children.len(), 1);
    let child_replay = store
        .page(
            &scope,
            child.input.session_id,
            child.output.output_id,
            0,
            0,
            16,
        )
        .await
        .unwrap();
    assert_eq!(child_replay.output_status, "failed");
    assert!(
        child_replay.records[0]
            .payload
            .details
            .contains("missing synthetic validator")
    );
    chats.delete_chat(&scope, session).await.unwrap();
    assert!(
        chats
            .output(&scope, child.output.output_id)
            .await
            .unwrap()
            .is_none()
    );
    chats
        .delete_chat(&foreign_actor.storage_scope(), foreign.input.session_id)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM chat_output_work_actions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE remote_document_cleanup SET available_at=now()")
        .execute(&pool)
        .await
        .unwrap();
    documents.clean(&pool).await.unwrap();
    assert!(documents.read_public_work(id, 1).await.is_err());
    assert!(documents.read_public_work(child_document, 1).await.is_err());
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
}
