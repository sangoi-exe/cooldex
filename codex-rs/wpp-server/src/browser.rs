//! A dedicated Chromium process and a narrowly scoped WhatsApp Web text adapter.

use std::collections::HashMap;
use std::io;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;
use anyhow::bail;
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::net::unix::pipe;
use tokio::process::Child;
use tokio::process::Command;
use tokio::sync::broadcast;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::PairingNotice;

mod pairing;
use pairing::PairingEvent;
use pairing::PairingLink;
use pairing::QrRequest;
use pairing::QrResponse;

const WHATSAPP_URL: &str = "https://web.whatsapp.com/";
const WHATSAPP_ORIGIN: &str = "https://web.whatsapp.com";
const ADAPTER: &str = include_str!("browser/adapter.js");
const QR_SCRIPT: &str = include_str!("browser/qr.js");
const MAX_QR_PNG_BYTES: usize = 1024 * 1024;
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Deserialize)]
pub(crate) struct IncomingQuote {
    pub(crate) id: String,
    pub(crate) quoted_id: String,
    pub(crate) text: String,
}

#[derive(Debug)]
pub(crate) enum PageEvent {
    Quote(IncomingQuote),
    Pairing(PairingNotice),
}

#[derive(Clone, Debug)]
enum BrowserState {
    Starting,
    Ready(String),
    Failed(String),
}

#[derive(Debug)]
pub(crate) enum SendError {
    Failed(anyhow::Error),
    // Dropping the CDP future does not cancel provider work; the worker must close the browser.
    Interrupted(anyhow::Error),
}

impl From<anyhow::Error> for SendError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

pub(crate) struct Browser {
    process: BrowserProcess,
    cdp: Arc<Cdp>,
    state: watch::Receiver<BrowserState>,
    controller: JoinHandle<()>,
    controller_stop: Option<oneshot::Sender<()>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
    origin: String,
}

impl Browser {
    pub(crate) async fn launch(
        executable: &Path,
        profile_dir: &Path,
        target_number: &str,
    ) -> anyhow::Result<(Self, mpsc::UnboundedReceiver<PageEvent>)> {
        if target_number.is_empty() || !target_number.bytes().all(|byte| byte.is_ascii_digit()) {
            bail!("WhatsApp target must contain international ASCII digits only");
        }
        if !executable.is_absolute() || !profile_dir.is_absolute() {
            bail!("Chromium executable and dedicated profile paths must be absolute");
        }

        let ChromiumTransport {
            process,
            cdp,
            reader,
            writer,
        } = spawn_chromium(executable, profile_dir)?;
        let (state_tx, state) = watch::channel(BrowserState::Starting);
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let (controller_stop, stop_rx) = oneshot::channel();
        let controller = tokio::spawn(control_page(
            Arc::clone(&cdp),
            WHATSAPP_URL.to_owned(),
            WHATSAPP_ORIGIN.to_owned(),
            target_number.to_owned(),
            state_tx,
            incoming_tx,
            stop_rx,
        ));
        Ok((
            Self {
                process,
                cdp,
                state,
                controller,
                controller_stop: Some(controller_stop),
                reader,
                writer,
                origin: WHATSAPP_ORIGIN.to_owned(),
            },
            incoming,
        ))
    }

    pub(crate) async fn send_text(&mut self, text: &str) -> Result<String, SendError> {
        let session = loop {
            let state = self.state.borrow_and_update().clone();
            match state {
                BrowserState::Starting => self
                    .state
                    .changed()
                    .await
                    .context("Chromium controller stopped")?,
                BrowserState::Ready(session) => break session,
                BrowserState::Failed(error) => return Err(anyhow::anyhow!(error).into()),
            }
        };
        let expression = send_expression(&self.origin, text)?;
        let value = evaluate_send(&self.cdp, &session, expression, &mut self.state).await?;
        parse_send_reply(value).map_err(SendError::Failed)
    }

    pub(crate) async fn close(mut self) -> anyhow::Result<()> {
        if let Some(stop) = self.controller_stop.take() {
            let _ = stop.send(());
        }
        if timeout(CLOSE_TIMEOUT, &mut self.controller).await.is_err() {
            self.controller.abort();
        }
        // Browser.close is best effort: Chrome may close the pipe before replying.
        let _ = timeout(
            CLOSE_TIMEOUT,
            self.cdp.command("Browser.close", json!({}), None),
        )
        .await;
        let result = self.process.terminate().await;
        self.reader.abort();
        self.writer.abort();
        result
    }
}

