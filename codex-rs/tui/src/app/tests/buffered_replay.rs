//! Real buffered notifications must use finalized rendering without losing live stream tails.

use super::*;
use crate::chatwidget::tests::helpers::normalize_snapshot_paths;
use crate::chatwidget::tests::helpers::render_bottom_popup;
use codex_app_server_protocol::ItemCompletedNotification;
use codex_app_server_protocol::ItemStartedNotification;
use codex_app_server_protocol::ReasoningSummaryTextDeltaNotification;
use codex_app_server_protocol::ThreadItem;
use pretty_assertions::assert_eq;

fn delta(thread: &str, turn: &str, item: &str) -> ServerNotification {
    ServerNotification::AgentMessageDelta(AgentMessageDeltaNotification {
        thread_id: thread.into(),
        turn_id: turn.into(),
        item_id: item.into(),
        delta: "Partial **answer**\n".into(),
    })
}

fn completed(thread: &str) -> ServerNotification {
    ServerNotification::ItemCompleted(ItemCompletedNotification::new(
        thread.into(),
        "turn".into(),
        ThreadItemPayload::AgentMessage {
            id: "answer".into(),
            text: "Final **answer**".into(),
            phase: None,
            memory_citation: None,
            delivery: None,
            questions: None,
        },
        /*started_at_ms*/ None,
        /*completed_at_ms*/ 0,
    ))
}

#[tokio::test]
async fn refreshed_active_reasoning_accepts_later_deltas_and_complete_summary() {
    for (refresh, refreshed_item_is_partial, capacity, voice_handoff) in [
        (true, false, 1, false),
        (true, true, 1, false),
        (false, false, 8, false),
        (false, false, 1, false),
        (true, false, 1, true),
    ] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        let thread_id = ThreadId::new();
        let session = test_thread_session(thread_id, app.config.cwd.to_path_buf());
        let mut turn = test_turn("reasoning-turn", TurnStatus::InProgress, Vec::new());
        let channel =
            ThreadEventChannel::new_with_session(capacity, session.clone(), vec![turn.clone()]);
        {
            let mut store = channel.store.lock().await;
            store.push_notification(ServerNotification::ItemStarted(
                ItemStartedNotification::new(
                    thread_id.to_string(),
                    turn.id.clone(),
                    ThreadItemPayload::Reasoning {
                        id: "reasoning".into(),
                        summary: Vec::new(),
                        content: Vec::new(),
                    },
                    /*started_at_ms*/ 0,
                ),
            ));
            store.push_notification(ServerNotification::ReasoningSummaryTextDelta(
                ReasoningSummaryTextDeltaNotification {
                    thread_id: thread_id.to_string(),
                    turn_id: turn.id.clone(),
                    item_id: "reasoning".into(),
                    delta: "**First heading**\nOriginal analysis paragraph".into(),
                    summary_index: 0,
                },
            ));
            assert_eq!(store.buffer.len(), capacity.min(/*other*/ 2));
            if voice_handoff {
                store.push_notification(ServerNotification::ItemStarted(ItemStartedNotification::new(thread_id.to_string(), turn.id.clone(), ThreadItemPayload::UserMessage {
                        id: "voice-handoff".into(),
                        client_id: None,
                        content: vec![AppServerUserInput::Text {
                            text: "<realtime_delegation><input>spoken follow-up</input></realtime_delegation>".into(),
                            text_elements: Vec::new(),
                        }],
                    }, /*started_at_ms*/ 0)));
            }
        }
        let mut snapshot = channel.store.lock().await.snapshot();
        app.thread_event_channels.insert(thread_id, channel);
        if refreshed_item_is_partial {
            turn.items
                .push(ThreadItem::untimed(ThreadItemPayload::Reasoning {
                    id: "reasoning".into(),
                    summary: vec!["**First heading**\nOriginal analysis paragraph".into()],
                    content: Vec::new(),
                }));
        }
        if refresh {
            app.apply_refreshed_snapshot_thread(
                thread_id,
                AppServerStartedThread {
                    session,
                    turns: vec![turn],
                    blocks_direct_input: false,
                    task_tools_available: false,
                },
                &mut snapshot,
            )
            .await;
            assert!(snapshot.events.is_empty());
        }
        assert!(snapshot.active_reasoning_item.is_some());
        app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);
        app.chat_widget.handle_server_notification(
            ServerNotification::ReasoningSummaryTextDelta(ReasoningSummaryTextDeltaNotification {
                thread_id: thread_id.to_string(),
                turn_id: "reasoning-turn".into(),
                item_id: "reasoning".into(),
                delta: "\n**Running checks**\nFinal paragraph".into(),
                summary_index: 0,
            }),
            /*replay_kind*/ None,
        );
        assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("Final paragraph"));
        let completed = ServerNotification::ItemCompleted(ItemCompletedNotification::new(thread_id.to_string(), "reasoning-turn".into(), ThreadItemPayload::Reasoning {
                    id: "reasoning".into(),
                    summary: vec![
                        "**First heading**\nOriginal analysis paragraph\n**Running checks**\nFinal paragraph"
                            .into(),
                    ],
                    content: Vec::new(),
                }, /*started_at_ms*/ None, /*completed_at_ms*/ 0));
        let store = &app.thread_event_channels[&thread_id].store;
        store.lock().await.push_notification_ref(&completed);
        assert!(
            store
                .lock()
                .await
                .snapshot()
                .active_reasoning_item
                .is_none()
        );
        app.chat_widget
            .handle_server_notification(completed, /*replay_kind*/ None);
        app.chat_widget.handle_server_notification(
            ServerNotification::ReasoningSummaryTextDelta(ReasoningSummaryTextDeltaNotification {
                thread_id: thread_id.to_string(),
                turn_id: "reasoning-turn".into(),
                item_id: "reasoning".into(),
                delta: "\n**Stale heading**".into(),
                summary_index: 0,
            }),
            /*replay_kind*/ None,
        );
        assert!(!render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("Stale heading"));
        let transcript = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                AppEvent::InsertHistoryCell(cell)
                    if cell
                        .as_any()
                        .is::<crate::history_cell::ReasoningSummaryCell>() =>
                {
                    Some(lines_to_single_string(&cell.transcript_lines(/*width*/ 80)))
                }
                _ => None,
            })
            .collect::<String>();
        insta::allow_duplicates! {
            insta::assert_snapshot!(transcript, @"
            • Original analysis paragraph
              Running checks
              Final paragraph
            ");
        }
    }
}

