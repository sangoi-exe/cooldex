//! Recovery dependencies and legacy attribution through real child preparation and startup.

use super::*;
use pretty_assertions::assert_eq;

fn ordered(item: ResponseItem, order: u64) -> codex_history::ResponseItemEnvelope {
    codex_history::ResponseItemEnvelope {
        item,
        metadata: Some(codex_history::CodexHarnessMetadata {
            user_input_order: Some(order),
            ..Default::default()
        }),
    }
}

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

#[derive(Clone, Copy, PartialEq)]
enum SuffixPair {
    Raw,
    Crossing,
    Earlier,
    Filtered,
    DiscardedThenReused,
    ReusedAfterCut,
}

#[test_case::test_case(SuffixPair::Raw, "reused"; "raw output loses original call")]
#[test_case::test_case(SuffixPair::Crossing, "reused"; "suffix output loses checkpoint call")]
#[test_case::test_case(SuffixPair::Earlier, "reused"; "earlier raw pair survives")]
#[test_case::test_case(SuffixPair::Filtered, "reused"; "ordinary fork filters both raw entries")]
#[test_case::test_case(SuffixPair::DiscardedThenReused, "reused"; "later cut removes orphan before id reuse")]
#[test_case::test_case(SuffixPair::ReusedAfterCut, "reused"; "second cut removes reused call")]
#[test_case::test_case(SuffixPair::Raw, ""; "raw empty id output loses its call")]
#[test_case::test_case(SuffixPair::Filtered, ""; "ordinary fork filters raw empty id pair")]
#[test_case::test_case(SuffixPair::Earlier, ""; "intact empty id pairs survive")]
#[tokio::test]
async fn fork_checks_original_suffix_pair(case: SuffixPair, provider: &str) {
    use SuffixPair::*;
    let output = |text: &str| ResponseItem::FunctionCallOutput {
        id: Some(ResponseItemId::new("output")),
        call_id: Some(provider.into()),
        name: Some("spawn_agent".into()),
        namespace: None,
        output: FunctionCallOutputPayload::from_text(text.into()),
        internal_chat_message_metadata_passthrough: None,
    };
    let mut checkpoint: CompactedItem = serde_json::from_value(serde_json::json!({
        "message": "base",
        "window_number": 1,
        "window_id": uuid::Uuid::now_v7().to_string(),
    }))
    .unwrap();
    let mut replacement = vec![ordered(user_message("first"), 0)];
    let mut suffix: Vec<codex_history::ResponseItemEnvelope> = Vec::new();
    if matches!(case, Crossing | Earlier) {
        suffix.push(spawn_agent_call(provider).into());
        suffix.push(output("closed").into());
    }
    let (call_order, queued_order) = match case {
        Earlier => (1, 2),
        ReusedAfterCut => (4, 3),
        _ => (2, 1),
    };
    suffix.push(ordered(spawn_agent_call(provider), call_order));
    if case == Crossing {
        replacement.append(&mut suffix);
    }
    checkpoint.replacement_history = Some(replacement);
    let mut records = vec![RolloutItem::Compacted(Box::new(checkpoint))];
    if case == ReusedAfterCut {
        records.extend([
            RolloutItem::ResponseItem(ordered(spawn_agent_call(provider), 2)),
            RolloutItem::ResponseItem(ordered(user_message("previous queue"), 1)),
            fork_rollback(1),
        ]);
    }
    records.extend(suffix.into_iter().map(RolloutItem::ResponseItem));
    records.extend([
        rollout_response_item(output("second")),
        RolloutItem::ResponseItem(ordered(user_message("queued"), queued_order)),
        fork_rollback(1),
    ]);
    if case == DiscardedThenReused {
        records.extend([
            fork_rollback(1),
            rollout_response_item(user_message("fresh")),
            rollout_response_item(spawn_agent_call(provider)),
            rollout_response_item(output("fresh")),
        ]);
    }
    records.push(rollout_response_item(user_message("later")));
    let fork = RollbackFork::new(records).await;
    let mut config = fork.harness.config.clone();
    config.multi_agent_v2.preserve_fork_prefix = case != Filtered;
    let prepared = fork.prepare(&config).await;
    if matches!(case, Raw | Crossing | ReusedAfterCut) {
        let error = prepared.expect_err("accepted an output without its original call");
        assert!(error.to_string().contains("boundary_mismatch"), "{error}");
    } else {
        let history = prepared.expect("no surviving orphan");
        let pair_items = history
            .get_rollout_items()
            .iter()
            .filter_map(|item| match item {
                RolloutItem::ResponseItem(entry) => match &entry.item {
                    ResponseItem::FunctionCall { call_id, .. } if call_id == provider => {
                        Some("call")
                    }
                    ResponseItem::FunctionCallOutput {
                        call_id: Some(id),
                        output,
                        ..
                    } if id == provider => output.text_content(),
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>();
        let expected: &[&str] = match case {
            Earlier => &["call", "closed", "call", "second"],
            Filtered => &[],
            DiscardedThenReused => &["call", "fresh"],
            _ => unreachable!(),
        };
        assert_eq!(pair_items, expected);
    }
    fork.finish().await;
}

fn attributed_turn(id: &str) -> (RolloutItem, RolloutItem) {
    let root = format!("root-{id}");
    (
        RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
            turn_attribution: Some(codex_history::TurnAttribution {
                turn_id: id.into(),
                turn_trigger: Some("automation".into()),
                parent_turn_id: None,
                initiating_agent_path: None,
                root_turn_id: Some(root.clone()),
            }),
            root_turn_id: Some(root.clone()),
            ..fork_turn_start(id)
        })),
        RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
            turn_id: id.into(),
            root_turn_id: Some(root),
            started_at: None,
            last_agent_message: None,
            error: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        })),
    )
}

