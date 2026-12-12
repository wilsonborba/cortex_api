use cortex_api::{
    core::{config::Config, process_numbers},
    domain::{
        models::{
            context::{ContextInput, ContextText},
            driver::*,
            events::{NativeEvent, StepName},
            identity::Caller,
            run_record::ModelCall,
            thinking::ThinkingInput,
            tools::{ToolControl, ToolName, ToolRequest, ToolResult},
            usage::Pending,
        },
        services::{context::assemble, events::channel, thinking::Thinking},
    },
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc, watch};
use uuid::Uuid;
struct Double {
    calls: Mutex<Vec<CallInput>>,
    checks: AtomicUsize,
    claims: bool,
    slow: bool,
    entered: Semaphore,
}
struct ToolDriver {
    calls: Mutex<Vec<CallInput>>,
}
impl ModelDriver for ToolDriver {
    fn call<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        events: mpsc::UnboundedSender<DriverEvent>,
        _: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            let request = if input.allow_tools && input.tool_history.is_empty() {
                Some(
                    ToolRequest::from_provider(
                        "view_file",
                        serde_json::json!({"path":"README.md"}),
                    )
                    .unwrap(),
                )
            } else {
                None
            };
            if request.is_none()
                && input
                    .tool_history
                    .first()
                    .is_some_and(|exchange| exchange.output != "file contents")
            {
                return Err(DriverError::InvalidInput);
            }
            let text = if request.is_some() {
                String::new()
            } else {
                "Resumed answer".into()
            };
            self.calls.lock().unwrap().push(input.clone());
            if !text.is_empty() {
                let _ = events.send(DriverEvent::Token {
                    role: input.role.clone(),
                    text: text.clone(),
                });
            }
            let now = chrono::Utc::now();
            Ok(CallOutcome {
                inspection: None,
                text,
                usage: ModelCall {
                    provider_cost_nanodollars: None,
                    images: Some(0),
                    audio: None,
                    role: input.role,
                    model: output.name(&Config::default()).into(),
                    input_tokens: 3,
                    output_tokens: 2,
                    time_to_first_token_ms: Some(1),
                    total_ms: 2,
                    started_at: now,
                    finished_at: now,
                },
                usage_measured: true,
                error: None,
                load_ms: 0,
                tokens_per_second: None,
                tool_request: request,
            })
        })
    }
}
impl ModelDriver for Double {
    fn call<'a>(
        &'a self,
        output: &'a OutputModel,
        input: CallInput,
        tx: mpsc::UnboundedSender<DriverEvent>,
        mut cancel: watch::Receiver<bool>,
    ) -> Pending<'a, Result<CallOutcome, DriverError>> {
        Box::pin(async move {
            let role = input.role.clone();
            self.calls.lock().unwrap().push(input);
            let text = match role.as_str() {
                "plan" => "step one\nstep two\nstep three\nstep four\nEXTRA_PLAN".into(),
                "work" => "work notes ".repeat(400),
                "check" => {
                    self.checks.fetch_add(1, Ordering::SeqCst);
                    if self.claims {
                        "claim has no support".into()
                    } else {
                        "NONE".into()
                    }
                }
                _ => "Final answer".into(),
            };
            let _ = tx.send(DriverEvent::Waiting);
            let _ = tx.send(DriverEvent::Token {
                role: role.clone(),
                text: text.clone(),
            });
            self.entered.add_permits(1);
            let stopped = if self.slow && role != "answer" {
                while !*cancel.borrow() {
                    if cancel.changed().await.is_err() {
                        break;
                    }
                }
                true
            } else {
                false
            };
            let now = chrono::Utc::now();
            Ok(CallOutcome {
                inspection: None,
                text,
                usage: ModelCall {
                    provider_cost_nanodollars: None,
                    images: Some(u32::from(output.is_vision())),
                    audio: None,
                    role,
                    model: output.name(&Config::default()).into(),
                    input_tokens: 30,
                    output_tokens: 20,
                    time_to_first_token_ms: Some(1),
                    total_ms: 2,
                    started_at: now,
                    finished_at: now,
                },
                usage_measured: true,
                error: stopped.then_some(DriverError::Cancelled),
                load_ms: 0,
                tokens_per_second: None,
                tool_request: None,
            })
        })
    }
}
fn double(claims: bool, slow: bool) -> Arc<Double> {
    Arc::new(Double {
        calls: Mutex::new(vec![]),
        checks: AtomicUsize::new(0),
        claims,
        slow,
        entered: Semaphore::new(0),
    })
}
fn model() -> OutputModel {
    OutputModel::new(
        &Caller {
            app_id: "cortex".into(),
            user_id: Some("fixture".into()),
            is_admin: false,
        },
        Uuid::now_v7(),
        true,
    )
}
fn context(config: &Config) -> cortex_api::domain::models::context::AssembledContext {
    assemble(
        config,
        ContextInput {
            question: "Test question".into(),
            thinking: true,
            memories: vec![ContextText {
                label: "memory".into(),
                source: Some("m".into()),
                text: "SOURCE_MARKER".into(),
            }],
            ..Default::default()
        },
    )
    .unwrap()
}
#[tokio::test]
async fn none_path_and_second_round_cap_stream_every_role_with_one_model() {
    for (claims, total) in [(false, 4), (true, 6)] {
        let config = Config {
            model_context_tokens: 8192,
            answer_token_reserve: 1024,
            thinking_notes_token_reserve: 1024,
            ..Config::default()
        };
        let driver = double(claims, false);
        let service = Thinking::new(&config, driver.clone());
        let context = context(&config);
        let model = model();
        let input = ThinkingInput {
            model: &model,
            context: &context,
            images: vec!["fixture image".into()],
            prefix: None,
            tools_enabled: false,
            decision_tool: false,
            budget: None,
            effort: Default::default(),
            server_tools: None,
            account_tools_enabled: false,
            web_search_tool_enabled: false,
        };
        let (sink, mut rx, events) = channel(&config, None);
        let (_stop, stop) = watch::channel(false);
        let (_cancel, cancel) = watch::channel(false);
        let result = service.think(&input, &sink, stop, cancel.clone()).await;
        assert!(result.error.is_none() && result.notice.is_none());
        assert_eq!(result.calls.len(), total - 1);
        assert!(!result.notes[0].text.contains("EXTRA_PLAN"));
        assert!(result.text.contains("EXTRA_PLAN"));
        let answer = service
            .answer(&input, &result, &sink, cancel)
            .await
            .unwrap();
        assert_eq!(answer.text, "Final answer");
        {
            let calls = driver.calls.lock().unwrap();
            assert_eq!(calls.len(), total);
            assert_eq!(
                calls.iter().map(|c| c.role.as_str()).collect::<Vec<_>>(),
                if claims {
                    vec!["plan", "work", "check", "work", "check", "answer"]
                } else {
                    vec!["plan", "work", "check", "answer"]
                }
            );
            for call in calls.iter() {
                assert_eq!(call.images, ["fixture image"]);
                assert!(call.prompt.contains("SOURCE_MARKER"));
                assert_eq!(call.prompt.matches("Test question").count(), 2);
                assert!(call.prompt.ends_with("Question: Test question"));
                assert!(
                    config.estimate_tokens(&call.system)
                        + config.estimate_tokens(&call.prompt)
                        + config.chat_template_token_reserve
                        + u64::from(call.max_tokens)
                        <= 8192
                );
                assert_eq!(
                    call.max_tokens,
                    if call.role == "answer" { 1024 } else { 512 }
                );
            }
            assert!(!calls[1].prompt.contains("EXTRA_PLAN"));
        }
        drop(sink);
        events.await.unwrap();
        let mut thinking = 0;
        let mut tokens = 0;
        while let Ok(event) = rx.try_recv() {
            match event.event {
                NativeEvent::Thinking { .. } => thinking += 1,
                NativeEvent::Token(text) => {
                    tokens += 1;
                    assert_eq!(text, "Final answer");
                }
                _ => {}
            }
        }
        assert_eq!(thinking, total - 1);
        assert_eq!(tokens, 1);
    }
}
#[tokio::test(start_paused = true)]
async fn full_180_second_limit_is_a_notice_and_keeps_attempt_usage() {
    let config = Config::default();
    assert_eq!(config.thinking_timeout, std::time::Duration::from_secs(180));
    let driver = double(false, true);
    let service = Thinking::new(&config, driver);
    let context = context(&config);
    let model = model();
    let input = ThinkingInput {
        model: &model,
        context: &context,
        images: vec![],
        prefix: None,
        tools_enabled: false,
        decision_tool: false,
        budget: None,
        effort: Default::default(),
        server_tools: None,
        account_tools_enabled: false,
        web_search_tool_enabled: false,
    };
    let (sink, _rx, events) = channel(&config, None);
    let (_stop, stop) = watch::channel(false);
    let (_cancel, cancel) = watch::channel(false);
    let start = tokio::time::Instant::now();
    let result = service.think(&input, &sink, stop, cancel.clone()).await;
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(180));
    assert_eq!(
        result.notice.unwrap().number,
        process_numbers::THINKING_TIME_LIMIT.number
    );
    assert!(result.error.is_none());
    assert_eq!(result.calls.len(), 1);
    assert!(!result.text.is_empty());
    assert!(service.answer(&input, &result, &sink, cancel).await.is_ok());
    drop(sink);
    events.await.unwrap();
}
#[tokio::test]
async fn stop_thinking_keeps_notes_and_continues_but_cancel_stops_output() {
    for whole in [false, true] {
        let config = Config::default();
        let driver = double(false, true);
        let service = Thinking::new(&config, driver.clone());
        let context = context(&config);
        let model = model();
        let input = ThinkingInput {
            model: &model,
            context: &context,
            images: vec![],
            prefix: None,
            tools_enabled: false,
            decision_tool: false,
            budget: None,
            effort: Default::default(),
            server_tools: None,
            account_tools_enabled: false,
            web_search_tool_enabled: false,
        };
        let (sink, mut rx, events) = channel(&config, None);
        let (stop_tx, stop) = watch::channel(false);
        let (cancel_tx, cancel) = watch::channel(false);
        let result = {
            let thinking = service.think(&input, &sink, stop, cancel.clone());
            tokio::pin!(thinking);
            tokio::select! {result=&mut thinking=>result,_=driver.entered.acquire()=>{if whole {cancel_tx.send(true).unwrap();}else{stop_tx.send(true).unwrap();}thinking.await}}
        };
        assert_eq!(result.calls.len(), 1);
        assert!(!result.text.is_empty());
        let answer = service.answer(&input, &result, &sink, cancel).await;
        if whole {
            assert_eq!(result.error, Some(DriverError::Cancelled));
            assert_eq!(answer.err(), Some(DriverError::Cancelled));
            assert_eq!(driver.calls.lock().unwrap().len(), 1);
        } else {
            assert!(result.error.is_none() && answer.is_ok());
            assert_eq!(driver.calls.lock().unwrap().len(), 2);
        }
        drop(sink);
        events.await.unwrap();
        let mut stopped = false;
        while let Ok(event) = rx.try_recv() {
            if let NativeEvent::Step(step) = event.event {
                stopped |= step.step == StepName::ThinkingStopped;
            }
        }
        assert_eq!(stopped, !whole);
    }
}

