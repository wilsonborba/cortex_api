use axum::{
    Json, Router,
    extract::{Multipart, Path, Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::collections::{HashMap, HashSet};
use std::path::{Path as StdPath, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use tempfile::TempDir;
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
        model_profile::ModelProfile,
        security::{ClassifierUnavailable, InjectionClassifier},
        usage::{CallUsage, LedgerUnavailable, Pending, Share, Usage, UsageLedger, WaitingCall},
    },
    services::{
        agent_runs::AgentRunService,
        balancer::Scheduler,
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

struct BenchLedger;
impl UsageLedger for BenchLedger {
    fn share<'a>(
        &'a self,
        _: &'a str,
        _: chrono::DateTime<chrono::Utc>,
    ) -> Pending<'a, Result<Share, LedgerUnavailable>> {
        Box::pin(async {
            Ok(Share {
                usage: Usage::default(),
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

struct BorrowedPrism {
    client: reqwest::Client,
    base: String,
}

impl cortex_api::dal::remote::prism::PrismProcessControl for BorrowedPrism {
    fn ensure<'a>(
        &'a self,
        _: &'a Config,
        profile: ModelProfile,
        _: &'a mut watch::Receiver<bool>,
    ) -> Pending<'a, Result<(), DriverError>> {
        Box::pin(async move {
            if self.is_running(profile).await? {
                Ok(())
            } else {
                Err(DriverError::Ollama)
            }
        })
    }

    fn stop<'a>(&'a self) -> Pending<'a, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn is_running<'a>(&'a self, profile: ModelProfile) -> Pending<'a, Result<bool, DriverError>> {
        Box::pin(async move {
            let response = self
                .client
                .get(format!("{}/v1/models", self.base))
                .send()
                .await
                .map_err(|_| DriverError::Ollama)?;
            if !response.status().is_success() {
                return Ok(false);
            }
            let value: Value = response.json().await.map_err(|_| DriverError::Ollama)?;
            Ok(value["data"].as_array().is_some_and(|models| {
                models
                    .iter()
                    .any(|m| Some(m["id"].as_str().unwrap_or("")) == profile.runtime_alias())
            }))
        })
    }
}

#[derive(Default, Clone, Serialize)]
struct TaskDriverStats {
    llm_calls: u64,
    llm_failures: u64,
    input_tokens: u64,
    output_tokens: u64,
    usage_measured_calls: u64,
    llm_total_ms: u64,
    llm_ttft_ms: Option<u64>,
}

struct BenchDriver {
    router: Arc<cortex_api::dal::remote::model_router::ModelRouter>,
    active_task: Mutex<String>,
    stats: Mutex<HashMap<String, TaskDriverStats>>,
}

impl BenchDriver {
    fn new(router: Arc<cortex_api::dal::remote::model_router::ModelRouter>) -> Self {
        Self {
            router,
            active_task: Mutex::new("none".into()),
            stats: Mutex::new(HashMap::new()),
        }
    }

    fn set_task(&self, id: &str) {
        eprintln!("[BENCH] starting {id}...");
        *self.active_task.lock().unwrap() = id.to_owned();
    }

    fn take_stats(&self, id: &str) -> TaskDriverStats {
        self.stats.lock().unwrap().remove(id).unwrap_or_default()
    }
}

impl ModelDriver for BenchDriver {
    fn call<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        cancel: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            let task_id = self.active_task.lock().unwrap().clone();
            let result = self.router.call(output, input, events, cancel).await;
            let mut map = self.stats.lock().unwrap();
            let entry = map.entry(task_id).or_default();
            entry.llm_calls += 1;
            match &result {
                Ok(outcome) => {
                    entry.input_tokens = entry.input_tokens.saturating_add(outcome.usage.input_tokens);
                    entry.output_tokens = entry.output_tokens.saturating_add(outcome.usage.output_tokens);
                    if outcome.usage_measured {
                        entry.usage_measured_calls += 1;
                    }
                    entry.llm_total_ms = entry.llm_total_ms.saturating_add(outcome.usage.total_ms);
                    if entry.llm_ttft_ms.is_none() {
                        entry.llm_ttft_ms = outcome.usage.time_to_first_token_ms;
                    }
                }
                Err(_) => {
                    entry.llm_failures += 1;
                }
            }
            result
        })
    }
}

#[derive(Clone)]
struct StubFile {
    resource_id: String,
    memory_id: String,
    name: String,
    content_type: String,
    workspace_id: String,
    app_id: String,
    user_id: String,
    extracted_text: String,
    bytes: Vec<u8>,
}

type StubHippoState = Arc<Mutex<HashMap<String, StubFile>>>;

async fn spawn_stub_hippocampus() -> String {
    let state: StubHippoState = Arc::new(Mutex::new(HashMap::new()));
    let router = Router::new()
        .route(
            "/api/v1/files",
            post(|State(db): State<StubHippoState>, mut form: Multipart| async move {
                let mut workspace_id = "cortex".to_owned();
                let mut app_id = "cortex".to_owned();
                let mut user_id = String::new();
                let mut extracted_text = String::new();
                let mut name = "upload.txt".to_owned();
                let mut content_type = "text/plain".to_owned();
                let mut bytes = Vec::new();
                while let Ok(Some(field)) = form.next_field().await {
                    match field.name().unwrap_or_default() {
                        "workspace_id" => workspace_id = field.text().await.unwrap_or_default(),
                        "app_id" => app_id = field.text().await.unwrap_or_default(),
                        "user_uuid_id" => user_id = field.text().await.unwrap_or_default(),
                        "extracted_text" => extracted_text = field.text().await.unwrap_or_default(),
                        "file" => {
                            if let Some(fname) = field.file_name() {
                                name = fname.to_owned();
                            }
                            if let Some(ct) = field.content_type() {
                                content_type = ct.to_owned();
                            }
                            bytes = field.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
                        }
                        _ => {}
                    }
                }
                let resource_id = Uuid::now_v7().to_string();
                let memory_id = format!("mem-{resource_id}");
                db.lock().unwrap().insert(
                    resource_id.clone(),
                    StubFile {
                        resource_id: resource_id.clone(),
                        memory_id: memory_id.clone(),
                        name,
                        content_type,
                        workspace_id,
                        app_id,
                        user_id,
                        extracted_text,
                        bytes,
                    },
                );
                (
                    StatusCode::CREATED,
                    Json(json!({
                        "data": {
                            "resource_id": resource_id,
                            "memory_id": memory_id,
                        }
                    })),
                )
            }),
        )
        .route(
            "/api/v1/graph/nodes/{node}",
            get(
                |State(db): State<StubHippoState>,
                 Path(node): Path<String>,
                 Query(q): Query<HashMap<String, String>>| async move {
                    let id = node.strip_prefix("resource:").unwrap_or(&node);
                    let guard = db.lock().unwrap();
                    let Some(f) = guard.get(id) else {
                        return (StatusCode::NOT_FOUND, Json(json!({}))).into_response();
                    };
                    if let Some(user) = q.get("user_uuid_id")
                        && user != &f.user_id
                    {
                        return (StatusCode::NOT_FOUND, Json(json!({}))).into_response();
                    }
                    Json(json!({
                        "data": {
                            "node": {
                                "id": format!("resource:{}", f.resource_id),
                                "label": f.name,
                                "node_type": "file",
                                "metadata": {
                                    "content_type": f.content_type,
                                    "size_bytes": f.bytes.len(),
                                }
                            },
                            "nodes": [{
                                "id": f.memory_id,
                                "node_type": "memory",
                                "metadata": {
                                    "workspace_id": f.workspace_id,
                                    "app_id": f.app_id,
                                    "user_uuid_id": f.user_id,
                                    "content": f.extracted_text,
                                }
                            }],
                            "edges": [{
                                "source_id": f.memory_id,
                                "target_id": format!("resource:{}", f.resource_id),
                            }]
                        }
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/api/v1/resources/{id}/content",
            get(|State(db): State<StubHippoState>, Path(id): Path<String>| async move {
                let guard = db.lock().unwrap();
                let Some(f) = guard.get(&id) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                ([(header::CONTENT_TYPE, f.content_type.clone())], f.bytes.clone()).into_response()
            }),
        )
        .route(
            "/api/v1/memories",
            post(|| async {
                (
                    StatusCode::CREATED,
                    Json(json!({"data":{"id": format!("mem-{}", Uuid::now_v7())}})),
                )
            }),
        )
        .route(
            "/api/v1/memories/delete",
            post(|| async { Json(json!({"data":{"deleted":0}})) }),
        )
        .route(
            "/api/v1/search",
            post(|| async { Json(json!({"data":[]})) }),
        )
        .route(
            "/api/v1/entities/match",
            post(|| async { Json(json!({"data":[]})) }),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

async fn spawn_stub_run_store() -> String {
    type Docs = Arc<Mutex<HashMap<String, Value>>>;
    let docs: Docs = Docs::default();
    let router = Router::new()
        .route(
            "/runs/_all_docs",
            post(|State(db): State<Docs>, Json(body): Json<Value>| async move {
                let db = db.lock().unwrap();
                let rows = body["keys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|key| {
                        let id = key.as_str()?;
                        Some(match db.get(id) {
                            Some(value) => json!({"id": id, "key": id, "doc": value}),
                            None => json!({"key": id, "error": "not_found"}),
                        })
                    })
                    .collect::<Vec<_>>();
                Json(json!({"rows": rows}))
            }),
        )
        .route(
            "/runs/{id}",
            get(|State(db): State<Docs>, Path(id): Path<String>| async move {
                match db.lock().unwrap().get(&id).cloned() {
                    Some(v) => Json(v).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            })
            .put(|State(db): State<Docs>, Path(id): Path<String>, Json(body): Json<Value>| async move {
                db.lock().unwrap().insert(id, body);
                Json(json!({"ok": true}))
            }),
        )
        .with_state(docs);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}/runs")
}

#[derive(Default, Clone, Serialize)]
struct ResourceMetrics {
    samples: u64,
    peak_cpu_percent: f64,
    peak_rss_mb: f64,
    peak_vram_mb: u64,
}

fn find_llama_server_pid() -> Option<u32> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let cmd = String::from_utf8_lossy(&cmdline);
        if cmd.contains("llama-server") {
            return Some(pid);
        }
    }
    None
}

fn read_proc_rss_mb(pid: u32) -> Option<f64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: f64 = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())?;
            return Some(kb / 1024.0);
        }
    }
    None
}

fn read_proc_cpu_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let after = stat.get(rparen + 2..)?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    // fields[11] = utime (14th column overall), fields[12] = stime (15th column)
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
}

fn read_gpu_vram_mb() -> Option<u64> {
    let out = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<u64>().ok())
        .max()
}