fn user_text(item: &ResponseItem) -> Option<&str> {
    let ResponseItem::Message { role, content, .. } = item else {
        return None;
    };
    match content.as_slice() {
        [ContentItem::InputText { text }] if role == "user" => Some(text),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum LegacyProjection {
    Attribution,
    Mixed,
    Masked,
    Unattributed,
    OlderBase,
    MixedWithBase,
    SameBase,
    Applied,
    DuplicateApplied,
    Superseded,
    HiddenMalformed,
    Rebound,
    AssistantRebound,
    UnchangedUserRebound,
    UnchangedAssistantRebound,
    ConsumedPrefix,
    ZeroResidual,
}

impl LegacyProjection {
    fn unchanged_cut(self) -> bool {
        matches!(
            self,
            Self::UnchangedUserRebound | Self::UnchangedAssistantRebound | Self::ConsumedPrefix
        )
    }

    fn rebound(self) -> bool {
        self.unchanged_cut() || matches!(self, Self::Rebound | Self::AssistantRebound)
    }
}

fn legacy_summary() -> RolloutItem {
    let legacy = serde_json::from_value(serde_json::json!({
        "message": format!("{}\nlegacy summary", crate::compact::SUMMARY_PREFIX),
    }))
    .unwrap();
    RolloutItem::Compacted(Box::new(legacy))
}

fn private_mail(id: &str) -> ResponseItem {
    InterAgentCommunication::new(
        AgentPath::root().join("worker").unwrap(),
        AgentPath::root(),
        Vec::new(),
        format!("private mail {id}"),
        /*trigger_turn*/ true,
    )
    .to_model_input_item()
}

fn mark_legacy_base(
    base: &mut CompactedItem,
    case: LegacyProjection,
    window: &str,
    z_id: &ResponseItemId,
    terminal: &ResponseItemId,
) {
    let predecessor = uuid::Uuid::now_v7().to_string();
    let saved_note = (case.rebound() && case != LegacyProjection::ConsumedPrefix)
        || case == LegacyProjection::ZeroResidual;
    base.window_number = Some(1);
    base.first_window_id = Some(predecessor.clone());
    base.previous_window_id = Some(predecessor);
    base.window_id = Some(window.into());
    base.post_compact_recovery = Some(codex_history::PostCompactRecoveryMarker {
        boundary_item_id: if case == LegacyProjection::HiddenMalformed {
            String::new()
        } else {
            terminal.to_string()
        },
        first_live_item_id: None,
        after_replacement: false,
        handoff_preparation: if saved_note {
            codex_history::HandoffPreparation::Available
        } else {
            codex_history::HandoffPreparation::RequestFailed
        },
        handoff_text: saved_note.then(|| "inherited legacy reminder".into()),
    });
    let mut z = user_message("z");
    z.set_id(Some(z_id.clone()));
    let mut replacement = vec![z.into()];
    if matches!(
        case,
        LegacyProjection::AssistantRebound | LegacyProjection::UnchangedAssistantRebound
    ) {
        let mut answer = assistant_message("historical answer", Some(MessagePhase::FinalAnswer));
        answer.set_id(Some(ResponseItemId::new("msg")));
        replacement.push(answer.into());
    }
    if case.rebound() {
        let mut removed = if case.unchanged_cut() {
            ContextualUserFragment::into(crate::context::CurrentTimeReminder::new(
                chrono::DateTime::UNIX_EPOCH,
            ))
        } else {
            private_mail("z")
        };
        removed.set_id(Some(terminal.clone()));
        replacement.push(removed.into());
    }
    base.replacement_history = Some(replacement);
}

#[test_case::test_case(LegacyProjection::Attribution; "mail only debtor cannot transfer debt")]
#[test_case::test_case(LegacyProjection::Mixed; "mixed debtor retains a counting user")]
#[test_case::test_case(LegacyProjection::Masked; "newer attribution masks missing base")]
#[test_case::test_case(LegacyProjection::Unattributed; "absent attribution masks missing base")]
#[test_case::test_case(LegacyProjection::OlderBase; "older physical base cannot replace selected base")]
#[test_case::test_case(LegacyProjection::MixedWithBase; "mixed debtor preserves selected base")]
#[test_case::test_case(LegacyProjection::SameBase; "mail only debtor leaves effective base unchanged")]
#[test_case::test_case(LegacyProjection::Applied; "residual debit cannot undo consumed boundary")]
#[test_case::test_case(LegacyProjection::DuplicateApplied; "one surviving application still consumes without a note")]
#[test_case::test_case(LegacyProjection::Superseded; "residual debit cannot reactivate superseded marker")]
#[test_case::test_case(LegacyProjection::HiddenMalformed; "residual debit exposes malformed marker")]
#[test_case::test_case(LegacyProjection::Rebound; "mixed debtor keeps consumed rebound marker")]
#[test_case::test_case(LegacyProjection::AssistantRebound; "legacy rebuild loses rebound assistant boundary")]
#[test_case::test_case(LegacyProjection::UnchangedUserRebound; "unchanged cut keeps rebound user boundary")]
#[test_case::test_case(LegacyProjection::UnchangedAssistantRebound; "unchanged cut loses rebound assistant boundary")]
#[test_case::test_case(LegacyProjection::ConsumedPrefix; "unchanged cut loses consumed proof owner without a note")]
#[test_case::test_case(LegacyProjection::ZeroResidual; "zero residual summary cannot deactivate pending recovery")]
#[tokio::test]
async fn fork_checks_sanitized_legacy_debtor(case: LegacyProjection) {
    use LegacyProjection::*;
    let rebound = case.rebound();
    let mixed = rebound || matches!(case, Mixed | MixedWithBase);
    let marked = rebound
        || matches!(
            case,
            Applied | DuplicateApplied | Superseded | HiddenMalformed | ZeroResidual
        );
    let newer = marked || matches!(case, Masked | OlderBase | MixedWithBase | SameBase);
    let window = uuid::Uuid::now_v7().to_string();
    let z_id = ResponseItemId::new("msg");
    let terminal = if case.unchanged_cut() {
        ResponseItemId::new("msg")
    } else if rebound {
        ResponseItemId::new("am")
    } else {
        z_id.clone()
    };
    let mut records = Vec::new();
    let turns: &[&str] = if case == ConsumedPrefix {
        // The copied prefix starts mid-turn. Only the companion context owns this proof.
        let mut base = serde_json::from_value(serde_json::json!({
            "message": "physical",
            "resume_metadata": {"last_started_turn_id": "z"},
        }))
        .unwrap();
        mark_legacy_base(&mut base, case, &window, &z_id, &terminal);
        let context = serde_json::from_value(serde_json::json!({
            "turn_id": "z",
            "cwd": std::env::current_dir().unwrap(),
            "approval_policy": "never",
            "sandbox_policy": {"type": "read-only"},
            "model": "gpt-5",
        }))
        .unwrap();
        records.extend([
            RolloutItem::Compacted(Box::new(base)),
            RolloutItem::WorldState(WorldStateItem::full(Default::default())),
            RolloutItem::TurnContext(context),
            RolloutItem::PostCompactRecoveryApplied(
                codex_history::PostCompactRecoveryAppliedItem {
                    compaction_window_id: window.clone(),
                    boundary_item_id: terminal.to_string(),
                    turn_id: "z".into(),
                    payload_kind: codex_history::PostCompactRecoveryPayloadKind::RecoveryOnly,
                },
            ),
        ]);
        &["b", "t"]
    } else if case == ZeroResidual {
        &["z", "b"]
    } else {
        &["z", "a", "b", "t"]
    };
    for &id in turns {
        if id == "t" {
            records.push(legacy_summary());
        }
        let (mut start, complete) = attributed_turn(id);
        if case == Unattributed {
            start = RolloutItem::EventMsg(EventMsg::TurnStarted(fork_turn_start(id)));
        }
        records.push(start);
        if matches!(id, "z" | "a") || (id == "b" && mixed) || (id == "t" && case.unchanged_cut()) {
            records.push(rollout_response_item(user_message(id)));
        }
        if (id == "z" && (marked || matches!(case, OlderBase | MixedWithBase | SameBase)))
            || (id == "a" && matches!(case, Masked | Unattributed | OlderBase | MixedWithBase))
        {
            // Markerless replacements lack window IDs. A's preimage omits Z.
            let mut base: CompactedItem = serde_json::from_value(serde_json::json!({
                "message": "physical",
            }))
            .unwrap();
            if marked {
                mark_legacy_base(&mut base, case, &window, &z_id, &terminal);
            } else {
                base.replacement_history = Some(vec![user_message(id).into()]);
            }
            records.push(RolloutItem::Compacted(Box::new(base)));
        }
        if (id == "a" && (case == Applied || rebound))
            || (matches!(id, "z" | "a") && case == DuplicateApplied)
        {
            records.push(RolloutItem::PostCompactRecoveryApplied(
                codex_history::PostCompactRecoveryAppliedItem {
                    compaction_window_id: window.clone(),
                    boundary_item_id: terminal.to_string(),
                    turn_id: id.into(),
                    payload_kind: if rebound {
                        codex_history::PostCompactRecoveryPayloadKind::HandoffAndRecovery
                    } else {
                        codex_history::PostCompactRecoveryPayloadKind::RecoveryOnly
                    },
                },
            ));
        }
        if (id == "a" && matches!(case, Superseded | HiddenMalformed))
            || (id == "b" && case == ZeroResidual)
        {
            records.push(legacy_summary());
        }
        if matches!(id, "b" | "t") && !case.unchanged_cut() {
            records.extend([
                RolloutItem::InterAgentCommunicationMetadata { trigger_turn: true },
                rollout_response_item(private_mail(id)),
            ]);
        }
        records.push(complete);
    }
    records.push(fork_rollback(if case == ZeroResidual { 1 } else { 2 }));
    if newer {
        records.push(attributed_turn("u").0);
    }
    let fork = RollbackFork::new(records).await;
    let mut config = fork.harness.config.clone();
    config.features.disable(Feature::TokenBudget).unwrap();
    config.token_budget = None;
    config.prepare_token_budget_for_startup().unwrap();
    let prepared = fork.prepare(&config).await;
    if matches!(
        case,
        Mixed | MixedWithBase | Rebound | UnchangedUserRebound | SameBase | DuplicateApplied
    ) {
        let history = prepared.expect("unchanged legacy selection");
        assert!(!history.get_rollout_items().iter().any(|item| matches!(
            item,
            RolloutItem::InterAgentCommunicationMetadata { .. }
                | RolloutItem::ResponseItem(codex_history::ResponseItemEnvelope {
                    item: ResponseItem::AgentMessage { .. },
                    ..
                })
        )));
        if rebound {
            assert!(history.get_rollout_items().iter().any(|item| matches!(item,
                RolloutItem::PostCompactRecoveryApplied(proof) if proof.boundary_item_id == z_id.as_str() && proof.turn_id == "a"
            )));
        }
        let child = fork.start(config, history).await;
        let latest = if newer { "u" } else { "a" };
        assert_eq!(
            child
                .session
                .recovered_turn_start_options(latest)
                .await
                .root_turn_id,
            Some(format!("root-{latest}"))
        );
        if newer {
            let turn = child.session.new_default_turn().await;
            let mut input = child
                .session
                .clone_history()
                .await
                .for_prompt(
                    &turn.model_info().input_modalities,
                    child.session.services.image_store.as_ref(),
                )
                .await;
            let users = input.iter().filter_map(user_text).collect::<Vec<_>>();
            if rebound {
                assert_eq!(users, ["z", "a"]);
                crate::session::rollout_reconstruction::prepare_consumed_recovery_for_test(
                    &child.session,
                    &mut input,
                )
                .await;
                assert!(history_contains_text(&input, "inherited legacy reminder"));
                assert!(!history_contains_text(&input, "<post_compact_recovery>"));
            } else {
                assert_eq!(
                    users,
                    [if matches!(case, SameBase | DuplicateApplied) {
                        "z"
                    } else {
                        "a"
                    }]
                );
                if case == DuplicateApplied {
                    crate::session::rollout_reconstruction::prepare_consumed_recovery_for_test(
                        &child.session,
                        &mut input,
                    )
                    .await;
                    assert!(!history_contains_text(&input, "<post_compact_recovery>"));
                }
            }
        }
        child.shutdown_and_wait().await.unwrap();
    } else {
        let error = prepared.expect_err("accepted a changed legacy selection");
        let failure = match case {
            HiddenMalformed => "malformed_marker",
            ConsumedPrefix => "malformed_application_proof",
            _ => "boundary_mismatch",
        };
        assert!(error.to_string().contains(failure), "{error}");
    }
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
            records.push(legacy_summary());
        }
        let (start, complete) = attributed_turn(id);
        records.push(start);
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
        records.push(complete);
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
