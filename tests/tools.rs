use cortex_api::domain::models::tools::{
    PendingTool, ToolControl, ToolName, ToolRequest, ToolResult, ToolResultPayload,
};
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

#[test]
fn provider_requests_are_allowlisted_strict_and_bounded() {
    let request = ToolRequest::from_provider(
        "view_file",
        json!({"path":"src/main.rs","start_line":2,"end_line":4}),
    )
    .unwrap();
    assert_eq!(request.name, ToolName::ViewFile);
    assert_eq!(request.arguments["path"], "src/main.rs");
    assert!(ToolRequest::from_provider("shell", json!({"command":"whoami"})).is_err());
    assert!(
        ToolRequest::from_provider(
            "view_file",
            json!({"path":"src/main.rs","read_outside_workspace":true}),
        )
        .is_err()
    );
    assert!(
        ToolRequest::from_provider(
            "view_file",
            json!({"path":"src/main.rs","start_line":1,"end_line":502}),
        )
        .is_err()
    );
    for arguments in [
        json!({"path":"src/main.rs","start_line":0}),
        json!({"path":"src/main.rs","end_line":0}),
        json!({"path":"src/main.rs","start_line":0,"end_line":0}),
        json!({"path":"src/main.rs","start_line":1,"end_line":501}),
    ] {
        assert!(ToolRequest::from_provider("view_file", arguments).is_err());
    }
    assert!(
        ToolRequest::from_provider(
            "view_file",
            json!({"path":"src/main.rs","start_line":1,"end_line":500}),
        )
        .is_ok()
    );
    assert!(ToolRequest::from_provider("grep_search", json!({"query":"x","paths":[]})).is_err());
}

#[test]
fn action_digest_matches_shared_cli_golden_and_is_sensitive_to_uuid_tool_and_arguments() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/output_action_digest.json")).unwrap();
    let call_id = Uuid::parse_str(fixture["call_id"].as_str().unwrap()).unwrap();
    let parse_args = |raw: &str| serde_json::from_str::<serde_json::Value>(raw).unwrap();
    let name = ToolName::RunCommand;
    let first = parse_args(fixture["arguments_raw"][0].as_str().unwrap());
    let reordered = parse_args(fixture["arguments_raw"][1].as_str().unwrap());
    let expected = fixture["digest"].as_str().unwrap();

    assert_eq!(
        cortex_api::domain::models::tools::action_digest(call_id, name, &first),
        expected
    );
    assert_eq!(
        cortex_api::domain::models::tools::action_digest(call_id, name, &reordered),
        expected,
        "reordered nested object keys must preserve the digest"
    );
    assert_eq!(
        cortex_api::domain::models::tools::action_digest(
            Uuid::parse_str(fixture["changed_call_id"]["value"].as_str().unwrap()).unwrap(),
            name,
            &first,
        ),
        fixture["changed_call_id"]["digest"].as_str().unwrap()
    );
    assert_eq!(
        cortex_api::domain::models::tools::action_digest(call_id, ToolName::ViewFile, &first),
        fixture["changed_tool_name"]["digest"].as_str().unwrap()
    );
    assert_eq!(
        cortex_api::domain::models::tools::action_digest(
            call_id,
            name,
            &parse_args(fixture["changed_arguments"]["raw"].as_str().unwrap()),
        ),
        fixture["changed_arguments"]["digest"].as_str().unwrap()
    );
    assert_eq!(
        cortex_api::domain::models::tools::action_digest(
            call_id,
            name,
            &parse_args(fixture["changed_array_order"]["raw"].as_str().unwrap()),
        ),
        fixture["changed_array_order"]["digest"].as_str().unwrap()
    );
}

