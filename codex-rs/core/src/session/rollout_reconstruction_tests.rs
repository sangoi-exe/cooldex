use super::*;

use super::tests::build_world_state_from_turn_context;
use super::tests::make_session_and_context;
use super::tests::raw_history_items;
use crate::context::CompactionSummary;
use crate::context::ContextualUserFragment;
use codex_history::CompactedItem;
use codex_history::HandoffPreparation;
use codex_history::InitialHistory;
use codex_history::PostCompactRecoveryAppliedItem;
use codex_history::PostCompactRecoveryMarker;
use codex_history::PostCompactRecoveryPayloadKind;
use codex_history::ResponseItemEnvelope;
use codex_history::ResumedHistory;
use codex_protocol::AgentPath;
use codex_protocol::ResponseItemId;
use codex_protocol::ThreadId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::SessionContextWindow;
use codex_protocol::protocol::SessionMeta;
use codex_protocol::protocol::SessionMetaLine;
use codex_protocol::protocol::ThreadRolledBackEvent;
use codex_protocol::protocol::WorldStateItem;
use codex_protocol::security_risk::SecurityRiskScore;
use codex_protocol::turn_input::CyberAccessProgram;
use codex_rollout::ModelContextScan;
use codex_rollout::ModelContextScanProgress;
use core_test_support::responses::strip_metadata_from_items;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use test_case::test_case;
use uuid::Uuid;

use crate::state::PostCompactRecoveryRuntimeState;

// Merge-safety anchor: recovery reconstruction fixtures retain local post-compaction recovery
// alongside upstream Guardian, retained-context, and token-checkpoint state.

#[tokio::test]
async fn recorded_questions_share_queued_input_order_across_resume() {
    let (session, turn) = make_session_and_context().await;
    let question = |call_id: &str| {
        serde_json::from_value::<ResponseItem>(json!({
            "type": "function_call", "call_id": call_id,
            "namespace": "mcp__codex_apps", "name": "user_messaging_send_message",
            "arguments": "{\"text\":\"Continue?\"}"
        }))
        .unwrap()
    };
    session
        .record_conversation_items(&turn, turn.model_info(), &[question("first")])
        .await;
    let reply_order = session.reserve_user_input_order().await;
    session
        .record_conversation_items(&turn, turn.model_info(), &[question("second")])
        .await;
    // The accepted reply is recorded after a newer question, and the first send's
    // result arrives last. Neither delay should move the first question's position.
    session
        .record_annotated_conversation_items(
            &turn,
            turn.model_info(),
            vec![
                ResponseItemEnvelope {
                    item: user_message("Yes."),
                    metadata: Some(codex_history::CodexHarnessMetadata {
                        user_input_order: Some(reply_order),
                        ..Default::default()
                    }),
                },
                ResponseItemEnvelope {
                    item: serde_json::from_value(json!({
                        "type": "function_call_output", "call_id": "first", "output": "Sent."
                    }))
                    .unwrap(),
                    metadata: Some(codex_history::CodexHarnessMetadata {
                        delivered_assistant_message: Some("Continue?".to_owned()),
                        ..Default::default()
                    }),
                },
            ],
        )
        .await;
    let sources = |items: &[ResponseItemEnvelope]| {
        items
            .iter()
            .map(|item| {
                item.metadata
                    .as_ref()
                    .and_then(|metadata| metadata.retained_source.clone())
            })
            .collect::<Vec<_>>()
    };
    let original_sources = sources(session.clone_history().await.annotated_items());
    assert!(original_sources.iter().any(Option::is_some));
    let saved = session
        .clone_history()
        .await
        .into_annotated_items()
        .into_iter()
        .map(RolloutItem::ResponseItem)
        .collect::<Vec<_>>();
    let saved = serde_json::from_value(serde_json::to_value(saved).unwrap()).unwrap();
    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: session.thread_id,
            history: Arc::new(saved),
            rollout_path: None,
        }))
        .await;
    let history = session.clone_history().await;
    assert_eq!(sources(history.annotated_items()), original_sources);
    assert_eq!(
        history
            .annotated_items()
            .iter()
            .map(|item| {
                item.metadata
                    .as_ref()
                    .and_then(|metadata| metadata.user_input_order)
            })
            .collect::<Vec<_>>(),
        vec![Some(0), Some(2), Some(1), None]
    );
    assert_eq!(session.reserve_user_input_order().await, 3);
}

#[tokio::test]
async fn sender_context_follows_its_delivery_through_checkpoint_and_rollback() {
    let (session, turn_context) = make_session_and_context().await;

    let mut live = ContextManager::for_session(
        /*root_capabilities_restricted*/ false,
        &crate::config::ManagedFeatures::from(codex_features::Features::with_defaults()),
    );
    let mut items = Vec::new();
    let mut snapshots = Vec::new();
    for index in 0..2 {
        // A and then B are accepted before either is consumed.
        let acceptance_order = Some(live.reserve_input_order());
        let steer_order = Some(live.reserve_input_order());
        let snapshot = codex_history::SenderUserMessages {
            receiver_turn_id: format!("turn-{index}"),
            receiver_message_id: format!("delivery-{index}"),
            text: format!("Sender context {index}"),
        };
        let mut input = [
            ResponseItemEnvelope {
                item: serde_json::from_value::<ResponseItem>(json!({
                    "type": "function_call_output", "id": snapshot.receiver_message_id,
                    "name": "send_message_to_thread", "namespace": "codex_app", "output": "Inspect."
                }))
                .unwrap(),
                metadata: Some(codex_history::CodexHarnessMetadata {
                    user_input_order: acceptance_order,
                    sender_user_messages: Some(Box::new(snapshot.clone())),
                    ..Default::default()
                }),
            },
            ResponseItemEnvelope {
                item: user_message("Later user steer B."),
                metadata: Some(codex_history::CodexHarnessMetadata {
                    user_input_order: steer_order,
                    ..Default::default()
                }),
            },
        ];
        live.record_annotated_items(
            &mut input,
            turn_context.model_info().truncation_policy.into(),
        );
        items.extend(input.into_iter().map(RolloutItem::ResponseItem));
        snapshots.push(snapshot);
    }
    let mut checkpoint: CompactedItem =
        serde_json::from_value(json!({"message": "compacted"})).unwrap();
    checkpoint.replacement_history = Some(live.annotated_items().to_vec());
    checkpoint.retained_context = Some(live.retained_context().clone());
    let mut checkpointed = items.clone();
    checkpointed.push(RolloutItem::Compacted(Box::new(checkpoint)));
    for (num_turns, expected) in [(1, &snapshots[1]), (2, &snapshots[0])] {
        let mut rolled_back = live.clone();
        rolled_back.drop_last_n_user_turns(num_turns);
        assert_eq!(
            rolled_back.retained_context().sender_user_messages(),
            Some(expected)
        );
        for history in [items.clone(), checkpointed.clone()] {
            let mut history: Vec<RolloutItem> =
                serde_json::from_value(serde_json::to_value(history).unwrap()).unwrap();
            history.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
                ThreadRolledBackEvent { num_turns },
            )));
            let replayed = session
                .reconstruct_history_from_rollout(&turn_context, &history)
                .await;
            assert_eq!(replayed.retained_context, *rolled_back.retained_context());
            assert_eq!(replayed.history, rolled_back.annotated_items());
        }
    }
}

macro_rules! object {
    ($value:tt) => {
        serde_json::from_value(json!($value)).unwrap()
    };
}

