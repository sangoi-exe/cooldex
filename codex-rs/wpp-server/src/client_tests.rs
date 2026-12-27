use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use super::*;
use crate::protocol::ChannelSettings;
use crate::protocol::ChannelStatus;
use crate::protocol::ControlRequest;
use crate::protocol::ControlResponse;
use crate::protocol::LinkState;
use crate::protocol::PairingPage;
use crate::protocol::PairingStatus;
use tempfile::tempdir;
use tokio::net::UnixListener;

#[test]
fn private_pairing_url_is_redacted_from_frame_debug() {
    let url = "http://127.0.0.1:1234/private";
    let frame = ServerMessage::Control(ControlResponse::Pair(Ok(PairingPage {
        url: url.into(),
        started: Some(1),
    })));
    assert!(!format!("{frame:?}").contains(url));
}

#[tokio::test]
async fn controller_routes_interleaved_updates_and_observer_does_not_hold_lease() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(paths.socket).unwrap();
    let pending = ChannelStatus {
        settings: ChannelSettings {
            enabled: true,
            include_subagent_messages: false,
        },
        link: LinkState::Unlinked,
        pairing: PairingStatus::Pending(42),
        revision: 8,
    };
    let url = "http://127.0.0.1:1234/private";
    let server = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        write_frame(&mut stream, &ServerMessage::Ready)
            .await
            .unwrap();
        let mut input = BufReader::new(stream);
        assert!(matches!(
            read_frame::<ClientMessage>(&mut input).await.unwrap(),
            Some(ClientMessage::Control(ControlRequest::Pair {
                expected_revision: 7
            }))
        ));
        write_frame(input.get_mut(), &ServerMessage::StatusChanged(pending))
            .await
            .unwrap();
        write_frame(
            input.get_mut(),
            &ServerMessage::Control(ControlResponse::Pair(Ok(PairingPage {
                url: url.into(),
                started: Some(42),
            }))),
        )
        .await
        .unwrap();
        assert!(
            read_frame::<ClientMessage>(&mut input)
                .await
                .unwrap()
                .is_none()
        );
    };
    let client = async {
        let mut controller = Controller::connect(&executable, home.path()).await.unwrap();
        let mut updates = controller.subscribe();
        let page = controller.pair(7).await.unwrap();
        assert_eq!(page.url, url);
        assert_eq!(page.started, Some(42));
        updates.changed().await.unwrap();
        assert_eq!(*updates.borrow_and_update(), Some(pending));
        drop(controller);
        assert!(updates.changed().await.is_err());
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn publishes_a_burst_in_order_before_the_service_is_ready() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(paths.socket).unwrap();
    let client = Client::new(
        executable,
        home.path().into(),
        Arc::new(|_| Box::pin(async { Ok(()) })),
        Arc::new(|_, _| panic!("publication failed")),
    );
    for index in 0..300 {
        client
            .publish(Message {
                publisher_id: "publisher".into(),
                thread_id: "thread".into(),
                turn_id: "turn".into(),
                item_id: index.to_string(),
                sender: "Lead".into(),
                origin: crate::PublicationOrigin::Lead,
                accepts_direct_input: true,
                body: crate::MessageBody::Text {
                    kind: crate::TextKind::Update,
                    text: "progress".into(),
                },
            })
            .unwrap();
    }
    let receive = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        write_frame(&mut stream, &ServerMessage::Ready)
            .await
            .unwrap();
        let mut input = BufReader::new(stream);
        for index in 0..300 {
            let Some(ClientMessage::Publish { message, .. }) =
                read_frame(&mut input).await.unwrap()
            else {
                panic!("expected a publication");
            };
            assert_eq!(message.item_id, index.to_string());
        }
    };
    tokio::time::timeout(Duration::from_secs(5), receive)
        .await
        .unwrap();
}

#[tokio::test]
async fn concurrent_first_connections_start_one_service_and_reuse_its_lane() {
    let home = tempdir().unwrap();
    let executable = home.path().join("test-codex");
    std::fs::write(
        &executable,
        r#"#!/usr/bin/env python3
import os, socket, sys
from pathlib import Path
assert sys.argv[1:] == ['wpp-server']
home = Path(os.environ['CODEX_HOME'])
with (home / 'starts').open('a') as starts:
    print(os.getpid(), os.getsid(0), file=starts)
with socket.socket(socket.AF_UNIX) as listener:
    listener.bind(str(home / 'whatsapp/runtime/source/service.sock'))
    listener.listen(2)
    peers = []
    for _ in range(2):
        peer, _ = listener.accept()
        peer.sendall(b'{"type":"ready"}\n')
        peers.append(peer)
    for peer in peers:
        with peer:
            peer.recv(1)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (first, second) = tokio::join!(
        connect_or_start(&executable, home.path()),
        connect_or_start(&executable, home.path())
    );
    let first = first.unwrap();
    let second = second.unwrap();
    let starts = std::fs::read_to_string(home.path().join("starts")).unwrap();
    assert_eq!(starts.lines().count(), 1);
    let (pid, sid) = starts.trim_end().split_once(' ').unwrap();
    assert_eq!(
        pid, sid,
        "the service must not share its caller's terminal session"
    );
    drop((first, second));
}

#[tokio::test]
async fn unresponsive_existing_socket_is_not_removed_or_restarted() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    let inode = std::fs::symlink_metadata(&paths.socket).unwrap().ino();
    let error = connect_or_start(&executable, home.path())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unresponsive"));
    let observation = OrphanSocket::inspect(&executable, home.path())
        .await
        .unwrap();
    assert!(observation.is_some());
    assert_eq!(
        std::fs::symlink_metadata(&paths.socket).unwrap().ino(),
        inode
    );
}

