use super::*;
use std::sync::Arc;
use tempfile::TempDir;
use tempfile::tempdir;
use tokio::net::unix::OwnedReadHalf;
use tokio::net::unix::OwnedWriteHalf;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(2);

struct TestClient {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
}

impl TestClient {
    async fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (read, write) = stream.into_split();
        let mut read = BufReader::new(read);
        assert!(matches!(
            read_frame::<ServerMessage>(&mut read).await.unwrap(),
            Some(ServerMessage::Ready)
        ));
        Self { read, write }
    }

    async fn send(&mut self, frame: ClientMessage) {
        write_frame(&mut self.write, &frame).await.unwrap();
    }

    async fn answer(&mut self) -> Answer {
        match timeout(WAIT, read_frame::<ServerMessage>(&mut self.read))
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            ServerMessage::Answer(answer) => answer,
            other => panic!("expected answer, got {other:?}"),
        }
    }

    async fn pairing(&mut self) -> PairingNotice {
        match timeout(WAIT, read_frame::<ServerMessage>(&mut self.read))
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            ServerMessage::Pairing(notice) => notice,
            other => panic!("expected pairing notice, got {other:?}"),
        }
    }
}

struct BrokerFixture {
    _home: TempDir,
    socket: PathBuf,
    jobs: mpsc::UnboundedReceiver<BrowserJob>,
    browser: mpsc::UnboundedSender<BrowserEvent>,
    disconnected: mpsc::UnboundedReceiver<u64>,
    broker: tokio::task::JoinHandle<anyhow::Result<File>>,
}

impl BrokerFixture {
    fn new() -> Self {
        let home = tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
        let socket = paths.socket.clone();
        let listener = UnixListener::bind(&socket).unwrap();
        let (jobs_tx, jobs) = mpsc::unbounded_channel();
        let (browser, browser_rx) = mpsc::unbounded_channel();
        let (disconnected_tx, disconnected) = mpsc::unbounded_channel();
        let broker = tokio::spawn(async move {
            run_broker(listener, &paths, jobs_tx, browser_rx, Some(disconnected_tx)).await
        });
        Self {
            _home: home,
            socket,
            jobs,
            browser,
            disconnected,
            broker,
        }
    }

    async fn job(&mut self) -> BrowserJob {
        timeout(WAIT, self.jobs.recv()).await.unwrap().unwrap()
    }

    fn sent(&self, job: &BrowserJob, id: &str) {
        self.browser
            .send(BrowserEvent::Sent {
                id: job.id,
                result: Ok(id.to_owned()),
            })
            .unwrap();
    }

    fn quote(&self, id: &str, quoted_id: &str, text: &str) {
        self.browser
            .send(BrowserEvent::Page(PageEvent::Quote(IncomingQuote {
                id: id.to_owned(),
                quoted_id: quoted_id.to_owned(),
                text: text.to_owned(),
            })))
            .unwrap();
    }

    fn pairing(&self, notice: PairingNotice) {
        self.browser
            .send(BrowserEvent::Page(PageEvent::Pairing(notice)))
            .unwrap();
    }

    async fn stop(self) {
        let lock = timeout(WAIT, self.broker).await.unwrap().unwrap().unwrap();
        drop(lock);
    }
}

fn question(thread: &str, index: usize, title: &str, options: &[&str]) -> Message {
    Message {
        thread_id: thread.to_owned(),
        turn_id: format!("{thread}-turn"),
        item_id: format!("{thread}-item"),
        sender: format!("{thread}-sender"),
        body: MessageBody::Question {
            index,
            title: title.to_owned(),
            options: options.iter().map(|option| (*option).to_owned()).collect(),
        },
    }
}

