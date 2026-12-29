use super::ResponsesStreamRequest;
use super::ResponsesStreamRetryState;
use super::handle_response_stream_error;
use super::handle_sampling_stream_error;
use super::log_retry;
use super::should_report_first_websocket_retry;
use crate::realtime_history::RealtimeHistoryState;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use codex_http_client::RetryAfter;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::RetryLimitReachedError;
use http::StatusCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing_test::internal::MockWriter;

// Debug builds also notify on short reconnects, so exercise the release decision directly.
#[tokio::test(start_paused = true)]
async fn first_websocket_notice_requires_long_sampling_overload_or_rate_limit_advice() {
    let limit = |status| {
        CodexErr::RetryLimit(RetryLimitReachedError {
            status,
            request_id: None,
        })
    };
    let sampling = ResponsesStreamRequest::Sampling;
    let threshold = Duration::from_secs(10);
    let advice = RetryAfter::from_delay(threshold).expect("retry deadline");
    for err in [
        CodexErr::ServerOverloaded,
        limit(StatusCode::TOO_MANY_REQUESTS),
    ] {
        assert!(!should_report_first_websocket_retry(
            sampling, &err, threshold
        ));
        let err = err.with_retry_after(advice);
        assert!(should_report_first_websocket_retry(
            sampling,
            &err,
            err.retry_delay(1).expect("server advice")
        ));
        assert!(!should_report_first_websocket_retry(
            ResponsesStreamRequest::RemoteCompactionV2,
            &err,
            threshold
        ));
        assert!(!should_report_first_websocket_retry(
            sampling,
            &err,
            threshold - Duration::from_millis(1)
        ));
    }
    for err in [
        limit(StatusCode::SERVICE_UNAVAILABLE),
        CodexErr::new(CodexErrorDetails::PolicyCapacityUnavailable),
        CodexErr::QuotaExceeded,
    ] {
        assert!(!should_report_first_websocket_retry(
            sampling,
            &err.with_retry_after(advice),
            threshold
        ));
    }
    tokio::time::advance(Duration::from_millis(1)).await;
    let err = CodexErr::ServerOverloaded.with_retry_after(advice);
    assert!(!should_report_first_websocket_retry(
        sampling,
        &err,
        err.retry_delay(1).expect("remaining server advice")
    ));
}

#[tokio::test(start_paused = true)]
async fn websocket_fallback_respects_server_deadline_and_keeps_http_retries_pinned() {
    let (session, turn_context) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn_context));
    let client = &session.services.model_client;
    let mut request = client.new_session();
    let mut retries = ResponsesStreamRetryState::default();
    let advice = RetryAfter::from_delay(Duration::from_mins(8)).expect("retry deadline");
    {
        let retry = handle_response_stream_error(
            &mut retries,
            /*max_retries*/ 0,
            CodexErr::ServerOverloaded.with_retry_after(advice),
            &mut request,
            &session,
            &step,
            ResponsesStreamRequest::Sampling,
        );
        tokio::pin!(retry);
        assert!(futures::poll!(&mut retry).is_pending());
        tokio::time::advance(Duration::from_mins(5)).await;
        let mut early = client.new_session();
        early.begin_foreground_request();
        assert!(!early.responses_websocket_enabled());
        assert!(futures::poll!(&mut retry).is_pending());
        retry.await.expect("HTTP replay after server wait");
    }
    assert!(Instant::now() >= advice.deadline());
    let mut maintenance = client.new_maintenance_session();
    maintenance.begin_foreground_request();
    assert!(!client.responses_websocket_enabled());
    let mut next_request = client.new_session();
    next_request.begin_foreground_request();
    assert!(next_request.responses_websocket_enabled());
    assert!(!maintenance.responses_websocket_enabled());
    assert!(!request.responses_websocket_enabled());
    handle_response_stream_error(
        &mut retries,
        /*max_retries*/ 0,
        CodexErr::ServerOverloaded,
        &mut request,
        &session,
        &step,
        ResponsesStreamRequest::Sampling,
    )
    .await
    .expect_err("an old HTTP retry cannot restart fallback");
    assert!(next_request.responses_websocket_enabled());
    request.begin_foreground_request();
    assert!(request.responses_websocket_enabled());
}

