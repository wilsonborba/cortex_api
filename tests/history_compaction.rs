//! Real isolated SQL + schema-validated private Couch storage. Historical rows
//! and model replies here are synthetic fixtures; no OS commands or paid model.
use cortex_api::{
    core::config::Config,
    dal::{
        local::{
            chats::Chats,
            database::{self, Target},
            history_summaries::HistorySummaries,
            remote_documents::RemoteDocuments,
        },
        remote::runs::RunDatabase,
    },
    domain::{
        models::{
            chat_session::{NewChat, NextInput},
            driver::{CallInput, CallOutcome, DriverError, DriverEvent, ModelDriver, OutputModel},
            history::{FinishedOutput, FinishedStatus},
            identity::Caller,
            provider::{ProviderFailure, ProviderModel, ProviderRequest, ProviderSelection},
            run_record::ModelCall,
            thinking::TokenBudget,
            usage::Pending,
        },
        services::{chat_session, events, history_compaction, thinking::Thinking},
    },
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
struct FixtureDriver {
    calls: AtomicUsize,
    inputs: Mutex<Vec<CallInput>>,
    failure: bool,
}
impl ModelDriver for FixtureDriver {
    fn call<'a>(
        &'a self,
        model: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        _: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let role = input.role.clone();
            assert!(!input.allow_tools && !input.allow_decisions && input.images.is_empty());
            assert!(!input.prompt.contains("DO-NOT-SUMMARIZE-PRIVATE-THINKING"));
            self.inputs.lock().unwrap().push(input);
            let _ = events.send(DriverEvent::Waiting);
            let _ = events.send(DriverEvent::Token {
                role: role.clone(),
                text: "INTERNAL SUMMARY TOKEN MUST NOT STREAM".into(),
            });
            let now = chrono::Utc::now();
            Ok(CallOutcome {text:if self.failure {"Partial summary"}else{"Synthetic marker COPPER-742 was recorded in the earlier public conversation. No commands were executed in those fixtures."}.into(),inspection:None,
    usage:ModelCall {role,model:model.model_id().into(),input_tokens:80,output_tokens:31,provider_cost_nanodollars:Some(1234),images:None,audio:None,time_to_first_token_ms:None,total_ms:1,started_at:now,finished_at:now},usage_measured:true,error:self.failure.then_some(DriverError::Provider(ProviderFailure::OutputLimit)),load_ms:0,tokens_per_second:None,tool_request:None})
        })
    }
}
fn output_model(actor: &Caller) -> OutputModel {
    let metadata = ProviderModel {
        id: "openrouter:fixture/model".into(),
        name: "Synthetic fixture".into(),
        provider: "openrouter",
        context_tokens: 32768,
        max_output_tokens: 1024,
        provider_context_tokens: 32768,
        provider_max_output_tokens: Some(1024),
        capabilities: vec!["text"],
        supports_parallel_tool_control: false,
        reasoning_effort_control: false,
        reasoning_efforts: None,
        reasoning_mandatory: false,
        prompt_usd_per_token: None,
        completion_usd_per_token: None,
    };
    OutputModel::for_provider(
        actor,
        Uuid::new_v4(),
        ProviderSelection::new(
            ProviderRequest::openrouter("fixture/model".into(), "synthetic-not-a-real-key".into())
                .unwrap(),
            Arc::new(metadata),
        ),
    )
}
#[tokio::test]
#[ignore = "requires approved cortex_api_test and private test Couch; owns a unique SQL schema and document IDs"]
async fn bounded_compaction_keeps_sources_cost_scope_continuations_and_document_cleanup() {
    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    let schema = format!("test_compaction_{}", Uuid::new_v4().simple());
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
    sqlx::migrate!().run(&pool).await.unwrap(); // registry exists before Couch init/write
    let documents = RemoteDocuments::new(RunDatabase::Test).unwrap();
    documents.initialize().await.unwrap();
    let repo = Chats { pool: pool.clone() };
    let store = HistorySummaries {
        chats: repo.clone(),
        documents: documents.clone(),
    };
    let config = Config::default();
    let actor = Caller {
        app_id: "cortex".into(),
        user_id: Some("synthetic-compaction-owner".into()),
        is_admin: false,
    };
    let scope = actor.storage_scope();
    let now = chrono::Utc::now();
    let first=chat_session::new_permanent(&config,&actor,serde_json::from_value::<NewChat>(serde_json::json!({"app_id":"cortex","chat_origin":"cli","text":"The synthetic marker is COPPER-742. Preserve its exact identifier."})).unwrap(),&[],now).unwrap();
    let session = first.input.session_id;
    let chat = first.new_chat.clone().unwrap();
    let mut rows = vec![];
    for index in 0..25 {
        let prepared = if index == 0 {
            first.clone()
        } else {
            chat_session::continue_permanent(
                &config,
                &actor,
                &chat,
                serde_json::from_value::<NextInput>(
                    serde_json::json!({"text":format!("Synthetic question {index}")}),
                )
                .unwrap(),
                &[],
                now + chrono::Duration::seconds(index),
            )
            .unwrap()
        };
        repo.save_accepted(&prepared).await.unwrap();
        repo.finish_output(
            &scope,
            &FinishedOutput {
                session_id: session,
                output_id: prepared.output.output_id,
                status: FinishedStatus::Done,
                text: if index == 0 {
                    "Synthetic fixture marker COPPER-742".into()
                } else {
                    format!("Synthetic answer {index}")
                },
                thinking_text: Some("DO-NOT-SUMMARIZE-PRIVATE-THINKING".into()),
                memory_id: None,
                sources: vec![],
                memories: vec![],
                finished_at: prepared.input.created_at + chrono::Duration::milliseconds(1),
            },
        )
        .await
        .unwrap();
        rows.push(prepared);
    }
    let fallback = repo
        .recent_history(&scope, session, 20)
        .await
        .unwrap()
        .iter()
        .map(|row| row.context())
        .collect::<Vec<_>>();
    let model = output_model(&actor);
    let driver = Arc::new(FixtureDriver {
        calls: AtomicUsize::new(0),
        inputs: Mutex::new(vec![]),
        failure: false,
    });
    let thinking = Thinking::new(&config, driver.clone());
    let (sink, mut rx, forward) = events::channel(&config, None);
    let (_cancel, cancel) = watch::channel(false);
    let tiny = Arc::new(TokenBudget::new(1024));
    let blocked = history_compaction::prepare(
        &store,
        &config,
        &thinking,
        &scope,
        session,
        None,
        25,
        1000,
        &fallback,
        &model,
        Some(tiny.clone()),
        &sink,
        cancel.clone(),
    )
    .await;
    assert!(blocked.notice && blocked.summary.is_none() && blocked.calls.is_empty());
    assert_eq!(driver.calls.load(Ordering::SeqCst), 0);
    assert_eq!(tiny.remaining(), 1024);
    let budget = Arc::new(TokenBudget::new(32768));
    let compacted = history_compaction::prepare(
        &store,
        &config,
        &thinking,
        &scope,
        session,
        None,
        25,
        1024,
        &fallback,
        &model,
        Some(budget.clone()),
        &sink,
        cancel.clone(),
    )
    .await;
    assert!(!compacted.notice);
    assert_eq!(compacted.summary.as_ref().unwrap().covered_turn_count, 21);
    assert_eq!(compacted.exchanges.len(), 4);
    assert_eq!(compacted.calls.len(), 1);
    assert_eq!(compacted.calls[0].role, "history_compact");
    assert_eq!(compacted.calls[0].provider_cost_nanodollars, Some(1234));
    assert_eq!(budget.used(), 111);
    let reused = history_compaction::prepare(
        &store,
        &config,
        &thinking,
        &scope,
        session,
        None,
        25,
        1024,
        &fallback,
        &model,
        Some(budget),
        &sink,
        cancel.clone(),
    )
    .await;
    assert_eq!(reused.summary.unwrap().covered_turn_count, 21);
    assert!(reused.calls.is_empty());
    assert_eq!(driver.calls.load(Ordering::SeqCst), 1);
    let mut failure_config = config.clone();
    failure_config.history_cache_exchanges = 2;
    failure_config.history_compaction_keep_recent = 1;
    let failure_driver = Arc::new(FixtureDriver {
        calls: AtomicUsize::new(0),
        inputs: Mutex::new(vec![]),
        failure: true,
    });
    let failure_thinking = Thinking::new(&failure_config, failure_driver.clone());
    let failure_budget = Arc::new(TokenBudget::new(32768));
    let failed = history_compaction::prepare(
        &store,
        &failure_config,
        &failure_thinking,
        &scope,
        session,
        None,
        25,
        1024,
        &fallback,
        &model,
        Some(failure_budget.clone()),
        &sink,
        cancel.clone(),
    )
    .await;
    assert!(failed.notice);
    assert_eq!(failed.summary.unwrap().covered_turn_count, 21);
    assert_eq!(failed.calls.len(), 1);
    assert_eq!(failed.calls[0].provider_cost_nanodollars, Some(1234));
    assert_eq!(failure_budget.used(), 111);
    assert_eq!(failure_driver.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM chat_history_summary_links")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1,
        "an incomplete summary never replaces the checkpoint"
    );
    for index in [3usize, 10usize] {
        let old = history_compaction::prepare(
            &store,
            &config,
            &thinking,
            &scope,
            session,
            Some(rows[index].output.output_id),
            index as u64,
            1024,
            &[],
            &model,
            None,
            &sink,
            cancel.clone(),
        )
        .await;
        assert!(old.summary.is_none());
        assert_eq!(old.exchanges.len(), index);
        assert!(old.calls.is_empty());
        assert!(
            old.exchanges
                .iter()
                .all(|exchange| !exchange.input.contains(&format!("question {index}")))
        );
    }
    let persisted = store
        .save(
            &scope,
            session,
            rows[20].input.input_id,
            21,
            "cortex-t0",
            "Different racing summary",
        )
        .await
        .unwrap();
    assert!(persisted.text.contains("COPPER-742"));
    assert!(!persisted.text.contains("racing"));
    assert!(
        store
            .latest(&scope, session, Some(rows[10].output.output_id), 4)
            .await
            .unwrap()
            .is_none()
    );
    store
        .save(
            &scope,
            session,
            rows[5].input.input_id,
            6,
            "cortex-t0",
            "Earlier six public turns; no future content",
        )
        .await
        .unwrap();
    let earlier = store
        .latest(&scope, session, Some(rows[10].output.output_id), 4)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(earlier.covered_turn_count, 6);
    let tail = store
        .tail(
            &scope,
            session,
            Some(rows[10].output.output_id),
            Some(earlier.through_input_id),
            20,
            false,
            0,
        )
        .await
        .unwrap();
    assert_eq!(tail.len(), 4);
    assert!(tail.iter().all(|source| {
        rows[6..10]
            .iter()
            .any(|row| row.input.input_id == source.input_id)
    }));
    for foreign in [
        cortex_api::domain::models::storage::AppUser {
            app_id: "cortex".into(),
            user_id: "foreign-owner".into(),
        },
        cortex_api::domain::models::storage::AppUser {
            app_id: "annotations".into(),
            user_id: scope.user_id.clone(),
        },
    ] {
        assert!(
            store
                .latest(&foreign, session, None, 4)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .tail(&foreign, session, None, None, 32, true, 4)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .save(
                    &foreign,
                    session,
                    rows[20].input.input_id,
                    21,
                    "cortex-t0",
                    "Forbidden"
                )
                .await
                .is_err()
        );
    }
    let source_text: String = sqlx::query_scalar("SELECT text FROM chat_inputs WHERE input_id=$1")
        .bind(rows[0].input.input_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(source_text, first.input.text);
    let columns:Vec<String>=sqlx::query_scalar("SELECT column_name FROM information_schema.columns WHERE table_schema=$1 AND table_name='chat_history_summary_links'").bind(&schema).fetch_all(&pool).await.unwrap();
    assert!(
        !columns
            .iter()
            .any(|column| column.contains("text") || column == "summary" || column == "payload")
    );
    drop(sink);
    forward.await.unwrap();
    let mut public_tokens = 0;
    while let Some(event) = rx.recv().await {
        if matches!(
            event.event,
            cortex_api::domain::models::events::NativeEvent::Token(_)
                | cortex_api::domain::models::events::NativeEvent::Thinking { .. }
        ) {
            public_tokens += 1;
        }
    }
    assert_eq!(public_tokens, 0);
    let document:Uuid=sqlx::query_scalar("SELECT document_id FROM chat_history_summary_links WHERE session_id=$1 AND through_input_id=$2").bind(session).bind(rows[20].input.input_id).fetch_one(&pool).await.unwrap();
    sqlx::query("DELETE FROM chats WHERE session_id=$1")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE remote_document_cleanup SET available_at=now()")
        .execute(&pool)
        .await
        .unwrap();
    documents.clean(&pool).await.unwrap();
    assert!(documents.read_history_summary(document, 1).await.is_err());
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
}
