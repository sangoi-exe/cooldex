use std::fs::File;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use codex_install_context::InstallContext;
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedReadHalf;
use tokio::net::unix::OwnedWriteHalf;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::warn;

use crate::protocol::ClientMessage;
use crate::protocol::Message;
use crate::protocol::ReplyHandler;
use crate::protocol::ServerMessage;
use crate::protocol::monotonic_time;
use crate::protocol::read_frame;
use crate::protocol::write_frame;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(25);

pub struct Client {
    messages: mpsc::UnboundedSender<ClientMessage>,
}

impl Client {
    pub fn new(
        executable: PathBuf,
        codex_home: PathBuf,
        on_answer: ReplyHandler,
        on_send_failure: Arc<dyn Fn(&str, &str) + Send + Sync>,
    ) -> Self {
        let (messages, receiver) = mpsc::unbounded_channel();
        tokio::spawn(run_client(
            executable,
            codex_home,
            on_answer,
            on_send_failure,
            receiver,
        ));
        Self { messages }
    }

    /// Enqueue a publication without waiting for the local service or browser.
    pub fn publish(&self, message: Message) -> anyhow::Result<()> {
        self.messages
            .send(ClientMessage::Publish {
                message,
                enqueued_at: monotonic_time()?,
            })
            .map_err(|_| anyhow::anyhow!("WhatsApp publication client has stopped"))
    }

    /// Invalidate this runtime's routes after its last publication on the same connection.
    pub fn retire(&self, publisher_id: String) -> anyhow::Result<()> {
        self.messages
            .send(ClientMessage::Retire { publisher_id })
            .map_err(|_| anyhow::anyhow!("WhatsApp publication client has stopped"))
    }
}

async fn run_client(
    executable: PathBuf,
    codex_home: PathBuf,
    on_answer: ReplyHandler,
    on_send_failure: Arc<dyn Fn(&str, &str) + Send + Sync>,
    mut messages: mpsc::UnboundedReceiver<ClientMessage>,
) {
    while let Some(first) = messages.recv().await {
        // A disconnected publisher has no usable routes left to retire.
        let ClientMessage::Publish { message, .. } = &first else {
            continue;
        };
        let (mut read, mut write) = match connect_or_start(&executable, &codex_home).await {
            Ok(connection) => connection,
            Err(error) => {
                warn!(%error, "WhatsApp service connection failed; publication was not retried");
                on_send_failure(&message.thread_id, &message.turn_id);
                continue;
            }
        };
        let callback = on_answer.clone();
        let send_failure = on_send_failure.clone();
        let (results_tx, mut results_rx) = mpsc::unbounded_channel();
        let mut reader = tokio::spawn(async move {
            loop {
                match read_frame::<ServerMessage>(&mut read).await {
                    Ok(Some(ServerMessage::Answer(answer))) => {
                        let callback = callback.clone();
                        let results_tx = results_tx.clone();
                        tokio::spawn(async move {
                            let whatsapp_id = answer.whatsapp_id.clone();
                            let accepted = callback(answer).await.is_ok();
                            if !accepted {
                                warn!("WhatsApp reply was not admitted by its originating session");
                            }
                            let _ = results_tx.send(ClientMessage::ReplyResult {
                                whatsapp_id,
                                accepted,
                            });
                        });
                    }
                    Ok(Some(ServerMessage::SendFailed { thread_id, turn_id })) => {
                        warn!("WhatsApp publication failed or was not attempted");
                        send_failure(&thread_id, &turn_id);
                    }
                    Ok(Some(
                        ServerMessage::Ready
                        | ServerMessage::Control(_)
                        | ServerMessage::StatusChanged(_),
                    ))
                    | Ok(None)
                    | Err(_) => {
                        warn!("WhatsApp service connection ended");
                        break;
                    }
                }
            }
        });

        let mut next = Some(first);
        loop {
            let frame = match next.take() {
                Some(frame) => frame,
                None => tokio::select! {
                    _ = &mut reader => break,
                    message = messages.recv() => match message {
                        Some(frame) => frame,
                        None => {
                            reader.abort();
                            return;
                        }
                    },
                    Some(result) = results_rx.recv() => result,
                },
            };
            let origin = match &frame {
                ClientMessage::Publish { message, .. } => {
                    Some((&message.thread_id, &message.turn_id))
                }
                ClientMessage::Retire { .. }
                | ClientMessage::ReplyResult { .. }
                | ClientMessage::Control(_) => None,
            };
            let written = tokio::select! {
                _ = &mut reader => false,
                result = write_frame(&mut write, &frame) => result.is_ok(),
            };
            if !written {
                warn!("WhatsApp transport ended; publication was not retried");
                if let Some((thread_id, turn_id)) = origin {
                    on_send_failure(thread_id, turn_id);
                }
                reader.abort();
                break;
            }
        }
    }
}

mod control;
mod orphan;
pub use control::Controller;
pub use orphan::OrphanSocket;

#[derive(Clone)]
pub(crate) struct RuntimePaths {
    pub(crate) socket: PathBuf,
    pub(crate) profile: PathBuf,
    lock: PathBuf,
}

