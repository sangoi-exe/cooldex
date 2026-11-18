#![cfg(test)]

//! Checks interrupt replies against the order in which the client sees terminal events.

use super::*;
use crate::bespoke_event_handling::apply_bespoke_event_handling;
use crate::outgoing_message::OutgoingEnvelope;
use crate::outgoing_message::OutgoingMessage;
use app_test_support::create_mock_responses_server_repeating_assistant;
use codex_app_server_protocol::ThreadQueueAddParams;
use codex_app_server_protocol::ThreadQueueStartParams;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::NoopExtensionEventSink;
use codex_extension_api::TurnLifecycleContributor;
use codex_extension_api::TurnStartInput;
use codex_extension_api::TurnStartPhase;
use codex_extension_api::TurnStopInput;
use codex_file_watcher::WatchRegistration;
use codex_protocol::protocol::Event;
use codex_queue_extension::QueuedItemService;
use codex_thread_store::LocalQueueStore;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;
use test_case::test_case;
use tokio::sync::Notify;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;

struct ControlledListener {
    _cancel_rx: oneshot::Receiver<()>,
    _drain_tx: watch::Sender<bool>,
    _commands: mpsc::UnboundedReceiver<ThreadListenerCommand>,
    generation: u64,
}

// Keep the receiver open while the test controls the delivery of Core events itself.
async fn register_controlled_listener(
    processor: &TurnRequestProcessor,
    thread_id: ThreadId,
    thread: &Arc<CodexThread>,
) -> ControlledListener {
    let snapshot = thread.config_snapshot().await;
    let state = processor.thread_state_manager.thread_state(thread_id).await;
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let (drain_tx, drain_rx) = watch::channel(false);
    let (commands, generation) = {
        let mut state = state.lock().await;
        let (commands, generation) = state.set_listener(
            cancel_tx,
            drain_rx,
            thread,
            WatchRegistration::default(),
            thread_settings_from_config_snapshot(&snapshot),
            snapshot.history_mode,
        );
        processor.thread_state_manager.register_listener_command_tx(
            thread_id,
            state.listener_command_tx().expect("listener sender"),
        );
        (commands, generation)
    };
    ControlledListener {
        _cancel_rx: cancel_rx,
        _drain_tx: drain_tx,
        _commands: commands,
        generation,
    }
}

#[test]
fn late_completion_keeps_a_finished_review_delegate_ineligible_for_interrupt() {
    let mut state = ThreadState::default();
    let event = |kind, id| serde_json::from_value(json!({"type": kind, "turn_id": id})).unwrap();
    state.track_current_turn_event("previous", &event("turn_started", "previous"), None);
    state.track_current_turn_event("review", &event("turn_started", "delegate"), None);
    assert_eq!(
        interrupt_terminal_turn_id(&state, "delegate"),
        Some("review")
    );
    for id in ["review", "previous"] {
        state.track_current_turn_event(id, &event("turn_complete", id), None);
        state.take_turn_summary(id);
    }
    assert_eq!(interrupt_terminal_turn_id(&state, "delegate"), None);
}

#[derive(Default)]
struct RunningGate {
    entered: Notify,
    release: Notify,
}

impl TurnLifecycleContributor for RunningGate {
    fn turn_start_phase(&self, _: &ExtensionData) -> TurnStartPhase {
        TurnStartPhase::RegularTaskStart
    }

    fn on_turn_start<'a>(&'a self, _: TurnStartInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async {
            self.entered.notify_one();
            self.release.notified().await;
        })
    }
}

