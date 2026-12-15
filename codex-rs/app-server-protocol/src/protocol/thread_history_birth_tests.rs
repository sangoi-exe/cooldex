fn birth(offset: u64) -> Option<RolloutBytePosition> {
    Some(RolloutBytePosition {
        rollout_id: ThreadId::from_u128(1),
        byte_offset: offset,
    })
}

fn source(origin: Option<RolloutBytePosition>) -> ThreadHistoryItemProvenance {
    ThreadHistoryItemProvenance::source_provided(origin)
}

fn generated(origin: Option<RolloutBytePosition>) -> ThreadHistoryItemProvenance {
    ThreadHistoryItemProvenance::reducer_generated(origin)
}

#[test]
fn duplicate_slots_keep_their_provenance_and_first_upsert_before_and_after_indexing() {
    for count in [2, TURN_ITEM_INDEX_THRESHOLD, TURN_ITEM_INDEX_THRESHOLD * 2] {
        let mut builder = ThreadHistoryBuilder::new();
        let original = indexed_sleep_item("duplicate", 1);
        builder.push_item_in_current_turn(original.clone(), generated(None));
        for offset in 1..count {
            builder.push_item_in_current_turn(original.clone(), source(birth(offset as u64)));
        }
        let updated = indexed_sleep_item("duplicate", 2);
        builder.upsert_source_item_in_current_turn(updated.clone(), birth(100));
        builder.push_item_in_current_turn(original.clone(), source(birth(101)));
        builder.upsert_source_item_in_current_turn(updated.clone(), birth(102));

        let snapshot = builder.active_turn_snapshot_with_births().unwrap();
        assert_eq!(snapshot.turn.items.len(), count + 1);
        assert_eq!(snapshot.turn.items[0].payload, updated);
        assert_eq!(snapshot.item_provenance[0], generated(None));
        for offset in 1..count {
            assert_eq!(snapshot.turn.items[offset].payload, original);
            assert_eq!(
                snapshot.item_provenance[offset],
                source(birth(offset as u64))
            );
        }
        assert_eq!(snapshot.turn.items[count].payload, original);
        assert_eq!(snapshot.item_provenance[count], source(birth(101)));
    }
}

#[test]
fn positioned_rollout_completion_keeps_begin_birth_and_unpositioned_input_stays_absent() {
    let mut builder = ThreadHistoryBuilder::new();
    builder.handle_rollout_item(
        &RolloutItem::EventMsg(EventMsg::WebSearchBegin(WebSearchBeginEvent {
            call_id: "search".into(),
        })),
        birth(10),
    );
    builder.handle_rollout_item(
        &RolloutItem::EventMsg(EventMsg::WebSearchEnd(WebSearchEndEvent {
            call_id: "search".into(),
            query: "finished".into(),
            action: CoreWebSearchAction::Search {
                query: Some("finished".into()),
                queries: None,
            },
            results: None,
        })),
        birth(20),
    );
    builder.handle_event(
        &EventMsg::AgentMessage(AgentMessageEvent {
            message: "no position".into(),
            phase: None,
            memory_citation: None,
            delivery: None,
            questions: None,
        }),
        None,
    );
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(
        snapshot.item_provenance,
        [source(birth(10)), generated(None)]
    );
    assert!(matches!(
        &snapshot.turn.items[0].payload,
        ThreadItemPayload::WebSearch(item) if item.query == "finished"
    ));
    assert_eq!(snapshot.turn.items[1].id(), "item-1");
}

