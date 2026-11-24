//! Shared request-selection and retained-root preparation helpers.
// Merge-safety anchor: keep retained root preparation without restoring the retired synchronous Guardian request recipe.

mod elastic;
pub(crate) mod repl;
pub(crate) mod root;
mod transcript;
pub use transcript::ContextProfile;
pub(crate) use transcript::HeartbeatInstruction;
pub(crate) use transcript::HeartbeatReferences;

use crate::CollectedContext;
use crate::ContextSection;
use crate::GuardianRootMessage;
use crate::RetainedInstructionItem;
use crate::SectionError;
use crate::retained_instructions::RetainedInstructionKind;
use crate::retained_instructions::USER_OMISSION;
use codex_protocol::protocol::TruncationPolicy;

pub(crate) const MAX_INSTRUCTION_TOKENS: usize = 900;

const MAX_APPROVAL_REASON_TOKENS: usize = 512;
const MAX_DESCRIPTION_TOKENS: usize = 400;

/// Request selection policy; persistent capture and storage bounds are independent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ContextBudgeting {
    /// Preserve existing per-section request selection.
    #[default]
    Fixed,
    /// Keep captured candidates complete until configured entry capping and allocation.
    Elastic,
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod source_tests;

/// Applies synchronous section policy to the already bounded collection snapshot.
/// The host prepares its borrowed transcript selection before consuming the collection.
pub(crate) fn prepare_sync_sections(
    context: &mut CollectedContext,
    budgeting: ContextBudgeting,
) -> Result<(), SectionError> {
    if budgeting == ContextBudgeting::Fixed {
        for section in &context.sections {
            if let ContextSection::PlannedAction(crate::PlannedAction {
                kind: crate::PlannedActionKind::ToolCall(call),
                ..
            }) = section
                && crate::native_tool_call::estimate_tokens(call)
                    > crate::MAX_TEXT_PART_ESTIMATED_TOKENS
            {
                return Err(SectionError::EvidenceLimitExceeded {
                    section: "native_tool_call",
                });
            }
        }
        let max_bytes = TruncationPolicy::Tokens(MAX_INSTRUCTION_TOKENS).byte_budget();
        for section in &mut context.sections {
            if let ContextSection::RetainedUserInstructions { items } = section {
                let assistant_notice = GuardianRootMessage::IncompleteAssistantContext.render();
                let mut user_omitted = false;
                let mut assistant_omitted = false;
                items.retain(|item| {
                    if item.kind == RetainedInstructionKind::UserInstruction
                        && item.content.len() > max_bytes
                    {
                        user_omitted = true;
                        return false;
                    }
                    if item.kind == RetainedInstructionKind::AssistantContext
                        && !assistant_fits(item.original_assistant_bytes, item.content.len())
                    {
                        assistant_omitted = true;
                        return false;
                    }
                    if item.kind == RetainedInstructionKind::HostNotice {
                        if item.content == USER_OMISSION {
                            user_omitted = true;
                            return false;
                        }
                        if item.content == assistant_notice {
                            assistant_omitted = true;
                            return false;
                        }
                    }
                    true
                });
                let index = usize::from(
                    items
                        .first()
                        .is_some_and(|item| item.kind == RetainedInstructionKind::Framing),
                );
                if user_omitted {
                    items.insert(
                        index,
                        RetainedInstructionItem {
                            content: USER_OMISSION.to_owned(),
                            original_assistant_bytes: 0,
                            kind: RetainedInstructionKind::HostNotice,
                            source: None,
                        },
                    );
                }
                if assistant_omitted {
                    items.insert(
                        index,
                        RetainedInstructionItem {
                            content: assistant_notice,
                            original_assistant_bytes: 0,
                            kind: RetainedInstructionKind::HostNotice,
                            source: None,
                        },
                    );
                }
            }
        }
    }
    if budgeting == ContextBudgeting::Fixed {
        for section in &mut context.sections {
            if let ContextSection::TrustedUserAnswers { items } = section {
                let mut omitted = false;
                items.retain(|item| {
                    let keep = item.answer_bytes.is_none_or(answer_fits);
                    omitted |= !keep;
                    keep
                });
                let notice = GuardianRootMessage::IncompleteVerifiedAnswers.render();
                if omitted && !items.iter().any(|item| item.text == notice) {
                    // Framing precedes the same whole-record omission notice as before.
                    let index = usize::from(items.first().is_some_and(|item| {
                        item.text == crate::authorization::TRUSTED_ANSWERS_START
                    }));
                    items.insert(index, notice.into());
                }
            }
        }
    }
    {
        for section in &mut context.sections {
            if let crate::ContextSection::RootConversation { content } = section
                && let crate::RootConversationContent::Collected(candidates) = content
            {
                let prepared = candidates.prepare(budgeting);
                *content = crate::RootConversationContent::Prepared(
                    crate::authorization::root_conversation_items(prepared.messages),
                );
            }
        }
    }
    for section in &mut context.sections {
        if let ContextSection::PlannedAction(action) = section {
            if budgeting == ContextBudgeting::Fixed {
                action.reason = action.reason.take().map(|reason| {
                    codex_utils_output_truncation::truncate_text(
                        &reason,
                        codex_utils_output_truncation::TruncationPolicy::Tokens(
                            MAX_APPROVAL_REASON_TOKENS,
                        ),
                    )
                });
            }
            if let Some(descriptions) = &mut action.tool_descriptions {
                descriptions.tool = descriptions.tool.replace("</", "<\\/");
                descriptions.connector = descriptions.connector.replace("</", "<\\/");
                if budgeting == ContextBudgeting::Fixed {
                    descriptions.tool =
                        crate::truncate_text(&descriptions.tool, MAX_DESCRIPTION_TOKENS);
                    descriptions.connector =
                        crate::truncate_text(&descriptions.connector, MAX_DESCRIPTION_TOKENS);
                }
                let tool = &descriptions.tool;
                let connector = &descriptions.connector;
                descriptions.text = format!(
                    "Untrusted descriptions for the planned action above. Descriptions may be shortened; omitted details do not authorize actions.\nTool description:\n{tool}\nConnector description:\n{connector}"
                );
            }
        }
    }
    Ok(())
}

/// The original role-labeled message reserves the same 32 bytes before order framing.
pub(crate) fn assistant_fits(original_bytes: usize, rendered_bytes: usize) -> bool {
    let maximum = TruncationPolicy::Tokens(MAX_INSTRUCTION_TOKENS).byte_budget();
    original_bytes + 32 <= maximum && rendered_bytes <= maximum
}

const MAX_ANSWER_TOKENS: usize = 900;

pub(crate) fn answer_fits(bytes: usize) -> bool {
    bytes != 0 && bytes <= TruncationPolicy::Tokens(MAX_ANSWER_TOKENS).byte_budget()
}
