//! Exercises origin-bound approval and question replies through real WebSocket workers.

use super::*;
use crate::app::app_server_requests::BufferedServerRequest;
use crate::app_event::AppEvent;
use crate::app_server_session::AppServerSession;
use crate::app_server_session::ThreadParamsMode;
use codex_app_server_client::AppServerEvent;
use codex_app_server_protocol::CommandExecutionApprovalDecision;
use codex_app_server_protocol::CommandExecutionRequestApprovalParams;
use codex_app_server_protocol::FileChangeApprovalDecision;
use codex_app_server_protocol::FileChangeRequestApprovalParams;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::McpToolCallResult;
use codex_app_server_protocol::McpToolCallStatus;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ToolRequestUserInputAnswer;
use codex_app_server_protocol::ToolRequestUserInputParams;
use codex_app_server_protocol::ToolRequestUserInputResponse;
use codex_protocol::ThreadId;
use futures::SinkExt;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

async fn connection() -> color_eyre::Result<(
    AppServerSession,
    mpsc::UnboundedReceiver<JSONRPCMessage>,
    JoinHandle<color_eyre::Result<()>>,
)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    let (observed, receiver) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut socket = tokio_tungstenite::accept_async(stream).await?;
        while let Some(frame) = socket.next().await {
            let Message::Text(text) = frame? else {
                continue;
            };
            let message: JSONRPCMessage = serde_json::from_str(&text)?;
            match message {
                JSONRPCMessage::Request(request) if request.method == "initialize" => {
                    socket
                        .send(Message::Text(
                            json!({"id":request.id,"result":{
                                "userAgent":"retained-reply-test","codexHome":std::env::temp_dir(),
                                "platformFamily":std::env::consts::FAMILY,
                                "platformOs":std::env::consts::OS
                            }})
                            .to_string()
                            .into(),
                        ))
                        .await?;
                }
                JSONRPCMessage::Notification(_) => {}
                message => observed.send(message)?,
            }
        }
        Ok(())
    });
    let client = crate::connect_remote_app_server(endpoint).await?;
    Ok((
        AppServerSession::new(
            crate::backend_id::BackendId::new(),
            client,
            ThreadParamsMode::Remote,
        ),
        receiver,
        task,
    ))
}

fn patch_request(thread_id: ThreadId) -> ServerRequest {
    ServerRequest::FileChangeRequestApproval {
        request_id: AppServerRequestId::Integer(7),
        params: FileChangeRequestApprovalParams {
            thread_id: thread_id.to_string(),
            turn_id: "turn".into(),
            item_id: "patch".into(),
            started_at_ms: 0,
            reason: None,
            grant_root: None,
        },
    }
}

fn command_request(thread_id: ThreadId) -> ServerRequest {
    ServerRequest::CommandExecutionRequestApproval {
        request_id: AppServerRequestId::Integer(7),
        params: CommandExecutionRequestApprovalParams {
            kind: Default::default(),
            thread_id: thread_id.to_string(),
            turn_id: "turn".into(),
            item_id: "command".into(),
            started_at_ms: 0,
            approval_id: None,
            environment_id: None,
            reason: None,
            network_approval_context: None,
            command: Some("echo hello".into()),
            cwd: None,
            command_actions: None,
            additional_permissions: None,
            proposed_execpolicy_amendment: None,
            proposed_network_policy_amendments: None,
            available_decisions: None,
        },
    }
}

#[tokio::test]
async fn direct_and_buffered_colliding_ids_reply_on_their_origin() -> color_eyre::Result<()> {
    let (mut app, _events, _ops) = crate::app::tests::make_test_app_with_channels().await;
    let (command_server, mut command_replies, command_task) = connection().await?;
    let (mut patch_server, mut patch_replies, patch_task) = connection().await?;
    let command_thread = ThreadId::new();
    let patch_thread = ThreadId::new();
    app.primary_thread_id = Some(command_thread);
    app.active_thread_id = Some(command_thread);
    app.ensure_thread_channel(command_thread);
    app.ensure_thread_channel(patch_thread);
    app.agents_overview
        .dispatched_requests
        .entry(patch_thread)
        .or_default();

    app.handle_app_server_event(
        &command_server,
        AppServerEvent::ServerRequest(Box::new(command_request(command_thread))),
    )
    .await;
    app.handle_app_server_event(
        &patch_server,
        AppServerEvent::ServerRequest(Box::new(patch_request(patch_thread))),
    )
    .await;

    app.submit_thread_op(
        &mut patch_server,
        command_thread,
        AppCommand::ExecApproval {
            id: "command".into(),
            turn_id: None,
            decision: CommandExecutionApprovalDecision::Decline,
        },
    )
    .await?;
    app.primary_thread_id = Some(patch_thread);
    app.active_thread_id = Some(patch_thread);
    app.replay_agents_overview_requests(&command_server, patch_thread)
        .await;
    app.submit_thread_op(
        &mut patch_server,
        patch_thread,
        AppCommand::PatchApproval {
            id: "patch".into(),
            decision: FileChangeApprovalDecision::Accept,
        },
    )
    .await?;

    assert_eq!(
        timeout(Duration::from_secs(/*secs*/ 5), command_replies.recv()).await?,
        Some(JSONRPCMessage::Response(JSONRPCResponse {
            id: AppServerRequestId::Integer(7),
            result: json!({"decision":"decline"})
        }))
    );
    assert_eq!(
        timeout(Duration::from_secs(/*secs*/ 5), patch_replies.recv()).await?,
        Some(JSONRPCMessage::Response(JSONRPCResponse {
            id: AppServerRequestId::Integer(7),
            result: json!({"decision":"accept"})
        }))
    );
    command_server.shutdown().await?;
    patch_server.shutdown().await?;
    command_task.await??;
    patch_task.await??;
    Ok(())
}

