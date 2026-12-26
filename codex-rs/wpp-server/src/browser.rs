//! A dedicated Chromium process and a narrowly scoped WhatsApp Web text adapter.

use std::collections::HashMap;
use std::io;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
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

use crate::protocol::LinkState;
use crate::protocol::PairingPage;

mod media;
mod pairing;
mod profile;
mod session_control;
pub(crate) use profile::ProfileInUse;
use session_control::control_page;

const WHATSAPP_URL: &str = "https://web.whatsapp.com/";
const WHATSAPP_ORIGIN: &str = "https://web.whatsapp.com";
const ADAPTER: &str = include_str!("browser/adapter.js");
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct IncomingQuote {
    pub(crate) id: String,
    pub(crate) quoted_id: String,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) attachment_kind: Option<crate::protocol::AttachmentKind>,
}

#[derive(Debug)]
pub(crate) enum PageEvent {
    Quote(IncomingQuote),
    LinkState(LinkState),
    PairingStarted(u64),
    PairingEnded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BrowserState {
    Checking,
    Linked(String),
    Unlinked,
    PageUnresponsive,
    Unavailable(String),
}

impl BrowserState {
    fn link_state(&self) -> LinkState {
        match self {
            Self::Checking => LinkState::Checking,
            Self::Linked(_) => LinkState::Linked,
            Self::Unlinked => LinkState::Unlinked,
            Self::PageUnresponsive => LinkState::PageUnresponsive,
            Self::Unavailable(_) => LinkState::Unavailable,
        }
    }
}

enum Control {
    Probe(oneshot::Sender<LinkState>),
    Pair(u64, oneshot::Sender<anyhow::Result<PairingPage>>),
    Logout(oneshot::Sender<anyhow::Result<()>>),
}

#[derive(Debug)]
pub(crate) enum SendError {
    Failed(anyhow::Error),
    Suppressed,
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
    profile: PathBuf,
    cdp: Arc<Cdp>,
    state: watch::Receiver<BrowserState>,
    commands: mpsc::UnboundedSender<Control>,
    controller: JoinHandle<()>,
    controller_stop: Option<oneshot::Sender<()>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
    origin: String,
}

impl Browser {
    pub(crate) fn missing_status(profile: &Path) -> LinkState {
        if profile::acquire(profile).is_ok() {
            LinkState::BrowserMissing
        } else {
            LinkState::ProfileInUse
        }
    }

    pub(crate) async fn confirm_unresponsive(&mut self) -> bool {
        if !matches!(*self.state.borrow(), BrowserState::PageUnresponsive) {
            return false;
        }
        self.link_status().await == LinkState::PageUnresponsive
            && matches!(*self.state.borrow(), BrowserState::PageUnresponsive)
            && !self.cdp.is_closed()
    }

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
        let (state_tx, state) = watch::channel(BrowserState::Checking);
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let (controller_stop, stop_rx) = oneshot::channel();
        let controller = tokio::spawn(control_page(
            Arc::clone(&cdp),
            WHATSAPP_URL.to_owned(),
            WHATSAPP_ORIGIN.to_owned(),
            target_number.to_owned(),
            state_tx,
            incoming_tx,
            command_rx,
            stop_rx,
        ));
        Ok((
            Self {
                process,
                profile: profile_dir.to_owned(),
                cdp,
                state,
                commands,
                controller,
                controller_stop: Some(controller_stop),
                reader,
                writer,
                origin: WHATSAPP_ORIGIN.to_owned(),
            },
            incoming,
        ))
    }

    pub(crate) async fn link_status(&mut self) -> LinkState {
        let (reply, result) = oneshot::channel();
        if self.commands.send(Control::Probe(reply)).is_err() {
            return LinkState::Unavailable;
        }
        match timeout(STATUS_TIMEOUT, result).await {
            Ok(Ok(LinkState::PageUnresponsive))
                if profile::check_singleton(&self.profile, self.process.child.id()).is_err() =>
            {
                LinkState::ProfileInUse
            }
            Ok(Ok(link)) => link,
            Ok(Err(_)) => LinkState::Unavailable,
            Err(_) => LinkState::Checking,
        }
    }

