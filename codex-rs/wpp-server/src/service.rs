use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use futures::FutureExt;
use tokio::io::BufReader;
use tokio::net::UnixListener;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tracing::warn;

use crate::browser::Browser;
use crate::browser::IncomingQuote;
use crate::client::RuntimePaths;
use crate::client::verify_peer;
use crate::protocol::Answer;
use crate::protocol::ClientMessage;
use crate::protocol::Message;
use crate::protocol::MessageBody;
use crate::protocol::QuestionRef;
use crate::protocol::ServerMessage;
use crate::protocol::read_frame;
use crate::protocol::write_frame;

const FIRST_CLIENT_TIMEOUT: Duration = Duration::from_secs(15);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);
const REFUSAL_NOTICE: &str = "Codex could not deliver that reply to its originating session.";

fn browser_diagnostic(error: &anyhow::Error) -> String {
    error
        .to_string()
        .chars()
        .filter(|character| !character.is_control())
        .take(160)
        .collect()
}

fn browser_stderr(context: &str, error: &anyhow::Error) {
    let _ = writeln!(
        std::io::stderr(),
        "WhatsApp {context}: {}",
        browser_diagnostic(error)
    );
}

pub async fn serve(
    executable: &Path,
    codex_home: &Path,
    chromium_path: &Path,
    target_number: &str,
) -> anyhow::Result<()> {
    let paths = RuntimePaths::prepare(executable, codex_home)?;
    let listener =
        UnixListener::bind(&paths.socket).context("cannot bind WhatsApp service socket")?;
    let socket = OwnedSocket::new(paths.socket.clone())?;
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600))
        .context("cannot make WhatsApp service socket private")?;

    let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
    let (browser_tx, browser_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let mut worker = JoinSet::new();
    worker.spawn(browser_worker(
        chromium_path.to_path_buf(),
        paths.profile.clone(),
        target_number.to_owned(),
        jobs_rx,
        browser_tx,
        shutdown_rx,
    ));

    let result = run_broker(
        listener,
        &paths,
        jobs_tx,
        browser_rx,
        #[cfg(test)]
        None,
    )
    .await;
    let _ = shutdown_tx.send(());
    if let Some(Err(_)) = worker.join_next().await {
        warn!("WhatsApp browser worker stopped unexpectedly");
    }
    // The lock returned on normal shutdown prevents a successor from launching
    // until the old browser has released its profile and this socket is gone.
    drop(socket);
    drop(result?);
    Ok(())
}

struct OwnedSocket {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl OwnedSocket {
    fn new(path: PathBuf) -> anyhow::Result<Self> {
        let metadata = std::fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        if let Ok(metadata) = std::fs::symlink_metadata(&self.path)
            && metadata.dev() == self.device
            && metadata.ino() == self.inode
            && let Err(error) = std::fs::remove_file(&self.path)
        {
            warn!(path = %self.path.display(), error = %error, "could not remove owned WhatsApp socket");
        }
    }
}

struct BrowserJob {
    id: u64,
    text: String,
}

enum BrowserEvent {
    Sent {
        id: u64,
        result: anyhow::Result<String>,
    },
    Quote(IncomingQuote),
    Exited,
}

async fn fail_unavailable_jobs(
    first: Option<(u64, anyhow::Error)>,
    jobs: &mut mpsc::UnboundedReceiver<BrowserJob>,
    events: &mpsc::UnboundedSender<BrowserEvent>,
    shutdown: &mut oneshot::Receiver<()>,
) {
    if let Some((id, error)) = first {
        let _ = events.send(BrowserEvent::Sent {
            id,
            result: Err(error),
        });
    }
    loop {
        tokio::select! {
            _ = &mut *shutdown => return,
            job = jobs.recv() => match job {
                Some(job) => {
                    let _ = events.send(BrowserEvent::Sent {
                        id: job.id,
                        result: Err(anyhow::anyhow!("WhatsApp browser is unavailable")),
                    });
                }
                None => return,
            },
        }
    }
}

async fn browser_worker(
    chromium_path: PathBuf,
    profile: PathBuf,
    target: String,
    mut jobs: mpsc::UnboundedReceiver<BrowserJob>,
    events: mpsc::UnboundedSender<BrowserEvent>,
    mut shutdown: oneshot::Receiver<()>,
) {
    let first = tokio::select! {
        _ = &mut shutdown => return,
        job = jobs.recv() => match job {
            Some(job) => job,
            None => return,
        },
    };
    let launched = tokio::select! {
        _ = &mut shutdown => return,
        result = Browser::launch(&chromium_path, &profile, &target) => result,
    };
    let (mut browser, mut incoming) = match launched {
        Ok(browser) => browser,
        Err(error) => {
            browser_stderr("browser start failed", &error);
            warn!(reason = %browser_diagnostic(&error), "WhatsApp browser could not start");
            fail_unavailable_jobs(Some((first.id, error)), &mut jobs, &events, &mut shutdown).await;
            return;
        }
    };

    let mut first = Some(first);
    let mut browser_lost = false;
    let mut interrupted_job = None;
    'worker: loop {
        let job = match first.take() {
            Some(job) => job,
            None => tokio::select! {
                _ = &mut shutdown => break,
                quote = incoming.recv() => match quote {
                    Some(quote) => { let _ = events.send(BrowserEvent::Quote(quote)); continue; }
                    None => { browser_lost = true; break; }
                },
                job = jobs.recv() => match job {
                    Some(job) => job,
                    None => break,
                },
            },
        };
        let sending = browser.send_text(&job.text);
        tokio::pin!(sending);
        loop {
            tokio::select! {
                _ = &mut shutdown => break 'worker,
                quote = incoming.recv() => match quote {
                    Some(quote) => { let _ = events.send(BrowserEvent::Quote(quote)); }
                    None => {
                        browser_lost = true;
                        interrupted_job = Some(job.id);
                        break 'worker;
                    }
                },
                result = &mut sending => {
                    if let Err(error) = &result {
                        browser_stderr("send failed", error);
                    }
                    let _ = events.send(BrowserEvent::Sent { id: job.id, result });
                    break;
                }
            }
        }
    }
    if let Err(error) = browser.close().await {
        warn!(reason = %browser_diagnostic(&error), "WhatsApp browser did not close cleanly");
    }
    if browser_lost {
        let error = anyhow::anyhow!("WhatsApp browser connection closed");
        browser_stderr("browser connection ended", &error);
        fail_unavailable_jobs(
            interrupted_job.map(|id| (id, error)),
            &mut jobs,
            &events,
            &mut shutdown,
        )
        .await;
        return;
    }
    let _ = events.send(BrowserEvent::Exited);
}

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
            MessageBody::Text(_) => None,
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
    connection: Option<u64>,
    message: Message,
}