#[test]
fn paginated_policy_retains_source_identity_when_only_completion_is_persisted() {
    let records = [
        (
            RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
                turn_attribution: None,
                turn_id: "turn".into(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: None,
                collaboration_mode_kind: Default::default(),
            })),
            birth(1),
        ),
        (
            RolloutItem::EventMsg(EventMsg::WebSearchBegin(WebSearchBeginEvent {
                call_id: "search".into(),
            })),
            birth(10),
        ),
        (
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: String::new(),
                replacement_history: None,
                retained_context: None,
                guardian_history: None,
                mcp_resource_origins: None,
                window_number: None,
                first_window_id: None,
                previous_window_id: None,
                window_id: None,
                post_compact_recovery: None,
                compaction_response_id: None,
                latest_token_usage_record: None,
                resume_metadata: None,
            })),
            birth(20),
        ),
        (
            RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
                thread_id: ThreadId::default(),
                turn_id: "turn".into(),
                content_token_count: None,
                started_at_ms: Some(10),
                completed_at_ms: 30,
                item: CoreTurnItem::WebSearch(codex_protocol::items::WebSearchItem {
                    id: "search".into(),
                    query: "finished".into(),
                    action: CoreWebSearchAction::Search {
                        query: Some("finished".into()),
                        queries: None,
                    },
                    results: None,
                }),
            })),
            birth(30),
        ),
    ];
    assert!(codex_rollout::persisted_rollout_item(&records[1].0).is_none());
    assert!(codex_rollout::persisted_rollout_item(&records[3].0).is_some());

    let mut live = ThreadHistoryBuilder::new();
    let mut persisted = ThreadHistoryBuilder::new();
    for (record, origin) in &records {
        if let RolloutItem::EventMsg(event) = record {
            live.handle_live_paginated_event(
                event, *origin, /*evict_superseded_agent_text*/ true,
            );
        }
        if let Some(admitted) = codex_rollout::persisted_rollout_item(record) {
            persisted.handle_rollout_item(admitted.as_ref(), *origin);
        }
    }
    let live = live.active_turn_snapshot_with_births().unwrap();
    let persisted = persisted.finish_with_births().pop().unwrap();
    assert_eq!(live.turn.id, persisted.turn.id);
    assert_eq!(live.turn.items[0].id(), "search");
    assert_eq!(live.turn.items, persisted.turn.items);
    assert_eq!(persisted.turn.items[0].started_at_ms, Some(10));
    assert_eq!(persisted.turn.items[0].completed_at_ms, Some(30));
    assert_eq!(live.item_provenance, [source(birth(10))]);
    assert_eq!(persisted.item_provenance, [source(birth(30))]);
    let checkpoint_end = 25;
    assert!(live.item_provenance[0].birth.unwrap().byte_offset < checkpoint_end);
    assert!(persisted.item_provenance[0].birth.unwrap().byte_offset >= checkpoint_end);
}

