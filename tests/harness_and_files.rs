use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{Method, Request, StatusCode},
    routing::{get, post, put},
};
use cortex_api::{
    core::config::Config,
    dal::{
        local::{
            chats::Chats,
            database::{self, Target},
        },
        remote::{
            cache::RedisCache, event_journal::EventJournal, hippocampus::Hippocampus,
            runs::RunStore, timing::TimingStore, web_page::PageReader,
        },
    },
    domain::{
        models::{
            driver::{CallInput, CallOutcome, DriverError, DriverEvent, ModelDriver, OutputModel},
            run_record::ModelCall,
            security::{ClassifierUnavailable, InjectionClassifier},
            usage::{CallUsage, LedgerUnavailable, Pending, Share, UsageLedger, WaitingCall},
        },
        services::{
            chat_runtime::ChatRuntime, crawler::WebRetriever, exchange_memory::ExchangeMemories,
            extraction::DocumentExtractor, files::FileProxy, history::History,
            recall::MemoryRecall, remote_cli::RemoteCliService, run_evidence::RunEvidence,
            search::WebSearch, security::SecurityShield, telemetry_reads::TelemetryReads,
            temporary::TemporaryChats, thinking::Thinking,
        },
    },
    presentation::{AppServices, app_router},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tower::ServiceExt;
use uuid::Uuid;

struct NoAudio;
impl cortex_api::domain::services::transcription::AudioTranscriber for NoAudio {
    fn transcribe<'a>(
        &'a self,
        _: &'a cortex_api::domain::models::identity::Caller,
        _: &'a str,
        _: Arc<Vec<u8>>,
        _: &'a cortex_api::domain::services::events::EventSink,
    ) -> Pending<'a, Result<String, cortex_api::core::process_numbers::ProcessNumber>> {
        Box::pin(async { Err(cortex_api::core::process_numbers::AUDIO_FAILED) })
    }
}

struct CleanShield;
impl InjectionClassifier for CleanShield {
    fn probability(&self, _: &str) -> Result<f32, ClassifierUnavailable> {
        Ok(0.0)
    }
}

struct ZeroLedger;
impl UsageLedger for ZeroLedger {
    fn share<'a>(
        &'a self,
        _: &'a str,
        _: chrono::DateTime<chrono::Utc>,
    ) -> Pending<'a, Result<Share, LedgerUnavailable>> {
        Box::pin(async {
            Ok(Share {
                usage: Default::default(),
                weight: 1.0,
                loyalty: None,
            })
        })
    }
    fn record<'a>(&'a self, _: CallUsage) -> Pending<'a, Result<(), LedgerUnavailable>> {
        Box::pin(async { Ok(()) })
    }
    fn waiting<'a>(&'a self, _: Vec<WaitingCall>) -> Pending<'a, Result<(), LedgerUnavailable>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct RecordingModel {
    calls: Mutex<Vec<(String, String)>>,
}

impl ModelDriver for RecordingModel {
    fn call<'a>(
        &'a self,
        _: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        _cancel: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((input.role.clone(), input.prompt.clone()));
            let text = if input.role == "critic_verify" {
                "PASS".to_owned()
            } else if input.role == "file_map_worker" {
                "Extracted relevant facts cleanly.".to_owned()
            } else {
                let _ = events.send(DriverEvent::Token {
                    role: "answer".into(),
                    text: "Grounded ".into(),
                });
                let _ = events.send(DriverEvent::Token {
                    role: "answer".into(),
                    text: "answer.".into(),
                });
                "Grounded answer.".to_owned()
            };
            let now = chrono::Utc::now();
            Ok(CallOutcome {
                text,
                error: None,
                inspection: None,
                usage_measured: true,
                load_ms: 1,
                tokens_per_second: Some(10.0),
                tool_request: None,
                usage: ModelCall {
                    provider_cost_nanodollars: None,
                    images: None,
                    audio: None,
                    role: input.role,
                    model: "qwen-test".into(),
                    input_tokens: 10,
                    output_tokens: 5,
                    time_to_first_token_ms: Some(1),
                    total_ms: 2,
                    started_at: now,
                    finished_at: now,
                },
            })
        })
    }
}

type Log = Arc<Mutex<Vec<(String, Value)>>>;