fn user_message(text: &str) -> ResponseItem {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: text.to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn assistant_message(text: &str) -> ResponseItem {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: text.to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn annotated(items: Vec<ResponseItem>) -> Vec<ResponseItemEnvelope> {
    items.into_iter().map(ResponseItemEnvelope::new).collect()
}

fn inter_agent_assistant_message(text: &str) -> ResponseItem {
    let communication = InterAgentCommunication::new(
        AgentPath::root(),
        AgentPath::root().join("worker").unwrap(),
        Vec::new(),
        text.to_string(),
        /*trigger_turn*/ true,
    );
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: serde_json::to_string(&communication).unwrap(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn completed_user_turn_rollout(
    turn_context_item: TurnContextItem,
    items: Vec<RolloutItem>,
) -> Vec<RolloutItem> {
    let turn_id = turn_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let mut rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(turn_context_item),
    ];
    rollout_items.extend(items);
    rollout_items.push(RolloutItem::EventMsg(EventMsg::TurnComplete(
        codex_protocol::protocol::TurnCompleteEvent {
            root_turn_id: None,
            turn_id,
            last_agent_message: None,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        },
    )));
    rollout_items
}

#[tokio::test]
async fn projected_tool_completions_reconstruct_the_same_context() -> anyhow::Result<()> {
    let (session, turn) = make_session_and_context().await;
    let completion = |item| {
        RolloutItem::EventMsg(EventMsg::ItemCompleted(
            codex_protocol::protocol::ItemCompletedEvent {
                thread_id: session.thread_id(),
                turn_id: turn.sub_id.clone(),
                item,
                content_token_count: None,
                started_at_ms: None,
                completed_at_ms: 1,
            },
        ))
    };
    let full = completed_user_turn_rollout(
        turn.to_turn_context_item(),
        vec![
            RolloutItem::ResponseItem(user_message("run both tools").into()),
            completion(object!({
                "type": "CommandExecution", "id": "cmd", "command": ["ls"],
                "cwd": "file:///tmp", "parsed_cmd": [], "source": "agent",
                "status": "completed", "aggregated_output": "stdout", "exit_code": 0
            })),
            object!({"type": "response_item", "payload": {
                "type": "function_call", "call_id": "call", "name": "lookup", "arguments": "{}"
            }}),
            completion(object!({
                "type": "McpToolCall", "id": "call", "server": "codex_apps", "tool": "lookup",
                "status": "completed", "arguments": {"query": "x"},
                "result": {"content": [], "structuredContent": {"rows": "x".repeat(8192)}}
            })),
            object!({"type": "response_item", "payload": {
                "type": "function_call_output", "call_id": "call", "output": "model-visible result"
            }}),
        ],
    );
    let mut bytes = Vec::new();
    for item in &full {
        serde_json::to_writer(
            &mut bytes,
            &codex_rollout::RolloutLine {
                timestamp: "2025-01-03T13:00:01Z".to_owned(),
                ordinal: None,
                item: item.clone(),
            },
        )?;
        bytes.push(b'\n');
    }
    let mut scanner = codex_rollout::ReverseJsonlScanner::new(std::io::Cursor::new(bytes))?;
    let mut projected = Vec::new();
    while let Some(outcome) = scanner.scan_next_model_context_line()? {
        match outcome {
            codex_rollout::ScanOutcome::Parsed(line) => projected.push(line.item),
            codex_rollout::ScanOutcome::Rejected(error) => return Err(error.into()),
        }
    }
    projected.reverse();
    let replay = session
        .reconstruct_history_from_rollout(&turn, &projected)
        .await;
    assert_eq!(
        replay,
        session.reconstruct_history_from_rollout(&turn, &full).await
    );
    assert!(replay.history.iter().any(|entry| matches!(
        &entry.item,
        ResponseItem::FunctionCallOutput { call_id: Some(id), output, .. }
            if id == "call" && output.text_content() == Some("model-visible result")
    )));
    Ok(())
}

#[tokio::test]
async fn record_initial_history_reconstructs_typed_inter_agent_message() {
    let (session, _turn_context) = make_session_and_context().await;
    let communication = InterAgentCommunication::new(
        AgentPath::root().join("worker").expect("worker path"),
        AgentPath::root(),
        Vec::new(),
        "child done".to_string(),
        /*trigger_turn*/ false,
    );

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(vec![RolloutItem::InterAgentCommunication(
                communication.clone(),
            )]),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        raw_history_items(&session.state.lock().await.clone_history()),
        vec![communication.to_model_input_item()]
    );
}

#[tokio::test]
async fn record_initial_history_ignores_security_risk_scores() {
    let (session, _turn_context) = make_session_and_context().await;
    let user_item = user_message("visible user input");
    let security_risk = SecurityRiskScore {
        scores: BTreeMap::from([("credential_access".to_string(), 0.92)]),
        call_id: None,
        action: None,
        sampled_at: None,
    };

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(vec![
                RolloutItem::ResponseItem(ResponseItemEnvelope::new(user_item.clone())),
                RolloutItem::SecurityRiskScore(security_risk),
            ]),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        strip_metadata_from_items(&raw_history_items(
            &session.state.lock().await.clone_history()
        )),
        vec![user_item]
    );
}

#[derive(Clone, Copy)]
enum BaselineTurnInput {
    UserMessage,
    RemovedByFork,
}

#[test_case(BaselineTurnInput::UserMessage; "user turn")]
#[test_case(BaselineTurnInput::RemovedByFork; "fork removed the task message")]
#[tokio::test]
async fn record_initial_history_restores_world_state_baseline(input: BaselineTurnInput) {
    let (session, turn_context) = make_session_and_context().await;
    let turn_context = Arc::new(turn_context);
    let world_state = build_world_state_from_turn_context(&session, &turn_context).await;
    let expected_history = world_state
        .render_full_fragments()
        .1
        .into_iter()
        .map(ContextualUserFragment::into_boxed_response_item)
        .collect::<Vec<_>>();
    let mut world_state_items = expected_history
        .iter()
        .cloned()
        .map(ResponseItemEnvelope::new)
        .map(RolloutItem::ResponseItem)
        .collect::<Vec<_>>();
    world_state_items.push(RolloutItem::WorldState(WorldStateItem::full(
        world_state.render_full().0.into_object(),
    )));
    let context_item = turn_context.to_turn_context_item();
    let rollout_items = match input {
        BaselineTurnInput::UserMessage => {
            completed_user_turn_rollout(context_item.clone(), world_state_items)
        }
        BaselineTurnInput::RemovedByFork => {
            world_state_items.push(RolloutItem::TurnContext(context_item.clone()));
            world_state_items
        }
    };
    // Exercise the persisted representation, not just an in-memory fork.
    let rollout_items =
        serde_json::from_value(serde_json::to_value(rollout_items).unwrap()).unwrap();

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;
    assert_eq!(
        (
            session.previous_turn_settings().await,
            serde_json::to_value(session.reference_context_item().await).unwrap(),
        ),
        (
            Some(PreviousTurnSettings {
                model: context_item.model.clone(),
                comp_hash: context_item.comp_hash.clone(),
                cyber_access_program: None,
                realtime_active: context_item.realtime_active,
            }),
            serde_json::to_value(Some(context_item)).unwrap(),
        )
    );
    let step_context = StepContext::for_test(Arc::clone(&turn_context));
    session
        .record_context_updates_and_set_reference_context_item(&step_context)
        .await
        .expect("world state should build");

    assert_eq!(
        raw_history_items(&session.clone_history().await),
        expected_history,
    );
}

// Merge-safety anchor: completed original compaction observations remain archival across reconstruction even when no replacement checkpoint was installed.
#[tokio::test]
async fn record_initial_history_excludes_completed_compaction_observations_without_replacement() {
    let (session, turn_context) = make_session_and_context().await;
    let user = user_message("admitted source before compaction");
    let observations = [
        serde_json::from_value(json!({
            "type": "reasoning", "id": "compaction-reasoning",
            "summary": [{"type": "summary_text", "text": "Summarizing the admitted source"}]
        }))
        .expect("native compaction reasoning"),
        assistant_message("completed original compaction summary"),
    ];
    let mut rollout_items = vec![RolloutItem::ResponseItem(user.clone().into())];
    rollout_items.extend(observations.into_iter().map(|item| {
        RolloutItem::ResponseItem(ResponseItemEnvelope {
            item,
            metadata: Some(codex_history::CodexHarnessMetadata {
                compaction_output: true,
                ..Default::default()
            }),
        })
    }));
    rollout_items.push(RolloutItem::EventMsg(EventMsg::RawResponseCompleted(
        codex_protocol::protocol::RawResponseCompletedEvent {
            response_id: "completed-compaction-without-checkpoint".to_string(),
            token_usage: None,
            usage_metadata: None,
        },
    )));
    let rollout_items =
        serde_json::from_value(serde_json::to_value(rollout_items).unwrap()).unwrap();

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: session.thread_id,
            history: Arc::new(rollout_items),
            rollout_path: None,
        }))
        .await;

    let history = session.clone_history().await;
    assert_eq!(
        strip_metadata_from_items(&raw_history_items(&history)),
        vec![user.clone()]
    );
    assert_eq!(
        strip_metadata_from_items(
            &history
                .for_prompt(
                    &turn_context.model_info().input_modalities,
                    session.services.image_store.as_ref(),
                )
                .await,
        ),
        vec![user]
    );
}

#[tokio::test]
async fn record_initial_history_restores_pending_post_compact_recovery() {
    let (session, turn_context) = make_session_and_context().await;
    let compaction_window_id = Uuid::now_v7().to_string();
    let boundary_item_id = "msg_resume_recovery_boundary";
    let replacement_history = vec![ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: Some(ResponseItemId::from_server(boundary_item_id.to_string())),
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "retained resume context".to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }];
    let rollout_items = completed_user_turn_rollout(
        turn_context.to_turn_context_item(),
        vec![RolloutItem::Compacted(Box::new(CompactedItem {
            message: "summary".to_string(),
            replacement_history: Some(annotated(replacement_history.clone())),
            retained_context: None,
            guardian_history: None,
            window_number: Some(1),
            first_window_id: Some(compaction_window_id.clone()),
            previous_window_id: None,
            window_id: Some(compaction_window_id.clone()),
            post_compact_recovery: Some(PostCompactRecoveryMarker {
                boundary_item_id: boundary_item_id.to_string(),
                first_live_item_id: None,
                after_replacement: false,
                handoff_preparation: HandoffPreparation::Available,
                handoff_text: None,
            }),
            mcp_resource_origins: None,
            compaction_response_id: None,
            latest_token_usage_record: None,
            resume_metadata: None,
        }))],
    );

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: session.thread_id,
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/post-compact-recovery-resume.jsonl")),
        }))
        .await;

    let raw_items = session
        .clone_history()
        .await
        .raw_items()
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(strip_metadata_from_items(&raw_items), replacement_history);
    assert_eq!(
        session
            .state
            .lock()
            .await
            .post_compact_recovery
            .pending_identity()
            .expect("resume should restore pending recovery"),
        &PostCompactRecoveryIdentity {
            compaction_window_id,
            boundary_item_id: boundary_item_id.to_string(),
            live_start_item_id: None,
            after_replacement: false,
        }
    );
}

#[tokio::test]
async fn post_compact_recovery_rollback_of_consuming_turn_restores_pending() {
    let (session, turn_context) = make_session_and_context().await;
    let compaction_window_id = Uuid::now_v7().to_string();
    let boundary_item_id = "msg_compaction_boundary";
    let consuming_turn_id = "turn-consuming-recovery";
    let replacement_history = vec![ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: Some(ResponseItemId::from_server(boundary_item_id.to_string())),
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "retained historical message".to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }];
    let mut rollout_items = vec![
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: "summary".to_string(),
            replacement_history: Some(annotated(replacement_history)),
            retained_context: None,
            guardian_history: None,
            window_number: Some(1),
            first_window_id: Some(compaction_window_id.clone()),
            previous_window_id: None,
            window_id: Some(compaction_window_id.clone()),
            post_compact_recovery: Some(PostCompactRecoveryMarker {
                boundary_item_id: boundary_item_id.to_string(),
                first_live_item_id: None,
                after_replacement: false,
                handoff_preparation: HandoffPreparation::Available,
                handoff_text: None,
            }),
            mcp_resource_origins: None,
            compaction_response_id: None,
            latest_token_usage_record: None,
            resume_metadata: None,
        })),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: consuming_turn_id.to_string(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "live continuation".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::PostCompactRecoveryApplied(PostCompactRecoveryAppliedItem {
            compaction_window_id: compaction_window_id.clone(),
            boundary_item_id: boundary_item_id.to_string(),
            turn_id: consuming_turn_id.to_string(),
            payload_kind: PostCompactRecoveryPayloadKind::HandoffAndRecovery,
        }),
    ];

    let consumed_without_turn_complete = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;
    assert_eq!(
        consumed_without_turn_complete.post_compact_recovery,
        PostCompactRecoveryRuntimeState::Absent,
        "a durable application proof remains authoritative across a crash before TurnComplete"
    );

    rollout_items.push(RolloutItem::EventMsg(EventMsg::TurnComplete(
        codex_protocol::protocol::TurnCompleteEvent {
            root_turn_id: None,
            turn_id: consuming_turn_id.to_string(),
            last_agent_message: None,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        },
    )));

    let consumed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;
    assert_eq!(
        consumed.post_compact_recovery,
        PostCompactRecoveryRuntimeState::Absent
    );

    rollout_items.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
        codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
    )));
    let restored = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;
    assert_eq!(
        restored
            .post_compact_recovery
            .pending_identity()
            .expect("rolled-back consuming turn should restore pending recovery")
            .compaction_window_id,
        compaction_window_id
    );
    assert_eq!(
        restored
            .post_compact_recovery
            .pending_identity()
            .expect("rolled-back consuming turn should restore pending recovery")
            .boundary_item_id,
        boundary_item_id
    );
}

