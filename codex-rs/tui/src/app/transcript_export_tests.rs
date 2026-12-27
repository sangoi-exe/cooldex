use std::sync::Arc;

use pretty_assertions::assert_eq;

use super::render_markdown_transcript;
use super::write_transcript;
use crate::history_cell::AgentMarkdownCell;
use crate::history_cell::HistoryCell;
use crate::history_cell::PlainHistoryCell;
use crate::history_cell::UserHistoryCell;
use codex_app_server_protocol::ThreadItemPayload;

#[tokio::test]
async fn live_file_exports_preserve_running_command_and_stream_consolidation()
-> color_eyre::Result<()> {
    use crate::app::App;
    use crate::app::tests::make_test_app_with_channels;
    use crate::app::tests::test_thread_session;
    use crate::app_event::AppEvent;
    use crate::app_event::TranscriptExportDestination;
    use crate::chatwidget::tests::helpers::begin_exec;
    use crate::chatwidget::tests::helpers::complete_assistant_message;
    use crate::chatwidget::tests::helpers::end_exec;
    use crate::chatwidget::tests::helpers::handle_agent_message_delta;
    use crate::chatwidget::tests::helpers::handle_turn_started;
    use crate::chatwidget::tests::helpers::set_fast_mode_test_catalog;
    use crate::exec_cell::ExecCell;
    use codex_app_server_protocol::AgentMessageDeltaNotification;
    use codex_app_server_protocol::CommandExecutionOutputDeltaNotification;
    use codex_app_server_protocol::ErrorNotification;
    use codex_app_server_protocol::ServerNotification;
    use codex_app_server_protocol::TurnError;
    use codex_features::Feature;
    use codex_protocol::ThreadId;
    use crossterm::event::KeyCode;

    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let thread = ThreadId::new();
    let session = test_thread_session(thread, app.config.cwd.to_path_buf());
    app.chat_widget.handle_thread_session_quiet(session);
    set_fast_mode_test_catalog(&mut app.chat_widget);
    app.chat_widget.set_model("gpt-5.4");
    app.chat_widget.set_feature_enabled(Feature::FastMode, true);
    app.chat_widget.set_side_conversation_active(true);
    handle_turn_started(&mut app.chat_widget, "turn-1");
    let dir = tempfile::tempdir()?;
    let mut export = async |app: &mut App, name: &str| -> color_eyre::Result<String> {
        let path = dir.path().join(name);
        app.app_event_tx.send(AppEvent::ExportTranscript {
            destination: TranscriptExportDestination::File(path.clone()),
            loaded_only: true,
        });
        while let Ok(event) = events.try_recv() {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
        }
        Ok(std::fs::read_to_string(path)?)
    };

    let report_error = |app: &mut App, message: &str| {
        app.chat_widget.handle_server_notification(
            ServerNotification::Error(ErrorNotification {
                thread_id: thread.to_string(),
                turn_id: "other-turn".into(),
                will_retry: false,
                error: TurnError {
                    message: message.into(),
                    codex_error_info: None,
                    additional_details: None,
                    misalignment: None,
                },
            }),
            None,
        );
    };
    let deny_fast = |app: &mut App| {
        app.chat_widget.handle_paste("/fast ".into());
        app.chat_widget.handle_key_event(KeyCode::Enter.into());
        assert!(app.chat_widget.composer_text_with_pending().is_empty());
        assert_eq!(app.chat_widget.current_service_tier(), None);
    };
    let denial = "'/fast' is unavailable in side conversations";
    // Merge-safety anchor: preamble consolidation precedes the late item completion, but the command already needs to capture output.
    app.chat_widget.handle_server_notification(
        ServerNotification::AgentMessageDelta(AgentMessageDeltaNotification {
            thread_id: thread.to_string(),
            turn_id: "turn-1".into(),
            item_id: "preamble".into(),
            delta: "Checking files now.\n".into(),
        }),
        None,
    );
    app.chat_widget.on_commit_tick();
    report_error(&mut app, "Failed during preamble");
    let command = begin_exec(&mut app.chat_widget, "cmd", "echo hello");
    report_error(&mut app, "Failed during command");
    deny_fast(&mut app);
    let running = export(&mut app, "running.md").await?;
    assert!(running.contains("Failed during command"));
    assert_eq!(running.matches(denial).count(), 1);
    assert!(
        !app.transcript_cells
            .iter()
            .any(|cell| cell.as_any().is::<ExecCell>())
    );
    assert!(running.contains("echo hello"));
    app.chat_widget.handle_server_notification(
        ServerNotification::CommandExecutionOutputDelta(CommandExecutionOutputDeltaNotification {
            thread_id: thread.to_string(),
            turn_id: "turn-1".into(),
            item_id: "cmd".into(),
            delta: "later output\n".into(),
        }),
        /*replay_kind*/ None,
    );
    let output = export(&mut app, "output.md").await?;
    assert_eq!(output.matches("Checking files now.").count(), 1);
    assert_eq!(output.matches("Failed during preamble").count(), 1);
    assert!(output.contains("echo hello"));
    assert!(output.contains("later output"));
    complete_assistant_message(
        &mut app.chat_widget,
        "preamble",
        "Checking files now.\n",
        None,
    );
    end_exec(&mut app.chat_widget, command, "later output\n", "", 0);

    handle_agent_message_delta(&mut app.chat_widget, "First **line**\nsecond");
    app.chat_widget.on_commit_tick();
    let partial = export(&mut app, "partial.md").await?;
    assert!(partial.contains("First **line**\nsecond"));
    assert!(
        app.transcript_cells
            .last()
            .is_some_and(|cell| cell.as_any().is::<crate::history_cell::AgentMessageCell>())
    );
    let mut commands = app
        .transcript_cells
        .iter()
        .filter_map(|cell| cell.as_any().downcast_ref::<ExecCell>());
    assert!(!commands.next().expect("completed command").is_active());
    assert!(commands.next().is_none());
    let before_refusal = app.transcript_cells.len();
    assert_eq!(export(&mut app, "running.md").await?, running);
    assert_eq!(app.transcript_cells.len(), before_refusal);

    // Merge-safety anchor: a different turn's diagnostic must not split the run of assistant fragments.
    report_error(&mut app, "Failed during answer");
    deny_fast(&mut app);
    handle_agent_message_delta(&mut app.chat_widget, " line\n");
    app.chat_widget.on_commit_tick();
    complete_assistant_message(
        &mut app.chat_widget,
        "msg-1",
        "First **line**\nsecond line\n",
        /*phase*/ None,
    );
    let finished = export(&mut app, "finished.md").await?;
    assert_eq!(finished.matches("Checking files now.").count(), 1);
    assert_eq!(finished.matches("Failed during preamble").count(), 1);
    assert_eq!(finished.matches(denial).count(), 2);
    assert_eq!(finished.matches("First").count(), 1);
    assert!(finished.contains("## Assistant\n\nFirst **line**\nsecond line"));
    assert_eq!(finished.matches("Failed during answer").count(), 1);
    assert!(finished.find("second line").unwrap() < finished.find("Failed during answer").unwrap());
    assert_eq!(
        app.transcript_cells
            .iter()
            .filter(|cell| cell.as_any().is::<AgentMarkdownCell>())
            .count(),
        2
    );
    assert!(
        !app.transcript_cells
            .iter()
            .any(|cell| cell.as_any().is::<crate::history_cell::AgentMessageCell>())
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn live_export_captures_streamed_markdown_once_without_ending_the_stream() {
    use crate::app_event::AppEvent;
    use crate::chatwidget::tests::helpers::handle_agent_message_delta;
    use crate::chatwidget::tests::helpers::make_chatwidget_manual_with_sender;
    use crate::history_cell::AgentMessageCell;
    use crate::history_cell::new_user_prompt;

    let (mut chat, _tx, mut rx, _ops) = make_chatwidget_manual_with_sender().await;
    handle_agent_message_delta(&mut chat, "First **line**\nsecond");
    chat.on_commit_tick();
    let mut cells: Vec<Arc<dyn HistoryCell>> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => Some(Arc::from(cell)),
            _ => None,
        })
        .collect();
    assert!(cells[0].as_any().is::<AgentMessageCell>());
    cells.push(Arc::new(PlainHistoryCell::new(vec!["notice".into()])));
    let steer = new_user_prompt("steer".into(), vec![], vec![], vec![]);
    cells.push(Arc::new(steer));
    let snapshot = chat.live_export_snapshot(&cells);
    handle_agent_message_delta(&mut chat, " line");
    let expected = "# Codex conversation\n\n## Assistant\n\nFirst **line**\nsecond";
    let tail = "\n\n## Activity\n\n    notice\n\n## User\n\nsteer\n";
    assert_eq!(
        render_markdown_transcript(&snapshot).unwrap(),
        format!("{expected}{tail}")
    );
    assert_eq!(
        render_markdown_transcript(&chat.live_export_snapshot(&cells)).unwrap(),
        format!("{expected} line{tail}")
    );
}