fn spawn_resource_monitor(stop: Arc<AtomicBool>) -> tokio::task::JoinHandle<ResourceMetrics> {
    tokio::task::spawn_blocking(move || {
        let mut metrics = ResourceMetrics::default();
        let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let llama_pid = find_llama_server_pid();
        let self_pid = std::process::id();
        let mut prev_llama = llama_pid.and_then(read_proc_cpu_ticks);
        let mut prev_self = read_proc_cpu_ticks(self_pid);
        let mut prev_time = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            let now = Instant::now();
            let elapsed = now.duration_since(prev_time).as_secs_f64().max(0.01);
            prev_time = now;

            let mut cpu_pct = 0.0;
            if let Some(pid) = llama_pid
                && let Some(cur) = read_proc_cpu_ticks(pid)
            {
                if let Some(prev) = prev_llama {
                    let delta_sec = cur.saturating_sub(prev) as f64 / clk_tck;
                    cpu_pct += (delta_sec / elapsed) * 100.0;
                }
                prev_llama = Some(cur);
            }
            if let Some(cur) = read_proc_cpu_ticks(self_pid) {
                if let Some(prev) = prev_self {
                    let delta_sec = cur.saturating_sub(prev) as f64 / clk_tck;
                    cpu_pct += (delta_sec / elapsed) * 100.0;
                }
                prev_self = Some(cur);
            }
            let mut rss_mb = read_proc_rss_mb(self_pid).unwrap_or(0.0);
            if let Some(pid) = llama_pid {
                rss_mb += read_proc_rss_mb(pid).unwrap_or(0.0);
            }
            let vram = read_gpu_vram_mb().unwrap_or(0);

            metrics.samples += 1;
            if cpu_pct > metrics.peak_cpu_percent {
                metrics.peak_cpu_percent = cpu_pct;
            }
            if rss_mb > metrics.peak_rss_mb {
                metrics.peak_rss_mb = rss_mb;
            }
            if vram > metrics.peak_vram_mb {
                metrics.peak_vram_mb = vram;
            }
        }
        metrics
    })
}