enum SendKind {
    Publication { connection: u64, message: Message },
    Refusal,
}

struct PendingSend {
    text: String,
    kind: SendKind,
}

impl PendingSend {
    fn publication(connection: u64, message: Message) -> Self {
        let mut text = format!("Codex | {}\n\n", message.sender);
        match &message.body {
            MessageBody::Text(body) => text.push_str(body),
            MessageBody::Question {
                index,
                title,
                options,
            } => {
                text.push_str(&format!("Question {}: {title}", index.saturating_add(1)));
                for (index, option) in options.iter().enumerate() {
                    text.push_str(&format!("\n{}. {option}", index + 1));
                }
            }
        }
        Self {
            text,
            kind: SendKind::Publication {
                connection,
                message,
            },
        }
    }

    fn refusal() -> Self {
        Self {
            text: REFUSAL_NOTICE.to_owned(),
            kind: SendKind::Refusal,
        }
    }
}

fn answer_for(route: &Route, quote: IncomingQuote) -> Answer {
    let (question, text) = match &route.message.body {
        MessageBody::Text(_) => (None, quote.text),
        MessageBody::Question {
            index,
            title,
            options,
        } => {
            let text = quote
                .text
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|number| number.checked_sub(1))
                .and_then(|index| options.get(index))
                .cloned()
                .unwrap_or(quote.text);
            (
                Some(QuestionRef {
                    index: *index,
                    title: title.clone(),
                }),
                text,
            )
        }
    };
    Answer {
        thread_id: route.message.thread_id.clone(),
        turn_id: route.message.turn_id.clone(),
        item_id: route.message.item_id.clone(),
        question,
        text,
        whatsapp_id: quote.id,
    }
}

fn route_quote(
    quote: IncomingQuote,
    routes: &HashMap<String, Route>,
    connections: &Connections,
    pending_replies: &mut HashMap<String, u64>,
    queue: &mut VecDeque<PendingSend>,
) -> bool {
    let Some(route) = routes.get(&quote.quoted_id) else {
        return false;
    };
    if let Some(connection) = route.connection
        && let Some(client) = connections.get(&connection)
    {
        let id = quote.id.clone();
        if client
            .send(ServerMessage::Answer(answer_for(route, quote)))
            .is_ok()
        {
            pending_replies.insert(id, connection);
        } else {
            queue.push_back(PendingSend::refusal());
        }
    } else {
        queue.push_back(PendingSend::refusal());
    }
    true
}