#[test_case::test_case(0; "disabled")]
#[test_case::test_case(2; "configured_budget")]
#[test_case::test_case(5; "default_budget")]
#[tokio::test(start_paused = true)]
async fn overload_local_backoff_respects_stream_retry_budget(max_retries: u64) {
    let (session, turn_context) = make_session_and_context().await;
    let step_context = StepContext::for_test(Arc::new(turn_context));
    let mut client_session = session.services.model_client.new_session();
    // Isolate the final HTTPS phase: exhausting the initial WebSocket budget permits fallback.
    assert!(client_session.try_switch_fallback_transport(
        &step_context.turn.session_telemetry,
        /*retry_after*/ None,
    ));
    let mut retry_state = ResponsesStreamRetryState::default();

    for retry_count in 1..=max_retries {
        let started = Instant::now();
        handle_response_stream_error(
            &mut retry_state,
            max_retries,
            CodexErr::ServerOverloaded,
            &mut client_session,
            &session,
            &step_context,
            ResponsesStreamRequest::Sampling,
        )
        .await
        .expect("overload should retry within the configured budget");
        assert_eq!(retry_state.retries, retry_count);
        let base_millis = 200 * 2_u128.pow((retry_count - 1) as u32);
        let elapsed_millis = (Instant::now() - started).as_millis();
        // Tokio rounds deadlines up to the next millisecond.
        assert!((base_millis * 9 / 10..=base_millis * 11 / 10).contains(&elapsed_millis));
    }

    let error = handle_response_stream_error(
        &mut retry_state,
        max_retries,
        CodexErr::ServerOverloaded,
        &mut client_session,
        &session,
        &step_context,
        ResponsesStreamRequest::Sampling,
    )
    .await
    .expect_err("overload must stop at the configured budget");
    assert!(matches!(
        error.details(),
        CodexErrorDetails::ServerOverloaded
    ));
    assert_eq!(retry_state.retries, max_retries);
}

#[tokio::test]
async fn sampling_retry_logs_stream_error_context() {
    let (_session, turn_context) = make_session_and_context().await;
    let buffer: &'static std::sync::Mutex<Vec<u8>> =
        Box::leak(Box::new(std::sync::Mutex::new(Vec::new())));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(MockWriter::new(buffer))
        .finish();
    let _subscriber_guard = tracing::subscriber::set_default(subscriber);

    log_retry(
        ResponsesStreamRequest::Sampling,
        &turn_context,
        &CodexErr::Stream("websocket closed by server before response.completed".to_string()),
        /*retries*/ 2,
        /*max_retries*/ 5,
        Duration::from_secs(1),
    );

    let logs = String::from_utf8(
        buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    )
    .expect("retry log should be valid utf-8");
    assert!(logs.contains("stream disconnected - retrying sampling request"));
    assert!(logs.contains(&format!("turn_id={}", turn_context.sub_id)));
    assert!(logs.contains("retries=2"));
    assert!(logs.contains("max_retries=5"));
    assert!(logs.contains(
        "sampling_error=stream disconnected before completion: websocket closed by server before response.completed"
    ));
}

