use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::fs::File;
use std::time::Duration;

use anyhow::Context;
use futures::FutureExt;
use tokio::io::BufReader;
use tokio::net::UnixListener;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tracing::warn;

use crate::browser::IncomingQuote;
use crate::browser::PageEvent;
use crate::browser::SendError;
use crate::client::RuntimePaths;
use crate::client::verify_peer;
use crate::protocol::ChannelSettings;
use crate::protocol::ChannelStatus;
use crate::protocol::ClientMessage;
use crate::protocol::ControlRequest;
use crate::protocol::ControlResponse;
use crate::protocol::LinkState;
use crate::protocol::Message;
use crate::protocol::MessageBody;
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

use super::browser_diagnostic;
use super::browser_worker::BrowserEvent;
use super::browser_worker::BrowserJob;
use super::browser_worker::BrowserResult;
use super::browser_worker::BrowserWork;

mod replies;

use replies::PendingReply;

const FIRST_CLIENT_TIMEOUT: Duration = Duration::from_secs(15);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);
const REFUSAL_NOTICE: &str = "Codex could not deliver that reply to its originating session.";

enum ConnectionEvent {
    Frame(u64, ClientMessage),
    Disconnected(u64),
}

type Connections = HashMap<u64, mpsc::UnboundedSender<ServerMessage>>;

