use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tempfile::TempDir;
use tempfile::tempdir;
use tokio::io::BufReader;
use tokio::net::UnixListener;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedReadHalf;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::browser_worker::BrowserEvent;
use super::browser_worker::BrowserJob;
use super::browser_worker::BrowserResult;
use super::browser_worker::BrowserWork;
use super::browser_worker::browser_worker;
use super::channel::run_broker;
use crate::browser::IncomingQuote;
use crate::browser::PageEvent;
use crate::browser::SendError;
use crate::client::RuntimePaths;
use crate::protocol::Answer;
use crate::protocol::ChannelSettings;
use crate::protocol::ChannelStatus;
use crate::protocol::ClientMessage;
use crate::protocol::ControlRequest;
use crate::protocol::ControlResponse;
use crate::protocol::LinkState;
use crate::protocol::Message;
use crate::protocol::MessageBody;
use crate::protocol::PairingPage;
use crate::protocol::PairingStatus;
use crate::protocol::PublicationOrigin;
use crate::protocol::QuestionRef;
use crate::protocol::SaveSetting;
use crate::protocol::ServerMessage;
use crate::protocol::SettingChange;
use crate::protocol::TextKind;
use crate::protocol::monotonic_time;
use crate::protocol::read_frame;
use crate::protocol::write_frame;

const WAIT: Duration = Duration::from_secs(2);
const QUIET: Duration = Duration::from_millis(50);

#[path = "service_tests/recovery_and_media.rs"]
mod recovery_and_media;

fn enabled() -> ChannelSettings {
    ChannelSettings {
        enabled: true,
        include_subagent_messages: true,
    }
}

fn save_ok() -> SaveSetting {
    Arc::new(|_| Box::pin(async { Ok(()) }))
}