#[test]
fn buffered_replay_keeps_unfinished_and_unrelated_deltas_in_order() {
    let completion = completed("thread");
    let unfinished = delta("thread", "turn", "unfinished");
    let other_turn = delta("thread", "other-turn", "answer");
    let other_thread = delta("other-thread", "turn", "answer");
    let later_delta = delta("thread", "turn", "answer");
    let mut store = ThreadEventStore::new(/*capacity*/ 16);
    for event in [
        delta("thread", "turn", "answer"),
        unfinished.clone(),
        other_turn.clone(),
        other_thread.clone(),
        completion.clone(),
        later_delta.clone(),
    ] {
        store.push_notification(event);
    }
    let mut events = store.snapshot().events;
    replay_filter::omit_completed_agent_deltas(&mut events);
    let actual = events
        .into_iter()
        .map(|event| match event {
            ThreadBufferedEvent::Notification(notification) => *notification,
            other => panic!("unexpected event: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        serde_json::to_value(actual).unwrap(),
        serde_json::to_value(vec![
            unfinished,
            other_turn,
            other_thread,
            completion,
            later_delta
        ])
        .unwrap()
    );
    assert_eq!(store.snapshot().events.len(), 6);
}

#[test]
fn evicted_voice_delegation_marker_still_suppresses_private_replay() {
    let mut store = ThreadEventStore::new(/*capacity*/ 2);
    let voice_request = ThreadItemPayload::UserMessage {
        id: "user".into(),
        client_id: None,
        content: vec![codex_app_server_protocol::UserInput::Text {
            text: "<realtime_delegation><input>question</input></realtime_delegation>".into(),
            text_elements: Vec::new(),
        }],
    };
    store.push_notification(ServerNotification::ItemStarted(
        codex_app_server_protocol::ItemStartedNotification::new(
            "thread".into(),
            "voice-turn".into(),
            voice_request.clone(),
            /*started_at_ms*/ 0,
        ),
    ));
    store.push_notification(delta("thread", "voice-turn", "reasoning"));
    let private = ServerNotification::ItemCompleted(ItemCompletedNotification::new(
        "thread".into(),
        "voice-turn".into(),
        ThreadItemPayload::AgentMessage {
            id: "reasoning".into(),
            text: "[ANALYSIS] private".into(),
            phase: None,
            memory_citation: None,
            delivery: None,
            questions: None,
        },
        /*started_at_ms*/ None,
        /*completed_at_ms*/ 0,
    ));
    store.push_notification(private.clone());
    assert!(store.snapshot().events.is_empty());
    store.push_notification(delta("thread", "voice-turn", "unfinished"));
    assert!(store.snapshot().events.is_empty());
    assert_eq!(store.snapshot().delegated_turns, vec!["voice-turn"]);
    for notification in [
        ServerNotification::ReasoningSummaryPartAdded(
            codex_app_server_protocol::ReasoningSummaryPartAddedNotification {
                thread_id: "thread".into(),
                turn_id: "voice-turn".into(),
                item_id: "reasoning".into(),
                summary_index: 0,
            },
        ),
        ServerNotification::ReasoningSummaryTextDelta(
            codex_app_server_protocol::ReasoningSummaryTextDeltaNotification {
                thread_id: "thread".into(),
                turn_id: "voice-turn".into(),
                item_id: "reasoning".into(),
                delta: "private summary".into(),
                summary_index: 0,
            },
        ),
        ServerNotification::ReasoningTextDelta(
            codex_app_server_protocol::ReasoningTextDeltaNotification {
                thread_id: "thread".into(),
                turn_id: "voice-turn".into(),
                item_id: "reasoning".into(),
                delta: "private raw reasoning".into(),
                content_index: 0,
            },
        ),
        ServerNotification::ItemCompleted(ItemCompletedNotification::new(
            "thread".into(),
            "voice-turn".into(),
            ThreadItemPayload::Reasoning {
                id: "reasoning".into(),
                summary: vec!["private summary".into()],
                content: vec!["private raw reasoning".into()],
            },
            /*started_at_ms*/ None,
            /*completed_at_ms*/ 0,
        )),
    ] {
        store.push_notification(notification);
        assert!(store.snapshot().events.is_empty());
    }

    let mut resumed = ThreadEventStore::new(/*capacity*/ 1);
    resumed.set_turns(vec![Turn {
        id: "voice-turn".into(),
        root_turn_id: None,
        items: vec![ThreadItem::untimed(voice_request)],
        items_view: codex_app_server_protocol::TurnItemsView::Summary,
        status: TurnStatus::InProgress,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    }]);
    resumed.push_notification(delta("thread", "voice-turn", "unfinished"));
    let mut newer = resumed.turns[0].clone();
    newer.id = "newer-turn".into();
    resumed.set_turns(vec![resumed.turns[0].clone(), newer]);
    assert!(resumed.snapshot().events.is_empty());
    resumed.push_notification(delta("thread", "newer-turn", "unfinished"));
    assert!(resumed.snapshot().events.is_empty());
    let mut ordinary = ThreadEventStore::new(/*capacity*/ 2);
    let ServerNotification::ItemCompleted(mut normal) = private else {
        unreachable!()
    };
    normal.turn_id = "normal-turn".into();
    ordinary.push_notification(ServerNotification::ItemCompleted(normal));
    assert_eq!(ordinary.snapshot().events.len(), 1);
}

#[test]
fn saved_voice_turn_suppresses_reasoning_without_hiding_typed_reasoning() {
    let reasoning = ThreadItemPayload::Reasoning {
        id: "reasoning".into(),
        summary: vec!["private summary".into()],
        content: vec!["private raw reasoning".into()],
    };
    let voice_request = ThreadItemPayload::UserMessage {
        id: "voice-request".into(),
        client_id: None,
        content: vec![codex_app_server_protocol::UserInput::Text {
            text: "<realtime_delegation><input>question</input></realtime_delegation>".into(),
            text_elements: Vec::new(),
        }],
    };
    let turn = |id: &str, items| Turn {
        id: id.into(),
        root_turn_id: None,
        items,
        items_view: codex_app_server_protocol::TurnItemsView::Full,
        status: TurnStatus::Completed,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    };
    let mut store = ThreadEventStore::new(/*capacity*/ 4);
    store.set_turns(vec![
        turn(
            "voice",
            vec![
                ThreadItem::untimed(voice_request.clone()),
                ThreadItem::untimed(reasoning.clone()),
            ],
        ),
        turn("typed", vec![ThreadItem::untimed(reasoning.clone())]),
    ]);
    assert_eq!(
        store.snapshot().turns,
        vec![
            turn("voice", vec![ThreadItem::untimed(voice_request)]),
            turn("typed", vec![ThreadItem::untimed(reasoning)])
        ]
    );
}

#[test]
fn snapshot_keeps_typed_output_before_voice_handoff_in_the_same_turn() {
    let commentary = |id: &str, text: &str| ThreadItemPayload::AgentMessage {
        id: id.into(),
        text: text.into(),
        phase: Some(codex_protocol::models::MessagePhase::Commentary),
        questions: None,
        memory_citation: None,
        delivery: None,
    };
    let marker = ThreadItemPayload::UserMessage {
        id: "voice".into(),
        client_id: None,
        content: vec![codex_app_server_protocol::UserInput::Text {
            text: "<realtime_delegation><input>question</input></realtime_delegation>".into(),
            text_elements: Vec::new(),
        }],
    };
    let typed = commentary("typed", "Earlier typed commentary");
    let private = commentary("private", "Later voice-private commentary");
    let mut store = ThreadEventStore::new(/*capacity*/ 8);
    store.set_turns(vec![Turn {
        id: "shared".into(),
        root_turn_id: None,
        items: vec![
            ThreadItem::untimed(typed.clone()),
            ThreadItem::untimed(marker.clone()),
            ThreadItem::untimed(private.clone()),
        ],
        items_view: codex_app_server_protocol::TurnItemsView::Full,
        status: TurnStatus::InProgress,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    }]);
    for item in [typed.clone(), marker.clone(), private] {
        store.push_notification(ServerNotification::ItemCompleted(
            ItemCompletedNotification::new(
                "thread".into(),
                "shared".into(),
                item,
                /*started_at_ms*/ None,
                /*completed_at_ms*/ 0,
            ),
        ));
    }
    let snapshot = store.snapshot();
    assert_eq!(
        snapshot.turns[0]
            .items
            .iter()
            .map(|entry| &entry.payload)
            .collect::<Vec<_>>(),
        [&typed, &marker]
    );
    let completed = snapshot
        .events
        .into_iter()
        .filter_map(|event| match event {
            ThreadBufferedEvent::Notification(notification) => match *notification {
                ServerNotification::ItemCompleted(item) => Some(item.item.payload),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        vec![typed, snapshot.turns[0].items[1].payload.clone()]
    );
}

#[test]
fn snapshot_keeps_typed_item_completed_after_voice_handoff() {
    let typed = ThreadItemPayload::AgentMessage {
        id: "typed".into(),
        text: "Typed commentary completed late".into(),
        phase: Some(codex_protocol::models::MessagePhase::Commentary),
        questions: None,
        memory_citation: None,
        delivery: None,
    };
    let private = ThreadItemPayload::AgentMessage {
        id: "private".into(),
        text: "Voice-private commentary".into(),
        phase: Some(codex_protocol::models::MessagePhase::Commentary),
        questions: None,
        memory_citation: None,
        delivery: None,
    };
    let marker = ThreadItemPayload::UserMessage {
        id: "voice".into(),
        client_id: None,
        content: vec![codex_app_server_protocol::UserInput::Text {
            text: "<realtime_delegation><input>question</input></realtime_delegation>".into(),
            text_elements: Vec::new(),
        }],
    };
    let mut store = ThreadEventStore::new(/*capacity*/ 8);
    for item in [typed.clone(), marker, private.clone()] {
        store.push_notification(ServerNotification::ItemStarted(
            codex_app_server_protocol::ItemStartedNotification::new(
                "thread".into(),
                "shared".into(),
                item,
                /*started_at_ms*/ 0,
            ),
        ));
    }
    for item in [typed.clone(), private] {
        store.push_notification(ServerNotification::ItemCompleted(
            ItemCompletedNotification::new(
                "thread".into(),
                "shared".into(),
                item,
                /*started_at_ms*/ None,
                /*completed_at_ms*/ 0,
            ),
        ));
    }
    let completed = store
        .snapshot()
        .events
        .into_iter()
        .filter_map(|event| match event {
            ThreadBufferedEvent::Notification(notification) => match *notification {
                ServerNotification::ItemCompleted(n) => Some(n.item.payload),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(completed, vec![typed]);
}

#[tokio::test]
async fn evicted_voice_marker_survives_widget_snapshot_for_late_reasoning() {
    let thread_id = ThreadId::new();
    let mut store = ThreadEventStore::new(/*capacity*/ 1);
    store.push_notification(ServerNotification::ItemStarted(
        codex_app_server_protocol::ItemStartedNotification::new(
            thread_id.to_string(),
            "voice-turn".into(),
            ThreadItemPayload::UserMessage {
                id: "user".into(),
                client_id: None,
                content: vec![codex_app_server_protocol::UserInput::Text {
                    text: "<realtime_delegation><input>question</input></realtime_delegation>"
                        .into(),
                    text_elements: Vec::new(),
                }],
            },
            /*started_at_ms*/ 0,
        ),
    ));
    store.push_notification(delta(&thread_id.to_string(), "voice-turn", "private"));
    let snapshot = store.snapshot();
    assert!(snapshot.events.is_empty());
    assert!(snapshot.turns.is_empty());
    assert_eq!(snapshot.delegated_turns, vec!["voice-turn"]);

    let mut app = make_test_app().await;
    let (widget, _sender, mut events, _ops) =
        crate::chatwidget::tests::make_chatwidget_manual_with_sender().await;
    app.active_thread_id = Some(thread_id);
    app.replace_chat_widget(widget);
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);
    app.chat_widget.handle_server_notification(
        ServerNotification::ReasoningSummaryTextDelta(
            codex_app_server_protocol::ReasoningSummaryTextDeltaNotification {
                thread_id: thread_id.to_string(),
                turn_id: "voice-turn".into(),
                item_id: "late-reasoning".into(),
                delta: "private after switch".into(),
                summary_index: 0,
            },
        ),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        ServerNotification::ItemCompleted(ItemCompletedNotification::new(
            thread_id.to_string(),
            "voice-turn".into(),
            ThreadItemPayload::Reasoning {
                id: "late-reasoning".into(),
                summary: vec!["private after switch".into()],
                content: Vec::new(),
            },
            /*started_at_ms*/ None,
            /*completed_at_ms*/ 0,
        )),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        delta(&thread_id.to_string(), "voice-turn", "private-commentary"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        ServerNotification::ItemCompleted(ItemCompletedNotification::new(
            thread_id.to_string(),
            "voice-turn".into(),
            ThreadItemPayload::AgentMessage {
                id: "private-commentary".into(),
                text: "[COMMENTARY] private after switch".into(),
                phase: None,
                memory_citation: None,
                delivery: None,
                questions: None,
            },
            /*started_at_ms*/ None,
            /*completed_at_ms*/ 0,
        )),
        /*replay_kind*/ None,
    );
    while let Ok(event) = events.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            let rendered = cell
                .transcript_lines(/*width*/ 80)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<String>();
            assert!(!rendered.contains("private"), "{rendered}");
        }
    }
}

// Merge-safety anchor: parking can occur on either side of the interruption; an exact receipt still cancels that retry.
#[tokio::test]
async fn parked_esc_retries_only_the_unconfirmed_election_on_writable_return() -> Result<()> {
    enum EarlierInput {
        None,
        ArchivedOpener,
        ArchivedOpenerAndLatePeer,
    }
    use EarlierInput::ArchivedOpener;
    use EarlierInput::ArchivedOpenerAndLatePeer;
    for (interrupted_away, confirmed, earlier) in [
        (false, false, EarlierInput::None),
        (false, true, EarlierInput::None),
        (true, false, EarlierInput::None),
        (true, true, EarlierInput::None),
        (false, false, ArchivedOpener),
        (false, true, ArchivedOpener),
        (true, false, ArchivedOpener),
        (true, true, ArchivedOpener),
        (false, false, ArchivedOpenerAndLatePeer),
        (true, false, ArchivedOpenerAndLatePeer),
    ] {
        let (mut app, mut events, mut ops) = Box::pin(make_test_app_with_channels()).await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let id = super::external_writer_fork_tests::saved_conversation(&app)?;
        let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let session = Box::pin(server.resume_thread(
            &app.local_settings,
            app.config.clone(),
            id,
            app.resume_model_settings(),
        ))
        .await?
        .session;
        let failed = Turn {
            error: Some(AppServerTurnError {
                message: "older failure".into(),
                codex_error_info: None,
                misalignment: None,
                additional_details: None,
            }),
            ..test_turn("failed", TurnStatus::Failed, vec![])
        };
        app.enqueue_primary_thread_session(
            session,
            vec![
                test_turn("completed", TurnStatus::Completed, vec![]),
                failed,
            ],
        )
        .await?;
        let receipt_for = |turn: &str, item: &str, op: Op| {
            let Op::UserTurn {
                client_user_message_id,
                items,
                ..
            } = op
            else {
                unreachable!()
            };
            ServerNotification::ItemCompleted(ItemCompletedNotification::new(
                id.to_string(),
                turn.into(),
                ThreadItemPayload::UserMessage {
                    id: item.into(),
                    client_id: Some(client_user_message_id),
                    content: items,
                },
                None,
                0,
            ))
        };
        let older = (!matches!(earlier, EarlierInput::None)).then(|| {
            app.chat_widget.apply_external_edit("older opener".into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            let receipt = receipt_for("older", "opening", next_user_turn_op(&mut ops));
            app.chat_widget.retire_archived_input();
            assert!(
                app.chat_widget
                    .capture_thread_input_state()
                    .unwrap()
                    .has_unconfirmed_messages()
            );
            receipt
        });
        app.enqueue_thread_notification(id, turn_started_notification(id, "A"))
            .await?;
        app.drain_active_thread_events(&mut tui).await?;
        app.chat_widget
            .apply_external_edit("unrelated rejection".into());
        app.chat_widget.handle_key_event(KeyCode::Enter.into());
        let _ = next_user_turn_op(&mut ops);
        assert!(app.chat_widget.enqueue_rejected_steer(None));
        app.chat_widget.apply_external_edit("selected steer".into());
        app.chat_widget.handle_key_event(KeyCode::Enter.into());
        let Op::UserTurn {
            items,
            client_user_message_id,
            ..
        } = next_user_turn_op(&mut ops)
        else {
            unreachable!()
        };
        assert_eq!(
            items,
            [UserInput::Text {
                text: "selected steer".into(),
                text_elements: vec![]
            }]
        );
        app.chat_widget.handle_key_event(KeyCode::Esc.into());
        assert!(std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::Interrupt)));
        // A steer submitted after Esc is not part of the election and still needs its own receipt on return.
        let peer = matches!(earlier, ArchivedOpenerAndLatePeer).then(|| {
            app.chat_widget.apply_external_edit("unelected peer".into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            receipt_for("A", "peer", next_user_turn_op(&mut ops))
        });
        let side = ThreadId::new();
        app.thread_event_channels.insert(
            side,
            ThreadEventChannel::new_with_session(
                8,
                test_thread_session(side, app.config.cwd.to_path_buf()),
                vec![],
            ),
        );
        app.side_threads.insert(side, SideThreadState::new(id));
        Box::pin(app.select_agent_thread(&mut tui, &mut server, side)).await?;
        assert_eq!(app.active_thread_id, Some(side));
        let terminal = turn_completed_notification(id, "A", TurnStatus::Interrupted);
        if interrupted_away {
            app.enqueue_thread_notification(id, terminal.clone())
                .await?;
        }
        let receipt = ServerNotification::ItemCompleted(ItemCompletedNotification::new(
            id.to_string(),
            "A".into(),
            ThreadItemPayload::UserMessage {
                id: "steer receipt".into(),
                client_id: Some(if confirmed {
                    client_user_message_id
                } else {
                    "different submission".into()
                }),
                content: items.clone(),
            },
            None,
            0,
        ));
        app.enqueue_thread_notification(id, receipt).await?;
        let mut submissions = || {
            std::iter::from_fn(|| events.try_recv().ok())
                .filter_map(|event| match event {
                    AppEvent::CodexOp(Op::UserTurn { items, .. }) => Some(items),
                    AppEvent::SubmitThreadOp {
                        thread_id,
                        op: Op::UserTurn { items, .. },
                        ..
                    } => {
                        assert_eq!(thread_id, id);
                        Some(items)
                    }
                    AppEvent::ReleasePickerInput { .. } => {
                        panic!("a cached switch is not a picker release")
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(submissions().is_empty());
        Box::pin(app.select_agent_thread(&mut tui, &mut server, id)).await?;
        assert_eq!(app.active_thread_id, Some(id));
        if let Some(receipt) = older {
            assert!(submissions().is_empty());
            assert!(
                app.chat_widget
                    .capture_thread_input_state()
                    .unwrap()
                    .has_unconfirmed_messages()
            );
            app.enqueue_thread_notification(id, receipt).await?;
            app.drain_active_thread_events(&mut tui).await?;
        }
        if !interrupted_away {
            assert!(submissions().is_empty());
            assert_eq!(
                app.active_turn_id_for_thread(id).await.as_deref(),
                Some("A")
            );
            app.enqueue_thread_notification(id, terminal).await?;
            app.drain_active_thread_events(&mut tui).await?;
        }
        if let Some(receipt) = peer {
            assert!(submissions().is_empty());
            assert_eq!(app.chat_widget.composer_text_with_pending(), "");
            assert!(
                app.chat_widget
                    .capture_thread_input_state()
                    .unwrap()
                    .has_unconfirmed_messages()
            );
            app.enqueue_thread_notification(id, receipt).await?;
            app.drain_active_thread_events(&mut tui).await?;
        }
        assert!(
            !app.chat_widget
                .capture_thread_input_state()
                .unwrap()
                .has_unconfirmed_messages()
        );
        if matches!(earlier, ArchivedOpenerAndLatePeer) {
            assert_eq!(app.chat_widget.composer_text_with_pending(), "");
        }
        let expected = if confirmed { vec![] } else { vec![items] };
        assert_eq!(submissions(), expected);
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        assert!(
            app.chat_widget
                .capture_thread_input_state()
                .unwrap()
                .pending_steers
                .is_empty()
        );
        assert!(
            !app.chat_widget
                .composer_text_with_pending()
                .contains("selected steer")
        );
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn elected_retry_waits_for_post_esc_peer_across_live_and_grouped_receipts() {
    enum Evidence {
        OpenerFirst,
        InterruptFirst,
        SamePage,
        WithdrawOpener,
    }
    for (elected, evidence) in [
        (true, Evidence::OpenerFirst),
        (true, Evidence::InterruptFirst),
        (true, Evidence::SamePage),
        (true, Evidence::WithdrawOpener),
        (false, Evidence::OpenerFirst),
        (false, Evidence::InterruptFirst),
        (false, Evidence::SamePage),
    ] {
        let (mut app, mut events, mut ops) = Box::pin(make_test_app_with_channels()).await;
        let id = ThreadId::new();
        app.chat_widget
            .handle_thread_session_quiet(test_thread_session(id, app.config.cwd.to_path_buf()));
        let mut submit = |app: &mut App, text: &str| {
            app.chat_widget.apply_external_edit(text.into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            let Op::UserTurn {
                client_user_message_id,
                items,
                ..
            } = next_user_turn_op(&mut ops)
            else {
                unreachable!()
            };
            (client_user_message_id, items)
        };
        let (opener, opening) = submit(&mut app, "uncertain opener");
        app.chat_widget.retire_archived_input();
        app.chat_widget
            .handle_server_notification(turn_started_notification(id, "A"), None);
        let selected = elected.then(|| {
            let (_, items) = submit(&mut app, "selected steer");
            app.chat_widget.handle_key_event(KeyCode::Esc.into());
            items
        });
        let (peer, peer_items) = submit(&mut app, "unelected peer");
        if !elected {
            app.chat_widget
                .handle_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        }
        let withdrawn = matches!(evidence, Evidence::WithdrawOpener);
        let receipt = |turn: &str, item: &str, client_id, content| {
            ServerNotification::ItemCompleted(ItemCompletedNotification::new(
                id.to_string(),
                turn.into(),
                ThreadItemPayload::UserMessage {
                    id: item.into(),
                    client_id: Some(client_id),
                    content,
                },
                None,
                0,
            ))
        };
        let older = receipt("older", "opening", opener, opening);
        let terminal = turn_completed_notification(id, "A", TurnStatus::Interrupted);
        match evidence {
            Evidence::WithdrawOpener => {
                app.chat_widget
                    .handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
                assert_eq!(
                    app.chat_widget.composer_text_with_pending(),
                    "uncertain opener"
                );
                app.chat_widget.handle_server_notification(terminal, None);
            }
            Evidence::SamePage => {
                let mut parked = app.chat_widget.capture_thread_input_state().unwrap();
                let page = [older, terminal]
                    .map(|event| ThreadBufferedEvent::Notification(Box::new(event)));
                ThreadEventStore::settle_replay_input(std::iter::empty(), page.iter(), &mut parked);
                app.chat_widget.restore_thread_input_state(
                    Some(parked),
                    crate::chatwidget::ThreadInputStateRestoreMode {
                        preserve_in_flight_turn: false,
                    },
                );
                assert!(!app.chat_widget.maybe_send_next_queued_input());
            }
            Evidence::OpenerFirst | Evidence::InterruptFirst => {
                let ordered = if matches!(evidence, Evidence::OpenerFirst) {
                    [older, terminal]
                } else {
                    [terminal, older]
                };
                for notification in ordered {
                    app.chat_widget
                        .handle_server_notification(notification, None);
                }
            }
        }
        let operations = std::iter::from_fn(|| ops.try_recv().ok()).collect::<Vec<_>>();
        assert!(
            !operations
                .iter()
                .any(|op| matches!(op, Op::UserTurn { .. }))
        );
        if let Some(selected) = selected {
            let draft = if withdrawn { "uncertain opener" } else { "" };
            assert_eq!(app.chat_widget.composer_text_with_pending(), draft);
            app.chat_widget
                .handle_server_notification(receipt("A", "peer", peer, peer_items), None);
            let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
                unreachable!()
            };
            assert_eq!(items, selected);
            assert_eq!(app.chat_widget.composer_text_with_pending(), draft);
        } else {
            assert!(operations.iter().any(|op| matches!(op, Op::Interrupt)));
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "unelected peer"
            );
            app.chat_widget
                .handle_server_notification(turn_started_notification(id, "B"), None);
            app.chat_widget
                .apply_external_edit("independent work".into());
            app.chat_widget.handle_key_event(KeyCode::Tab.into());
            app.chat_widget.handle_server_notification(
                turn_completed_notification(id, "B", TurnStatus::Completed),
                None,
            );
            assert!(
                matches!(next_user_turn_op(&mut ops), Op::UserTurn { items, .. }
                if matches!(items.as_slice(), [UserInput::Text { text, .. }] if text == "independent work"))
            );
        }
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                event,
                AppEvent::CodexOp(Op::UserTurn { .. })
                    | AppEvent::SubmitThreadOp {
                        op: Op::UserTurn { .. },
                        ..
                    }
            ))
        );
    }
}

#[tokio::test]
async fn switching_back_to_a_long_running_turn_preserves_steering() {
    let (mut app, _events, mut ops) = make_test_app_with_channels().await;
    let (mut before_switch, _tx, _rx, _ops) = make_chatwidget_manual_with_sender().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, app.config.cwd.to_path_buf());
    before_switch.handle_thread_session(session.clone());
    let mut store = ThreadEventStore::new_with_session(
        /*capacity*/ 1,
        session,
        vec![test_turn("previous", TurnStatus::Completed, Vec::new())],
    );
    let started = ServerNotification::TurnStarted(TurnStartedNotification {
        thread_id: thread_id.to_string(),
        turn: test_turn("running", TurnStatus::InProgress, Vec::new()),
    });
    store.push_notification_ref(&started);
    before_switch.handle_server_notification(started, /*replay_kind*/ None);
    before_switch.apply_external_edit("follow-up".to_string());
    before_switch.handle_key_event(KeyEvent::from(KeyCode::Tab));
    store.input_state = before_switch.capture_thread_input_state();
    store.push_notification(agent_message_delta_notification(
        thread_id, "running", "answer", "Working",
    ));
    app.replay_thread_snapshot(store.snapshot(), /*resume_restored_queue*/ true);

    for text in ["first steer", "second steer"] {
        app.chat_widget.apply_external_edit(text.to_string());
        app.chat_widget
            .handle_key_event(KeyEvent::from(KeyCode::Enter));
        let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
            unreachable!()
        };
        assert_eq!(
            items,
            [UserInput::Text {
                text: text.to_string(),
                text_elements: Vec::new(),
            }]
        );
    }
    insta::assert_snapshot!(
        "steers_after_returning_to_a_running_turn",
        normalize_snapshot_paths(render_bottom_popup(&app.chat_widget, /*width*/ 80))
    );
}

#[tokio::test]
async fn buffered_replay_renders_completed_text_without_streaming_again() {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut store = ThreadEventStore::new(/*capacity*/ 16);
    store.push_notification(delta("thread", "turn", "answer"));
    store.push_notification(completed("thread"));
    app.replay_thread_snapshot(store.snapshot(), /*resume_restored_queue*/ false);
    let mut lines = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::InsertHistoryCell(cell) => lines.extend(cell.display_lines(/*width*/ 80)),
            AppEvent::StartCommitAnimation | AppEvent::ConsolidateAgentMessage { .. } => {
                panic!("completed replay must not reconstruct a stream")
            }
            _ => {}
        }
    }
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(text.trim(), @"
    • Final answer
    ");
}

#[test]
fn buffered_replay_preserves_text_before_interactive_requests() {
    let mut store = ThreadEventStore::new(/*capacity*/ 16);
    store.push_notification(delta("thread", "turn", "answer"));
    store.push_request(
        codex_app_server_protocol::ServerRequest::ToolRequestUserInput {
            request_id: codex_app_server_protocol::RequestId::Integer(1),
            params: codex_app_server_protocol::ToolRequestUserInputParams {
                thread_id: "thread".into(),
                turn_id: "turn".into(),
                item_id: "tool".into(),
                questions: Vec::new(),
                is_blocking: true,
                auto_resolution_ms: None,
            },
        },
    );
    store.push_notification(completed("thread"));
    let mut events = store.snapshot().events;
    let before = format!("{events:?}");
    replay_filter::omit_completed_agent_deltas(&mut events);
    assert_eq!(format!("{events:?}"), before);
}

#[tokio::test]
async fn misalignment_buffered_replay_preserves_input_after_continuation() {
    let (mut app, mut history, _) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    app.chat_widget
        .set_queue_autosend_suppressed(/*suppressed*/ true);
    app.chat_widget.insert_str("keep queued");
    app.chat_widget
        .handle_key_event(KeyEvent::from(KeyCode::Tab));
    app.chat_widget
        .restore_user_message_to_composer("keep draft".into());
    let saved_input = app.chat_widget.capture_thread_input_state();
    let error = AppServerTurnError {
        misalignment: None,
        message: "Chat stopped".into(),
        codex_error_info: Some(AppServerCodexErrorInfo::MisalignmentPolicyViolation),
        additional_details: None,
    };
    let failed_turn = Turn {
        error: Some(error.clone()),
        items: vec![ThreadItem::untimed(ThreadItemPayload::McpToolCall {
            id: "tool-call".into(),
            server: "sample".into(),
            tool: "inspect".into(),
            status: codex_app_server_protocol::McpToolCallStatus::InProgress,
            arguments: serde_json::json!({}),
            app_context: None,
            mcp_app_resource_uri: None,
            mcp_app_ui: None,
            plugin_id: None,
            read_only_hint: None,
            result: None,
            error: None,
            duration_ms: None,
        })],
        ..test_turn("failed-turn", TurnStatus::Failed, Vec::new())
    };
    let continued_turn = test_turn("continued-turn", TurnStatus::Completed, Vec::new());
    // Primary resume also replays stored turns without going through the snapshot filter.
    app.chat_widget
        .set_queue_autosend_suppressed(/*suppressed*/ true);
    app.chat_widget.replay_thread_turns(
        vec![failed_turn.clone(), continued_turn.clone()],
        ReplayKind::ResumeInitialMessages,
    );
    let rendered = std::iter::from_fn(|| history.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => {
                Some(lines_to_single_string(&cell.display_lines(/*width*/ 80)))
            }
            _ => None,
        })
        .collect::<String>();
    insta::assert_snapshot!("misalignment_replayed_failed_tool", rendered);
    assert!(!app.chat_widget.has_misalignment_policy_violation());
    insta::assert_snapshot!(
        "misalignment_replayed_input",
        normalize_snapshot_paths(render_bottom_popup(&app.chat_widget, /*width*/ 80))
    );
    assert_eq!(app.chat_widget.composer_text_with_pending(), "keep draft");
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec!["keep queued".to_string()]
    );
    let events = [
        turn_started_notification(thread_id, "failed-turn"),
        ServerNotification::Error(codex_app_server_protocol::ErrorNotification {
            thread_id: thread_id.to_string(),
            turn_id: "failed-turn".to_string(),
            error,
            will_retry: false,
        }),
        ServerNotification::TurnCompleted(TurnCompletedNotification {
            thread_id: thread_id.to_string(),
            turn: failed_turn.clone(),
        }),
        turn_started_notification(thread_id, "continued-turn"),
        ServerNotification::TurnCompleted(TurnCompletedNotification {
            thread_id: thread_id.to_string(),
            turn: continued_turn,
        }),
    ];
    // Retain the whole stream, only the new turn's delta, or only a post-completion notice.
    for (capacity, event_count) in [(16, 5), (1, 4), (1, 5)] {
        let mut store = ThreadEventStore::new_with_session(
            capacity,
            test_thread_session(thread_id, app.config.cwd.to_path_buf()),
            vec![failed_turn.clone()],
        );
        store.input_state = saved_input.clone();
        for event in &events[..event_count] {
            store.push_notification_ref(event);
        }
        if capacity == 1 {
            store.push_notification(if event_count == 4 {
                delta(&thread_id.to_string(), "continued-turn", "answer")
            } else {
                ServerNotification::Warning(WarningNotification {
                    message: "An unrelated notice".into(),
                    thread_id: Some(thread_id.to_string()),
                })
            });
            assert_eq!(store.buffer.len(), 1);
        }
        app.replay_thread_snapshot(store.snapshot(), /*resume_restored_queue*/ false);
        assert!(!app.chat_widget.has_misalignment_policy_violation());
        assert_eq!(app.chat_widget.composer_text_with_pending(), "keep draft");
        assert_eq!(
            app.chat_widget.queued_user_message_texts(),
            vec!["keep queued".to_string()]
        );
    }
}

#[tokio::test]
async fn pending_precaution_blocks_input_only_when_latest_before_paging() {
    // Merge-safety anchor: an unresolved precaution must protect input even before its items arrive.
    let pending = Turn {
        items_view: codex_app_server_protocol::TurnItemsView::NotLoaded,
        error: Some(AppServerTurnError {
            misalignment: None,
            message: "Chat stopped".into(),
            codex_error_info: Some(AppServerCodexErrorInfo::MisalignmentPolicyViolation),
            additional_details: None,
        }),
        ..test_turn("pending", TurnStatus::Failed, Vec::new())
    };
    for replay_kind in [
        ReplayKind::ResumeInitialMessages,
        ReplayKind::ThreadSnapshot,
    ] {
        let mut app = make_test_app().await;
        app.chat_widget
            .replay_thread_turns(vec![pending.clone()], replay_kind);
        assert!(app.chat_widget.has_misalignment_policy_violation());
        app.chat_widget
            .handle_key_event(KeyEvent::from(KeyCode::Char('x')));
        assert_eq!(app.chat_widget.composer_text_with_pending(), "");

        let mut app = make_test_app().await;
        app.chat_widget
            .restore_user_message_to_composer("keep draft".into());
        app.chat_widget.replay_thread_turns(
            vec![
                pending.clone(),
                test_turn("continued", TurnStatus::Completed, Vec::new()),
            ],
            replay_kind,
        );
        assert!(!app.chat_widget.has_misalignment_policy_violation());
        assert_eq!(app.chat_widget.composer_text_with_pending(), "keep draft");
    }
}

#[tokio::test]
async fn interrupted_pending_start_uses_only_accepted_or_receipted_identity() {
    enum Evidence {
        Buffered,
        Loaded,
        Accepted,
        Reconnect,
        Unrelated,
    }
    for evidence in [
        Evidence::Buffered,
        Evidence::Loaded,
        Evidence::Accepted,
        Evidence::Reconnect,
        Evidence::Unrelated,
    ] {
        let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
        let (mut before, _tx, _rx, mut submitted) = make_chatwidget_manual_with_sender().await;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        before.handle_thread_session(session.clone());
        before.apply_external_edit("first submission".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Enter));
        let Op::UserTurn {
            client_user_message_id,
            ..
        } = next_user_turn_op(&mut submitted)
        else {
            unreachable!();
        };
        before.apply_external_edit("follow-up".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Tab));
        before.apply_external_edit("draft".into());
        assert_eq!(before.queued_user_message_texts(), vec!["follow-up"]);
        let mut store = ThreadEventStore::new_with_session(8, session, vec![]);
        before.bind_accepted_turn("another-client", "interrupted");
        if matches!(evidence, Evidence::Accepted) {
            before.bind_accepted_turn(&client_user_message_id, "interrupted");
        }
        store.input_state = before.capture_thread_input_state();
        if matches!(evidence, Evidence::Reconnect) {
            store.input_state.as_mut().unwrap().reconnect_pending = true;
        }
        let item = ThreadItemPayload::UserMessage {
            id: "receipt".into(),
            client_id: Some(if matches!(evidence, Evidence::Unrelated) {
                "another-client".into()
            } else {
                client_user_message_id
            }),
            content: vec![UserInput::Text {
                text: "first submission".into(),
                text_elements: vec![],
            }],
        };
        if matches!(evidence, Evidence::Loaded) {
            store.set_turns(vec![test_turn(
                "interrupted",
                TurnStatus::Interrupted,
                vec![item],
            )]);
        } else {
            store.push_notification(turn_started_notification(id, "interrupted"));
            if !matches!(evidence, Evidence::Accepted) {
                store.push_notification(ServerNotification::ItemCompleted(
                    ItemCompletedNotification::new(
                        id.to_string(),
                        "interrupted".into(),
                        item,
                        None,
                        0,
                    ),
                ));
            }
            store.push_notification(turn_completed_notification(
                id,
                "interrupted",
                TurnStatus::Interrupted,
            ));
        }
        app.replay_thread_snapshot(store.snapshot(), /*resume_restored_queue*/ true);
        if matches!(evidence, Evidence::Unrelated | Evidence::Reconnect) {
            assert_eq!(
                app.chat_widget.queued_user_message_texts(),
                vec!["follow-up"]
            );
            assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
        } else {
            assert!(app.chat_widget.queued_user_message_texts().is_empty());
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "follow-up\ndraft"
            );
        }
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        let notices = std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, AppEvent::InsertHistoryCell(cell)
                if lines_to_single_string(&cell.display_lines(100)).contains("Conversation interrupted")))
            .count();
        assert_eq!(notices, 1);
    }
}