#[tokio::test]
async fn orphan_click_never_removes_a_different_orphan() {
    let home = tempdir().unwrap();
    let executable = home.path().join("not-started");
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    let observation = OrphanSocket::inspect(&executable, home.path())
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(&paths.socket).unwrap();
    let replacement = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(replacement);
    let inode = std::fs::symlink_metadata(&paths.socket).unwrap().ino();
    assert!(
        observation
            .reconnect(&executable, home.path())
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::symlink_metadata(&paths.socket).unwrap().ino(),
        inode
    );
}

#[tokio::test]
async fn orphan_click_preserves_bound_non_listening_socket_with_spaces_in_path() {
    let root = tempdir().unwrap();
    let home = root.path().join("home with spaces");
    std::fs::create_dir(&home).unwrap();
    let executable = home.join("not-started");
    let paths = RuntimePaths::prepare(&executable, &home).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    let observation = OrphanSocket::inspect(&executable, &home)
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(&paths.socket).unwrap();

    let socket = tokio::net::UnixSocket::new_stream().unwrap();
    socket.bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        OrphanSocket::inspect(&executable, &home)
            .await
            .unwrap()
            .is_none()
    );
    assert!(observation.reconnect(&executable, &home).await.is_err());
    assert!(std::fs::symlink_metadata(&paths.socket).is_ok());
}

#[tokio::test]
async fn orphan_click_preserves_a_recovered_listener_and_reads_its_status() {
    let home = tempdir().unwrap();
    let executable = home.path().join("not-started");
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    let observation = OrphanSocket::inspect(&executable, home.path())
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(&paths.socket).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    let inode = std::fs::symlink_metadata(&paths.socket).unwrap().ino();
    let expected = ChannelStatus {
        settings: ChannelSettings {
            enabled: false,
            include_subagent_messages: true,
        },
        link: LinkState::Linked,
        pairing: PairingStatus::Idle,
        revision: 99,
    };
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        write_frame(&mut stream, &ServerMessage::Ready)
            .await
            .unwrap();
        let mut input = BufReader::new(stream);
        assert!(matches!(
            read_frame::<ClientMessage>(&mut input).await.unwrap(),
            Some(ClientMessage::Control(ControlRequest::Status))
        ));
        write_frame(
            input.get_mut(),
            &ServerMessage::Control(ControlResponse::Status(Ok(expected))),
        )
        .await
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    });
    let mut controller = observation
        .reconnect(&executable, home.path())
        .await
        .unwrap();
    assert_eq!(controller.status().await.unwrap(), expected);
    assert_eq!(
        std::fs::symlink_metadata(&paths.socket).unwrap().ino(),
        inode
    );
    server.await.unwrap();
}

#[tokio::test]
async fn orphan_observation_cannot_be_used_for_another_home() {
    let home = tempdir().unwrap();
    let other = tempdir().unwrap();
    let executable = home.path().join("not-started");
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    let observation = OrphanSocket::inspect(&executable, home.path())
        .await
        .unwrap()
        .unwrap();
    assert!(
        observation
            .reconnect(&executable, other.path())
            .await
            .is_err()
    );
    assert!(std::fs::symlink_metadata(&paths.socket).is_ok());
}

#[tokio::test]
async fn orphan_inspection_and_release_reject_non_private_or_symlink_nodes() {
    let home = tempdir().unwrap();
    let executable = home.path().join("not-started");
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    let observation = OrphanSocket::inspect(&executable, home.path())
        .await
        .unwrap()
        .unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(
        OrphanSocket::inspect(&executable, home.path())
            .await
            .is_err()
    );
    assert!(
        observation
            .reconnect(&executable, home.path())
            .await
            .is_err()
    );
    assert!(std::fs::symlink_metadata(&paths.socket).is_ok());

    std::fs::remove_file(&paths.socket).unwrap();
    let target = home.path().join("target");
    std::fs::write(&target, "unchanged").unwrap();
    std::os::unix::fs::symlink(&target, &paths.socket).unwrap();
    assert!(
        OrphanSocket::inspect(&executable, home.path())
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(target).unwrap(), "unchanged");
    assert!(
        std::fs::symlink_metadata(&paths.socket)
            .unwrap()
            .is_symlink()
    );
}

