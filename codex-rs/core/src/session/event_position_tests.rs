use super::*;
use codex_protocol::items::CommandExecutionItem;
use codex_protocol::items::CommandExecutionStatus;
use codex_protocol::parse_command::ParsedCommand;
use codex_protocol::protocol::ExecCommandSource;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::ItemStartedEvent;
use codex_protocol::protocol::RolloutBytePosition;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadSettingsAppliedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnStartedEvent;
use pretty_assertions::assert_eq;

fn warning(id: &str) -> Event {
    Event {
        id: id.to_string(),
        msg: EventMsg::Warning(WarningEvent {
            message: id.to_string(),
        }),
        rollout_origin: Some(RolloutBytePosition {
            rollout_id: ThreadId::new(),
            byte_offset: 999,
        }),
    }
}

#[tokio::test]
async fn publication_binds_filtered_birth_and_persisted_full_live_payload() {
    let (mut session, turn_context) = make_session_and_context().await;
    let (tx_event, rx_event) = async_channel::unbounded();
    session.tx_event = tx_event;
    session
        .state
        .lock()
        .await
        .session_configuration
        .history_mode = ThreadHistoryMode::Paginated;
    session.realtime_history = Some(Mutex::new(Default::default()));
    let rollout_path =
        open_thread_persistence_with_mode(&mut session, ThreadHistoryMode::Paginated).await;
    let thread_id = session.thread_id();
    let session = Arc::new(session);
    let (thread, _submissions) = make_thread_for_session(
        Arc::clone(&session),
        &turn_context,
        rx_event,
        SessionSource::Exec,
    )
    .await;
    let output = "x".repeat(128 * 1024);
    let started_item = CommandExecutionItem {
        sandbox_type: None,
        model_context: None,
        id: "exec-1".to_string(),
        plugin_id: None,
        script_path: None,
        process_id: None,
        command: vec!["echo".to_string()],
        cwd: turn_context.config.cwd.clone().into(),
        parsed_cmd: vec![ParsedCommand::Unknown {
            cmd: "echo".to_string(),
        }],
        source: ExecCommandSource::Agent,
        interaction_input: None,
        status: CommandExecutionStatus::InProgress,
        aggregated_output: None,
        exit_code: None,
        duration: None,
    };
    let completed_item = CommandExecutionItem {
        status: CommandExecutionStatus::Completed,
        aggregated_output: Some(output.clone()),
        exit_code: Some(0),
        duration: Some(Duration::from_millis(12)),
        ..started_item.clone()
    };

    session
        .send_event_raw(Event {
            id: "turn".to_string(),
            msg: EventMsg::TurnStarted(TurnStartedEvent {
                turn_attribution: None,
                turn_id: "turn".to_string(),
                root_turn_id: None,
                trace_id: None,
                started_at: Some(0),
                model_context_window: None,
                collaboration_mode_kind: Default::default(),
            }),
            rollout_origin: None,
        })
        .await;
    let before_birth = thread
        .capture_thread_history()
        .await
        .expect("capture before birth");
    let prior_bytes = tokio::fs::read(&rollout_path)
        .await
        .expect("read prior rollout");
    assert_eq!(
        before_birth.source_frontier,
        Some(RolloutBytePosition {
            rollout_id: thread_id,
            byte_offset: prior_bytes.len() as u64,
        })
    );
    assert!(!prior_bytes.is_empty());

    session
        .send_event_raw(Event {
            id: "turn".to_string(),
            msg: EventMsg::ItemStarted(ItemStartedEvent {
                thread_id,
                turn_id: "turn".to_string(),
                item: TurnItem::CommandExecution(started_item),
                started_at_ms: 0,
            }),
            rollout_origin: None,
        })
        .await;
    let birth_capture = thread
        .capture_thread_history()
        .await
        .expect("capture birth");
    assert_eq!(birth_capture.queued_event_count, 2);
    assert_eq!(birth_capture.source_frontier, before_birth.source_frontier);

    session
        .send_event_raw(Event {
            id: "turn".to_string(),
            msg: EventMsg::ItemCompleted(ItemCompletedEvent {
                content_token_count: None,
                thread_id,
                turn_id: "turn".to_string(),
                item: TurnItem::CommandExecution(completed_item),
                started_at_ms: Some(0),
                completed_at_ms: 1,
            }),
            rollout_origin: None,
        })
        .await;
    let captured = thread
        .capture_thread_history()
        .await
        .expect("capture events");
    assert_eq!(captured.queued_event_count, 3);
    let bytes = tokio::fs::read(&rollout_path).await.expect("read rollout");
    assert_eq!(
        captured.source_frontier,
        Some(RolloutBytePosition {
            rollout_id: thread_id,
            byte_offset: bytes.len() as u64,
        })
    );

    // A later publication must not be consumed as part of the captured finite drain.
    session.send_event_raw(warning("later")).await;
    let started = thread.next_event().await.expect("turn started event");
    assert!(matches!(started.msg, EventMsg::TurnStarted(_)));
    let birth = thread.next_event().await.expect("birth event");
    assert_eq!(birth.rollout_origin, birth_capture.source_frontier);
    let completed = thread.next_event().await.expect("completed event");
    let position = completed.rollout_origin.expect("completed source position");
    assert_eq!(position.rollout_id, thread_id);
    assert_eq!(Some(position), birth_capture.source_frontier);
    let start = usize::try_from(position.byte_offset).expect("record offset");
    let line = codex_rollout::parse_rollout_line_bytes(&bytes[start..]).expect("record at origin");
    let RolloutItem::EventMsg(EventMsg::ItemCompleted(persisted)) = line.item else {
        panic!("source position must point at the completed item");
    };
    let TurnItem::CommandExecution(persisted) = persisted.item else {
        panic!("expected persisted command");
    };
    assert!(persisted.aggregated_output.expect("persisted output").len() < output.len());
    let EventMsg::ItemCompleted(live) = completed.msg else {
        panic!("expected live completed item");
    };
    let TurnItem::CommandExecution(live) = live.item else {
        panic!("expected live command");
    };
    assert_eq!(live.aggregated_output.as_deref(), Some(output.as_str()));
    let after_drain = thread
        .capture_thread_history()
        .await
        .expect("capture later event");
    assert_eq!(after_drain.queued_event_count, 1);
    assert_eq!(after_drain.source_frontier, captured.source_frontier);
    let later = thread.next_event().await.expect("later event");
    assert_eq!(later.id, "later");
    assert_eq!(later.rollout_origin, captured.source_frontier);
}