#[test]
fn markdown_transcript_preserves_messages_and_formats_activity() {
    assert!(render_markdown_transcript(&[]).is_err());
    let user = |message: &str, local_image_paths| {
        Arc::new(UserHistoryCell {
            source: None,
            client_id: None,
            presentation: Default::default(),
            message: message.to_string(),
            text_elements: Vec::new(),
            local_image_paths,
            remote_image_urls: Vec::new(),
        }) as Arc<dyn HistoryCell>
    };
    let cells = vec![
        user(
            concat!(
                "# Context from my IDE setup:\n\n## Active file: src/lib.rs\n\n",
                "## My request for Codex:\nExplain \u{1b}[31m**the change**\u{1b}[0m"
            ),
            Vec::new(),
        ),
        Arc::new(AgentMarkdownCell::new(
            "```rust\nlet answer = 42;\n```".to_string(),
            std::path::Path::new("."),
        )),
        Arc::new(PlainHistoryCell::new(vec!["$ cargo test".into()])),
        Arc::new(PlainHistoryCell::new(vec![
            "■ Export failed: missing parent".into(),
        ])),
        Arc::new(PlainHistoryCell::new(vec![
            "• Copy unconfirmed; /export saves chat".into(),
        ])),
        user("", vec!["image.png".into()]),
        user("[Image #1] describe this", vec!["image.png".into()]),
    ];

    insta::assert_snapshot!(
        "markdown_transcript",
        render_markdown_transcript(&cells).expect("exported transcript")
    );
}