fn question(thread: ThreadId, id: i64) -> ServerRequest {
    ServerRequest::ToolRequestUserInput {
        request_id: AppServerRequestId::Integer(id),
        params: ToolRequestUserInputParams {
            thread_id: thread.to_string(),
            turn_id: "turn".into(),
            item_id: "same-item".into(),
            questions: vec![ToolRequestUserInputQuestion {
                id: "q".into(),
                header: "Proceed".into(),
                question: format!("Proceed with request {id}?"),
                is_other: false,
                is_secret: false,
                options: None,
            }],
            is_blocking: true,
            auto_resolution_ms: None,
        },
    }
}

fn answer(id: i64) -> AppCommand {
    AppCommand::UserInputAnswer {
        id: AppServerRequestId::Integer(id),
        response: ToolRequestUserInputResponse {
            answers: HashMap::from([(
                "q".into(),
                ToolRequestUserInputAnswer {
                    answers: vec!["yes".into()],
                },
            )]),
        },
    }
}

fn mcp_call(status: McpToolCallStatus) -> ThreadItemPayload {
    ThreadItemPayload::McpToolCall {
        id: "same-item".into(),
        server: "search".into(),
        tool: "find".into(),
        arguments: json!({}),
        app_context: None,
        mcp_app_resource_uri: None,
        mcp_app_ui: None,
        plugin_id: None,
        read_only_hint: None,
        result: (status == McpToolCallStatus::Completed).then(|| {
            Box::new(McpToolCallResult {
                content: vec![json!({"type": "text", "text": "found"})],
                structured_content: None,
                meta: None,
            })
        }),
        status,
        error: None,
        duration_ms: None,
    }
}