#[tokio::test]
async fn fifo_sends_complete_before_reversed_quotes_route_to_their_origins() {
    let mut fixture = BrokerFixture::new();
    let mut a = TestClient::connect(&fixture.socket).await;
    let mut b = TestClient::connect(&fixture.socket).await;
    let message_a = question("A", 0, "Proceed?", &["Yes", "No"]);
    let message_b = question("B", 1, "Choose", &["First label", "Exact second label"]);
    a.send(ClientMessage::Publish(message_a.clone())).await;
    let first = fixture.job().await;
    a.send(ClientMessage::Publish(message_a)).await;
    b.send(ClientMessage::Publish(message_b)).await;

    assert_eq!(
        first.text,
        "Codex | A-sender\n\nQuestion 1: Proceed?\n1. Yes\n2. No"
    );
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    fixture.sent(&first, "out-a");
    let second = fixture.job().await;
    assert_eq!(
        second.text,
        "Codex | B-sender\n\nQuestion 2: Choose\n1. First label\n2. Exact second label"
    );
    fixture.sent(&second, "out-b");

    fixture.quote("in-b", "out-b", "2");
    fixture.quote("in-b", "out-b", "2");
    fixture.quote("in-a", "out-a", "free form answer");
    assert_eq!(
        b.answer().await,
        Answer {
            thread_id: "B".into(),
            turn_id: "B-turn".into(),
            item_id: "B-item".into(),
            question: Some(QuestionRef {
                index: 1,
                title: "Choose".into()
            }),
            text: "Exact second label".into(),
            whatsapp_id: "in-b".into(),
        }
    );
    assert_eq!(
        a.answer().await,
        Answer {
            thread_id: "A".into(),
            turn_id: "A-turn".into(),
            item_id: "A-item".into(),
            question: Some(QuestionRef {
                index: 0,
                title: "Proceed?".into()
            }),
            text: "free form answer".into(),
            whatsapp_id: "in-a".into(),
        }
    );
    b.send(ClientMessage::ReplyResult {
        whatsapp_id: "in-b".into(),
        accepted: false,
    })
    .await;
    a.send(ClientMessage::ReplyResult {
        whatsapp_id: "in-a".into(),
        accepted: true,
    })
    .await;
    let refusal = fixture.job().await;
    assert_eq!(refusal.text, REFUSAL_NOTICE);
    fixture.sent(&refusal, "notice");
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    drop((a, b));
    fixture.stop().await;
}

#[tokio::test]
async fn disconnected_origin_is_not_reassigned_and_last_client_stops_broker() {
    let mut fixture = BrokerFixture::new();
    let mut a = TestClient::connect(&fixture.socket).await;
    let mut b = TestClient::connect(&fixture.socket).await;
    let origin = question("A", 0, "Proceed?", &["Yes", "No"]);
    a.send(ClientMessage::Publish(origin.clone())).await;
    let sent = fixture.job().await;
    fixture.sent(&sent, "out-a");
    drop(a);
    assert_eq!(
        timeout(WAIT, fixture.disconnected.recv()).await.unwrap(),
        Some(0)
    );

    let mut replacement = TestClient::connect(&fixture.socket).await;
    replacement.send(ClientMessage::Publish(origin)).await;
    b.send(ClientMessage::Publish(question("B", 0, "Barrier", &["Go"])))
        .await;
    let barrier = fixture.job().await;
    assert!(barrier.text.contains("B-sender"));
    fixture.sent(&barrier, "out-b");
    fixture.quote("in-stale", "out-a", "1");
    let notice = fixture.job().await;
    assert_eq!(notice.text, REFUSAL_NOTICE);
    fixture.sent(&notice, "notice");
    fixture.quote("in-stale", "out-a", "1");
    fixture.quote("unknown", "not-ours", "text");
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    assert!(
        timeout(
            Duration::from_millis(50),
            read_frame::<ServerMessage>(&mut b.read)
        )
        .await
        .is_err()
    );
    assert!(
        timeout(
            Duration::from_millis(50),
            read_frame::<ServerMessage>(&mut replacement.read)
        )
        .await
        .is_err()
    );
    drop((b, replacement));
    fixture.stop().await;
}

#[tokio::test]
async fn accepted_publication_survives_origin_disconnect_while_another_client_is_sending() {
    let mut fixture = BrokerFixture::new();
    let mut a = TestClient::connect(&fixture.socket).await;
    let mut b = TestClient::connect(&fixture.socket).await;
    b.send(ClientMessage::Publish(question("B", 0, "Hold", &["Go"])))
        .await;
    let held = fixture.job().await;
    assert_eq!(held.text, "Codex | B-sender\n\nQuestion 1: Hold\n1. Go");

    a.send(ClientMessage::Publish(question(
        "A",
        0,
        "Still accepted",
        &["Yes"],
    )))
    .await;
    drop(a);
    assert_eq!(
        timeout(WAIT, fixture.disconnected.recv()).await.unwrap(),
        Some(0)
    );
    fixture.sent(&held, "out-b");

    let accepted = fixture.job().await;
    assert_eq!(
        accepted.text,
        "Codex | A-sender\n\nQuestion 1: Still accepted\n1. Yes"
    );
    fixture.sent(&accepted, "out-a");
    fixture.quote("in-a", "out-a", "1");
    let refusal = fixture.job().await;
    assert_eq!(refusal.text, REFUSAL_NOTICE);
    fixture.sent(&refusal, "notice");
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    assert!(
        timeout(
            Duration::from_millis(50),
            read_frame::<ServerMessage>(&mut b.read)
        )
        .await
        .is_err()
    );
    drop(b);
    fixture.stop().await;
}