struct ChromiumTransport {
    process: BrowserProcess,
    cdp: Arc<Cdp>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

fn spawn_chromium(executable: &Path, profile_dir: &Path) -> anyhow::Result<ChromiumTransport> {
    let (chrome_read, parent_write) = make_pipe()?;
    let (parent_read, chrome_write) = make_pipe()?;
    // The source descriptors cannot collide with Chromium's fixed pipe descriptors.
    let chrome_read = duplicate_above_stdio(&chrome_read)?;
    let chrome_write = duplicate_above_stdio(&chrome_write)?;
    let read_fd = chrome_read.as_raw_fd();
    let write_fd = chrome_write.as_raw_fd();
    let mut profile_arg = std::ffi::OsString::from("--user-data-dir=");
    profile_arg.push(profile_dir);

    let mut command = Command::new(executable);
    command
        .arg(profile_arg)
        .arg("--remote-debugging-pipe")
        .arg("--headless=new")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("about:blank")
        .env_remove("DISPLAY")
        .env_remove("XAUTHORITY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    // SAFETY: only async-signal-safe dup2 calls run between fork and exec. Both
    // source fds are kept alive until spawn returns, are >= 5, and are CLOEXEC.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(read_fd, 3) == -1 || libc::dup2(write_fd, 4) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().context("starting dedicated Chromium")?;
    let process = BrowserProcess::new(child)?;
    drop(chrome_read);
    drop(chrome_write);

    let writer = pipe::Sender::from_owned_fd(parent_write)?;
    let reader = pipe::Receiver::from_owned_fd(parent_read)?;
    let (cdp, reader, writer) = Cdp::new(writer, reader);
    Ok(ChromiumTransport {
        process,
        cdp,
        reader,
        writer,
    })
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(stop) = self.controller_stop.take() {
            let _ = stop.send(());
        }
        self.controller.abort();
        self.reader.abort();
        self.writer.abort();
    }
}

struct BrowserProcess {
    child: Child,
    group: Option<i32>,
}

impl BrowserProcess {
    fn new(child: Child) -> anyhow::Result<Self> {
        let pid = child.id().context("Chromium did not have a process ID")?;
        let group = i32::try_from(pid).context("invalid Chromium process ID")?;
        Ok(Self {
            child,
            group: Some(group),
        })
    }

    fn kill_group(&self) -> io::Result<()> {
        if let Some(group) = self.group {
            // SAFETY: this group was created for this unreaped child, not the caller's group.
            if unsafe { libc::kill(-group, libc::SIGKILL) } == -1 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    async fn terminate(&mut self) -> anyhow::Result<()> {
        match timeout(CLOSE_TIMEOUT, self.child.wait()).await {
            Ok(Ok(_)) => {
                self.group = None;
                return Ok(());
            }
            Ok(Err(error)) => return Err(error).context("reaping Chromium"),
            Err(_) => {}
        }
        let kill_result = self.kill_group();
        match timeout(CLOSE_TIMEOUT, self.child.wait()).await {
            Ok(Ok(_)) => self.group = None,
            Ok(Err(error)) => return Err(error).context("reaping Chromium after termination"),
            Err(_) => bail!("timed out reaping Chromium after termination"),
        }
        kill_result.context("terminating the Chromium process group")
    }
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        let _ = self.kill_group();
        let _ = self.child.start_kill();
    }
}

fn make_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut descriptors = [-1; 2];
    // SAFETY: descriptors points to two writable integers; on success both fds are owned here.
    if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 returned two new, distinct, owned descriptors.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}

fn duplicate_above_stdio(fd: &OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: fd is live, and fcntl returns a new owned fd on success.
    let duplicate = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 5) };
    if duplicate == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: duplicate is the newly allocated descriptor returned by fcntl.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

type Reply = Result<Value, String>;
#[derive(Default)]
struct PendingState {
    requests: HashMap<u64, oneshot::Sender<Reply>>,
    closed: Option<String>,
}
type Pending = Arc<StdMutex<PendingState>>;

struct Cdp {
    writer: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    next_id: AtomicU64,
    detached: broadcast::Sender<String>,
}

struct PendingRequest {
    id: u64,
    pending: Pending,
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.requests.remove(&self.id);
        }
    }
}