impl RuntimePaths {
    pub(crate) fn prepare(executable: &Path, codex_home: &Path) -> anyhow::Result<Self> {
        if !executable.is_absolute() {
            bail!("WhatsApp service executable path must be absolute");
        }
        let home = std::fs::canonicalize(codex_home).context("cannot resolve CODEX_HOME")?;
        let home_metadata = std::fs::metadata(&home).context("cannot inspect CODEX_HOME")?;
        if !home_metadata.is_dir()
            || home_metadata.uid() != effective_uid()
            || home_metadata.mode() & 0o022 != 0
        {
            bail!("CODEX_HOME must be user-owned and not writable by other users");
        }
        let lane = InstallContext::from_exe(false, Some(executable))
            .local_package_lane()
            .map(|lane| lane.package_root_component())
            .unwrap_or("source");
        let whatsapp = home.join("whatsapp");
        let runtime = whatsapp.join("runtime");
        let directory = runtime.join(lane);
        for path in [&whatsapp, &runtime, &directory] {
            ensure_private_directory(path)?;
        }
        Ok(Self {
            socket: directory.join("service.sock"),
            profile: whatsapp.join("chromium"),
            lock: directory.join("startup.lock"),
        })
    }

    pub(crate) fn try_lock(&self) -> anyhow::Result<Option<File>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.lock)
            .context("cannot open WhatsApp startup lock")?;
        let metadata = file
            .metadata()
            .context("cannot inspect WhatsApp startup lock")?;
        if !metadata.is_file()
            || metadata.uid() != effective_uid()
            || metadata.mode() & 0o777 != 0o600
        {
            bail!("WhatsApp startup lock must be a private user-owned file");
        }
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => {
                Err(error).context("cannot lock WhatsApp startup lock")
            }
        }
    }

    async fn lock_until(&self, deadline: Instant) -> anyhow::Result<File> {
        loop {
            if let Some(lock) = self.try_lock()? {
                return Ok(lock);
            }
            if Instant::now() >= deadline {
                bail!("timed out waiting for the WhatsApp startup lock");
            }
            tokio::time::sleep(STARTUP_POLL_INTERVAL).await;
        }
    }
}

fn ensure_private_directory(path: &Path) -> anyhow::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("cannot create WhatsApp runtime directory"),
    }
    let metadata =
        std::fs::symlink_metadata(path).context("cannot inspect WhatsApp runtime directory")?;
    if !metadata.is_dir() || metadata.uid() != effective_uid() || metadata.mode() & 0o777 != 0o700 {
        bail!(
            "WhatsApp runtime directory must be a private user-owned directory: {}",
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

pub(crate) fn verify_peer(stream: &UnixStream) -> anyhow::Result<()> {
    if stream.peer_cred()?.uid() != effective_uid() {
        bail!("WhatsApp service peer has a different user ID");
    }
    Ok(())
}

type Connection = (BufReader<OwnedReadHalf>, OwnedWriteHalf);

fn start_service(
    executable: &Path,
    codex_home: &Path,
) -> anyhow::Result<tokio::sync::oneshot::Receiver<()>> {
    let mut command = Command::new(executable);
    command
        .arg("wpp-server")
        .env("CODEX_HOME", codex_home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    // Other windows still need this service when the launching terminal hangs up.
    // SAFETY: setsid is async-signal-safe; the child has not been made a process group leader.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context("cannot start WhatsApp service")?;
    let (ended_tx, ended_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _ = child.wait().await;
        let _ = ended_tx.send(());
    });
    Ok(ended_rx)
}

async fn connect_or_start(executable: &Path, codex_home: &Path) -> anyhow::Result<Connection> {
    let paths = RuntimePaths::prepare(executable, codex_home)?;
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let lock = paths.lock_until(deadline).await?;

    let stream = match UnixStream::connect(&paths.socket).await {
        Ok(stream) => stream,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            match std::fs::symlink_metadata(&paths.socket) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Ok(_) => bail!(
                    "WhatsApp socket path is occupied: {}",
                    paths.socket.display()
                ),
                Err(error) => return Err(error).context("cannot inspect WhatsApp socket path"),
            }
            let mut child_ended = start_service(executable, codex_home)?;
            loop {
                match UnixStream::connect(&paths.socket).await {
                    Ok(stream) => break stream,
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) => {}
                    Err(error) => return Err(error).context("cannot connect to WhatsApp service"),
                }
                if Instant::now() >= deadline {
                    bail!(
                        "timed out starting WhatsApp service at {}",
                        paths.socket.display()
                    );
                }
                tokio::select! {
                    _ = tokio::time::sleep(STARTUP_POLL_INTERVAL) => {}
                    _ = &mut child_ended => {
                        bail!("WhatsApp service exited before accepting connections");
                    }
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            bail!(
                "WhatsApp socket is unresponsive and will not be removed: {}",
                paths.socket.display()
            );
        }
        Err(error) => return Err(error).context("cannot connect to WhatsApp service"),
    };
    drop(lock);
    verify_peer(&stream)?;
    let (read, write) = stream.into_split();
    let mut read = BufReader::new(read);
    match tokio::time::timeout_at(deadline, read_frame::<ServerMessage>(&mut read)).await {
        Ok(Ok(Some(ServerMessage::Ready))) => {}
        _ => bail!(
            "WhatsApp socket did not identify itself: {}",
            paths.socket.display()
        ),
    }
    Ok((read, write))
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
