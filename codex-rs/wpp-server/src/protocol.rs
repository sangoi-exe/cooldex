use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::future::BoxFuture;
use serde::Deserialize;
use serde::Serialize;
use tokio::io::AsyncBufRead;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Message {
    pub publisher_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub sender: String,
    pub origin: PublicationOrigin,
    pub accepts_direct_input: bool,
    pub body: MessageBody,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum PublicationOrigin {
    Lead,
    Subagent,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelSettings {
    pub enabled: bool,
    pub include_subagent_messages: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SettingChange {
    Enabled(bool),
    IncludeSubagentMessages(bool),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum LinkState {
    Checking,
    Linked,
    Unlinked,
    Unavailable,
    BrowserMissing,
    PageUnresponsive,
    ProfileInUse,
}

impl LinkState {
    /// An unknown provider failure or a competing profile owner is not a restart target.
    pub fn can_restart_browser(self) -> bool {
        matches!(self, Self::BrowserMissing | Self::PageUnresponsive)
    }

    pub fn is_unavailable(self) -> bool {
        self.can_restart_browser() || matches!(self, Self::Unavailable | Self::ProfileInUse)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum PairingStatus {
    Idle,
    Pending(u64),
    Confirmed(u64),
}

#[derive(Deserialize, Serialize)]
pub struct PairingPage {
    pub url: String,
    pub started: Option<u64>,
}

impl std::fmt::Debug for PairingPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingPage")
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelStatus {
    pub settings: ChannelSettings,
    pub link: LinkState,
    pub pairing: PairingStatus,
    pub revision: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum MessageBody {
    Text {
        kind: TextKind,
        text: String,
    },
    Question {
        index: usize,
        title: String,
        options: Vec<String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum TextKind {
    Update,
    Final,
    Unphased,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct QuestionRef {
    pub index: usize,
    pub title: String,
}

pub const MAX_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_ATTACHMENT_BASE64_BYTES: usize = MAX_ATTACHMENT_BYTES.div_ceil(3) * 4;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentKind {
    Image,
    Document,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Attachment {
    pub kind: AttachmentKind,
    pub data_base64: String,
    pub filename: Option<String>,
}

impl Attachment {
    pub fn decode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            self.data_base64.len() <= MAX_ATTACHMENT_BASE64_BYTES,
            "WhatsApp attachment exceeds the encoded size limit"
        );
        let bytes = STANDARD.decode(&self.data_base64)?;
        anyhow::ensure!(
            (1..=MAX_ATTACHMENT_BYTES).contains(&bytes.len()),
            "invalid WhatsApp attachment size"
        );
        Ok(bytes)
    }
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment")
            .field("kind", &self.kind)
            .field("encoded_bytes", &self.data_base64.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Answer {
    pub publisher_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub question: Option<QuestionRef>,
    pub text: String,
    pub attachment: Option<Attachment>,
    pub whatsapp_id: String,
}

pub type ReplyHandler = Arc<dyn Fn(Answer) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;
pub type SaveSetting =
    Arc<dyn Fn(SettingChange) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum ControlRequest {
    Status,
    Diagnose,
    RestartBrowser { expected_revision: u64 },
    Set(SettingChange),
    Pair { expected_revision: u64 },
    Logout { expected_revision: u64 },
}

#[derive(Deserialize, Serialize)]
pub(crate) enum ControlResponse {
    Status(Result<ChannelStatus, String>),
    Pair(Result<PairingPage, String>),
}

impl std::fmt::Debug for ControlResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(result) => f.debug_tuple("Status").field(result).finish(),
            Self::Pair(Ok(_)) => f.write_str("Pair(Ok(<private URL>))"),
            Self::Pair(Err(_)) => f.write_str("Pair(Err(<redacted>))"),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub(crate) enum ClientMessage {
    Publish { message: Message, enqueued_at: u64 },
    Retire { publisher_id: String },
    ReplyResult { whatsapp_id: String, accepted: bool },
    Control(ControlRequest),
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub(crate) enum ServerMessage {
    Ready,
    Answer(Answer),
    SendFailed { thread_id: String, turn_id: String },
    Control(ControlResponse),
    StatusChanged(ChannelStatus),
}

// Same-host peers share CLOCK_MONOTONIC, so a publication retains its admission time while connecting without persisting a forwarding interval.
pub(crate) fn monotonic_time() -> anyhow::Result<u64> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the supplied timespec on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: the successful call above initialized the value.
    let time = unsafe { time.assume_init() };
    let seconds = u64::try_from(time.tv_sec)?;
    let nanos = u64::try_from(time.tv_nsec)?;
    seconds
        .checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(nanos))
        .ok_or_else(|| anyhow::anyhow!("monotonic clock value is out of range"))
}

pub(crate) async fn read_frame<T: serde::de::DeserializeOwned>(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> anyhow::Result<Option<T>> {
    let mut bytes = Vec::new();
    if reader.read_until(b'\n', &mut bytes).await? == 0 {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub(crate) async fn write_frame<T: Serialize>(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &T,
) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    Ok(())
}