impl Cdp {
    fn new(
        writer: impl AsyncWrite + Send + Unpin + 'static,
        reader: impl AsyncRead + Send + Unpin + 'static,
    ) -> (Arc<Self>, JoinHandle<()>, JoinHandle<()>) {
        let pending = Arc::new(StdMutex::new(PendingState::default()));
        let (detached, _) = broadcast::channel(16);
        let reader = tokio::spawn(read_cdp(reader, Arc::clone(&pending), detached.clone()));
        let (write_tx, write_rx) = mpsc::unbounded_channel();
        let writer = tokio::spawn(write_cdp(writer, write_rx, Arc::clone(&pending)));
        let cdp = Self {
            writer: write_tx,
            pending,
            next_id: AtomicU64::new(1),
            detached,
        };
        (Arc::new(cdp), reader, writer)
    }

    async fn command(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| anyhow::anyhow!("Chromium response map unavailable"))?;
            if let Some(reason) = &pending.closed {
                bail!("{reason}");
            }
            pending.requests.insert(id, sender);
        }
        let _request = PendingRequest {
            id,
            pending: Arc::clone(&self.pending),
        };
        let mut frame = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            frame["sessionId"] = json!(session);
        }
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(0);
        self.writer
            .send(bytes)
            .map_err(|_| anyhow::anyhow!("Chromium CDP writer stopped"))?;
        receiver
            .await
            .context("Chromium CDP connection closed")?
            .map_err(anyhow::Error::msg)
    }

    fn is_closed(&self) -> bool {
        self.pending
            .lock()
            .map_or(true, |pending| pending.closed.is_some())
    }
}

async fn write_cdp(
    mut writer: impl AsyncWrite + Unpin,
    mut frames: mpsc::UnboundedReceiver<Vec<u8>>,
    pending: Pending,
) {
    while let Some(frame) = frames.recv().await {
        if writer.write_all(&frame).await.is_err() {
            close_pending(&pending, "writing Chromium CDP connection failed");
            return;
        }
    }
}

fn close_pending(pending: &Pending, reason: &str) {
    if let Ok(mut pending) = pending.lock() {
        if pending.closed.is_none() {
            pending.closed = Some(reason.to_owned());
        }
        for (_, sender) in pending.requests.drain() {
            let _ = sender.send(Err(reason.to_owned()));
        }
    }
}

async fn read_cdp(
    reader: impl AsyncRead + Unpin,
    pending: Pending,
    detached: broadcast::Sender<String>,
) {
    let mut reader = BufReader::new(reader);
    let reason = loop {
        let mut frame = Vec::new();
        match reader.read_until(0, &mut frame).await {
            Ok(0) => break "Chromium CDP connection closed",
            Ok(_) if frame.last() != Some(&0) => break "truncated Chromium CDP frame",
            Ok(_) => {}
            Err(_) => break "reading Chromium CDP connection failed",
        }
        frame.pop();
        let Ok(message) = serde_json::from_slice::<Value>(&frame) else {
            break "malformed Chromium CDP frame";
        };
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            if message.get("method").and_then(Value::as_str) == Some("Target.detachedFromTarget")
                && let Some(session) = message.pointer("/params/sessionId").and_then(Value::as_str)
            {
                let _ = detached.send(session.to_owned());
            }
            // Other events are not exported or logged.
            continue;
        };
        let response = if let Some(error) = message.get("error") {
            let code = error.get("code").and_then(Value::as_i64);
            Err(format!("Chromium CDP rejected a command (code {code:?})"))
        } else if let Some(result) = message.get("result") {
            Ok(result.clone())
        } else {
            Err("Chromium CDP response has no result".to_owned())
        };
        if let Ok(mut pending) = pending.lock()
            && let Some(sender) = pending.requests.remove(&id)
        {
            let _ = sender.send(response);
        }
    };
    close_pending(&pending, reason);
}

#[derive(Deserialize)]
struct ProviderError {
    stage: String,
    name: String,
    code: Option<i64>,
}

impl ProviderError {
    fn describe(&self) -> String {
        let name = &self.name;
        let safe_name = if !name.is_empty()
            && name.len() <= 64
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            name.as_str()
        } else {
            "Error"
        };
        let stage = match self.stage.as_str() {
            "load" | "initialize" | "quote" | "send" => self.stage.as_str(),
            _ => "operation",
        };
        match self.code {
            Some(code) => format!("WhatsApp {stage} failed: {safe_name} (code {code})"),
            None => format!("WhatsApp {stage} failed: {safe_name}"),
        }
    }
}