struct TestClient {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
    observing: bool,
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
        Self {
            read,
            write,
            observing: false,
        }
    }

    async fn send(&mut self, frame: ClientMessage) {
        write_frame(&mut self.write, &frame).await.unwrap();
    }

    async fn publish(&mut self, message: Message) {
        self.send(ClientMessage::Publish {
            message,
            enqueued_at: monotonic_time().unwrap(),
        })
        .await;
    }

    async fn control(&mut self, request: ControlRequest) -> ControlResponse {
        let observe = matches!(request, ControlRequest::Status);
        self.send(ClientMessage::Control(request)).await;
        let response = timeout(WAIT, self.control_reply()).await.unwrap();
        if observe && matches!(response, ControlResponse::Status(Ok(_))) {
            self.observing = true;
        }
        response
    }

    async fn control_reply(&mut self) -> ControlResponse {
        loop {
            match read_frame::<ServerMessage>(&mut self.read)
                .await
                .unwrap()
                .unwrap()
            {
                ServerMessage::Control(response) => return response,
                ServerMessage::StatusChanged(_) if self.observing => continue,
                other => panic!("expected control response, got {other:?}"),
            }
        }
    }

    async fn notice(&mut self) -> ChannelStatus {
        match timeout(WAIT, read_frame::<ServerMessage>(&mut self.read))
            .await
            .unwrap()
            .unwrap()
        {
            Some(ServerMessage::StatusChanged(status)) => status,
            other => panic!("expected status notification, got {other:?}"),
        }
    }

    async fn status(&mut self) -> ChannelStatus {
        match self.control(ControlRequest::Status).await {
            ControlResponse::Status(Ok(status)) => status,
            response => panic!("expected status, got {response:?}"),
        }
    }

    async fn set(&mut self, change: SettingChange) -> Result<ChannelStatus, String> {
        match self.control(ControlRequest::Set(change)).await {
            ControlResponse::Status(status) => status,
            response => panic!("expected status, got {response:?}"),
        }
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

    async fn quiet(&mut self) {
        assert!(
            timeout(QUIET, read_frame::<ServerMessage>(&mut self.read))
                .await
                .is_err()
        );
    }

    async fn wait_link(&mut self, expected: LinkState) -> ChannelStatus {
        timeout(WAIT, async {
            loop {
                let status = self.status().await;
                if status.link == expected {
                    return status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }
}

struct BrokerFixture {
    home: TempDir,
    socket: PathBuf,
    jobs: mpsc::UnboundedReceiver<BrowserJob>,
    browser: mpsc::UnboundedSender<BrowserEvent>,
    disconnected: mpsc::UnboundedReceiver<u64>,
    broker: tokio::task::JoinHandle<anyhow::Result<std::fs::File>>,
}

impl BrokerFixture {
    fn new(settings: ChannelSettings, persist: SaveSetting) -> Self {
        let home = tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let paths = RuntimePaths::prepare(&executable, home.path()).unwrap();
        let socket = paths.socket.clone();
        let listener = UnixListener::bind(&socket).unwrap();
        let (jobs_tx, jobs) = mpsc::unbounded_channel();
        let (browser, browser_rx) = mpsc::unbounded_channel();
        let (disconnected_tx, disconnected) = mpsc::unbounded_channel();
        let broker = tokio::spawn(async move {
            run_broker(
                listener,
                &paths,
                jobs_tx,
                browser_rx,
                settings,
                persist,
                Some(disconnected_tx),
            )
            .await
        });
        Self {
            home,
            socket,
            jobs,
            browser,
            disconnected,
            broker,
        }
    }

    async fn connect(&self) -> TestClient {
        TestClient::connect(&self.socket).await
    }

    async fn initial_status(&mut self, client: &mut TestClient, link: LinkState) -> ChannelStatus {
        client
            .send(ClientMessage::Control(ControlRequest::Status))
            .await;
        let job = self.job().await;
        assert!(matches!(job.work, BrowserWork::Probe));
        self.finish(job.id, BrowserResult::Probe(link));
        match timeout(WAIT, read_frame::<ServerMessage>(&mut client.read))
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            ServerMessage::Control(ControlResponse::Status(Ok(status))) => {
                client.observing = true;
                status
            }
            other => panic!("expected initial status, got {other:?}"),
        }
    }

    async fn job(&mut self) -> BrowserJob {
        timeout(WAIT, self.jobs.recv()).await.unwrap().unwrap()
    }

    async fn quiet(&mut self) {
        assert!(timeout(QUIET, self.jobs.recv()).await.is_err());
    }

    fn finish(&self, id: u64, result: BrowserResult) {
        self.browser
            .send(BrowserEvent::Finished { id, result })
            .unwrap_or_else(|_| panic!("broker stopped"));
    }

    fn sent(&self, id: u64, sent_id: &str) {
        self.finish(id, BrowserResult::Send(Ok(sent_id.to_owned())));
    }

    fn quote(&self, id: &str, quoted_id: &str, text: &str) {
        self.browser
            .send(BrowserEvent::Page(PageEvent::Quote(IncomingQuote {
                id: id.to_owned(),
                quoted_id: quoted_id.to_owned(),
                text: text.to_owned(),
                attachment_kind: None,
            })))
            .unwrap_or_else(|_| panic!("broker stopped"));
    }

    fn link(&self, link: LinkState) {
        self.page(PageEvent::LinkState(link));
    }

    fn page(&self, event: PageEvent) {
        self.browser
            .send(BrowserEvent::Page(event))
            .unwrap_or_else(|_| panic!("broker stopped"));
    }

    async fn stop(self) {
        let lock = timeout(WAIT, self.broker).await.unwrap().unwrap().unwrap();
        drop(lock);
    }
}

fn question(thread: &str, index: usize, title: &str, options: &[&str]) -> Message {
    Message {
        publisher_id: format!("{thread}-publisher"),
        thread_id: thread.to_owned(),
        turn_id: format!("{thread}-turn"),
        item_id: format!("{thread}-item"),
        sender: format!("{thread}-sender"),
        origin: PublicationOrigin::Lead,
        accepts_direct_input: true,
        body: MessageBody::Question {
            index,
            title: title.to_owned(),
            options: options.iter().map(|option| (*option).to_owned()).collect(),
        },
    }
}

fn text_message(item: &str, kind: TextKind, text: &str) -> Message {
    Message {
        publisher_id: "text-publisher".into(),
        thread_id: "thread".into(),
        turn_id: "turn".into(),
        item_id: item.into(),
        sender: "Agent researcher (scout) · workspace".into(),
        origin: PublicationOrigin::Subagent,
        accepts_direct_input: true,
        body: MessageBody::Text {
            kind,
            text: text.into(),
        },
    }
}

fn send_parts(job: BrowserJob) -> (u64, String, tokio::sync::watch::Receiver<bool>) {
    match job.work {
        BrowserWork::Send { text, permit } => (job.id, text, permit),
        _ => panic!("expected send job"),
    }
}

#[tokio::test]
async fn text_publications_keep_labels_bodies_and_ordinary_quote() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut client = fixture.connect().await;
    fixture.initial_status(&mut client, LinkState::Linked).await;

    for (item, kind, body, expected, sent_id) in [
        (
            "update",
            TextKind::Update,
            "  update\nnext  ",
            "💬 ANDAMENTO · Agent researcher (scout) · workspace\n\n  update\nnext  ",
            "out-update",
        ),
        (
            "final",
            TextKind::Final,
            "finished",
            "🏁 RESPOSTA FINAL · Agent researcher (scout) · workspace\n\nfinished",
            "out-final",
        ),
        (
            "unphased",
            TextKind::Unphased,
            "unknown phase",
            "MENSAGEM · Agent researcher (scout) · workspace\n\nunknown phase",
            "out-unphased",
        ),
    ] {
        let message = text_message(item, kind, body);
        client.publish(message.clone()).await;
        let (id, text, _) = send_parts(fixture.job().await);
        assert_eq!(text, expected);
        if item == "update" {
            let mut duplicate = message;
            duplicate.body = MessageBody::Text {
                kind: TextKind::Final,
                text: "duplicate".into(),
            };
            client.publish(duplicate).await;
            assert_eq!(client.status().await.link, LinkState::Linked);
        }
        fixture.sent(id, sent_id);
        if item == "update" {
            fixture.quiet().await;
        }
    }

    fixture.quote("in-text", "out-final", "  human reply  ");
    assert_eq!(
        client.answer().await,
        Answer {
            publisher_id: "text-publisher".into(),
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            item_id: "final".into(),
            question: None,
            text: "  human reply  ".into(),
            attachment: None,
            whatsapp_id: "in-text".into(),
        }
    );
    client
        .send(ClientMessage::ReplyResult {
            whatsapp_id: "in-text".into(),
            accepted: true,
        })
        .await;
    fixture.quiet().await;
    drop(client);
    fixture.stop().await;
}

#[tokio::test]
async fn fifo_sends_and_reversed_quotes_keep_their_origins() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    fixture.initial_status(&mut a, LinkState::Linked).await;
    let mut b = fixture.connect().await;
    let message_a = question("A", 0, "Proceed?", &["Yes", "No"]);
    a.publish(message_a.clone()).await;
    let (first, text, _) = send_parts(fixture.job().await);
    assert_eq!(text, "❓ PERGUNTA 1 · A-sender\n\nProceed?\n1. Yes\n2. No");
    a.publish(message_a).await;
    b.publish(question(
        "B",
        1,
        " Choose?\n raw title ",
        &["First", "Second"],
    ))
    .await;
    assert_eq!(a.status().await.link, LinkState::Linked);
    assert_eq!(b.status().await.link, LinkState::Linked);
    fixture.quiet().await;
    fixture.sent(first, "out-a");
    let (second, text, _) = send_parts(fixture.job().await);
    assert_eq!(
        text,
        "❓ PERGUNTA 2 · B-sender\n\n Choose?\n raw title \n1. First\n2. Second"
    );
    fixture.sent(second, "out-b");
    a.publish(question("A", 1, "Another?", &[])).await;
    let (third, text, _) = send_parts(fixture.job().await);
    assert_eq!(text, "❓ PERGUNTA 2 · A-sender\n\nAnother?");
    fixture.sent(third, "out-a-2");
    fixture.quote("in-b", "out-b", "2");
    fixture.quote("in-b", "out-b", "2");
    fixture.quote("in-a", "out-a", "free form");
    let answer_b = b.answer().await;
    assert_eq!(
        answer_b,
        Answer {
            publisher_id: "B-publisher".into(),
            thread_id: "B".into(),
            turn_id: "B-turn".into(),
            item_id: "B-item".into(),
            question: Some(QuestionRef {
                index: 1,
                title: " Choose?\n raw title ".into(),
            }),
            text: "Second".into(),
            attachment: None,
            whatsapp_id: "in-b".into(),
        }
    );
    let answer_a = a.answer().await;
    assert_eq!(
        answer_a,
        Answer {
            publisher_id: "A-publisher".into(),
            thread_id: "A".into(),
            turn_id: "A-turn".into(),
            item_id: "A-item".into(),
            question: Some(QuestionRef {
                index: 0,
                title: "Proceed?".into(),
            }),
            text: "free form".into(),
            attachment: None,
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
    let (refusal, text, _) = send_parts(fixture.job().await);
    assert_eq!(
        text,
        "Codex could not deliver that reply to its originating session."
    );
    fixture.sent(refusal, "notice");
    fixture.quiet().await;
    drop((a, b));
    fixture.stop().await;
}

#[tokio::test]
async fn early_quote_waits_for_its_id_and_disconnect_does_not_reassign_route() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    fixture.initial_status(&mut a, LinkState::Linked).await;
    let mut b = fixture.connect().await;
    a.publish(question("A", 0, "First", &["Yes"])).await;
    let (first, _, _) = send_parts(fixture.job().await);
    fixture.sent(first, "out-a");
    b.publish(question("B", 0, "Second", &["Blue", "Green"]))
        .await;
    let (second, _, _) = send_parts(fixture.job().await);
    fixture.quote("early", "out-b", "1");
    fixture.quote("normal", "out-a", "hello");
    assert_eq!(a.answer().await.text, "hello");
    fixture.sent(second, "out-b");
    assert_eq!(b.answer().await.text, "Blue");
    drop(a);
    assert_eq!(
        timeout(WAIT, fixture.disconnected.recv()).await.unwrap(),
        Some(0)
    );
    fixture.quote("stale", "out-a", "1");
    let (refusal, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("could not deliver"));
    fixture.sent(refusal, "notice");
    b.quiet().await;
    drop(b);
    fixture.stop().await;
}

#[tokio::test]
async fn admitted_queue_survives_origin_disconnect_but_is_not_reassigned() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    fixture.initial_status(&mut a, LinkState::Linked).await;
    let mut b = fixture.connect().await;
    b.publish(question("held", 0, "Held", &[])).await;
    let (held, _, _) = send_parts(fixture.job().await);
    a.publish(question("queued", 0, "Queued", &[])).await;
    drop(a);
    assert_eq!(
        timeout(WAIT, fixture.disconnected.recv()).await.unwrap(),
        Some(0)
    );
    fixture.sent(held, "held-id");
    let (queued, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("queued-sender"));
    fixture.sent(queued, "queued-id");
    fixture.quote("orphan-reply", "queued-id", "text");
    let (refusal, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("could not deliver"));
    fixture.sent(refusal, "refusal-id");
    b.quiet().await;
    drop(b);
    fixture.stop().await;
}

#[tokio::test]
async fn provider_failure_reports_origin_once_without_retry() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    fixture.initial_status(&mut a, LinkState::Linked).await;
    a.publish(question("failed", 0, "Failure", &[])).await;
    let (job, _, _) = send_parts(fixture.job().await);
    fixture.finish(
        job,
        BrowserResult::Send(Err(SendError::Failed(anyhow::anyhow!("provider detail")))),
    );
    assert!(
        matches!(timeout(WAIT, read_frame::<ServerMessage>(&mut a.read)).await.unwrap().unwrap(), Some(ServerMessage::SendFailed { thread_id, turn_id }) if thread_id == "failed" && turn_id == "failed-turn")
    );
    fixture.quiet().await;
    drop(a);
    fixture.stop().await;
}

