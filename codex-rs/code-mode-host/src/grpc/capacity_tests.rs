//! Merge-safety anchor: reject missing capacity instead of negotiating a budget for an older client.

use codex_code_mode_protocol::grpc as proto;
use codex_code_mode_protocol::grpc::code_mode_host_server::CodeModeHost;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use tonic::Code;
use tonic::Request;

use super::GrpcCodeModeHost;
use super::tests::open_session;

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
    for limit in [2, u32::MAX] {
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
    let first = small.delegate_permit().expect("first callback");
    let second = small.delegate_permit().expect("second callback");
    assert_eq!(
        small.delegate_permit().unwrap_err(),
        "code-mode session has too many pending delegate calls"
    );
    let mut remaining = (2..4096)
        .map(|_| large.delegate_permit().expect("shared capacity"))
        .collect::<Vec<_>>();
    assert_eq!(
        large.delegate_permit().unwrap_err(),
        "code-mode host has too many pending delegate calls"
    );
    drop((first, second));
    remaining.push(large.delegate_permit().expect("reused host slot"));
    remaining.push(large.delegate_permit().expect("reused host slot"));
    assert_eq!(
        large.delegate_permit().unwrap_err(),
        "code-mode session has too many pending delegate calls"
    );
    drop(remaining);
    assert!(small.delegate_permit().is_ok());
    assert!(large.delegate_permit().is_ok());
}

#[tokio::test]
async fn callback_headroom_does_not_raise_live_cell_or_subscription_limits() {
    let host = GrpcCodeModeHost::new();
    let (session_id, _lease) = open_session(&host).await;
    let session = host.state.session(&session_id).expect("session");
    let _cells = (0..128)
        .map(|_| host.state.cell_permit().expect("cell"))
        .collect::<Vec<_>>();
    assert_eq!(
        host.state.cell_permit().unwrap_err().code(),
        Code::ResourceExhausted
    );
    let _subscriptions = (0..128)
        .map(|_| session.subscribe(Vec::new()).expect("subscription"))
        .collect::<Vec<_>>();
    let Err(error) = session.subscribe(Vec::new()) else {
        panic!("accepted a 129th subscription");
    };
    assert_eq!(error.code(), Code::ResourceExhausted);
}
