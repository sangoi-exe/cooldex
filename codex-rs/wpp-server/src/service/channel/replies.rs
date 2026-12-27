//! Match fresh quotes to the publishing connection before asking Chromium for any file bytes.

use super::ActiveWork;
use super::Broker;
use super::PendingSend;
use super::Route;
use super::SendKind;
use crate::browser::IncomingQuote;
use crate::protocol::Answer;
use crate::protocol::Attachment;
use crate::protocol::LinkState;
use crate::protocol::ServerMessage;

// The queue holds descriptors only. Keep at most one payload in transit until the backend replies.
const MAX_QUEUED_ATTACHMENTS: usize = 32;

pub(super) struct PendingReply {
    pub(super) connection: u64,
    has_attachment: bool,
}

impl Broker {
    pub(super) fn quote(&mut self, quote: IncomingQuote) {
        if !self.status.settings.enabled
            || self.status.link != LinkState::Linked
            || !self.seen_incoming.insert(quote.id.clone())
        {
            return;
        }
        if self.routes.contains_key(&quote.quoted_id) {
            self.route_quote(quote);
        } else if matches!(
            &self.active,
            Some(ActiveWork::Send {
                kind: SendKind::Publication(_),
                ..
            })
        ) {
            self.early_quotes.push(quote);
        }
    }

    pub(super) fn route_quote(&mut self, quote: IncomingQuote) {
        let Some(route) = self.routes.get(&quote.quoted_id) else {
            return;
        };
        if quote.attachment_kind.is_none() {
            self.deliver(quote, None);
        } else if route
            .as_ref()
            .is_some_and(|route| route.accepts_direct_input)
            && self.downloads.len() < MAX_QUEUED_ATTACHMENTS
        {
            self.downloads.push_back(quote);
        } else {
            self.queue.push_back(PendingSend::refusal());
        }
    }

    pub(super) fn next_download(&mut self) -> Option<IncomingQuote> {
        if self
            .pending_replies
            .values()
            .any(|reply| reply.has_attachment)
        {
            return None;
        }
        while let Some(quote) = self.downloads.pop_front() {
            // Retirement, disconnect or a duplicate sent ID can invalidate a queued route.
            if matches!(self.routes.get(&quote.quoted_id), Some(Some(_))) {
                return Some(quote);
            }
            self.queue.push_back(PendingSend::refusal());
        }
        None
    }

    pub(super) fn finish_download(
        &mut self,
        quote: IncomingQuote,
        result: anyhow::Result<Attachment>,
    ) {
        match result {
            Ok(attachment) => self.deliver(quote, Some(attachment)),
            Err(_) => self.queue.push_back(PendingSend::refusal()),
        }
    }

    fn deliver(&mut self, quote: IncomingQuote, attachment: Option<Attachment>) {
        if let Some(Some(route)) = self.routes.get(&quote.quoted_id)
            && let Some(client) = self.connections.get(&route.connection)
        {
            let id = quote.id.clone();
            let pending = PendingReply {
                connection: route.connection,
                has_attachment: attachment.is_some(),
            };
            if client
                .send(ServerMessage::Answer(answer_for(route, quote, attachment)))
                .is_ok()
            {
                self.pending_replies.insert(id, pending);
                return;
            }
        }
        self.queue.push_back(PendingSend::refusal());
    }
}

fn answer_for(route: &Route, quote: IncomingQuote, attachment: Option<Attachment>) -> Answer {
    let mut text = quote.text;
    // A numeric caption describes a file. Only a plain text reply selects a numbered option.
    if attachment.is_none()
        && let Some((_, options)) = &route.question
        && let Some(option) = text
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|number| number.checked_sub(1))
            .and_then(|index| options.get(index))
    {
        text.clone_from(option);
    }
    Answer {
        publisher_id: route.publisher_id.clone(),
        thread_id: route.thread_id.clone(),
        turn_id: route.turn_id.clone(),
        item_id: route.item_id.clone(),
        question: route
            .question
            .as_ref()
            .map(|(question, _)| question.clone()),
        text,
        attachment,
        whatsapp_id: quote.id,
    }
}