    pub(crate) async fn pair(&mut self, id: u64) -> anyhow::Result<PairingPage> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(Control::Pair(id, reply))
            .map_err(|_| anyhow::anyhow!("Chromium controller stopped"))?;
        result.await.context("Chromium controller stopped")?
    }

    pub(crate) async fn logout(&mut self) -> anyhow::Result<()> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(Control::Logout(reply))
            .map_err(|_| anyhow::anyhow!("Chromium controller stopped"))?;
        result.await.context("Chromium controller stopped")?
    }

    pub(crate) async fn send_text(
        &mut self,
        text: &str,
        permit: watch::Receiver<bool>,
    ) -> Result<String, SendError> {
        send_text(&self.cdp, &self.origin, &mut self.state, text, permit).await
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

async fn send_text(
    cdp: &Cdp,
    origin: &str,
    state: &mut watch::Receiver<BrowserState>,
    text: &str,
    permit: watch::Receiver<bool>,
) -> Result<String, SendError> {
    send_text_with_prepare_timeout(cdp, origin, state, text, permit, SETUP_TIMEOUT).await
}

async fn send_text_with_prepare_timeout(
    cdp: &Cdp,
    origin: &str,
    state: &mut watch::Receiver<BrowserState>,
    text: &str,
    mut permit: watch::Receiver<bool>,
    prepare_timeout: Duration,
) -> Result<String, SendError> {
    {
        let allowed = permit.borrow();
        if !*allowed || !matches!(permit.has_changed(), Ok(false)) {
            return Err(SendError::Suppressed);
        }
    }
    let session = loop {
        let current = state.borrow_and_update().clone();
        match current {
            BrowserState::Checking => tokio::select! {
                _ = permit.changed() => return Err(SendError::Suppressed),
                changed = state.changed() => changed.context("Chromium controller stopped")?,
            },
            BrowserState::Linked(session) => break session,
            BrowserState::Unlinked => return Err(SendError::Suppressed),
            BrowserState::PageUnresponsive => {
                return Err(anyhow::anyhow!("WhatsApp page is unresponsive").into());
            }
            BrowserState::Unavailable(error) => return Err(anyhow::anyhow!(error).into()),
        }
    };
    let prepared = tokio::select! {
        _ = permit.changed() => return Err(SendError::Suppressed),
        _ = state.changed() => return Err(SendError::Suppressed),
        result = timeout(prepare_timeout, evaluate(cdp, &session, prepare_expression(origin)?, true)) => {
            result.context("timed out preparing WhatsApp target")??
        },
    };
    parse_prepare_reply(prepared)?;
    let expression = send_expression(origin, text)?;
    let request = {
        // Keep both observed policy versions stable until the complete CDP command is admitted.
        let allowed = permit.borrow();
        let current = state.borrow();
        if !*allowed
            || !matches!(permit.has_changed(), Ok(false))
            || !matches!(state.has_changed(), Ok(false))
            || !matches!(&*current, BrowserState::Linked(current) if current == &session)
        {
            return Err(SendError::Suppressed);
        }
        cdp.start_command(
            "Runtime.evaluate",
            json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
            Some(&session),
        )?
    };
    let value = evaluate_send(request).await?;
    parse_send_reply(value).map_err(SendError::Failed)
}

struct ChromiumTransport {
    process: BrowserProcess,
    cdp: Arc<Cdp>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

fn spawn_chromium(executable: &Path, profile_dir: &Path) -> anyhow::Result<ChromiumTransport> {
    let profile_lock = profile::acquire(profile_dir).context(ProfileInUse)?;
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
    let process = BrowserProcess::new(child, profile_lock)?;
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
    _profile_lock: std::fs::File,
}

impl BrowserProcess {
    fn new(child: Child, profile_lock: std::fs::File) -> anyhow::Result<Self> {
        let pid = child.id().context("Chromium did not have a process ID")?;
        let group = i32::try_from(pid).context("invalid Chromium process ID")?;
        Ok(Self {
            child,
            group: Some(group),
            _profile_lock: profile_lock,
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

struct CdpRequest {
    receiver: oneshot::Receiver<Reply>,
    _pending: PendingRequest,
}

impl CdpRequest {
    async fn response(self) -> anyhow::Result<Value> {
        self.receiver
            .await
            .context("Chromium CDP connection closed")?
            .map_err(anyhow::Error::msg)
    }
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
        self.start_command(method, params, session)?
            .response()
            .await
    }

    fn start_command(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> anyhow::Result<CdpRequest> {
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
        let request = PendingRequest {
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
        Ok(CdpRequest {
            receiver,
            _pending: request,
        })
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
            "load" | "initialize" | "quote" | "send" | "pair" | "logout" => self.stage.as_str(),
            _ => "operation",
        };
        match self.code {
            Some(code) => format!("WhatsApp {stage} failed: {safe_name} (code {code})"),
            None => format!("WhatsApp {stage} failed: {safe_name}"),
        }
    }
}

#[derive(Deserialize)]
struct PrepareReply {
    #[serde(default)]
    ready: bool,
    error: Option<ProviderError>,
}

fn parse_prepare_reply(value: Value) -> anyhow::Result<()> {
    let reply: PrepareReply = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("invalid WhatsApp target initialization result"))?;
    if let Some(error) = reply.error {
        bail!("{}", error.describe());
    }
    if !reply.ready {
        bail!("WhatsApp target was not initialized");
    }
    Ok(())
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

async fn evaluate_send(request: CdpRequest) -> Result<Value, SendError> {
    let result = timeout(SETUP_TIMEOUT, request.response())
        .await
        .map_err(|_| {
            SendError::Interrupted(anyhow::anyhow!(
                "timed out waiting for WhatsApp send result"
            ))
        })?
        .map_err(SendError::Interrupted)?;
    evaluate_result(result).map_err(SendError::Interrupted)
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
    evaluate_result(result)
}

fn evaluate_result(result: Value) -> anyhow::Result<Value> {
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
            return {{state: location.href === 'about:blank' ? 'checking' : 'origin', messages: []}};
        }}
        if (!window.__cooldexWhatsApp) window.__cooldexWhatsApp = ({ADAPTER})({target});
        return window.__cooldexWhatsApp.poll();
    }})()"#
    ))
}

fn adapter_operation_expression(origin: &str, operation: &str) -> anyhow::Result<String> {
    let origin = serde_json::to_string(origin)?;
    Ok(format!(
        r#"(() => {{
        if (window !== window.top || location.origin !== {origin} || !window.__cooldexWhatsApp) {{
            return {{error: {{stage: 'load', name: 'PageNotReady', code: null}}}};
        }}
        return window.__cooldexWhatsApp.{operation};
    }})()"#
    ))
}

fn prepare_expression(origin: &str) -> anyhow::Result<String> {
    adapter_operation_expression(origin, "prepare()")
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
