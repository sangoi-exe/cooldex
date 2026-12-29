// Merge-safety anchor: pre-compaction synthesis tests keep the handoff operation
// isolated from live history, normal continuation state, and recovery-state mutation.
use super::*;
use crate::ResponseStream;
use crate::client_common::ResponseEvent;
use crate::compact::CompactedHistoryMetadata;
use crate::context::ContextualUserFragment;
use crate::context::PostCompactRecoveryContext;
use crate::session::pre_compact_handoff_input_snapshot_from_parts;
use crate::session::tests::make_session_and_context;
use crate::session::tests::make_session_and_context_with_auth_and_config_and_rx;
use crate::state::PostCompactRecoveryIdentity;
use crate::state::PostCompactRecoveryRuntimeState;
use codex_history::HandoffPreparation;
use codex_login::CodexAuth;
use codex_protocol::ResponseItemId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn message(id: Option<ResponseItemId>, role: &str, text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id,
        role: role.to_string(),
        content: vec![ContentItem::InputText {
            text: text.to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn output_message(role: &str, text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: role.to_string(),
        content: vec![ContentItem::OutputText {
            text: text.to_string(),
            annotations: None,
            logprobs: None,
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn assistant_message(text: &str) -> ResponseItem {
    output_message("assistant", text)
}

fn reasoning_item() -> ResponseItem {
    ResponseItem::Reasoning {
        id: None,
        summary: Vec::new(),
        content: None,
        encrypted_content: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn response_stream(events: Vec<Result<ResponseEvent, CodexErr>>) -> ResponseStream {
    let (tx, rx) = mpsc::channel(events.len().max(1));
    for event in events {
        tx.try_send(crate::client_common::MappedResponseEvent::Event(event))
            .expect("response stream test channel should have capacity");
    }
    drop(tx);
    ResponseStream {
        rx_event: rx,
        interrupt: None,
        consumer_dropped: CancellationToken::new(),
    }
}

fn completed() -> ResponseEvent {
    ResponseEvent::Completed {
        response_id: "resp-handoff".to_string(),
        token_usage: None,
        usage_metadata: None,
        end_turn: Some(true),
        interrupted: false,
    }
}

#[tokio::test]
async fn snapshot_preserves_admitted_history_base_instructions_and_source_identity() {
    let (session, turn_context, _events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        |config| config.base_instructions = Some("current base sentinel".to_string()),
    )
    .await;
    session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[message(None, "user", "pre-compaction history sentinel")],
        )
        .await;

    session
        .record_user_goal_update(crate::context::UserGoalUpdate::Set {
            objective: Some("captured goal".to_string()),
            status: None,
        })
        .await
        .expect("record captured goal");
    let step_context =
        crate::session::step_context::StepContext::for_test(Arc::clone(&turn_context));
    let settings = PreCompactHandoffSettings::from_step_context(&step_context);
    let source = PreCompactHandoffSource::from_snapshot(
        session
            .snapshot_pre_compact_handoff_input(&settings)
            .await
            .expect("snapshot")
            .0,
        settings,
    );

    assert_eq!(source.base_instructions.text, "current base sentinel");
    assert!(source.input.iter().any(|item| {
        matches!(item, ResponseItem::Message { role, content, .. }
        if role == "user" && content.iter().any(|content| {
            matches!(content, ContentItem::InputText { text }
                if text == "pre-compaction history sentinel")
        }))
    }));
    assert!(!source.input.iter().any(|item| {
        matches!(item, ResponseItem::Message { content, .. }
        if content.iter().any(|content| {
            matches!(content, ContentItem::InputText { text }
                if text == "unadmitted incoming input")
        }))
    }));
    assert_eq!(
        source.current_late_goal_ids(&session).await.unwrap(),
        Some(Vec::new())
    );

    session
        .record_user_goal_update(crate::context::UserGoalUpdate::Clear)
        .await
        .expect("record appended native goal update");
    let history = session.clone_history().await;
    let late_id = history.raw_items().last().unwrap().id().unwrap().clone();
    assert_eq!(
        source.current_late_goal_ids(&session).await.unwrap(),
        Some(vec![late_id])
    );

    session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[message(None, "user", "newly admitted input")],
        )
        .await;
    assert_eq!(source.current_late_goal_ids(&session).await.unwrap(), None);
}

#[tokio::test]
async fn cached_recovery_packet_is_read_only_overlay_at_the_existing_boundary() {
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: "window-handoff".to_string(),
        boundary_item_id: "msg-boundary-handoff".to_string(),
        live_start_item_id: None,
        after_replacement: false,
    };
    let input = vec![message(
        Some(ResponseItemId::from_server(
            identity.boundary_item_id.clone(),
        )),
        "user",
        "recovery boundary",
    )];
    let packet = crate::context::PostCompactRecoveryContext::new(
        &identity.compaction_window_id,
        &identity.boundary_item_id,
        None,
    )
    .expect("recovery packet");
    let mut state = PostCompactRecoveryRuntimeState::pending(identity.clone(), None);
    state
        .cache_packet(&identity, packet.clone())
        .expect("cache packet");
    let recovery_packet = state
        .projection_snapshot()
        .expect("cached recovery packet snapshot");
    let snapshot = pre_compact_handoff_input_snapshot_from_parts(
        input,
        BaseInstructions {
            text: "base instructions".to_string(),
            provenance: None,
        },
        recovery_packet,
    )
    .expect("snapshot with cached recovery overlay");
    let boundary_index = snapshot
        .input
        .iter()
        .position(|item| {
            item.id()
                .is_some_and(|id| id.as_str() == identity.boundary_item_id)
        })
        .expect("boundary in snapshot");
    let ResponseItem::Message { role, content, .. } = &snapshot.input[boundary_index + 1] else {
        panic!("recovery boundary must be inserted immediately after a non-tool boundary");
    };
    assert_eq!(role, "developer");
    assert!(content.iter().any(|content| {
        matches!(content, ContentItem::InputText { text }
            if crate::context::PostCompactRecoveryContext::matches_text(text))
    }));

    assert_eq!(state.pending_identity(), Some(&identity));
    assert_eq!(
        state.projection_snapshot().expect("matching packet read"),
        Some((
            identity,
            crate::context::RecoveryProjection::Pending(packet)
        ))
    );
}

#[tokio::test]
async fn history_owned_base_instructions_are_not_duplicated_in_handoff_prompt() {
    let (_, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let settings = PreCompactHandoffSettings::from_step_context(&step);
    let mut declaration = ContextualUserFragment::into(crate::context::BaseInstructionsFragment(
        "history-owned base sentinel".to_string(),
    ));
    let id = ResponseItemId::new("base");
    declaration.set_id(Some(id.clone()));
    let mut snapshot = pre_compact_handoff_input_snapshot_from_parts(
        vec![declaration.clone()],
        BaseInstructions {
            text: "top-level base sentinel".to_string(),
            provenance: None,
        },
        None,
    )
    .expect("history-owned declaration should remain model-visible");

    let source = PreCompactHandoffSource::from_snapshot(snapshot.clone(), settings.clone());
    let included = source.synthesis_prompt().unwrap();
    assert_eq!(included.input[0], declaration);
    assert!(included.base_instructions.text.is_empty());
    assert_eq!(included.base_instructions.provenance, None);

    snapshot.undispatched =
        Some(UndispatchedBoundary::new(&[declaration.clone().into()], id).unwrap());
    let source = PreCompactHandoffSource::from_snapshot(snapshot, settings);
    let excluded = source.synthesis_prompt().unwrap();
    assert!(!excluded.input.contains(&declaration));
    assert_eq!(excluded.base_instructions.text, "top-level base sentinel");
}

#[tokio::test]
async fn pending_identity_without_cached_packet_neither_loads_recall_nor_mutates_state() {
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: "window-missing-packet".to_string(),
        boundary_item_id: "msg-boundary-missing-packet".to_string(),
        live_start_item_id: None,
        after_replacement: false,
    };
    let state = PostCompactRecoveryRuntimeState::pending(identity.clone(), None);
    let state_before = state.clone();
    let snapshot = pre_compact_handoff_input_snapshot_from_parts(
        vec![message(
            Some(ResponseItemId::from_server(
                identity.boundary_item_id.clone(),
            )),
            "user",
            "recovery boundary",
        )],
        BaseInstructions {
            text: "base instructions".to_string(),
            provenance: None,
        },
        state
            .projection_snapshot()
            .expect("missing packet must remain a pure read"),
    )
    .expect("missing cached packet must not fail snapshot");
    assert!(!snapshot.input.iter().any(|item| {
        matches!(item, ResponseItem::Message { content, .. }
        if content.iter().any(|content| {
            matches!(content, ContentItem::InputText { text }
                if crate::context::PostCompactRecoveryContext::matches_text(text))
        }))
    }));

    assert_eq!(state, state_before);
    assert_eq!(state.pending_identity(), Some(&identity));
    assert_eq!(
        state.projection_snapshot().expect("matching packet read"),
        None
    );
}

#[test]
fn synthesis_sees_one_reminder_before_the_live_suffix_even_when_cold_or_applied() {
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: "window-id".to_string(),
        boundary_item_id: "live-steering".to_string(),
        live_start_item_id: None,
        after_replacement: false,
    };
    let summary =
        ContextualUserFragment::into(crate::context::CompactionSummary::new("checkpoint"));
    let steering = message(
        Some(ResponseItemId::from_server(
            identity.boundary_item_id.clone(),
        )),
        "user",
        "new direction",
    );
    let input = vec![
        message(None, "user", "answered question"),
        summary.clone(),
        steering.clone(),
    ];
    let mut state =
        PostCompactRecoveryRuntimeState::pending(identity.clone(), Some("active work".to_string()));
    let snapshot = |state: &PostCompactRecoveryRuntimeState| {
        pre_compact_handoff_input_snapshot_from_parts(
            input.clone(),
            BaseInstructions {
                text: "base".to_string(),
                provenance: None,
            },
            state.projection_snapshot().unwrap(),
        )
        .unwrap()
        .input
    };
    let cold = snapshot(&state);
    assert_eq!(cold.len(), 3);
    assert_eq!(cold[0], summary);
    assert!(
        matches!(&cold[1], ResponseItem::Message { role, content, .. }
        if role == "user" && matches!(content.as_slice(), [ContentItem::InputText { text }]
            if text.contains("continuation_note") && text.contains("active work")))
    );
    assert_eq!(cold[2], steering);
    assert_eq!(state.pending_identity(), Some(&identity));

    let packet = PostCompactRecoveryContext::new(
        &identity.compaction_window_id,
        &identity.boundary_item_id,
        Some("active work"),
    )
    .unwrap();
    state.cache_packet(&identity, packet).unwrap();
    let prepared = snapshot(&state);
    assert_eq!(prepared.len(), 4);
    assert!(matches!(&prepared[1], ResponseItem::Message { role, .. } if role == "developer"));
    assert_eq!(&prepared[2..], &cold[1..]);
    let proof = state
        .application_for_sampling_success(&identity, "accepted-tool")
        .unwrap();
    state.clear_after_application(&proof).unwrap();
    assert_eq!(snapshot(&state), cold);
    assert!(
        state
            .application_for_sampling_success(&identity, "again")
            .is_err()
    );
}

#[test]
fn handoff_outcomes_expose_content_free_persisted_preparation() {
    let preparations = [
        PreCompactHandoffOutcome::Available("operation-local handoff".to_string()),
        PreCompactHandoffOutcome::Unavailable(PreCompactHandoffFailure::RequestFailed),
        PreCompactHandoffOutcome::Unavailable(PreCompactHandoffFailure::ContextWindowExceeded),
        PreCompactHandoffOutcome::Unavailable(PreCompactHandoffFailure::UnexpectedOutput),
        PreCompactHandoffOutcome::Unavailable(PreCompactHandoffFailure::EmptyOutput),
        PreCompactHandoffOutcome::Unavailable(PreCompactHandoffFailure::StreamEnded),
        PreCompactHandoffOutcome::NotAttempted,
    ]
    .iter()
    .map(super::PreCompactHandoffOutcome::handoff_preparation)
    .collect::<Vec<_>>();

    assert_eq!(
        preparations,
        vec![
            HandoffPreparation::Available,
            HandoffPreparation::RequestFailed,
            HandoffPreparation::ContextWindowExceeded,
            HandoffPreparation::UnexpectedOutput,
            HandoffPreparation::EmptyOutput,
            HandoffPreparation::StreamEnded,
            HandoffPreparation::NotAttempted,
        ]
    );
}

#[tokio::test]
async fn repeated_budget_rollover_projects_recovery_before_excluding_unsent_input() {
    let (_, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let settings = PreCompactHandoffSettings::from_step_context(&step);
    let unsent = ResponseItemId::from_server("unsent".to_string());
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: "budget-window".to_string(),
        boundary_item_id: "later-steer".to_string(),
        live_start_item_id: Some(unsent.clone()),
        after_replacement: false,
    };
    let caption = message(Some(unsent.clone()), "user", "unsent caption");
    let steer = message(
        Some(ResponseItemId::from_server(
            identity.boundary_item_id.clone(),
        )),
        "user",
        "later direction",
    );
    for note in [None, Some("ongoing work")] {
        let packet = PostCompactRecoveryContext::new(
            &identity.compaction_window_id,
            &identity.boundary_item_id,
            note,
        )
        .unwrap();
        let state = PostCompactRecoveryRuntimeState::pending_with_packet(identity.clone(), packet);
        let mut snapshot = pre_compact_handoff_input_snapshot_from_parts(
            vec![caption.clone(), steer.clone()],
            BaseInstructions::default(),
            state.projection_snapshot().unwrap(),
        )
        .unwrap();
        assert!(
            matches!(&snapshot.input[0], ResponseItem::Message { role, .. } if role == "developer")
        );
        let live_start = if note.is_some() {
            assert!(
                matches!(&snapshot.input[1], ResponseItem::Message { role, content, .. } if role == "user" && matches!(content.as_slice(), [ContentItem::InputText { text }] if text.contains("ongoing work")))
            );
            2
        } else {
            1
        };
        assert_eq!(
            &snapshot.input[live_start..],
            &[caption.clone(), steer.clone()]
        );
        snapshot.undispatched = Some(
            UndispatchedBoundary::new(
                &[caption.clone().into(), steer.clone().into()],
                unsent.clone(),
            )
            .unwrap(),
        );
        let source = PreCompactHandoffSource::from_snapshot(snapshot, settings.clone());
        let prompt = source.synthesis_prompt().unwrap();
        assert_eq!(prompt.input.len(), live_start + 1);
        assert_eq!(&prompt.input[..live_start], &source.input[..live_start]);
        assert!(!prompt.input.contains(&caption));
        assert!(!prompt.input.contains(&steer));
    }
}

#[tokio::test]
async fn repeated_rollover_excludes_the_restored_call_of_the_first_live_output() {
    let (_, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let settings = PreCompactHandoffSettings::from_step_context(&step);
    let call: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "custom_tool_call", "id": "call", "call_id": "cell", "name": "exec", "input": "work"
    }))
    .unwrap();
    let output: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "custom_tool_call_output", "id": "notification", "call_id": "cell", "output": "delayed"
    })).unwrap();
    let boundary = UndispatchedBoundary::new(
        &[call.clone().into(), output.clone().into()],
        output.id().unwrap().clone(),
    )
    .unwrap();
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: "budget-window".into(),
        boundary_item_id: "notification".into(),
        live_start_item_id: Some(boundary.start_id.clone()),
        after_replacement: false,
    };
    let packet = PostCompactRecoveryContext::new(
        &identity.compaction_window_id,
        &identity.boundary_item_id,
        None,
    )
    .unwrap();
    let state = PostCompactRecoveryRuntimeState::pending_with_packet(identity, packet);
    let mut snapshot = pre_compact_handoff_input_snapshot_from_parts(
        vec![call.clone(), output.clone()],
        BaseInstructions::default(),
        state.projection_snapshot().unwrap(),
    )
    .unwrap();
    snapshot.undispatched = Some(boundary);
    assert_eq!(&snapshot.input[1..], &[call, output]);
    let source = PreCompactHandoffSource::from_snapshot(snapshot, settings);
    let prompt = source.synthesis_prompt().unwrap();
    assert_eq!(prompt.input.len(), 2);
    assert_eq!(prompt.input[0], source.input[0]);
    assert!(matches!(&prompt.input[1], ResponseItem::Message {role, ..} if role == "developer"));
}

