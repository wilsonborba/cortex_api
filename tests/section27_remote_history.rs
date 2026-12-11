use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use cortex_api::core::{config::Config, logs::LogHub, process_numbers};
use cortex_api::dal::{
    local::{
        agent_runs::PostgresAgentRunStore,
        chats::Chats,
        database::{self, Target},
        remote_cli::PostgresRemoteCliStore,
        remote_documents::RemoteDocuments,
    },
    remote::{
        cache::RedisCache,
        event_journal::EventJournal,
        hippocampus::Hippocampus,
        runs::{RunDatabase, RunStore},
        timing::TimingStore,
        usage::RedisLedger,
        web_page::PageReader,
    },
};
use cortex_api::domain::{
    models::{
        driver::{CallInput, CallOutcome, DriverError, DriverEvent, ModelDriver, OutputModel},
        run_record::ModelCall,
        security::{ClassifierUnavailable, InjectionClassifier},
        usage::Pending,
    },
    services::{
        agent_runs::AgentRunService,
        chat_delete::ChatDelete,
        chat_history::ChatHistory,
        chat_runtime::ChatRuntime,
        crawler::WebRetriever,
        exchange_memory::ExchangeMemories,
        extraction::DocumentExtractor,
        files::FileProxy,
        history::History,
        memory_graph::MemoryGraph,
        personas::Personas,
        recall::MemoryRecall,
        remote_cli::RemoteCliService,
        run_evidence::RunEvidence,
        search::WebSearch,
        security::SecurityShield,
        telemetry_reads::TelemetryReads,
        temporary::TemporaryChats,
        thinking::Thinking,
        transcription::AudioTranscriber,
    },
};
use cortex_api::presentation::{AppServices, app_router};

struct NoAudio;
impl AudioTranscriber for NoAudio {
    fn transcribe<'a>(
        &'a self,
        _: &'a cortex_api::domain::models::identity::Caller,
        _: &'a str,
        _: Arc<Vec<u8>>,
        _: &'a cortex_api::domain::services::events::EventSink,
    ) -> Pending<'a, Result<String, process_numbers::ProcessNumber>> {
        Box::pin(async { Err(process_numbers::AUDIO_FAILED) })
    }
}

struct CleanShield;
impl InjectionClassifier for CleanShield {
    fn probability(&self, _: &str) -> Result<f32, ClassifierUnavailable> {
        Ok(0.0)
    }
}

struct DummyDriver;
impl ModelDriver for DummyDriver {
    fn call<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        _: mpsc::UnboundedSender<DriverEvent>,
        _: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            let now = chrono::Utc::now();
            Ok(CallOutcome {
                inspection: None,
                text: "ok response".into(),
                usage: ModelCall {
                    provider_cost_nanodollars: None,
                    images: Some(0),
                    audio: None,
                    role: input.role,
                    model: output.model_id().into(),
                    input_tokens: 10,
                    output_tokens: 5,
                    time_to_first_token_ms: Some(1),
                    total_ms: 2,
                    started_at: now,
                    finished_at: now,
                },
                usage_measured: true,
                error: None,
                load_ms: 0,
                tokens_per_second: None,
                tool_request: None,
            })
        })
    }
}