#[test]
fn persisted_transcript_includes_file_and_mcp_details() {
    let cells = [
        serde_json::json!({
            "type": "fileChange", "id": "patch", "status": "completed",
            "changes": [{"path": "src/lib.rs", "kind": {"type": "add"},
                "diff": "+fn answer() -> u8 { 42 }"}]
        }),
        serde_json::json!({
            "type": "mcpToolCall", "id": "tool", "server": "docs", "tool": "search",
            "status": "completed", "arguments": {"query": "export"},
            "result": {"content": [
                {"type": "text", "text": "\u{1b}[31mmatching docs\u{1b}[0m\nnext line"},
                {"type": "image", "data": "c2VjcmV0", "mimeType": "image/png"},
                {"type": "audio", "data": "c2VjcmV0", "mimeType": "audio/wav"},
                {"type": "resource", "resource": {
                    "uri": "file:///report.md", "text": "hidden resource body"}},
                {"type": "resource_link", "uri": "file:///linked.md", "name": "linked"}
            ],
                "structuredContent": {"count": 1}, "_meta": null}
        }),
        serde_json::json!({
            "type": "mcpToolCall", "id": "failed", "server": "docs", "tool": "fetch",
            "status": "failed", "arguments": {"id": 7},
            "error": {"message": "document unavailable\n# injected heading"}
        }),
    ]
    .into_iter()
    .map(|item| serde_json::from_value::<ThreadItemPayload>(item).expect("valid thread item"))
    .filter_map(|item| {
        super::export_activity_cell(&item).map(|cell| Arc::new(cell) as Arc<dyn HistoryCell>)
    })
    .collect::<Vec<_>>();
    let markdown = render_markdown_transcript(&cells).expect("exported transcript");

    for detail in [
        "src/lib.rs",
        "+fn answer() -> u8 { 42 }",
        r#"{"query":"export"}"#,
        "matching docs",
        "next line",
        "Returned image",
        "<audio content>",
        "embedded resource: file:///report.md",
        "link: file:///linked.md",
        r#"structured result: {"count":1}"#,
        "document unavailable",
        "    # injected heading",
    ] {
        assert!(markdown.contains(detail), "missing {detail}: {markdown}");
    }
    assert!(!markdown.contains("c2VjcmV0"));
    assert!(!markdown.contains('\u{1b}'));
}

#[test]
fn transcript_file_resolves_relative_paths_and_refuses_to_overwrite() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = write_transcript(
        directory.path(),
        "conversation.md".as_ref(),
        "# First export\n",
    )
    .expect("write first export");

    assert_eq!(path, directory.path().join("conversation.md"));
    assert!(write_transcript(directory.path(), &path, "# Second export\n").is_err());
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        "# First export\n"
    );

    let directory_name = directory.path().file_name().expect("directory name");
    let requested = std::path::Path::new("~")
        .join(directory_name)
        .join("conversation.md");
    let error = write_transcript(directory.path(), &requested, "# Export\n")
        .expect_err("missing home-relative parent directory");
    assert!(error.contains(&dirs::home_dir().expect("home").display().to_string()));
}

#[test]
fn persisted_web_and_image_activity_preserves_full_details() {
    let items = [
        serde_json::json!({
            "type": "reasoning", "id": "reasoning",
            "summary": ["Inspect **the saved result**."], "content": ["Raw details stay hidden."]
        }),
        serde_json::json!({
            "type": "webSearch", "id": "open", "query": "",
            "action": {"type": "openPage", "url": "https://example.com/long/path?query=full#details"}
        }),
        serde_json::json!({
            "type": "webSearch", "id": "find", "query": "",
            "action": {"type": "findInPage", "url": "https://example.com/long/path", "pattern": "needle"}
        }),
        serde_json::json!({
            "type": "imageView", "id": "image", "path": "C:\\workspace\\assets\\screenshot.png"
        }),
    ].into_iter().map(|item| serde_json::from_value::<ThreadItemPayload>(item).expect("valid thread item"));
    let cells = crate::thread_transcript::thread_items_to_transcript_cells(
        /*thread_id*/ None,
        &codex_utils_absolute_path::AbsolutePathBuf::current_dir().expect("cwd"),
        items,
        crate::thread_transcript::RawReasoningVisibility::Hidden,
        /*config*/ None,
    );
    insta::assert_snapshot!(render_markdown_transcript(&cells).expect("exported transcript"));
}