#[tokio::test]
async fn failed_start_reports_only_the_publication_origin() {
    let home = tempdir().unwrap();
    let (failures, mut received) = mpsc::unbounded_channel();
    let on_answer: ReplyHandler = Arc::new(|_| Box::pin(async { Ok(()) }));
    let client = Client::new(
        home.path().join("missing-codex"),
        home.path().to_path_buf(),
        on_answer,
        Arc::new(move |thread, turn| {
            let _ = failures.send((thread.to_owned(), turn.to_owned()));
        }),
    );
    client
        .publish(Message {
            publisher_id: "publisher".into(),
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            item_id: "item".into(),
            sender: "sender".into(),
            origin: crate::PublicationOrigin::Lead,
            accepts_direct_input: true,
            body: crate::protocol::MessageBody::Text {
                kind: crate::TextKind::Unphased,
                text: "not part of the diagnostic".into(),
            },
        })
        .unwrap();
    let origin = tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap();
    assert_eq!(origin, Some(("thread".into(), "turn".into())));
}

#[tokio::test]
async fn lost_control_connection_never_replays_logout() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(paths.socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        write_frame(&mut stream, &ServerMessage::Ready)
            .await
            .unwrap();
        let mut input = BufReader::new(stream);
        assert!(matches!(
            read_frame::<ClientMessage>(&mut input).await.unwrap(),
            Some(ClientMessage::Control(
                crate::protocol::ControlRequest::Logout {
                    expected_revision: 7
                }
            ))
        ));
        drop(input);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    });
    let mut controller = Controller::connect(&executable, home.path()).await.unwrap();
    assert!(controller.logout(7).await.is_err());
    assert!(controller.logout(7).await.is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn cancelled_diagnosis_drains_late_reply_and_preserves_scan_lease() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(paths.socket).unwrap();
    let current = ChannelStatus {
        settings: ChannelSettings {
            enabled: true,
            include_subagent_messages: false,
        },
        link: LinkState::Unlinked,
        pairing: PairingStatus::Pending(42),
        revision: 8,
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (controller, mut peer) = tokio::join!(Controller::connect(&executable, home.path()), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            write_frame(&mut stream, &ServerMessage::Ready).await.unwrap();
            BufReader::new(stream)
        });
        let mut controller = controller.unwrap();
        let mut updates = controller.subscribe();
        tokio::select! {
            request = read_frame::<ClientMessage>(&mut peer) => {
                assert!(matches!(request.unwrap(), Some(ClientMessage::Control(ControlRequest::Diagnose))));
            }
            result = controller.diagnose() => panic!("diagnosis unexpectedly completed: {result:?}"),
        }
        assert!(controller.is_connected());
        let server = async {
            let late = ControlResponse::Status(Err("expired observation".into()));
            write_frame(peer.get_mut(), &ServerMessage::Control(late)).await.unwrap();
            write_frame(peer.get_mut(), &ServerMessage::StatusChanged(current)).await.unwrap();
            assert!(matches!(
                read_frame::<ClientMessage>(&mut peer).await.unwrap(),
                Some(ClientMessage::Control(ControlRequest::Status))
            ));
            let status = ControlResponse::Status(Ok(current));
            write_frame(peer.get_mut(), &ServerMessage::Control(status)).await.unwrap();
        };
        let (status, ()) = tokio::join!(controller.status(), server);
        assert_eq!(status.unwrap(), current);
        updates.changed().await.unwrap();
        assert_eq!(*updates.borrow_and_update(), Some(current));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelled_control_request_closes_connection_before_another_action() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(paths.socket).unwrap();
    let (request_seen_tx, request_seen_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        write_frame(&mut stream, &ServerMessage::Ready)
            .await
            .unwrap();
        let mut input = BufReader::new(stream);
        assert!(matches!(
            read_frame::<ClientMessage>(&mut input).await.unwrap(),
            Some(ClientMessage::Control(
                crate::protocol::ControlRequest::Logout { .. }
            ))
        ));
        request_seen_tx.send(()).unwrap();
        assert!(
            read_frame::<ClientMessage>(&mut input)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    });
    let mut controller = Controller::connect(&executable, home.path()).await.unwrap();
    {
        let request = controller.logout(7);
        tokio::pin!(request);
        tokio::select! {
            _ = request_seen_rx => {}
            result = &mut request => panic!("request unexpectedly completed: {result:?}"),
        }
    }
    assert!(controller.status().await.is_err());
    server.await.unwrap();
}
