use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_fake_rollout;
use app_test_support::create_mock_responses_server_repeating_assistant;
use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ThreadReadParams;
use codex_app_server_protocol::ThreadReadResponse;
use codex_app_server_protocol::ThreadResumeParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;

const DEFAULT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

// Merge-safety anchor: retired native review and Plan requests fail before work, while ordinary turns remain available.
#[tokio::test]
async fn retired_review_and_plan_requests_fail_before_work_and_allow_ordinary_successor()
-> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_provider_config("supports_websockets = false")
        .disable_feature(Feature::ShellSnapshot)
        .disable_feature(Feature::ComputerUse)
        .write(codex_home.path())?;
    let thread_id = create_fake_rollout(
        codex_home.path(),
        "2025-01-05T12-00-00",
        "2025-01-05T12:00:00Z",
        "Saved user message",
        Some("mock_provider"),
        /*git_info*/ None,
    )?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized()
        .await?;
    let resume = mcp
        .send_thread_resume_request(ThreadResumeParams {
            thread_id: thread_id.clone(),
            ..Default::default()
        })
        .await?;
    let resumed: ThreadResumeResponse =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(resume)).await??;
    assert_eq!(resumed.thread.id, thread_id);
    let read = mcp
        .send_thread_read_request(ThreadReadParams {
            thread_id: thread_id.clone(),
            include_turns: true,
        })
        .await?;
    let before: ThreadReadResponse =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(read)).await??;
    assert_eq!(before.thread.turns.len(), 1);
    mcp.clear_message_buffer();

    let plan_params = json!({
        "threadId": thread_id.clone(),
        "input": [{"type": "text", "text": "retired mode"}],
        "collaborationMode": {
            "mode": "plan",
            "settings": {"model": "mock-model", "reasoning_effort": null, "developer_instructions": null}
        }
    });
    let mut default_params = plan_params.clone();
    default_params["collaborationMode"]["mode"] = json!("default");
    let _: TurnStartParams = serde_json::from_value(default_params)?;

    for (method, params, unknown) in [
        (
            "review/start",
            json!({"threadId": "not-a-thread-id", "target": {"type": "uncommittedChanges"}}),
            "review/start",
        ),
        (
            "review/start",
            json!({"threadId": thread_id.clone(), "target": {"type": "uncommittedChanges"}}),
            "review/start",
        ),
        ("turn/start", plan_params, "plan"),
    ] {
        let request = mcp.send_raw_request(method, Some(params)).await?;
        let error: JSONRPCError = timeout(
            DEFAULT_READ_TIMEOUT,
            mcp.read_stream_until_error_message(RequestId::Integer(request)),
        )
        .await??;
        assert_eq!(error.error.code, -32600);
        assert!(
            error.error.message.contains("unknown variant")
                && error.error.message.contains(unknown),
            "unexpected error for {method}: {:?}",
            error.error
        );
        assert_eq!(error.error.data, None);
    }

    let read = mcp
        .send_thread_read_request(ThreadReadParams {
            thread_id: thread_id.clone(),
            include_turns: true,
        })
        .await?;
    let after: ThreadReadResponse =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(read)).await??;
    assert_eq!(after.thread.turns, before.thread.turns);
    let pending = mcp.pending_notification_methods();
    for method in [
        "turn/started",
        "turn/completed",
        "item/started",
        "item/completed",
    ] {
        assert!(
            !pending.iter().any(|pending| pending.as_str() == method),
            "{pending:?}"
        );
    }
    assert!(
        server
            .received_requests()
            .await
            .expect("mock server records requests")
            .iter()
            .all(|request| !request.url.path().ends_with("/responses"))
    );

    let completed = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread_id.clone(),
            input: vec![UserInput::Text {
                text: "ordinary successor".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        }),
    )
    .await??;
    assert_eq!(completed.turn.status, TurnStatus::Completed);
    let requests = server
        .received_requests()
        .await
        .expect("mock server records requests");
    let responses: Vec<_> = requests
        .iter()
        .filter(|request| request.url.path().ends_with("/responses"))
        .collect();
    assert_eq!(responses.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&responses[0].body)?;
    assert_eq!(body["model"], "mock-model");
    assert!(
        body["input"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| {
                item["role"] == "user"
                    && item["content"].as_array().is_some_and(|parts| {
                        parts
                            .iter()
                            .any(|part| part["text"] == "ordinary successor")
                    })
            }))
    );
    let read = mcp
        .send_thread_read_request(ThreadReadParams {
            thread_id,
            include_turns: true,
        })
        .await?;
    let final_history: ThreadReadResponse =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(read)).await??;
    assert_eq!(
        final_history.thread.turns.len(),
        before.thread.turns.len() + 1
    );
    assert_eq!(
        &final_history.thread.turns[..before.thread.turns.len()],
        before.thread.turns.as_slice()
    );
    assert_eq!(
        final_history.thread.turns.last().unwrap().id,
        completed.turn.id
    );
    Ok(())
}