#[tokio::test]
async fn targeted_interrupt_requires_listener_for_running_turn() -> anyhow::Result<()> {
    use codex_core::TurnInputRequest;
    use codex_core::TurnInputSubmission;
    use codex_protocol::user_input::UserInput;

    let gate = Arc::new(RunningGate::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(gate.clone());
    let server = wiremock::MockServer::start().await;
    let test = test_codex()
        .with_extensions(Arc::new(registry.build()))
        .build_with_auto_env(&server)
        .await?;
    let thread_id = test.session_configured.thread_id;
    let (tx, _rx) = mpsc::channel(crate::CHANNEL_CAPACITY);
    let analytics = AnalyticsEventsClient::disabled();
    let outgoing = Arc::new(OutgoingMessageSender::new(tx, analytics.clone()));
    let watcher = SkillsWatcher::new(
        test.thread_manager.skills_service(),
        &test.config.codex_home,
        outgoing.clone(),
    );
    let processor = TurnRequestProcessor::new(
        test.thread_manager.auth_manager(),
        test.thread_manager.clone(),
        outgoing,
        analytics,
        Arc::new(test.config.clone()),
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf()),
        Default::default(),
        ThreadStateManager::new(),
        ThreadWatchManager::new(),
        watcher.clone(),
        None,
    );
    let TurnInputSubmission::Started { turn_id, .. } = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "start".into(),
            text_elements: vec![],
        }]))
        .await?
    else {
        anyhow::bail!("expected a started turn");
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified()).await?;
    assert_eq!(
        test.codex.installed_turn_id().await.as_deref(),
        Some(turn_id.as_str())
    );
    let request = |id| ConnectionRequestId {
        connection_id: ConnectionId(1),
        request_id: RequestId::Integer(id),
    };
    let state = processor.thread_state_manager.thread_state(thread_id).await;
    assert_eq!(state.lock().await.listener_generation, 0);
    assert_eq!(
        processor
            .turn_interrupt_inner(
                &request(1),
                TurnInterruptParams {
                    thread_id: thread_id.to_string(),
                    turn_id: turn_id.clone()
                },
            )
            .await,
        Err(invalid_request(
            "thread runtime is no longer accepting interrupts"
        )),
    );
    assert!(state.lock().await.pending_interrupts.is_empty());
    assert_eq!(
        test.codex.installed_turn_id().await.as_deref(),
        Some(turn_id.as_str())
    );

    let ControlledListener {
        _cancel_rx,
        _drain_tx,
        _commands,
        generation,
    } = register_controlled_listener(&processor, thread_id, &test.codex).await;
    {
        let state = state.lock().await;
        assert_eq!(state.listener_generation, generation);
        assert!(state.listener_matches(&test.codex));
        assert!(state.listener_accepts_interrupts(&test.codex));
    }
    drop(_commands);
    assert_eq!(
        processor
            .turn_interrupt_inner(
                &request(3),
                TurnInterruptParams {
                    thread_id: thread_id.to_string(),
                    turn_id: turn_id.clone()
                },
            )
            .await,
        Err(invalid_request(
            "thread runtime is no longer accepting interrupts"
        )),
    );
    assert!(state.lock().await.pending_interrupts.is_empty());

    // Startup interrupts still follow their existing untargeted submission path.
    assert!(matches!(
        processor
            .turn_interrupt_inner(
                &request(2),
                TurnInterruptParams {
                    thread_id: thread_id.to_string(),
                    turn_id: String::new()
                },
            )
            .await,
        Ok(Some(_))
    ));
    wait_for_event(&test.codex, |msg| {
        matches!(msg, EventMsg::TurnAborted(event) if event.turn_id.as_deref() == Some(turn_id.as_str()))
    }).await;
    assert!(state.lock().await.pending_interrupts.is_empty());
    test.codex.shutdown_and_wait().await?;
    watcher.shutdown();
    Ok(())
}

#[derive(Default)]
struct ReservationGate {
    turn_id: std::sync::OnceLock<String>,
    entered: Notify,
    release: Notify,
}

impl TurnLifecycleContributor for ReservationGate {
    fn on_turn_start<'a>(&'a self, input: TurnStartInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            self.turn_id
                .set(input.turn_id.to_owned())
                .expect("one start");
            self.entered.notify_one();
            self.release.notified().await;
        })
    }
}

#[tokio::test]
async fn unopened_reservation_does_not_register_interrupt_waiter() -> anyhow::Result<()> {
    use codex_core::TurnInputRequest;
    use codex_core::TurnInputSubmission;
    use codex_protocol::user_input::UserInput;

    let gate = Arc::new(ReservationGate::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(gate.clone());
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let test = test_codex()
        .with_extensions(Arc::new(registry.build()))
        .build_with_auto_env(&server)
        .await?;
    let thread_id = test.session_configured.thread_id;
    let (tx, _rx) = tokio::sync::mpsc::channel(crate::CHANNEL_CAPACITY);
    let analytics = AnalyticsEventsClient::disabled();
    let outgoing = Arc::new(OutgoingMessageSender::new(tx, analytics.clone()));
    let watcher = SkillsWatcher::new(
        test.thread_manager.skills_service(),
        &test.config.codex_home,
        outgoing.clone(),
    );
    let processor = TurnRequestProcessor::new(
        test.thread_manager.auth_manager(),
        test.thread_manager.clone(),
        outgoing,
        analytics,
        Arc::new(test.config.clone()),
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf()),
        Default::default(),
        ThreadStateManager::new(),
        ThreadWatchManager::new(),
        watcher.clone(),
        None,
    );
    let _listener = register_controlled_listener(&processor, thread_id, &test.codex).await;
    let start = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "start".into(),
            text_elements: vec![],
        }]));
    tokio::pin!(start);
    tokio::select! {
        result = tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified()) => result?,
        result = &mut start => anyhow::bail!("turn start unexpectedly completed before the reservation gate: {result:?}"),
    }
    let turn_id = gate.turn_id.get().expect("captured reserved ID").clone();
    assert!(test.codex.has_active_turn().await);
    assert_eq!(test.codex.installed_turn_id().await, None);
    let result = processor
        .turn_interrupt_inner(
            &ConnectionRequestId {
                connection_id: ConnectionId(1),
                request_id: RequestId::Integer(1),
            },
            TurnInterruptParams {
                thread_id: thread_id.to_string(),
                turn_id,
            },
        )
        .await;
    assert_eq!(result, Err(invalid_request("no active turn to interrupt")));
    assert!(
        processor
            .thread_state_manager
            .thread_state(thread_id)
            .await
            .lock()
            .await
            .pending_interrupts
            .is_empty()
    );
    gate.release.notify_one();
    assert!(matches!(start.await?, TurnInputSubmission::Started { .. }));
    test.codex.shutdown_and_wait().await?;
    watcher.shutdown();
    Ok(())
}