#[tokio::test]
async fn answer_emits_a_typed_call_waits_for_one_result_and_resumes_the_same_output() {
    let config = Config::default();
    let driver = Arc::new(ToolDriver {
        calls: Mutex::new(vec![]),
    });
    let service = Thinking::new(&config, driver.clone());
    let context = context(&config);
    let model = model();
    let input = ThinkingInput {
        model: &model,
        context: &context,
        images: vec![],
        prefix: None,
        tools_enabled: true,
        decision_tool: false,
        budget: None,
        effort: Default::default(),
        server_tools: None,
        account_tools_enabled: false,
        web_search_tool_enabled: false,
    };
    let thinking = cortex_api::domain::models::thinking::ThinkingResult::default();
    let (sink, mut events_rx, events_task) = channel(&config, None);
    let (result_tx, mut result_rx) = mpsc::unbounded_channel();
    let control = ToolControl::new(result_tx);
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outcome, tool_events) = {
        let answer =
            service.answer_with_tools(&input, &thinking, &sink, cancel, &control, &mut result_rx);
        tokio::pin!(answer);
        let mut tool_events = 0;
        let outcome = loop {
            tokio::select! {
                event = events_rx.recv() => {
                    let event = event.expect("event stream open");
                    if let NativeEvent::ToolCall(request) = event.event {
                        tool_events += 1;
                        assert_eq!(request.name, ToolName::ViewFile);
                        control.submit(ToolResult::output(request.call_id, request.name, "file contents".into())).unwrap();
                    }
                }
                result = &mut answer => break result.unwrap(),
            }
        };
        (outcome, tool_events)
    };
    assert_eq!(tool_events, 1);
    assert_eq!(outcome.text, "Resumed answer");
    {
        let calls = driver.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].tool_history[0].output, "file contents");
    }
    drop(sink);
    events_task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn pending_tool_expires_and_rejects_a_late_result() {
    let config = Config::default();
    let driver = Arc::new(ToolDriver {
        calls: Mutex::new(vec![]),
    });
    let service = Thinking::new(&config, driver);
    let context = context(&config);
    let model = model();
    let input = ThinkingInput {
        model: &model,
        context: &context,
        images: vec![],
        prefix: None,
        tools_enabled: true,
        decision_tool: false,
        budget: None,
        effort: Default::default(),
        server_tools: None,
        account_tools_enabled: false,
        web_search_tool_enabled: false,
    };
    let thinking = cortex_api::domain::models::thinking::ThinkingResult::default();
    let (sink, mut events_rx, events_task) = channel(&config, None);
    let (result_tx, mut result_rx) = mpsc::unbounded_channel();
    let control = ToolControl::new(result_tx);
    let (_cancel_tx, cancel) = watch::channel(false);
    let outcome = {
        let answer =
            service.answer_with_tools(&input, &thinking, &sink, cancel, &control, &mut result_rx);
        tokio::pin!(answer);
        let request = loop {
            tokio::select! {
                event = events_rx.recv() => {
                    if let Some(event) = event
                        && let NativeEvent::ToolCall(request) = event.event
                    {
                        break request;
                    }
                }
                _ = &mut answer => panic!("pending tool should wait for expiry"),
            }
        };
        tokio::time::advance(Duration::from_secs(120)).await;
        let outcome = answer.await;
        (request, outcome)
    };
    assert!(matches!(outcome.1, Err(DriverError::ToolIdleTimeout)));
    assert!(
        control
            .submit(ToolResult::output(
                outcome.0.call_id,
                outcome.0.name,
                "late".into(),
            ))
            .is_err()
    );
    drop(sink);
    events_task.await.unwrap();
}

