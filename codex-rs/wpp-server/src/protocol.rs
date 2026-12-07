use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde::Serialize;
use tokio::io::AsyncBufRead;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Message {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub sender: String,
    pub body: MessageBody,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum MessageBody {
    Text(String),
    Question {
        index: usize,
        title: String,
        options: Vec<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct QuestionRef {
    pub index: usize,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Answer {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub question: Option<QuestionRef>,
    pub text: String,
    pub whatsapp_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum PairingNotice {
    Required { url: String },
    Synchronized,
    Unavailable,
}

pub type ReplyHandler = Arc<dyn Fn(Answer) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub(crate) enum ClientMessage {
    Publish(Message),
    ReplyResult { whatsapp_id: String, accepted: bool },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub(crate) enum ServerMessage {
    Ready,
    Answer(Answer),
    SendFailed { thread_id: String, turn_id: String },
    Pairing(PairingNotice),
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
