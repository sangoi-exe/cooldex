use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use super::*;
use tempfile::tempdir;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;

fn fake_starter(
    socket: PathBuf,
    starts: Arc<AtomicUsize>,
    handles: mpsc::UnboundedSender<tokio::task::JoinHandle<()>>,
) -> impl FnOnce() -> anyhow::Result<tokio::sync::oneshot::Receiver<()>> {
    move || {
        starts.fetch_add(1, Ordering::SeqCst);
        let (ended, receiver) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let listener = UnixListener::bind(socket).unwrap();
            let mut connections = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                write_frame(&mut stream, &ServerMessage::Ready)
                    .await
                    .unwrap();
                connections.push(stream);
                let _ = &ended;
            }
        });
        handles.send(handle).unwrap();
        Ok(receiver)
    }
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
        Arc::new(|_| panic!("unexpected pairing notice")),
    );
    for index in 0..300 {
        client
            .publish(Message {
                thread_id: "thread".into(),
                turn_id: "turn".into(),
                item_id: index.to_string(),
                sender: "Lead".into(),
                body: crate::MessageBody::Text("progress".into()),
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
            let Some(ClientMessage::Publish(message)) = read_frame(&mut input).await.unwrap()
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
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let same_lane = RuntimePaths::prepare(&executable, home.path()).unwrap();
    assert_eq!(paths.socket, same_lane.socket);
    let starts = Arc::new(AtomicUsize::new(0));
    let (handles_tx, mut handles_rx) = mpsc::unbounded_channel();
    let first = connect_with_starter(
        &paths,
        fake_starter(paths.socket.clone(), starts.clone(), handles_tx.clone()),
    );
    let second = connect_with_starter(
        &same_lane,
        fake_starter(paths.socket.clone(), starts.clone(), handles_tx),
    );
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert!(handles_rx.try_recv().is_ok_and(|handle| {
        handle.abort();
        true
    }));
    drop((first, second));
}

#[tokio::test]
async fn unresponsive_existing_socket_is_not_removed_or_restarted() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    drop(listener);
    let error = connect_with_starter(&paths, || panic!("must not start over an ambiguous socket"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unresponsive"));
    assert!(std::fs::symlink_metadata(&paths.socket).is_ok());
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
        Arc::new(|_| panic!("unexpected pairing notice")),
    );
    client
        .publish(Message {
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            item_id: "item".into(),
            sender: "sender".into(),
            body: crate::protocol::MessageBody::Text("not part of the diagnostic".into()),
        })
        .unwrap();
    let origin = tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap();
    assert_eq!(origin, Some(("thread".into(), "turn".into())));
}

#[tokio::test]
async fn pairing_frame_buffered_with_ready_reaches_the_callback() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(paths.socket).unwrap();
    let (notice_tx, mut notice_rx) = mpsc::unbounded_channel();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut frames = serde_json::to_vec(&ServerMessage::Ready).unwrap();
        frames.push(b'\n');
        frames.extend(
            serde_json::to_vec(&ServerMessage::Pairing(PairingNotice::Required {
                url: "http://127.0.0.1:12345/attempt".into(),
            }))
            .unwrap(),
        );
        frames.push(b'\n');
        stream.write_all(&frames).await.unwrap();
        let _ = stop_rx.await;
    });
    let client = Client::new(
        executable,
        home.path().into(),
        Arc::new(|_| Box::pin(async { Ok(()) })),
        Arc::new(|_, _| panic!("publication failed")),
        Arc::new(move |notice| {
            let _ = notice_tx.send(notice);
        }),
    );
    client
        .publish(Message {
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            item_id: "item".into(),
            sender: "Lead".into(),
            body: crate::MessageBody::Text("progress".into()),
        })
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), notice_rx.recv())
            .await
            .unwrap(),
        Some(PairingNotice::Required {
            url: "http://127.0.0.1:12345/attempt".into()
        })
    );
    drop(client);
    let _ = stop_tx.send(());
    server.await.unwrap();
}