#[tokio::test]
async fn record_initial_history_resumed_bare_turn_context_does_not_hydrate_previous_turn_settings()
{
    let (session, turn_context) = make_session_and_context().await;
    let previous_model = "previous-rollout-model";
    let previous_context_item = TurnContextItem {
        turn_id: Some(turn_context.sub_id.clone()),
        root_turn_id: None,
        disabled_plugin_ids: None,
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        approval_policy: turn_context.approval_policy(),
        approvals_reviewer: None,
        sandbox_policy: turn_context.sandbox_policy(),
        permission_profile: None,
        active_permission_profile: None,
        file_system_sandbox_policy: None,
        model: previous_model.to_string(),
        comp_hash: None,
        collaboration_mode: Some(turn_context.collaboration_mode()),
        multi_agent_version: None,
        realtime_active: Some(turn_context.realtime_active),
        cyber_access_program: None,
        effort: turn_context.reasoning_effort().cloned(),
        summary: Some(codex_protocol::config_types::ReasoningSummary::None),
    };
    let rollout_items = vec![RolloutItem::TurnContext(previous_context_item)];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;
    assert_eq!(reconstructed.world_state_baseline, None);

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(session.previous_turn_settings().await, None);
    assert!(session.reference_context_item().await.is_none());
}

#[tokio::test]
async fn record_initial_history_resumed_hydrates_previous_turn_settings_from_lifecycle_turn_with_missing_turn_context_id()
 {
    let (session, turn_context) = make_session_and_context().await;
    let previous_model = "previous-rollout-model";
    let mut previous_context_item = TurnContextItem {
        turn_id: Some(turn_context.sub_id.clone()),
        root_turn_id: None,
        disabled_plugin_ids: None,
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        approval_policy: turn_context.approval_policy(),
        approvals_reviewer: None,
        sandbox_policy: turn_context.sandbox_policy(),
        permission_profile: None,
        active_permission_profile: None,
        file_system_sandbox_policy: None,
        model: previous_model.to_string(),
        comp_hash: Some("comp-hash-a".to_string()),
        collaboration_mode: Some(turn_context.collaboration_mode()),
        multi_agent_version: None,
        realtime_active: Some(turn_context.realtime_active),
        cyber_access_program: None,
        effort: turn_context.reasoning_effort().cloned(),
        summary: Some(codex_protocol::config_types::ReasoningSummary::None),
    };
    let turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    previous_context_item.turn_id = None;

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id,
                last_agent_message: None,
                error: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: previous_model.to_string(),
            comp_hash: Some("comp-hash-a".to_string()),
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
}

#[tokio::test]
async fn reconstruct_history_rollback_keeps_history_and_metadata_in_sync_for_completed_turns() {
    let (session, turn_context) = make_session_and_context().await;
    let mut first_context_item = turn_context.to_turn_context_item();
    first_context_item.cyber_access_program = Some(CyberAccessProgram::DaybreakBlue);
    first_context_item.root_turn_id = Some("root-turn".to_owned());
    let first_turn_id = first_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let first_attribution: codex_history::TurnAttribution = object!({
        "turn_id": first_turn_id,
        "turn_trigger": "composer",
        "parent_turn_id": "parent-turn",
        "root_turn_id": "root-turn"
    });
    let mut rolled_back_context_item = first_context_item.clone();
    rolled_back_context_item.turn_id = Some("rolled-back-turn".to_string());
    rolled_back_context_item.model = "rolled-back-model".to_string();
    rolled_back_context_item.cyber_access_program = Some(CyberAccessProgram::DaybreakRed);
    rolled_back_context_item.root_turn_id = Some("rolled-back-root".to_owned());
    let rolled_back_turn_id = rolled_back_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let turn_one_user = user_message("turn 1 user");
    let turn_one_assistant = assistant_message("turn 1 assistant");
    let turn_two_user = user_message("turn 2 user");
    let turn_two_assistant = assistant_message("turn 2 assistant");

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: Some(first_attribution.clone()),
                turn_id: first_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "turn 1 user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(first_context_item.clone()),
        RolloutItem::WorldState(WorldStateItem::full(object!({
            "test": {"environment": "first"}
        }))),
        RolloutItem::ResponseItem(turn_one_user.clone().into()),
        RolloutItem::ResponseItem(turn_one_assistant.clone().into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: first_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: Some(object!({
                    "turn_id": rolled_back_turn_id,
                    "turn_trigger": "automation",
                    "parent_turn_id": "rolled-back-parent",
                    "root_turn_id": "rolled-back-root"
                })),
                turn_id: rolled_back_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "turn 2 user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(rolled_back_context_item),
        RolloutItem::WorldState(WorldStateItem::patch(object!({
            "test": {"environment": "rolled-back"}
        }))),
        RolloutItem::ResponseItem(turn_two_user.into()),
        RolloutItem::ResponseItem(turn_two_assistant.into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: rolled_back_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
        )),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed.history,
        annotated(vec![turn_one_user, turn_one_assistant])
    );
    assert_eq!(
        serde_json::to_value(reconstructed.previous_turn_settings)
            .expect("serialize previous settings"),
        json!({
            "model": turn_context.model_info().slug,
            "comp_hash": null,
            "realtime_active": turn_context.realtime_active,
            "cyber_access_program": "daybreak_blue",
        })
    );
    assert_eq!(reconstructed.turn_attribution, Some(first_attribution));
    assert_eq!(
        serde_json::to_value(reconstructed.reference_context_item)
            .expect("serialize reconstructed reference context item"),
        serde_json::to_value(Some(first_context_item))
            .expect("serialize expected reference context item")
    );
    assert_eq!(
        serde_json::to_value(reconstructed.world_state_baseline)
            .expect("serialize reconstructed world state"),
        json!({"test": {"environment": "first"}})
    );
}

#[tokio::test]
async fn reconstruct_history_rollback_keeps_history_and_metadata_in_sync_for_incomplete_turn() {
    let (session, turn_context) = make_session_and_context().await;
    let mut first_context_item = turn_context.to_turn_context_item();
    first_context_item.cyber_access_program = Some(CyberAccessProgram::DaybreakBlue);
    let first_turn_id = first_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let incomplete_turn_id = "incomplete-rolled-back-turn".to_string();
    let turn_one_user = user_message("turn 1 user");
    let turn_one_assistant = assistant_message("turn 1 assistant");
    let turn_two_user = user_message("turn 2 user");

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: first_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "turn 1 user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(first_context_item.clone()),
        RolloutItem::ResponseItem(turn_one_user.clone().into()),
        RolloutItem::ResponseItem(turn_one_assistant.clone().into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: first_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: incomplete_turn_id,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "turn 2 user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::ResponseItem(turn_two_user.into()),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
        )),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed.history,
        annotated(vec![turn_one_user, turn_one_assistant])
    );
    assert_eq!(
        serde_json::to_value(reconstructed.previous_turn_settings)
            .expect("serialize previous settings"),
        json!({
            "model": turn_context.model_info().slug,
            "comp_hash": null,
            "realtime_active": turn_context.realtime_active,
            "cyber_access_program": "daybreak_blue",
        })
    );
    assert_eq!(
        serde_json::to_value(reconstructed.reference_context_item)
            .expect("serialize reconstructed reference context item"),
        serde_json::to_value(Some(first_context_item))
            .expect("serialize expected reference context item")
    );
}

