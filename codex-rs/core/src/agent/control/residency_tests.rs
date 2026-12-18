use super::ThreadEvictionOutcome;
use super::V2Residency;
use crate::StartThreadOptions;
use crate::ThreadManager;
use crate::agent::LocalAgentControl;
use crate::codex_thread::CodexThread;
use crate::config::Config;
use crate::config::test_config;
use crate::thread_manager::ThreadManagerState;
use codex_features::Feature;
use codex_login::CodexAuth;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::ThreadSource;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnAbortedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use pretty_assertions::assert_eq;
use std::sync::Arc;

#[test]
fn known_reservations_share_capacity_but_keep_independent_lifetimes() {
    let residency = Arc::new(V2Residency::default());
    let child_id = ThreadId::new();
    let mut first = residency
        .try_reserve_pending_slot(2, None)
        .expect("first anonymous reservation fits");
    let anonymous = residency
        .try_reserve_pending_slot(2, None)
        .expect("second anonymous reservation fits");
    assert!(residency.try_reserve_pending_slot(2, None).is_none());
    drop(anonymous);

    first.bind(child_id);
    residency.touch(child_id);
    let other = residency
        .try_reserve_pending_slot(2, None)
        .expect("resident and its bound reservation count once");
    let second = residency
        .try_reserve_pending_slot(2, Some(child_id))
        .expect("an additional claim on the same child fits at capacity");
    let third = residency
        .try_reserve_pending_slot(2, Some(child_id))
        .expect("another claim on the same child also fits");
    drop(second);
    assert!(residency.try_reserve_pending_slot(2, None).is_none());

    first.commit();
    residency.remove(child_id);
    assert!(
        residency.try_reserve_pending_slot(2, None).is_none(),
        "the remaining claim still owns the child slot after resident removal"
    );
    drop(third);
    assert!(residency.try_reserve_pending_slot(2, None).is_some());
    drop(other);
}

#[tokio::test]
async fn cancelled_startup_cleanup_waiter_keeps_its_claim_until_cleanup_finishes() {
    let residency = Arc::new(V2Residency::default());
    let slot = residency
        .try_reserve_pending_slot(1, Some(ThreadId::new()))
        .expect("startup claim fits");
    let startup = Arc::new(crate::session::startup::SessionStartup::default());
    let persistence = startup.persistence.lock().await;
    let guard = crate::session::startup::SessionStartupGuard::new(
        Arc::clone(&startup),
        Some(slot.into_lease()),
        /*remove_registered*/ None,
    );
    let mut cleanup = guard.cleanup();
    assert!(futures::poll!(cleanup.as_mut()).is_pending());
    drop(cleanup);
    tokio::task::yield_now().await;
    assert!(residency.try_reserve_pending_slot(1, None).is_none());

    drop(persistence);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if residency.try_reserve_pending_slot(1, None).is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("detached cleanup releases the claim after finishing");
}

#[tokio::test]
async fn residency_slot_reservation_unloads_oldest_idle_v2_agent() {
    let mut config = test_config().await;
    let _ = config.features.enable(Feature::MultiAgentV2);
    config.multi_agent_v2.max_concurrent_threads_per_session = 2;
    let temp_home = tempfile::tempdir().expect("create temp home");
    config.codex_home = temp_home.path().to_path_buf().try_into().unwrap();
    config.cwd = temp_home.path().to_path_buf().try_into().unwrap();
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let root = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start root thread");
    let control = manager.agent_control();
    let state = control
        .runtime
        .upgrade()
        .expect("thread manager should be live");
    let membership = control.runtime.admit_start().expect("admit residency work");

    let first_id = ThreadId::new();
    let first_slot = control
        .reserve_v2_residency_slot(&state, &config, &membership, Some(first_id))
        .await
        .expect("first resident slot");
    let first = spawn_v2_subagent(
        &control,
        &state,
        config.clone(),
        root.thread_id,
        first_id,
        "worker-1",
    )
    .await;
    first_slot.commit();
    mark_thread_completed(first.thread.as_ref()).await;
    let pending = control
        .reserve_v2_residency_slot(&state, &config, &membership, Some(first_id))
        .await
        .expect("a claim on the resident child fits at capacity");
    assert_eq!(
        manager
            .try_evict_v2_thread(Arc::clone(&first.thread))
            .await
            .expect("attempt eviction while a claim is pending"),
        ThreadEvictionOutcome::Busy,
    );
    drop(pending);

    // Public message submission must honor the same eviction gate as MAv2 sends.
    let eviction_gate = Arc::clone(&first.thread.residency_gate).write_owned().await;
    let communication = InterAgentCommunication::new(
        AgentPath::root(),
        AgentPath::try_from("/root/worker_1").unwrap(),
        Vec::new(),
        "queued notice".into(),
        /*trigger_turn*/ false,
    );
    let delivery = first.thread.submit(Op::InterAgentCommunication {
        communication: communication.clone(),
        start_options: Default::default(),
    });
    tokio::pin!(delivery);
    assert!(futures::poll!(delivery.as_mut()).is_pending());
    drop(eviction_gate);
    delivery.await.expect("submit after eviction gate releases");
    first
        .thread
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await
        .expect("dispatch queued notice before eviction");

    let second_id = ThreadId::new();
    let second_slot = control
        .reserve_v2_residency_slot(&state, &config, &membership, Some(second_id))
        .await
        .expect("second resident slot should evict the first idle agent");
    match manager.get_thread(first.thread_id).await {
        Err(err) => match err.details() {
            CodexErrorDetails::ThreadNotFound(thread_id) => assert_eq!(*thread_id, first.thread_id),
            _ => panic!("expected evicted thread to be missing, got {err:?}"),
        },
        Ok(_) => panic!("expected evicted thread to be missing"),
    }
    let retired = &first.thread.session;
    assert!(retired.shutting_down.is_cancelled());
    assert!(!root.thread.session.shutting_down.is_cancelled());
    assert!(retired.input_queue.mailbox_start_options().await.is_none());
    assert!(!retired.has_terminal_error_mailbox_items().await);
    let reader =
        crate::session::tests::make_session_with_controller(first.thread_id, control.clone()).await;
    let retained = reader.input_queue.drain_mailbox().await;
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].communication, communication.into());
    assert!(reader.input_queue.drain_mailbox().await.is_empty());
    let second = spawn_v2_subagent(
        &control,
        &state,
        config,
        root.thread_id,
        second_id,
        "worker-2",
    )
    .await;
    second_slot.commit();

    assert!(manager.get_thread(root.thread_id).await.is_ok());
    assert!(manager.get_thread(second.thread_id).await.is_ok());
}