fn accept_client(
    stream: UnixStream,
    next_connection: &mut u64,
    connections: &mut Connections,
    events: &mpsc::UnboundedSender<ConnectionEvent>,
) {
    if verify_peer(&stream).is_err() {
        warn!("rejected WhatsApp socket connection from a different user");
        return;
    }
    let id = *next_connection;
    *next_connection += 1;
    let (responses, mut receiver) = mpsc::unbounded_channel();
    connections.insert(id, responses);
    let events = events.clone();
    tokio::spawn(async move {
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let reading = async {
            while let Ok(Some(frame)) = read_frame::<ClientMessage>(&mut read).await {
                if events.send(ConnectionEvent::Frame(id, frame)).is_err() {
                    break;
                }
            }
        };
        let writing = async {
            if write_frame(&mut write, &ServerMessage::Ready)
                .await
                .is_err()
            {
                return;
            }
            while let Some(frame) = receiver.recv().await {
                if write_frame(&mut write, &frame).await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            _ = reading => {}
            _ = writing => {}
        }
        let _ = events.send(ConnectionEvent::Disconnected(id));
    });
}

#[derive(Eq, Hash, PartialEq)]
struct OriginKey {
    thread: String,
    turn: String,
    item: String,
    question: Option<usize>,
}

impl OriginKey {
    fn of(message: &Message) -> Self {
        let question = match &message.body {
            MessageBody::Text { .. } => None,
            MessageBody::Question { index, .. } => Some(*index),
        };
        Self {
            thread: message.thread_id.clone(),
            turn: message.turn_id.clone(),
            item: message.item_id.clone(),
            question,
        }
    }
}

struct Route {
    connection: u64,
    publisher_id: String,
    retired: bool,
    thread_id: String,
    turn_id: String,
    item_id: String,
    origin: PublicationOrigin,
    accepts_direct_input: bool,
    question: Option<(QuestionRef, Vec<String>)>,
}

enum SendKind {
    Publication(Route),
    Refusal,
}

struct PendingSend {
    text: String,
    kind: SendKind,
}

impl PendingSend {
    fn publication(connection: u64, message: Message) -> Self {
        let (text, question) = match message.body {
            MessageBody::Text { kind, text } => {
                let label = match kind {
                    TextKind::Update => "💬 ANDAMENTO",
                    TextKind::Final => "🏁 RESPOSTA FINAL",
                    TextKind::Unphased => "MENSAGEM",
                };
                (format!("{label} · {}\n\n{text}", message.sender), None)
            }
            MessageBody::Question {
                index,
                title,
                options,
            } => {
                let mut text = format!(
                    "❓ PERGUNTA {} · {}\n\n{title}",
                    index.saturating_add(1),
                    message.sender
                );
                for (index, option) in options.iter().enumerate() {
                    text.push_str(&format!("\n{}. {option}", index + 1));
                }
                (text, Some((QuestionRef { index, title }, options)))
            }
        };
        Self {
            text,
            kind: SendKind::Publication(Route {
                connection,
                publisher_id: message.publisher_id,
                retired: false,
                thread_id: message.thread_id,
                turn_id: message.turn_id,
                item_id: message.item_id,
                origin: message.origin,
                accepts_direct_input: message.accepts_direct_input,
                question,
            }),
        }
    }

    fn refusal() -> Self {
        Self {
            text: REFUSAL_NOTICE.to_owned(),
            kind: SendKind::Refusal,
        }
    }

    fn is_subagent(&self) -> bool {
        matches!(&self.kind, SendKind::Publication(route) if route.origin == PublicationOrigin::Subagent)
    }
}

enum PendingControl {
    Probe,
    Restart {
        connection: u64,
        expected_revision: u64,
    },
    Pair {
        connection: u64,
        expected_revision: u64,
    },
    Logout {
        connection: u64,
        expected_revision: u64,
    },
}

enum ActiveWork {
    Probe {
        id: u64,
    },
    Restart {
        id: u64,
        connection: u64,
    },
    Download {
        id: u64,
        generation: u64,
        quote: IncomingQuote,
    },
    Pair {
        id: u64,
        connection: u64,
    },
    Logout {
        id: u64,
        connection: u64,
    },
    Send {
        id: u64,
        kind: SendKind,
        generation: u64,
        permit: watch::Sender<bool>,
    },
}

impl ActiveWork {
    fn id(&self) -> u64 {
        match self {
            Self::Probe { id }
            | Self::Restart { id, .. }
            | Self::Download { id, .. }
            | Self::Pair { id, .. }
            | Self::Logout { id, .. }
            | Self::Send { id, .. } => *id,
        }
    }
}

struct Broker {
    connections: Connections,
    status: ChannelStatus,
    persist: SaveSetting,
    master_since: u64,
    subagent_since: u64,
    link_since: u64,
    generation: u64,
    restore_pending: bool,
    probe_requested: bool,
    status_waiters: Vec<u64>,
    observers: HashSet<u64>,
    controls: VecDeque<PendingControl>,
    seen_origins: HashSet<OriginKey>,
    seen_incoming: HashSet<String>,
    routes: HashMap<String, Option<Route>>,
    pending_replies: HashMap<String, PendingReply>,
    downloads: VecDeque<IncomingQuote>,
    queue: VecDeque<PendingSend>,
    active: Option<ActiveWork>,
    early_quotes: Vec<IncomingQuote>,
    next_job: u64,
}

impl Broker {
    fn new(settings: ChannelSettings, persist: SaveSetting) -> Self {
        Self {
            connections: Connections::new(),
            status: ChannelStatus {
                settings,
                link: LinkState::Checking,
                pairing: PairingStatus::Idle,
                revision: 0,
            },
            persist,
            master_since: 0,
            subagent_since: 0,
            link_since: 0,
            generation: 0,
            restore_pending: true,
            probe_requested: false,
            status_waiters: Vec::new(),
            observers: HashSet::new(),
            controls: VecDeque::new(),
            seen_origins: HashSet::new(),
            seen_incoming: HashSet::new(),
            routes: HashMap::new(),
            pending_replies: HashMap::new(),
            downloads: VecDeque::new(),
            queue: VecDeque::new(),
            active: None,
            early_quotes: Vec::new(),
            next_job: 0,
        }
    }

    fn respond(&self, connection: u64, response: ControlResponse) {
        if let Some(client) = self.connections.get(&connection) {
            let _ = client.send(ServerMessage::Control(response));
        }
    }

    fn observe_status(&mut self, connection: u64) {
        self.respond(connection, ControlResponse::Status(Ok(self.status)));
        self.observers.insert(connection);
    }

    fn revision(&mut self) -> anyhow::Result<()> {
        self.status.revision = self
            .status
            .revision
            .checked_add(1)
            .context("WhatsApp status revision exhausted")?;
        for connection in &self.observers {
            if let Some(client) = self.connections.get(connection) {
                let _ = client.send(ServerMessage::StatusChanged(self.status));
            }
        }
        Ok(())
    }

    fn pairing_changed(&mut self, pairing: PairingStatus) -> anyhow::Result<()> {
        if self.status.pairing != pairing {
            self.status.pairing = pairing;
            self.revision()?;
        }
        Ok(())
    }

    fn cut_forwarding(&mut self) -> anyhow::Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .context("WhatsApp forwarding interval exhausted")?;
        if let Some(ActiveWork::Send { permit, .. }) = &self.active {
            let _ = permit.send(false);
        }
        self.queue.clear();
        self.routes.clear();
        self.pending_replies.clear();
        self.downloads.clear();
        self.early_quotes.clear();
        Ok(())
    }

    fn link_changed(&mut self, link: LinkState) -> anyhow::Result<()> {
        if self.status.link == link {
            return Ok(());
        }
        let first_restore = self.status.link == LinkState::Checking
            && link == LinkState::Linked
            && self.restore_pending;
        if !first_restore {
            self.cut_forwarding()?;
            self.link_since = monotonic_time()?;
        }
        self.status.link = link;
        self.status.pairing = match (link, self.status.pairing) {
            (LinkState::Linked, PairingStatus::Pending(id)) => PairingStatus::Confirmed(id),
            // Checking suspends forwarding, but does not undo a confirmed scan.
            (LinkState::Checking | LinkState::Linked, confirmed @ PairingStatus::Confirmed(_)) => {
                confirmed
            }
            (LinkState::Checking | LinkState::Unlinked, pending @ PairingStatus::Pending(_)) => {
                pending
            }
            _ => PairingStatus::Idle,
        };
        self.revision()?;
        if link != LinkState::Checking {
            self.restore_pending = false;
        }
        Ok(())
    }

    fn request_probe(&mut self) {
        if !self.probe_requested {
            self.probe_requested = true;
            self.controls.push_back(PendingControl::Probe);
        }
    }

    async fn set(&mut self, connection: u64, change: SettingChange) -> anyhow::Result<()> {
        let unchanged = match change {
            SettingChange::Enabled(value) => self.status.settings.enabled == value,
            SettingChange::IncludeSubagentMessages(value) => {
                self.status.settings.include_subagent_messages == value
            }
        };
        if !unchanged {
            if let Err(error) = (self.persist)(change).await {
                self.respond(
                    connection,
                    ControlResponse::Status(Err(format!(
                        "Could not save WhatsApp setting: {error}"
                    ))),
                );
                return Ok(());
            }
            let now = monotonic_time()?;
            match change {
                SettingChange::Enabled(value) => {
                    self.cut_forwarding()?;
                    self.master_since = now;
                    self.status.settings.enabled = value;
                }
                SettingChange::IncludeSubagentMessages(value) => {
                    self.subagent_since = now;
                    self.status.settings.include_subagent_messages = value;
                    if !value {
                        self.queue.retain(|pending| !pending.is_subagent());
                        if let Some(ActiveWork::Send {
                            kind: SendKind::Publication(route),
                            permit,
                            ..
                        }) = &self.active
                            && route.origin == PublicationOrigin::Subagent
                        {
                            let _ = permit.send(false);
                        }
                    }
                }
            }
            self.revision()?;
        }
        self.respond(connection, ControlResponse::Status(Ok(self.status)));
        Ok(())
    }

    fn publish(&mut self, connection: u64, message: Message, enqueued_at: u64) {
        if !self.connections.contains_key(&connection)
            || !self.seen_origins.insert(OriginKey::of(&message))
        {
            return;
        }
        if !self.status.settings.enabled
            || enqueued_at <= self.master_since
            || enqueued_at <= self.link_since
        {
            return;
        }
        if message.origin == PublicationOrigin::Subagent
            && (!self.status.settings.include_subagent_messages
                || enqueued_at <= self.subagent_since)
        {
            return;
        }
        match self.status.link {
            LinkState::Linked => self
                .queue
                .push_back(PendingSend::publication(connection, message)),
            LinkState::Checking if self.restore_pending => {
                self.queue
                    .push_back(PendingSend::publication(connection, message));
                self.request_probe();
            }
            LinkState::Checking
            | LinkState::Unlinked
            | LinkState::Unavailable
            | LinkState::BrowserMissing
            | LinkState::PageUnresponsive
            | LinkState::ProfileInUse => {}
        }
    }

    fn retire(&mut self, connection: u64, publisher_id: &str) {
        let owns =
            |route: &Route| route.connection == connection && route.publisher_id == publisher_id;
        // A normal stop retires replies, not sends already admitted for forwarding.
        for pending in &mut self.queue {
            if let SendKind::Publication(route) = &mut pending.kind
                && owns(route)
            {
                route.retired = true;
            }
        }
        if let Some(ActiveWork::Send {
            kind: SendKind::Publication(route),
            ..
        }) = &mut self.active
            && owns(route)
        {
            route.retired = true;
        }
        for route in self.routes.values_mut() {
            if route.as_ref().is_some_and(owns) {
                *route = None;
            }
        }
    }

    fn dispatch(&mut self, jobs: &mpsc::UnboundedSender<BrowserJob>) -> anyhow::Result<()> {
        if self.active.is_some() {
            return Ok(());
        }
        while let Some(control) = self.controls.pop_front() {
            let id = self.next_job;
            self.next_job += 1;
            let (work, active) = match control {
                PendingControl::Probe => (BrowserWork::Probe, ActiveWork::Probe { id }),
                PendingControl::Restart {
                    connection,
                    expected_revision,
                } => {
                    if !self.connections.contains_key(&connection) {
                        continue;
                    }
                    let expected = self.status.link;
                    if expected_revision != self.status.revision
                        || !expected.can_restart_browser()
                        || self.status.pairing != PairingStatus::Idle
                    {
                        self.respond(
                            connection,
                            ControlResponse::Status(Err(
                                "WhatsApp recovery is no longer available".into(),
                            )),
                        );
                        continue;
                    }
                    // Recovery is not startup. Drop old reply routes and do not replay pending sends.
                    self.restore_pending = false;
                    self.link_changed(LinkState::Checking)?;
                    (
                        BrowserWork::Restart { expected },
                        ActiveWork::Restart { id, connection },
                    )
                }
                PendingControl::Pair {
                    connection,
                    expected_revision,
                } => {
                    if !self.connections.contains_key(&connection) {
                        continue;
                    }
                    if expected_revision != self.status.revision
                        || self.status.link != LinkState::Unlinked
                    {
                        self.respond(
                            connection,
                            ControlResponse::Pair(Err(
                                "WhatsApp status changed or pairing is not available".into(),
                            )),
                        );
                        continue;
                    }
                    (BrowserWork::Pair, ActiveWork::Pair { id, connection })
                }
                PendingControl::Logout {
                    connection,
                    expected_revision,
                } => {
                    if !self.connections.contains_key(&connection) {
                        continue;
                    }
                    if expected_revision != self.status.revision
                        || self.status.link != LinkState::Linked
                    {
                        self.respond(
                            connection,
                            ControlResponse::Status(Err(
                                "WhatsApp status changed or the device is not linked".into(),
                            )),
                        );
                        continue;
                    }
                    (BrowserWork::Logout, ActiveWork::Logout { id, connection })
                }
            };
            jobs.send(BrowserJob { id, work })
                .map_err(|_| anyhow::anyhow!("WhatsApp browser worker stopped"))?;
            self.active = Some(active);
            return Ok(());
        }
        if let Some(quote) = self.next_download() {
            let id = self.next_job;
            self.next_job += 1;
            jobs.send(BrowserJob {
                id,
                work: BrowserWork::Download {
                    quote: quote.clone(),
                },
            })
            .map_err(|_| anyhow::anyhow!("WhatsApp browser worker stopped"))?;
            self.active = Some(ActiveWork::Download {
                id,
                generation: self.generation,
                quote,
            });
            return Ok(());
        }
        if self.status.settings.enabled
            && self.status.link == LinkState::Linked
            && let Some(pending) = self.queue.pop_front()
        {
            let id = self.next_job;
            self.next_job += 1;
            let (permit, receiver) = watch::channel(true);
            jobs.send(BrowserJob {
                id,
                work: BrowserWork::Send {
                    text: pending.text,
                    permit: receiver,
                },
            })
            .map_err(|_| anyhow::anyhow!("WhatsApp browser worker stopped"))?;
            self.active = Some(ActiveWork::Send {
                id,
                kind: pending.kind,
                generation: self.generation,
                permit,
            });
        }
        Ok(())
    }

    fn finish(&mut self, id: u64, result: BrowserResult) -> anyhow::Result<()> {
        let Some(active) = self.active.take() else {
            return Ok(());
        };
        if active.id() != id {
            anyhow::bail!("WhatsApp browser returned an unexpected result");
        }
        match (active, result) {
            (ActiveWork::Probe { .. }, BrowserResult::Probe(link)) => {
                self.probe_requested = false;
                // A probe can overtake a queued listener expiry. Only the ordered page events can confirm an attempt.
                let awaiting_page = link == LinkState::Linked
                    && matches!(self.status.pairing, PairingStatus::Pending(_));
                if !awaiting_page
                    && (link != LinkState::Checking || self.status.link == LinkState::Checking)
                {
                    self.link_changed(link)?;
                }
                if !awaiting_page && self.status.link == LinkState::Checking {
                    self.cut_forwarding()?;
                    self.restore_pending = false;
                }
                for connection in std::mem::take(&mut self.status_waiters) {
                    self.observe_status(connection);
                }
            }
            (ActiveWork::Restart { connection, .. }, BrowserResult::Restart(result)) => {
                match result {
                    Ok(link) => {
                        self.link_changed(link)?;
                        self.observe_status(connection);
                    }
                    Err(_) => {
                        self.respond(
                            connection,
                            ControlResponse::Status(Err(
                                "WhatsApp browser recovery was refused".into()
                            )),
                        );
                        self.request_probe();
                    }
                }
            }
            (
                ActiveWork::Download {
                    generation, quote, ..
                },
                BrowserResult::Download(result),
            ) => {
                if generation == self.generation {
                    self.finish_download(quote, result);
                }
            }
            (ActiveWork::Pair { connection, .. }, BrowserResult::Pair(result)) => {
                self.respond(
                    connection,
                    ControlResponse::Pair(
                        result.map_err(|_| "WhatsApp pairing could not be started".into()),
                    ),
                );
            }
            (ActiveWork::Logout { connection, .. }, BrowserResult::Logout(result)) => {
                match result {
                    Ok(()) => {
                        self.link_changed(LinkState::Unlinked)?;
                        self.respond(connection, ControlResponse::Status(Ok(self.status)));
                    }
                    Err(_) => {
                        self.link_changed(LinkState::Unavailable)?;
                        self.respond(
                            connection,
                            ControlResponse::Status(Err(
                                "WhatsApp unlink could not be confirmed".into()
                            )),
                        );
                    }
                }
            }
            (
                ActiveWork::Send {
                    kind, generation, ..
                },
                BrowserResult::Send(result),
            ) => {
                let live = generation == self.generation
                    && self.status.settings.enabled
                    && self.status.link == LinkState::Linked;
                if live {
                    match (kind, result) {
                        (SendKind::Publication(route), Ok(id)) => {
                            use std::collections::hash_map::Entry;
                            match self.routes.entry(id) {
                                Entry::Vacant(entry) => {
                                    entry.insert(
                                        (!route.retired
                                            && self.connections.contains_key(&route.connection))
                                        .then_some(route),
                                    );
                                }
                                Entry::Occupied(mut entry) => {
                                    entry.insert(None);
                                    warn!(
                                        "WhatsApp returned a duplicate sent-message ID; reply routing was disabled"
                                    );
                                }
                            }
                        }
                        (
                            SendKind::Publication(route),
                            Err(SendError::Failed(error) | SendError::Interrupted(error)),
                        ) => {
                            warn!(reason = %browser_diagnostic(&error), "WhatsApp publication failed and was not retried");
                            if !route.retired
                                && let Some(client) = self.connections.get(&route.connection)
                            {
                                let _ = client.send(ServerMessage::SendFailed {
                                    thread_id: route.thread_id,
                                    turn_id: route.turn_id,
                                });
                            }
                        }
                        (
                            SendKind::Refusal,
                            Err(SendError::Failed(error) | SendError::Interrupted(error)),
                        ) => {
                            warn!(reason = %browser_diagnostic(&error), "WhatsApp reply refusal could not be sent");
                        }
                        (_, Err(SendError::Suppressed)) | (SendKind::Refusal, Ok(_)) => {}
                    }
                    for quote in std::mem::take(&mut self.early_quotes) {
                        self.route_quote(quote);
                    }
                } else {
                    self.early_quotes.clear();
                }
            }
            _ => anyhow::bail!("WhatsApp browser returned the wrong result type"),
        }
        Ok(())
    }
}