#[tokio::test]
async fn reconstruct_history_rollback_skips_non_user_turns_for_history_and_metadata() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context_item = turn_context.to_turn_context_item();
    let first_turn_id = first_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let second_turn_id = "rolled-back-user-turn".to_string();
    let standalone_turn_id = "standalone-turn".to_string();
    let turn_one_user = user_message("turn 1 user");
    let turn_one_assistant = assistant_message("turn 1 assistant");
    let turn_two_user = user_message("turn 2 user");
    let turn_two_assistant = assistant_message("turn 2 assistant");
    let standalone_assistant = assistant_message("standalone assistant");

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: first_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "turn 1 user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(first_context_item.clone()),
        RolloutItem::ResponseItem(turn_one_user.clone().into()),
        RolloutItem::ResponseItem(turn_one_assistant.clone().into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: first_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: second_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "turn 2 user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::ResponseItem(turn_two_user.into()),
        RolloutItem::ResponseItem(turn_two_assistant.into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: second_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: standalone_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::ResponseItem(standalone_assistant.into()),
        RolloutItem::WorldState(WorldStateItem::full(object!({}))),
        RolloutItem::TurnContext(TurnContextItem {
            turn_id: Some(standalone_turn_id.clone()),
            ..first_context_item.clone()
        }),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: standalone_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
        )),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed.history,
        annotated(vec![turn_one_user, turn_one_assistant])
    );
    assert_eq!(
        reconstructed.previous_turn_settings,
        Some(PreviousTurnSettings {
            model: turn_context.model_info().slug.clone(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert_eq!(
        serde_json::to_value(reconstructed.reference_context_item)
            .expect("serialize reconstructed reference context item"),
        serde_json::to_value(Some(first_context_item))
            .expect("serialize expected reference context item")
    );
}

fn keep_except_mail(record: &RolloutItem, _: &ResponseItem) -> bool {
    !matches!(record, RolloutItem::InterAgentCommunication(_))
}

// Merge-safety anchor: an omitted item can change the pre-turn trim without changing the user-turn count.
#[test_case(true, false, true; "separator removed near context")]
#[test_case(false, false, false; "separator retained")]
#[test_case(true, true, false; "another stop remains")]
fn fork_rollback_compares_visible_context_run(remove: bool, other_stop: bool, projected: bool) {
    let mut items = vec![
        RolloutItem::ResponseItem(user_message("first").into()),
        RolloutItem::ResponseItem(
            ContextualUserFragment::into(crate::context::ModelSwitchInstructions::new("context"))
                .into(),
        ),
    ];
    if other_stop {
        items.push(RolloutItem::ResponseItem(
            assistant_message("answer").into(),
        ));
    }
    let separator = assistant_message("separator");
    items.push(RolloutItem::ResponseItem(separator.clone().into()));
    let cut = items.len();
    items.extend([
        RolloutItem::ResponseItem(user_message("second").into()),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
    ]);
    let mut discarded = HashSet::new();
    rollout_reconstruction::fork_recovery(
        &mut items,
        |_, item| !remove || *item != separator,
        |_| true,
        &mut discarded,
    )
    .unwrap();
    let expected = if projected {
        HashSet::from([cut, cut + 1])
    } else {
        HashSet::new()
    };
    assert_eq!(discarded, expected);
}

#[test]
fn fork_rollback_preserves_parent_trim_when_developer_sanitation_spares_a_bundle() {
    let mut bundle =
        ContextualUserFragment::into(crate::context::ModelSwitchInstructions::new("context"));
    let ResponseItem::Message { content, .. } = &mut bundle else {
        unreachable!()
    };
    content.push(ContentItem::InputText {
        text: "persistent".into(),
    });
    let mut items = vec![
        RolloutItem::ResponseItem(user_message("first").into()),
        RolloutItem::ResponseItem(bundle.into()),
        RolloutItem::ResponseItem(user_message("second").into()),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
    ];
    let mut discarded = HashSet::new();
    rollout_reconstruction::fork_recovery(
        &mut items,
        keep_except_mail,
        |entry| {
            let ResponseItem::Message { content, .. } = &mut entry.item else {
                unreachable!()
            };
            content.remove(0);
            true
        },
        &mut discarded,
    )
    .unwrap();
    assert_eq!(discarded, HashSet::from([1, 2, 3]));
}

// Merge-safety anchor: preserving the start of a live batch does not preserve every call inside it.
#[test_case(true, true; "interior call removed")]
#[test_case(true, false; "markerless orphan")]
#[test_case(false, true; "unrelated assistant removed")]
fn fork_rollback_checks_occurrences_inside_live_batch(remove_call: bool, marked: bool) {
    let call = |id: &str| -> ResponseItem {
        serde_json::from_value(json!({"type":"function_call","name":"request_user_input","call_id":id,"arguments":"{}"})).unwrap()
    };
    let answer = |id: &str| -> ResponseItem {
        serde_json::from_value(
            json!({"type":"function_call_output","call_id":id,"output":"answered"}),
        )
        .unwrap()
    };
    let mut history = annotated(vec![
        user_message("first"),
        call("a"),
        call("b"),
        assistant_message("other"),
        answer("a"),
        answer("b"),
    ]);
    for (entry, id) in history
        .iter_mut()
        .zip(["first", "call-a", "call-b", "other", "answer-a", "answer-b"])
    {
        entry
            .item
            .set_id(Some(ResponseItemId::from_server(id.into())));
    }
    let excluded = if remove_call { 2 } else { 3 };
    history[excluded]
        .metadata
        .get_or_insert_default()
        .user_input_order = Some(2);
    let mut checkpoint: CompactedItem = serde_json::from_value(json!({"message":"base"})).unwrap();
    checkpoint.window_number = Some(1);
    checkpoint.window_id = Some(Uuid::now_v7().to_string());
    checkpoint.replacement_history = Some(history);
    checkpoint.post_compact_recovery = Some(PostCompactRecoveryMarker {
        boundary_item_id: "answer-b".into(),
        first_live_item_id: Some(ResponseItemId::from_server("answer-a".into())),
        after_replacement: false,
        handoff_preparation: HandoffPreparation::Available,
        handoff_text: None,
    });
    let original = rollout_reconstruction::identity_from_compaction(&checkpoint).unwrap();
    assert_eq!(
        original.live_start_item_id.as_ref().unwrap().as_str(),
        "call-a"
    );
    if !marked {
        checkpoint.post_compact_recovery = None;
    }
    let mut queued = ResponseItemEnvelope::new(user_message("queued"));
    queued.metadata.get_or_insert_default().user_input_order = Some(1);
    let mut items = vec![
        RolloutItem::Compacted(Box::new(checkpoint)),
        RolloutItem::ResponseItem(queued),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
    ];
    let mut discarded = HashSet::new();
    let result = rollout_reconstruction::fork_recovery(
        &mut items,
        keep_except_mail,
        |_| true,
        &mut discarded,
    );
    let RolloutItem::Compacted(record) = &items[0] else {
        unreachable!()
    };
    if marked {
        assert_eq!(
            rollout_reconstruction::identity_from_compaction(record).unwrap(),
            original
        );
    }
    if remove_call {
        assert!(matches!(
            result,
            Err(crate::state::PostCompactRecoveryFailureClass::BoundaryMismatch)
        ));
    } else {
        result.expect("both original calls survive");
        assert_eq!(record.replacement_history.as_ref().unwrap().len(), 5);
        assert_eq!(discarded, HashSet::from([1, 2]));
    }
}

#[test_case(&[2]; "combined")]
#[test_case(&[1, 1]; "split")]
#[tokio::test]
async fn fork_rollback_preserves_legacy_rebuild_and_residual_cut(cuts: &[u32]) {
    let (session, turn) = make_session_and_context().await;
    let mut items = Vec::new();
    for id in ["first", "second"] {
        let mut context = turn.to_turn_context_item();
        context.turn_id = Some(id.into());
        items.extend(completed_user_turn_rollout(
            context,
            vec![
                RolloutItem::WorldState(WorldStateItem::full(object!({"environment":id}))),
                RolloutItem::ResponseItem(user_message(id).into()),
            ],
        ));
    }
    let legacy: CompactedItem = serde_json::from_value(json!({
        "message": format!("{}\nsummary", crate::compact::SUMMARY_PREFIX)
    }))
    .unwrap();
    items.push(RolloutItem::Compacted(Box::new(legacy)));
    let preimage = items.clone();
    // This context-only segment sees the same outstanding debt as "second"
    // but owns no debit. Its delimiters must not survive with the residual cut.
    let mut noncounting = turn.to_turn_context_item();
    noncounting.turn_id = Some("noncounting".into());
    let segment = completed_user_turn_rollout(noncounting, vec![])
        .into_iter()
        .filter(|item| !matches!(item, RolloutItem::EventMsg(EventMsg::UserMessage(_))));
    items.splice(items.len() - 1..items.len() - 1, segment);
    let mut context = turn.to_turn_context_item();
    context.turn_id = Some("mail".into());
    items.extend(completed_user_turn_rollout(
        context,
        vec![
            RolloutItem::InterAgentCommunication(InterAgentCommunication::new(
                AgentPath::root().join("worker").unwrap(),
                AgentPath::root(),
                Vec::new(),
                "discarded mail".into(),
                true,
            )),
            RolloutItem::ResponseItem(assistant_message("discarded reply").into()),
        ],
    ));
    items.extend(cuts.iter().map(|&num_turns| {
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns,
        }))
    }));
    let mut context = turn.to_turn_context_item();
    context.turn_id = Some("last".into());
    items.extend(completed_user_turn_rollout(
        context,
        vec![RolloutItem::ResponseItem(user_message("last").into())],
    ));
    let parent = session
        .reconstruct_history_from_rollout(&turn, &items)
        .await;
    let mut discarded = HashSet::new();
    rollout_reconstruction::fork_recovery(&mut items, keep_except_mail, |_| true, &mut discarded)
        .unwrap();
    let projected = items
        .into_iter()
        .enumerate()
        .filter_map(|(index, item)| (!discarded.contains(&index)).then_some(item))
        .collect::<Vec<_>>();
    assert_eq!(
        serde_json::to_value(&projected[..preimage.len()]).unwrap(),
        serde_json::to_value(&preimage).unwrap()
    );
    assert!(
        matches!(&projected[preimage.len()], RolloutItem::EventMsg(EventMsg::ThreadRolledBack(rollback)) if rollback.num_turns == 1)
    );
    assert_eq!(
        projected
            .iter()
            .filter(|item| matches!(item, RolloutItem::EventMsg(EventMsg::ThreadRolledBack(_))))
            .count(),
        1
    );
    let child = session
        .reconstruct_history_from_rollout(&turn, &projected)
        .await;
    assert_eq!(
        child
            .history
            .iter()
            .map(|entry| entry.item.clone())
            .collect::<Vec<_>>(),
        vec![user_message("first"), user_message("last")]
    );
    assert_eq!(child.history, parent.history);
    assert_eq!(child.reference_context_item, None);
    assert!(child.world_state_baseline.is_some());
    assert_eq!(child.world_state_baseline, parent.world_state_baseline);
}

#[test]
fn fork_rejects_surviving_application_without_a_marker() {
    let mut checkpoint: CompactedItem = serde_json::from_value(json!({"message":"base"})).unwrap();
    checkpoint.window_number = Some(1);
    checkpoint.replacement_history = Some(annotated(vec![user_message("base")]));
    let mut items = vec![
        RolloutItem::Compacted(Box::new(checkpoint)),
        RolloutItem::PostCompactRecoveryApplied(PostCompactRecoveryAppliedItem {
            compaction_window_id: Uuid::now_v7().to_string(),
            boundary_item_id: "unowned".into(),
            turn_id: "consuming".into(),
            payload_kind: PostCompactRecoveryPayloadKind::HandoffAndRecovery,
        }),
    ];
    assert!(matches!(
        rollout_reconstruction::fork_recovery(
            &mut items,
            keep_except_mail,
            |_| true,
            &mut HashSet::new()
        ),
        Err(crate::state::PostCompactRecoveryFailureClass::MalformedApplicationProof)
    ));
}

#[test]
fn fork_rollback_cannot_move_a_recovery_terminal() {
    let mut terminal = user_message("discarded");
    let ResponseItem::Message { id, .. } = &mut terminal else {
        unreachable!()
    };
    *id = Some(ResponseItemId::from_server("terminal".into()));
    let mut checkpoint: CompactedItem = serde_json::from_value(json!({"message":"base"})).unwrap();
    checkpoint.window_number = Some(1);
    checkpoint.window_id = Some(Uuid::now_v7().to_string());
    checkpoint.replacement_history = Some(annotated(vec![user_message("kept"), terminal]));
    checkpoint.post_compact_recovery = Some(PostCompactRecoveryMarker {
        boundary_item_id: "terminal".into(),
        first_live_item_id: None,
        after_replacement: false,
        handoff_preparation: HandoffPreparation::Available,
        handoff_text: None,
    });
    let mut items = vec![
        RolloutItem::Compacted(Box::new(checkpoint)),
        RolloutItem::InterAgentCommunication(InterAgentCommunication::new(
            AgentPath::root().join("worker").unwrap(),
            AgentPath::root(),
            Vec::new(),
            "mail".into(),
            true,
        )),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 2,
        })),
    ];
    assert!(matches!(
        rollout_reconstruction::fork_recovery(
            &mut items,
            keep_except_mail,
            |_| true,
            &mut HashSet::new()
        ),
        Err(crate::state::PostCompactRecoveryFailureClass::BoundaryMismatch)
    ));
}