#[tokio::test]
async fn overlapping_execs_and_answer_share_the_cut_through_installation_and_replay() {
    use crate::rollout::recorder::RolloutRecorder;
    use crate::session::rollout_reconstruction::identity_from_compaction;
    use crate::session::tests::attach_thread_persistence;
    use codex_history::RolloutItem;
    use serde_json::json;

    let (mut session, turn) = make_session_and_context().await;
    let path = attach_thread_persistence(&mut session).await;
    let step = StepContext::for_test(Arc::new(turn));
    let settings = PreCompactHandoffSettings::from_step_context(&step);
    let item = |value| ResponseItemEnvelope::new(serde_json::from_value(value).unwrap());
    let call = |id| {
        item(json!({
            "type": "custom_tool_call", "id": id, "call_id": "x", "name": "exec", "input": id
        }))
    };
    let output = |source: &ResponseItemEnvelope, id| {
        let mut entry = item(json!({
            "type": "custom_tool_call_output", "id": id, "call_id": "x", "name": "exec", "output": id
        }));
        entry.metadata.get_or_insert_default().exec_source_item_id = source.id().cloned();
        entry
    };
    let first = call("first");
    let second = call("second");
    let first_result = output(&first, "result-a");
    let second_result = output(&second, "result-b");
    let question = item(json!({
        "type":"function_call", "id":"question", "call_id":"h", "name":"request_user_input", "arguments":"{}"
    }));
    let answer = item(json!({
        "type":"function_call_output", "id":"answer", "call_id":"h", "output":"continue"
    }));
    let answer_id = answer.id().unwrap().clone();
    let model = &step.settings.model_info;
    session
        .record_annotated_conversation_items(
            &step.turn,
            model,
            vec![first, question, second, first_result],
        )
        .await;
    session
        .record_continuation_items(&step.turn, model, vec![answer])
        .await;
    session
        .record_annotated_conversation_items(&step.turn, model, vec![second_result])
        .await;

    let original = session.clone_history().await;
    assert!(
        original
            .compaction_prefix(Some(&answer_id))
            .unwrap()
            .is_empty()
    );
    let source = PreCompactHandoffSource::from_snapshot(
        session
            .snapshot_pre_compact_handoff_input(&settings)
            .await
            .unwrap()
            .0,
        settings.clone(),
    );
    assert_eq!(source.synthesis_prompt().unwrap().input.len(), 1);
    let prepared = PreparedPreCompactHandoff {
        source,
        outcome: PreCompactHandoffOutcome::NotAttempted,
    };
    let (window_number, window_ids) = session.prepare_auto_compact_window().await;
    session
        .replace_compacted_history(
            Vec::new(),
            step.to_turn_context_item(),
            crate::context::world_state::WorldStateSnapshot::default(),
            CompactedHistoryMetadata {
                message: String::new(),
                window_number,
                window_ids,
                compaction_response_id: None,
                reviewer_compaction_hash: None,
            }
            .with_prepared_handoff(prepared),
        )
        .await
        .unwrap();
    let expected = original.raw_items().cloned().collect::<Vec<_>>();
    let (installed, _) = session
        .snapshot_pre_compact_handoff_input(&settings)
        .await
        .unwrap();
    assert!(installed.input[0].id().unwrap().ends_with("-recovery"));
    assert_eq!(&installed.input[1..], expected.as_slice());

    session.flush_rollout().await.unwrap();
    let (records, _, _) = RolloutRecorder::load_rollout_items(&path).await.unwrap();
    let saved = records
        .iter()
        .find_map(|item| match item {
            RolloutItem::Compacted(record) => Some(record),
            _ => None,
        })
        .unwrap();
    let marker = saved.post_compact_recovery.as_ref().unwrap();
    assert_eq!(marker.first_live_item_id.as_ref(), Some(&answer_id));
    let replay = identity_from_compaction(saved).unwrap();
    assert_eq!(replay.live_start_item_id.as_ref(), expected[0].id());
}