#[tokio::test]
async fn provider_failure_reports_origin_without_retrying() {
    let mut fixture = BrokerFixture::new();
    let mut client = TestClient::connect(&fixture.socket).await;
    client
        .send(ClientMessage::Publish(question(
            "A",
            0,
            "Question",
            &["One"],
        )))
        .await;
    let job = fixture.job().await;
    fixture
        .browser
        .send(BrowserEvent::Sent {
            id: job.id,
            result: Err(anyhow::anyhow!("provider detail is not sent to clients")),
        })
        .unwrap();
    assert!(matches!(
        timeout(WAIT, read_frame::<ServerMessage>(&mut client.read)).await.unwrap().unwrap(),
        Some(ServerMessage::SendFailed { thread_id, turn_id }) if thread_id == "A" && turn_id == "A-turn"
    ));
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    drop(client);
    fixture.stop().await;
}

#[tokio::test]
async fn quote_before_send_result_waits_for_id_without_blocking_earlier_routes() {
    let mut fixture = BrokerFixture::new();
    let mut a = TestClient::connect(&fixture.socket).await;
    let mut b = TestClient::connect(&fixture.socket).await;
    a.send(ClientMessage::Publish(question("A", 0, "First", &["Yes"])))
        .await;
    let first = fixture.job().await;
    fixture.sent(&first, "out-a");
    b.send(ClientMessage::Publish(question(
        "B",
        0,
        "Qual cor?",
        &["azul", "verde"],
    )))
    .await;
    let second = fixture.job().await;

    fixture.quote("early-b", "out-b", "1");
    fixture.quote("early-b", "out-b", "1");
    fixture.quote("reply-a", "out-a", "hello");
    assert_eq!(a.answer().await.text, "hello");
    fixture.sent(&second, "out-b");
    let answer = b.answer().await;
    assert_eq!(answer.thread_id, "B");
    assert_eq!(answer.text, "azul");
    assert_eq!(answer.whatsapp_id, "early-b");
    assert!(
        timeout(
            Duration::from_millis(50),
            read_frame::<ServerMessage>(&mut b.read)
        )
        .await
        .is_err()
    );
    drop((a, b));
    fixture.stop().await;
}

#[tokio::test]
async fn browser_start_failure_reports_first_and_subsequent_jobs_without_relaunch() {
    let home = tempdir().unwrap();
    let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        home.path().join("missing-chromium"),
        home.path().join("chromium-profile"),
        "15551234567".into(),
        jobs_rx,
        events_tx,
        shutdown_rx,
    ));
    jobs_tx
        .send(BrowserJob {
            id: 4,
            text: "first".into(),
        })
        .unwrap();
    match timeout(WAIT, events_rx.recv()).await.unwrap().unwrap() {
        BrowserEvent::Sent { id, result } => {
            assert_eq!(id, 4);
            assert_eq!(
                result.unwrap_err().to_string(),
                "starting dedicated Chromium"
            );
        }
        _ => panic!("expected initial launch failure"),
    }
    jobs_tx
        .send(BrowserJob {
            id: 5,
            text: "second".into(),
        })
        .unwrap();
    match timeout(WAIT, events_rx.recv()).await.unwrap().unwrap() {
        BrowserEvent::Sent { id, result } => {
            assert_eq!(id, 5);
            assert_eq!(
                result.unwrap_err().to_string(),
                "WhatsApp browser is unavailable"
            );
        }
        _ => panic!("expected retained unavailable state"),
    }
    shutdown_tx.send(()).unwrap();
    timeout(WAIT, worker).await.unwrap().unwrap();
}