#[test_case(false, false; "filtered mail removes live identity")]
#[test_case(false, true; "preserved mail removes live identity")]
#[test_case(true, true; "surviving part of live bundle")]
fn fork_rollback_revalidates_nonterminal_live_identity(keep_part: bool, preserve: bool) {
    let live_id = ResponseItemId::from_server("live".into());
    let mut developer = ContextualUserFragment::into(crate::context::ModelSwitchInstructions::new(
        "changed model",
    ));
    developer.set_id(Some(live_id.clone()));
    developer.set_turn_id_if_missing("rolled-back");
    if keep_part && let ResponseItem::Message { content, .. } = &mut developer {
        content.push(ContentItem::InputText {
            text: "persistent".into(),
        });
    }
    let mut terminal = assistant_message("stable terminal");
    terminal.set_id(Some(ResponseItemId::from_server("terminal".into())));
    let mut checkpoint: CompactedItem = serde_json::from_value(json!({"message":"base"})).unwrap();
    checkpoint.window_number = Some(1);
    checkpoint.window_id = Some(Uuid::now_v7().to_string());
    checkpoint.replacement_history = Some(annotated(vec![developer, terminal.clone()]));
    checkpoint.post_compact_recovery = Some(PostCompactRecoveryMarker {
        boundary_item_id: "terminal".into(),
        first_live_item_id: Some(live_id.clone()),
        after_replacement: false,
        handoff_preparation: HandoffPreparation::Available,
        handoff_text: None,
    });
    rollout_reconstruction::identity_from_compaction(&checkpoint)
        .expect("valid original live identity");
    let mut mail = InterAgentCommunication::new(
        AgentPath::root().join("worker").unwrap(),
        AgentPath::root(),
        Vec::new(),
        "mail".into(),
        true,
    )
    .to_model_input_item();
    mail.set_turn_id_if_missing("rolled-back");
    let mut items = vec![
        RolloutItem::Compacted(Box::new(checkpoint)),
        RolloutItem::ResponseItem(mail.into()),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
    ];
    let mut discarded = HashSet::new();
    // With preserved mail, the developer edit alone must select projection.
    let result = rollout_reconstruction::fork_recovery(
        &mut items,
        |_, item| preserve || !matches!(item, ResponseItem::AgentMessage { .. }),
        |_| true,
        &mut discarded,
    );
    if !keep_part {
        assert!(matches!(
            result,
            Err(crate::state::PostCompactRecoveryFailureClass::BoundaryMismatch)
        ));
        return;
    }
    result.expect("unrelated developer content still carries the original live identity");
    assert_eq!(discarded, HashSet::from([1, 2]));
    let RolloutItem::Compacted(record) = &items[0] else {
        unreachable!()
    };
    let history = record.replacement_history.as_ref().unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].id(), Some(&live_id));
    assert!(
        matches!(&history[0].item, ResponseItem::Message { content, .. }
        if matches!(content.as_slice(), [ContentItem::InputText { text }] if text == "persistent"))
    );
    assert_eq!(history[1].item, terminal);
    assert_eq!(
        record
            .post_compact_recovery
            .as_ref()
            .unwrap()
            .first_live_item_id
            .as_ref(),
        Some(&live_id)
    );
}

#[tokio::test]
async fn fork_rollback_projects_only_filtered_mail_effects() {
    let (session, turn) = make_session_and_context().await;
    let started = |id: &str| {
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: id.into(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: None,
                collaboration_mode_kind: ModeKind::Default,
            },
        ))
    };
    let rollback = RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
        num_turns: 1,
    }));
    let mut checkpoint: CompactedItem = serde_json::from_value(json!({"message":"base"})).unwrap();
    let predecessor = Uuid::now_v7().to_string();
    checkpoint.window_number = Some(1);
    checkpoint.first_window_id = Some(predecessor.clone());
    checkpoint.previous_window_id = Some(predecessor);
    checkpoint.window_id = Some(Uuid::now_v7().to_string());
    checkpoint.replacement_history = Some(annotated(vec![user_message("kept checkpoint")]));
    let mut items = vec![
        RolloutItem::Compacted(Box::new(checkpoint)),
        RolloutItem::WorldState(WorldStateItem::full(object!({"environment": "kept"}))),
        RolloutItem::TurnContext(turn.to_turn_context_item()),
        started("ordinary"),
        RolloutItem::ResponseItem(user_message("ordinary").into()),
        started("mail"),
        RolloutItem::WorldState(WorldStateItem::patch(object!({"environment":"discarded"}))),
        RolloutItem::ResponseItem(user_message("same segment, earlier input").into()),
        RolloutItem::ResponseItem(
            user_message("<environment_context><cwd>discarded</cwd></environment_context>").into(),
        ),
        RolloutItem::InterAgentCommunication(InterAgentCommunication::new(
            AgentPath::root().join("worker").unwrap(),
            AgentPath::root(),
            Vec::new(),
            "discarded mail".into(),
            true,
        )),
        RolloutItem::ResponseItem(assistant_message("discarded answer").into()),
        rollback.clone(),
        started("later"),
        RolloutItem::ResponseItem(user_message("surviving input").into()),
    ];
    for nested in [false, true] {
        if nested {
            // An unnumbered replacement cannot bound the reverse scan. Its segment
            // must not become the child's active replacement when the marker goes.
            let mut discarded_checkpoint: CompactedItem =
                serde_json::from_value(json!({"message": "discarded replacement"})).unwrap();
            discarded_checkpoint.replacement_history =
                Some(annotated(vec![user_message("discarded replacement")]));
            items.insert(
                items.len() - 3,
                RolloutItem::Compacted(Box::new(discarded_checkpoint)),
            );
            items.insert(items.len() - 2, rollback.clone());
        }
        let source = session
            .reconstruct_history_from_rollout(&turn, &items)
            .await;
        let mut discarded = HashSet::new();
        rollout_reconstruction::fork_recovery(
            &mut items,
            keep_except_mail,
            |_| true,
            &mut discarded,
        )
        .unwrap();
        let projected = items
            .iter()
            .enumerate()
            .filter(|(index, _)| !discarded.contains(index))
            .map(|(_, item)| item.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            projected
                .iter()
                .filter(|item| matches!(item, RolloutItem::EventMsg(EventMsg::ThreadRolledBack(_))))
                .count(),
            0
        );
        assert_eq!(
            projected
                .iter()
                .filter(|item| matches!(item, RolloutItem::Compacted(_)))
                .count(),
            1
        );
        assert!(matches!(
            &projected[..3],
            [
                RolloutItem::Compacted(_),
                RolloutItem::WorldState(_),
                RolloutItem::TurnContext(_)
            ]
        ));
        let child = session
            .reconstruct_history_from_rollout(&turn, &projected)
            .await;
        assert_eq!(
            child
                .history
                .iter()
                .map(|entry| &entry.item)
                .collect::<Vec<_>>(),
            source
                .history
                .iter()
                .map(|entry| &entry.item)
                .collect::<Vec<_>>(),
        );
        assert_eq!(child.world_state_baseline, source.world_state_baseline);
        assert_eq!(
            child.history.last().unwrap().item,
            user_message("surviving input")
        );
        assert_eq!(
            child
                .history
                .iter()
                .any(|entry| entry.item == user_message("same segment, earlier input")),
            !nested
        );
    }
}

#[tokio::test]
async fn reconstruct_history_rollback_counts_inter_agent_assistant_turns() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context_item = turn_context.to_turn_context_item();
    let first_turn_id = first_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let assistant_turn_id = "assistant-instruction-turn".to_string();
    let assistant_turn_context = TurnContextItem {
        turn_id: Some(assistant_turn_id.clone()),
        ..first_context_item.clone()
    };
    let assistant_instruction = inter_agent_assistant_message("continue");
    let assistant_reply = assistant_message("worker reply");

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: first_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "turn 1 user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(first_context_item.clone()),
        RolloutItem::ResponseItem(user_message("turn 1 user").into()),
        RolloutItem::ResponseItem(assistant_message("turn 1 assistant").into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: first_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: assistant_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::TurnContext(assistant_turn_context),
        RolloutItem::ResponseItem(assistant_instruction.into()),
        RolloutItem::ResponseItem(assistant_reply.into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: assistant_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
        )),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed.history,
        annotated(vec![
            user_message("turn 1 user"),
            assistant_message("turn 1 assistant")
        ])
    );
    assert_eq!(
        reconstructed.previous_turn_settings,
        Some(PreviousTurnSettings {
            model: turn_context.model_info().slug.clone(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert_eq!(
        serde_json::to_value(reconstructed.reference_context_item)
            .expect("serialize reconstructed reference context item"),
        serde_json::to_value(Some(first_context_item))
            .expect("serialize expected reference context item")
    );
}

#[tokio::test]
async fn reconstruct_history_rollback_clears_history_and_metadata_when_exceeding_user_turns() {
    let (session, turn_context) = make_session_and_context().await;
    let only_context_item = turn_context.to_turn_context_item();
    let only_turn_id = only_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: only_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "only user".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(only_context_item),
        RolloutItem::ResponseItem(user_message("only user").into()),
        RolloutItem::ResponseItem(assistant_message("only assistant").into()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: only_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 99 },
        )),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(reconstructed.history, Vec::new());
    assert_eq!(reconstructed.previous_turn_settings, None);
    assert!(reconstructed.reference_context_item.is_none());
    assert!(reconstructed.turn_attribution.is_none());
}

#[tokio::test]
async fn record_initial_history_resumed_rollback_skips_only_user_turns() {
    let (session, turn_context) = make_session_and_context().await;
    let previous_context_item = turn_context.to_turn_context_item();
    let user_turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let standalone_turn_id = "standalone-task-turn".to_string();
    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: user_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: user_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        // Standalone task turn (no UserMessage) should not consume rollback skips.
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: standalone_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: standalone_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
        )),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(session.previous_turn_settings().await, None);
    assert!(session.reference_context_item().await.is_none());
}

#[tokio::test]
async fn record_initial_history_resumed_rollback_drops_incomplete_user_turn_compaction_metadata() {
    let (session, turn_context) = make_session_and_context().await;
    let previous_context_item = turn_context.to_turn_context_item();
    let previous_turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let incomplete_turn_id = "incomplete-compacted-user-turn".to_string();

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: previous_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(previous_context_item.clone()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: previous_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: incomplete_turn_id,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "rolled back".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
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
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
        )),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: turn_context.model_info().slug.clone(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert_eq!(
        serde_json::to_value(session.reference_context_item().await)
            .expect("serialize seeded reference context item"),
        serde_json::to_value(Some(previous_context_item))
            .expect("serialize expected reference context item")
    );
    assert_eq!(
        session.state.lock().await.post_compact_recovery,
        PostCompactRecoveryRuntimeState::Absent
    );
}

#[derive(Clone, Copy)]
enum MissingContextBaseline {
    BareTurnContext,
    WorldStatePatch,
    CompactedSnapshot,
}

#[test_case(MissingContextBaseline::BareTurnContext; "bare turn context")]
#[test_case(MissingContextBaseline::WorldStatePatch; "patch without a full snapshot")]
#[test_case(MissingContextBaseline::CompactedSnapshot; "full snapshot before compaction")]
#[tokio::test]
async fn record_initial_history_requires_surviving_full_snapshot_without_user_turn(
    baseline: MissingContextBaseline,
) {
    let (session, turn_context) = make_session_and_context().await;
    let mut rollout_items = match baseline {
        MissingContextBaseline::BareTurnContext => Vec::new(),
        MissingContextBaseline::WorldStatePatch => {
            vec![RolloutItem::WorldState(WorldStateItem::patch(object!({})))]
        }
        MissingContextBaseline::CompactedSnapshot => vec![
            RolloutItem::WorldState(WorldStateItem::full(object!({}))),
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: String::new(),
                replacement_history: Some(Vec::new()),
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
        ],
    };
    rollout_items.push(RolloutItem::TurnContext(
        turn_context.to_turn_context_item(),
    ));

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert!(session.reference_context_item().await.is_none());
}