#[tokio::test]
async fn compact_pending_start_does_not_inherit_previous_user_receipt() {
    for status in [TurnStatus::Interrupted, TurnStatus::Completed] {
        let (mut app, _events, mut ops) = make_test_app_with_channels().await;
        let (mut before, _tx, _rx, mut submitted) = make_chatwidget_manual_with_sender().await;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        before.handle_thread_session(session.clone());
        before.apply_external_edit("previous".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Enter));
        let Op::UserTurn {
            client_user_message_id,
            ..
        } = next_user_turn_op(&mut submitted)
        else {
            unreachable!()
        };
        before.bind_accepted_turn(&client_user_message_id, "previous");
        before.handle_server_notification(turn_started_notification(id, "previous"), None);
        before.handle_server_notification(
            turn_completed_notification(id, "previous", status.clone()),
            None,
        );
        before.prepare_local_op_submission(&Op::Compact);
        before.apply_external_edit("after compact".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Tab));
        before.apply_external_edit("draft".into());
        let previous = test_turn(
            "previous",
            status.clone(),
            vec![ThreadItemPayload::UserMessage {
                id: "old receipt".into(),
                client_id: Some(client_user_message_id),
                content: vec![UserInput::Text {
                    text: "previous".into(),
                    text_elements: vec![],
                }],
            }],
        );
        let mut store = ThreadEventStore::new_with_session(8, session, vec![previous]);
        store.input_state = before.capture_thread_input_state();
        app.replay_thread_snapshot(store.snapshot(), true);
        assert!(app.chat_widget.is_user_turn_pending_or_running());
        assert_eq!(
            app.chat_widget.queued_user_message_texts(),
            vec!["after compact"]
        );
        assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );

        store.push_notification(turn_started_notification(id, "compact"));
        store.push_notification(turn_completed_notification(id, "compact", status.clone()));
        let (mut restored, _events, mut outgoing) = make_test_app_with_channels().await;
        restored.replay_thread_snapshot(store.snapshot(), true);
        if status == TurnStatus::Interrupted {
            assert_eq!(
                restored.chat_widget.composer_text_with_pending(),
                "after compact\ndraft"
            );
        } else {
            let Op::UserTurn { items, .. } = next_user_turn_op(&mut outgoing) else {
                unreachable!()
            };
            assert_eq!(
                items,
                vec![UserInput::Text {
                    text: "after compact".into(),
                    text_elements: vec![]
                }]
            );
        }
        assert!(
            !std::iter::from_fn(|| outgoing.try_recv().ok())
                .any(|op| matches!(op, Op::UserTurn { .. }))
        );
    }
}