#[test]
fn positioned_finish_preserves_full_replay_turns_births_and_start_indexes() {
    let records = vec![
        (
            RolloutItem::EventMsg(EventMsg::UserMessage(UserMessageEvent {
                message: "first".into(),
                ..Default::default()
            })),
            birth(10),
        ),
        (
            RolloutItem::EventMsg(EventMsg::AgentMessage(AgentMessageEvent {
                message: "answer".into(),
                phase: None,
                memory_citation: None,
                delivery: None,
                questions: None,
            })),
            birth(20),
        ),
        (
            RolloutItem::EventMsg(EventMsg::WebSearchBegin(WebSearchBeginEvent {
                call_id: "search".into(),
            })),
            birth(30),
        ),
        (
            RolloutItem::EventMsg(EventMsg::WebSearchEnd(WebSearchEndEvent {
                call_id: "search".into(),
                query: "finished".into(),
                action: CoreWebSearchAction::Search {
                    query: Some("finished".into()),
                    queries: None,
                },
                results: None,
            })),
            birth(40),
        ),
        (
            RolloutItem::EventMsg(EventMsg::UserMessage(UserMessageEvent {
                message: "second".into(),
                ..Default::default()
            })),
            birth(50),
        ),
        (
            RolloutItem::EventMsg(EventMsg::AgentMessage(AgentMessageEvent {
                message: "second answer".into(),
                phase: None,
                memory_citation: None,
                delivery: None,
                questions: None,
            })),
            None,
        ),
    ];
    let mut ordinary = ThreadHistoryBuilder::new();
    let mut positioned = ThreadHistoryBuilder::new();
    for (record, origin) in &records {
        ordinary.handle_rollout_item(record, None);
        positioned.handle_rollout_item(record, *origin);
    }
    assert_eq!(
        positioned
            .active_turn_snapshot_with_births()
            .unwrap()
            .rollout_start_index,
        4
    );

    let turns = ordinary.finish();
    let snapshots = positioned.finish_with_births();
    assert_eq!(
        snapshots
            .iter()
            .map(|snapshot| snapshot.turn.clone())
            .collect::<Vec<_>>(),
        turns
    );
    assert_eq!(
        turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["rollout-0", "rollout-4"]
    );
    assert_eq!(
        turns
            .iter()
            .map(|turn| turn.items.iter().map(|item| item.id()).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        [vec!["item-1", "item-2", "search"], vec!["item-3", "item-4"]]
    );
    assert_eq!(
        snapshots
            .iter()
            .map(|snapshot| snapshot.rollout_start_index)
            .collect::<Vec<_>>(),
        [0, 4]
    );
    assert_eq!(
        snapshots[0].item_provenance,
        [
            generated(birth(10)),
            generated(birth(20)),
            source(birth(30))
        ]
    );
    assert_eq!(
        snapshots[1].item_provenance,
        [generated(birth(50)), generated(None)]
    );

    let mut per_turn = ThreadHistoryBuilder::new();
    for (record, origin) in &records[4..] {
        per_turn.handle_rollout_item(record, *origin);
    }
    let per_turn = per_turn.finish_with_births().pop().unwrap();
    assert_eq!(
        per_turn
            .turn
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-1", "item-2"]
    );
    assert_eq!(
        per_turn.item_provenance,
        [generated(birth(50)), generated(None)]
    );
}

#[test]
fn actual_handlers_keep_generated_id_source_when_source_id_collides() {
    let mut generated_first = ThreadHistoryBuilder::new();
    generated_first.handle_event(
        &EventMsg::UserMessage(UserMessageEvent {
            message: "first".into(),
            ..Default::default()
        }),
        birth(1),
    );
    generated_first.handle_event(
        &EventMsg::WebSearchBegin(WebSearchBeginEvent {
            call_id: "item-1".into(),
        }),
        birth(2),
    );
    let generated_first = generated_first.active_turn_snapshot_with_births().unwrap();
    assert_eq!(generated_first.turn.items[0].id(), "item-1");
    assert_eq!(generated_first.item_provenance, [generated(birth(1))]);
}

#[test]
fn legacy_idless_handlers_mark_created_slots_as_reducer_generated() {
    let events = [
        EventMsg::UserMessage(UserMessageEvent {
            message: "user".into(),
            ..Default::default()
        }),
        EventMsg::AgentMessage(AgentMessageEvent {
            message: "assistant".into(),
            phase: None,
            memory_citation: None,
            delivery: None,
            questions: None,
        }),
        EventMsg::AgentReasoning(AgentReasoningEvent {
            text: "summary".into(),
        }),
        EventMsg::AgentReasoningRawContent(AgentReasoningRawContentEvent {
            text: "details".into(),
        }),
        EventMsg::ContextCompacted(ContextCompactedEvent),
    ];
    for event in events {
        let mut builder = ThreadHistoryBuilder::new();
        builder.handle_event(&event, birth(1));
        let snapshot = builder.active_turn_snapshot_with_births().unwrap();
        assert_eq!(snapshot.turn.items[0].id(), "item-1");
        assert_eq!(snapshot.item_provenance, [generated(birth(1))]);
    }
}

#[test]
fn change_collectors_carry_birth_for_response_and_event_inputs() {
    let mut builder = ThreadHistoryBuilder::new();
    let hook_prompt = build_hook_prompt_message(&[CoreHookPromptFragment::from_single_hook(
        "Retry with tests.",
        "hook-run-1",
    )])
    .expect("hook prompt");
    let response_changes = builder.handle_rollout_item_with_changes(
        &RolloutItem::ResponseItem(hook_prompt.into()),
        birth(11),
    );
    let event_changes = builder.handle_event_with_changes(
        &EventMsg::WebSearchBegin(WebSearchBeginEvent {
            call_id: "search".into(),
        }),
        birth(22),
    );
    assert_eq!(response_changes.changed_items.len(), 1);
    assert_eq!(event_changes.changed_items.len(), 1);
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(snapshot.turn.items.len(), 2);
    assert_eq!(
        snapshot.item_provenance,
        [source(birth(11)), source(birth(22))]
    );
}

#[test]
fn hook_prompt_provenance_follows_optional_source_id() {
    let message = build_hook_prompt_message(&[CoreHookPromptFragment::from_single_hook(
        "Retry with tests.",
        "hook-run-1",
    )])
    .expect("hook prompt");
    let codex_protocol::models::ResponseItem::Message { id, .. } = &message else {
        panic!("expected hook prompt message");
    };
    let source_id = id.as_deref().expect("source ID").to_string();
    let mut idless = message.clone();
    let codex_protocol::models::ResponseItem::Message { id, .. } = &mut idless else {
        panic!("expected hook prompt message");
    };
    *id = None;

    for (message, provenance, expected_id) in [
        (message, source(birth(7)), Some(source_id)),
        (idless, generated(birth(7)), None),
    ] {
        let record = RolloutItem::ResponseItem(message.into());
        let admitted =
            codex_rollout::persisted_rollout_item(&record).expect("hook prompt is admitted");
        let mut builder = ThreadHistoryBuilder::new();
        builder.handle_rollout_item(admitted.as_ref(), birth(7));
        let snapshot = builder.active_turn_snapshot_with_births().unwrap();
        assert_eq!(snapshot.item_provenance, [provenance]);
        let id = snapshot.turn.items[0].id();
        if let Some(expected_id) = expected_id {
            assert_eq!(id, expected_id);
            let mut canonical_first = ThreadHistoryBuilder::new();
            let turn_id = canonical_first.ensure_turn().id.clone();
            canonical_first.handle_rollout_item(
                &RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
                    content_token_count: None,
                    thread_id: ThreadId::default(),
                    turn_id,
                    item: CoreTurnItem::HookPrompt(codex_protocol::items::HookPromptItem {
                        id: expected_id,
                        fragments: vec![CoreHookPromptFragment::from_single_hook(
                            "Retry with tests.",
                            "hook-run-1",
                        )],
                    }),
                    started_at_ms: Some(5),
                    completed_at_ms: 6,
                })),
                birth(6),
            );
            canonical_first.handle_rollout_item(admitted.as_ref(), birth(7));
            let replay = canonical_first.active_turn_snapshot_with_births().unwrap();
            assert_eq!(replay.item_provenance, [source(birth(6))]);
            assert_eq!(replay.turn.items[0].completed_at_ms, Some(6));
        } else {
            assert!(Uuid::parse_str(id).is_ok());
        }
    }
}