#[tokio::test]
async fn record_initial_history_resumed_does_not_seed_reference_context_item_after_compaction() {
    let (session, turn_context) = make_session_and_context().await;
    let previous_context_item = turn_context.to_turn_context_item();
    let rollout_items = vec![
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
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
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(session.previous_turn_settings().await, None);
    assert!(session.reference_context_item().await.is_none());
}

#[tokio::test]
async fn reconstruct_history_restores_initial_window_from_session_meta() {
    let (session, turn_context) = make_session_and_context().await;
    let thread_id = ThreadId::default();
    let initial_window_id = Uuid::now_v7();
    let rollout_items = vec![RolloutItem::SessionMeta(Box::new(SessionMetaLine {
        meta: SessionMeta {
            session_id: thread_id.into(),
            id: thread_id,
            context_window: Some(SessionContextWindow {
                window_id: initial_window_id.to_string(),
            }),
            ..SessionMeta::default()
        },
        git: None,
    }))];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(reconstructed.window_number, 0);
    assert_eq!(reconstructed.first_window_id, Some(initial_window_id));
    assert_eq!(reconstructed.previous_window_id, None);
    assert_eq!(reconstructed.window_id, Some(initial_window_id));
}

#[tokio::test]
async fn reconstruct_history_prefers_compacted_window_over_session_meta() {
    let (session, turn_context) = make_session_and_context().await;
    let thread_id = ThreadId::default();
    let initial_window_id = Uuid::now_v7();
    let compacted_first_window_id = Uuid::now_v7();
    let compacted_previous_window_id = Uuid::now_v7();
    let compacted_window_id = Uuid::now_v7();
    let rollout_items = vec![
        RolloutItem::SessionMeta(Box::new(SessionMetaLine {
            meta: SessionMeta {
                session_id: thread_id.into(),
                id: thread_id,
                context_window: Some(SessionContextWindow {
                    window_id: initial_window_id.to_string(),
                }),
                ..SessionMeta::default()
            },
            git: None,
        })),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
            retained_context: None,
            guardian_history: None,
            mcp_resource_origins: None,
            window_number: Some(2),
            first_window_id: Some(compacted_first_window_id.to_string()),
            previous_window_id: Some(compacted_previous_window_id.to_string()),
            window_id: Some(compacted_window_id.to_string()),
            post_compact_recovery: None,
            compaction_response_id: None,
            latest_token_usage_record: None,
            resume_metadata: None,
        })),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(reconstructed.window_number, 2);
    assert_eq!(
        reconstructed.first_window_id,
        Some(compacted_first_window_id)
    );
    assert_eq!(
        reconstructed.previous_window_id,
        Some(compacted_previous_window_id)
    );
    assert_eq!(reconstructed.window_id, Some(compacted_window_id));
}

#[tokio::test]
async fn reconstruct_history_replays_world_state_from_latest_compaction_window() {
    let (session, turn_context) = make_session_and_context().await;
    let rollout_items = completed_user_turn_rollout(
        turn_context.to_turn_context_item(),
        vec![
            RolloutItem::WorldState(WorldStateItem::full(object!({
                "environment": {"status": "old"}
            }))),
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: String::new(),
                replacement_history: Some(Vec::new()),
                retained_context: None,
                guardian_history: None,
                mcp_resource_origins: None,
                window_number: Some(1),
                first_window_id: None,
                previous_window_id: None,
                window_id: None,
                post_compact_recovery: None,
                compaction_response_id: None,
                latest_token_usage_record: None,
                resume_metadata: None,
            })),
            RolloutItem::WorldState(WorldStateItem::full(object!({
                "environment": {"status": "starting", "cwd": "/workspace"}
            }))),
            RolloutItem::WorldState(WorldStateItem::patch(object!({
                "environment": {"status": "ready"}
            }))),
        ],
    );

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        serde_json::to_value(reconstructed.world_state_baseline)
            .expect("serialize reconstructed world state"),
        json!({
            "environment": {"status": "ready", "cwd": "/workspace"}
        })
    );
}

#[derive(Clone, Copy)]
enum CompactionFormat {
    Current,
    Legacy,
}

#[test_case(CompactionFormat::Current; "current compactions")]
#[test_case(CompactionFormat::Legacy; "legacy compactions")]
#[tokio::test]
async fn bounded_replay_matches_full_replay_after_empty_turn_compactions(
    compaction_format: CompactionFormat,
) {
    let (session, turn_context) = make_session_and_context().await;
    let session_meta = SessionMetaLine {
        meta: SessionMeta {
            history_mode: codex_protocol::protocol::ThreadHistoryMode::Paginated,
            ..Default::default()
        },
        git: None,
    };
    let initial_context = turn_context.to_turn_context_item();
    let mut rollout_items = vec![RolloutItem::SessionMeta(Box::new(session_meta.clone()))];
    rollout_items.extend(completed_user_turn_rollout(
        initial_context.clone(),
        vec![RolloutItem::ResponseItem(
            user_message("original task").into(),
        )],
    ));
    let window_ids = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
    let current = matches!(compaction_format, CompactionFormat::Current);
    let mut latest_compaction_index = 0;
    for window_number in 1..=2 {
        let mut context = initial_context.clone();
        context.turn_id = Some(format!("wake-{window_number}"));
        context.model = format!("model-{window_number}");
        context.comp_hash = Some(format!("hash-{window_number}"));
        context.realtime_active = Some(window_number == 2);
        let mut wake_items = completed_user_turn_rollout(
            context.clone(),
            vec![
                RolloutItem::Compacted(Box::new(CompactedItem {
                    message: String::new(),
                    replacement_history: Some(annotated(vec![object!({
                        "type": "compaction",
                        "id": format!("checkpoint-{window_number}"),
                        "encrypted_content": format!("summary-{window_number}"),
                    })])),
                    retained_context: None,
                    guardian_history: Some(codex_history::GuardianHistoryCheckpoint(vec![
                        user_message("original task").into(),
                    ])),
                    mcp_resource_origins: None,
                    window_number: Some(window_number as u64),
                    first_window_id: Some(window_ids[0].to_string()),
                    previous_window_id: Some(window_ids[window_number - 1].to_string()),
                    window_id: Some(window_ids[window_number].to_string()),
                    post_compact_recovery: None,
                    compaction_response_id: None,
                    latest_token_usage_record: None,
                    resume_metadata: current.then(|| codex_history::CompactionResumeMetadata {
                        dynamic_tools: None,
                        multi_agent_version: None,
                        last_started_turn_id: Some(format!("wake-{window_number}")),
                        turn_attribution: None,
                        previous_turn_settings: Some(PreviousTurnSettings {
                            model: format!("metadata-model-{window_number}"),
                            comp_hash: Some(format!("metadata-hash-{window_number}")),
                            cyber_access_program: None,
                            realtime_active: Some(false),
                        }),
                    }),
                })),
                RolloutItem::WorldState(WorldStateItem::full(object!({
                    "environment": {"window": window_number, "status": "starting"}
                }))),
                RolloutItem::TurnContext(context),
                RolloutItem::ResponseItem(assistant_message("continued working").into()),
                RolloutItem::WorldState(WorldStateItem::patch(object!({
                    "environment": {"status": "ready"}
                }))),
            ],
        );
        // Clock wakes have no user-message boundary, and the next wait interrupts the turn.
        wake_items.retain(|item| {
            !matches!(
                item,
                RolloutItem::EventMsg(EventMsg::UserMessage(_) | EventMsg::TurnComplete(_))
            )
        });
        wake_items.push(RolloutItem::EventMsg(EventMsg::TurnAborted(
            codex_protocol::protocol::TurnAbortedEvent {
                root_turn_id: None,
                turn_id: Some(format!("wake-{window_number}")),
                reason: TurnAbortReason::Interrupted,
                error: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
            },
        )));
        latest_compaction_index = rollout_items.len()
            + wake_items
                .iter()
                .position(|item| matches!(item, RolloutItem::Compacted(_)))
                .expect("wake compaction");
        rollout_items.extend(wake_items);
    }

    let mut scan = ModelContextScan::default();
    let cutoff = rollout_items
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, item)| {
            matches!(scan.push(item.clone()), ModelContextScanProgress::Complete).then_some(index)
        });
    assert_eq!(cutoff, Some(latest_compaction_index));
    let bounded_source_start =
        cutoff.expect("bounded replay should start at the latest compaction");
    let mut bounded_items = scan.finish();
    bounded_items.insert(0, RolloutItem::SessionMeta(Box::new(session_meta)));
    let full = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;
    let bounded = session
        .reconstruct_history_from_rollout(&turn_context, &bounded_items)
        .await;
    assert_eq!(
        bounded.guardian_history.as_ref(),
        Some(&codex_history::GuardianHistoryCheckpoint(vec![
            user_message("original task").into(),
            assistant_message("continued working").into()
        ])),
    );
    if current {
        assert_eq!(bounded.last_started_turn_id.as_deref(), Some("wake-2"));
        assert_eq!(
            bounded
                .previous_turn_settings
                .as_ref()
                .map(|settings| settings.model.as_str()),
            Some("metadata-model-2")
        );
    } else {
        assert_eq!(bounded.last_started_turn_id, None);
    }
    let full_latest_compaction_index = full.latest_surviving_compaction_index;
    let expected_bounded_compaction_index = full_latest_compaction_index.map(|full_index| {
        full_index
            .checked_sub(bounded_source_start)
            .expect("bounded replay must not precede its full replay checkpoint")
            + 1
    });
    assert_eq!(
        bounded.latest_surviving_compaction_index, expected_bounded_compaction_index,
        "each replay reports the surviving compaction relative to its own supplied slice"
    );
    assert_eq!(
        (
            &bounded.history,
            &bounded.retained_context,
            &bounded.guardian_history,
            &bounded.last_started_turn_id,
            &bounded.previous_turn_settings,
            &bounded.reference_context_item,
            &bounded.world_state_baseline,
            bounded.window_number,
            bounded.first_window_id,
            bounded.previous_window_id,
            bounded.window_id,
            &bounded.post_compact_recovery,
        ),
        (
            &full.history,
            &full.retained_context,
            &full.guardian_history,
            &full.last_started_turn_id,
            &full.previous_turn_settings,
            &full.reference_context_item,
            &full.world_state_baseline,
            full.window_number,
            full.first_window_id,
            full.previous_window_id,
            full.window_id,
            &full.post_compact_recovery,
        ),
    );
}

#[tokio::test]
async fn paginated_compaction_does_not_restore_missing_companions_from_older_history() {
    let (session, turn_context) = make_session_and_context().await;

    for resume_metadata in [None, Some(object!({}))] {
        let mut compacted: CompactedItem = object!({
            "message": "summary",
            "replacement_history": [assistant_message("summary")],
            "window_number": 1
        });
        compacted.resume_metadata = resume_metadata;
        let rollout_items = vec![
            RolloutItem::TurnContext(turn_context.to_turn_context_item()),
            RolloutItem::WorldState(WorldStateItem::full(object!({"older": true}))),
            RolloutItem::Compacted(Box::new(compacted)),
        ];

        let reconstructed = session
            .reconstruct_history_from_rollout(&turn_context, &rollout_items)
            .await;

        assert_eq!(reconstructed.previous_turn_settings, None);
        assert_eq!(reconstructed.reference_context_item, None);
        assert_eq!(reconstructed.turn_attribution, None);
        assert_eq!(reconstructed.world_state_baseline, None);
    }
}

