use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tracing::warn;

use crate::client::RuntimePaths;
use crate::protocol::ChannelSettings;
use crate::protocol::SaveSetting;

mod browser_worker;
mod channel;

use browser_worker::browser_worker;
use channel::run_broker;

pub async fn serve(
    executable: &Path,
    codex_home: &Path,
    chromium_path: &Path,
    target_number: &str,
    settings: ChannelSettings,
    persist: SaveSetting,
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
        settings,
        persist,
        #[cfg(test)]
        None,
    )
    .await;
    let _ = shutdown_tx.send(());
    if let Some(Err(_)) = worker.join_next().await {
        warn!("WhatsApp browser worker stopped unexpectedly");
    }
    // Hold the startup lock until the browser has released its profile and the socket is gone.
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

fn browser_diagnostic(error: &anyhow::Error) -> String {
    error
        .to_string()
        .chars()
        .filter(|character| !character.is_control())
        .take(160)
        .collect()
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