#[tokio::test]
async fn empty_capture_and_nonmaterializing_publications_preserve_lazy_rollout() {
    let (mut session, turn_context) = make_session_and_context().await;
    let (tx_event, rx_event) = async_channel::unbounded();
    session.tx_event = tx_event;
    let rollout_path = open_thread_persistence(&mut session).await;
    let thread_id = session.thread_id();
    let session = Arc::new(session);
    let (thread, _submissions) = make_thread_for_session(
        Arc::clone(&session),
        &turn_context,
        rx_event,
        SessionSource::Exec,
    )
    .await;
    let frontier = Some(RolloutBytePosition {
        rollout_id: thread_id,
        byte_offset: 0,
    });
    let empty = thread
        .capture_thread_history()
        .await
        .expect("empty capture");
    assert_eq!(empty.source_frontier, frontier);
    assert_eq!(empty.queued_event_count, 0);
    assert!(!rollout_path.exists());

    let settings = session.thread_settings_snapshot().await;
    for id in ["first", "second"] {
        session
            .send_event_raw_without_materializing_rollout(Event {
                id: id.to_string(),
                msg: EventMsg::ThreadSettingsApplied(ThreadSettingsAppliedEvent {
                    thread_id: Some(thread_id),
                    thread_settings: settings.clone(),
                }),
                rollout_origin: Some(RolloutBytePosition {
                    rollout_id: ThreadId::new(),
                    byte_offset: 999,
                }),
            })
            .await;
    }
    let captured = thread
        .capture_thread_history()
        .await
        .expect("queued capture");
    assert_eq!(captured.source_frontier, frontier);
    assert_eq!(captured.queued_event_count, 2);
    assert!(!rollout_path.exists());
    for id in ["first", "second"] {
        let event = thread.next_event().await.expect("queued event");
        assert_eq!(event.id, id);
        assert_eq!(event.rollout_origin, frontier);
        assert!(matches!(event.msg, EventMsg::ThreadSettingsApplied(_)));
    }
}