#[test]
fn streaming_reasoning_updates_payload_without_replacing_birth() {
    let mut builder = ThreadHistoryBuilder::new();
    builder.handle_event(
        &EventMsg::AgentReasoning(AgentReasoningEvent {
            text: "summary".into(),
        }),
        birth(1),
    );
    builder.handle_event(
        &EventMsg::AgentReasoningRawContent(AgentReasoningRawContentEvent {
            text: "details".into(),
        }),
        birth(2),
    );
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(snapshot.item_provenance, [generated(birth(1))]);
    assert!(matches!(
        &snapshot.turn.items[0].payload,
        ThreadItemPayload::Reasoning { summary, content, .. }
            if summary.len() == 1 && summary[0] == "summary" && content.len() == 1 && content[0] == "details"
    ));
}

#[test]
fn paginated_text_eviction_and_correction_leave_slot_births_intact() {
    for (evict_superseded_agent_text, first_text) in [(false, "old"), (true, "")] {
        let mut builder = ThreadHistoryBuilder::new();
        let turn_id = builder.ensure_turn().id.clone();
        for (id, text, offset) in [
            ("a", "old", 1),
            ("b", "draft", 2),
            ("b", "corrected", 3),
            ("c", "latest", 4),
        ] {
            builder.handle_live_paginated_event(
                &EventMsg::ItemCompleted(ItemCompletedEvent {
                    content_token_count: None,
                    thread_id: ThreadId::default(),
                    turn_id: turn_id.clone(),
                    item: CoreTurnItem::AgentMessage(codex_protocol::items::AgentMessageItem {
                        id: id.into(),
                        content: vec![codex_protocol::items::AgentMessageContent::Text {
                            text: text.into(),
                        }],
                        phase: None,
                        memory_citation: None,
                        delivery: None,
                        questions: None,
                    }),
                    started_at_ms: None,
                    completed_at_ms: 1,
                }),
                birth(offset),
                evict_superseded_agent_text,
            );
        }
        let snapshot = builder.active_turn_snapshot_with_births().unwrap();
        assert_eq!(
            snapshot.item_provenance,
            [source(birth(1)), source(birth(2)), source(birth(4))]
        );
        let texts: Vec<_> = snapshot
            .turn
            .items
            .iter()
            .map(|item| match &item.payload {
                ThreadItemPayload::AgentMessage { text, .. } => text.as_str(),
                _ => panic!("expected assistant item"),
            })
            .collect();
        assert_eq!(texts, [first_text, "corrected", "latest"]);
    }
}