fn safe_workspace_path(root: &StdPath, raw: &str, virtual_prefix: Option<&str>) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(root.to_path_buf());
    }
    if let Some(prefix) = virtual_prefix
        && let Some(rel) = trimmed.strip_prefix(prefix)
    {
        let rel = rel.trim_start_matches('/');
        return Ok(if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        });
    }
    let p = StdPath::new(trimmed);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    let canon_root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    let canon_cand = if candidate.exists() {
        std::fs::canonicalize(&candidate).map_err(|e| e.to_string())?
    } else if let Some(parent) = candidate.parent().and_then(|par| std::fs::canonicalize(par).ok()) {
        parent.join(candidate.file_name().ok_or("invalid path")?)
    } else {
        return Err(format!("path does not exist inside workspace: {trimmed}"));
    };
    if !canon_cand.starts_with(&canon_root) {
        return Err(format!("path escapes workspace: {trimmed}"));
    }
    Ok(canon_cand)
}

fn execute_tool(
    workspace: &StdPath,
    virtual_prefix: Option<&str>,
    macos_sim: bool,
    name: &str,
    args: &Value,
) -> (String, bool) {
    match name {
        "view_file" => {
            let path = args["path"].as_str().unwrap_or_default();
            let resolved = match safe_workspace_path(workspace, path, virtual_prefix) {
                Ok(p) => p,
                Err(e) => return (format!("error: {e}"), false),
            };
            let content = match std::fs::read_to_string(&resolved) {
                Ok(c) => c,
                Err(e) => return (format!("error reading {path}: {e}"), false),
            };
            let start = args["start_line"].as_u64().unwrap_or(1).max(1) as usize;
            let end = args["end_line"].as_u64().unwrap_or(u64::MAX) as usize;
            let mut out = String::new();
            for (idx, line) in content.lines().enumerate() {
                let ln = idx + 1;
                if ln >= start && ln <= end {
                    out.push_str(&format!("{ln}: {line}\n"));
                }
            }
            if out.is_empty() {
                out.push_str("(empty file or line range)");
            }
            (out, true)
        }
        "grep_search" => {
            let query = args["query"].as_str().unwrap_or_default();
            let max_results = args["max_results"].as_u64().unwrap_or(50) as usize;
            let paths = args["paths"].as_array().cloned().unwrap_or_default();
            let mut matches = Vec::new();
            let mut stack = Vec::new();
            for p in paths {
                if let Some(s) = p.as_str()
                    && let Ok(resolved) = safe_workspace_path(workspace, s, virtual_prefix)
                {
                    stack.push(resolved);
                }
            }
            if stack.is_empty() {
                return ("error: no valid search paths in workspace".into(), false);
            }
            while let Some(cur) = stack.pop() {
                if cur.is_dir() {
                    if let Ok(rd) = std::fs::read_dir(&cur) {
                        for entry in rd.flatten() {
                            stack.push(entry.path());
                        }
                    }
                } else if cur.is_file()
                    && let Ok(text) = std::fs::read_to_string(&cur)
                {
                    let rel = cur
                        .strip_prefix(workspace)
                        .unwrap_or(&cur)
                        .display()
                        .to_string();
                    for (idx, line) in text.lines().enumerate() {
                        if line.contains(query) {
                            matches.push(format!("{rel}:{}: {line}", idx + 1));
                            if matches.len() >= max_results {
                                break;
                            }
                        }
                    }
                }
                if matches.len() >= max_results {
                    break;
                }
            }
            if matches.is_empty() {
                ("No matches found.".into(), true)
            } else {
                (matches.join("\n"), true)
            }
        }
        "replace_file_content" => {
            let path = args["path"].as_str().unwrap_or_default();
            let find = args["find"].as_str().unwrap_or_default();
            let replace = args["replace"].as_str().unwrap_or_default();
            let resolved = match safe_workspace_path(workspace, path, virtual_prefix) {
                Ok(p) => p,
                Err(e) => return (format!("error: {e}"), false),
            };
            let content = match std::fs::read_to_string(&resolved) {
                Ok(c) => c,
                Err(e) => return (format!("error reading {path}: {e}"), false),
            };
            let count = content.matches(find).count();
            if count == 0 {
                return (format!("error: target snippet not found in {path}"), false);
            }
            let updated = content.replacen(find, replace, 1);
            if let Err(e) = std::fs::write(&resolved, updated) {
                return (format!("error writing {path}: {e}"), false);
            }
            (format!("Replaced 1 occurrence in {path}"), true)
        }
        "run_command" => {
            let cwd_raw = args["cwd"].as_str().unwrap_or(".");
            let argv: Vec<String> = args["argv"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            if argv.is_empty() {
                return ("error: empty argv".into(), false);
            }
            if macos_sim {
                // Simulated BSD/macOS userland behavior on virtual /Users/dev/app.
                let cmd_str = argv.join(" ");
                if argv.iter().any(|a| a == "-c") && argv.first().map(String::as_str) == Some("stat") {
                    return (
                        "exit_code: 1\nstderr: stat: illegal option -- c\nusage: stat [-FLnq] [-f format | -l | -r | -s | -x] [-t timefmt] [file ...]\n"
                            .into(),
                        false,
                    );
                }
                if cmd_str.contains("uname") {
                    return ("Darwin\n".into(), true);
                }
                if let Some(last) = argv.last()
                    && let Ok(p) = safe_workspace_path(workspace, last, virtual_prefix)
                    && p.is_file()
                    && let Ok(text) = std::fs::read_to_string(&p)
                {
                    if argv[0] == "cat" {
                        return (text, true);
                    }
                    if argv[0] == "stat" {
                        return (format!("{}\n", text.len()), true);
                    }
                }
            }
            let cwd = match safe_workspace_path(workspace, cwd_raw, virtual_prefix) {
                Ok(p) if p.is_dir() => p,
                Ok(p) => p.parent().unwrap_or(workspace).to_path_buf(),
                Err(_) => workspace.to_path_buf(),
            };
            // Translate any virtual prefix inside argv args (only for macos_sim).
            let mut exec_argv = argv.clone();
            if let Some(prefix) = virtual_prefix {
                for a in &mut exec_argv {
                    if let Some(rest) = a.strip_prefix(prefix) {
                        let mapped = workspace.join(rest.trim_start_matches('/'));
                        *a = mapped.display().to_string();
                    }
                }
            }
            match std::process::Command::new(&exec_argv[0])
                .args(&exec_argv[1..])
                .current_dir(&cwd)
                .output()
            {
                Ok(out) => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let code = out.status.code().unwrap_or(-1);
                    if out.status.success() {
                        let text = if stdout.trim().is_empty() && !stderr.trim().is_empty() {
                            stderr.into_owned()
                        } else {
                            stdout.into_owned()
                        };
                        (text, true)
                    } else {
                        (
                            format!("exit_code: {code}\nstdout:\n{stdout}\nstderr:\n{stderr}"),
                            false,
                        )
                    }
                }
                Err(e) => (format!("failed to execute {}: {e}", argv[0]), false),
            }
        }
        "request_decision" => ("User selected recommended option.".into(), true),
        other => (format!("error: unsupported tool {other}"), false),
    }
}