#[tokio::test]
async fn master_off_invalidates_queues_replies_and_delayed_completion_for_both_peers() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    fixture.initial_status(&mut a, LinkState::Linked).await;
    let mut b = fixture.connect().await;
    a.publish(question("old", 0, "Old", &["Yes"])).await;
    let (first, _, _) = send_parts(fixture.job().await);
    fixture.sent(first, "old-id");
    b.publish(question("active", 0, "Active", &["Yes"])).await;
    let (active, _, permit) = send_parts(fixture.job().await);
    a.publish(question("queued", 0, "Queued", &["Yes"])).await;
    a.status().await;
    let off = b.set(SettingChange::Enabled(false)).await.unwrap();
    assert!(!off.settings.enabled);
    assert_eq!(a.notice().await, off);
    assert!(!*permit.borrow());
    fixture.quote("off-quote", "old-id", "1");
    a.publish(question("off", 0, "Off", &["Yes"])).await;
    a.status().await;
    let on = b.set(SettingChange::Enabled(true)).await.unwrap();
    assert!(on.settings.enabled);
    assert_eq!(a.notice().await, on);
    fixture.sent(active, "late-id");
    fixture.quote("old-quote", "old-id", "1");
    fixture.quote("late-quote", "late-id", "1");
    fixture.quiet().await;
    a.quiet().await;
    b.quiet().await;
    a.publish(question("new", 0, "New", &["Yes"])).await;
    let (fresh, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("new-sender"));
    fixture.sent(fresh, "new-id");
    fixture.quote("new-quote", "new-id", "1");
    assert_eq!(a.answer().await.thread_id, "new");
    drop((a, b));
    fixture.stop().await;
}

