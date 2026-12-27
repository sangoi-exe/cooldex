use std::path::Path;

use anyhow::bail;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::Connection;
use super::connect_or_start;
use crate::protocol::ChannelStatus;
use crate::protocol::ClientMessage;
use crate::protocol::ControlRequest;
use crate::protocol::ControlResponse;
use crate::protocol::PairingPage;
use crate::protocol::ServerMessage;
use crate::protocol::SettingChange;
use crate::protocol::read_frame;
use crate::protocol::write_frame;

/// A private connection to the lane's one running WhatsApp service.
pub struct Controller {
    connection: Option<ControlConnection>,
    updates: watch::Receiver<Option<ChannelStatus>>,
}

struct ControlConnection {
    requests: mpsc::Sender<(ControlRequest, oneshot::Sender<ControlResponse>)>,
    reader: JoinHandle<()>,
}

impl Drop for ControlConnection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl ControlConnection {
    async fn request(&self, request: ControlRequest) -> anyhow::Result<ControlResponse> {
        let (reply, response) = oneshot::channel();
        self.requests
            .send((request, reply))
            .await
            .map_err(|_| anyhow::anyhow!("WhatsApp controller connection is closed"))?;
        response
            .await
            .map_err(|_| anyhow::anyhow!("WhatsApp controller connection ended"))
    }
}

async fn run_controller(
    (mut read, mut write): Connection,
    mut requests: mpsc::Receiver<(ControlRequest, oneshot::Sender<ControlResponse>)>,
    updates: watch::Sender<Option<ChannelStatus>>,
) {
    let mut pending = None;
    loop {
        // A request can arrive halfway through a notification. Keep that same read alive across the write.
        let frame = read_frame::<ServerMessage>(&mut read);
        tokio::pin!(frame);
        let message = tokio::select! {
            result = &mut frame => result,
            request = requests.recv(), if pending.is_none() => {
                let Some((request, reply)) = request else {
                    return;
                };
                if write_frame(&mut write, &ClientMessage::Control(request)).await.is_err() {
                    return;
                }
                pending = Some(reply);
                frame.await
            }
        };
        match message {
            Ok(Some(ServerMessage::StatusChanged(status))) => {
                updates.send_replace(Some(status));
            }
            Ok(Some(ServerMessage::Control(response))) => {
                let Some(reply) = pending.take() else {
                    return;
                };
                // Only Doctor can abandon a reply without dropping the connection.
                // Drain its late status, but still reject a mismatched pairing response.
                if let Err(ControlResponse::Pair(_)) = reply.send(response) {
                    return;
                }
            }
            _ => return,
        }
    }
}

impl Controller {
    /// A rejected action can leave the scan lease intact; only a lost transport needs a new controller.
    pub fn is_connected(&self) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|connection| !connection.requests.is_closed())
    }

    pub async fn connect(executable: &Path, codex_home: &Path) -> anyhow::Result<Self> {
        let socket = connect_or_start(executable, codex_home).await?;
        let (requests, receiver) = mpsc::channel(1);
        let (sender, updates) = watch::channel(None);
        let reader = tokio::spawn(run_controller(socket, receiver, sender));
        Ok(Self {
            connection: Some(ControlConnection { requests, reader }),
            updates,
        })
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<ChannelStatus>> {
        self.updates.clone()
    }

    pub async fn status(&mut self) -> anyhow::Result<ChannelStatus> {
        self.status_request(ControlRequest::Status).await
    }

    /// Ask the worker for a fresh observation even when the last status was linked.
    pub async fn diagnose(&mut self) -> anyhow::Result<ChannelStatus> {
        self.status_request(ControlRequest::Diagnose).await
    }

    pub async fn restart_browser(
        &mut self,
        expected_revision: u64,
    ) -> anyhow::Result<ChannelStatus> {
        self.status_request(ControlRequest::RestartBrowser { expected_revision })
            .await
    }

    pub async fn set(&mut self, change: SettingChange) -> anyhow::Result<ChannelStatus> {
        self.status_request(ControlRequest::Set(change)).await
    }

    pub async fn pair(&mut self, expected_revision: u64) -> anyhow::Result<PairingPage> {
        match self
            .request(ControlRequest::Pair { expected_revision })
            .await?
        {
            ControlResponse::Pair(result) => result.map_err(anyhow::Error::msg),
            ControlResponse::Status(_) => {
                self.connection = None;
                bail!("unexpected WhatsApp controller response")
            }
        }
    }

    pub async fn logout(&mut self, expected_revision: u64) -> anyhow::Result<ChannelStatus> {
        self.status_request(ControlRequest::Logout { expected_revision })
            .await
    }

    async fn status_request(&mut self, request: ControlRequest) -> anyhow::Result<ChannelStatus> {
        match self.request(request).await? {
            ControlResponse::Status(result) => result.map_err(anyhow::Error::msg),
            ControlResponse::Pair(_) => {
                self.connection = None;
                bail!("unexpected WhatsApp controller response")
            }
        }
    }

    async fn request(&mut self, request: ControlRequest) -> anyhow::Result<ControlResponse> {
        if matches!(request, ControlRequest::Diagnose) {
            // Doctor's deadline limits observation, not the lifetime of the scan lease.
            let Some(connection) = &self.connection else {
                bail!("WhatsApp controller connection is closed");
            };
            let result = connection.request(request).await;
            if result.is_err() {
                self.connection = None;
            }
            return result;
        }
        let Some(connection) = self.connection.take() else {
            bail!("WhatsApp controller connection is closed");
        };
        // On failure or cancellation the service may have acted; do not reuse or replay.
        let response = connection.request(request).await?;
        self.connection = Some(connection);
        Ok(response)
    }
}