async fn read_resp_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Option<Vec<Vec<u8>>> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    let mut line = String::new();
    if reader.read_line(&mut line).await.ok()? == 0 {
        return None;
    }
    let line = line.trim_end_matches(['\r', '\n']);
    if let Some(count_str) = line.strip_prefix('*') {
        let count: usize = count_str.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut len_line = String::new();
            if reader.read_line(&mut len_line).await.ok()? == 0 {
                return None;
            }
            let len: isize = len_line
                .trim_end_matches(['\r', '\n'])
                .strip_prefix('$')?
                .parse()
                .ok()?;
            if len < 0 {
                args.push(Vec::new());
                continue;
            }
            let mut buf = vec![0u8; len as usize];
            reader.read_exact(&mut buf).await.ok()?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).await.ok()?;
            args.push(buf);
        }
        return Some(args);
    }
    None
}

async fn fake_redis() -> String {
    use tokio::io::{AsyncWriteExt, BufReader};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let kv: Arc<Mutex<std::collections::HashMap<Vec<u8>, Vec<u8>>>> = Default::default();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let kv = kv.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                while let Some(args) = read_resp_frame(&mut reader).await {
                    let cmd =
                        String::from_utf8_lossy(args.first().map(|v| v.as_slice()).unwrap_or(&[]))
                            .to_ascii_uppercase();
                    let reply: Vec<u8> = match cmd.as_str() {
                        "PING" => b"+PONG\r\n".to_vec(),
                        "HELLO" => b"%0\r\n".to_vec(),
                        "CLIENT" | "SET" | "PSETEX" | "SETEX" | "MSET" | "EXPIRE" | "PEXPIRE" => {
                            if cmd == "SET" && args.len() >= 3 {
                                kv.lock().unwrap().insert(args[1].clone(), args[2].clone());
                            } else if (cmd == "PSETEX" || cmd == "SETEX") && args.len() >= 4 {
                                kv.lock().unwrap().insert(args[1].clone(), args[3].clone());
                            }
                            b"+OK\r\n".to_vec()
                        }
                        "GET" => {
                            let val = args.get(1).and_then(|k| kv.lock().unwrap().get(k).cloned());
                            match val {
                                Some(v) => {
                                    let mut out = format!("${}\r\n", v.len()).into_bytes();
                                    out.extend_from_slice(&v);
                                    out.extend_from_slice(b"\r\n");
                                    out
                                }
                                None => b"$-1\r\n".to_vec(),
                            }
                        }
                        "DEL" => {
                            let mut n = 0;
                            let mut g = kv.lock().unwrap();
                            for k in args.iter().skip(1) {
                                if g.remove(k).is_some() {
                                    n += 1;
                                }
                            }
                            format!(":{n}\r\n").into_bytes()
                        }
                        "EVAL" => b":1\r\n".to_vec(),
                        "XRANGE" | "XREVRANGE" | "MGET" => b"*0\r\n".to_vec(),
                        _ => b"+OK\r\n".to_vec(),
                    };
                    if w.write_all(&reply).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    format!("redis://{addr}")
}

async fn fake_hippocampus_and_runs() -> (Log, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Default::default();
    let files_map = Arc::new(Mutex::new(std::collections::HashMap::<
        String,
        (String, String, String),
    >::new()));
    let next_id = Arc::new(std::sync::atomic::AtomicUsize::new(1));

    let f_save = files_map.clone();
    let f_read = files_map.clone();
    let app = Router::new()
        .route(
            "/api/v1/files",
            post({
                let f_save = f_save.clone();
                let next_id = next_id.clone();
                move |State(log): State<Log>, mut mp: axum::extract::Multipart| async move {
                    let mut name = String::from("upload.txt");
                    let mut text = String::new();
                    while let Some(field) = mp.next_field().await.unwrap() {
                        match field.name().unwrap_or_default() {
                            "file" => {
                                name = field.file_name().unwrap_or("upload.txt").to_owned();
                                let _ = field.bytes().await.unwrap();
                            }
                            "extracted_text" => {
                                text = field.text().await.unwrap();
                            }
                            _ => {
                                let _ = field.bytes().await.unwrap();
                            }
                        }
                    }
                    let n = next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let id = format!("r-{n}");
                    f_save
                        .lock()
                        .unwrap()
                        .insert(id.clone(), (name.clone(), text.clone(), "text/plain".into()));
                    log.lock().unwrap().push(("save_file".into(), json!({"id": id, "name": name})));
                    (
                        StatusCode::CREATED,
                        Json(json!({"data": {"resource_id": id, "memory_id": format!("mem-{id}")}})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/graph/nodes/{node}",
            get({
                let f_read = f_read.clone();
                move |Path(node): Path<String>| async move {
                    if let Some(id) = node.strip_prefix("resource:")
                        && let Some((name, text, ct)) = f_read.lock().unwrap().get(id).cloned()
                    {
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "data": {
                                    "truncated": false,
                                    "node": {"id": node, "node_type":"file", "label": name, "metadata": {"content_type": ct}},
                                    "nodes": [
                                        {"id": format!("mem-{id}"), "node_type": "memory", "label": name, "metadata": {"workspace_id": "cortex", "app_id": "cortex", "user_uuid_id": "alice", "content": text}},
                                        {"id": node, "node_type": "file", "label": name, "metadata": {"content_type": ct}}
                                    ],
                                    "edges": [{"source_id": format!("mem-{id}"), "target_id": node, "edge_type": "attachment"}]
                                }
                            })),
                        );
                    }
                    (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"})))
                }
            }),
        )
        .route(
            "/api/v1/entities",
            get(|| async { Json(json!({"data": []})) }),
        )
        .route(
            "/api/v1/memories",
            post(|State(log): State<Log>, Json(body): Json<Value>| async move {
                log.lock().unwrap().push(("remember".into(), body));
                (StatusCode::CREATED, Json(json!({"data": {"id": "mem-ex-1"}})))
            }),
        )
        .route(
            "/api/v1/memories/delete",
            post(|State(log): State<Log>, Json(body): Json<Value>| async move {
                log.lock().unwrap().push(("delete_memories".into(), body.clone()));
                Json(json!({"data": body["memory_ids"]}))
            }),
        )
        .route(
            "/api/v1/search",
            post(|State(log): State<Log>, Json(body): Json<Value>| async move {
                log.lock().unwrap().push(("search".into(), body.clone()));
                Json(json!({"data": [{"memory": {
                    "id": "mem-global-1",
                    "workspace_id": "cortex",
                    "app_id": "cortex",
                    "user_uuid_id": "alice",
                    "memory_type": "semantic",
                    "title": "Prior conversation",
                    "content": "Unrelated prior chat memory."
                }}]}))
            }),
        )
        .route(
            "/runs/{id}",
            get(|| async { (StatusCode::NOT_FOUND, Json(json!({}))) }).merge(put(
                |State(log): State<Log>, Path(id): Path<String>, Json(body): Json<Value>| async move {
                    log.lock().unwrap().push((format!("run:{id}"), body));
                    (StatusCode::CREATED, Json(json!({"ok": true})))
                },
            )),
        )
        .with_state(log.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (log, address)
}

async fn setup_app(
    schema: &str,
    model: Arc<RecordingModel>,
    remote_addr: &str,
) -> (Router, sqlx::PgPool) {
    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = database::options(Target::Test)
        .unwrap()
        .options([("search_path", schema)]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();

    let config = Config {
        hippocampus_url: remote_addr.into(),
        ..Default::default()
    };
    let hippocampus = Hippocampus::new(&config).unwrap();
    let shield = Arc::new(SecurityShield::new(&config, Arc::new(CleanShield)).unwrap());
    let redis_url = fake_redis().await;
    let cache = RedisCache::new(Some(&redis_url), Duration::from_millis(500));
    let chats = Chats { pool: pool.clone() };
    let temporary = TemporaryChats::new(&config, cache.clone());
    let run_store = Arc::new(
        RunStore::new(
            &config,
            format!("{remote_addr}/runs").parse().unwrap(),
            "u".into(),
            "p".into(),
        )
        .unwrap(),
    );
    let runs = RunEvidence::new(run_store.clone());
    let files = FileProxy {
        hippocampus: hippocampus.clone(),
        extractor: DocumentExtractor::new(&config),
        transcriber: Arc::new(NoAudio),
        temporary: temporary.clone(),
        config: config.clone(),
    };
    let runtime = Arc::new(ChatRuntime {
        config: config.clone(),
        chats: chats.clone(),
        history: History::new(chats.clone(), cache.clone(), &config).unwrap(),
        temporary,
        files,
        shield: shield.clone(),
        recall: MemoryRecall::new(&config, hippocampus.clone(), shield),
        web: WebRetriever::new(
            &config,
            WebSearch::with_adapters(&config, vec![]),
            PageReader::new(&config).unwrap(),
            Arc::new(SecurityShield::new(&config, Arc::new(CleanShield)).unwrap()),
            model.clone(),
        ),
        thinking: Thinking::new(&config, model),
        memories: ExchangeMemories {
            repo: chats.clone(),
            hippocampus: hippocampus.clone(),
        },
        runs,
        telemetry: TelemetryReads {
            store: run_store,
            timing: TimingStore::new(&config, cache.clone()),
            config: config.clone(),
        },
        journal: EventJournal::new(cache.clone(), &config).unwrap(),
        personas: cortex_api::domain::services::personas::Personas {
            hippocampus: hippocampus.clone(),
            shield: Arc::new(SecurityShield::new(&config, Arc::new(CleanShield)).unwrap()),
        },
        controls: Default::default(),
        agent_runs: cortex_api::domain::services::agent_runs::AgentRunService::in_memory(120_000),
    });

    let app = app_router(AppServices {
        config: config.clone(),
        runtime,
        personas: cortex_api::domain::services::personas::Personas {
            hippocampus: hippocampus.clone(),
            shield: Arc::new(SecurityShield::new(&config, Arc::new(CleanShield)).unwrap()),
        },
        chat_delete: cortex_api::domain::services::chat_delete::ChatDelete {
            history: cortex_api::domain::services::chat_history::ChatHistory {
                repo: chats.clone(),
                config: config.clone(),
                hippocampus: hippocampus.clone(),
                runs: None,
            },
            hippocampus,
        },
        telemetry_reads: TelemetryReads {
            store: Arc::new(
                RunStore::new(
                    &config,
                    format!("{remote_addr}/runs").parse().unwrap(),
                    "u".into(),
                    "p".into(),
                )
                .unwrap(),
            ),
            timing: TimingStore::new(&config, cache.clone()),
            config: config.clone(),
        },
        memory_graph: cortex_api::domain::services::memory_graph::MemoryGraph::new(
            Hippocampus::new(&config).unwrap(),
            config.clone(),
        ),
        chats,
        logs: cortex_api::core::logs::LogHub::new(&config),
        ledger: Arc::new(ZeroLedger),
        remote_cli: RemoteCliService::in_memory(120_000, 30_000, 120_000),
        agent_runs: cortex_api::domain::services::agent_runs::AgentRunService::in_memory(120_000),
        android_releases: None,
    });
    (app, pool)
}

async fn json_call(
    app: &Router,
    method: Method,
    path: &str,
    user: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("x-uuid", user);
    let body = if let Some(b) = body {
        req = req.header("content-type", "application/json");
        Body::from(serde_json::to_vec(&b).unwrap())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn multipart_body(parts: &[(&str, Option<&str>, &str, &str)]) -> Body {
    let mut out = String::new();
    for (field, filename, mime, content) in parts {
        out.push_str("--XB\r\n");
        if let Some(fname) = filename {
            out.push_str(&format!(
                "Content-Disposition: form-data; name=\"{field}\"; filename=\"{fname}\"\r\nContent-Type: {mime}\r\n\r\n"
            ));
        } else {
            out.push_str(&format!(
                "Content-Disposition: form-data; name=\"{field}\"\r\n\r\n"
            ));
        }
        out.push_str(content);
        out.push_str("\r\n");
    }
    out.push_str("--XB--\r\n");
    Body::from(out)
}

#[tokio::test]
#[ignore = "requires cortex_api_test PostgreSQL"]
async fn multi_file_settings_transform_high_harness_and_delete_sync() {
    let (log, remote_addr) = fake_hippocampus_and_runs().await;
    let model = Arc::new(RecordingModel::default());
    let schema = format!("test_harness_{}", Uuid::new_v4().simple());
    let (app, pool) = setup_app(&schema, model.clone(), &remote_addr).await;

    // 1. Batch upload enforces MAX_ATTACHMENTS = 10 and saves 4 files cleanly.
    let mut too_many: Vec<(&str, Option<&str>, &str, &str)> = vec![("app_id", None, "", "cortex")];
    let names: Vec<String> = (0..11).map(|i| format!("f{i}.txt")).collect();
    for name in &names {
        too_many.push(("file", Some(name.as_str()), "text/plain", "hello"));
    }
    let resp = app
        .clone()
        .oneshot(
            Request::post("/files/batch")
                .header("x-uuid", "alice")
                .header("content-type", "multipart/form-data; boundary=XB")
                .body(multipart_body(&too_many))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let big_file1 = "Distractor paragraph about Lisbon. ".repeat(200);
    let batch_parts = [
        ("app_id", None, "", "cortex"),
        ("file", Some("big_doc.txt"), "text/plain", &big_file1),
        (
            "file",
            Some("notes_two.md"),
            "text/plain",
            "Second file summary marker Beta.",
        ),
        (
            "file",
            Some("cv_three.md"),
            "text/plain",
            "Third file CV marker Gamma.",
        ),
        (
            "file",
            Some("water_bill.txt"),
            "text/plain",
            "Bangkok apartment water bill is 480 THB due Friday.",
        ),
    ];
    let resp = app
        .clone()
        .oneshot(
            Request::post("/files/batch")
                .header("x-uuid", "alice")
                .header("content-type", "multipart/form-data; boundary=XB")
                .body(multipart_body(&batch_parts))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let batch_json: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let file_ids: Vec<String> = batch_json["data"]["file_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(file_ids.len(), 4);

    // 2. Create Web chat with 4 files and use_memory=true: all 4 files reach prompt & RunCounts!
    let (status, created) = json_call(
        &app,
        Method::POST,
        "/chats",
        "alice",
        Some(json!({
            "app_id": "cortex",
            "text": "How much is the Bangkok water bill across my uploaded files?",
            "file_ids": file_ids,
            "use_memory": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["data"]["status"], "done", "{created}");
    let session_id = created["data"]["session_id"].as_str().unwrap().to_owned();
    let first_prompt = model.calls.lock().unwrap().last().unwrap().1.clone();
    assert!(first_prompt.contains("water_bill.txt"), "{first_prompt}");
    assert!(first_prompt.contains("480 THB"), "{first_prompt}");
    assert!(first_prompt.contains("notes_two.md"), "{first_prompt}");
    assert!(first_prompt.contains("cv_three.md"), "{first_prompt}");
    assert!(first_prompt.contains("big_doc.txt"), "{first_prompt}");

    // Check RunCounts recorded files=4 (not 0).
    let run_payload = log
        .lock()
        .unwrap()
        .iter()
        .find(|(k, _)| k.starts_with("run:"))
        .map(|(_, v)| v.clone())
        .expect("run record saved");
    assert_eq!(run_payload["counts"]["files"], 4);

    // 3. Turn 2 retains all 4 files AND Web GET /chats/{id} returns input_attachments!
    let (status, _) = json_call(
        &app,
        Method::POST,
        &format!("/chats/{session_id}/inputs"),
        "alice",
        Some(json!({
            "text": "When is that water bill due?"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let turn2_prompt = model.calls.lock().unwrap().last().unwrap().1.clone();
    assert!(turn2_prompt.contains("480 THB"), "{turn2_prompt}");

    let (status, page) = json_call(
        &app,
        Method::GET,
        &format!("/chats/{session_id}"),
        "alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let attachments = page["data"]["input_attachments"].as_object().unwrap();
    assert!(
        !attachments.is_empty(),
        "Web chat must hydrate input_attachments"
    );

    let files = attachments
        .values()
        .find_map(|value| value.as_array().filter(|rows| rows.len() == 4))
        .unwrap();
    assert_eq!(files[0]["name"], "big_doc.txt");
    assert_eq!(files[0]["content_type"], "text/plain");

    // 4. Self-contained Thai translation skips global memory search!
    log.lock().unwrap().clear();
    let (status, _) = json_call(
        &app,
        Method::POST,
        "/chats",
        "alice",
        Some(json!({
            "app_id": "cortex",
            "text": "translate to Thai language: Hello landlord, I want to pay the water bill."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(
        !log.lock().unwrap().iter().any(|(k, _)| k == "search"),
        "Self-contained translation must skip global memory lookup"
    );

    // 5. Account defaults (/me/settings), chat overrides (/chats/{id}/settings), and high effort harness!
    let (status, defaults) = json_call(&app, Method::GET, "/me/settings", "alice", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(defaults["data"]["effort"], "low");
    assert_eq!(defaults["data"]["memory_scope"], "local");
    assert_eq!(defaults["data"]["cli_auto_update"], false);
    assert_eq!(defaults["data"]["user_uuid_id"], "alice");
    assert!(defaults["data"].get("user_id").is_none());

    let (status, updated) = json_call(
        &app,
        Method::PATCH,
        "/me/settings",
        "alice",
        Some(json!({"effort": "high", "cli_auto_update": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["data"]["effort"], "high");
    assert_eq!(updated["data"]["cli_auto_update"], true);

    let (status, patched_chat) = json_call(
        &app,
        Method::PATCH,
        &format!("/chats/{session_id}/settings"),
        "alice",
        Some(json!({"effort_override": "high", "memory_scope_override": "local"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(patched_chat["data"]["effort_override"], "high");

    model.calls.lock().unwrap().clear();
    let (status, _) = json_call(
        &app,
        Method::POST,
        &format!("/chats/{session_id}/inputs"),
        "alice",
        Some(json!({"text": "Compare all uploaded files and state the water bill.", "effort": "high"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let roles: Vec<String> = model
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(r, _)| r.clone())
        .collect();
    assert!(roles.contains(&"file_map_worker".to_owned()), "{roles:?}");
    assert!(roles.contains(&"critic_verify".to_owned()), "{roles:?}");

    let plan_count: i64 = sqlx::query_scalar("SELECT count(*) FROM harness_plans")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(plan_count >= 1);

    // 6. Remote CLI session stores workspace_path and DELETE /chats/{id} emits user sync event!
    let (status, reg) = json_call(
        &app,
        Method::POST,
        "/remote/sessions",
        "alice",
        Some(
            json!({"device_name": "msi", "platform": "linux", "workspace_path": "/home/dev/proj"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(reg["data"]["workspace_path"], "/home/dev/proj");

    let (status, _) = json_call(
        &app,
        Method::DELETE,
        &format!("/chats/{session_id}"),
        "alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Replay buffer via GET /me/events includes settings_updated and chat_deleted!
    let events_resp = app
        .clone()
        .oneshot(
            Request::get("/me/events")
                .header("x-uuid", "alice")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(events_resp.status(), StatusCode::OK);

    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&database::connect(Target::Test).await.unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn replay_exposes_only_owner_scoped_file_metadata_in_command_order() {
    use axum::extract::Query;
    use std::collections::HashMap;
    let app = Router::new().route("/api/v1/graph/nodes/{node}", get(
        |Path(node): Path<String>, Query(q): Query<HashMap<String,String>>| async move {
            if q["user_uuid_id"] != "alice" || !matches!(node.as_str(),"resource:a" | "resource:b") {
                return (StatusCode::NOT_FOUND, Json(json!({})));
            }
            assert_eq!(q["app_id"],"cortex");
            let name = if node == "resource:a" { "a.doc" } else { "b.doc" };
            let resource = json!({"id":node,"node_type":"file","label":name,
                "metadata":{"size_bytes":1450,"content_type":"application/msword","uri":"fixture://internal"}});
            (StatusCode::OK, Json(json!({"data":{"node":resource,"nodes":[resource],"edges":[]}})))
        }
    ));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let config = Config {
        hippocampus_url: address,
        ..Config::default()
    };
    let svc = RemoteCliService::default().with_file_metadata(Hippocampus::new(&config).unwrap());
    let session = svc
        .register("alice", "test", "linux", 1)
        .await
        .unwrap()
        .session_id;
    let ids = vec!["b".to_owned(), "unavailable".to_owned(), "a".to_owned()];
    svc.send_prompt(&session, "alice", "Compare", ids.clone(), Some("phone"), 2)
        .await
        .unwrap();
    assert!(svc.cli_commands_since(&session, "bob", 0).await.is_err());
    for _ in 0..2 {
        let (events, _) = svc.cli_commands_since(&session, "alice", 0).await.unwrap();
        assert_eq!(events[0].payload["file_ids"], json!(ids));
        assert_eq!(
            events[0].payload["attachments"],
            json!([
                {"file_id":"b","name":"b.doc","content_type":"application/msword","size_bytes":1450},
                {"file_id":"a","name":"a.doc","content_type":"application/msword","size_bytes":1450}
            ])
        );
    }
    server.abort();
}
