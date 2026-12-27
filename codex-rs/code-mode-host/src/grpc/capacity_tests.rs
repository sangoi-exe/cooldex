//! Merge-safety anchor: reject missing capacity instead of negotiating a budget for an older client.

use codex_code_mode_protocol::CellId;
use codex_code_mode_protocol::grpc as proto;
use codex_code_mode_protocol::grpc::code_mode_host_server::CodeModeHost;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use tokio_util::sync::CancellationToken;
use tonic::Code;
use tonic::Request;

use super::GrpcCodeModeHost;
use super::tests::execute_events;
use super::tests::execute_request;
use super::tests::open_session;
use super::tests::tool;

#[tokio::test]
async fn missing_or_zero_callback_capacity_is_rejected() {
    let host = GrpcCodeModeHost::new();
    let Err(error) = host
        .open_session(Request::new(proto::OpenSessionRequest::default()))
        .await
    else {
        panic!("zero callback capacity admitted");
    };
    assert_eq!(error.code(), Code::InvalidArgument);
}

#[tokio::test]
async fn session_and_host_callback_capacity_are_bounded_and_reusable() {
    let host = GrpcCodeModeHost::new();
    let mut leases = Vec::new();
    let mut sessions = Vec::new();
    for limit in [3, u32::MAX] {
        let mut lease = host
            .open_session(Request::new(proto::OpenSessionRequest {
                max_pending_delegate_calls: limit,
                ..Default::default()
            }))
            .await
            .expect("open session")
            .into_inner();
        let event = lease.next().await.expect("opened event").expect("event");
        let Some(proto::session_event::Event::Opened(opened)) = event.event else {
            panic!("expected session opening");
        };
        sessions.push(host.state.session(&opened.session_id).expect("session"));
        leases.push(lease);
    }
    let small = &sessions[0];
    let large = &sessions[1];
    let mut calls = small.subscribe(Vec::new()).expect("tool subscription");
    let mut request = execute_request(
        &small.id.to_string(),
        "mixed",
        r#"notify("first"); notify("second"); await tools.echo({});"#,
    );
    request.enabled_tools = vec![tool("echo")];
    request.yield_time_ms = Some(60_000);
    let (_, mut execution) = execute_events(&host, request).await;
    let mut receipts = Vec::new();
    for _ in 0..2 {
        let event = leases[0].next().await.unwrap().unwrap();
        let Some(proto::session_event::Event::Notification(notification)) = event.event else {
            panic!("expected a pending notification");
        };
        receipts.push(proto::AcknowledgeNotificationRequest {
            session_id: small.id.to_string(),
            notification_id: notification.notification_id,
        });
    }
    let call = calls.next().await.unwrap().unwrap();
    assert_eq!(
        small.delegate_permit().unwrap_err(),
        "code-mode session has too many pending delegate calls"
    );
    let mut remaining = (3..4096)
        .map(|_| large.delegate_permit().expect("shared capacity"))
        .collect::<Vec<_>>();
    assert_eq!(
        large.delegate_permit().unwrap_err(),
        "code-mode host has too many pending delegate calls"
    );
    for _ in 0..2 {
        host.acknowledge_notification(Request::new(receipts[0].clone()))
            .await
            .expect("idempotent receipt");
    }
    let reused = small.delegate_permit().expect("reused session slot");
    assert!(small.delegate_permit().is_err());
    assert!(large.delegate_permit().is_err());
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    small
        .send_notification(
            "mixed".to_string(),
            CellId::new(call.cell_id.clone()),
            "outer-call".to_string(),
            "cancelled".to_string(),
            reused,
            &cancelled,
        )
        .await
        .expect_err("cancelled before publication");
    assert!(small.delegate_permit().is_ok());
    host.complete_tool_call(Request::new(proto::CompleteToolCallRequest {
        session_id: small.id.to_string(),
        invocation_id: call.invocation_id,
        outcome: Some(proto::complete_tool_call_request::Outcome::Succeeded(
            proto::ToolCallSucceeded {
                output_json: b"null".to_vec(),
            },
        )),
    }))
    .await
    .expect("complete tool");
    assert!(matches!(
        execution.next().await.unwrap().unwrap().event,
        Some(proto::execute_event::Event::Outcome(_))
    ));
    assert!(matches!(
        leases[0].next().await.unwrap().unwrap().event,
        Some(proto::session_event::Event::CellClosed(_))
    ));
    remaining.push(large.delegate_permit().expect("reused host slot"));
    remaining.push(large.delegate_permit().expect("reused host slot"));
    assert!(large.delegate_permit().is_err());
    host.state
        .close_session(&small.id.to_string())
        .await
        .expect("end lease");
    remaining.push(
        large
            .delegate_permit()
            .expect("unacknowledged notification released"),
    );
    assert_eq!(
        large.delegate_permit().unwrap_err(),
        "code-mode session has too many pending delegate calls"
    );
    drop(remaining);
    assert!(large.delegate_permit().is_ok());
}

#[tokio::test]
async fn callback_headroom_does_not_raise_live_cell_or_subscription_limits() {
    let host = GrpcCodeModeHost::new();
    let (session_id, _lease) = open_session(&host).await;
    let session = host.state.session(&session_id).expect("session");
    let mut cells = (0..128)
        .map(|_| host.state.cell_permit().expect("cell"))
        .collect::<Vec<_>>();
    let mut request = execute_request(&session_id, "retry", "text('admitted');");
    request.yield_time_ms = Some(60_000);
    let Err(error) = host.execute(Request::new(request.clone())).await else {
        panic!("accepted a 129th cell");
    };
    assert_eq!(error.code(), Code::ResourceExhausted);
    drop(cells.pop().expect("release one cell"));
    let (_, mut execution) = execute_events(&host, request).await;
    assert!(matches!(
        execution.next().await.unwrap().unwrap().event,
        Some(proto::execute_event::Event::Outcome(
            proto::ExecutionOutcome {
                outcome: Some(proto::execution_outcome::Outcome::Completed(_)),
                ..
            }
        ))
    ));
    let _subscriptions = (0..128)
        .map(|_| session.subscribe(Vec::new()).expect("subscription"))
        .collect::<Vec<_>>();
    let Err(error) = session.subscribe(Vec::new()) else {
        panic!("accepted a 129th subscription");
    };
    assert_eq!(error.code(), Code::ResourceExhausted);
}