#[tokio::test]
async fn handoff_validates_changes_to_excluded_unsent_input() {
    let (session, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let settings = PreCompactHandoffSettings::from_step_context(&step);
    let id = ResponseItemId::from_server("admitted".to_string());
    let original = message(Some(id.clone()), "user", "original caption");
    session
        .record_continuation_items(&step.turn, &step.settings.model_info, vec![original.into()])
        .await;
    let source = PreCompactHandoffSource::from_snapshot(
        session
            .snapshot_pre_compact_handoff_input(&settings)
            .await
            .unwrap()
            .0,
        settings,
    );
    assert_eq!(
        source.current_late_goal_ids(&session).await.unwrap(),
        Some(Vec::new())
    );
    assert_eq!(source.undispatched.as_ref().unwrap().first_id, id);
    assert!(
        !source
            .synthesis_prompt()
            .unwrap()
            .input
            .iter()
            .any(|item| item.id() == Some(&id))
    );
    session.replace_history(Vec::new(), None).await;
    session
        .record_continuation_items(
            &step.turn,
            &step.settings.model_info,
            vec![message(Some(id), "user", "changed caption").into()],
        )
        .await;
    assert_eq!(source.current_late_goal_ids(&session).await.unwrap(), None);
}

#[tokio::test]
async fn synthesis_prompt_is_tool_free_without_output_token_limit_and_uses_frozen_settings() {
    let (session, mut turn_context) = make_session_and_context().await;
    turn_context.cyber_access_program = Some(CyberAccessProgram::DaybreakBlue);
    let turn_context = Arc::new(turn_context);
    let step_context =
        crate::session::step_context::StepContext::for_test(Arc::clone(&turn_context));
    let settings = PreCompactHandoffSettings::from_step_context(&step_context);
    let source = PreCompactHandoffSource::from_snapshot(
        session
            .snapshot_pre_compact_handoff_input(&settings)
            .await
            .expect("snapshot")
            .0,
        settings.clone(),
    );
    let prompt = source.synthesis_prompt().expect("synthesis prompt");

    assert!(prompt.tools.is_empty());
    assert!(!prompt.parallel_tool_calls);
    assert_eq!(prompt.max_output_tokens, None);
    assert_eq!(
        settings.cyber_access_program,
        Some(CyberAccessProgram::DaybreakBlue)
    );
    assert_eq!(
        prompt.cyber_access_program,
        Some(CyberAccessProgram::DaybreakBlue)
    );
    assert_eq!(source.settings, settings);
    assert!(prompt.input.last().is_some_and(|item| {
        matches!(item, ResponseItem::Message { role, content, .. }
        if role == "developer" && content.iter().any(|content| {
            matches!(content, ContentItem::InputText { text }
                if text == PRE_COMPACT_HANDOFF_INSTRUCTIONS)
        }))
    }));
    let metadata = session
        .responses_metadata(
            &step_context,
            crate::responses_metadata::CodexResponsesRequestKind::PreCompactHandoff,
        )
        .await;
    let metadata: serde_json::Value =
        serde_json::from_str(&metadata.turn_metadata_json().expect("request metadata"))
            .expect("metadata JSON");
    assert_eq!(
        metadata["request_kind"].as_str(),
        Some("pre_compact_handoff")
    );
}

#[tokio::test]
async fn collector_combines_assistant_text_after_genuine_nonfinal_completion() {
    let result = collect_handoff_response(
        response_stream(vec![
            Ok(ResponseEvent::OutputItemDone(assistant_message("first "))),
            Ok(ResponseEvent::OutputItemDone(assistant_message("second"))),
            Ok(ResponseEvent::Completed {
                response_id: "resp-handoff".to_string(),
                token_usage: None,
                usage_metadata: None,
                end_turn: Some(false),
                interrupted: false,
            }),
        ]),
        &CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("collector transport");

    assert_eq!(result, Ok("first second".to_string()));
}

#[tokio::test]
async fn collector_accepts_completed_assistant_text_above_removed_carrier_threshold() {
    let handoff = vec!["word"; 1_201].join(" ");
    let result = collect_handoff_response(
        response_stream(vec![
            Ok(ResponseEvent::OutputItemDone(assistant_message(&handoff))),
            Ok(completed()),
        ]),
        &CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("collector transport");

    assert_eq!(result, Ok(handoff));
}

#[tokio::test]
async fn collector_ignores_reasoning_before_assistant_text() {
    let reasoning = reasoning_item();
    let result = collect_handoff_response(
        response_stream(vec![
            Ok(ResponseEvent::OutputItemAdded(reasoning.clone())),
            Ok(ResponseEvent::ReasoningSummaryDelta {
                delta: "internal reasoning".to_string(),
                summary_index: 0,
            }),
            Ok(ResponseEvent::ReasoningSummaryDone {
                item_id: "reasoning-handoff".to_string(),
                text: "internal reasoning complete".to_string(),
                summary_index: 0,
            }),
            Ok(ResponseEvent::OutputItemDone(reasoning)),
            Ok(ResponseEvent::OutputItemDone(assistant_message(
                "handoff only",
            ))),
            Ok(completed()),
        ]),
        &CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("collector transport");

    assert_eq!(result, Ok("handoff only".to_string()));
}

#[tokio::test]
async fn collector_discards_all_partial_text_for_invalid_or_incomplete_output() {
    let tool = ResponseItem::FunctionCall {
        encrypted_content: None,
        status: None,
        id: None,
        name: "shell".to_string(),
        namespace: None,
        arguments: "{}".to_string(),
        encrypted_function_args: None,
        call_id: "call-handoff".to_string(),
        internal_chat_message_metadata_passthrough: None,
    };
    let unexpected = ResponseItem::AdditionalTools {
        id: None,
        role: "developer".to_string(),
        tools: Arc::default(),
    };
    let cases = vec![
        (
            response_stream(vec![
                Ok(ResponseEvent::OutputItemDone(assistant_message("partial"))),
                Ok(ResponseEvent::OutputItemDone(tool)),
            ]),
            PreCompactHandoffFailure::UnexpectedOutput,
        ),
        (
            response_stream(vec![Ok(ResponseEvent::OutputItemDone(unexpected))]),
            PreCompactHandoffFailure::UnexpectedOutput,
        ),
        (
            response_stream(vec![Ok(ResponseEvent::OutputItemDone(output_message(
                "developer",
                "wrong role",
            )))]),
            PreCompactHandoffFailure::UnexpectedOutput,
        ),
        (
            response_stream(vec![
                Ok(ResponseEvent::OutputItemDone(assistant_message("partial"))),
                Ok(ResponseEvent::ToolCallInputDelta {
                    item_id: "item-handoff".to_string(),
                    call_id: Some("call-handoff".to_string()),
                    delta: "{}".to_string(),
                }),
            ]),
            PreCompactHandoffFailure::UnexpectedOutput,
        ),
        (
            response_stream(vec![
                Ok(ResponseEvent::OutputItemDone(assistant_message(""))),
                Ok(completed()),
            ]),
            PreCompactHandoffFailure::EmptyOutput,
        ),
        (
            response_stream(vec![Ok(ResponseEvent::OutputItemDone(assistant_message(
                "partial before EOF",
            )))]),
            PreCompactHandoffFailure::StreamEnded,
        ),
        (
            response_stream(vec![
                Ok(ResponseEvent::OutputItemDone(assistant_message(
                    "partial before interrupt",
                ))),
                Ok(ResponseEvent::Completed {
                    response_id: "interrupted-handoff".to_string(),
                    token_usage: None,
                    usage_metadata: None,
                    end_turn: Some(false),
                    interrupted: true,
                }),
            ]),
            PreCompactHandoffFailure::StreamEnded,
        ),
        (
            response_stream(vec![Err(CodexErr::Stream("request failed".to_string()))]),
            PreCompactHandoffFailure::RequestFailed,
        ),
        (
            response_stream(vec![Err(CodexErr::ContextWindowExceeded)]),
            PreCompactHandoffFailure::ContextWindowExceeded,
        ),
    ];

    for (stream, expected) in cases {
        assert_eq!(
            collect_handoff_response(stream, &CancellationToken::new(), |_| {})
                .await
                .expect("ordinary collector failures degrade"),
            Err(expected)
        );
    }
}

#[tokio::test]
async fn collector_propagates_cancellation_as_turn_aborted() {
    let (_tx, rx) = mpsc::channel(1);
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let error = collect_handoff_response(
        ResponseStream {
            rx_event: rx,
            interrupt: None,
            consumer_dropped: CancellationToken::new(),
        },
        &cancellation,
        |_| {},
    )
    .await
    .expect_err("cancellation must not degrade");

    assert!(matches!(error.details(), CodexErrorDetails::TurnAborted));
}

#[tokio::test]
async fn preparation_propagates_cancellation_before_hidden_inference() {
    let (session, turn_context) = make_session_and_context().await;
    let turn_context = Arc::new(turn_context);
    let step_context =
        crate::session::step_context::StepContext::for_test(Arc::clone(&turn_context));
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let error = prepare_pre_compact_handoff(
        &session,
        &step_context,
        &mut CompactionProgress::new(),
        &cancellation,
    )
    .await
    .expect_err("cancellation must not degrade to a no-handoff outcome");

    assert!(matches!(error.details(), CodexErrorDetails::TurnAborted));
}

#[tokio::test]
async fn no_live_thread_prepares_without_inference_or_history_occupancy_change() {
    let (session, turn_context) = make_session_and_context().await;
    let turn_context = Arc::new(turn_context);
    session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[message(None, "user", "history sentinel")],
        )
        .await;
    let history_before = session
        .clone_history()
        .await
        .raw_items()
        .cloned()
        .collect::<Vec<_>>();
    let token_usage_before = session.token_usage_info().await;
    let step_context =
        crate::session::step_context::StepContext::for_test(Arc::clone(&turn_context));
    let prepared = prepare_pre_compact_handoff(
        &session,
        &step_context,
        &mut CompactionProgress::new(),
        &CancellationToken::new(),
    )
    .await
    .expect("persistence-disabled session must retain upstream behavior")
    .handoff;

    assert_eq!(prepared.handoff_text(), None);
    assert_eq!(
        prepared.handoff_preparation(),
        HandoffPreparation::NotAttempted
    );
    assert_eq!(
        session
            .clone_history()
            .await
            .raw_items()
            .cloned()
            .collect::<Vec<_>>(),
        history_before
    );
    assert_eq!(session.token_usage_info().await, token_usage_before);
}

#[tokio::test]
async fn stale_prepared_source_rejects_installation_before_replacement() {
    let (session, turn_context) = make_session_and_context().await;
    let turn_context = Arc::new(turn_context);
    session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[message(None, "user", "admitted before preparation")],
        )
        .await;
    let step_context =
        crate::session::step_context::StepContext::for_test(Arc::clone(&turn_context));
    let settings = PreCompactHandoffSettings::from_step_context(&step_context);
    let source = PreCompactHandoffSource::from_snapshot(
        session
            .snapshot_pre_compact_handoff_input(&settings)
            .await
            .expect("snapshot prepared source")
            .0,
        settings,
    );
    let prepared = PreparedPreCompactHandoff {
        source,
        outcome: PreCompactHandoffOutcome::Available("operation-local handoff".to_string()),
    };
    session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[message(None, "user", "newly admitted after preparation")],
        )
        .await;
    let history_before = session.clone_history().await.annotated_items().to_vec();
    let window_before = session.current_window().await;
    let (window_number, window_ids) = session.prepare_auto_compact_window().await;

    let error = session
        .replace_compacted_history(
            vec![message(None, "user", "replacement must not install").into()],
            step_context.to_turn_context_item(),
            crate::context::world_state::WorldStateSnapshot::default(),
            CompactedHistoryMetadata {
                message: "summary".to_string(),
                window_number,
                window_ids,
                compaction_response_id: None,
                reviewer_compaction_hash: None,
            }
            .with_prepared_handoff(prepared),
        )
        .await
        .expect_err("a source changed after preparation must fail before installation");

    assert!(
        error
            .to_string()
            .contains("prepared pre-compaction handoff source no longer matches")
    );
    assert_eq!(
        session.clone_history().await.annotated_items(),
        history_before.as_slice()
    );
    assert_eq!(session.current_window().await, window_before);
}
