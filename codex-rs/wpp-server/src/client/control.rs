use std::path::Path;

use anyhow::bail;

use super::Connection;
use super::connect_or_start;
use crate::protocol::ChannelStatus;
use crate::protocol::ClientMessage;
use crate::protocol::ControlRequest;
use crate::protocol::ControlResponse;
use crate::protocol::ServerMessage;
use crate::protocol::SettingChange;
use crate::protocol::read_frame;
use crate::protocol::write_frame;

/// A private connection to the lane's one running WhatsApp service.
pub struct Controller {
    connection: Option<Connection>,
}

impl Controller {
    /// A rejected action can leave the scan lease intact; only a lost transport needs a new controller.
    pub fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    pub async fn connect(executable: &Path, codex_home: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            connection: Some(connect_or_start(executable, codex_home).await?),
        })
    }

    pub async fn status(&mut self) -> anyhow::Result<ChannelStatus> {
        self.status_request(ControlRequest::Status).await
    }

    pub async fn set(&mut self, change: SettingChange) -> anyhow::Result<ChannelStatus> {
        self.status_request(ControlRequest::Set(change)).await
    }

    pub async fn pair(&mut self, expected_revision: u64) -> anyhow::Result<String> {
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
        let Some((mut read, mut write)) = self.connection.take() else {
            bail!("WhatsApp controller connection is closed");
        };
        let result = async {
            write_frame(&mut write, &ClientMessage::Control(request)).await?;
            match read_frame::<ServerMessage>(&mut read).await? {
                Some(ServerMessage::Control(response)) => Ok(response),
                _ => bail!("WhatsApp controller connection ended"),
            }
        }
        .await;
        if result.is_ok() {
            self.connection = Some((read, write));
        }
        // On failure or cancellation the service may have acted; do not reuse or replay.
        result
    }
}
