//! Recovery dependencies and legacy attribution through real child preparation and startup.

use super::*;
use pretty_assertions::assert_eq;

#[derive(Clone, Copy, PartialEq)]
enum LiveRollback {
    Commentary,
    TimeReminder,
    FinalAnswer,
    ExcludedCall,
    RetainedCall,
}

// A surviving answer without its original question still has a valid ID but cannot be normalized.
#[test_case::test_case(LiveRollback::Commentary; "filtered commentary protects contextual terminal")]
#[test_case::test_case(LiveRollback::TimeReminder; "filtered time reminder protects contextual terminal")]
#[test_case::test_case(LiveRollback::FinalAnswer; "retained answer protects contextual terminal")]
#[test_case::test_case(LiveRollback::ExcludedCall; "rollback cannot orphan live answer")]
#[test_case::test_case(LiveRollback::RetainedCall; "earlier call stays with live answer")]
#[tokio::test]
async fn fork_preserves_live_rollback_dependencies(case: LiveRollback) {
    use LiveRollback::*;
    let ordered = |item, order| codex_history::ResponseItemEnvelope {
        item,
        metadata: Some(codex_history::CodexHarnessMetadata {
            user_input_order: Some(order),
            ..Default::default()
        }),
    };
    let has_call = matches!(case, ExcludedCall | RetainedCall);
    let terminal = ResponseItemId::new(if has_call { "output" } else { "msg" });
    let question = ResponseItemId::new("call");
    let mut first = user_message("first direction");
    first.set_id(Some(ResponseItemId::new("msg")));
    let mut replacement = vec![if has_call {
        ordered(first, 0)
    } else {
        first.into()
    }];
    let mut queued = user_message("discarded direction");
    queued.set_id(Some(ResponseItemId::new("msg")));
    if has_call {
        let call = ResponseItem::FunctionCall {
            status: None,
            encrypted_content: None,
            id: Some(question.clone()),
            name: "request_user_input".into(),
            namespace: None,
            arguments: "{}".into(),
            call_id: "question".into(),
            encrypted_function_args: None,
            internal_chat_message_metadata_passthrough: None,
        };
        replacement.push(ordered(call, if case == ExcludedCall { 2 } else { 1 }));
        replacement.push(
            ResponseItem::FunctionCallOutput {
                id: Some(terminal.clone()),
                call_id: Some("question".into()),
                name: Some("request_user_input".into()),
                namespace: None,
                output: FunctionCallOutputPayload::from_text(
                    r#"{"answers":{"choice":{"answers":["yes"]}}}"#.into(),
                ),
                internal_chat_message_metadata_passthrough: None,
            }
            .into(),
        );
    } else {
        let mut context =
            user_message("<environment_context>\nstable context\n</environment_context>");
        context.set_id(Some(terminal.clone()));
        replacement.push(context.into());
    }
    let predecessor = uuid::Uuid::now_v7().to_string();
    let window = uuid::Uuid::now_v7().to_string();
    let mut records = vec![RolloutItem::Compacted(Box::new(CompactedItem {
        message: String::new(),
        replacement_history: Some(replacement),
        guardian_history: None,
        retained_context: None,
        mcp_resource_origins: None,
        window_number: Some(1),
        first_window_id: Some(predecessor.clone()),
        previous_window_id: Some(predecessor),
        window_id: Some(window.clone()),
        post_compact_recovery: Some(codex_history::PostCompactRecoveryMarker {
            boundary_item_id: terminal.to_string(),
            first_live_item_id: Some(terminal.clone()),
            after_replacement: false,
            handoff_preparation: codex_history::HandoffPreparation::Available,
            handoff_text: Some("saved handoff".into()),
        }),
        compaction_response_id: None,
        latest_token_usage_record: None,
        resume_metadata: None,
    }))];
    let start = |id| RolloutItem::EventMsg(EventMsg::TurnStarted(fork_turn_start(id)));
    if !has_call {
        let separator = match case {
            TimeReminder => ContextualUserFragment::into(crate::context::CurrentTimeReminder::new(
                chrono::DateTime::UNIX_EPOCH,
            )),
            Commentary => assistant_message("separator", Some(MessagePhase::Commentary)),
            FinalAnswer => assistant_message("separator", Some(MessagePhase::FinalAnswer)),
            _ => unreachable!(),
        };
        records.extend([
            start("consuming"),
            RolloutItem::PostCompactRecoveryApplied(
                codex_history::PostCompactRecoveryAppliedItem {
                    compaction_window_id: window.clone(),
                    boundary_item_id: terminal.to_string(),
                    turn_id: "consuming".into(),
                    payload_kind: codex_history::PostCompactRecoveryPayloadKind::HandoffAndRecovery,
                },
            ),
            rollout_response_item(separator),
        ]);
    }
    records.extend([
        start("queued"),
        if has_call {
            RolloutItem::ResponseItem(ordered(queued, if case == RetainedCall { 2 } else { 1 }))
        } else {
            rollout_response_item(queued)
        },
        fork_rollback(1),
        start("later"),
        rollout_response_item(user_message("new direction")),
    ]);
    let fork = RollbackFork::new(records).await;
    let mut config = fork.harness.config.clone();
    config.features.enable(Feature::TokenBudget).unwrap();
    config.token_budget = Some(crate::config::TokenBudgetConfig::default());
    config.multi_agent_v2.preserve_fork_prefix = false;
    let prepared = fork.prepare(&config).await;
    if case == ExcludedCall {
        let Err(error) = prepared else {
            panic!("accepted a live answer without its original call")
        };
        assert!(
            error
                .to_string()
                .contains("invalid inherited post-compact recovery: boundary_mismatch"),
            "{error}"
        );
        fork.finish().await;
        return;
    }
    let history = prepared.expect("prepare marked child");
    let marker = history
        .get_rollout_items()
        .iter()
        .find_map(|item| match item {
            RolloutItem::Compacted(checkpoint) => checkpoint.post_compact_recovery.as_ref(),
            _ => None,
        })
        .expect("original marker");
    assert_eq!(marker.first_live_item_id.as_ref(), Some(&terminal));
    assert_eq!(marker.boundary_item_id, terminal.as_str());
    let child = fork.start(config, history).await;
    let input = crate::session::rollout_reconstruction::project_forked_recovery_for_test(
        &child.session,
        &window,
    )
    .await;
    assert_stored_fork_application(
        &child,
        &window,
        &terminal,
        (!has_call).then_some("consuming"),
    )
    .await;
    assert!(history_contains_text(&input, "new direction"));
    assert!(!history_contains_text(&input, "discarded direction"));
    assert_eq!(
        history_contains_text(&input, "<post_compact_recovery>"),
        has_call
    );
    let end = input
        .iter()
        .position(|item| item.id() == Some(&terminal))
        .expect("live terminal");
    if has_call {
        assert_eq!(input[end - 1].id(), Some(&question));
        assert!(history_contains_text(
            &input[end - 2..end - 1],
            "saved handoff"
        ));
        assert!(
            matches!(&input[end], ResponseItem::FunctionCallOutput { call_id: Some(id), .. } if id == "question")
        );
    } else {
        assert!(history_contains_text(&input[end..=end], "stable context"));
        assert!(history_contains_text(&input[end - 1..end], "saved handoff"));
        assert_eq!(
            history_contains_text(&input, "separator"),
            case == FinalAnswer
        );
        assert!(!history_contains_text(&input, "<current_time_reminder>"));
    }
    child.shutdown_and_wait().await.unwrap();
    fork.finish().await;
}