#[derive(Clone, Copy)]
enum AttributionEvidence {
    StartAndContext,
    StartOnly,
}

#[test_case(AttributionEvidence::StartAndContext; "late completion")]
#[test_case(AttributionEvidence::StartOnly; "late abort before current context")]
#[tokio::test]
async fn reconstruct_attribution_ignores_previous_turn_terminal(evidence: AttributionEvidence) {
    let (session, turn_context) = make_session_and_context().await;
    let older_attribution = turn_context.attribution();
    let expected: codex_history::TurnAttribution = object!({
        "turn_id": "current-turn",
        "turn_trigger": "automation",
        "parent_turn_id": "calling-turn",
        "root_turn_id": "root-turn",
        "initiating_agent_path": "/root/requester"
    });
    let mut current_context = turn_context.to_turn_context_item();
    current_context.turn_id = Some(expected.turn_id.clone());
    current_context.root_turn_id = expected.root_turn_id.clone();
    let mut rollout = completed_user_turn_rollout(turn_context.to_turn_context_item(), Vec::new());
    let RolloutItem::EventMsg(EventMsg::TurnStarted(start)) = &mut rollout[0] else {
        panic!("expected previous turn start");
    };
    start.turn_attribution = Some(older_attribution.clone());
    let mut late_terminal = rollout.pop().expect("previous turn completion");
    let mut current = completed_user_turn_rollout(current_context, Vec::new());
    current.pop().expect("current turn completion");
    let RolloutItem::EventMsg(EventMsg::TurnStarted(start)) = &mut current[0] else {
        panic!("expected current turn start");
    };
    start.turn_attribution = Some(expected.clone());
    if matches!(evidence, AttributionEvidence::StartOnly) {
        current.truncate(1);
        late_terminal = RolloutItem::EventMsg(EventMsg::TurnAborted(object!({
            "turn_id": older_attribution.turn_id,
            "reason": "interrupted"
        })));
    }
    rollout.extend(current);
    rollout.push(late_terminal);

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout)
        .await;
    assert_eq!(reconstructed.turn_attribution, Some(expected));

    if matches!(evidence, AttributionEvidence::StartAndContext) {
        rollout.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            ThreadRolledBackEvent { num_turns: 1 },
        )));
        let rolled_back = session
            .reconstruct_history_from_rollout(&turn_context, &rollout)
            .await;
        assert_eq!(rolled_back.turn_attribution, Some(older_attribution));
    }
}

#[test_case(Some("current-turn"); "continuation marker retained")]
#[test_case(None; "continuation marker cleared")]
#[tokio::test]
async fn reconstruct_attribution_ignores_previous_terminal_after_checkpoint(
    last_started_turn_id: Option<&str>,
) {
    let (session, turn_context) = make_session_and_context().await;
    let expected: codex_history::TurnAttribution = object!({
        "turn_id": "current-turn",
        "turn_trigger": "automation",
        "parent_turn_id": "calling-turn",
        "root_turn_id": "root-turn"
    });
    let mut context = turn_context.to_turn_context_item();
    context.turn_id = Some(expected.turn_id.clone());
    context.root_turn_id = expected.root_turn_id.clone();
    let settings: PreviousTurnSettings = object!({"model": "checkpoint-model"});
    let late_terminal =
        completed_user_turn_rollout(turn_context.to_turn_context_item(), Vec::new())
            .pop()
            .expect("previous turn completion");
    let mut rollout = vec![
        RolloutItem::Compacted(Box::new(object!({
            "message": "summary",
            "replacement_history": [user_message("original work")],
            "window_number": 1,
            "resume_metadata": {
                "last_started_turn_id": last_started_turn_id,
                "turn_attribution": expected,
                "previous_turn_settings": settings
            }
        }))),
        RolloutItem::ResponseItem(user_message("continued work").into()),
        RolloutItem::TurnContext(context.clone()),
        late_terminal,
    ];
    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout)
        .await;
    assert_eq!(reconstructed.turn_attribution, Some(expected));
    assert_eq!(reconstructed.reference_context_item, Some(context));
    assert_eq!(reconstructed.previous_turn_settings, Some(settings));
    assert_eq!(
        reconstructed.last_started_turn_id.as_deref(),
        last_started_turn_id
    );

    rollout.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
        ThreadRolledBackEvent { num_turns: 1 },
    )));
    let rolled_back = session
        .reconstruct_history_from_rollout(&turn_context, &rollout)
        .await;
    assert_eq!(rolled_back.turn_attribution, None);
}

#[test_case(false, false; "completion before next turn")]
#[test_case(true, false; "completion after next turn starts")]
#[test_case(true, true; "late completion without checkpoint turn identity")]
#[tokio::test]
async fn completed_turn_suffix_after_compaction_overrides_resume_metadata(
    late_completion: bool,
    legacy_checkpoint: bool,
) {
    let (session, turn_context) = make_session_and_context().await;
    let mut newer_context = turn_context.to_turn_context_item();
    newer_context.turn_id = Some("newer-turn".to_string());
    newer_context.model = "newer-model".to_string();
    newer_context.comp_hash = Some("newer-hash".to_string());
    let checkpoint_attribution = (!legacy_checkpoint).then(|| codex_history::TurnAttribution {
        turn_id: "newer-turn".to_string(),
        turn_trigger: Some("automation".to_string()),
        parent_turn_id: None,
        initiating_agent_path: None,
        root_turn_id: None,
    });
    let expected_settings = PreviousTurnSettings {
        model: newer_context.model.clone(),
        comp_hash: newer_context.comp_hash.clone(),
        cyber_access_program: None,
        realtime_active: newer_context.realtime_active,
    };
    let mut rollout_items = vec![
        RolloutItem::Compacted(Box::new(object!({
            "message": "summary",
            "replacement_history": [user_message("seed"), assistant_message("summary")],
            "window_number": 1,
            "resume_metadata": {
                "last_started_turn_id": checkpoint_attribution.as_ref().map(|value| value.turn_id.as_str()),
                "turn_attribution": checkpoint_attribution,
                "previous_turn_settings": {
                    "model": "metadata-model",
                    "comp_hash": "metadata-hash"
                }
            }
        }))),
        RolloutItem::WorldState(WorldStateItem::full(object!({}))),
    ];
    // The bounded suffix starts at the compaction, so the turn start and user input are already in
    // replacement history. Its context and completion still make its settings authoritative.
    rollout_items.extend(
        completed_user_turn_rollout(newer_context.clone(), Vec::new())
            .into_iter()
            .skip(2),
    );
    let next_attribution: Option<codex_history::TurnAttribution> =
        late_completion.then(|| object!({"turn_id": "next-turn", "turn_trigger": "user"}));
    if let Some(attribution) = &next_attribution {
        rollout_items.insert(
            rollout_items.len() - 1,
            RolloutItem::EventMsg(EventMsg::TurnStarted(object!({
                "turn_id": attribution.turn_id,
                "turn_attribution": attribution
            }))),
        );
    }

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed.previous_turn_settings,
        Some(expected_settings)
    );
    assert_eq!(
        reconstructed.turn_attribution,
        next_attribution.or(checkpoint_attribution)
    );
    assert_eq!(
        reconstructed.reference_context_item,
        Some(newer_context.clone())
    );

    // A rollback of a newer user turn restores the checkpoint's older regular turn.
    let RolloutItem::Compacted(checkpoint) = &mut rollout_items[0] else {
        panic!("expected checkpoint");
    };
    let metadata = checkpoint
        .resume_metadata
        .as_mut()
        .expect("resume metadata");
    let older_attribution: codex_history::TurnAttribution =
        object!({"turn_id": "older-turn", "turn_trigger": "automation"});
    metadata.turn_attribution = Some(older_attribution.clone());
    rollout_items.truncate(1);
    rollout_items.extend(completed_user_turn_rollout(newer_context, Vec::new()));
    rollout_items.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
        codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
    )));
    let rolled_back = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;
    assert_eq!(rolled_back.turn_attribution, Some(older_attribution));
}

