//! Stale prefixes are skipped or replaced with a fresh request according to caller intent.

use super::*;
use crate::compact_remote_v2::RemoteCompactV2Attempt;
use crate::context::world_state::WorldState;
use crate::session::CompactionPrefix;
use codex_login::CodexAuth;
use codex_protocol::models::ResponseItem;
use core_test_support::responses;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use pretty_assertions::assert_eq;
use test_case::test_case;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
enum HistoryChange {
    Replacement,
    Account,
}

async fn prepared_candidate(
    sess: &Session,
    step: &StepContext,
    original: &ResponseItem,
) -> BackgroundCompactionCandidate {
    let history = sess.clone_history().await;
    BackgroundCompactionCandidate {
        prefix: CompactionPrefix {
            generation: history.history_version(),
            len: history.annotated_items().len(),
            auth_owner_generation: sess.services.model_client.auth_owner_generation(),
        },
        model_info: Arc::clone(&step.settings.model_info),
        cutoff_world_state: Arc::new(WorldState::default()),
        attempt: RemoteCompactV2Attempt {
            trace_input_history: None,
            prompt_input: vec![original.clone()],
            prompt_input_metadata: vec![None],
            compaction_output: ResponseItem::Compaction {
                id: None,
                encrypted_content: "stale-summary".to_string(),
                internal_chat_message_metadata_passthrough: None,
            },
            compaction_response_id: "prepared".to_string(),
            token_usage: Some(TokenUsage {
                output_tokens: 777,
                cached_input_tokens: 9,
                cache_write_input_tokens: 5,
                ..Default::default()
            }),
        },
    }
}