// Legacy rebuilds need the complete user preimage. A skipped non-counting turn cannot spend the residual rollback.
#[test_case::test_case(&[3]; "combined cut")]
#[test_case::test_case(&[2, 1]; "split cuts")]
#[tokio::test]
async fn fork_legacy_rollback_restores_counted_turn_attribution(cuts: &[u32]) {
    let mut records = Vec::new();
    for id in ["zero", "first", "nc", "second", "two"] {
        if id == "two" {
            let legacy: CompactedItem = serde_json::from_value(serde_json::json!({
                "message": format!("{}\nlegacy summary", crate::compact::SUMMARY_PREFIX),
            }))
            .unwrap();
            records.push(RolloutItem::Compacted(Box::new(legacy)));
        }
        let root = format!("root-{id}");
        records.push(RolloutItem::EventMsg(EventMsg::TurnStarted(
            TurnStartedEvent {
                turn_attribution: Some(codex_history::TurnAttribution {
                    turn_id: id.into(),
                    turn_trigger: Some("automation".into()),
                    parent_turn_id: None,
                    initiating_agent_path: None,
                    root_turn_id: Some(root.clone()),
                }),
                root_turn_id: Some(root.clone()),
                ..fork_turn_start(id)
            },
        )));
        records.push(rollout_response_item(if id == "nc" {
            assistant_message("non-counting answer", Some(MessagePhase::FinalAnswer))
        } else {
            user_message(id)
        }));
        if id == "two" {
            records.push(RolloutItem::InterAgentCommunication(
                InterAgentCommunication::new(
                    AgentPath::root().join("worker").unwrap(),
                    AgentPath::root(),
                    Vec::new(),
                    "private mail".into(),
                    /*trigger_turn*/ true,
                ),
            ));
        }
        records.push(RolloutItem::EventMsg(EventMsg::TurnComplete(
            TurnCompleteEvent {
                turn_id: id.into(),
                root_turn_id: Some(root),
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )));
    }
    records.extend(cuts.iter().copied().map(fork_rollback));
    let fork = RollbackFork::new(records).await;
    let mut config = fork.harness.config.clone();
    config.features.disable(Feature::TokenBudget).unwrap();
    config.token_budget = None;
    config.prepare_token_budget_for_startup().unwrap();
    config.multi_agent_v2.preserve_fork_prefix = false;
    let history = fork.prepare(&config).await.expect("prepare legacy fork");
    let items = history.get_rollout_items();
    let legacy = items.iter().position(|item| matches!(item, RolloutItem::Compacted(record) if record.replacement_history.is_none())).expect("preserve legacy rebuild");
    let user_text = |item: &ResponseItem| match item {
        ResponseItem::Message { role, content, .. } if role == "user" => match content.as_slice() {
            [ContentItem::InputText { text }] => Some(text.clone()),
            _ => None,
        },
        _ => None,
    };
    assert_eq!(
        items[..legacy]
            .iter()
            .filter_map(|item| match item {
                RolloutItem::ResponseItem(entry) => user_text(&entry.item),
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["zero", "first", "second"]
    );
    assert_eq!(
        items[legacy + 1..]
            .iter()
            .filter_map(|item| match item {
                RolloutItem::EventMsg(EventMsg::ThreadRolledBack(event)) => Some(event.num_turns),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [1]
    );
    let child = fork.start(config, history).await;
    let turn = child.session.new_default_turn().await;
    assert!(!turn.config.features.enabled(Feature::TokenBudget));
    let input = child
        .session
        .clone_history()
        .await
        .for_prompt(
            &turn.model_info().input_modalities,
            child.session.services.image_store.as_ref(),
        )
        .await;
    assert_eq!(
        input.iter().filter_map(user_text).collect::<Vec<_>>(),
        ["zero", "first"]
    );
    assert!(
        !input
            .iter()
            .any(|item| matches!(item, ResponseItem::AgentMessage { .. }))
    );
    assert!(!history_contains_text(&input, "private mail"));
    assert!(!history_contains_text(&input, "non-counting answer"));
    assert_eq!(
        child
            .session
            .recovered_turn_start_options("zero")
            .await
            .root_turn_id
            .as_deref(),
        Some("root-zero")
    );
    assert_eq!(
        child
            .session
            .recovered_turn_start_options("first")
            .await
            .root_turn_id,
        None
    );
    child.shutdown_and_wait().await.unwrap();
    fork.finish().await;
}