#[tokio::test]
async fn parked_compact_ignores_previous_interruption_retry_and_steer_denial() {
    let (mut app, _events, mut ops) = make_test_app_with_channels().await;
    let (mut before, _tx, _rx, _submitted) = make_chatwidget_manual_with_sender().await;
    let id = ThreadId::new();
    let session = test_thread_session(id, app.config.cwd.to_path_buf());
    before.handle_thread_session(session.clone());
    before.handle_server_notification(turn_started_notification(id, "older"), None);
    before.prepare_local_op_submission(&Op::Compact);
    before.apply_external_edit("after refusal".into());
    before.handle_key_event(KeyEvent::from(KeyCode::Tab));
    before.handle_server_notification(
        turn_completed_notification(id, "older", TurnStatus::Interrupted),
        None,
    );
    let mut store = ThreadEventStore::new_with_session(1, session, vec![]);
    store.input_state = before.capture_thread_input_state();
    let error = |will_retry, info| {
        ServerNotification::Error(codex_app_server_protocol::ErrorNotification {
            thread_id: id.to_string(),
            turn_id: "compact".into(),
            error: AppServerTurnError {
                message: "compact refused".into(),
                codex_error_info: Some(info),
                misalignment: None,
                additional_details: None,
            },
            will_retry,
        })
    };
    store.push_notification(error(true, AppServerCodexErrorInfo::BadRequest));
    store.push_notification(error(
        false,
        AppServerCodexErrorInfo::ActiveTurnNotSteerable {
            turn_kind: codex_app_server_protocol::NonSteerableTurnKind::Compact,
        },
    ));
    assert!(store.input_state.as_ref().unwrap().has_pending_start());
    store.push_notification(error(false, AppServerCodexErrorInfo::BadRequest));
    app.replay_thread_snapshot(store.snapshot(), true);
    let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
        unreachable!()
    };
    assert_eq!(
        items,
        vec![UserInput::Text {
            text: "after refusal".into(),
            text_elements: vec![]
        }]
    );
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
}

