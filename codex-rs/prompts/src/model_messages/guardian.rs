//! Resolves auto-review timeout instructions from catalog values or a bundled default.

use codex_protocol::openai_models::AutoReviewMessages;

const TIMEOUT_INSTRUCTIONS: &str = concat!(
    "The automatic permission approval review did not finish before its deadline. ",
    "Do not assume the action is unsafe based on the timeout alone. ",
    "You may retry once, or ask the user for guidance or explicit approval.",
);

// Merge-safety anchor: auto-review scorer and classifier prompt composition and resolution are retired; retain timeout instruction resolution.

/// Auto-review timeout text selected from catalog values or the bundled default.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedAutoReviewMessages<'a> {
    pub timeout_instructions: &'a str,
}

impl<'a> ResolvedAutoReviewMessages<'a> {
    pub(crate) fn new(messages: Option<&'a AutoReviewMessages>) -> Self {
        Self {
            timeout_instructions: messages
                .and_then(|messages| messages.timeout_instructions.as_deref())
                .unwrap_or(TIMEOUT_INSTRUCTIONS),
        }
    }
}
