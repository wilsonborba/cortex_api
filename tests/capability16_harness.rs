use cortex_api::{
    core::{
        config::Config,
        process_numbers,
    },
    dal::remote::search::{duckduckgo_instant_json, rss_xml, wikipedia_search_json},
    domain::{
        models::{
            context::{ContextInput, Exchange},
            driver::{DriverError, OutputModel},
            events::{ExecutionState, SteerCommand, SteerMode, TaskStepStatus},
            execution_ledger::{ExecutionLedger, MAX_LEDGER_PROMPT_TOKENS},
            identity::Caller,
            model_profile::{HarnessAblationLevel, HarnessAblationProfile, ModelProfile},
            settings::{EffortTier, MemoryScope, UserChatDefaults, resolve_turn_settings},
            tools::{
                CommandOutcomeKind, ToolControl, ToolName, ToolRequest, ToolSchemaOptions,
                classify_command_output, compact_provider_definitions_with_options,
                provider_definitions_with_options,
            },
            usage::{CallUsage, LedgerUnavailable, Share, Usage, WaitingCall},
        },
        services::{
            balancer::Scheduler,
            context::{assemble, prompt_without_history},
        },
    },
    presentation::model_error,
};
use chrono::{DateTime, Utc};
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

struct NoopLedger;
impl cortex_api::domain::models::usage::UsageLedger for NoopLedger {
    fn share<'a>(
        &'a self,
        _: &'a str,
        _: DateTime<Utc>,
    ) -> cortex_api::domain::models::usage::Pending<'a, Result<Share, LedgerUnavailable>> {
        Box::pin(async {
            Ok(Share {
                usage: Usage::default(),
                weight: 1.0,
                loyalty: None,
            })
        })
    }
    fn record<'a>(
        &'a self,
        _: CallUsage,
    ) -> cortex_api::domain::models::usage::Pending<'a, Result<(), LedgerUnavailable>> {
        Box::pin(async { Ok(()) })
    }
    fn waiting<'a>(
        &'a self,
        _: Vec<WaitingCall>,
    ) -> cortex_api::domain::models::usage::Pending<'a, Result<(), LedgerUnavailable>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn c01_to_c16_reliability_matrix_and_ablation_checks() {
    let config = Config::default();

    // C01: Role-separated conversation history keeps prompt_without_history clean.
    let assembled = assemble(
        &config,
        ContextInput {
            question: "What was the first port number?".into(),
            history: vec![
                Exchange {
                    input: "Use port 8099".into(),
                    output: "Port 8099 noted.".into(),
                },
                Exchange {
                    input: "Hello".into(),
                    output: "Hi there.".into(),
                },
            ],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(assembled.history.len(), 2);
    let stripped = prompt_without_history(&config, &assembled);
    assert!(!stripped.contains("Input: Use port 8099"));
    assert!(stripped.ends_with("Question: What was the first port number?"));

    // C02: Global memory scope propagates through turn settings resolution.
    let defaults = UserChatDefaults::with_default_values("u-cap16");
    let resolved = resolve_turn_settings(
        &defaults,
        None,
        Some("global"),
        None,
        None,
        None,
        Some(EffortTier::High),
        None,
        false,
        None,
        None,
        None,
    );
    assert_eq!(resolved.memory_scope, MemoryScope::Global);
    assert!(resolved.explicit_global_memory);
    assert_eq!(resolved.effort, EffortTier::High);

    // C03 & C04: Server discovery tool schemas validate caller-safe inputs.
    let conv_req = ToolRequest::from_provider(
        "list_account_conversations",
        serde_json::json!({"origin": "cli", "limit": 10}),
    )
    .unwrap();
    assert_eq!(conv_req.name, ToolName::ListAccountConversations);
    assert!(conv_req.name.is_server_executed());

    let files_req = ToolRequest::from_provider(
        "list_account_files",
        serde_json::json!({"limit": 15}),
    )
    .unwrap();
    assert_eq!(files_req.name, ToolName::ListAccountFiles);
    assert!(files_req.name.is_server_executed());

    let mem_req = ToolRequest::from_provider(
        "search_memory",
        serde_json::json!({"query": "favorite port", "scope": "global", "limit": 5}),
    )
    .unwrap();
    assert_eq!(mem_req.name, ToolName::SearchMemory);
    assert!(mem_req.name.is_server_executed());

    // C05: Non-blocked public web search parsers handle RSS, Wikipedia search, and DDG Instant.
    let rss = rss_xml(
        r#"<rss><channel><item><title>Update A</title><link>https://example.org/a</link></item></channel></rss>"#,
        5,
    )
    .unwrap();
    assert_eq!(rss.len(), 1);
    let wiki = wikipedia_search_json(
        br#"{"query":{"search":[{"title":"GTA 6","snippet":"Open world game"}]}}"#,
        5,
    )
    .unwrap();
    assert_eq!(wiki.len(), 1);
    let ddg = duckduckgo_instant_json(
        br#"{"Heading":"Rust","AbstractURL":"https://www.rust-lang.org/","AbstractText":"Language"}"#,
        5,
    )
    .unwrap();
    assert_eq!(ddg.len(), 1);

    // C06: Tool schema options gate web_search cleanly between web=fast and web=off.
    let off_tools = provider_definitions_with_options(ToolSchemaOptions {
        decisions: false,
        account_tools: true,
        web_search: false,
    });
    let on_tools = provider_definitions_with_options(ToolSchemaOptions {
        decisions: false,
        account_tools: true,
        web_search: true,
    });
    assert_eq!(off_tools.as_array().unwrap().len(), 10);
    assert_eq!(on_tools.as_array().unwrap().len(), 11);

    // C07 & C08: Background start persists in ExecutionLedger; JSON failed exit-1 never looks running.
    let mut ledger = ExecutionLedger::default();
    let bg_req = ToolRequest::from_provider(
        "run_command",
        serde_json::json!({"cwd": "/tmp/app", "argv": ["python3", "-m", "http.server", "8089"], "background": true}),
    )
    .unwrap();
    let failed_json = serde_json::json!({
        "exit_code": 1,
        "status": "exited",
        "outcome_kind": "failed",
        "pid": 8801,
        "stderr": "OSError: [Errno 48] Address already in use",
        "port": 8089
    })
    .to_string();
    assert_eq!(
        classify_command_output(&bg_req, &failed_json).outcome_kind,
        CommandOutcomeKind::Failed
    );
    ledger.record_tool_result(&bg_req, &failed_json);
    assert!(ledger.active_processes.is_empty());

    let running_json = serde_json::json!({
        "exit_code": null,
        "status": "running",
        "outcome_kind": "process_running",
        "pid": 8802,
        "stdout": "Serving HTTP on port 8089",
        "stderr": "",
        "port": 8089
    })
    .to_string();
    ledger.record_tool_result(&bg_req, &running_json);
    assert_eq!(ledger.active_processes.len(), 1);
    assert!(ledger.render_bounded(3, MAX_LEDGER_PROMPT_TOKENS).contains("8802"));

    // C09: Multi-step task progress and lsof exit-1 no-match classification.
    ledger.set_objective("1) Check port 8089 with lsof 2) Create index.html 3) Start server");
    let lsof = ToolRequest::from_provider(
        "run_command",
        serde_json::json!({"cwd": "/tmp/app", "argv": ["lsof", "-i", ":8089"]}),
    )
    .unwrap();
    ledger.record_tool_result(&lsof, "exit code: 1\nstdout:\n\nstderr:\n");
    let (done, total, steps) = ledger.task_progress().unwrap();
    assert_eq!(total, 3);
    assert_eq!(done, 1);
    assert_eq!(steps[0].status, TaskStepStatus::Completed);

    // C10: Mid-turn pause/resume and steer command delivery.
    let (tx, _rx) = mpsc::unbounded_channel();
    let control = ToolControl::new(tx);
    control.set_execution_state(ExecutionState::Paused);
    assert_eq!(control.execution_state(), ExecutionState::Paused);
    assert!(control.push_steer(SteerCommand {
        text: "Kill process 8802 instead".into(),
        mode: SteerMode::ReplanAbortPending,
    }));
    control.set_execution_state(ExecutionState::Running);
    assert_eq!(control.drain_steers().len(), 1);

    // C11: Queue permit acquisition and drop release without locking background tasks.
    let scheduler = Scheduler::new(Arc::new(NoopLedger));
    let actor = Caller {
        app_id: "cortex".into(),
        user_id: Some("u-cap16".into()),
        is_admin: false,
    };
    let p1 = scheduler.acquire("u-cap16".to_owned(), Uuid::now_v7()).await.unwrap();
    drop(p1);
    let p2 = scheduler.acquire("u-cap16".to_owned(), Uuid::now_v7()).await.unwrap();
    drop(p2);

    // C12: Double-encoded JSON unwrap and structured field error feedback.
    let double_encoded = serde_json::json!(r#"{"cwd":"/tmp","argv":["ls"]}"#).to_string();
    assert!(ToolRequest::from_provider_detailed("run_command", &double_encoded).is_ok());
    let bad = ToolRequest::from_provider_detailed("run_command", r#"{"cwd":"/tmp"}"#).unwrap_err();
    assert!(bad.repair_hint.contains("argv"));

    // C13 & C14: Model profile differentiation (Bonsai 32K compact vs T0 32K + proportional budgets).
    let bonsai = OutputModel::for_profile(&actor, Uuid::now_v7(), ModelProfile::Bonsai25Uncensored, false);
    let t0 = OutputModel::for_profile(&actor, Uuid::now_v7(), ModelProfile::CortexT0, false);
    assert_eq!(bonsai.context_tokens(&config), 32_768);
    assert_eq!(t0.context_tokens(&config), 32_768);
    assert!(bonsai.calibrated_config(&config).history_context_tokens >= 14_000);
    assert!(t0.calibrated_config(&config).history_context_tokens >= 14_000);
    assert!(bonsai.capability_profile().compact_tool_schemas);
    assert!(!t0.capability_profile().compact_tool_schemas);
    let compact_len = compact_provider_definitions_with_options(ToolSchemaOptions {
        decisions: false,
        account_tools: true,
        web_search: true,
    })
    .to_string()
    .len();
    assert!(compact_len < on_tools.to_string().len());

    // C15 & C16: Process error code mapping and ablation profiles A..G.
    assert_eq!(model_error::number(DriverError::InvalidInput).unwrap().number, 1003);
    assert_eq!(model_error::number(DriverError::Ollama).unwrap().number, 1012);
    assert_eq!(process_numbers::SECURITY_BLOCK.number, 1014);
    assert_eq!(model_error::number(DriverError::ToolTurnTimeout).unwrap().number, 1061);
    assert_eq!(model_error::number(DriverError::ToolIdleTimeout).unwrap().number, 1062);

    let a = HarnessAblationProfile::for_level(HarnessAblationLevel::A);
    let f = HarnessAblationProfile::for_level(HarnessAblationLevel::F);
    assert!(!a.use_persistent_ledger);
    assert!(f.use_persistent_ledger);
    assert!(f.compact_tool_schemas);
}