async fn setup_test_server() -> Option<(String, String, sqlx::PgPool, RemoteCliService)> {
    dotenvy::dotenv().ok();
    let Ok(admin) = database::connect(Target::Test).await else {
        return None;
    };
    let schema = format!("sec27_test_{}", Uuid::now_v7().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .ok()?;
    let options = database::options(Target::Test)
        .ok()?
        .options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .ok()?;
    sqlx::migrate!().run(&pool).await.ok()?;

    let config = Config {
        hippocampus_url: "http://127.0.0.1:1".into(),
        bonsai_enabled: false,
        ..Config::default()
    };
    let (_, cache) = match RedisCache::from_test_environment() {
        Some(pair) => pair,
        None => (
            String::new(),
            RedisCache::new(None, std::time::Duration::from_millis(50)),
        ),
    };
    let docs = RemoteDocuments::new(RunDatabase::Test).ok()?;
    docs.initialize().await.ok()?;
    let remote_cli = RemoteCliService::new(
        Arc::new(PostgresRemoteCliStore::new(pool.clone(), docs)),
        cache.clone(),
        &config,
    );
    let agent_runs = AgentRunService::new(
        Arc::new(PostgresAgentRunStore::new(pool.clone())),
        120_000,
        4,
        2,
        8192,
    )
    .with_remote_cli(remote_cli.clone());

    let run_store = Arc::new(
        RunStore::new(
            &config,
            reqwest::Url::parse("http://127.0.0.1:1/runs").unwrap(),
            "u".into(),
            "p".into(),
        )
        .unwrap(),
    );
    let ledger = Arc::new(RedisLedger::new(
        cache.clone(),
        run_store.clone(),
        config.local_queue_name.into(),
    ));
    let shield = Arc::new(SecurityShield::new(&config, Arc::new(CleanShield)).unwrap());
    let hippocampus = Hippocampus::new(&config).unwrap().with_overview_cache(cache.clone());
    let chats = Chats { pool: pool.clone() };
    let temporary = TemporaryChats::new(&config, cache.clone());
    let personas = Personas {
        hippocampus: hippocampus.clone(),
        shield: shield.clone(),
    };
    let driver: Arc<dyn ModelDriver> = Arc::new(DummyDriver);
    let runtime = Arc::new(ChatRuntime {
        history: History::new(chats.clone(), cache.clone(), &config).unwrap(),
        files: FileProxy {
            hippocampus: hippocampus.clone(),
            extractor: DocumentExtractor::new(&config),
            transcriber: Arc::new(NoAudio),
            temporary: temporary.clone(),
            config: config.clone(),
        },
        temporary,
        recall: MemoryRecall::new(&config, hippocampus.clone(), shield.clone()),
        web: WebRetriever::new(
            &config,
            WebSearch::new(&config).unwrap(),
            PageReader::new(&config).unwrap(),
            shield.clone(),
            driver.clone(),
        ),
        thinking: Thinking::new(&config, driver),
        memories: ExchangeMemories {
            repo: chats.clone(),
            hippocampus: hippocampus.clone(),
        },
        runs: RunEvidence::new(run_store.clone()).with_provider_usage(chats.pool.clone()),
        telemetry: TelemetryReads {
            store: run_store.clone(),
            timing: TimingStore::new(&config, cache.clone()),
            config: config.clone(),
        },
        journal: EventJournal::new(cache.clone(), &config).unwrap(),
        controls: Default::default(),
        agent_runs: agent_runs.clone(),
        personas: personas.clone(),
        shield,
        chats: chats.clone(),
        config: config.clone(),
    });
    let app = app_router(AppServices {
        config: config.clone(),
        runtime,
        personas,
        chat_delete: ChatDelete {
            history: ChatHistory {
                repo: chats.clone(),
                config: config.clone(),
                hippocampus: hippocampus.clone(),
                runs: None,
            },
            hippocampus: hippocampus.clone(),
        },
        telemetry_reads: TelemetryReads {
            store: run_store,
            timing: TimingStore::new(&config, cache.clone()),
            config: config.clone(),
        },
        memory_graph: MemoryGraph {
            hippocampus,
            config: config.clone(),
            records: None,
            cache,
        },
        chats,
        logs: LogHub::new(&config),
        ledger,
        remote_cli: remote_cli.clone(),
        agent_runs,
        android_releases: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    Some((format!("http://{addr}"), schema, admin, remote_cli))
}

#[tokio::test]
async fn section27_turn1_and_followup_early_failures_persist_history_and_emit_ctrl_lifecycle() {
    let Some((base, schema, admin, remote_cli)) = setup_test_server().await else {
        return;
    };
    let client = reqwest::Client::new();

    // 1. Register phone-controlled CLI remote session
    let reg: Value = client
        .post(format!("{base}/remote/sessions"))
        .header("x-uuid", "sec27-user")
        .json(&json!({
            "device_name": "sec27-cli",
            "platform": "linux",
            "workspace_path": "/tmp/ws",
            "phone_control": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let remote_id = reg["data"]["session_id"].as_str().unwrap().to_owned();

    // 2. Turn-1 failure (bonsai25-uncensored requested while bonsai_enabled=false -> MODEL_UNAVAILABLE)
    let turn1_res = client
        .post(format!("{base}/chats"))
        .header("x-uuid", "sec27-user")
        .json(&json!({
            "app_id": "cortex",
            "chat_origin": "cli",
            "model_id": "bonsai25-uncensored",
            "remote_session_id": remote_id,
            "text": "Run diagnostics for turn 1 failure",
            "stream": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(turn1_res.status(), StatusCode::BAD_REQUEST);
    let turn1_body: Value = turn1_res.json().await.unwrap();
    assert!(turn1_body["data"]["error_number"].as_u64().is_some());

    // 3. Verify failed turn-1 chat appears in GET /chats?remote_controlled_only=true&chat_origin=cli
    let listed: Value = client
        .get(format!("{base}/chats?chat_origin=cli&remote_controlled_only=true"))
        .header("x-uuid", "sec27-user")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let chats = listed["data"].as_array().unwrap();
    assert_eq!(chats.len(), 1);
    let failed_sid = chats[0]["session_id"].as_str().unwrap().to_owned();

    // 4. Verify GET /chats/{id}?chat_origin=cli has the failed turn input & failed output + error_number
    let page: Value = client
        .get(format!("{base}/chats/{failed_sid}?chat_origin=cli"))
        .header("x-uuid", "sec27-user")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["data"]["inputs"][0]["text"], "Run diagnostics for turn 1 failure");
    assert_eq!(page["data"]["outputs"][0]["status"], "failed");

    // 5. Verify ChatRuntime published durable turn_lifecycle failed event to ctrl_events_since
    let (ctrl_events, _) = remote_cli
        .ctrl_events_since(&remote_id, "sec27-user", 0)
        .await
        .unwrap();
    assert!(ctrl_events.iter().any(|ev| {
        ev.kind == cortex_api::domain::services::remote_cli::RemoteEventKind::TurnEnd
            && ev.payload["status"] == "failed"
            && ev.payload["turn_id"].as_str().is_some()
            && ev.payload["message"]
                .as_str()
                .is_some_and(|m| m.contains("error "))
    }));

    // 6. Follow-up input on existing chat failing in Accept (bad workspace_context_file_id)
    let turn2_res = client
        .post(format!("{base}/chats/{failed_sid}/inputs?chat_origin=cli"))
        .header("x-uuid", "sec27-user")
        .json(&json!({
            "model_id": "cortex-t0",
            "text": "Follow-up with bad workspace file",
            "workspace_context_file_id": "not-a-uuid",
            "stream": false
        }))
        .send()
        .await
        .unwrap();
    assert!(!turn2_res.status().is_success(), "expected error HTTP status for rejected Accept, got {}", turn2_res.status());

    let page2: Value = client
        .get(format!("{base}/chats/{failed_sid}?chat_origin=cli"))
        .header("x-uuid", "sec27-user")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page2["data"]["outputs"].as_array().unwrap().len(), 2);
    assert!(page2["data"]["outputs"].as_array().unwrap().iter().all(|o| o["status"] == "failed"));

    let _ = sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&admin)
        .await;
}
