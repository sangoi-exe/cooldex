//! Run these selection scenarios in the startup fixture's isolated pseudo-terminal.

use super::*;
use codex_app_server_protocol::CommandExecutionApprovalDecision;
use codex_app_server_protocol::McpServerElicitationAction;
use codex_protocol::mcp_approval_meta::APPROVAL_KIND_KEY;
use codex_protocol::mcp_approval_meta::APPROVAL_KIND_MCP_TOOL_CALL;
use crossterm::event::KeyCode;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc::UnboundedReceiver;

enum Selection {
    Parent,
    InactiveAgent,
    McpTool,
    BackgroundTask,
}

pub(super) async fn check_selected_prompts(
    tui: &mut crate::tui::Tui,
    server: &mut AppServerSession,
) -> Result<()> {
    for selection in [
        Selection::Parent,
        Selection::InactiveAgent,
        Selection::McpTool,
        Selection::BackgroundTask,
    ] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        let parent = server.start_thread(&app.config).await?;
        let parent_id = parent.session.thread_id;
        app.enqueue_primary_thread_session(parent.session, parent.turns)
            .await?;
        let owner = match selection {
            Selection::Parent => parent_id,
            Selection::BackgroundTask => {
                let target = server.start_thread(&app.config).await?;
                let id = target.session.thread_id;
                app.agents_overview.blank_sessions.insert(id, target);
                id
            }
            Selection::InactiveAgent | Selection::McpTool => ThreadId::new(),
        };
        let request = if matches!(selection, Selection::McpTool) {
            tool_approval(owner)
        } else {
            exec_approval_request(owner, "turn", "deferred", None)
        };
        if matches!(selection, Selection::BackgroundTask) {
            app.agents_overview
                .dispatched_requests
                .entry(owner)
                .or_default();
            app.handle_app_server_event(
                server,
                codex_app_server_client::AppServerEvent::ServerRequest(Box::new(request)),
            )
            .await;
            assert_eq!(app.agents_overview.dispatched_requests[&owner].len(), 1);
            crossterm::event::buffer_input(b"ya")?;
            boxed_future!(app.select_agents_overview_thread(tui, server, owner)).await?;
            assert_eq!(app.active_thread_id, Some(owner));
            assert!(app.pending_thread_switch_resets > 0);
            // The event loop handles App events before the selected thread's receiver.
            while let Ok(event) = events.try_recv() {
                assert!(!matches!(event, AppEvent::SubmitThreadOp { .. }));
                boxed_future!(app.handle_event(tui, server, event)).await?;
            }
            assert_eq!(app.pending_thread_switch_resets, 0);
            assert!(!app.chat_widget.has_active_modal());
            let event = app.active_thread_rx.as_mut().unwrap().try_recv()?.event;
            assert!(matches!(event, ThreadBufferedEvent::Request(_)));
            boxed_future!(app.handle_active_thread_event(tui, server, event)).await?;
        } else {
            let side_id = ThreadId::new();
            app.side_threads
                .insert(side_id, SideThreadState::new(parent_id));
            app.thread_event_channels.insert(
                side_id,
                ThreadEventChannel::new_with_session(
                    /*capacity*/ 4,
                    test_thread_session(side_id, test_path_buf("/tmp/side")),
                    Vec::new(),
                ),
            );
            app.select_agent_thread(tui, server, side_id).await?;
            assert_eq!(app.active_thread_id, Some(side_id));
            while let Ok(event) = events.try_recv() {
                boxed_future!(app.handle_event(tui, server, event)).await?;
            }
            assert!(
                app.pending_app_server_requests
                    .note_server_request(&request)
                    .is_none()
            );
            app.enqueue_thread_request(owner, request).await?;
            assert!(!app.chat_widget.has_active_view());
            crossterm::event::buffer_input(b"\rya")?;
            app.toggle_side_conversation(tui, server).await?;
            assert_eq!(app.active_thread_id, Some(parent_id));
            while app.pending_thread_switch_resets > 0 {
                let event = events.try_recv()?;
                assert!(!matches!(event, AppEvent::SubmitThreadOp { .. }));
                boxed_future!(app.handle_event(tui, server, event)).await?;
            }
        }
        assert!(!app.startup_protected_input_boundary);
        assert!(app.chat_widget.has_active_modal());
        // On the parent path, let the draw win the race and drain the entire queue.
        if !matches!(selection, Selection::Parent) {
            assert!(crossterm::event::poll(Duration::ZERO)?);
            let crossterm::event::Event::Key(key) = crossterm::event::read()? else {
                panic!("expected a buffered decision key");
            };
            let expected = if matches!(selection, Selection::BackgroundTask) {
                KeyCode::Char('y')
            } else {
                KeyCode::Enter
            };
            assert_eq!(key.code, expected);
            app.handle_tui_event(tui, server, TuiEvent::Key(key))
                .await?;
        }
        app.handle_tui_event(tui, server, TuiEvent::Draw).await?;
        let (label, choice) = if matches!(selection, Selection::McpTool) {
            ("Allow", KeyCode::Enter)
        } else {
            ("echo hello", KeyCode::Char('y'))
        };
        assert!(buffer_text(tui.terminal.previous_buffer()).contains(label));
        assert!(!crossterm::event::poll(Duration::ZERO)?);
        assert!(decisions(&mut events).next().is_none());

        app.handle_tui_event(tui, server, TuiEvent::Key(choice.into()))
            .await?;
        assert!(!app.chat_widget.has_active_modal());
        let mut submitted = decisions(&mut events);
        let (thread_id, op) = submitted.next().expect("fresh decision");
        assert_eq!(thread_id, owner);
        if matches!(selection, Selection::McpTool) {
            assert!(matches!(op, Op::ResolveElicitation {
                server_name,
                request_id: AppServerRequestId::Integer(42),
                decision: McpServerElicitationAction::Accept,
                content: None,
                meta: None,
            } if server_name == "tools"));
        } else {
            assert!(matches!(op, Op::ExecApproval {
                id, decision: CommandExecutionApprovalDecision::Accept, ..
            } if id == "deferred"));
        }
        assert!(submitted.next().is_none());
    }
    Ok(())
}

fn decisions(events: &mut UnboundedReceiver<AppEvent>) -> impl Iterator<Item = (ThreadId, Op)> {
    std::iter::from_fn(|| events.try_recv().ok()).filter_map(|event| match event {
        AppEvent::SubmitThreadOp { thread_id, op } => Some((thread_id, op)),
        _ => None,
    })
}

fn tool_approval(owner: ThreadId) -> ServerRequest {
    ServerRequest::McpServerElicitationRequest {
        request_id: AppServerRequestId::Integer(42),
        params: McpServerElicitationRequestParams {
            thread_id: owner.to_string(),
            turn_id: Some("turn".into()),
            server_name: "tools".into(),
            request: McpServerElicitationRequest::Form {
                meta: Some(serde_json::json!({(APPROVAL_KIND_KEY): APPROVAL_KIND_MCP_TOOL_CALL})),
                message: "Run tool?".into(),
                requested_schema: serde_json::from_value(serde_json::json!({
                    "type": "object",
                    "properties": {},
                }))
                .unwrap(),
            },
        },
    }
}
