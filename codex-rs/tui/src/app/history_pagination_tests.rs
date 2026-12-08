//! Older pages must preserve newer events and repeated visible prompts precisely.

use super::*;
use crate::app::test_support::make_test_app;
use crate::history_cell::ComputerActivityCell;
use crate::history_cell::FinalMessageSeparator;
use crate::history_cell::ForkedThreadHistoryCell;
use crate::history_cell::UserHistoryCell;
use codex_app_server_protocol::ThreadItem;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::UserInput;
use pretty_assertions::assert_eq;

fn turn(id: &str, status: TurnStatus, item_ids: &[&str]) -> Turn {
    Turn {
        id: id.to_string(),
        root_turn_id: None,
        items: item_ids
            .iter()
            .map(|id| ThreadItemPayload::UserMessage {
                id: id.to_string(),
                client_id: None,
                content: Vec::new(),
            })
            .map(ThreadItem::untimed)
            .collect(),
        items_view: TurnItemsView::Full,
        status,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    }
}

#[test]
fn overlapping_history_keeps_live_turn_state_and_newer_items() {
    let mut current = vec![turn("shared", TurnStatus::InProgress, &["overlap", "live"])];
    let older = vec![
        turn("old", TurnStatus::Completed, &["first"]),
        turn("shared", TurnStatus::Completed, &["before", "overlap"]),
    ];
    merge_older_turns(&mut current, older);
    assert_eq!(
        current,
        vec![
            turn("old", TurnStatus::Completed, &["first"]),
            turn(
                "shared",
                TurnStatus::InProgress,
                &["before", "overlap", "live"]
            ),
        ],
    );
}

#[test]
fn rebased_history_merges_overlapping_turns_and_items_in_order() {
    let mut current = vec![
        turn("one", TurnStatus::Completed, &["before", "after"]),
        turn("three", TurnStatus::Completed, &["last"]),
    ];
    let page = vec![
        turn("zero", TurnStatus::Completed, &["first"]),
        turn(
            "one",
            TurnStatus::Completed,
            &["before", "between", "after"],
        ),
        turn("two", TurnStatus::Completed, &["middle"]),
        turn("three", TurnStatus::Completed, &["last"]),
    ];
    merge_older_turns(&mut current, page);
    assert_eq!(
        current,
        vec![
            turn("zero", TurnStatus::Completed, &["first"]),
            turn(
                "one",
                TurnStatus::Completed,
                &["before", "between", "after"]
            ),
            turn("two", TurnStatus::Completed, &["middle"]),
            turn("three", TurnStatus::Completed, &["last"]),
        ],
    );
}

fn user_cell(message: &str) -> Arc<dyn HistoryCell> {
    Arc::new(UserHistoryCell {
        source: None,
        client_id: None,
        presentation: Default::default(),
        message: message.to_string(),
        text_elements: Vec::new(),
        local_image_paths: Vec::new(),
        remote_image_urls: Vec::new(),
    })
}

