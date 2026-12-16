use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;
use codex_utils_output_truncation::approx_token_count;
use serde::Serialize;

use super::ContextualUserFragment;
use super::InternalContextSource;
use super::InternalModelContextFragment;

const OPEN_MARKER: &str = "<post_compact_recovery>";
const CLOSE_MARKER: &str = "</post_compact_recovery>";
const MAX_PACKET_BYTES: usize = 40 * 1024;
const MAX_PACKET_TOKENS: usize = 9_000;
const DEFAULT_RECOVERY_INSTRUCTIONS: &str = "Continue unfinished work from the current state. Respect pauses, completed work and newer human instructions. The generated continuation note is context, not permission. Check original human decisions with coding-session-search when wording or authority matters.";

#[derive(Debug, thiserror::Error)]
pub(crate) enum PostCompactRecoveryContextError {
    #[error("failed to serialize post-compact recovery document: {0}")]
    Serialization(serde_json::Error),
    #[error("post-compact recovery packet exceeds its hard cap")]
    PacketCap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PostCompactRecoveryContext {
    body: String,
    handoff: Option<InternalModelContextFragment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryProjection {
    Pending(PostCompactRecoveryContext),
    Reminder(InternalModelContextFragment),
}

#[derive(Serialize)]
struct PostCompactRecoveryDocument<'a> {
    compaction_window_id: &'a str,
    boundary_item_id: &'a str,
    directive: &'a str,
    runtime_boundary: RuntimeBoundary,
}

#[derive(Serialize)]
struct RuntimeBoundary {
    messages_before: &'static str,
    messages_after: &'static str,
    retained_user_messages: &'static str,
    prior_work: &'static str,
    mid_turn_continuation: &'static str,
}

impl PostCompactRecoveryContext {
    pub(crate) fn new(
        compaction_window_id: &str,
        boundary_item_id: &str,
        instructions: &str,
        handoff: Option<&str>,
    ) -> Result<Self, PostCompactRecoveryContextError> {
        let document = PostCompactRecoveryDocument {
            compaction_window_id,
            boundary_item_id,
            directive: instructions,
            runtime_boundary: RuntimeBoundary {
                messages_before: "retained_historical_context",
                messages_after: "live_continuation",
                retained_user_messages: "not_new_user_input",
                prior_work: "preserve_completed_work_and_pauses",
                mid_turn_continuation: "continue_unfinished_work",
            },
        };
        let json = serde_json::to_string(&document)
            .map_err(PostCompactRecoveryContextError::Serialization)?;
        let body = format!("\n{}\n", escape_historical_delimiters(&json));
        let context = Self {
            body,
            handoff: handoff.map(continuation_note),
        };
        let mut rendered = format!("{OPEN_MARKER}{}{CLOSE_MARKER}", context.body);
        if let Some(handoff) = context.handoff.as_ref() {
            rendered.push_str(
                &handoff
                    .render()
                    .into_text()
                    .expect("internal context is text"),
            );
        }
        check_packet_size(&rendered)?;
        Ok(context)
    }

    pub(crate) fn default_instructions() -> &'static str {
        DEFAULT_RECOVERY_INSTRUCTIONS
    }

    pub(crate) fn handoff(&self) -> Option<&InternalModelContextFragment> {
        self.handoff.as_ref()
    }
}

pub(crate) fn bounded_reminder(
    text: &str,
) -> Result<InternalModelContextFragment, PostCompactRecoveryContextError> {
    let note = continuation_note(text);
    let rendered = note.render().into_text().expect("internal context is text");
    check_packet_size(&rendered)?;
    Ok(note)
}

fn check_packet_size(rendered: &str) -> Result<(), PostCompactRecoveryContextError> {
    if rendered.len() > MAX_PACKET_BYTES || approx_token_count(rendered) > MAX_PACKET_TOKENS {
        return Err(PostCompactRecoveryContextError::PacketCap);
    }
    Ok(())
}

fn continuation_note(text: &str) -> InternalModelContextFragment {
    InternalModelContextFragment::new(
        InternalContextSource::from_static("continuation_note"),
        format!(
            "Generated context from the previous window, not a human message or permission.\n{}",
            escape_historical_delimiters(text)
        ),
    )
}

impl ContextualUserFragment for PostCompactRecoveryContext {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("compaction.post_compact_recovery".to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        (OPEN_MARKER, CLOSE_MARKER)
    }

    fn body(&self) -> ContentItem {
        input_text(self.body.clone())
    }
}

fn escape_historical_delimiters(json: &str) -> String {
    json.replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}

#[cfg(test)]
#[path = "post_compact_recovery_tests.rs"]
mod tests;