#[derive(Deserialize)]
struct PollReply {
    state: String,
    error: Option<ProviderError>,
    #[serde(default)]
    synced: bool,
    #[serde(default)]
    unpaired: bool,
    #[serde(default)]
    messages: Vec<IncomingQuote>,
}

#[derive(Deserialize)]
struct SendReply {
    id: Option<String>,
    error: Option<ProviderError>,
}

fn parse_send_reply(value: Value) -> anyhow::Result<String> {
    let reply: SendReply = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("invalid WhatsApp send result"))?;
    if let Some(error) = reply.error {
        bail!("{}", error.describe());
    }
    match reply.id {
        Some(id) if !id.is_empty() => Ok(id),
        _ => bail!("WhatsApp did not return the sent message ID"),
    }
}

async fn control_page(
    cdp: Arc<Cdp>,
    url: String,
    origin: String,
    number: String,
    state: watch::Sender<BrowserState>,
    incoming: mpsc::UnboundedSender<PageEvent>,
    mut stop: oneshot::Receiver<()>,
) {
    let mut pairing = PairingState::Waiting;
    let result = tokio::select! {
        result = run_page(&cdp, &url, &origin, &number, &state, &incoming, &mut pairing) => result,
        _ = &mut stop => Ok(()),
    };
    finish_pairing(&mut pairing, PairingNotice::Unavailable, &incoming).await;
    if let Err(error) = result {
        let _ = state.send(BrowserState::Failed(error.to_string()));
    }
}

enum PairingState {
    Waiting,
    Active(PairingLink),
    Finished,
}

async fn finish_pairing(
    pairing: &mut PairingState,
    notice: PairingNotice,
    incoming: &mpsc::UnboundedSender<PageEvent>,
) {
    let prior = std::mem::replace(pairing, PairingState::Finished);
    match prior {
        PairingState::Active(mut link) => {
            link.close().await;
            let _ = incoming.send(PageEvent::Pairing(notice));
        }
        PairingState::Waiting if matches!(notice, PairingNotice::Unavailable) => {
            let _ = incoming.send(PageEvent::Pairing(notice));
        }
        PairingState::Waiting | PairingState::Finished => {}
    }
}

async fn next_pairing_request(pairing: &mut PairingState) -> Option<PairingEvent> {
    match pairing {
        PairingState::Active(link) => link.next_request().await,
        PairingState::Waiting | PairingState::Finished => std::future::pending().await,
    }
}

async fn revoke_pairing(
    pairing: &mut PairingState,
    notice: PairingNotice,
    incoming: &mpsc::UnboundedSender<PageEvent>,
    cdp: &Cdp,
    session: &str,
    origin: &str,
) {
    let had_link = matches!(pairing, PairingState::Active(_));
    finish_pairing(pairing, notice, incoming).await;
    if had_link {
        clear_pairing_qr(cdp, session, origin).await;
    }
}