#[tokio::test]
async fn failed_persistence_does_not_change_live_admission() {
    let fail = Arc::new(AtomicBool::new(true));
    let writes = Arc::new(Mutex::new(Vec::new()));
    let persist: SaveSetting = {
        let fail = fail.clone();
        let writes = writes.clone();
        Arc::new(move |change| {
            let fail = fail.clone();
            let writes = writes.clone();
            Box::pin(async move {
                if fail.load(Ordering::SeqCst) {
                    anyhow::bail!("test persistence failure");
                }
                writes.lock().unwrap().push(change);
                Ok(())
            })
        })
    };
    let mut fixture = BrokerFixture::new(enabled(), persist);
    let mut a = fixture.connect().await;
    let before = fixture.initial_status(&mut a, LinkState::Linked).await;
    let mut b = fixture.connect().await;
    assert!(a.set(SettingChange::Enabled(false)).await.is_err());
    assert_eq!(b.status().await, before);
    b.publish(question("still-on", 0, "Still on", &[])).await;
    let (job, _, permit) = send_parts(fixture.job().await);
    assert!(*permit.borrow());
    fail.store(false, Ordering::SeqCst);
    assert!(
        !a.set(SettingChange::Enabled(false))
            .await
            .unwrap()
            .settings
            .enabled
    );
    assert!(!*permit.borrow());
    assert_eq!(*writes.lock().unwrap(), vec![SettingChange::Enabled(false)]);
    fixture.finish(job, BrowserResult::Send(Err(SendError::Suppressed)));
    fixture.quiet().await;
    drop((a, b));
    fixture.stop().await;
}

#[tokio::test]
async fn subagent_off_cancels_only_unsent_child_work_and_preserves_existing_routes() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    fixture.initial_status(&mut a, LinkState::Linked).await;
    let mut child = question("child-old", 0, "Old child", &["Yes"]);
    child.origin = PublicationOrigin::Subagent;
    a.publish(child).await;
    let (old, _, _) = send_parts(fixture.job().await);
    fixture.sent(old, "child-old-id");
    let mut active_child = question("child-active", 0, "Active child", &[]);
    active_child.origin = PublicationOrigin::Subagent;
    a.publish(active_child).await;
    let (active, _, permit) = send_parts(fixture.job().await);
    let mut queued_child = question("child-queued", 0, "Queued child", &[]);
    queued_child.origin = PublicationOrigin::Subagent;
    a.publish(queued_child).await;
    a.publish(question("lead", 0, "Lead", &[])).await;
    a.set(SettingChange::IncludeSubagentMessages(false))
        .await
        .unwrap();
    assert!(!*permit.borrow());
    fixture.finish(active, BrowserResult::Send(Err(SendError::Suppressed)));
    let (lead, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("lead-sender"));
    fixture.sent(lead, "lead-id");
    fixture.quote("reply-child", "child-old-id", "1");
    assert_eq!(a.answer().await.thread_id, "child-old");
    fixture.quiet().await;
    drop(a);
    fixture.stop().await;
}