#[tokio::test]
async fn first_browser_start_failure_reaches_the_originating_socket() {
    let home = tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
    let (browser_tx, browser_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        home.path().join("missing-chromium"),
        paths.profile.clone(),
        "15551234567".into(),
        jobs_rx,
        browser_tx,
        shutdown_rx,
    ));
    let socket = paths.socket.clone();
    let broker =
        tokio::spawn(async move { run_broker(listener, &paths, jobs_tx, browser_rx, None).await });
    let mut client = TestClient::connect(&socket).await;
    client
        .send(ClientMessage::Publish(question(
            "A",
            0,
            "Question",
            &["One"],
        )))
        .await;
    assert!(matches!(
        timeout(WAIT, read_frame::<ServerMessage>(&mut client.read)).await.unwrap().unwrap(),
        Some(ServerMessage::SendFailed { thread_id, turn_id }) if thread_id == "A" && turn_id == "A-turn"
    ));
    drop(client);
    let lock = timeout(WAIT, broker).await.unwrap().unwrap().unwrap();
    let _ = shutdown_tx.send(());
    timeout(WAIT, worker).await.unwrap().unwrap();
    drop(lock);
}

#[tokio::test]
async fn page_failure_interrupts_owned_send_and_fails_later_jobs_without_retry() {
    let home = tempdir().unwrap();
    let chromium = home.path().join("fake-chromium");
    std::fs::write(
        &chromium,
        r#"#!/usr/bin/env python3
import json
import os

def record(action):
    with open(os.path.join(os.path.dirname(__file__), 'browser-actions'), 'a') as log:
        print(action, file=log)

pending = b''
sends = 0
while True:
    chunk = os.read(3, 65536)
    if not chunk:
        break
    pending += chunk
    while b'\0' in pending:
        frame, pending = pending.split(b'\0', 1)
        request = json.loads(frame)
        method = request['method']
        if method == 'Target.createTarget':
            result = {'targetId': 'owned-page'}
        elif method == 'Target.attachToTarget':
            result = {'sessionId': 'owned-session'}
        elif method == 'Runtime.evaluate' and request['params']['awaitPromise']:
            sends += 1
            record('send')
            if sends != 1:
                # Leave the provider promise unresolved and the CDP pipe open.
                continue
            result = {'result': {'value': {'id': None, 'error': {'stage': 'send', 'name': 'Rejected', 'code': 42}}}}
        elif method == 'Runtime.evaluate':
            failure = {'stage': 'load', 'name': 'TypeError', 'code': None} if sends >= 2 else None
            result = {'result': {'value': {'state': 'error' if failure else 'ready', 'synced': not failure, 'error': failure, 'messages': []}}}
        else:
            result = {}
        if method == 'Browser.close':
            record('close')
        os.write(4, json.dumps({'id': request['id'], 'result': result}).encode() + b'\0')
        if method == 'Browser.close':
            raise SystemExit(0)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&chromium, std::fs::Permissions::from_mode(0o700)).unwrap();
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    let socket = paths.socket.clone();
    let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
    let (browser_tx, browser_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        chromium,
        paths.profile.clone(),
        "15551234567".into(),
        jobs_rx,
        browser_tx,
        shutdown_rx,
    ));
    let broker =
        tokio::spawn(async move { run_broker(listener, &paths, jobs_tx, browser_rx, None).await });
    let mut client = TestClient::connect(&socket).await;
    let threads = ["rejected-by-provider", "interrupted", "queued"];
    for thread in threads {
        client
            .send(ClientMessage::Publish(question(thread, 0, "Ready?", &[])))
            .await;
    }
    for thread in threads {
        assert!(matches!(
            timeout(Duration::from_secs(5), read_frame::<ServerMessage>(&mut client.read)).await.unwrap().unwrap(),
            Some(ServerMessage::SendFailed { thread_id, turn_id }) if thread_id == thread && turn_id == format!("{thread}-turn")
        ));
    }
    assert_eq!(
        std::fs::read_to_string(home.path().join("browser-actions")).unwrap(),
        "send\nsend\nclose\n"
    );
    drop(client);
    let lock = timeout(WAIT, broker).await.unwrap().unwrap().unwrap();
    let _ = shutdown_tx.send(());
    timeout(WAIT, worker).await.unwrap().unwrap();
    drop(lock);
}