#[test]
fn rollback_preserves_retained_birth_and_reused_synthetic_id_gets_a_new_birth() {
    let mut builder = ThreadHistoryBuilder::new();
    for (message, origin) in [("retained", birth(1)), ("discarded", birth(2))] {
        builder.handle_event(
            &EventMsg::UserMessage(UserMessageEvent {
                message: message.into(),
                ..Default::default()
            }),
            origin,
        );
    }
    assert_eq!(
        builder
            .active_turn_snapshot_with_births()
            .unwrap()
            .turn
            .items[0]
            .id(),
        "item-2"
    );
    builder.handle_event(
        &EventMsg::ThreadRolledBack(ThreadRolledBackEvent { num_turns: 1 }),
        birth(3),
    );
    let retained = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(retained.turn.items[0].id(), "item-1");
    assert_eq!(retained.item_provenance, [generated(birth(1))]);

    builder.handle_event(
        &EventMsg::UserMessage(UserMessageEvent {
            message: "replacement".into(),
            ..Default::default()
        }),
        birth(4),
    );
    let replacement = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(replacement.turn.items[0].id(), "item-2");
    assert_eq!(replacement.item_provenance, [generated(birth(4))]);
    assert_eq!(builder.turns[0].items[0].provenance, generated(birth(1)));
}

#[test]
fn full_snapshot_follows_active_and_last_turn_and_reset_destroys_births() {
    let mut builder = ThreadHistoryBuilder::new();
    builder.handle_event(
        &EventMsg::TurnStarted(TurnStartedEvent {
            turn_attribution: None,
            turn_id: "turn".into(),
            root_turn_id: None,
            trace_id: None,
            started_at: None,
            model_context_window: None,
            collaboration_mode_kind: Default::default(),
        }),
        birth(1),
    );
    for (message, origin) in [("first", birth(2)), ("second", None)] {
        builder.handle_event(
            &EventMsg::UserMessage(UserMessageEvent {
                message: message.into(),
                ..Default::default()
            }),
            origin,
        );
    }
    builder.handle_event(
        &EventMsg::AgentMessage(AgentMessageEvent {
            message: "answer".into(),
            phase: None,
            memory_citation: None,
            delivery: None,
            questions: None,
        }),
        birth(4),
    );
    let full = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(full.turn, builder.active_turn_snapshot().unwrap());
    assert_eq!(full.turn.items.len(), 3);
    assert_eq!(
        full.item_provenance,
        [generated(birth(2)), generated(None), generated(birth(4))]
    );
    assert_eq!(
        builder
            .active_turn_snapshot_with_items_view(TurnItemsView::Summary)
            .unwrap()
            .items
            .len(),
        2
    );
    assert!(
        builder
            .active_turn_snapshot_with_items_view(TurnItemsView::NotLoaded)
            .unwrap()
            .items
            .is_empty()
    );

    builder.handle_event(
        &EventMsg::TurnComplete(TurnCompleteEvent {
            root_turn_id: None,
            turn_id: "turn".into(),
            started_at: None,
            last_agent_message: None,
            error: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        }),
        birth(5),
    );
    let finished = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(finished.turn, builder.active_turn_snapshot().unwrap());
    assert_eq!(finished.item_provenance, full.item_provenance);
    builder.reset();
    assert!(builder.active_turn_snapshot_with_births().is_none());
    builder.handle_event(
        &EventMsg::UserMessage(UserMessageEvent {
            message: "fresh".into(),
            ..Default::default()
        }),
        None,
    );
    let fresh = builder.active_turn_snapshot_with_births().unwrap();
    assert_eq!(fresh.turn.items[0].id(), "item-1");
    assert_eq!(fresh.item_provenance, [generated(None)]);
}