#[derive(Default)]
struct TerminalGates {
    parent: std::sync::OnceLock<String>,
    delegate_start: Notify,
    run_delegate: Notify,
    stopped: Notify,
    finish: Notify,
}

impl TurnLifecycleContributor for TerminalGates {
    fn on_turn_start<'a>(&'a self, input: TurnStartInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if self
                .parent
                .get()
                .is_some_and(|id| id != input.thread_store.level_id())
            {
                self.delegate_start.notify_one();
                self.run_delegate.notified().await;
            }
        })
    }

    fn on_turn_stop<'a>(&'a self, _: TurnStopInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async {
            self.stopped.notify_one();
            self.finish.notified().await;
        })
    }
}

#[test_case(false; "turn_start")]
#[test_case(true; "thread_queue_start")]
#[tokio::test]
async fn interrupt_reply_waits_for_the_requested_turn(queued: bool) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let gates = Arc::new(TerminalGates::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(gates.clone());
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let test = test_codex()
        .with_extensions(Arc::new(registry.build()))
        .build_with_auto_env(&server)
        .await?;
    let thread_id = test.session_configured.thread_id;
    gates.parent.set(thread_id.to_string()).unwrap();
    let connection_id = ConnectionId(1);
    let analytics = AnalyticsEventsClient::disabled();
    let (tx, mut rx) = tokio::sync::mpsc::channel(crate::CHANNEL_CAPACITY);
    let outgoing = Arc::new(OutgoingMessageSender::new(tx, analytics.clone()));
    let watcher = SkillsWatcher::new(
        test.thread_manager.skills_service(),
        &test.config.codex_home,
        outgoing.clone(),
    );
    let processor = TurnRequestProcessor::new(
        test.thread_manager.auth_manager(),
        test.thread_manager.clone(),
        outgoing.clone(),
        analytics,
        Arc::new(test.config.clone()),
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf()),
        Default::default(),
        ThreadStateManager::new(),
        ThreadWatchManager::new(),
        watcher.clone(),
        /*turn_cost_worker*/ None,
    );
    let listener = register_controlled_listener(&processor, thread_id, &test.codex).await;
    let request_id = |id| ConnectionRequestId {
        connection_id,
        request_id: RequestId::Integer(id),
    };
    let turn = TurnStartParams {
        thread_id: thread_id.to_string(),
        input: vec![V2UserInput::Text {
            text: "first".into(),
            text_elements: vec![],
        }],
        ..Default::default()
    };
    let interrupt = async |id, turn_id: &str| {
        processor
            .turn_interrupt_inner(
                &request_id(id),
                TurnInterruptParams {
                    thread_id: thread_id.to_string(),
                    turn_id: turn_id.to_owned(),
                },
            )
            .await
    };
    let first = if queued {
        let store = LocalQueueStore::new(test.codex.state_db().expect("state DB"));
        let service = QueuedItemService::new(
            Arc::new(store),
            Arc::downgrade(&test.thread_manager),
            Arc::new(NoopExtensionEventSink),
        );
        let queue = ThreadQueueRequestProcessor::new(
            test.thread_manager.clone(),
            test.thread_store.clone(),
            outgoing.clone(),
            processor.config_manager.clone(),
            Some(Arc::new(service)),
        );
        let add = ThreadQueueAddParams {
            thread_id: turn.thread_id.clone(),
            input: turn.input,
            client_user_message_id: "queued-first".into(),
        };
        queue.add(add).await.expect("enqueue");
        let params = ThreadQueueStartParams {
            thread_id: turn.thread_id,
            queued_submission_id: None,
        };
        queue
            .start(&request_id(1), params)
            .await
            .expect("start queued turn")
            .turn
            .id
    } else {
        processor
            .turn_start_inner(
                request_id(1),
                turn,
                /*app_server_client_name*/ None,
                /*app_server_client_version*/ None,
            )
            .await
            .expect("start turn")
            .turn
            .id
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), gates.stopped.notified()).await?;
    assert_eq!(
        interrupt(0, "unknown").await.unwrap_err(),
        invalid_request("no active turn to interrupt")
    );
    gates.finish.notify_one();
    // Hold A's actual terminal event until B has an interrupt waiting for a reply.
    let completed = wait_for_event(
        &test.codex,
        |msg| matches!(msg, EventMsg::TurnComplete(e) if e.turn_id == first && e.error.is_none()),
    )
    .await;
    // The listener is deliberately held after Core publishes A. Model an already
    // registered A request without queuing a new Core interrupt against the next turn.
    let state = processor.thread_state_manager.thread_state(thread_id).await;
    state
        .lock()
        .await
        .pending_interrupts
        .push((listener.generation, first.clone(), request_id(2)));

    let params = ReviewStartParams {
        thread_id: thread_id.to_string(),
        target: ApiReviewTarget::UncommittedChanges,
        delivery: None,
    };
    let review = processor
        .review_start(&request_id(3), params)
        .await
        .expect("start review");
    let Some(ClientResponsePayload::ReviewStart(review)) = review else {
        panic!("expected review response")
    };
    let second = review.turn.id;
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        gates.delegate_start.notified(),
    )
    .await?;
    assert_eq!(
        interrupt(5, &first).await.unwrap_err(),
        invalid_request("no active turn to interrupt")
    );
    gates.run_delegate.notify_one();
    let started = wait_for_event(&test.codex, |msg| matches!(msg, EventMsg::TurnStarted(_))).await;
    let EventMsg::TurnStarted(payload) = &started else {
        unreachable!()
    };
    let delegate_id = payload.turn_id.clone();
    state
        .lock()
        .await
        .track_current_turn_event(&second, &started, None);
    // The delegate finishes its model work while its parent review remains active.
    tokio::time::timeout(std::time::Duration::from_secs(20), gates.stopped.notified()).await?;
    assert_eq!(interrupt(4, &delegate_id).await, Ok(None));
    // Keep the delegate stop gate closed until the parent abort is observed; this
    // prevents a normal delegate completion from racing the queued interrupt.
    let aborted = wait_for_event(
        &test.codex,
        |msg| matches!(msg, EventMsg::TurnAborted(e) if e.turn_id.as_deref() == Some(&second)),
    )
    .await;
    gates.finish.notify_one();

    let outgoing = ThreadScopedOutgoingMessageSender::new(outgoing, vec![connection_id], thread_id);
    let mut receive = || match rx.try_recv().expect("terminal event already processed") {
        OutgoingEnvelope::ToConnection { message, .. } => message,
        other => panic!("unexpected outgoing message {other:?}"),
    };
    for (turn_id, msg, reply, status) in [
        (first.clone(), completed, 2, TurnStatus::Completed),
        (second, aborted, 4, TurnStatus::Interrupted),
    ] {
        state
            .lock()
            .await
            .track_current_turn_event(&turn_id, &msg, None);
        apply_bespoke_event_handling(
            Event {
                id: turn_id.clone(),
                rollout_origin: None,
                msg,
            },
            thread_id,
            test.codex.clone(),
            test.thread_manager.clone(),
            outgoing.clone(),
            state.clone(),
            processor.thread_watch_manager.clone(),
            listener.generation,
        )
        .await;
        assert!(
            matches!(receive(), OutgoingMessage::Response(r) if r.id == RequestId::Integer(reply))
        );
        assert!(
            matches!(receive(), OutgoingMessage::AppServerNotification(n)
            if matches!(n.notification, ServerNotification::TurnCompleted(ref done) if done.turn.id == turn_id && done.turn.status == status))
        );
    }
    // Late child activity opens a history turn after Core has finished both turns.
    let activity = serde_json::from_value(json!({
        "type": "sub_agent_activity", "kind": "completed", "event_id": "late-child",
        "agent_thread_id": ThreadId::new(), "agent_path": "/root/worker"
    }))?;
    let history_id = {
        let mut state = state.lock().await;
        state.track_current_turn_event(&first, &activity, None);
        state.active_turn_id().expect("history turn").to_owned()
    };
    assert_eq!(
        interrupt(7, &history_id).await,
        Err(invalid_request("no active turn to interrupt"))
    );
    assert!(state.lock().await.pending_interrupts.is_empty());
    test.codex.shutdown_and_wait().await?;
    watcher.shutdown();
    Ok(())
}