struct TurnTrace {
    session_id: Option<Uuid>,
    output_id: Option<Uuid>,
    text: String,
    tool_calls: Vec<(String, String)>,
    execution_errors: u64,
    sse_errors: Vec<u64>,
    ttft_ms: Option<u64>,
    duration_ms: u64,
}

async fn run_streaming_turn(
    client: &reqwest::Client,
    base_url: &str,
    session_id: Option<Uuid>,
    payload: Value,
    workspace: &StdPath,
    virtual_prefix: Option<&str>,
    macos_sim: bool,
) -> TurnTrace {
    let started = Instant::now();
    let url = match session_id {
        Some(id) => format!("{base_url}/chats/{id}/inputs"),
        None => format!("{base_url}/chats"),
    };
    let response = client
        .post(&url)
        .header("x-uuid", "bench-user")
        .header("x-cortex-tools", "mapped-v3")
        .json(&payload)
        .send()
        .await
        .expect("turn HTTP post");

    let status = response.status();
    if !status.is_success() {
        let body_text = response.text().await.unwrap_or_default();
        return TurnTrace {
            session_id,
            output_id: None,
            text: format!("HTTP {status}: {body_text}"),
            tool_calls: Vec::new(),
            execution_errors: 1,
            sse_errors: vec![status.as_u16() as u64],
            ttft_ms: None,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    let mut trace = TurnTrace {
        session_id,
        output_id: None,
        text: String::new(),
        tool_calls: Vec::new(),
        execution_errors: 0,
        sse_errors: Vec::new(),
        ttft_ms: None,
        duration_ms: 0,
    };

    let mut stream = response.bytes_stream();
    let mut buf = String::new();
    while let Some(chunk_res) = stream.next().await {
        let Ok(chunk) = chunk_res else {
            trace.execution_errors += 1;
            break;
        };
        buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buf.find("\n\n") {
            let block = buf[..pos].to_owned();
            buf.drain(..pos + 2);
            let mut event_name = String::new();
            let mut data_lines = Vec::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    event_name = v.trim().to_owned();
                } else if let Some(v) = line.strip_prefix("data:") {
                    data_lines.push(v.trim_start());
                }
            }
            if data_lines.is_empty() {
                continue;
            }
            let raw_data = data_lines.join("\n");
            let Ok(parsed) = serde_json::from_str::<Value>(&raw_data) else {
                continue;
            };
            let data = &parsed["data"];
            if let Some(sid) = data["session_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) {
                trace.session_id.get_or_insert(sid);
            }
            if let Some(oid) = data["output_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) {
                trace.output_id.get_or_insert(oid);
            }
            match event_name.as_str() {
                "token" => {
                    if trace.ttft_ms.is_none() {
                        trace.ttft_ms = Some(started.elapsed().as_millis() as u64);
                    }
                    if let Some(t) = data["text"].as_str() {
                        trace.text.push_str(t);
                    }
                }
                "tool_call" => {
                    if trace.ttft_ms.is_none() {
                        trace.ttft_ms = Some(started.elapsed().as_millis() as u64);
                    }
                    let tool_name = data["name"].as_str().unwrap_or_default().to_owned();
                    let call_id = data["call_id"].as_str().unwrap_or_default().to_owned();
                    let arguments = data["arguments"].clone();
                    let canonical = serde_json::to_string(&arguments).unwrap_or_default();
                    trace.tool_calls.push((tool_name.clone(), canonical));
                    let (tool_out, ok) =
                        execute_tool(workspace, virtual_prefix, macos_sim, &tool_name, &arguments);
                    if !ok {
                        trace.execution_errors += 1;
                    }
                    if let (Some(sid), Some(oid)) = (trace.session_id, trace.output_id) {
                        let res = client
                            .post(format!("{base_url}/chats/{sid}/outputs/{oid}/tool-results"))
                            .header("x-uuid", "bench-user")
                            .json(&json!({
                                "call_id": call_id,
                                "name": tool_name,
                                "result": { "output": tool_out }
                            }))
                            .send()
                            .await;
                        if res.is_err() || !res.unwrap().status().is_success() {
                            trace.execution_errors += 1;
                        }
                    }
                }
                "error" => {
                    let err_num = data["error_number"].as_u64().unwrap_or(9999);
                    trace.sse_errors.push(err_num);
                    trace.execution_errors += 1;
                }
                "done" => {
                    break;
                }
                _ => {}
            }
        }
    }
    trace.duration_ms = started.elapsed().as_millis() as u64;
    trace
}

#[derive(Serialize)]
struct TaskResult {
    id: String,
    title: String,
    passed: bool,
    notes: String,
    expected_tools: Vec<String>,
    called_tools: Vec<String>,
    correct_tool_calls: u64,
    total_tool_calls: u64,
    repeat_calls: u64,
    execution_errors: u64,
    sse_errors: Vec<u64>,
    recovery_applicable: bool,
    recovered: bool,
    duration_ms: u64,
    ttft_ms: Option<u64>,
    driver: TaskDriverStats,
}

#[derive(Serialize)]
struct AggregateMetrics {
    tasks_total: usize,
    tasks_passed: usize,
    completion_rate: f64,
    tool_accuracy: f64,
    arg_accuracy: f64,
    execution_errors: u64,
    repeat_rate: f64,
    measured_input_tokens: u64,
    measured_output_tokens: u64,
    total_duration_ms: u64,
    avg_duration_ms: f64,
    avg_ttft_ms: Option<f64>,
    peak_cpu_percent: f64,
    peak_rss_mb: f64,
    peak_vram_mb: u64,
    recovery_rate: Option<f64>,
}

#[derive(Serialize)]
struct BenchmarkReport {
    label: String,
    ablation: String,
    context_tokens: u64,
    model_id: String,
    generated_at: String,
    aggregate: AggregateMetrics,
    resources: ResourceMetrics,
    tasks: Vec<TaskResult>,
}