#[tokio::test]
async fn restore_probe_keeps_first_message_and_unlinked_pair_is_private_and_explicit() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    let mut b = fixture.connect().await;
    a.publish(question("first", 0, "First", &[])).await;
    let probe = fixture.job().await;
    assert!(matches!(probe.work, BrowserWork::Probe));
    fixture.finish(probe.id, BrowserResult::Probe(LinkState::Linked));
    let (first, _, _) = send_parts(fixture.job().await);
    fixture.sent(first, "first-id");
    fixture.link(LinkState::Unlinked);
    let status = a.wait_link(LinkState::Unlinked).await;
    assert!(status.settings.enabled);
    b.publish(question("unlinked", 0, "No backlog", &[])).await;
    b.set(SettingChange::Enabled(true)).await.unwrap();
    fixture.quiet().await;
    a.send(ClientMessage::Control(ControlRequest::Pair {
        expected_revision: status.revision,
    }))
    .await;
    let pair = fixture.job().await;
    assert!(matches!(pair.work, BrowserWork::Pair));
    fixture.finish(
        pair.id,
        BrowserResult::Pair(Ok(PairingPage {
            url: "http://127.0.0.1:1234/private".into(),
            started: Some(pair.id),
        })),
    );
    assert!(matches!(
        timeout(WAIT, read_frame::<ServerMessage>(&mut a.read)).await.unwrap().unwrap(),
        Some(ServerMessage::Control(ControlResponse::Pair(Ok(page)))) if page.url == "http://127.0.0.1:1234/private"
    ));
    fixture.page(PageEvent::PairingStarted(pair.id));
    assert_eq!(a.notice().await.pairing, PairingStatus::Pending(pair.id));
    fixture.link(LinkState::Checking);
    let checking = a.notice().await;
    assert_eq!(checking.link, LinkState::Checking);
    assert_eq!(checking.pairing, PairingStatus::Pending(pair.id));
    a.send(ClientMessage::Control(ControlRequest::Status)).await;
    let probe = fixture.job().await;
    assert!(matches!(probe.work, BrowserWork::Probe));
    fixture.finish(probe.id, BrowserResult::Probe(LinkState::Linked));
    fixture.page(PageEvent::PairingEnded);
    fixture.link(LinkState::Linked);
    assert!(matches!(
        timeout(WAIT, read_frame::<ServerMessage>(&mut a.read)).await.unwrap().unwrap(),
        Some(ServerMessage::Control(ControlResponse::Status(Ok(status)))) if status == checking
    ));
    let ended = a.notice().await;
    assert_eq!(ended.pairing, PairingStatus::Idle);
    assert_eq!(ended.link, LinkState::Checking);
    let status = a.notice().await;
    assert_eq!(status.link, LinkState::Linked);
    assert_eq!(status.pairing, PairingStatus::Idle);
    b.quiet().await;
    assert!(status.settings.enabled);
    fixture.quote("stale", "first-id", "text");
    fixture.quiet().await;
    b.publish(question("fresh", 0, "Fresh", &[])).await;
    let (fresh, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("fresh-sender"));
    fixture.sent(fresh, "fresh-id");
    drop((a, b));
    fixture.stop().await;
}

#[tokio::test]
async fn two_controllers_pair_without_any_publisher_and_only_requester_gets_url()
-> anyhow::Result<()> {
    let mut fixture = BrokerFixture::new(ChannelSettings::default(), save_ok());
    let executable = std::env::current_exe()?;
    let mut a = crate::Controller::connect(&executable, fixture.home.path()).await?;
    let mut b = crate::Controller::connect(&executable, fixture.home.path()).await?;
    let (status, ()) = tokio::join!(a.status(), async {
        let probe = fixture.job().await;
        assert!(matches!(probe.work, BrowserWork::Probe));
        fixture.finish(probe.id, BrowserResult::Probe(LinkState::Unlinked));
    });
    let initial = status?;
    assert_eq!(b.status().await?, initial);
    let mut observers = [a.subscribe(), b.subscribe()];
    let (page, id) = tokio::join!(a.pair(initial.revision), async {
        let job = fixture.job().await;
        assert!(matches!(job.work, BrowserWork::Pair));
        fixture.page(PageEvent::PairingStarted(job.id));
        fixture.finish(
            job.id,
            BrowserResult::Pair(Ok(PairingPage {
                url: "http://127.0.0.1:1234/private".into(),
                started: Some(job.id),
            })),
        );
        job.id
    });
    let page = page?;
    assert_eq!(page.url, "http://127.0.0.1:1234/private");
    assert_eq!(page.started, Some(id));
    let mut expected = initial;
    expected.revision += 1;
    expected.pairing = PairingStatus::Pending(id);
    expect_updates(&mut observers, expected).await;
    fixture.link(LinkState::Linked);
    fixture.page(PageEvent::PairingEnded);
    expected.revision += 1;
    expected.link = LinkState::Linked;
    expected.pairing = PairingStatus::Confirmed(id);
    expect_updates(&mut observers, expected).await;

    for link in [LinkState::Checking, LinkState::Linked] {
        fixture.link(link);
        expected.revision += 1;
        expected.link = link;
        expect_updates(&mut observers, expected).await;
    }

    expected.revision += 1;
    expected.settings.enabled = true;
    assert_eq!(b.set(SettingChange::Enabled(true)).await?, expected);
    expect_updates(&mut observers, expected).await;
    expected.revision += 1;
    expected.settings.include_subagent_messages = true;
    assert_eq!(
        a.set(SettingChange::IncludeSubagentMessages(true)).await?,
        expected
    );
    expect_updates(&mut observers, expected).await;

    let (logout, ()) = tokio::join!(b.logout(expected.revision), async {
        let job = fixture.job().await;
        assert!(matches!(job.work, BrowserWork::Logout));
        fixture.finish(job.id, BrowserResult::Logout(Ok(())));
    });
    expected.revision += 1;
    expected.link = LinkState::Unlinked;
    expected.pairing = PairingStatus::Idle;
    assert_eq!(logout?, expected);
    expect_updates(&mut observers, expected).await;
    fixture.quiet().await;
    drop((a, b));
    fixture.stop().await;
    Ok(())
}