async fn run_page(
    cdp: &Cdp,
    url: &str,
    origin: &str,
    number: &str,
    state: &watch::Sender<BrowserState>,
    incoming: &mpsc::UnboundedSender<PageEvent>,
    pairing: &mut PairingState,
) -> anyhow::Result<()> {
    let mut detached = cdp.detached.subscribe();
    let create = timeout(
        SETUP_TIMEOUT,
        cdp.command(
            "Target.createTarget",
            json!({"url": url, "background": false}),
            None,
        ),
    )
    .await
    .context("timed out creating the WhatsApp page")??;
    let target = create
        .get("targetId")
        .and_then(Value::as_str)
        .context("Chromium did not return the page target")?;
    let attached = timeout(
        SETUP_TIMEOUT,
        cdp.command(
            "Target.attachToTarget",
            json!({"targetId": target, "flatten": true}),
            None,
        ),
    )
    .await
    .context("timed out attaching the WhatsApp page")??;
    let session = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .context("Chromium did not return the page session")?
        .to_owned();
    let expression = poll_expression(origin, number)?;
    let mut failure_since = None;
    let mut poll = tokio::time::interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let result = tokio::select! {
            event = next_pairing_request(pairing) => {
                let Some(event) = event else {
                    revoke_pairing(pairing, PairingNotice::Unavailable, incoming, cdp, &session, origin).await;
                    bail!("WhatsApp pairing listener stopped");
                };
                match event {
                    PairingEvent::Expired => revoke_pairing(pairing, PairingNotice::Unavailable, incoming, cdp, &session, origin).await,
                    PairingEvent::Request(request) => {
                        if respond_pairing_qr(cdp, &session, origin, request).await {
                            finish_pairing(pairing, PairingNotice::Synchronized, incoming).await;
                        }
                    }
                }
                continue;
            }
            event = detached.recv() => {
                match event {
                    Ok(detached_session) if detached_session == session => bail!("WhatsApp page closed"),
                    Ok(_) => continue,
                    Err(_) => bail!("Chromium page lifecycle events unavailable"),
                }
            }
            _ = poll.tick() => {
                match timeout(SETUP_TIMEOUT, evaluate(cdp, &session, expression.clone(), false)).await {
                    Ok(Ok(result)) => {
                        failure_since = None;
                        result
                    }
                    failure => {
                        if cdp.is_closed() {
                            bail!("Chromium CDP connection closed");
                        }
                        let since = failure_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= Duration::from_secs(5) {
                            let reason = match failure {
                                Ok(Err(error)) => error.to_string(),
                                Err(_) => "timed out contacting the WhatsApp page".to_owned(),
                                Ok(Ok(_)) => unreachable!(),
                            };
                            revoke_pairing(pairing, PairingNotice::Unavailable, incoming, cdp, &session, origin).await;
                            if state.send(BrowserState::Failed(reason)).is_err() {
                                return Ok(());
                            }
                        }
                        continue;
                    }
                }
            }
        };
        let reply: PollReply = match serde_json::from_value(result) {
            Ok(reply) => reply,
            Err(_) => {
                revoke_pairing(
                    pairing,
                    PairingNotice::Unavailable,
                    incoming,
                    cdp,
                    &session,
                    origin,
                )
                .await;
                bail!("invalid WhatsApp adapter status");
            }
        };
        if reply.synced {
            revoke_pairing(
                pairing,
                PairingNotice::Synchronized,
                incoming,
                cdp,
                &session,
                origin,
            )
            .await;
        } else if reply.unpaired
            && reply.error.is_none()
            && matches!(reply.state.as_str(), "loading" | "pairing")
            && matches!(pairing, PairingState::Waiting)
        {
            let link = PairingLink::open()
                .await
                .context("cannot start WhatsApp pairing listener")?;
            let url = link.url().to_owned();
            *pairing = PairingState::Active(link);
            if incoming
                .send(PageEvent::Pairing(PairingNotice::Required { url }))
                .is_err()
            {
                return Ok(());
            }
        }
        for message in reply.messages {
            if incoming.send(PageEvent::Quote(message)).is_err() {
                return Ok(());
            }
        }
        let next = if let Some(error) = reply.error {
            BrowserState::Failed(error.describe())
        } else {
            match reply.state.as_str() {
                "ready" if reply.synced => BrowserState::Ready(session.clone()),
                "ready" => BrowserState::Starting,
                "loading" | "pairing" => BrowserState::Starting,
                "origin" => {
                    BrowserState::Failed("WhatsApp page left the authorized origin".to_owned())
                }
                "error" => {
                    BrowserState::Failed("WhatsApp adapter initialization failed".to_owned())
                }
                _ => BrowserState::Failed("unrecognized WhatsApp adapter state".to_owned()),
            }
        };
        if matches!(&next, BrowserState::Failed(_)) {
            revoke_pairing(
                pairing,
                PairingNotice::Unavailable,
                incoming,
                cdp,
                &session,
                origin,
            )
            .await;
        }
        if state.send(next).is_err() {
            return Ok(());
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum QrPageResult {
    Image { data: String },
    Pending,
    Unavailable,
    Interrupted,
    Synced,
}

async fn respond_pairing_qr(cdp: &Cdp, session: &str, origin: &str, request: QrRequest) -> bool {
    if request.is_closed() {
        return false;
    }
    let result = timeout(CLOSE_TIMEOUT, read_pairing_qr(cdp, session, origin)).await;
    let (response, synced) = match result {
        Ok(Ok(QrPageResult::Synced)) => (QrResponse::Unavailable, true),
        Ok(Ok(QrPageResult::Pending)) => (QrResponse::Pending, false),
        Ok(Ok(QrPageResult::Unavailable)) => (QrResponse::Unavailable, false),
        Ok(Ok(QrPageResult::Interrupted)) => (QrResponse::Interrupted, false),
        Ok(Ok(QrPageResult::Image { data })) => (
            decode_qr_png(&data).map_or(QrResponse::Interrupted, QrResponse::Image),
            false,
        ),
        Ok(Err(_)) | Err(_) => (QrResponse::Interrupted, false),
    };
    let _ = request.send(response);
    synced
}

async fn read_pairing_qr(cdp: &Cdp, session: &str, origin: &str) -> anyhow::Result<QrPageResult> {
    let expression = qr_expression(origin)?;
    let result = evaluate(cdp, session, expression, false).await?;
    serde_json::from_value(result).map_err(|_| anyhow::anyhow!("invalid WhatsApp QR status"))
}

async fn clear_pairing_qr(cdp: &Cdp, session: &str, origin: &str) {
    let Ok(origin) = serde_json::to_string(origin) else {
        return;
    };
    let expression = format!(
        "(() => {{ if (window === window.top && location.origin === {origin}) {{ const state = window.__cooldexPairingQr; if (state) {{ state.observer.disconnect(); state.previous = null; delete window.__cooldexPairingQr; }} }} return true; }})()"
    );
    let _ = timeout(CLOSE_TIMEOUT, evaluate(cdp, session, expression, false)).await;
}

fn qr_expression(origin: &str) -> anyhow::Result<String> {
    let origin = serde_json::to_string(origin)?;
    Ok(format!("({QR_SCRIPT})({origin})"))
}

fn decode_qr_png(data: &str) -> Option<Vec<u8>> {
    let encoded = data.strip_prefix("data:image/png;base64,")?;
    if encoded.len() > MAX_QR_PNG_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let png = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    if png.len() > MAX_QR_PNG_BYTES
        || png.len() < 45
        || !png.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
        || !png.ends_with(b"\x00\x00\x00\x00IEND\xaeB`\x82")
    {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    if !(1..=2048).contains(&width) || !(1..=2048).contains(&height) {
        return None;
    }
    Some(png)
}

async fn evaluate_send(
    cdp: &Cdp,
    session: &str,
    expression: String,
    state: &mut watch::Receiver<BrowserState>,
) -> Result<Value, SendError> {
    let sending = evaluate(cdp, session, expression, true);
    tokio::pin!(sending);
    loop {
        // A provider response already available remains definitive despite a later page failure.
        tokio::select! {
            biased;
            result = &mut sending => match result {
                Ok(value) => return Ok(value),
                Err(error) if cdp.is_closed() => return Err(SendError::Interrupted(error)),
                Err(error) => return Err(error.into()),
            },
            changed = state.changed() => match changed {
                Ok(()) => {
                    if let BrowserState::Failed(error) = state.borrow_and_update().clone() {
                        return Err(SendError::Interrupted(anyhow::anyhow!(
                            "WhatsApp page failed during send: {error}"
                        )));
                    }
                }
                Err(_) => return Err(SendError::Interrupted(anyhow::anyhow!(
                    "Chromium controller stopped during send"
                ))),
            },
        }
    }
}

async fn evaluate(
    cdp: &Cdp,
    session: &str,
    expression: String,
    await_promise: bool,
) -> anyhow::Result<Value> {
    let result = cdp
        .command(
            "Runtime.evaluate",
            json!({"expression": expression, "returnByValue": true, "awaitPromise": await_promise}),
            Some(session),
        )
        .await?;
    if result.get("exceptionDetails").is_some() {
        bail!("WhatsApp page adapter raised an exception");
    }
    result
        .get("result")
        .and_then(|value| value.get("value"))
        .cloned()
        .context("WhatsApp page adapter returned no value")
}

fn poll_expression(origin: &str, target: &str) -> anyhow::Result<String> {
    let origin = serde_json::to_string(origin)?;
    let target = serde_json::to_string(target)?;
    Ok(format!(
        r#"(() => {{
        if (window !== window.top || location.origin !== {origin}) {{
            return {{state: location.href === 'about:blank' ? 'loading' : 'origin', messages: []}};
        }}
        if (!window.__cooldexWhatsApp) window.__cooldexWhatsApp = ({ADAPTER})({target});
        return window.__cooldexWhatsApp.poll();
    }})()"#
    ))
}

fn send_expression(origin: &str, text: &str) -> anyhow::Result<String> {
    let origin = serde_json::to_string(origin)?;
    let text = serde_json::to_string(text)?;
    Ok(format!(
        r#"(() => {{
        if (window !== window.top || location.origin !== {origin} || !window.__cooldexWhatsApp) {{
            return {{error: {{stage: 'send', name: 'PageNotReady', code: null}}}};
        }}
        return window.__cooldexWhatsApp.send({text});
    }})()"#
    ))
}

#[cfg(test)]
mod tests;