#[tokio::test]
async fn interrupted_v2_agent_is_lost_after_residency_eviction() {
    let mut config = test_config().await;
    let _ = config.features.enable(Feature::MultiAgentV2);
    config.multi_agent_v2.max_concurrent_threads_per_session = 2;
    let temp_home = tempfile::tempdir().expect("create temp home");
    config.codex_home = temp_home.path().to_path_buf().try_into().unwrap();
    config.cwd = temp_home.path().to_path_buf().try_into().unwrap();
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let root = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start root thread");
    let control = manager.agent_control();
    let state = control
        .runtime
        .upgrade()
        .expect("thread manager should be live");
    let membership = control.runtime.admit_start().expect("admit residency work");

    let first_id = ThreadId::new();
    let first_slot = control
        .reserve_v2_residency_slot(&state, &config, &membership, Some(first_id))
        .await
        .expect("first resident slot");
    let first = spawn_v2_subagent(
        &control,
        &state,
        config.clone(),
        root.thread_id,
        first_id,
        "worker-1",
    )
    .await;
    first_slot.commit();
    mark_thread_interrupted(first.thread.as_ref()).await;

    let second_id = ThreadId::new();
    let second_slot = control
        .reserve_v2_residency_slot(&state, &config, &membership, Some(second_id))
        .await
        .expect("second resident slot should evict the first interrupted idle agent");
    match manager.get_thread(first.thread_id).await {
        Err(err) => match err.details() {
            CodexErrorDetails::ThreadNotFound(thread_id) => assert_eq!(*thread_id, first.thread_id),
            _ => panic!("expected evicted thread to be missing, got {err:?}"),
        },
        Ok(_) => panic!("expected evicted thread to be missing"),
    }
    let second = spawn_v2_subagent(
        &control,
        &state,
        config.clone(),
        root.thread_id,
        second_id,
        "worker-2",
    )
    .await;
    second_slot.commit();
    mark_thread_completed(second.thread.as_ref()).await;

    let err = control
        .ensure_v2_agent_loaded(config, first.thread_id, /*parent*/ None)
        .await
        .expect_err("evicted interrupted agent should stay lost");
    match err.details() {
        CodexErrorDetails::ThreadNotFound(thread_id) => assert_eq!(*thread_id, first.thread_id),
        _ => panic!("expected ThreadNotFound, got {err:?}"),
    }

    assert!(manager.get_thread(root.thread_id).await.is_ok());
    assert!(manager.get_thread(second.thread_id).await.is_ok());
    match manager.get_thread(first.thread_id).await {
        Err(err) => match err.details() {
            CodexErrorDetails::ThreadNotFound(thread_id) => assert_eq!(*thread_id, first.thread_id),
            _ => panic!("expected evicted thread to be missing, got {err:?}"),
        },
        Ok(_) => panic!("expected evicted thread to be missing"),
    }
}

async fn spawn_v2_subagent(
    control: &LocalAgentControl,
    state: &Arc<ThreadManagerState>,
    config: Config,
    parent_thread_id: ThreadId,
    thread_id: ThreadId,
    label: &str,
) -> crate::thread_manager::NewThread {
    state
        .spawn_child_thread(
            crate::thread_manager::StartThreadOptions {
                session_source: Some(SessionSource::SubAgent(SubAgentSource::Other(
                    label.to_string(),
                ))),
                thread_source: Some(ThreadSource::Subagent),
                reserved_thread_id: Some(thread_id),
                ..crate::thread_manager::StartThreadOptions::new(config)
            },
            control.clone(),
            Some(parent_thread_id),
            /*inherited_exec_policy*/ None,
            Arc::new(crate::session::startup::SessionStartup::default()),
            /*startup_residency_lease*/ None,
        )
        .await
        .expect("spawn v2 subagent")
}

async fn mark_thread_completed(thread: &CodexThread) {
    let turn = thread.session.new_default_turn().await;
    thread
        .session
        .send_event(
            turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: turn.sub_id.clone(),
                started_at: None,
                last_agent_message: Some("done".to_string()),
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;
    clear_active_turn(thread).await;
}

async fn mark_thread_interrupted(thread: &CodexThread) {
    let turn = thread.session.new_default_turn().await;
    thread
        .session
        .send_event(
            turn.as_ref(),
            EventMsg::TurnAborted(TurnAbortedEvent {
                root_turn_id: None,
                turn_id: Some(turn.sub_id.clone()),
                started_at: None,
                reason: TurnAbortReason::Interrupted,
                error: None,
                completed_at: None,
                duration_ms: None,
            }),
        )
        .await;
    clear_active_turn(thread).await;
}

async fn clear_active_turn(thread: &CodexThread) {
    // The fixture has no task runner to clear the turn after the terminal event.
    *thread.session.active_turn.lock().await = None;
}