async fn run_broker(
    listener: UnixListener,
    paths: &RuntimePaths,
    jobs: mpsc::UnboundedSender<BrowserJob>,
    mut browser_events: mpsc::UnboundedReceiver<BrowserEvent>,
    #[cfg(test)] disconnected: Option<mpsc::UnboundedSender<u64>>,
) -> anyhow::Result<File> {
    let (events, mut connection_events) = mpsc::unbounded_channel();
    let mut connections = Connections::new();
    let mut next_connection = 0;
    let mut had_client = false;
    let first_client = tokio::time::sleep(FIRST_CLIENT_TIMEOUT);
    tokio::pin!(first_client);
    let mut seen_origins = HashSet::new();
    let mut seen_incoming = HashSet::new();
    let mut routes: HashMap<String, Route> = HashMap::new();
    let mut pending_replies: HashMap<String, u64> = HashMap::new();
    let mut queue: VecDeque<PendingSend> = VecDeque::new();
    let mut active: Option<(u64, PendingSend)> = None;
    let mut early_quotes = Vec::new();
    let mut next_job = 0;

    loop {
        if had_client && connections.is_empty() {
            if let Some(lock) = paths.try_lock()? {
                while let Some(result) = listener.accept().now_or_never() {
                    let (stream, _) = result.context("cannot accept WhatsApp connection")?;
                    accept_client(stream, &mut next_connection, &mut connections, &events);
                }
                if connections.is_empty() {
                    return Ok(lock);
                }
            }
        }
        if active.is_none() {
            while let Some(pending) = queue.pop_front() {
                if let SendKind::Publication { connection, .. } = &pending.kind
                    && !connections.contains_key(connection)
                {
                    continue;
                }
                let id = next_job;
                next_job += 1;
                jobs.send(BrowserJob {
                    id,
                    text: pending.text.clone(),
                })
                .map_err(|_| anyhow::anyhow!("WhatsApp browser worker stopped"))?;
                active = Some((id, pending));
                break;
            }
        }

        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted.context("cannot accept WhatsApp connection")?;
                accept_client(stream, &mut next_connection, &mut connections, &events);
                had_client |= !connections.is_empty();
            }
            Some(event) = connection_events.recv() => match event {
                ConnectionEvent::Frame(connection, ClientMessage::Publish(message)) => {
                    if connections.contains_key(&connection) && seen_origins.insert(OriginKey::of(&message)) {
                        queue.push_back(PendingSend::publication(connection, message));
                    }
                }
                ConnectionEvent::Frame(connection, ClientMessage::ReplyResult { whatsapp_id, accepted }) => {
                    if pending_replies.get(&whatsapp_id) == Some(&connection) {
                        pending_replies.remove(&whatsapp_id);
                        if !accepted {
                            queue.push_back(PendingSend::refusal());
                        }
                    }
                }
                ConnectionEvent::Disconnected(connection) => {
                    connections.remove(&connection);
                    pending_replies.retain(|_, owner| *owner != connection);
                    for route in routes.values_mut() {
                        if route.connection == Some(connection) {
                            route.connection = None;
                        }
                    }
                    #[cfg(test)]
                    if let Some(disconnected) = &disconnected {
                        let _ = disconnected.send(connection);
                    }
                }
            },
            browser = browser_events.recv() => match browser {
                Some(BrowserEvent::Sent { id, result }) => {
                    let Some((expected, pending)) = active.take() else { continue };
                    if expected != id {
                        anyhow::bail!("WhatsApp browser returned an unexpected send result");
                    }
                    match (pending.kind, result) {
                        (SendKind::Publication { connection, message }, Ok(id)) => {
                            use std::collections::hash_map::Entry;
                            match routes.entry(id) {
                                Entry::Vacant(entry) => { entry.insert(Route { connection: connections.contains_key(&connection).then_some(connection), message }); }
                                Entry::Occupied(mut entry) => {
                                    entry.get_mut().connection = None;
                                    warn!("WhatsApp returned a duplicate sent-message ID; reply routing was disabled");
                                }
                            }
                        }
                        (SendKind::Publication { connection, message }, Err(error)) => {
                            warn!(reason = %browser_diagnostic(&error), "WhatsApp publication failed and was not retried");
                            if let Some(client) = connections.get(&connection) {
                                let _ = client.send(ServerMessage::SendFailed {
                                    thread_id: message.thread_id,
                                    turn_id: message.turn_id,
                                });
                            }
                        }
                        (SendKind::Refusal, Err(error)) => warn!(reason = %browser_diagnostic(&error), "WhatsApp reply refusal could not be sent"),
                        (SendKind::Refusal, Ok(_)) => {}
                    }
                    for quote in early_quotes.drain(..) {
                        route_quote(quote, &routes, &connections, &mut pending_replies, &mut queue);
                    }
                }
                Some(BrowserEvent::Quote(quote)) => {
                    if !seen_incoming.insert(quote.id.clone()) {
                        continue;
                    }
                    if routes.contains_key(&quote.quoted_id) {
                        route_quote(quote, &routes, &connections, &mut pending_replies, &mut queue);
                    } else if matches!(&active, Some((_, PendingSend { kind: SendKind::Publication { .. }, .. }))) {
                        early_quotes.push(quote);
                    }
                }
                Some(BrowserEvent::Exited) | None => anyhow::bail!("WhatsApp browser worker stopped"),
            },
            _ = &mut first_client, if !had_client => {
                had_client = true;
            }
            _ = tokio::time::sleep(LOCK_POLL_INTERVAL), if had_client && connections.is_empty() => {}
        }
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
