use anyhow::Context;
use anyhow::ensure;
use serde_json::Value;
use serde_json::json;
use tokio::time::timeout;

use super::Browser;
use super::BrowserState;
use super::IncomingQuote;
use super::SETUP_TIMEOUT;
use super::adapter_operation_expression;
use super::evaluate;
use crate::protocol::Attachment;
use crate::protocol::AttachmentKind;
use crate::protocol::MAX_ATTACHMENT_BASE64_BYTES;
use crate::protocol::MAX_ATTACHMENT_BYTES;

impl Browser {
    pub(crate) async fn download(&self, quote: &IncomingQuote) -> anyhow::Result<Attachment> {
        let kind = quote.attachment_kind.context("missing attachment kind")?;
        let BrowserState::Linked(session) = self.state.borrow().clone() else {
            anyhow::bail!("WhatsApp page is not linked");
        };
        let request = json!({
            "id": quote.id,
            "quoted_id": quote.quoted_id,
            "kind": kind,
            "text": quote.text,
        });
        let expression = adapter_operation_expression(
            &self.origin,
            &format!("download({request},{MAX_ATTACHMENT_BYTES})"),
        )?;
        let value = timeout(
            SETUP_TIMEOUT,
            evaluate(&self.cdp, &session, expression, true),
        )
        .await
        .context("WhatsApp attachment download timed out")?
        .map_err(|_| anyhow::anyhow!("WhatsApp attachment download failed"))?;
        ensure!(
            matches!(&*self.state.borrow(), BrowserState::Linked(current) if current == &session),
            "WhatsApp page changed during download"
        );
        parse_attachment(value, kind)
    }
}

fn parse_attachment(value: Value, kind: AttachmentKind) -> anyhow::Result<Attachment> {
    let mut attachment: Attachment = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("WhatsApp attachment unavailable"))?;
    ensure!(
        attachment.kind == kind
            && (1..=MAX_ATTACHMENT_BASE64_BYTES).contains(&attachment.data_base64.len()),
        "invalid WhatsApp attachment"
    );
    attachment.filename = attachment
        .filename
        .filter(|name| !name.is_empty() && name.len() <= 255);
    Ok(attachment)
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;