async fn expect_updates(
    observers: &mut [tokio::sync::watch::Receiver<Option<ChannelStatus>>],
    expected: ChannelStatus,
) {
    for observer in observers {
        timeout(WAIT, observer.changed()).await.unwrap().unwrap();
        assert_eq!(*observer.borrow_and_update(), Some(expected));
    }
}

#[tokio::test]
async fn disabled_publications_do_not_start_browser_or_reappear_after_enable() {
    let mut fixture = BrokerFixture::new(ChannelSettings::default(), save_ok());
    let mut client = fixture.connect().await;
    client.publish(question("off", 0, "Off", &[])).await;
    assert!(
        !client
            .set(SettingChange::Enabled(false))
            .await
            .unwrap()
            .settings
            .enabled
    );
    fixture.quiet().await;
    client.set(SettingChange::Enabled(true)).await.unwrap();
    client.publish(question("on", 0, "On", &[])).await;
    let probe = fixture.job().await;
    assert!(matches!(probe.work, BrowserWork::Probe));
    fixture.finish(probe.id, BrowserResult::Probe(LinkState::Linked));
    let (job, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("on-sender"));
    assert!(!text.contains("off-sender"));
    fixture.sent(job, "on-id");
    fixture.quiet().await;
    drop(client);
    fixture.stop().await;
}

#[tokio::test]
async fn disconnected_queued_logout_is_not_executed() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut publisher = fixture.connect().await;
    let status = fixture
        .initial_status(&mut publisher, LinkState::Linked)
        .await;
    let mut controller = fixture.connect().await;
    publisher.publish(question("held", 0, "Held", &[])).await;
    let (held, _, _) = send_parts(fixture.job().await);
    controller
        .send(ClientMessage::Control(ControlRequest::Logout {
            expected_revision: status.revision,
        }))
        .await;
    drop(controller);
    assert_eq!(
        timeout(WAIT, fixture.disconnected.recv()).await.unwrap(),
        Some(1)
    );
    fixture.sent(held, "held-id");
    fixture.quiet().await;
    assert_eq!(publisher.status().await.link, LinkState::Linked);
    drop(publisher);
    fixture.stop().await;
}

#[tokio::test]
async fn logout_requires_current_revision_and_ambiguous_operation_is_never_replayed() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    let status = fixture.initial_status(&mut a, LinkState::Linked).await;
    assert!(matches!(
        a.control(ControlRequest::Logout {
            expected_revision: status.revision + 1
        })
        .await,
        ControlResponse::Status(Err(_))
    ));
    fixture.quiet().await;
    a.send(ClientMessage::Control(ControlRequest::Logout {
        expected_revision: status.revision,
    }))
    .await;
    let job = fixture.job().await;
    assert!(matches!(job.work, BrowserWork::Logout));
    fixture.finish(
        job.id,
        BrowserResult::Logout(Err(anyhow::anyhow!("ambiguous"))),
    );
    assert_eq!(a.notice().await.link, LinkState::Unavailable);
    assert!(matches!(
        timeout(WAIT, read_frame::<ServerMessage>(&mut a.read))
            .await
            .unwrap()
            .unwrap(),
        Some(ServerMessage::Control(ControlResponse::Status(Err(_))))
    ));
    a.send(ClientMessage::Control(ControlRequest::Status)).await;
    let probe = fixture.job().await;
    assert!(matches!(probe.work, BrowserWork::Probe));
    fixture.finish(probe.id, BrowserResult::Probe(LinkState::Unavailable));
    assert!(matches!(
        timeout(WAIT, read_frame::<ServerMessage>(&mut a.read)).await.unwrap().unwrap(),
        Some(ServerMessage::Control(ControlResponse::Status(Ok(status)))) if status.link == LinkState::Unavailable
    ));
    a.send(ClientMessage::Control(ControlRequest::Status)).await;
    let probe = fixture.job().await;
    assert!(matches!(probe.work, BrowserWork::Probe));
    fixture.finish(probe.id, BrowserResult::Probe(LinkState::Linked));
    assert_eq!(a.notice().await.link, LinkState::Linked);
    assert!(matches!(
        timeout(WAIT, read_frame::<ServerMessage>(&mut a.read)).await.unwrap().unwrap(),
        Some(ServerMessage::Control(ControlResponse::Status(Ok(status)))) if status.link == LinkState::Linked
    ));
    fixture.quiet().await;
    drop(a);
    fixture.stop().await;
}

#[tokio::test]
async fn confirmed_logout_changes_link_once_and_does_not_disable_setting() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut a = fixture.connect().await;
    let status = fixture.initial_status(&mut a, LinkState::Linked).await;
    a.send(ClientMessage::Control(ControlRequest::Logout {
        expected_revision: status.revision,
    }))
    .await;
    let job = fixture.job().await;
    assert!(matches!(job.work, BrowserWork::Logout));
    fixture.finish(job.id, BrowserResult::Logout(Ok(())));
    let notice = a.notice().await;
    let Some(ServerMessage::Control(ControlResponse::Status(Ok(after)))) =
        timeout(WAIT, read_frame::<ServerMessage>(&mut a.read))
            .await
            .unwrap()
            .unwrap()
    else {
        panic!("missing logout result")
    };
    assert_eq!(after, notice);
    assert_eq!(after.link, LinkState::Unlinked);
    assert!(after.settings.enabled);
    assert!(after.revision > status.revision);
    fixture.quiet().await;
    drop(a);
    fixture.stop().await;
}