#[tokio::test]
async fn capture_waits_until_guardian_publication_finishes() {
    let (mut session, turn_context) = make_session_and_context().await;
    let (tx_event, rx_event) = async_channel::unbounded();
    session.tx_event = tx_event;
    let store = attach_gated_in_memory_thread_store(&mut session).await;
    session
        .state
        .lock()
        .await
        .session_configuration
        .trusted_guardian_reviewer = true;
    let session = Arc::new(session);
    let (thread, _submissions) = make_thread_for_session(
        Arc::clone(&session),
        &turn_context,
        rx_event,
        SessionSource::Exec,
    )
    .await;
    let gate = store.gate_next_flush();
    let publication = tokio::spawn(async move {
        session
            .send_event_raw(Event {
                id: "turn".to_string(),
                msg: EventMsg::TurnComplete(TurnCompleteEvent {
                    root_turn_id: None,
                    turn_id: "turn".to_string(),
                    last_agent_message: None,
                    error: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                    time_to_first_token_ms: None,
                }),
                rollout_origin: None,
            })
            .await;
    });
    timeout(Duration::from_secs(10), gate.wait_until_flushed())
        .await
        .expect("publication reaches Guardian flush");
    let mut capture = Box::pin(thread.capture_thread_history());
    assert!(futures::poll!(capture.as_mut()).is_pending());
    gate.release().await;
    timeout(Duration::from_secs(10), publication)
        .await
        .expect("publication finishes")
        .expect("publication task");
    let captured = timeout(Duration::from_secs(10), capture)
        .await
        .expect("capture finishes")
        .expect("capture");
    assert_eq!(captured.source_frontier, None);
    assert_eq!(captured.queued_event_count, 1);
    let event = thread.next_event().await.expect("terminal event");
    assert_eq!(event.rollout_origin, None);
    assert!(matches!(event.msg, EventMsg::TurnComplete(_)));
}

#[tokio::test]
async fn missing_or_failed_persistence_never_fabricates_source_positions() {
    let (mut session, turn_context) = make_session_and_context().await;
    let (tx_event, rx_event) = async_channel::unbounded();
    session.tx_event = tx_event;
    let session = Arc::new(session);
    let (thread, _submissions) = make_thread_for_session(
        Arc::clone(&session),
        &turn_context,
        rx_event,
        SessionSource::Exec,
    )
    .await;
    session.send_event_raw(warning("no-store")).await;
    let capture = thread
        .capture_thread_history()
        .await
        .expect("no-store capture");
    assert_eq!(capture.source_frontier, None);
    assert_eq!(capture.queued_event_count, 1);
    assert_eq!(
        thread.next_event().await.expect("event").rollout_origin,
        None
    );

    let (mut session, turn_context) = make_session_and_context().await;
    let (tx_event, rx_event) = async_channel::unbounded();
    session.tx_event = tx_event;
    let _path = open_thread_persistence(&mut session).await;
    let session = Arc::new(session);
    let (thread, _submissions) = make_thread_for_session(
        Arc::clone(&session),
        &turn_context,
        rx_event,
        SessionSource::Exec,
    )
    .await;
    session
        .live_thread()
        .expect("live thread")
        .discard()
        .await
        .expect("discard writer");
    session.send_event_raw(warning("failed-append")).await;
    assert_eq!(
        thread.next_event().await.expect("event").rollout_origin,
        None
    );
    assert!(thread.capture_thread_history().await.is_err());
}