#[test_case(HistoryChange::Replacement, CompactionFallback::Skip; "replacement optional")]
#[test_case(HistoryChange::Account, CompactionFallback::Skip; "account optional")]
#[test_case(HistoryChange::Account, CompactionFallback::BeforeInput { tokens: 100, foreground_required: false }; "optional pending input")]
#[test_case(HistoryChange::Replacement, CompactionFallback::Foreground; "replacement required")]
#[test_case(HistoryChange::Account, CompactionFallback::Foreground; "account required")]
#[tokio::test]
async fn prepared_prefix_rejection_respects_caller_intent(
    change: HistoryChange,
    fallback: CompactionFallback,
) {
    let server = responses::start_mock_server().await;
    let mut provider =
        codex_model_provider_info::built_in_model_providers(/*openai_base_url*/ None)["openai"]
            .clone();
    provider.base_url = Some(format!("{}/v1", server.uri()));
    provider.supports_websockets = false;
    let server_uri = server.uri();
    let (sess, turn, events) =
        crate::session::tests::make_session_and_context_with_auth_and_config_and_rx(
            CodexAuth::create_dummy_chatgpt_auth_for_testing(),
            Vec::new(),
            move |config| {
                config.model = Some("gpt-5.2".to_string());
                config.model_provider = provider;
                config.chatgpt_base_url = server_uri;
                let _ = config.features.disable(Feature::TokenBudget);
            },
        )
        .await;
    let requests = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            serde_json::json!({"type":"response.output_item.done", "item": {
                "type":"compaction", "encrypted_content":"fresh-summary"
            }}),
            serde_json::json!({"type":"response.completed", "response":{"id":"foreground"}}),
        ]),
    )
    .await;
    let step = sess
        .capture_step_context(turn, &CancellationToken::new())
        .await
        .expect("capture step");
    let original: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "original turn"}]
    }))
    .expect("user message");
    sess.replace_history(vec![original.clone()], /*reference_context_item*/ None)
        .await;
    let auth = sess.services.model_client.auth_owner_generation();
    let mut candidate = prepared_candidate(&sess, &step, &original).await;
    match change {
        HistoryChange::Replacement => {
            sess.replace_history(
                vec![original.clone(), original.clone()],
                /*reference_context_item*/ None,
            )
            .await;
        }
        HistoryChange::Account => {
            candidate.prefix.auth_owner_generation = Some(auth.unwrap_or_default().wrapping_add(1));
        }
    }
    // Rewritten histories still fit the captured length; length alone cannot reject them.
    let history = sess.clone_history().await;
    assert!(history.annotated_items().len() >= candidate.prefix.len);
    if !matches!(change, HistoryChange::Account) {
        assert_ne!(history.history_version(), candidate.prefix.generation);
    }
    let before = sess
        .clone_history()
        .await
        .raw_items()
        .cloned()
        .collect::<Vec<_>>();
    let window_before = sess.current_window().await;
    let mut analytics = CompactionAnalyticsDetails::default();
    let installed = run_compaction(
        &sess,
        &step,
        &step,
        /*client_session*/ None,
        &WorldState::default(),
        CompactionTurnMetadata::new(
            CompactionTrigger::Auto,
            CompactionReason::ContextLimit,
            CompactionImplementation::ResponsesCompactionV2,
            CompactionPhase::PreTurn,
        ),
        &mut analytics,
        /*started_item*/ false,
        &mut CompactionProgress::new(),
        Some(candidate),
        fallback,
        &CancellationToken::new(),
    )
    .await
    .expect("reject stale result without failing compaction");
    // The foreground response has no usage; stale candidate statistics must not leak.
    assert_eq!(
        (
            analytics.compaction_summary_tokens,
            analytics.cached_input_tokens,
            analytics.cache_write_input_tokens
        ),
        (None, None, None),
    );
    let after = sess
        .clone_history()
        .await
        .raw_items()
        .cloned()
        .collect::<Vec<_>>();
    let emitted = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    let started = emitted
        .iter()
        .filter_map(|event| match &event.msg {
            EventMsg::ItemStarted(event) => match &event.item {
                TurnItem::ContextCompaction(item) => Some(item.id.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    let phases = emitted
        .iter()
        .filter_map(|event| match &event.msg {
            EventMsg::ContextCompactionProgress { item_id, phase } => {
                Some((item_id.clone(), *phase))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    match fallback {
        CompactionFallback::Skip
        | CompactionFallback::BeforeInput {
            foreground_required: false,
            ..
        } => {
            assert!(!installed);
            assert!(started.is_empty());
            assert!(phases.is_empty());
            assert_eq!(analytics.retained_image_count, None);
            assert_eq!(requests.requests().len(), 0);
            assert_eq!(after, before);
            assert_eq!(sess.current_window().await, window_before);
        }
        CompactionFallback::Foreground
        | CompactionFallback::BeforeInput {
            foreground_required: true,
            ..
        } => {
            assert!(installed);
            assert_eq!(started.len(), 1);
            assert_eq!(
                phases,
                [
                    (started[0].clone(), ContextCompactionPhase::Compacting),
                    (started[0].clone(), ContextCompactionPhase::Installing),
                ]
            );
            assert_eq!(requests.requests().len(), 1);
            let summaries = after
                .iter()
                .filter_map(|item| match item {
                    ResponseItem::Compaction {
                        encrypted_content, ..
                    } => Some(encrypted_content.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(summaries, ["fresh-summary"]);
        }
    }
}

#[tokio::test]
async fn rejected_candidate_clears_progress_without_starting_an_item() {
    let (release, gate) = tokio::sync::oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![vec![StreamingSseChunk {
        gate: Some(gate),
        body: responses::sse(vec![
            responses::ev_assistant_message("handoff", "continue the task"),
            responses::ev_completed("handoff"),
        ]),
    }]])
    .await;
    let mut provider =
        codex_model_provider_info::built_in_model_providers(/*openai_base_url*/ None)["openai"]
            .clone();
    provider.base_url = Some(format!("{}/v1", server.uri()));
    provider.supports_websockets = false;
    let server_uri = server.uri().to_string();
    let (mut sess, turn, events) =
        crate::session::tests::make_session_and_context_with_auth_and_config_and_rx(
            CodexAuth::create_dummy_chatgpt_auth_for_testing(),
            Vec::new(),
            move |config| {
                config.model = Some("gpt-5.2".to_string());
                config.model_provider = provider;
                config.chatgpt_base_url = server_uri;
                config.features.disable(Feature::TokenBudget).unwrap();
            },
        )
        .await;
    crate::session::tests::attach_thread_persistence(
        Arc::get_mut(&mut sess).expect("unique test session"),
    )
    .await;
    let step = sess
        .capture_step_context(turn, &CancellationToken::new())
        .await
        .expect("capture step");
    let original: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "original turn"}]
    }))
    .expect("user message");
    sess.replace_history(vec![original.clone()], /*reference_context_item*/ None)
        .await;
    let candidate = prepared_candidate(&sess, &step, &original).await;
    let task_sess = Arc::clone(&sess);
    let task_step = Arc::clone(&step);
    let task = tokio::spawn(async move {
        let mut client = task_sess.services.model_client.new_session();
        crate::compact_remote_v2::run_inline_remote_auto_compact_task(
            task_sess,
            Arc::clone(&task_step),
            task_step,
            &mut client,
            Arc::new(WorldState::default()),
            CompactionReason::ContextLimit,
            CompactionPhase::PreTurn,
            Some(Box::new(candidate)),
            CompactionFallback::Skip,
            &CancellationToken::new(),
        )
        .await
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(1),
    )
    .await
    .expect("handoff request should reach the gate");
    let mut before_release = Vec::new();
    while let Ok(event) = events.try_recv() {
        before_release.push(event.msg);
    }
    let item_id = before_release
        .iter()
        .find_map(|event| match event {
            EventMsg::ContextCompactionProgress {
                item_id,
                phase: ContextCompactionPhase::PreparingHandoff,
            } => Some(item_id.clone()),
            _ => None,
        })
        .expect("preparation phase must be visible while synthesis is blocked");
    assert!(!before_release.iter().any(|event| matches!(
        event,
        EventMsg::ItemStarted(event) if matches!(&event.item, TurnItem::ContextCompaction(_))
    )));

    // Invalidate the prepared prefix after it passed the initial check but before installation.
    sess.replace_history(
        vec![original.clone(), original],
        /*reference_context_item*/ None,
    )
    .await;
    release.send(()).expect("release handoff");
    assert!(
        !task
            .await
            .expect("candidate task")
            .expect("stale candidate should be skipped")
    );
    let after_release = std::iter::from_fn(|| events.try_recv().ok())
        .map(|event| event.msg)
        .collect::<Vec<_>>();
    let phases = after_release
        .iter()
        .filter_map(|event| match event {
            EventMsg::ContextCompactionProgress {
                item_id: observed,
                phase,
            } => Some((observed.clone(), *phase)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        phases,
        [
            (item_id.clone(), ContextCompactionPhase::Installing),
            (item_id, ContextCompactionPhase::Cleared),
        ]
    );
    assert!(!after_release.iter().any(|event| matches!(
        event,
        EventMsg::ItemStarted(event) if matches!(&event.item, TurnItem::ContextCompaction(_))
    )));
    server.shutdown().await;
}

// Merge-safety anchor: a copied opaque suffix is not evidence of the prepared checkpoint's producer.
#[tokio::test]
async fn prepared_prefix_stamps_only_its_own_checkpoint_before_live_opaque_input() {
    let (sess, mut turn, _events) = crate::session::tests::make_session_and_context_with_rx().await;
    crate::session::tests::update_turn_settings_for_test(
        Arc::get_mut(&mut turn).unwrap(),
        |settings| {
            Arc::make_mut(&mut settings.model_info).comp_hash = Some("producer".into());
        },
    );
    let step = StepContext::for_test(Arc::clone(&turn));
    let original: ResponseItem = serde_json::from_value(serde_json::json!({
        "type":"message","role":"user","content":[{"type":"input_text","text":"original turn"}]
    }))
    .unwrap();
    sess.record_conversation_items(&turn, turn.model_info(), std::slice::from_ref(&original))
        .await;
    let candidate = prepared_candidate(&sess, &step, &original).await;
    let injected = ResponseItem::Compaction {
        id: None,
        encrypted_content: "injected".into(),
        internal_chat_message_metadata_passthrough: None,
    };
    sess.record_conversation_items(&turn, turn.model_info(), &[injected])
        .await;
    assert!(
        run_compaction(
            &sess,
            &step,
            &step,
            None,
            &WorldState::default(),
            CompactionTurnMetadata::new(
                CompactionTrigger::Auto,
                CompactionReason::ContextLimit,
                CompactionImplementation::ResponsesCompactionV2,
                CompactionPhase::PreTurn,
            ),
            &mut CompactionAnalyticsDetails::default(),
            false,
            &mut CompactionProgress::new(),
            Some(candidate),
            CompactionFallback::Skip,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
    );
    let history = sess.clone_history().await;
    let hashes = history
        .annotated_items()
        .iter()
        .filter_map(|entry| {
            let ResponseItem::Compaction {
                encrypted_content, ..
            } = &entry.item
            else {
                return None;
            };
            Some((
                encrypted_content.as_str(),
                entry.metadata.as_ref()?.compaction_model_hash.as_deref(),
            ))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        hashes,
        [("stale-summary", Some("producer")), ("injected", None)]
    );
}

#[tokio::test]
async fn prefix_installation_rejects_user_input_admitted_after_handoff_preparation() {
    let (sess, turn) = crate::session::tests::make_session_and_context().await;
    let turn = Arc::new(turn);
    let step = StepContext::for_test(Arc::clone(&turn));
    let original: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "before preparation"}]
    }))
    .expect("original user message");
    sess.record_conversation_items(&turn, turn.model_info(), &[original])
        .await;
    let prefix = {
        let history = sess.clone_history().await;
        CompactionPrefix {
            generation: history.history_version(),
            len: history.annotated_items().len(),
            auth_owner_generation: sess.services.model_client.auth_owner_generation(),
        }
    };
    let cancellation = CancellationToken::new();
    let prepared_handoff =
        prepare_pre_compact_handoff(&sess, &step, &mut CompactionProgress::new(), &cancellation)
            .await
            .expect("no-live preparation stays boundary-only")
            .handoff;
    let new_user: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "newly admitted after preparation"}]
    }))
    .expect("new user message");
    sess.record_conversation_items(&turn, turn.model_info(), &[new_user])
        .await;
    sess.record_user_goal_update(crate::context::UserGoalUpdate::Clear)
        .await
        .expect("accept a goal while the prepared source is stale");
    let before = sess.clone_history().await;
    let window_before = sess.current_window().await;
    let (window_number, window_ids) = sess.prepare_auto_compact_window().await;
    let manager = &sess.services.agents_md_manager;
    let applied = manager.get_loaded();
    let captured = crate::agents_md::LoadedAgentsMd::new_user(
        "only for the rejected window".to_string(),
        turn.config.cwd.join("AGENTS.md"),
    );
    let staged = manager
        .stage_compaction(&turn.config, &step.environments, Some(&captured))
        .await
        .unwrap();
    assert_ne!(staged.loaded(), applied.as_deref());
    let error = sess
        .replace_compacted_history_for_task(
            &cancellation,
            vec![ResponseItemEnvelope::new(ResponseItem::Compaction {
                id: None,
                encrypted_content: "must not install".to_string(),
                internal_chat_message_metadata_passthrough: None,
            })],
            step.to_turn_context_item(),
            Default::default(),
            Some(staged),
            CompactedHistoryInstallation::Prefix {
                prefix,
                window_number,
                window_ids,
                prepared_handoff,
                prefix_context: Vec::new(),
                initial_context: Vec::new(),
                reset_world_state_sections: Vec::new(),
                compaction_response_id: "prepared".to_string(),
                reviewer_compaction_hash: None,
                turn_context: &turn,
                started_item: None,
            },
        )
        .await
        .expect_err("a preserved suffix must not weaken handoff source validation");
    assert_eq!(manager.get_loaded(), applied);
    assert!(
        error
            .to_string()
            .contains("prepared pre-compaction handoff source no longer matches")
    );
    assert_eq!(
        sess.clone_history().await.annotated_items(),
        before.annotated_items()
    );
    assert_eq!(sess.current_window().await, window_before);
    let next_handoff =
        prepare_pre_compact_handoff(&sess, &step, &mut CompactionProgress::new(), &cancellation)
            .await
            .expect("capture source after rejection")
            .handoff;
    assert_eq!(next_handoff.undispatched_input_id(), None);
}
