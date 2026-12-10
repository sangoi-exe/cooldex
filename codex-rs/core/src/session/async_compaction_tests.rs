//! Cancellation prevents new speculation without cancelling session-owned work.

use super::*;
use codex_analytics::CompactionReason;
use codex_analytics::CompactionTrigger;
use codex_login::CodexAuth;
use codex_model_provider_info::ModelProviderCapabilities;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::ContextCompactionPhase;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TokenUsage;
use core_test_support::responses;
use pretty_assertions::assert_eq;

// Merge-safety anchor: a ready background candidate is adopted without reporting a foreground summarization.
#[test_case::test_case(CompactionTrigger::Auto; "optional ready adoption")]
#[test_case::test_case(CompactionTrigger::Manual; "manual ready reuse")]
#[tokio::test]
async fn cancelled_turn_skips_launch_but_preserves_existing_work(trigger: CompactionTrigger) {
    let phase = CompactionPhase::MidTurn;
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
                config.model_context_window = Some(100_000);
                config.model_auto_compact_token_limit = Some(90_000);
                config.model_provider = provider;
                config.chatgpt_base_url = server_uri;
                config.features.enable(Feature::AsyncCompaction).unwrap();
                config.features.disable(Feature::TokenBudget).unwrap();
            },
        )
        .await;
    let request = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            serde_json::json!({"type":"response.output_item.done", "item": {
                "type":"compaction", "encrypted_content":"prepared-summary"
            }}),
            responses::ev_completed("prepared"),
        ]),
    )
    .await;
    let turn_cancellation = CancellationToken::new();
    let step = sess
        .capture_step_context(Arc::clone(&turn), &turn_cancellation)
        .await
        .expect("capture step");
    let original: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "original turn"}]
    }))
    .expect("user message");
    sess.replace_history(vec![original], /*reference_context_item*/ None)
        .await;
    sess.update_token_usage_info(
        &turn,
        Some(&TokenUsage {
            input_tokens: 70_000,
            total_tokens: 70_000,
            ..Default::default()
        }),
        /*includes_reasoning*/ false,
    )
    .await
    .expect("record usage");
    let status = super::super::context_window::context_window_token_status(&sess, &turn).await;
    let world_state = Arc::new(WorldState::default());
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let auth = sess.services.model_client.auth_owner_generation();
    maybe_start(
        &sess,
        &step,
        &world_state,
        phase,
        &cancelled,
        &status,
        (Some("routing".to_string()), auth),
    )
    .await;
    assert!(
        sess.state
            .lock()
            .await
            .async_compaction
            .last_attempt
            .is_none()
    );
    assert_eq!(request.requests().len(), 0);

    // The same eligible work can launch on a live turn, then outlive its cancellation.
    maybe_start(
        &sess,
        &step,
        &world_state,
        phase,
        &turn_cancellation,
        &status,
        (Some("routing".to_string()), auth),
    )
    .await;
    turn_cancellation.cancel();
    maybe_start(
        &sess,
        &step,
        &world_state,
        phase,
        &turn_cancellation,
        &status,
        (Some("routing".to_string()), auth),
    )
    .await;
    // Wait for client publication before exercising either ready-result consumer.
    wait_for_background_compaction_for_test(&sess).await;
    let background_events = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    assert!(
        background_events
            .iter()
            .all(|event| !matches!(&event.msg, EventMsg::ContextCompactionProgress { .. }))
    );
    let next_step = sess
        .capture_step_context(Arc::clone(&turn), &CancellationToken::new())
        .await
        .expect("capture next step");
    match trigger {
        CompactionTrigger::Auto => {
            let candidate = take_ready(&sess, &turn).await.expect("published candidate");
            let mut client_session = sess.services.model_client.new_session();
            assert!(
                crate::compact_remote_v2::run_inline_remote_auto_compact_task(
                    Arc::clone(&sess),
                    Arc::clone(&next_step),
                    next_step,
                    &mut client_session,
                    world_state,
                    CompactionReason::ContextLimit,
                    phase,
                    Some(candidate),
                    crate::compact_remote_v2::CompactionFallback::Skip,
                    &CancellationToken::new(),
                )
                .await
                .expect("optional adoption")
            );
        }
        CompactionTrigger::Manual => {
            crate::compact_remote_v2::run_remote_compact_task(
                Arc::clone(&sess),
                next_step,
                world_state,
                &CancellationToken::new(),
            )
            .await
            .expect("manual compaction reuses the completed request");
        }
    }
    let history = sess.clone_history().await;
    let summaries = history
        .raw_items()
        .filter_map(|item| match item {
            ResponseItem::Compaction {
                encrypted_content, ..
            } => Some(encrypted_content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(summaries, ["prepared-summary"]);
    assert_eq!(request.requests().len(), 1);
    let foreground_events = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    let started = foreground_events
        .iter()
        .filter_map(|event| match &event.msg {
            EventMsg::ItemStarted(event) => match &event.item {
                TurnItem::ContextCompaction(item) => Some(item.id.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    let completed = foreground_events
        .iter()
        .filter_map(|event| match &event.msg {
            EventMsg::ItemCompleted(event) => match &event.item {
                TurnItem::ContextCompaction(item) => Some(item.id.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    let phases = foreground_events
        .iter()
        .filter_map(|event| match &event.msg {
            EventMsg::ContextCompactionProgress { item_id, phase } => {
                Some((item_id.clone(), *phase))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(started.len(), 1);
    assert_eq!(completed, started);
    assert_eq!(
        phases,
        [(started[0].clone(), ContextCompactionPhase::Installing)]
    );
    shutdown(&sess).await;
}

// Merge-safety anchor: only a viable pending receiver exposes the foreground waiting phase.
#[tokio::test]
async fn waiting_phase_only_reports_a_viable_pending_receiver() {
    let (sess, turn, events) =
        crate::session::tests::make_session_and_context_with_auth_and_config_and_rx(
            CodexAuth::from_api_key("test-api-key"),
            Vec::new(),
            |config| {
                config.features.enable(Feature::AsyncCompaction).unwrap();
                config.features.disable(Feature::TokenBudget).unwrap();
                config.model_provider.capabilities = Some(ModelProviderCapabilities {
                    remote_compaction: Some(RemoteCompactionSupport::V2),
                    ..Default::default()
                });
            },
        )
        .await;
    let step = StepContext::for_test(Arc::clone(&turn));
    let mut progress = CompactionProgress::new();
    assert!(
        wait_for_pending(&sess, &step, &mut progress)
            .await
            .is_none()
    );
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .all(|event| !matches!(event.msg, EventMsg::ContextCompactionProgress { .. }))
    );

    let (send, receive) = oneshot::channel();
    {
        let mut state = sess.state.lock().await;
        state.async_compaction.last_attempt = Some(CompactionAttempt {
            history_version: state.history.history_version(),
            model_slug: step.settings.model_info.slug.clone(),
            compaction_hash: step.settings.model_info.comp_hash.clone(),
            auth_owner_generation: sess.services.model_client.auth_owner_generation(),
        });
        state.async_compaction.result = Some(receive);
    }
    let item_id = progress.item().id();
    let waiter = tokio::spawn(async move { wait_for_pending(&sess, &step, &mut progress).await });
    let event = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.expect("event channel open");
            if matches!(&event.msg, EventMsg::ContextCompactionProgress { .. }) {
                break event;
            }
        }
    })
    .await
    .expect("wait phase should arrive while the receiver is pending");
    assert!(matches!(
        event.msg,
        EventMsg::ContextCompactionProgress {
            item_id: observed,
            phase: ContextCompactionPhase::WaitingForBackground,
        } if observed == item_id
    ));
    assert!(!waiter.is_finished());
    drop(send);
    assert!(waiter.await.expect("waiter task").is_none());
}