#[tokio::test]
async fn tool_result_requires_matching_pending_call_and_first_result_wins() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let control = ToolControl::new(tx);
    let call_id = Uuid::now_v7();
    assert!(control.set_pending(PendingTool {
        call_id,
        name: ToolName::RunCommand,
        arguments: json!({"cwd":".","argv":["echo","ok"]}),
        reason: None,
    }));
    let mut progress = control.progress_receiver();
    assert!(!control.mark_progress(Uuid::now_v7()));
    assert!(control.mark_progress(call_id));
    assert!(progress.has_changed().unwrap());
    assert_eq!(progress.borrow_and_update().unwrap().0, call_id);
    assert!(
        control
            .submit(ToolResult::output(
                call_id,
                ToolName::ViewFile,
                "wrong tool".into()
            ))
            .is_err()
    );
    control
        .submit(ToolResult::output(
            call_id,
            ToolName::RunCommand,
            "finished".into(),
        ))
        .unwrap();
    assert!(
        control
            .submit(ToolResult::output(
                call_id,
                ToolName::RunCommand,
                "replay".into()
            ))
            .is_err()
    );
    let received = rx.recv().await.unwrap();
    assert!(matches!(received.payload, ToolResultPayload::Output(output) if output == "finished"));
    assert!(!control.mark_progress(call_id));
}

#[test]
fn action_reason_is_kept_out_of_the_arguments_and_the_digest() {
    let plain = json!({"cwd":".","argv":["ls","-la"]});
    let mut with_reason = plain.clone();
    with_reason["reason"] = json!("  List the files to find the build script.  ");
    let request = ToolRequest::from_provider("run_command", with_reason).unwrap();
    assert_eq!(request.arguments, plain, "the CLI contract must not change");
    assert_eq!(
        request.reason.as_deref(),
        Some("List the files to find the build script.")
    );
    assert_eq!(
        cortex_api::domain::models::tools::action_digest(
            request.call_id,
            request.name,
            &request.arguments
        ),
        cortex_api::domain::models::tools::action_digest(request.call_id, request.name, &plain),
    );
    let serialized = serde_json::to_value(&request).unwrap();
    assert!(
        serialized.get("reason").is_none(),
        "the CLI must not receive a new field"
    );

    let edit = ToolRequest::from_provider(
        "replace_file_content",
        json!({"path":"a.txt","find":"a","replace":"b","reason":"Fix the typo."}),
    )
    .unwrap();
    assert_eq!(edit.reason.as_deref(), Some("Fix the typo."));
    assert!(edit.arguments.get("reason").is_none());

    let blank = ToolRequest::from_provider(
        "run_command",
        json!({"cwd":".","argv":["ls"],"reason":"  "}),
    )
    .unwrap();
    assert_eq!(blank.reason, None);
    for bad in [json!(42), json!("x".repeat(301)), json!("two\nlines")] {
        assert!(
            ToolRequest::from_provider(
                "run_command",
                json!({"cwd":".","argv":["ls"],"reason":bad})
            )
            .is_err()
        );
    }
    // Only actions that need approval take a reason.
    assert!(
        ToolRequest::from_provider("view_file", json!({"path":"a.txt","reason":"why"})).is_err()
    );
}

#[test]
fn decision_tool_is_offered_only_on_request_and_validated() {
    let names = |decisions: bool| {
        cortex_api::domain::models::tools::provider_definitions(decisions)
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(!names(false).contains(&"request_decision".to_owned()));
    assert!(names(true).contains(&"request_decision".to_owned()));
    assert_eq!(names(true).len(), names(false).len() + 1);

    let valid = json!({
        "question":"Which config should change?",
        "recommended":"settings.rs",
        "recommended_reason":"Defaults belong in settings.",
        "alternative":".env"
    });
    let request = ToolRequest::from_provider("request_decision", valid.clone()).unwrap();
    assert_eq!(request.name, ToolName::RequestDecision);
    assert_eq!(request.arguments, valid);
    assert_eq!(request.reason, None);
    for (field, bad) in [
        ("question", json!("")),
        ("question", json!("q".repeat(301))),
        ("recommended", json!("r".repeat(201))),
        ("recommended_reason", json!("bell\u{7}")),
        ("alternative", json!(5)),
    ] {
        let mut arguments = valid.clone();
        arguments[field] = bad;
        assert!(
            ToolRequest::from_provider("request_decision", arguments).is_err(),
            "{field}"
        );
    }
    let mut extra = valid.clone();
    extra["options"] = json!(["a", "b"]);
    assert!(ToolRequest::from_provider("request_decision", extra).is_err());
    let mut missing = valid;
    missing.as_object_mut().unwrap().remove("alternative");
    assert!(ToolRequest::from_provider("request_decision", missing).is_err());
}