#[tokio::test]
async fn closed_origin_consumes_reply_without_falling_through() -> color_eyre::Result<()> {
    let (mut app, mut events, _ops) = crate::app::tests::make_test_app_with_channels().await;
    let (original, _replies, task) = connection().await?;
    let thread = ThreadId::new();
    app.active_thread_id = Some(thread);
    for request in [patch_request(thread), question(thread, /*id*/ 8)] {
        let request = BufferedServerRequest::new(request, &original.request_handle());
        app.pending_app_server_requests
            .note_buffered_request(&request);
        app.enqueue_thread_request(thread, request.request).await?;
    }
    original.shutdown().await?;
    task.await??;
    app.chat_widget
        .handle_mcp_tool_call_started_now(mcp_call(McpToolCallStatus::InProgress));

    assert!(
        app.try_resolve_app_server_request(
            thread,
            &AppCommand::PatchApproval {
                id: "patch".into(),
                decision: FileChangeApprovalDecision::Accept,
            },
        )
        .await?
    );
    assert!(
        app.try_resolve_app_server_request(thread, &answer(/*id*/ 8))
            .await?
    );
    assert!(
        !app.pending_app_server_requests
            .contains_server_request(&question(thread, /*id*/ 8))
    );
    let diagnostics = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => {
                Some(cell.display_lines(/*width*/ 160)[0].to_string())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(diagnostics.len(), 2);
    let failure = format!("Failed to resolve app-server request for thread {thread}:");
    assert!(diagnostics.iter().all(|line| line.contains(&failure)));
    assert!(
        app.chat_widget
            .active_cell_transcript_lines(/*width*/ 80)
            .is_some()
    );
    app.chat_widget
        .handle_mcp_tool_call_completed_now(mcp_call(McpToolCallStatus::Completed));
    let mut history =
        std::iter::from_fn(|| events.try_recv().ok()).filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => Some(cell),
            _ => None,
        });
    let completed = history
        .next()
        .expect("the running MCP call should complete");
    assert!(completed.as_any().is::<history_cell::McpToolCallCell>());
    assert!(
        completed.display_lines(/*width*/ 80)[0]
            .to_string()
            .contains("Called")
    );
    assert!(history.next().is_none());
    assert!(
        app.thread_event_channels[&thread]
            .store
            .lock()
            .await
            .pending_replay_requests()
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn only_the_live_question_gets_a_reply_and_history() -> color_eyre::Result<()> {
    let (mut app, mut events, _ops) = crate::app::tests::make_test_app_with_channels().await;
    let (server, mut replies, task) = connection().await?;
    let thread = ThreadId::new();
    app.active_thread_id = Some(thread);
    // An MCP call can ask for approval after its activity has started.
    app.chat_widget
        .handle_mcp_tool_call_started_now(mcp_call(McpToolCallStatus::InProgress));
    let pending = &mut app.pending_app_server_requests;
    for id in [8, 9] {
        pending.note_buffered_request(&BufferedServerRequest::new(
            question(thread, id),
            &server.request_handle(),
        ));
    }
    pending
        .resolve_notification(&thread.to_string(), &AppServerRequestId::Integer(8))
        .unwrap();
    assert!(
        app.try_resolve_app_server_request(thread, &answer(/*id*/ 8))
            .await?
    );
    assert!(events.try_recv().is_err());
    assert!(
        app.try_resolve_app_server_request(thread, &answer(/*id*/ 9))
            .await?
    );
    let AppEvent::InsertHistoryCell(cell) = events.try_recv()? else {
        panic!("expected the accepted answer in history");
    };
    let result = cell
        .as_any()
        .downcast_ref::<history_cell::RequestUserInputResultCell>()
        .unwrap();
    assert_eq!(result.questions[0].question, "Proceed with request 9?");
    assert_eq!(result.answers["q"].answers, vec!["yes"]);
    assert!(
        app.chat_widget
            .active_cell_transcript_lines(/*width*/ 80)
            .is_some()
    );
    assert_eq!(
        timeout(Duration::from_secs(/*secs*/ 5), replies.recv()).await?,
        Some(JSONRPCMessage::Response(JSONRPCResponse {
            id: AppServerRequestId::Integer(9),
            result: json!({"answers": {"q": {"answers": ["yes"]}}})
        }))
    );
    server.shutdown().await?;
    task.await??;
    assert_eq!(replies.recv().await, None);
    Ok(())
}

#[tokio::test]
async fn permission_denials_only_enter_the_displayed_owners_history() -> color_eyre::Result<()> {
    let (mut app, mut events, _ops) = crate::app::tests::make_test_app_with_channels().await;
    let (server, mut replies, task) = connection().await?;
    let owner = ThreadId::new();
    app.active_thread_id = Some(ThreadId::new());
    for id in [1, 2] {
        let request = serde_json::from_value(json!({
            "method": "item/permissions/requestApproval",
            "id": id,
            "params": {
                "threadId": owner.to_string(),
                "turnId": "turn",
                "itemId": "same-item",
                "startedAtMs": 0,
                "cwd": if cfg!(windows) { r"C:\tmp" } else { "/tmp" },
                "permissions": {"network": {"enabled": true}},
            },
        }))?;
        app.pending_app_server_requests
            .note_buffered_request(&BufferedServerRequest::new(
                request,
                &server.request_handle(),
            ));
    }
    for id in [2, 1] {
        let op = AppCommand::RequestPermissionsResponse {
            id: AppServerRequestId::Integer(id),
            response: codex_protocol::request_permissions::RequestPermissionsResponse {
                permissions: Default::default(),
                scope: PermissionGrantScope::Turn,
                strict_auto_review: false,
            },
        };
        assert!(app.try_resolve_app_server_request(owner, &op).await?);
        assert_eq!(
            timeout(Duration::from_secs(/*secs*/ 5), replies.recv()).await?,
            Some(JSONRPCMessage::Response(JSONRPCResponse {
                id: AppServerRequestId::Integer(id),
                result: json!({"permissions": {}, "scope": "turn"})
            }))
        );
        if id == 2 {
            assert!(events.try_recv().is_err());
            app.active_thread_id = Some(owner);
        }
    }
    let AppEvent::InsertHistoryCell(cell) = events.try_recv()? else {
        panic!("expected the accepted permission denial in history");
    };
    assert_eq!(
        cell.display_lines(/*width*/ 80)[0].to_string(),
        "You did not grant additional permissions"
    );
    server.shutdown().await?;
    task.await??;
    Ok(())
}