#[tokio::test]
async fn cancelling_a_pending_tool_rejects_its_result() {
    let config = Config::default();
    let driver = Arc::new(ToolDriver {
        calls: Mutex::new(vec![]),
    });
    let service = Thinking::new(&config, driver);
    let context = context(&config);
    let model = model();
    let input = ThinkingInput {
        model: &model,
        context: &context,
        images: vec![],
        prefix: None,
        tools_enabled: true,
        decision_tool: false,
        budget: None,
        effort: Default::default(),
        server_tools: None,
        account_tools_enabled: false,
        web_search_tool_enabled: false,
    };
    let thinking = cortex_api::domain::models::thinking::ThinkingResult::default();
    let (sink, mut events_rx, events_task) = channel(&config, None);
    let (result_tx, mut result_rx) = mpsc::unbounded_channel();
    let control = ToolControl::new(result_tx);
    let (cancel_tx, cancel) = watch::channel(false);
    let outcome = {
        let answer =
            service.answer_with_tools(&input, &thinking, &sink, cancel, &control, &mut result_rx);
        tokio::pin!(answer);
        let request = loop {
            tokio::select! {
                event = events_rx.recv() => {
                    if let Some(event) = event
                        && let NativeEvent::ToolCall(request) = event.event
                    {
                        break request;
                    }
                }
                _ = &mut answer => panic!("pending tool should wait for a result"),
            }
        };
        cancel_tx.send(true).unwrap();
        (request, answer.await)
    };
    assert!(matches!(outcome.1, Err(DriverError::Cancelled)));
    assert!(
        control
            .submit(ToolResult::output(
                outcome.0.call_id,
                outcome.0.name,
                "cancelled".into(),
            ))
            .is_err()
    );
    drop(sink);
    events_task.await.unwrap();
}