#[tokio::test]
async fn current_pairing_link_reaches_both_clients_once_and_sync_retires_it() {
    let mut fixture = BrokerFixture::new();
    let mut a = TestClient::connect(&fixture.socket).await;
    a.send(ClientMessage::Publish(question("A", 0, "First", &["Yes"])))
        .await;
    let first = fixture.job().await;
    let required = PairingNotice::Required {
        url: "http://127.0.0.1:12345/attempt".into(),
    };
    fixture.pairing(required.clone());
    assert_eq!(a.pairing().await, required);
    fixture.pairing(required.clone());

    let mut b = TestClient::connect(&fixture.socket).await;
    assert_eq!(b.pairing().await, required);
    b.send(ClientMessage::Publish(question("B", 0, "Second", &["Yes"])))
        .await;
    fixture.pairing(PairingNotice::Synchronized);
    assert_eq!(a.pairing().await, PairingNotice::Synchronized);
    assert_eq!(b.pairing().await, PairingNotice::Synchronized);

    let mut later = TestClient::connect(&fixture.socket).await;
    assert!(
        timeout(
            Duration::from_millis(50),
            read_frame::<ServerMessage>(&mut later.read)
        )
        .await
        .is_err()
    );
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    fixture.sent(&first, "out-a");
    let second = fixture.job().await;
    assert_eq!(
        second.text,
        "Codex | B-sender\n\nQuestion 1: Second\n1. Yes"
    );
    fixture.sent(&second, "out-b");
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    drop((a, b, later));
    fixture.stop().await;
}

#[tokio::test]
async fn real_clients_receive_current_link_while_first_browser_send_waits() {
    let mut fixture = BrokerFixture::new();
    let executable = std::env::current_exe().unwrap();
    let home = fixture._home.path().to_path_buf();
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let a = crate::Client::new(
        executable.clone(),
        home.clone(),
        Arc::new(|_| Box::pin(async { Ok(()) })),
        Arc::new(|_, _| panic!("publication failed")),
        Arc::new(move |notice| {
            let _ = a_tx.send(notice);
        }),
    );
    a.publish(question("A", 0, "First", &["Yes"])).unwrap();
    let first = fixture.job().await;
    let required = PairingNotice::Required {
        url: "http://127.0.0.1:12345/attempt".into(),
    };
    fixture.pairing(required.clone());
    assert_eq!(
        timeout(WAIT, a_rx.recv()).await.unwrap(),
        Some(required.clone())
    );

    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let b = crate::Client::new(
        executable,
        home,
        Arc::new(|_| Box::pin(async { Ok(()) })),
        Arc::new(|_, _| panic!("publication failed")),
        Arc::new(move |notice| {
            let _ = b_tx.send(notice);
        }),
    );
    b.publish(question("B", 0, "Second", &["Yes"])).unwrap();
    assert_eq!(timeout(WAIT, b_rx.recv()).await.unwrap(), Some(required));
    assert!(
        timeout(Duration::from_millis(50), fixture.jobs.recv())
            .await
            .is_err()
    );
    fixture.pairing(PairingNotice::Synchronized);
    assert_eq!(
        timeout(WAIT, a_rx.recv()).await.unwrap(),
        Some(PairingNotice::Synchronized)
    );
    assert_eq!(
        timeout(WAIT, b_rx.recv()).await.unwrap(),
        Some(PairingNotice::Synchronized)
    );
    fixture.sent(&first, "out-a");
    let second = fixture.job().await;
    assert_eq!(
        second.text,
        "Codex | B-sender\n\nQuestion 1: Second\n1. Yes"
    );
    fixture.sent(&second, "out-b");
    drop((a, b));
    fixture.stop().await;
}

#[tokio::test]
async fn unavailable_retires_link_and_initial_synced_start_has_no_notice() {
    let mut fixture = BrokerFixture::new();
    let mut a = TestClient::connect(&fixture.socket).await;
    a.send(ClientMessage::Publish(question("A", 0, "First", &["Yes"])))
        .await;
    let _first = fixture.job().await;
    fixture.pairing(PairingNotice::Synchronized);
    fixture.pairing(PairingNotice::Unavailable);
    let required = PairingNotice::Required {
        url: "http://127.0.0.1:12345/attempt".into(),
    };
    fixture.pairing(required.clone());
    assert_eq!(a.pairing().await, required);
    fixture.pairing(PairingNotice::Unavailable);
    assert_eq!(a.pairing().await, PairingNotice::Unavailable);
    let mut later = TestClient::connect(&fixture.socket).await;
    assert!(
        timeout(
            Duration::from_millis(50),
            read_frame::<ServerMessage>(&mut later.read)
        )
        .await
        .is_err()
    );
    drop((a, later));
    fixture.stop().await;
}