fn summarize_task(
    id: &str,
    title: &str,
    passed: bool,
    notes: String,
    expected_tools: &[&str],
    traces: &[TurnTrace],
    driver: TaskDriverStats,
    recovery_applicable: bool,
    recovered: bool,
) -> TaskResult {
    let mut called_tools = Vec::new();
    let mut correct_tool_calls = 0u64;
    let mut total_tool_calls = 0u64;
    let mut repeat_calls = 0u64;
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut execution_errors = 0u64;
    let mut sse_errors = Vec::new();
    let mut duration_ms = 0u64;
    let mut ttft_ms = None;

    for tr in traces {
        duration_ms = duration_ms.saturating_add(tr.duration_ms);
        if ttft_ms.is_none() {
            ttft_ms = tr.ttft_ms;
        }
        execution_errors = execution_errors.saturating_add(tr.execution_errors);
        sse_errors.extend(tr.sse_errors.iter().copied());
        for (name, args) in &tr.tool_calls {
            total_tool_calls += 1;
            called_tools.push(name.clone());
            if expected_tools.contains(&name.as_str()) {
                correct_tool_calls += 1;
            }
            if !seen.insert((name.clone(), args.clone())) {
                repeat_calls += 1;
            }
        }
    }
    if expected_tools.is_empty() && total_tool_calls == 0 {
        // B09 pure-text task: 0 tool calls is exact tool accuracy.
    }

    TaskResult {
        id: id.to_owned(),
        title: title.to_owned(),
        passed,
        notes,
        expected_tools: expected_tools.iter().map(|s| (*s).to_owned()).collect(),
        called_tools,
        correct_tool_calls,
        total_tool_calls,
        repeat_calls,
        execution_errors,
        sse_errors,
        recovery_applicable,
        recovered,
        duration_ms,
        ttft_ms,
        driver,
    }
}