#[tokio::test]
async fn reconstruct_history_preserves_legacy_compaction_count_with_session_meta_window() {
    let (session, turn_context) = make_session_and_context().await;
    let thread_id = ThreadId::default();
    let initial_window_id = Uuid::now_v7();
    let rollout_items = vec![
        RolloutItem::SessionMeta(Box::new(SessionMetaLine {
            meta: SessionMeta {
                session_id: thread_id.into(),
                id: thread_id,
                context_window: Some(SessionContextWindow {
                    window_id: initial_window_id.to_string(),
                }),
                ..SessionMeta::default()
            },
            git: None,
        })),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: "legacy summary".to_string(),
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
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(reconstructed.window_number, 1);
    assert_eq!(reconstructed.first_window_id, None);
    assert_eq!(reconstructed.previous_window_id, None);
    assert_eq!(reconstructed.window_id, None);
}

#[tokio::test]
async fn reconstruct_history_legacy_compaction_without_replacement_history_does_not_inject_current_initial_context()
 {
    let (session, turn_context) = make_session_and_context().await;
    let answer = codex_history::RetainedContextEvent::VerifiedAnswer {
        answer: codex_history::VerifiedAnswer {
            turn_id: "legacy-turn".to_owned(),
            call_id: "ask-1".to_owned(),
            questions: vec![codex_history::VerifiedQuestionAnswer {
                question: "Upload?".to_owned(),
                answer: "Only privately.".to_owned(),
            }],
        },
        acceptance_order: None,
    };
    let mut retained = codex_history::RetainedContext::default();
    retained.record_user_message(
        codex_history::RetainedUserMessage {
            phase: None,
            origin: codex_history::UserInputOrigin::User,
            turn_id: String::new(),
            message_id: None,
            text: "before compact".to_owned(),
            complete: false,
        },
        codex_history::RetainedInputSource::Local(None),
    );
    retained.record(&answer);
    let rollout_items = vec![
        RolloutItem::ResponseItem(user_message("before compact").into()),
        RolloutItem::ResponseItem(assistant_message("assistant reply").into()),
        RolloutItem::RetainedContext(answer),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: "legacy summary".to_string(),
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
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed.history,
        // Merge-safety anchor: legacy replay preserves compaction-output provenance on the synthetic summary without marking original user authorization.
        vec![
            ResponseItemEnvelope::new(user_message("before compact")),
            ResponseItemEnvelope {
                item: ContextualUserFragment::into(CompactionSummary::new("legacy summary")),
                metadata: Some(codex_history::CodexHarnessMetadata {
                    compaction_output: true,
                    ..Default::default()
                }),
            },
        ]
    );
    assert!(reconstructed.reference_context_item.is_none());
    assert_eq!(reconstructed.retained_context, retained);
}

#[tokio::test]
async fn reconstruct_history_legacy_compaction_without_replacement_history_clears_later_reference_context_item()
 {
    let (session, turn_context) = make_session_and_context().await;
    let current_context_item = turn_context.to_turn_context_item();
    let current_turn_id = current_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let rollout_items = vec![
        RolloutItem::ResponseItem(user_message("before compact").into()),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: "legacy summary".to_string(),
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
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: current_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "after legacy compact".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(current_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: current_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert!(reconstructed.reference_context_item.is_none());
}

#[tokio::test]
async fn record_initial_history_resumed_turn_context_after_compaction_reestablishes_reference_context_item()
 {
    let (session, turn_context) = make_session_and_context().await;
    let previous_model = "previous-rollout-model";
    let previous_context_item = TurnContextItem {
        turn_id: Some(turn_context.sub_id.clone()),
        root_turn_id: Some("root-turn".to_string()),
        disabled_plugin_ids: None,
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        approval_policy: turn_context.approval_policy(),
        approvals_reviewer: None,
        sandbox_policy: turn_context.sandbox_policy(),
        permission_profile: None,
        active_permission_profile: None,
        file_system_sandbox_policy: None,
        model: previous_model.to_string(),
        comp_hash: None,
        collaboration_mode: Some(turn_context.collaboration_mode()),
        multi_agent_version: None,
        realtime_active: Some(turn_context.realtime_active),
        cyber_access_program: None,
        effort: turn_context.reasoning_effort().cloned(),
        summary: Some(codex_protocol::config_types::ReasoningSummary::None),
    };
    let previous_turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: previous_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        // Compaction clears baseline until a later TurnContextItem re-establishes it.
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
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
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: previous_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: previous_model.to_string(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert_eq!(
        serde_json::to_value(session.reference_context_item().await)
            .expect("serialize seeded reference context item"),
        serde_json::to_value(Some(TurnContextItem {
            turn_id: Some(turn_context.sub_id.clone()),
            root_turn_id: Some("root-turn".to_string()),
            disabled_plugin_ids: None,
            #[allow(deprecated)]
            cwd: turn_context.cwd.clone(),
            approval_policy: turn_context.approval_policy(),
            approvals_reviewer: None,
            sandbox_policy: turn_context.sandbox_policy(),
            permission_profile: None,
            active_permission_profile: None,
            file_system_sandbox_policy: None,
            model: previous_model.to_string(),
            comp_hash: None,
            collaboration_mode: Some(turn_context.collaboration_mode()),
            multi_agent_version: None,
            realtime_active: Some(turn_context.realtime_active),
            cyber_access_program: None,
            effort: turn_context.reasoning_effort().cloned(),
            summary: Some(codex_protocol::config_types::ReasoningSummary::None),
        }))
        .expect("serialize expected reference context item")
    );
}

#[tokio::test]
async fn record_initial_history_resumed_aborted_turn_without_id_clears_active_turn_for_compaction_accounting()
 {
    let (session, turn_context) = make_session_and_context().await;
    let previous_model = "previous-rollout-model";
    let previous_context_item = TurnContextItem {
        turn_id: Some(turn_context.sub_id.clone()),
        root_turn_id: None,
        disabled_plugin_ids: None,
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        approval_policy: turn_context.approval_policy(),
        approvals_reviewer: None,
        sandbox_policy: turn_context.sandbox_policy(),
        permission_profile: None,
        active_permission_profile: None,
        file_system_sandbox_policy: None,
        model: previous_model.to_string(),
        comp_hash: None,
        collaboration_mode: Some(turn_context.collaboration_mode()),
        multi_agent_version: None,
        realtime_active: Some(turn_context.realtime_active),
        cyber_access_program: None,
        effort: turn_context.reasoning_effort().cloned(),
        summary: Some(codex_protocol::config_types::ReasoningSummary::None),
    };
    let previous_turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let aborted_turn_id = "aborted-turn-without-id".to_string();

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: previous_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: previous_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: aborted_turn_id,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "aborted".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnAborted(
            codex_protocol::protocol::TurnAbortedEvent {
                root_turn_id: None,
                turn_id: None,
                started_at: None,
                reason: TurnAbortReason::Interrupted,
                error: None,
                completed_at: None,
                duration_ms: None,
            },
        )),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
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
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: previous_model.to_string(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert!(session.reference_context_item().await.is_none());
}

#[tokio::test]
async fn record_initial_history_resumed_unmatched_abort_preserves_active_turn_for_later_turn_context()
 {
    let (session, turn_context) = make_session_and_context().await;
    let previous_context_item = turn_context.to_turn_context_item();
    let previous_turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let current_model = "current-rollout-model";
    let current_turn_id = "current-turn".to_string();
    let unmatched_abort_turn_id = "other-turn".to_string();
    let current_context_item = TurnContextItem {
        turn_id: Some(current_turn_id.clone()),
        root_turn_id: None,
        disabled_plugin_ids: None,
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        approval_policy: turn_context.approval_policy(),
        approvals_reviewer: None,
        sandbox_policy: turn_context.sandbox_policy(),
        permission_profile: None,
        active_permission_profile: None,
        file_system_sandbox_policy: None,
        model: current_model.to_string(),
        comp_hash: None,
        collaboration_mode: Some(turn_context.collaboration_mode()),
        multi_agent_version: None,
        realtime_active: Some(turn_context.realtime_active),
        cyber_access_program: None,
        effort: turn_context.reasoning_effort().cloned(),
        summary: Some(codex_protocol::config_types::ReasoningSummary::None),
    };

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: previous_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: previous_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: current_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "current".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnAborted(
            codex_protocol::protocol::TurnAbortedEvent {
                root_turn_id: None,
                turn_id: Some(unmatched_abort_turn_id),
                started_at: None,
                reason: TurnAbortReason::Interrupted,
                error: None,
                completed_at: None,
                duration_ms: None,
            },
        )),
        RolloutItem::TurnContext(current_context_item.clone()),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: current_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: current_model.to_string(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert_eq!(
        serde_json::to_value(session.reference_context_item().await)
            .expect("serialize seeded reference context item"),
        serde_json::to_value(Some(current_context_item))
            .expect("serialize expected reference context item")
    );
}

#[tokio::test]
async fn record_initial_history_resumed_trailing_incomplete_turn_compaction_clears_reference_context_item()
 {
    let (session, turn_context) = make_session_and_context().await;
    let previous_model = "previous-rollout-model";
    let previous_context_item = TurnContextItem {
        turn_id: Some(turn_context.sub_id.clone()),
        root_turn_id: None,
        disabled_plugin_ids: None,
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        approval_policy: turn_context.approval_policy(),
        approvals_reviewer: None,
        sandbox_policy: turn_context.sandbox_policy(),
        permission_profile: None,
        active_permission_profile: None,
        file_system_sandbox_policy: None,
        model: previous_model.to_string(),
        comp_hash: None,
        collaboration_mode: Some(turn_context.collaboration_mode()),
        multi_agent_version: None,
        realtime_active: Some(turn_context.realtime_active),
        cyber_access_program: None,
        effort: turn_context.reasoning_effort().cloned(),
        summary: Some(codex_protocol::config_types::ReasoningSummary::None),
    };
    let previous_turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let incomplete_turn_id = "trailing-incomplete-turn".to_string();

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: previous_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: previous_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: incomplete_turn_id,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "incomplete".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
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
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: previous_model.to_string(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert!(session.reference_context_item().await.is_none());
}

#[tokio::test]
async fn record_initial_history_resumed_trailing_incomplete_turn_preserves_turn_context_item() {
    let (session, turn_context) = make_session_and_context().await;
    let current_context_item = turn_context.to_turn_context_item();
    let current_turn_id = current_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: current_turn_id,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "incomplete".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(current_context_item.clone()),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: turn_context.model_info().slug.clone(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert_eq!(
        serde_json::to_value(session.reference_context_item().await)
            .expect("serialize seeded reference context item"),
        serde_json::to_value(Some(current_context_item))
            .expect("serialize expected reference context item")
    );
}

#[tokio::test]
async fn record_initial_history_resumed_replaced_incomplete_compacted_turn_clears_reference_context_item()
 {
    let (session, turn_context) = make_session_and_context().await;
    let previous_model = "previous-rollout-model";
    let previous_context_item = TurnContextItem {
        turn_id: Some(turn_context.sub_id.clone()),
        root_turn_id: None,
        disabled_plugin_ids: None,
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        approval_policy: turn_context.approval_policy(),
        approvals_reviewer: None,
        sandbox_policy: turn_context.sandbox_policy(),
        permission_profile: None,
        active_permission_profile: None,
        file_system_sandbox_policy: None,
        model: previous_model.to_string(),
        comp_hash: None,
        collaboration_mode: Some(turn_context.collaboration_mode()),
        multi_agent_version: None,
        realtime_active: Some(turn_context.realtime_active),
        cyber_access_program: None,
        effort: turn_context.reasoning_effort().cloned(),
        summary: Some(codex_protocol::config_types::ReasoningSummary::None),
    };
    let previous_turn_id = previous_context_item
        .turn_id
        .clone()
        .expect("turn context should have turn_id");
    let compacted_incomplete_turn_id = "compacted-incomplete-turn".to_string();
    let replacing_turn_id = "replacing-turn".to_string();

    let rollout_items = vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: previous_turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "seed".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::TurnContext(previous_context_item),
        RolloutItem::EventMsg(EventMsg::TurnComplete(
            codex_protocol::protocol::TurnCompleteEvent {
                root_turn_id: None,
                turn_id: previous_turn_id,
                started_at: None,
                last_agent_message: None,
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )),
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: compacted_incomplete_turn_id,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
        RolloutItem::EventMsg(EventMsg::UserMessage(
            codex_protocol::protocol::UserMessageEvent {
                client_id: None,
                message: "compacted".to_string(),
                images: None,
                local_images: Vec::new(),
                text_elements: Vec::new(),
                ..Default::default()
            },
        )),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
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
        // A newer TurnStarted replaces the incomplete compacted turn without a matching
        // completion/abort for the old one.
        RolloutItem::EventMsg(EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_attribution: None,
                turn_id: replacing_turn_id,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: Some(128_000),
                collaboration_mode_kind: ModeKind::Default,
            },
        )),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            history_revision: None,
            conversation_id: ThreadId::default(),
            history: Arc::new(rollout_items),
            rollout_path: Some(PathBuf::from("/tmp/resume.jsonl")),
        }))
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            model: previous_model.to_string(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: Some(turn_context.realtime_active),
        })
    );
    assert!(session.reference_context_item().await.is_none());
}