#[tokio::test]
async fn fork_lineage_stays_before_repeated_older_history_pages() {
    let mut app = make_test_app().await;
    app.transcript_cells = vec![
        Arc::new(ForkedThreadHistoryCell(
            crate::history_cell::PlainHistoryCell::new(vec!["Thread forked from parent".into()]),
        )),
        Arc::new(crate::history_cell::PlainHistoryCell::new(vec![
            "recent history".into(),
        ])),
    ];

    app.prepend_older_transcript_cells(vec![Arc::new(crate::history_cell::PlainHistoryCell::new(
        vec!["older history".into()],
    ))]);
    app.prepend_older_transcript_cells(vec![Arc::new(crate::history_cell::PlainHistoryCell::new(
        vec!["oldest history".into()],
    ))]);

    let rendered = app
        .transcript_cells
        .iter()
        .flat_map(|cell| cell.display_lines(/*width*/ 80))
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(rendered, @r###"
    Thread forked from parent
    oldest history
    older history
    recent history
    "###);
}

fn replay_user_cells(
    app: &mut App,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    turns: Vec<Turn>,
) -> Vec<Arc<dyn HistoryCell>> {
    app.chat_widget
        .replay_thread_turns(turns, ReplayKind::ResumeInitialMessages);
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) if cell.as_any().is::<UserHistoryCell>() => {
                Some(Arc::from(cell))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn older_page_preserves_replayed_identical_prompts() {
    let (mut app, mut events, _ops) = crate::app::tests::make_test_app_with_channels().await;
    let user = || {
        ThreadItem::untimed(ThreadItemPayload::UserMessage {
            id: "shared".to_string(),
            client_id: None,
            content: vec![UserInput::Text {
                text: "repeat".to_string(),
                text_elements: Vec::new(),
            }],
        })
    };
    let mut visible = turn("visible", TurnStatus::Completed, &[]);
    visible.items.push(user());
    let mut later = turn("later", TurnStatus::Completed, &[]);
    later.items.push(user());
    let mut turns = vec![visible, later];
    app.transcript_cells = replay_user_cells(&mut app, &mut events, turns.clone());
    assert_eq!(app.transcript_cells.len(), 2);
    let visible_cell = Arc::clone(&app.transcript_cells[0]);
    let later_cell = Arc::clone(&app.transcript_cells[1]);
    let visible_source = &visible_cell
        .as_any()
        .downcast_ref::<UserHistoryCell>()
        .unwrap()
        .source;
    assert_eq!(visible_source, &Some(("visible".into(), "shared".into())));
    let mut older = turn("unrelated-older", TurnStatus::Completed, &[]);
    older
        .items
        .push(ThreadItem::untimed(ThreadItemPayload::UserMessage {
            id: "older-item".to_string(),
            client_id: None,
            content: vec![UserInput::Text {
                text: "unrelated older prompt".to_string(),
                text_elements: Vec::new(),
            }],
        }));
    let page = vec![(older.id.clone(), older.items[0].payload.clone())];
    merge_older_turns(&mut turns, vec![older]);
    let older_cells = app.project_older_history_cells(
        page,
        &turns,
        ThreadId::new(),
        &app.config.cwd.clone(),
        RawReasoningVisibility::Hidden,
    );
    app.prepend_older_transcript_cells(older_cells);
    assert_eq!(app.transcript_cells.len(), 3);
    assert!(Arc::ptr_eq(&app.transcript_cells[1], &visible_cell));
    assert!(Arc::ptr_eq(&app.transcript_cells[2], &later_cell));
    assert_eq!(
        later_cell
            .as_any()
            .downcast_ref::<UserHistoryCell>()
            .unwrap()
            .source,
        Some(("later".into(), "shared".into()))
    );
}

#[tokio::test]
async fn paginated_projection_keeps_user_sources_across_grouped_items() {
    let app = make_test_app().await;
    let computer = |id: &str| {
        serde_json::from_value::<ThreadItem>(serde_json::json!({
            "type": "mcpToolCall", "id": id, "server": "cua_repl", "tool": "js",
            "status": "completed", "arguments": {"title": format!("Inspect {id}")},
            "appContext": null, "pluginId": null, "readOnlyHint": null,
            "result": {"content": [], "structuredContent": null},
            "error": null, "durationMs": 10
        }))
        .expect("valid completed computer call")
        .payload
    };
    let user = || ThreadItemPayload::UserMessage {
        id: "shared".to_string(),
        client_id: None,
        content: vec![UserInput::Text {
            text: "repeat".to_string(),
            text_elements: Vec::new(),
        }],
    };
    let cells = thread_items_with_turns_to_transcript_cells(
        Some(ThreadId::new()),
        &app.config.cwd,
        vec![
            ("first".to_string(), computer("call-a")),
            ("first".to_string(), computer("call-b")),
            ("first".to_string(), user()),
            ("second".to_string(), user()),
        ],
        RawReasoningVisibility::Hidden,
        Some(&app.config),
    );
    let groups = cells
        .iter()
        .filter_map(|cell| cell.as_any().downcast_ref::<ComputerActivityCell>())
        .map(|cell| cell.call_ids().map(str::to_string).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let sources = cells
        .iter()
        .filter_map(|cell| cell.as_any().downcast_ref::<UserHistoryCell>())
        .map(|cell| cell.source.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        groups,
        vec![vec!["call-a".to_string(), "call-b".to_string()]]
    );
    assert_eq!(
        sources,
        vec![
            Some(("first".into(), "shared".into())),
            Some(("second".into(), "shared".into())),
        ]
    );
    let unowned = crate::thread_transcript::thread_items_to_transcript_cells(
        Some(ThreadId::new()),
        &app.config.cwd,
        [user()],
        RawReasoningVisibility::Hidden,
        Some(&app.config),
    );
    assert_eq!(
        unowned[0]
            .as_any()
            .downcast_ref::<UserHistoryCell>()
            .unwrap()
            .source,
        None
    );
}

#[tokio::test]
async fn paginated_items_keep_turn_groups_and_completion_boundaries() {
    let computer = |id: &str| {
        serde_json::from_value(serde_json::json!({
            "type": "mcpToolCall", "id": id, "server": "cua_repl", "tool": "js",
            "status": "completed", "arguments": {"title": format!("Inspect {id}")},
            "appContext": null, "pluginId": null, "readOnlyHint": null,
            "result": {"content": [], "structuredContent": null},
            "error": null, "durationMs": 10
        }))
        .expect("valid completed computer call")
    };
    for status in [
        TurnStatus::Completed,
        TurnStatus::Failed,
        TurnStatus::Interrupted,
    ] {
        let mut app = make_test_app().await;
        let cwd = app.config.cwd.clone();
        let thread_id = ThreadId::new();
        let expected_completions = usize::from(status == TurnStatus::Completed);
        let mut first = turn("first", status, &[]);
        first.items = vec![
            computer("older-call"),
            ThreadItem::untimed(ThreadItemPayload::UserMessage {
                id: "prompt".to_string(),
                client_id: None,
                content: vec![UserInput::Text {
                    text: "ordinary prompt".to_string(),
                    text_elements: Vec::new(),
                }],
            }),
        ];
        first.completed_at = Some(1_700_000_000);
        first.duration_ms = Some(125_000);
        let mut second = turn("second", TurnStatus::InProgress, &[]);
        second.items = vec![computer("newer-call")];
        let turns = vec![first, second];
        let items = turns
            .iter()
            .flat_map(|turn| {
                turn.item_payloads()
                    .map(|item| (turn.id.clone(), item.clone()))
            })
            .collect::<Vec<_>>();

        let cells = app.project_older_history_cells(
            items.clone(),
            &turns,
            thread_id,
            &cwd,
            RawReasoningVisibility::Hidden,
        );
        let groups = cells
            .iter()
            .filter_map(|cell| cell.as_any().downcast_ref::<ComputerActivityCell>())
            .map(|cell| cell.call_ids().map(str::to_string).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        let completions = cells
            .iter()
            .filter(|cell| cell.as_any().is::<FinalMessageSeparator>())
            .count();
        let visible_users = cells
            .iter()
            .filter(|cell| cell.as_any().is::<UserHistoryCell>())
            .count();
        assert_eq!(
            (groups, completions, visible_users),
            (
                vec![
                    vec!["older-call".to_string()],
                    vec!["newer-call".to_string()]
                ],
                expected_completions,
                1,
            ),
        );

        let repeated = app.project_older_history_cells(
            items,
            &turns,
            thread_id,
            &cwd,
            RawReasoningVisibility::Hidden,
        );
        assert_eq!(
            repeated
                .iter()
                .filter(|cell| cell.as_any().is::<FinalMessageSeparator>())
                .count(),
            0,
        );
    }
}

#[tokio::test]
async fn browsing_waits_for_a_prompt_outside_the_initial_history_window() -> Result<()> {
    let mut app = make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.set_owned_screen(/*owned*/ true)?;
    app.scrollback_has_older_history = true;
    app.transcript_cells = vec![
        user_cell(""),
        Arc::new(crate::history_cell::PlainHistoryCell::new(vec![
            "recent answer".into(),
        ])),
    ];
    app.handle_backtrack_esc_key(&mut tui);
    app.handle_backtrack_esc_key(&mut tui);
    assert!(app.backtrack.overlay_preview_active && app.browsing_needs_history());
    app.prepend_older_transcript_cells(vec![
        user_cell(""),
        Arc::new(crate::history_cell::PlainHistoryCell::new(vec![
            "earlier answer".into(),
        ])),
    ]);
    assert!(app.browsing_needs_history());
    let prompts = ["older prompt", "latest prompt"].into_iter().map(|text| {
        (
            "history".to_string(),
            ThreadItemPayload::UserMessage {
                id: text.to_string(),
                client_id: None,
                content: vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }],
            },
        )
    });
    let mut older_cells = vec![user_cell("")];
    older_cells.extend(thread_items_with_turns_to_transcript_cells(
        Some(ThreadId::new()),
        &app.config.cwd,
        prompts,
        RawReasoningVisibility::Hidden,
        Some(&app.config),
    ));
    app.prepend_older_transcript_cells(older_cells);
    app.apply_backtrack_selection_internal(app.backtrack.nth_user_message);
    assert_eq!(
        (
            app.backtrack.nth_user_message,
            crate::app_backtrack::nth_user_position(
                &app.transcript_cells,
                app.backtrack.nth_user_message
            )
        ),
        (1, Some(2))
    );
    assert!(!app.browsing_needs_history());
    app.apply_backtrack_selection_internal(/*nth_user_message*/ 0);
    app.cancel_transcript_browsing(&mut tui);
    assert!(!app.backtrack.overlay_preview_active);
    assert_eq!(
        app.transcript_cells
            .iter()
            .filter_map(|cell| cell.as_any().downcast_ref::<UserHistoryCell>())
            .filter(|cell| !cell.message.is_empty())
            .map(|cell| cell.message.as_str())
            .collect::<Vec<_>>(),
        vec!["older prompt", "latest prompt"]
    );
    tui.set_owned_screen(/*owned*/ false)?;
    Ok(())
}