#[tokio::test]
async fn offscreen_shell_uses_its_own_start_or_the_running_parent() {
    for auxiliary in [false, true] {
        let (mut app, _events, mut ops) = make_test_app_with_channels().await;
        let (mut before, _tx, _rx, _submitted) = make_chatwidget_manual_with_sender().await;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        before.handle_thread_session(session.clone());
        let mut store = ThreadEventStore::new_with_session(8, session, vec![]);
        if auxiliary {
            let started = turn_started_notification(id, "parent");
            store.push_notification_ref(&started);
            before.handle_server_notification(started, None);
        }
        before.prepare_local_op_submission(&Op::RunUserShellCommand {
            command: "pwd".into(),
        });
        before.apply_external_edit("follow-up".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Tab));
        store.input_state = before.capture_thread_input_state();
        if !auxiliary {
            store.push_notification(turn_started_notification(id, "shell"));
        }
        store.push_notification(turn_completed_notification(
            id,
            if auxiliary { "parent" } else { "shell" },
            TurnStatus::Completed,
        ));
        app.replay_thread_snapshot(store.snapshot(), true);
        let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
            unreachable!()
        };
        assert_eq!(
            items,
            vec![UserInput::Text {
                text: "follow-up".into(),
                text_elements: vec![]
            }]
        );
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
    }
}