#[tokio::test]
async fn uncertain_logout_status_rechecks_the_live_worker_without_replaying_logout() {
    let home = tempdir().unwrap();
    let chromium = home.path().join("fake-chromium");
    std::fs::write(
        &chromium,
        r#"#!/usr/bin/env python3
import json
import os

def record(action):
    with open(os.path.join(os.path.dirname(__file__), 'actions'), 'a') as actions:
        print(action, file=actions)

record('launch')
pending = b''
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
        elif method == 'Runtime.evaluate':
            expression = request['params']['expression']
            if 'return window.__cooldexWhatsApp.logout();' in expression:
                record('logout')
                value = {'invoked': True}
            elif '.poll()' in expression:
                record('poll')
                value = {'state': 'linked', 'synced': True, 'unpaired': False, 'messages': []}
            else:
                value = True
            result = {'result': {'value': value}}
        else:
            result = {}
        os.write(4, json.dumps({'id': request['id'], 'result': result}).encode() + b'\0')
        if method == 'Browser.close':
            raise SystemExit(0)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&chromium, std::fs::Permissions::from_mode(0o700)).unwrap();
    let paths = RuntimePaths::prepare(&std::env::current_exe().unwrap(), home.path()).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    let socket = paths.socket.clone();
    let (jobs, job_rx) = mpsc::unbounded_channel();
    let (events, event_rx) = mpsc::unbounded_channel();
    let (shutdown, shutdown_rx) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        chromium,
        home.path().join("profile"),
        "15551234567".into(),
        job_rx,
        events,
        shutdown_rx,
    ));
    let broker = tokio::spawn(async move {
        run_broker(listener, &paths, jobs, event_rx, enabled(), save_ok(), None).await
    });
    let mut client = TestClient::connect(&socket).await;
    let initial = client.status().await;
    assert_eq!(initial.link, LinkState::Linked);
    client
        .send(ClientMessage::Control(ControlRequest::Logout {
            expected_revision: initial.revision,
        }))
        .await;
    assert!(matches!(
        timeout(Duration::from_secs(14), client.control_reply())
            .await
            .unwrap(),
        ControlResponse::Status(Err(_))
    ));
    let actions_path = home.path().join("actions");
    let before = std::fs::read_to_string(&actions_path).unwrap();
    let after = client.status().await;
    assert_eq!(after.link, LinkState::Linked);
    let actions = std::fs::read_to_string(actions_path).unwrap();
    assert!(
        actions.lines().filter(|line| *line == "poll").count()
            > before.lines().filter(|line| *line == "poll").count()
    );
    assert_eq!(actions.lines().filter(|line| *line == "launch").count(), 1);
    assert_eq!(actions.lines().filter(|line| *line == "logout").count(), 1);
    drop(client);
    drop(timeout(WAIT, broker).await.unwrap().unwrap().unwrap());
    let _ = shutdown.send(());
    timeout(WAIT, worker).await.unwrap().unwrap();
}

#[tokio::test]
async fn publisher_burst_blocked_behind_connect_does_not_cross_off_on() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut control = fixture.connect().await;
    fixture
        .initial_status(&mut control, LinkState::Linked)
        .await;
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, fixture.home.path()).unwrap();
    let lock = paths.try_lock().unwrap().unwrap();
    let client = crate::Client::new(
        executable,
        fixture.home.path().to_path_buf(),
        Arc::new(|_| Box::pin(async { Ok(()) })),
        Arc::new(|_, _| panic!("unexpected failure")),
    );
    client
        .publish(question("before", 0, "Before", &[]))
        .unwrap();
    control.set(SettingChange::Enabled(false)).await.unwrap();
    control.set(SettingChange::Enabled(true)).await.unwrap();
    client.publish(question("after", 0, "After", &[])).unwrap();
    drop(lock);
    let (fresh, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("after-sender"));
    assert!(!text.contains("before-sender"));
    fixture.sent(fresh, "after-id");
    fixture.quiet().await;
    drop((client, control));
    fixture.stop().await;
}

#[tokio::test]
async fn publisher_blocked_behind_connect_does_not_cross_a_new_link() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut control = fixture.connect().await;
    fixture
        .initial_status(&mut control, LinkState::Linked)
        .await;
    let executable = std::env::current_exe().unwrap();
    let paths = RuntimePaths::prepare(&executable, fixture.home.path()).unwrap();
    let lock = paths.try_lock().unwrap().unwrap();
    let client = crate::Client::new(
        executable,
        fixture.home.path().to_path_buf(),
        Arc::new(|_| Box::pin(async { Ok(()) })),
        Arc::new(|_, _| panic!("unexpected failure")),
    );
    client
        .publish(question("before", 0, "Before", &[]))
        .unwrap();
    fixture.link(LinkState::Unlinked);
    control.wait_link(LinkState::Unlinked).await;
    fixture.link(LinkState::Linked);
    control.wait_link(LinkState::Linked).await;
    client.publish(question("after", 0, "After", &[])).unwrap();
    drop(lock);
    let (fresh, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("after-sender"));
    assert!(!text.contains("before-sender"));
    fixture.sent(fresh, "after-id");
    fixture.quiet().await;
    drop((client, control));
    fixture.stop().await;
}

