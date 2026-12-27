//! Keeps late callback failures from disrupting cancellation and shutdown.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use codex_code_mode_protocol::CellId;
use codex_code_mode_protocol::CodeModeNestedToolCall;
use codex_code_mode_protocol::CodeModeOutputTruncation;
use codex_code_mode_protocol::CodeModeSessionDelegate;
use codex_code_mode_protocol::NotificationFuture;
use codex_code_mode_protocol::ToolInvocationFuture;
use codex_code_mode_protocol::grpc;
use http_body_util::BodyExt;
use http_body_util::Full;
use pretty_assertions::assert_eq;
use prost::Message;
use tokio::sync::Notify;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tonic::body::Body;
use tonic::codegen::Bytes;
use tonic::codegen::http::Request;
use tonic::codegen::http::Response;
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use uuid::Uuid;

use super::super::GrpcClient;
use super::super::MAX_IN_FLIGHT_COMPLETIONS;
use super::super::state::SessionState;
use super::super::transport::SharedTransport;
use super::super::wait_for_watch;
use super::SessionInner;

struct StalledNotification {
    started: Notify,
    dropped: CancellationToken,
}

impl CodeModeSessionDelegate for StalledNotification {
    fn invoke_tool<'a>(
        &'a self,
        _: CodeModeNestedToolCall,
        _: CancellationToken,
    ) -> ToolInvocationFuture<'a> {
        panic!("unexpected tool call")
    }

    fn notify<'a>(
        &'a self,
        _: String,
        _: CellId,
        _: String,
        _: CancellationToken,
    ) -> NotificationFuture<'a> {
        Box::pin(async {
            let _guard = self.dropped.clone().drop_guard();
            self.started.notify_one();
            std::future::pending().await
        })
    }

    fn cell_closed(&self, _: &CellId) {}
}

#[tokio::test]
async fn cancelling_a_stalled_notification_returns_credit_through_the_completion_window() {
    let (sent, mut receipts) = tokio::sync::mpsc::unbounded_channel();
    let client = GrpcClient::new(BoxCloneSyncService::new(service_fn(
        move |request: Request<Body>| {
            let sent = sent.clone();
            async move {
                assert!(request.uri().path().ends_with("/AcknowledgeNotification"));
                let frame = request.into_body().collect().await.unwrap().to_bytes();
                sent.send(grpc::AcknowledgeNotificationRequest::decode(&frame[5..]).unwrap())
                    .unwrap();
                Ok(tonic::Status::unavailable("receipt lost").into_http())
            }
        },
    )));
    let session = session(client);
    let delegate = Arc::new(StalledNotification {
        started: Notify::new(),
        dropped: CancellationToken::new(),
    });
    session
        .state
        .lock()
        .unwrap()
        .begin_execution(
            &grpc::ExecuteRequest {
                execution_id: "execution".to_string(),
                tool_call_id: "call".to_string(),
                ..Default::default()
            },
            delegate.clone(),
        )
        .unwrap();
    let notification_id = Uuid::new_v4().to_string();
    session
        .handle_notification(grpc::Notification {
            notification_id: notification_id.clone(),
            execution_id: "execution".to_string(),
            cell_id: "cell".to_string(),
            call_id: "call".to_string(),
            text: "pending".to_string(),
        })
        .unwrap();
    delegate.started.notified().await;
    assert!(receipts.try_recv().is_err());
    let capacity = session.completion_permits.try_acquire_many(64).unwrap();
    session
        .handle_session_event(grpc::SessionEvent {
            event: Some(grpc::session_event::Event::NotificationCancelled(
                grpc::NotificationCancelled {
                    notification_id: notification_id.clone(),
                },
            )),
        })
        .unwrap();
    delegate.dropped.cancelled().await;
    assert!(receipts.try_recv().is_err());
    drop(capacity);
    assert_eq!(
        receipts.recv().await.unwrap(),
        grpc::AcknowledgeNotificationRequest {
            session_id: "session".to_string(),
            notification_id,
        }
    );
    session.stopped.cancelled().await;
    assert!(session.require_open().unwrap_err().contains("receipt lost"));
    assert!(receipts.try_recv().is_err());
}