pub(super) async fn run_broker(
    listener: UnixListener,
    paths: &RuntimePaths,
    jobs: mpsc::UnboundedSender<BrowserJob>,
    mut browser_events: mpsc::UnboundedReceiver<BrowserEvent>,
    settings: ChannelSettings,
    persist: SaveSetting,
    #[cfg(test)] disconnected: Option<mpsc::UnboundedSender<u64>>,
) -> anyhow::Result<File> {
    let (events, mut connection_events) = mpsc::unbounded_channel();
    let mut broker = Broker::new(settings, persist);
    let mut next_connection = 0;
    let mut had_client = false;
    let first_client = tokio::time::sleep(FIRST_CLIENT_TIMEOUT);
    tokio::pin!(first_client);

    loop {
        if had_client && broker.connections.is_empty() {
            if let Some(lock) = paths.try_lock()? {
                while let Some(result) = listener.accept().now_or_never() {
                    let (stream, _) = result.context("cannot accept WhatsApp connection")?;
                    accept_client(
                        stream,
                        &mut next_connection,
                        &mut broker.connections,
                        &events,
                    );
                }
                if broker.connections.is_empty() {
                    return Ok(lock);
                }
            }
        }
        broker.dispatch(&jobs)?;
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted.context("cannot accept WhatsApp connection")?;
                accept_client(stream, &mut next_connection, &mut broker.connections, &events);
                had_client |= !broker.connections.is_empty();
            }
            Some(event) = connection_events.recv() => match event {
                ConnectionEvent::Frame(connection, ClientMessage::Publish { message, enqueued_at }) => {
                    broker.publish(connection, message, enqueued_at);
                }
                ConnectionEvent::Frame(connection, ClientMessage::Retire { publisher_id }) => {
                    broker.retire(connection, &publisher_id);
                }
                ConnectionEvent::Frame(connection, ClientMessage::ReplyResult { whatsapp_id, accepted }) => {
                    if broker.pending_replies.get(&whatsapp_id).is_some_and(|reply| reply.connection == connection) {
                        broker.pending_replies.remove(&whatsapp_id);
                        if !accepted && broker.status.settings.enabled && broker.status.link == LinkState::Linked {
                            broker.queue.push_back(PendingSend::refusal());
                        }
                    }
                }
                ConnectionEvent::Frame(connection, ClientMessage::Control(request)) if broker.connections.contains_key(&connection) => match request {
                    ControlRequest::Diagnose => {
                        broker.status_waiters.push(connection);
                        broker.request_probe();
                    }
                    ControlRequest::Status if broker.status.link == LinkState::Checking || broker.status.link.is_unavailable() => {
                        broker.status_waiters.push(connection);
                        broker.request_probe();
                    }
                    ControlRequest::Status => broker.observe_status(connection),
                    ControlRequest::RestartBrowser { expected_revision } => broker.controls.push_back(PendingControl::Restart { connection, expected_revision }),
                    ControlRequest::Set(change) => broker.set(connection, change).await?,
                    ControlRequest::Pair { expected_revision } => broker.controls.push_back(PendingControl::Pair { connection, expected_revision }),
                    ControlRequest::Logout { expected_revision } => broker.controls.push_back(PendingControl::Logout { connection, expected_revision }),
                },
                ConnectionEvent::Frame(_, ClientMessage::Control(_)) => {}
                ConnectionEvent::Disconnected(connection) => {
                    broker.connections.remove(&connection);
                    broker.observers.remove(&connection);
                    broker.status_waiters.retain(|owner| *owner != connection);
                    broker.pending_replies.retain(|_, reply| reply.connection != connection);
                    for route in broker.routes.values_mut() {
                        if route.as_ref().is_some_and(|route| route.connection == connection) { *route = None; }
                    }
                    #[cfg(test)]
                    if let Some(disconnected) = &disconnected { let _ = disconnected.send(connection); }
                }
            },
            browser = browser_events.recv() => match browser {
                Some(BrowserEvent::Finished { id, result }) => broker.finish(id, result)?,
                Some(BrowserEvent::Page(PageEvent::Quote(quote))) => broker.quote(quote),
                Some(BrowserEvent::Page(PageEvent::LinkState(link))) => broker.link_changed(link)?,
                Some(BrowserEvent::Page(PageEvent::PairingStarted(id))) => broker.pairing_changed(PairingStatus::Pending(id))?,
                Some(BrowserEvent::Page(PageEvent::PairingEnded)) => {
                    if matches!(broker.status.pairing, PairingStatus::Pending(_)) {
                        broker.pairing_changed(PairingStatus::Idle)?;
                    }
                }
                Some(BrowserEvent::Exited) | None => anyhow::bail!("WhatsApp browser worker stopped"),
            },
            _ = &mut first_client, if !had_client => { had_client = true; }
            _ = tokio::time::sleep(LOCK_POLL_INTERVAL), if had_client && broker.connections.is_empty() => {}
        }
    }
}