#[tokio::test]
async fn failed_browser_launch_stays_unavailable_without_relaunch() {
    let home = tempdir().unwrap();
    let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        home.path().join("missing-chromium"),
        home.path().join("profile"),
        "15551234567".into(),
        jobs_rx,
        events_tx,
        shutdown_rx,
    ));
    jobs_tx
        .send(BrowserJob {
            id: 1,
            work: BrowserWork::Probe,
        })
        .unwrap_or_else(|_| panic!("browser worker stopped"));
    assert!(matches!(
        worker_result(&mut events_rx, 1).await,
        BrowserResult::Probe(LinkState::BrowserMissing)
    ));
    jobs_tx
        .send(BrowserJob {
            id: 2,
            work: BrowserWork::Pair,
        })
        .unwrap_or_else(|_| panic!("browser worker stopped"));
    assert!(matches!(
        timeout(WAIT, events_rx.recv()).await.unwrap(),
        Some(BrowserEvent::Finished {
            id: 2,
            result: BrowserResult::Pair(Err(_))
        })
    ));
    shutdown_tx.send(()).unwrap();
    timeout(WAIT, worker).await.unwrap().unwrap();
}

#[tokio::test]
async fn interrupted_send_requires_explicit_browser_recovery_without_replay() {
    let home = tempdir().unwrap();
    let chromium = home.path().join("fake-chromium");
    std::fs::write(
        &chromium,
        r#"#!/usr/bin/env python3
import json
import os

pending = b''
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
        elif method == 'Runtime.evaluate':
            expression = request['params']['expression']
            if '.poll()' in expression:
                value = {'state': 'linked', 'synced': True, 'unpaired': False, 'messages': []}
            elif '.prepare()' in expression:
                value = {'ready': True}
            elif '.send(' in expression:
                path = os.path.join(os.path.dirname(__file__), 'actions')
                restored = os.path.exists(path)
                with open(path, 'a') as actions:
                    print('fresh' if 'fresh' in expression else 'first', file=actions)
                if not restored:
                    os.close(4)
                    os._exit(0)
                value = {'id': 'after-recovery'}
            else:
                value = True
            result = {'result': {'value': value}}
        else:
            result = {}
        os.write(4, json.dumps({'id': request['id'], 'result': result}).encode() + b'\0')
        if method == 'Browser.close':
            raise SystemExit(0)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&chromium, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        chromium,
        home.path().join("profile"),
        "15551234567".into(),
        jobs_rx,
        events_tx,
        shutdown_rx,
    ));
    jobs_tx
        .send(BrowserJob {
            id: 1,
            work: BrowserWork::Probe,
        })
        .unwrap_or_else(|_| panic!("worker stopped"));
    assert!(matches!(
        worker_result(&mut events_rx, 1).await,
        BrowserResult::Probe(LinkState::Linked)
    ));
    let (_permit_tx, permit) = tokio::sync::watch::channel(true);
    jobs_tx
        .send(BrowserJob {
            id: 2,
            work: BrowserWork::Send {
                text: "first".into(),
                permit,
            },
        })
        .unwrap_or_else(|_| panic!("worker stopped"));
    assert!(matches!(
        worker_result(&mut events_rx, 2).await,
        BrowserResult::Send(Err(SendError::Failed(_) | SendError::Interrupted(_)))
    ));
    let (_permit_tx, permit) = tokio::sync::watch::channel(true);
    jobs_tx
        .send(BrowserJob {
            id: 3,
            work: BrowserWork::Send {
                text: "later".into(),
                permit,
            },
        })
        .unwrap_or_else(|_| panic!("worker stopped"));
    assert!(matches!(
        worker_result(&mut events_rx, 3).await,
        BrowserResult::Send(Err(SendError::Failed(_)))
    ));
    jobs_tx
        .send(BrowserJob {
            id: 4,
            work: BrowserWork::Probe,
        })
        .unwrap_or_else(|_| panic!("worker stopped"));
    assert!(matches!(
        worker_result(&mut events_rx, 4).await,
        BrowserResult::Probe(LinkState::BrowserMissing)
    ));
    jobs_tx
        .send(BrowserJob {
            id: 5,
            work: BrowserWork::Restart {
                expected: LinkState::BrowserMissing,
            },
        })
        .unwrap_or_else(|_| panic!("worker stopped"));
    assert!(matches!(
        worker_result(&mut events_rx, 5).await,
        BrowserResult::Restart(Ok(LinkState::Linked))
    ));
    let (_permit_tx, permit) = tokio::sync::watch::channel(true);
    jobs_tx
        .send(BrowserJob {
            id: 6,
            work: BrowserWork::Send {
                text: "fresh".into(),
                permit,
            },
        })
        .unwrap_or_else(|_| panic!("worker stopped"));
    assert!(matches!(
        worker_result(&mut events_rx, 6).await,
        BrowserResult::Send(Ok(id)) if id == "after-recovery"
    ));
    assert_eq!(
        std::fs::read_to_string(home.path().join("actions")).unwrap(),
        "first\nfresh\n"
    );
    shutdown_tx.send(()).unwrap();
    timeout(WAIT, worker).await.unwrap().unwrap();
}

async fn worker_result(
    events: &mut mpsc::UnboundedReceiver<BrowserEvent>,
    expected: u64,
) -> BrowserResult {
    timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("worker event stream ended") {
                BrowserEvent::Finished { id, result } => {
                    assert_eq!(id, expected);
                    return result;
                }
                BrowserEvent::Page(_) => {}
                BrowserEvent::Exited => panic!("worker exited"),
            }
        }
    })
    .await
    .unwrap()
}