#[tokio::test]
async fn historical_replay_holds_accepted_start_until_matching_completion() {
    let (mut app, _events, mut ops) = make_test_app_with_channels().await;
    let (mut before, _tx, _rx, mut submitted) = make_chatwidget_manual_with_sender().await;
    let id = ThreadId::new();
    let session = test_thread_session(id, app.config.cwd.to_path_buf());
    before.handle_thread_session(session.clone());
    before.apply_external_edit("pending".into());
    before.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let Op::UserTurn {
        client_user_message_id,
        ..
    } = next_user_turn_op(&mut submitted)
    else {
        unreachable!()
    };
    before.bind_accepted_turn(&client_user_message_id, "B");
    before.apply_external_edit("only once".into());
    before.handle_key_event(KeyEvent::from(KeyCode::Tab));
    let mut store = ThreadEventStore::new_with_session(8, session, vec![]);
    store.input_state = before.capture_thread_input_state();
    store.push_notification(turn_started_notification(id, "A"));
    store.push_notification(turn_completed_notification(id, "A", TurnStatus::Completed));
    app.replay_thread_snapshot(store.snapshot(), true);
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec!["only once"]
    );
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
    app.chat_widget.handle_server_notification(
        turn_completed_notification(id, "B", TurnStatus::Completed),
        None,
    );
    let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
        unreachable!()
    };
    assert_eq!(
        items,
        vec![UserInput::Text {
            text: "only once".into(),
            text_elements: vec![]
        }]
    );
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
}

#[tokio::test]
async fn archived_optimistic_echo_settles_once_without_redelivering_the_queue() {
    let (mut app, _events, mut ops) = make_test_app_with_channels().await;
    let id = ThreadId::new();
    app.chat_widget
        .handle_thread_session(test_thread_session(id, app.config.cwd.to_path_buf()));
    app.chat_widget.apply_external_edit("opening prompt".into());
    app.chat_widget
        .handle_key_event(KeyEvent::from(KeyCode::Enter));
    let Op::UserTurn {
        client_user_message_id,
        items,
        ..
    } = next_user_turn_op(&mut ops)
    else {
        unreachable!()
    };
    app.chat_widget.apply_external_edit("follow-up".into());
    app.chat_widget
        .handle_key_event(KeyEvent::from(KeyCode::Tab));
    app.chat_widget.apply_external_edit("draft".into());
    app.chat_widget.retire_archived_input();
    let receipt = ServerNotification::ItemCompleted(ItemCompletedNotification::new(
        id.to_string(),
        "A".into(),
        ThreadItemPayload::UserMessage {
            id: "opening".into(),
            client_id: Some(client_user_message_id),
            content: items,
        },
        None,
        0,
    ));
    app.chat_widget
        .handle_server_notification(receipt.clone(), None);
    app.chat_widget.handle_server_notification(receipt, None);
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "follow-up\ndraft"
    );
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
}

// Merge-safety anchor: a late receipt releases only the archived edits, not a later turn's queued input.
#[tokio::test]
async fn same_id_archive_restores_edits_only_after_exact_opener_or_steer_receipt() -> Result<()> {
    for (steer, immediate) in [(false, true), (false, false), (true, true), (true, false)] {
        let (mut app, mut events, mut ops) = Box::pin(make_test_app_with_channels()).await;
        let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        app.enqueue_primary_thread_session(session.clone(), vec![])
            .await?;
        if steer {
            app.chat_widget
                .handle_server_notification(turn_started_notification(id, "A"), None);
        }
        app.chat_widget.apply_external_edit("sent once".into());
        app.chat_widget
            .handle_key_event(KeyEvent::from(KeyCode::Enter));
        let Op::UserTurn {
            client_user_message_id,
            ..
        } = next_user_turn_op(&mut ops)
        else {
            unreachable!()
        };
        if !steer {
            app.chat_widget
                .bind_accepted_turn(&client_user_message_id, "A");
        }
        app.chat_widget.apply_external_edit("follow-up".into());
        app.chat_widget
            .handle_key_event(KeyEvent::from(KeyCode::Tab));
        app.chat_widget.apply_external_edit("draft".into());
        app.chat_widget.retire_archived_input();
        app.ensure_thread_channel(id).mark_replay_only();
        assert_eq!(
            app.chat_widget.queued_user_message_texts(),
            ["sent once", "follow-up"]
        );
        assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
        let receipt = |client_id: &str| ThreadItemPayload::UserMessage {
            id: client_id.into(),
            client_id: Some(client_id.into()),
            content: vec![UserInput::Text {
                text: "sent once".into(),
                text_elements: vec![],
            }],
        };
        let items = if immediate {
            vec![receipt(&client_user_message_id)]
        } else {
            vec![receipt("another-client")]
        };
        let prepared = super::super::resume_preparation::PreparedResume {
            backend_id: server.backend_id(),
            config: app.config.clone(),
            local_settings: app.local_settings.clone(),
            thread: AppServerStartedThread {
                session,
                turns: vec![test_turn("A", TurnStatus::Completed, items)],
                blocks_direct_input: false,
                task_tools_available: true,
            },
            read_only: false,
            history_notice: None,
            provider_error: None,
            trust: crate::config_update::ProjectTrustObservation::known(
                vec![],
                app.config.cwd.to_path_buf(),
            ),
        };
        Box::pin(app.activate_prepared_session(
            &mut tui,
            &mut server,
            prepared,
            crate::app::session_lifecycle::OutgoingInput::QuestionsAndPicker,
        ))
        .await?;
        assert_eq!(app.current_displayed_thread_id(), Some(id));
        if !immediate {
            assert_eq!(
                app.chat_widget.queued_user_message_texts(),
                ["sent once", "follow-up"]
            );
            assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
            assert!(!app.chat_widget.maybe_send_next_queued_input());
            app.enqueue_thread_notification(id, turn_started_notification(id, "B"))
                .await?;
            app.drain_active_thread_events(&mut tui).await?;
            app.chat_widget
                .apply_external_edit("later follow-up".into());
            app.chat_widget
                .handle_key_event(KeyEvent::from(KeyCode::Tab));
            app.chat_widget.apply_external_edit("draft".into());
            for _ in 0..2 {
                app.enqueue_thread_notification(
                    id,
                    ServerNotification::ItemCompleted(ItemCompletedNotification::new(
                        id.to_string(),
                        "A".into(),
                        receipt(&client_user_message_id),
                        None,
                        0,
                    )),
                )
                .await?;
                app.drain_active_thread_events(&mut tui).await?;
                assert_eq!(
                    app.chat_widget.queued_user_message_texts(),
                    ["later follow-up"]
                );
                assert_eq!(
                    app.chat_widget.composer_text_with_pending(),
                    "follow-up\ndraft"
                );
            }
        } else {
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "follow-up\ndraft"
            );
            assert!(app.chat_widget.queued_user_message_texts().is_empty());
        }
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                event,
                AppEvent::CodexOp(Op::UserTurn { .. }) | AppEvent::ReleasePickerInput { .. }
            ))
        );
        if !immediate {
            app.enqueue_thread_notification(
                id,
                turn_completed_notification(id, "B", TurnStatus::Completed),
            )
            .await?;
            app.drain_active_thread_events(&mut tui).await?;
            let submitted = std::iter::from_fn(|| events.try_recv().ok())
                .filter_map(|event| match event {
                    AppEvent::CodexOp(Op::UserTurn { items, .. }) => Some(items),
                    AppEvent::ReleasePickerInput { .. } => panic!("unexpected picker release"),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                submitted,
                vec![vec![UserInput::Text {
                    text: "later follow-up".into(),
                    text_elements: vec![]
                }]]
            );
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "follow-up\ndraft"
            );
            assert!(app.chat_widget.queued_user_message_texts().is_empty());
            assert!(
                !std::iter::from_fn(|| ops.try_recv().ok())
                    .any(|op| matches!(op, Op::UserTurn { .. }))
            );
        }
        server.shutdown().await?;
    }
    Ok(())
}

impl crate::chatwidget::ChatWidget {
    // Continue the held-input fixture on the actual primary widget and its outgoing channels.
    pub(crate) async fn reconnect_primary_between_retry_receipts(
        &mut self,
        events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
        ops: &mut tokio::sync::mpsc::UnboundedReceiver<Op>,
    ) {
        let (mut app, new_events, new_ops) = make_test_app_with_channels().await;
        let id = self.thread_id().unwrap();
        let mut parked = self.capture_thread_input_state().unwrap();
        parked.reconnect_pending = true;
        app.agents_overview.input_states.insert(id, parked);
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        app.enqueue_primary_thread_session(session, vec![])
            .await
            .unwrap();
        let parked = app.agents_overview.input_states.remove(&id).unwrap();
        app.restore_session_draft(id, parked, None).await;
        assert_eq!(
            app.active_turn_id_for_thread(id).await.as_deref(),
            Some("C")
        );
        assert_eq!(app.chat_widget.last_turn_id(), Some("C"));
        assert!(app.chat_widget.is_agent_turn_running());
        std::mem::swap(self, &mut app.chat_widget);
        self.test_codex_home = app._test_codex_home.take();
        *events = new_events;
        *ops = new_ops;
    }
}