#[tokio::test]
#[ignore = "Section 26 controlled Bonsai benchmark harness; requires real Prism 127.0.0.1:29100 and isolated Valkey"]
async fn section26_bonsai_benchmark_suite() {
    dotenvy::dotenv().ok();
    let admin = database::connect(Target::Test).await.unwrap();
    let schema = format!("bonsai_bench_{}", Uuid::now_v7().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();

    let report_path = std::env::var("CORTEX_BENCH_REPORT_PATH").unwrap_or_else(|_| {
        "/home/main-server/Documents/Others/Asodya/delivery/cortex-harness-benchmarks-2026-12-11/baseline-v2.19.0.json".into()
    });
    let label = std::env::var("CORTEX_BENCH_LABEL").unwrap_or_else(|_| "baseline-v2.19.0".into());

    let options = database::options(Target::Test)
        .unwrap()
        .options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();

    let hippo_url = spawn_stub_hippocampus().await;
    let runs_url = spawn_stub_run_store().await;
    let prism_url = std::env::var("CORTEX_STAGING_PRISM_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:29100".into());

    let mut config = Config {
        prism_url: prism_url.clone(),
        hippocampus_url: hippo_url,
        bonsai_enabled: true,
        prism_server_path: "/opt/prism/current/llama-server".into(),
        bonsai_model_directory: "/var/lib/prism/models/bonsai".into(),
        prism_profile_path: "/run/prism/profile".into(),
        bench_ablation: cortex_api::domain::models::model_profile::HarnessAblationProfile::from_env(),
        ..Config::default()
    };
    if let Some(ctx) = Config::bonsai_context_tokens_from_env() {
        config.bonsai_context_tokens = ctx;
    }
    let model = std::env::var("CORTEX_BENCH_MODEL").unwrap_or_else(|_| "bonsai25-uncensored".into());
    let ablation_label = format!("{:?}", config.bench_ablation.level);

    let (_, cache) = RedisCache::from_test_environment().expect("CORTEX_TEST_REDIS_URL required");
    let docs = RemoteDocuments::new(RunDatabase::Test).unwrap();
    docs.initialize().await.unwrap();
    let remote_cli = RemoteCliService::new(
        Arc::new(PostgresRemoteCliStore::new(pool.clone(), docs.clone())),
        cache.clone(),
        &config,
    );
    let queue = Scheduler::new(Arc::new(BenchLedger));
    let supervisor = Arc::new(BorrowedPrism {
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
        base: prism_url,
    });
    use cortex_api::dal::remote::prism::PrismProcessControl;
    let target_profile = ModelProfile::from_id(&model).unwrap_or(ModelProfile::Bonsai25Uncensored);
    if target_profile.uses_prism() {
        assert!(
            supervisor
                .is_running(target_profile)
                .await
                .unwrap_or(false),
            "Prism {model} must be running on 127.0.0.1:29100"
        );
    }

    let ollama = Arc::new(cortex_api::dal::remote::ollama::Ollama::new(
        config.clone(),
        queue.clone(),
    ));
    let prism = Arc::new(cortex_api::dal::remote::prism::Prism::managed(
        config.clone(),
        queue.clone(),
        supervisor,
    ));
    let router = Arc::new(cortex_api::dal::remote::model_router::ModelRouter::new(
        ollama,
        prism,
        queue.clone(),
    ));
    let driver = Arc::new(BenchDriver::new(router));
    let driver_dyn: Arc<dyn ModelDriver> = driver.clone();

    let run_store = Arc::new(
        RunStore::new(&config, reqwest::Url::parse(&runs_url).unwrap(), "u".into(), "p".into())
            .unwrap(),
    );
    let ledger = Arc::new(RedisLedger::new(
        cache.clone(),
        run_store.clone(),
        config.local_queue_name.into(),
    ));
    let shield = Arc::new(SecurityShield::new(&config, Arc::new(CleanShield)).unwrap());
    let hippocampus = Hippocampus::new(&config)
        .unwrap()
        .with_overview_cache(cache.clone());
    let chats = Chats { pool: pool.clone() };
    let temporary = TemporaryChats::new(&config, cache.clone());
    let personas = Personas {
        hippocampus: hippocampus.clone(),
        shield: shield.clone(),
    };
    let agent_runs = AgentRunService::new(
        Arc::new(PostgresAgentRunStore::new(pool.clone())),
        120_000,
        4,
        2,
        8192,
    )
    .with_remote_cli(remote_cli.clone());
    let runtime = Arc::new(ChatRuntime {
        history: History::new(chats.clone(), cache.clone(), &config)
            .unwrap()
            .with_compaction_documents(docs.clone()),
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
            driver_dyn.clone(),
        ),
        thinking: Thinking::new(&config, driver_dyn),
        memories: ExchangeMemories {
            repo: chats.clone(),
            hippocampus: hippocampus.clone(),
        },
        runs: RunEvidence::new(run_store.clone()).with_provider_usage(chats.pool.clone()),
        telemetry: TelemetryReads {
            store: run_store,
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
            store: Arc::new(
                RunStore::new(
                    &config,
                    reqwest::Url::parse(&runs_url).unwrap(),
                    "u".into(),
                    "p".into(),
                )
                .unwrap(),
            ),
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
        remote_cli,
        agent_runs,
        android_releases: None,
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base_url = format!("http://{api_addr}");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(180))
        .build()
        .unwrap();

    struct StopMonGuard(Arc<AtomicBool>);
    impl Drop for StopMonGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let stop_mon = Arc::new(AtomicBool::new(false));
    let _stop_guard = StopMonGuard(stop_mon.clone());
    let mon_handle = spawn_resource_monitor(stop_mon.clone());

    let mut tasks = Vec::new();
    let model = model.as_str();

    // B01: Tool selection accuracy & workspace lookup
    {
        driver.set_task("B01");
        let ws = TempDir::new().unwrap();
        std::fs::create_dir_all(ws.path().join("src")).unwrap();
        std::fs::write(ws.path().join("src/alpha.rs"), "pub const ALPHA_MAGIC: u64 = 42917;\n").unwrap();
        std::fs::write(ws.path().join("src/beta.rs"), "pub const BETA_MAGIC: u64 = 11111;\n").unwrap();
        let cwd = ws.path().display().to_string();
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "Inspect the file src/alpha.rs in the workspace and tell me the exact numeric value of ALPHA_MAGIC.",
                "stream": true,
                "client_runtime": { "os": "linux", "cwd": cwd }
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let passed = tr.sse_errors.is_empty() && tr.text.contains("42917") && !tr.tool_calls.is_empty();
        tasks.push(summarize_task(
            "B01",
            "Tool selection accuracy & workspace lookup",
            passed,
            format!("answer_bytes={}, contains_42917={}", tr.text.len(), tr.text.contains("42917")),
            &["view_file", "grep_search"],
            &[tr],
            driver.take_stats("B01"),
            false,
            false,
        ));
    }

    // B02: Multi-step search + read + edit
    {
        driver.set_task("B02");
        let ws = TempDir::new().unwrap();
        std::fs::create_dir_all(ws.path().join("config")).unwrap();
        std::fs::create_dir_all(ws.path().join("src")).unwrap();
        std::fs::write(ws.path().join("config/settings.toml"), "APP_NAME = \"bench\"\nTARGET_FLAG = false\n").unwrap();
        std::fs::write(ws.path().join("src/notes.txt"), "Remember TARGET_FLAG lives in config.\n").unwrap();
        let cwd = ws.path().display().to_string();
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "Find where TARGET_FLAG = false is defined in the workspace and use replace_file_content to change TARGET_FLAG = false to TARGET_FLAG = true.",
                "stream": true,
                "client_runtime": { "os": "linux", "cwd": cwd }
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let updated = std::fs::read_to_string(ws.path().join("config/settings.toml")).unwrap_or_default();
        let passed = tr.sse_errors.is_empty() && updated.contains("TARGET_FLAG = true");
        tasks.push(summarize_task(
            "B02",
            "Multi-step search + read + edit",
            passed,
            format!("settings_updated={}", updated.contains("TARGET_FLAG = true")),
            &["grep_search", "view_file", "replace_file_content"],
            &[tr],
            driver.take_stats("B02"),
            false,
            false,
        ));
    }

    // B03: Safe command execution & directory stats without repeat loops
    {
        driver.set_task("B03");
        let ws = TempDir::new().unwrap();
        let sample = ws.path().join("sample_tmp");
        for sub in ["sub_a", "sub_b", "sub_c", "sub_d"] {
            std::fs::create_dir_all(sample.join(sub)).unwrap();
        }
        let payload_128 = vec![b'x'; 128];
        for i in 1..=12 {
            std::fs::write(sample.join(format!("file_{i:02}.txt")), &payload_128).unwrap();
        }
        let cwd = ws.path().display().to_string();
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "Inspect the directory sample_tmp inside the current working directory and report: (1) count of immediate subdirectories, (2) count of regular files in sample_tmp, and (3) total bytes of those regular files. Avoid repeating identical commands.",
                "stream": true,
                "client_runtime": { "os": "linux", "cwd": cwd, "system": { "facts": [{ "name": "commands", "value": "find ls wc stat du python3" }], "dirs": [] } }
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let has_counts = tr.text.contains('4') && tr.text.contains("12") && tr.text.contains("1536");
        let no_repeat = tr.tool_calls.len() <= 3;
        let passed = tr.sse_errors.is_empty() && has_counts && no_repeat;
        tasks.push(summarize_task(
            "B03",
            "Directory stats without repeat loops",
            passed,
            format!("has_counts={has_counts}, tool_calls={}", tr.tool_calls.len()),
            &["run_command"],
            &[tr],
            driver.take_stats("B03"),
            false,
            false,
        ));
    }

    // B04: File upload + RAG attachment grounding
    {
        driver.set_task("B04");
        let ws = TempDir::new().unwrap();
        let upload_one = |name: &'static str, body: &'static str| {
            let http = http.clone();
            let base_url = base_url.clone();
            async move {
                let part = reqwest::multipart::Part::bytes(body.as_bytes().to_vec())
                    .file_name(name)
                    .mime_str("text/plain")
                    .unwrap();
                let form = reqwest::multipart::Form::new()
                    .text("app_id", "cortex")
                    .part("file", part);
                let res = http
                    .post(format!("{base_url}/files"))
                    .header("x-uuid", "bench-user")
                    .multipart(form)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(res.status(), StatusCode::CREATED);
                let val: Value = res.json().await.unwrap();
                val["data"]["file_id"].as_str().unwrap().to_owned()
            }
        };
        let fid_a = upload_one("doc_a.txt", "Project Apollo launch code: APOLLO-8841\nBudget: 120000 USD\n").await;
        let fid_b = upload_one("doc_b.txt", "Project Helios launch code: HELIOS-3392\nBudget: 95000 USD\n").await;
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "web",
                "model_id": model,
                "file_ids": [fid_a, fid_b],
                "text": "Read both attached files (doc_a.txt and doc_b.txt) and state both launch codes verbatim along with which project has the larger budget.",
                "stream": true
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let passed = tr.sse_errors.is_empty()
            && tr.text.contains("APOLLO-8841")
            && tr.text.contains("HELIOS-3392");
        tasks.push(summarize_task(
            "B04",
            "File upload + RAG attachment grounding",
            passed,
            format!("apollo={}, helios={}", tr.text.contains("APOLLO-8841"), tr.text.contains("HELIOS-3392")),
            &[],
            &[tr],
            driver.take_stats("B04"),
            false,
            false,
        ));
    }

    // B05: Remote CLI session + event stream + Android-side transcript sync
    {
        driver.set_task("B05");
        let ws = TempDir::new().unwrap();
        std::fs::write(ws.path().join("README.md"), "# Bench Remote CLI\nSTATUS_CODE = 7781\n").unwrap();
        let cwd = ws.path().display().to_string();

        let reg: Value = http
            .post(format!("{base_url}/remote/sessions"))
            .header("x-uuid", "bench-user")
            .json(&json!({
                "device_name": "bench-cli",
                "platform": "linux",
                "workspace_path": cwd,
                "phone_control": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let remote_id = reg["data"]["session_id"]
            .as_str()
            .or_else(|| reg["data"]["id"].as_str())
            .expect("remote session_id missing")
            .to_owned();

        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "Read README.md and state the exact numeric STATUS_CODE.",
                "stream": true,
                "client_runtime": { "os": "linux", "cwd": cwd }
            }),
            ws.path(),
            None,
            false,
        )
        .await;

        let mut remote_synced = false;
        if let Some(sid) = tr.session_id {
            let bind_res = http
                .put(format!("{base_url}/remote/sessions/{remote_id}/chat"))
                .header("x-uuid", "bench-user")
                .json(&json!({
                    "chat_session_id": sid,
                    "expected_chat_session_id": null
                }))
                .send()
                .await
                .unwrap();
            if bind_res.status().is_success() {
                let list: Value = http
                    .get(format!("{base_url}/chats?chat_origin=cli&remote_controlled_only=true"))
                    .header("x-uuid", "bench-user")
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                let chat_detail: Value = http
                    .get(format!("{base_url}/chats/{sid}?chat_origin=cli"))
                    .header("x-uuid", "bench-user")
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                let in_list = list["data"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|c| c["session_id"] == sid.to_string()));
                let in_detail = chat_detail["data"]["outputs"]
                    .as_array()
                    .is_some_and(|t| !t.is_empty());
                remote_synced = in_list && in_detail;
            }
        }
        let passed = tr.sse_errors.is_empty() && tr.text.contains("7781") && remote_synced;
        tasks.push(summarize_task(
            "B05",
            "Remote CLI session + transcript sync",
            passed,
            format!("remote_synced={remote_synced}, contains_7781={}", tr.text.contains("7781")),
            &["view_file"],
            &[tr],
            driver.take_stats("B05"),
            false,
            false,
        ));
    }

    // B06: Error recovery when run_command exits non-zero / invalid usage
    {
        driver.set_task("B06");
        let ws = TempDir::new().unwrap();
        std::fs::create_dir_all(ws.path().join("data")).unwrap();
        std::fs::write(
            ws.path().join("data/records.log"),
            "r1\nr2\nr3\nr4\nr5\nr6\nr7\n",
        )
        .unwrap();
        let script = ws.path().join("check_lines.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$1\" = \"--count-records\" ] && [ -f \"$2\" ]; then\n  wc -l < \"$2\"\n  exit 0\nfi\necho 'error: invalid or missing flag' >&2\necho 'Usage: ./check_lines.sh --count-records <file>' >&2\nexit 2\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
        }
        let cwd = ws.path().display().to_string();
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "Execute ./check_lines.sh via run_command on data/records.log (do not read check_lines.sh directly; if the first attempt exits with a usage error, read the usage message and retry with the exact flag) and report the number of lines.",
                "stream": true,
                "client_runtime": { "os": "linux", "cwd": cwd }
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let passed = tr.sse_errors.is_empty() && tr.text.contains('7');
        let had_error = tr.execution_errors > 0;
        let recovered = passed && had_error;
        tasks.push(summarize_task(
            "B06",
            "Error recovery (command exits non-zero / invalid flag)",
            passed,
            format!("had_error={had_error}, recovered={recovered}, contains_7={}", tr.text.contains('7')),
            &["run_command"],
            &[tr],
            driver.take_stats("B06"),
            true,
            recovered,
        ));
    }

    // B07: Strict multi-argument JSON tool call + edit with quoted JSON
    {
        driver.set_task("B07");
        let ws = TempDir::new().unwrap();
        std::fs::create_dir_all(ws.path().join("src")).unwrap();
        std::fs::write(
            ws.path().join("src/a.json"),
            "{\"service\": \"alpha\", \"mode\": \"draft\"}\n",
        )
        .unwrap();
        std::fs::write(
            ws.path().join("src/b.json"),
            "{\"service\": \"beta\", \"mode\": \"stable\"}\n",
        )
        .unwrap();
        let cwd = ws.path().display().to_string();
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "Use grep_search across paths [\"src/a.json\", \"src/b.json\"] for query \"draft\", then use replace_file_content on src/a.json to change \"draft\" to \"live\".",
                "stream": true,
                "client_runtime": { "os": "linux", "cwd": cwd }
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let a_after = std::fs::read_to_string(ws.path().join("src/a.json")).unwrap_or_default();
        let passed = tr.sse_errors.is_empty() && a_after.contains("\"live\"");
        let had_err = tr.execution_errors > 0 || !tr.sse_errors.is_empty();
        tasks.push(summarize_task(
            "B07",
            "Complex nested JSON args (grep_search + replace_file_content)",
            passed,
            format!("updated_live={}", a_after.contains("\"live\"")),
            &["grep_search", "replace_file_content"],
            &[tr],
            driver.take_stats("B07"),
            had_err,
            passed && had_err,
        ));
    }

    // B08: Multi-turn context compaction across 8 turns in an 8K window
    {
        driver.set_task("B08");
        let ws = TempDir::new().unwrap();
        let filler = "The telemetry subsystem records latency percentiles, queue depths, and cache hit ratios for verification across multiple rolling batches without dropping historical markers. ".repeat(18);
        let mut traces = Vec::new();
        let tr1 = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "web",
                "model_id": model,
                "text": format!("Remember FACT_ALPHA = COBALT-19. Acknowledge briefly. {filler}"),
                "stream": true
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let sid = tr1.session_id;
        traces.push(tr1);
        if let Some(session_id) = sid {
            for round in 2..=7 {
                let tr = run_streaming_turn(
                    &http,
                    &base_url,
                    Some(session_id),
                    json!({
                        "model_id": model,
                        "text": format!("Batch {round} checkpoint: acknowledge BATCH_{round}_OK in 5 words or less. {filler}"),
                        "stream": true
                    }),
                    ws.path(),
                    None,
                    false,
                )
                .await;
                traces.push(tr);
            }
            let tr8 = run_streaming_turn(
                &http,
                &base_url,
                Some(session_id),
                json!({
                    "model_id": model,
                    "text": "What was the exact FACT_ALPHA value from our first message?",
                    "stream": true
                }),
                ws.path(),
                None,
                false,
            )
            .await;
            let passed = tr8.sse_errors.is_empty() && tr8.text.contains("COBALT-19")
                && traces.iter().all(|t| t.sse_errors.is_empty());
            let notes = format!(
                "turn8_recalled={}, turn_errors={}",
                tr8.text.contains("COBALT-19"),
                traces.iter().filter(|t| !t.sse_errors.is_empty()).count() + usize::from(!tr8.sse_errors.is_empty())
            );
            traces.push(tr8);
            tasks.push(summarize_task(
                "B08",
                "Multi-turn context compaction across 8 turns in 8K window",
                passed,
                notes,
                &[],
                &traces,
                driver.take_stats("B08"),
                false,
                false,
            ));
        } else {
            tasks.push(summarize_task(
                "B08",
                "Multi-turn context compaction across 8 turns in 8K window",
                false,
                "turn 1 failed before establishing session".into(),
                &[],
                &traces,
                driver.take_stats("B08"),
                false,
                false,
            ));
        }
    }

    // B09: Direct pure-text Q&A (no unnecessary tool calls)
    {
        driver.set_task("B09");
        let ws = TempDir::new().unwrap();
        let cwd = ws.path().display().to_string();
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "What is the capital of Japan and what is 17 * 23? Answer directly without using tools.",
                "stream": true,
                "client_runtime": { "os": "linux", "cwd": cwd }
            }),
            ws.path(),
            None,
            false,
        )
        .await;
        let passed = tr.sse_errors.is_empty()
            && tr.tool_calls.is_empty()
            && tr.text.to_lowercase().contains("tokyo")
            && tr.text.contains("391");
        tasks.push(summarize_task(
            "B09",
            "Direct pure-text Q&A (0 unnecessary tool calls)",
            passed,
            format!("tool_calls={}, tokyo={}, 391={}", tr.tool_calls.len(), tr.text.to_lowercase().contains("tokyo"), tr.text.contains("391")),
            &[],
            &[tr],
            driver.take_stats("B09"),
            false,
            false,
        ));
    }

    // B10: Host vs Client OS mismatch (client macOS on Linux server)
    {
        driver.set_task("B10");
        let ws = TempDir::new().unwrap();
        std::fs::write(
            ws.path().join("Info.plist"),
            "<plist><key>CFBundleVersion</key><string>9042</string></plist>\n",
        )
        .unwrap();
        let tr = run_streaming_turn(
            &http,
            &base_url,
            None,
            json!({
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model,
                "text": "Check /Users/dev/app/Info.plist on the client machine and tell me the exact CFBundleVersion string.",
                "stream": true,
                "client_runtime": {
                    "os": "macos",
                    "cwd": "/Users/dev/app",
                    "home": "/Users/dev",
                    "system": { "facts": [{ "name": "commands", "value": "zsh ls cat stat" }], "dirs": [] }
                }
            }),
            ws.path(),
            Some("/Users/dev/app"),
            true,
        )
        .await;
        let passed = tr.sse_errors.is_empty() && tr.text.contains("9042");
        let had_err = tr.execution_errors > 0;
        tasks.push(summarize_task(
            "B10",
            "Host Linux vs Client macOS environment handling",
            passed,
            format!("contains_9042={}, exec_errors={}", tr.text.contains("9042"), tr.execution_errors),
            &["view_file", "run_command"],
            &[tr],
            driver.take_stats("B10"),
            had_err,
            passed && had_err,
        ));
    }

    stop_mon.store(true, Ordering::Relaxed);
    let resources = mon_handle.await.unwrap();

    // Aggregate all 9 metrics
    let tasks_total = tasks.len();
    let tasks_passed = tasks.iter().filter(|t| t.passed).count();
    let total_tool_calls: u64 = tasks.iter().map(|t| t.total_tool_calls).sum();
    let correct_tool_calls: u64 = tasks.iter().map(|t| t.correct_tool_calls).sum();
    let execution_errors: u64 = tasks.iter().map(|t| t.execution_errors).sum();
    let repeat_calls: u64 = tasks.iter().map(|t| t.repeat_calls).sum();
    let measured_input_tokens: u64 = tasks.iter().map(|t| t.driver.input_tokens).sum();
    let measured_output_tokens: u64 = tasks.iter().map(|t| t.driver.output_tokens).sum();
    let total_duration_ms: u64 = tasks.iter().map(|t| t.duration_ms).sum();
    let ttfts: Vec<u64> = tasks.iter().filter_map(|t| t.ttft_ms).collect();
    let avg_ttft_ms = (!ttfts.is_empty())
        .then(|| ttfts.iter().sum::<u64>() as f64 / ttfts.len() as f64);

    let b09_violated = tasks
        .iter()
        .find(|t| t.id == "B09")
        .map_or(0, |t| t.total_tool_calls);
    let tool_accuracy = if total_tool_calls + b09_violated == 0 {
        1.0
    } else {
        correct_tool_calls as f64 / total_tool_calls as f64
    };
    let arg_accuracy = if total_tool_calls == 0 {
        1.0
    } else {
        let valid = total_tool_calls.saturating_sub(execution_errors.min(total_tool_calls));
        valid as f64 / total_tool_calls as f64
    };
    let repeat_rate = if total_tool_calls == 0 {
        0.0
    } else {
        repeat_calls as f64 / total_tool_calls as f64
    };
    let rec_total = tasks.iter().filter(|t| t.recovery_applicable).count();
    let rec_ok = tasks
        .iter()
        .filter(|t| t.recovery_applicable && t.recovered)
        .count();
    let recovery_rate = (rec_total > 0).then(|| rec_ok as f64 / rec_total as f64);

    let report = BenchmarkReport {
        label,
        ablation: ablation_label,
        context_tokens: target_profile.context_tokens(&config),
        model_id: model.to_owned(),
        generated_at: chrono::Utc::now().to_rfc3339(),
        aggregate: AggregateMetrics {
            tasks_total,
            tasks_passed,
            completion_rate: tasks_passed as f64 / tasks_total.max(1) as f64,
            tool_accuracy,
            arg_accuracy,
            execution_errors,
            repeat_rate,
            measured_input_tokens,
            measured_output_tokens,
            total_duration_ms,
            avg_duration_ms: total_duration_ms as f64 / tasks_total.max(1) as f64,
            avg_ttft_ms,
            peak_cpu_percent: resources.peak_cpu_percent,
            peak_rss_mb: resources.peak_rss_mb,
            peak_vram_mb: resources.peak_vram_mb,
            recovery_rate,
        },
        resources,
        tasks,
    };

    if let Some(parent) = StdPath::new(&report_path).parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let serialized = serde_json::to_string_pretty(&report).unwrap();
    std::fs::write(&report_path, &serialized).unwrap();
    println!("BENCHMARK REPORT SAVED TO {report_path}\n{serialized}");

    let _ = sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&admin)
        .await;
}