#[tokio::test]
async fn missing_invocation_completion_racing_cancellation_preserves_session() {
    let cancellation = CancellationToken::new();
    let completion_cancellation = cancellation.clone();
    let client = GrpcClient::new(BoxCloneSyncService::new(service_fn(move |_request| {
        // Cancel after the biased select has polled cancellation, before the RPC fails.
        completion_cancellation.cancel();
        async { Ok(tonic::Status::not_found("unknown code-mode tool invocation").into_http()) }
    })));
    let session = session(client);

    session
        .complete_tool_call(
            "invocation".to_string(),
            cancellation,
            Ok(serde_json::Value::Null),
        )
        .await;

    assert_eq!(session.require_open(), Ok(()));
}

fn session(client: GrpcClient) -> Arc<SessionInner> {
    Arc::new(SessionInner {
        catalog: Default::default(),
        id: "session".to_string(),
        output_truncation: CodeModeOutputTruncation::Client,
        client: client.clone(),
        route: None,
        runtime: tokio::runtime::Handle::current(),
        state: Mutex::new(SessionState::default()),
        wait_slots: Mutex::new(HashMap::new()),
        shutdown_requested: AtomicBool::new(/*v*/ false),
        shutdown_result: Mutex::new(/*t*/ None),
        stopped: CancellationToken::new(),
        stream_tasks: TaskTracker::new(),
        completion_permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT_COMPLETIONS)),
        _transport: Arc::new(SharedTransport::Connected(client)),
    })
}

#[tokio::test]
async fn cancelled_completion_does_not_wait_for_delivery_capacity() {
    let client = GrpcClient::new(BoxCloneSyncService::new(service_fn(|_request| async {
        panic!("a queued completion must not send an RPC");
    })));
    let session = session(client);
    let _capacity = session
        .completion_permits
        .try_acquire_many(64)
        .expect("fill delivery window");
    let cancellation = CancellationToken::new();
    let completion = session.complete_tool_call(
        "queued".to_string(),
        cancellation.clone(),
        Ok(serde_json::Value::Null),
    );
    tokio::pin!(completion);
    assert!(futures::poll!(completion.as_mut()).is_pending());
    cancellation.cancel();
    assert!(futures::poll!(completion.as_mut()).is_ready());
    assert_eq!(session.require_open(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn shutdown_is_ordered_with_session_failure() {
    let close_started = Arc::new(Notify::new());
    let finish_close = Arc::new(Notify::new());
    let started = Arc::clone(&close_started);
    let finish = Arc::clone(&finish_close);
    let client = GrpcClient::new(BoxCloneSyncService::new(service_fn(move |_request| {
        let started = Arc::clone(&started);
        let finish = Arc::clone(&finish);
        async move {
            started.notify_one();
            finish.notified().await;
            Ok(Response::builder()
                .header("content-type", "application/grpc")
                .header("grpc-status", "0")
                // An empty protobuf CloseSessionResponse in a gRPC frame.
                .body(Body::new(Full::new(Bytes::from_static(b"\0\0\0\0\0"))))
                .expect("close response"))
        }
    })));
    let closing = session(client.clone());
    let result = closing.request_shutdown();
    tokio::time::timeout(Duration::from_secs(5), close_started.notified())
        .await
        .expect("CloseSession started");

    // A callback can decide to fail just before shutdown starts, then reach
    // fail() after CloseSession is in flight. Recheck at the state transition.
    closing.fail("late callback failure".to_string());
    assert!(!closing.stopped.is_cancelled());
    finish_close.notify_one();
    assert_eq!(wait_for_watch(result).await, Ok(()));

    // If failure wins first, shutdown observes a closed session and skips the RPC.
    let failed = session(client);
    failed.fail("earlier callback failure".to_string());
    assert!(failed.stopped.is_cancelled());
    assert_eq!(wait_for_watch(failed.request_shutdown()).await, Ok(()));
}