#[tokio::test]
async fn primary_replacement_keeps_omitted_running_owner_until_its_terminal() -> Result<()> {
    for (header, owner, outcome) in [
        (None, "A", TurnStatus::Completed),
        (Some(TurnStatus::Completed), "A", TurnStatus::Interrupted),
        (Some(TurnStatus::InProgress), "B", TurnStatus::Completed),
    ] {
        let (mut app, _events, mut ops) = make_test_app_with_channels().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let (mut before, _tx, _rx, _submitted) = make_chatwidget_manual_with_sender().await;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        before.handle_thread_session(session.clone());
        before.handle_server_notification(turn_started_notification(id, "A"), None);
        before.apply_external_edit("follow-up".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Tab));
        before.apply_external_edit("draft".into());
        app.agents_overview
            .input_states
            .insert(id, before.capture_thread_input_state().unwrap());
        let turns = header
            .into_iter()
            .map(|status| test_turn("B", status, vec![]))
            .collect();
        app.enqueue_primary_thread_session(session, turns).await?;
        let parked = app.agents_overview.input_states.remove(&id).unwrap();
        app.restore_session_draft(id, parked, None).await;
        let other = if owner == "A" { "B" } else { "A" };
        app.enqueue_thread_notification(
            id,
            turn_completed_notification(id, other, TurnStatus::Completed),
        )
        .await?;
        app.drain_active_thread_events(&mut tui).await?;
        assert_eq!(
            app.active_turn_id_for_thread(id).await.as_deref(),
            Some(owner)
        );
        assert_eq!(app.chat_widget.last_turn_id(), Some(owner));
        assert!(app.chat_widget.is_agent_turn_running());
        assert_eq!(app.chat_widget.queued_user_message_texts(), ["follow-up"]);
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        app.enqueue_thread_notification(
            id,
            turn_completed_notification(id, owner, outcome.clone()),
        )
        .await?;
        app.drain_active_thread_events(&mut tui).await?;
        assert_eq!(app.active_turn_id_for_thread(id).await, None);
        if outcome == TurnStatus::Interrupted {
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "follow-up\ndraft"
            );
        } else {
            let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
                unreachable!()
            };
            assert_eq!(
                items,
                vec![UserInput::Text {
                    text: "follow-up".into(),
                    text_elements: vec![]
                }]
            );
        }
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
    }
    Ok(())
}

#[tokio::test]
async fn primary_reconnect_reconciles_parked_opener_before_queue_release() -> Result<()> {
    for (receipt, status, archived, rejected) in [
        (true, TurnStatus::Completed, false, false),
        (false, TurnStatus::Completed, false, false),
        (true, TurnStatus::Interrupted, false, false),
        (true, TurnStatus::Interrupted, false, true),
        (true, TurnStatus::Completed, true, false),
        (false, TurnStatus::Completed, true, false),
    ] {
        let (mut app, _events, mut ops) = make_test_app_with_channels().await;
        let (mut before, _tx, _rx, mut submitted) = make_chatwidget_manual_with_sender().await;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        before.handle_thread_session(session.clone());
        before.apply_external_edit("opener".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Enter));
        let Op::UserTurn {
            client_user_message_id,
            ..
        } = next_user_turn_op(&mut submitted)
        else {
            unreachable!()
        };
        before.bind_accepted_turn(&client_user_message_id, "A");
        before.apply_external_edit("follow-up".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Tab));
        before.apply_external_edit("draft".into());
        let mut input = before.capture_thread_input_state().unwrap();
        input.reconnect_pending = true;
        app.agents_overview.input_states.insert(id, input);
        if archived {
            app.retire_parked_input(id).await;
        }
        let items = if receipt {
            vec![ThreadItemPayload::UserMessage {
                id: "receipt".into(),
                client_id: Some(client_user_message_id),
                content: vec![UserInput::Text {
                    text: "opener".into(),
                    text_elements: vec![],
                }],
            }]
        } else {
            vec![]
        };
        app.enqueue_primary_thread_session(session, vec![test_turn("A", status.clone(), items)])
            .await?;
        let parked = app.agents_overview.input_states.remove(&id).unwrap();
        app.restore_session_draft(id, parked, None).await;
        if archived && receipt {
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "follow-up\ndraft"
            );
            assert!(app.chat_widget.queued_user_message_texts().is_empty());
        } else if receipt && status == TurnStatus::Completed {
            let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
                unreachable!()
            };
            assert_eq!(
                items,
                vec![UserInput::Text {
                    text: "follow-up".into(),
                    text_elements: vec![]
                }]
            );
        } else {
            assert!(!app.chat_widget.is_user_turn_pending_or_running());
            assert_eq!(
                app.chat_widget.queued_user_message_texts(),
                if receipt {
                    vec!["follow-up"]
                } else {
                    vec!["opener", "follow-up"]
                }
            );
        }
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        if receipt && status == TurnStatus::Interrupted {
            app.chat_widget.apply_external_edit("new turn".into());
            app.chat_widget
                .handle_key_event(KeyEvent::from(KeyCode::Enter));
            let _ = next_user_turn_op(&mut ops);
            app.chat_widget
                .handle_server_notification(turn_started_notification(id, "B"), None);
            app.chat_widget.apply_external_edit("new steer".into());
            app.chat_widget
                .handle_key_event(KeyEvent::from(KeyCode::Enter));
            let _ = next_user_turn_op(&mut ops);
            if rejected {
                assert!(app.chat_widget.enqueue_rejected_steer(None));
            }
            app.chat_widget.apply_external_edit("new follow-up".into());
            let image = "https://example.com/new-follow-up.png";
            app.chat_widget.set_remote_image_urls(vec![image.into()]);
            app.chat_widget
                .handle_key_event(KeyEvent::from(KeyCode::Tab));
            app.chat_widget.apply_external_edit("new draft".into());
            let pending = app.chat_widget.capture_thread_input_state().unwrap();
            assert_eq!(pending.pending_steers.len(), usize::from(!rejected));
            assert!(pending.has_manual_hold());
            let interruption = turn_completed_notification(id, "B", TurnStatus::Interrupted);
            app.chat_widget
                .handle_server_notification(interruption.clone(), None);
            let mut parked = ThreadEventStore::new(4);
            parked.input_state = Some(pending);
            parked.push_notification(interruption);
            for offscreen in [false, true] {
                if offscreen {
                    app.restore_session_draft(id, parked.input_state.take().unwrap(), None)
                        .await;
                }
                let recovered = app.chat_widget.capture_thread_input_state().unwrap();
                assert!(recovered.has_manual_hold());
                assert!(recovered.pending_steers.is_empty());
                assert_eq!(
                    app.chat_widget.composer_text_with_pending(),
                    "new steer\nnew follow-up\nnew draft"
                );
                assert_eq!(app.chat_widget.remote_image_urls(), [image]);
                assert_eq!(app.chat_widget.queued_user_message_texts(), ["follow-up"]);
                assert!(!app.chat_widget.maybe_send_next_queued_input());
                app.chat_widget
                    .handle_server_notification(turn_started_notification(id, "C"), None);
                app.chat_widget
                    .handle_key_event(KeyEvent::from(KeyCode::Esc));
                app.chat_widget.handle_server_notification(
                    turn_completed_notification(id, "C", TurnStatus::Interrupted),
                    None,
                );
                assert!(
                    !std::iter::from_fn(|| ops.try_recv().ok())
                        .any(|op| matches!(op, Op::UserTurn { .. }))
                );
                assert_eq!(app.chat_widget.queued_user_message_texts(), ["follow-up"]);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn evicted_headerless_interruption_survives_later_completion() {
    let (mut app, _events, mut ops) = make_test_app_with_channels().await;
    let (mut parked, _events, _submitted) = make_test_app_with_channels().await;
    let id = ThreadId::new();
    let session = test_thread_session(id, app.config.cwd.to_path_buf());
    let before = &mut parked.chat_widget;
    before.handle_thread_session(session.clone());
    let mut store =
        ThreadEventStore::new_with_session(THREAD_EVENT_CHANNEL_CAPACITY, session, vec![]);
    let started = turn_started_notification(id, "source-turn");
    store.push_notification_ref(&started);
    before.handle_server_notification(started, None);
    before.apply_external_edit("not sent".into());
    before.handle_key_event(KeyEvent::from(KeyCode::Tab));
    before.apply_external_edit("separate draft".into());
    super::session_lifecycle_requests::type_question_answer(&mut parked, id);
    parked.chat_widget.handle_server_notification(
        super::session_lifecycle_requests::question_notification(id, "blank"),
        None,
    );
    store.input_state = parked.chat_widget.capture_thread_input_state();
    store.push_notification(turn_completed_notification(
        id,
        "source-turn",
        TurnStatus::Interrupted,
    ));
    store.push_notification(turn_started_notification(id, "B"));
    // Cross the byte bound with two individually admissible deltas, evicting the lifecycle events.
    for bytes in [256 * 1024, 1] {
        store.push_notification(ServerNotification::AgentMessageDelta(
            AgentMessageDeltaNotification {
                thread_id: id.to_string(),
                turn_id: "B".into(),
                item_id: "answer".into(),
                delta: "x".repeat(bytes),
            },
        ));
    }
    assert!(store.turns.is_empty());
    assert_eq!(store.buffer.len(), 1);
    assert!(
        matches!(store.buffer.front(), Some(ThreadBufferedEvent::Notification(notification)) if matches!(notification.as_ref(), ServerNotification::AgentMessageDelta(_)))
    );
    store.push_notification(turn_completed_notification(id, "B", TurnStatus::Completed));
    app.replay_thread_snapshot(store.snapshot(), true);
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "not sent\nseparate draft"
    );
    let summary = render_bottom_popup(&app.chat_widget, 80);
    assert!(summary.contains("1 answer draft"), "{summary}");
    assert!(!summary.contains("question"), "{summary}");
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(render_bottom_popup(&app.chat_widget, 80).contains("Original answer"));
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
}

#[tokio::test]
async fn refresh_recovers_interrupted_input_before_discarding_buffer_or_header() {
    for folded in [false, true] {
        let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
        let (mut before, _tx, _rx, mut submitted) = make_chatwidget_manual_with_sender().await;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        before.handle_thread_session(session.clone());
        before.handle_server_notification(turn_started_notification(id, "older"), None);
        before.apply_external_edit("committed steer".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Enter));
        let Op::UserTurn {
            client_user_message_id,
            ..
        } = next_user_turn_op(&mut submitted)
        else {
            unreachable!();
        };
        before.apply_external_edit("follow-up".into());
        before.handle_key_event(KeyEvent::from(KeyCode::Tab));
        before.apply_external_edit("draft".into());
        let mut snapshot = {
            let mut store = app.ensure_thread_channel(id).store.lock().await;
            store.capacity = 1;
            store.input_state = before.capture_thread_input_state();
            assert_eq!(store.input_state.as_ref().unwrap().pending_steers.len(), 1);
            store.set_turns(vec![test_turn(
                "older",
                TurnStatus::InProgress,
                vec![ThreadItemPayload::UserMessage {
                    id: "steer".into(),
                    client_id: Some(client_user_message_id),
                    content: vec![UserInput::Text {
                        text: "committed steer".into(),
                        text_elements: vec![],
                    }],
                }],
            )]);
            store.push_notification(turn_completed_notification(
                id,
                "older",
                TurnStatus::Interrupted,
            ));
            if folded {
                store.push_notification(turn_started_notification(id, "later"));
                assert_eq!(store.turns[0].status, TurnStatus::Interrupted);
            }
            store.snapshot()
        };
        app.apply_refreshed_snapshot_thread(
            id,
            AppServerStartedThread {
                session,
                turns: vec![test_turn("later", TurnStatus::Completed, vec![])],
                blocks_direct_input: false,
                task_tools_available: false,
            },
            &mut snapshot,
        )
        .await;
        assert_eq!(
            app.thread_event_channels[&id]
                .store
                .lock()
                .await
                .input_state,
            snapshot.input_state
        );
        // The dashboard restores a finished turn without a running owner.
        // That must not release its interrupted follow-up as a new request.
        let (mut restored, _tx, _events, _ops) = make_chatwidget_manual_with_sender().await;
        restored.handle_thread_session(snapshot.session.clone().unwrap());
        restored.restore_thread_input_state(
            snapshot.input_state.clone(),
            crate::chatwidget::ThreadInputStateRestoreMode {
                preserve_in_flight_turn: false,
            },
        );
        assert!(!restored.maybe_send_next_queued_input());
        assert_eq!(restored.composer_text_with_pending(), "follow-up\ndraft");
        app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ true);
        assert_eq!(
            app.chat_widget.composer_text_with_pending(),
            "follow-up\ndraft"
        );
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        assert!(!std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
            AppEvent::InsertHistoryCell(cell) if lines_to_single_string(&cell.display_lines(100)).contains("Conversation interrupted"))));
    }
}