/// Time spent reporting a retry must count toward the server's original deadline.
#[test_case::test_case(CodexErr::InternalServerError, 1; "internal_server_error")]
#[test_case::test_case(CodexErr::ServerOverloaded, 1; "overload")]
#[test_case::test_case(CodexErr::ServerOverloaded, 0; "first_long_overload")]
#[tokio::test]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "test holds the event-delivery lock to delay notification while virtual time advances"
)]
async fn stream_retry_preserves_deadline_across_delayed_notification(
    error: CodexErr,
    previous_retries: u64,
) {
    let (mut session, turn_context) = make_session_and_context().await;
    let step_context = StepContext::for_test(Arc::new(turn_context));
    session.realtime_history = Some(Mutex::new(RealtimeHistoryState::default()));
    let mut client_session = session.services.model_client.new_session();
    assert!(session.services.model_client.responses_websocket_enabled());
    let mut retry_state = ResponsesStreamRetryState {
        retries: previous_retries,
        ..Default::default()
    };

    tokio::time::pause();
    let advice = RetryAfter::from_delay(Duration::from_secs(15)).expect("retry deadline");
    tokio::time::advance(Duration::from_secs(4)).await;

    // Hold the event-delivery lock so reporting the error consumes part of the deadline.
    let history_guard = session.realtime_history.as_ref().unwrap().lock().await;
    let retry = handle_response_stream_error(
        &mut retry_state,
        /*max_retries*/ 2,
        error.with_retry_after(advice),
        &mut client_session,
        &session,
        &step_context,
        ResponsesStreamRequest::Sampling,
    );
    tokio::pin!(retry);
    assert!(futures::poll!(&mut retry).is_pending());
    tokio::time::advance(Duration::from_secs(4)).await;
    drop(history_guard);

    assert!(futures::poll!(&mut retry).is_pending());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(futures::poll!(&mut retry).is_pending());
    retry.await.expect("retry should be allowed");
    // Tokio rounds timer deadlines up to the next millisecond.
    let resumed_at = Instant::now();
    assert!(
        (advice.deadline()..=advice.deadline() + Duration::from_millis(1)).contains(&resumed_at),
        "retry resumed at {resumed_at:?}, expected {advice:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn filter_guidance_is_recorded_before_retry_wait_can_yield() {
    let (session, turn_context) = make_session_and_context().await;
    let step_context = StepContext::for_test(Arc::new(turn_context));
    let mut client_session = session.services.model_client.new_session();
    let mut retry_state = ResponsesStreamRetryState::default();
    let human_input = CancellationToken::new();
    human_input.cancel();

    let started = Instant::now();
    let retry = handle_sampling_stream_error(
        &mut retry_state,
        2,
        CodexErr::new(CodexErrorDetails::ContentFilter),
        &mut client_session,
        &session,
        &step_context,
        &human_input,
    )
    .await
    .expect("retry should yield to human input");

    assert!(retry.guidance_recorded);
    assert_eq!(Instant::now(), started, "local backoff should yield");
    let history = session.clone_history().await;
    assert!(history.raw_items().any(|item| {
        serde_json::to_string(item)
            .expect("history item")
            .contains("<content_filter_guidance>")
    }));
}

#[tokio::test(start_paused = true)]
async fn human_input_does_not_cut_server_advised_retry_wait() {
    let (session, turn_context) = make_session_and_context().await;
    let step_context = StepContext::for_test(Arc::new(turn_context));
    let mut client_session = session.services.model_client.new_session();
    let mut retry_state = ResponsesStreamRetryState::default();
    let advice = RetryAfter::from_delay(Duration::from_secs(15)).expect("retry deadline");
    let human_input = CancellationToken::new();
    human_input.cancel();
    // Merge-safety anchor: let Tokio reach the actual wakeup so an early retry on human input cannot hide behind a manual clock advance.
    let retry = handle_sampling_stream_error(
        &mut retry_state,
        2,
        CodexErr::ServerOverloaded.with_retry_after(advice),
        &mut client_session,
        &session,
        &step_context,
        &human_input,
    )
    .await
    .expect("retry should complete");

    assert!(!retry.guidance_recorded);
    let resumed_at = Instant::now();
    assert!(
        (advice.deadline()..=advice.deadline() + Duration::from_millis(1)).contains(&resumed_at),
        "retry resumed at {resumed_at:?}, expected {advice:?}"
    );
}