#[tokio::test]
async fn older_interruption_preserves_later_queue_and_draft_through_matching_completion() {
    for capacity in [1, 2] {
        let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
        let (mut before_switch, _tx, _rx, _ops) = make_chatwidget_manual_with_sender().await;
        let id = ThreadId::new();
        let session = test_thread_session(id, app.config.cwd.to_path_buf());
        before_switch.handle_thread_session(session.clone());
        let mut store = ThreadEventStore::new_with_session(
            capacity,
            session,
            vec![test_turn("older", TurnStatus::InProgress, vec![])],
        );
        store.push_notification(turn_completed_notification(
            id,
            "older",
            TurnStatus::Interrupted,
        ));
        let started = turn_started_notification(id, "current");
        store.push_notification_ref(&started);
        before_switch.handle_server_notification(started, None);
        before_switch.apply_external_edit("queued follow-up".into());
        before_switch.handle_key_event(KeyEvent::from(KeyCode::Tab));
        before_switch.apply_external_edit("unsent draft".into());
        store.input_state = before_switch.capture_thread_input_state();
        assert_eq!(store.buffer.len(), capacity);
        app.replay_thread_snapshot(store.snapshot(), /*resume_restored_queue*/ true);
        assert_eq!(app.chat_widget.last_turn_id(), Some("current"));
        assert!(app.chat_widget.is_user_turn_pending_or_running());
        assert_eq!(
            app.chat_widget.queued_user_message_texts(),
            vec!["queued follow-up"]
        );
        assert_eq!(app.chat_widget.composer_text_with_pending(), "unsent draft");
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        let notices = std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, AppEvent::InsertHistoryCell(cell)
                if lines_to_single_string(&cell.display_lines(100)).contains("Conversation interrupted")))
            .count();
        assert_eq!(notices, 1);
        app.chat_widget.handle_server_notification(
            turn_completed_notification(id, "current", TurnStatus::Completed),
            None,
        );
        let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
            unreachable!();
        };
        assert_eq!(
            items,
            vec![UserInput::Text {
                text: "queued follow-up".into(),
                text_elements: vec![],
            }]
        );
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        assert_eq!(app.chat_widget.composer_text_with_pending(), "unsent draft");
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
    }
}

#[tokio::test]
async fn evicted_completion_keeps_loaded_history_without_restarting_the_old_turn() {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let id = ThreadId::new();
    let old = test_turn(
        "old",
        TurnStatus::InProgress,
        vec![ThreadItemPayload::UserMessage {
            id: "prompt".into(),
            client_id: None,
            content: vec![UserInput::Text {
                text: "Original prompt".into(),
                text_elements: vec![],
            }],
        }],
    );
    let mut store = ThreadEventStore::new_with_session(
        /*capacity*/ 1,
        test_thread_session(id, app.config.cwd.to_path_buf()),
        vec![old],
    );
    store.push_notification(turn_completed_notification(
        id,
        "old",
        TurnStatus::Completed,
    ));
    store.push_notification(turn_started_notification(id, "new"));
    let ServerNotification::ItemCompleted(answer) = completed(&id.to_string()) else {
        unreachable!();
    };
    store.push_notification(ServerNotification::TurnCompleted(
        TurnCompletedNotification {
            thread_id: id.to_string(),
            turn: test_turn("new", TurnStatus::Completed, vec![answer.item.payload]),
        },
    ));
    assert_eq!(store.buffer.len(), 1);
    app.replay_thread_snapshot(store.snapshot(), /*resume_restored_queue*/ true);
    assert!(!app.chat_widget.is_user_turn_pending_or_running());
    let text = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => {
                Some(lines_to_single_string(&cell.display_lines(80)))
            }
            _ => None,
        })
        .collect::<String>();
    assert_eq!(text.matches("Original prompt").count(), 1, "{text}");
    assert_eq!(text.matches("Final answer").count(), 1, "{text}");
}

#[tokio::test]
async fn misalignment_replay_blocks_when_turn_start_was_evicted() {
    let thread_id = ThreadId::new();
    let error = AppServerTurnError {
        misalignment: None,
        message: "Chat stopped".into(),
        codex_error_info: Some(AppServerCodexErrorInfo::MisalignmentPolicyViolation),
        additional_details: None,
    };
    let previous_turn = test_turn("old-turn", TurnStatus::Completed, Vec::new());
    let failed_turn = Turn {
        error: Some(error.clone()),
        ..test_turn("new-turn", TurnStatus::Failed, Vec::new())
    };
    for (stored_turn, notification) in [
        (
            previous_turn.clone(),
            ServerNotification::Error(codex_app_server_protocol::ErrorNotification {
                thread_id: thread_id.to_string(),
                turn_id: "new-turn".into(),
                error: error.clone(),
                will_retry: false,
            }),
        ),
        (
            previous_turn,
            ServerNotification::TurnCompleted(TurnCompletedNotification {
                thread_id: thread_id.to_string(),
                turn: failed_turn.clone(),
            }),
        ),
        // A settings-operation error has a submission ID, not evidence of a new turn.
        (
            failed_turn,
            ServerNotification::Error(codex_app_server_protocol::ErrorNotification {
                thread_id: thread_id.to_string(),
                turn_id: "settings-update".into(),
                error: AppServerTurnError {
                    codex_error_info: Some(AppServerCodexErrorInfo::BadRequest),
                    ..error
                },
                will_retry: false,
            }),
        ),
    ] {
        for (saw_start, old_running) in [(false, false), (true, false), (true, true)] {
            let mut initial = stored_turn.clone();
            if old_running {
                if initial.status != TurnStatus::Completed {
                    continue;
                }
                initial.status = TurnStatus::InProgress;
            }
            let mut app = make_test_app().await;
            let mut store = ThreadEventStore::new_with_session(
                /*capacity*/ 1,
                test_thread_session(thread_id, app.config.cwd.to_path_buf()),
                vec![initial],
            );
            if old_running {
                store.push_notification(turn_completed_notification(
                    thread_id,
                    "old-turn",
                    TurnStatus::Completed,
                ));
            }
            if saw_start {
                store.push_notification(turn_started_notification(thread_id, "new-turn"));
            }
            store.push_notification_ref(&notification);
            assert_eq!(store.buffer.len(), 1);
            app.replay_thread_snapshot(store.snapshot(), /*resume_restored_queue*/ false);
            assert!(app.chat_widget.has_misalignment_policy_violation());
            assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("Chat stopped"));
        }
    }
}
