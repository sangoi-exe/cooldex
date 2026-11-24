//! Composes Guardian prompts and rejection feedback from selected text and runtime inputs.
//! Callers select policy overrides, output contracts, calibration, and truncation limits.

use codex_context_fragments::ContextualUserFragment;
use codex_guardian_context::TRANSCRIPT_JSON_INSTRUCTIONS;
use codex_guardian_context::TranscriptFormat;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;

const TENANT_POLICY_CONFIG_PLACEHOLDER: &str = "{{ tenant_policy_config }}";
const EXTRA_POLICY_PLACEHOLDER: &str = "{{ extra_policy }}";

/// Reviewer base instructions composed from the effective policy and caller-owned output contract.
#[derive(Debug, Clone, Copy)]
pub struct GuardianPolicyInstructions<'a> {
    transcript_format: TranscriptFormat,
    tenant_policy_config: &'a str,
    extra_policy: &'a str,
    policy_template: &'a str,
    output_contract: &'a str,
}

impl<'a> GuardianPolicyInstructions<'a> {
    pub fn new(
        transcript_format: TranscriptFormat,
        tenant_policy_config: &'a str,
        extra_policy: &'a str,
        policy_template: &'a str,
        output_contract: &'a str,
    ) -> Self {
        Self {
            transcript_format,
            tenant_policy_config,
            extra_policy,
            policy_template,
            output_contract,
        }
    }
}

impl ContextualUserFragment for GuardianPolicyInstructions<'_> {
    fn role(&self) -> &'static str {
        "developer"
    }

    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("guardian.policy_instructions".to_owned())
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }

    fn body(&self) -> ContentItem {
        let Self {
            transcript_format,
            tenant_policy_config,
            extra_policy,
            policy_template,
            output_contract,
        } = *self;
        // Substitute only template text, leaving placeholder-like text in either policy literal.
        let prompt = policy_template
            .trim_end()
            .split(TENANT_POLICY_CONFIG_PLACEHOLDER)
            .map(|part| part.replace(EXTRA_POLICY_PLACEHOLDER, extra_policy.trim()))
            .collect::<Vec<_>>()
            .join(tenant_policy_config.trim());
        let instructions = format!("{prompt}\n\n{output_contract}\n");
        input_text(match transcript_format {
            TranscriptFormat::Line => instructions,
            TranscriptFormat::Json => {
                format!("{TRANSCRIPT_JSON_INSTRUCTIONS}\n\n{instructions}")
            }
        })
    }
}

// Merge-safety anchor: classifier prompt composition is retired; retain only approval-reviewer policy and rejection composition.

/// Renders feedback for an action the caller has already decided to reject.
pub fn render_guardian_rejection(rationale: &str, rejection_instructions: &str) -> String {
    let rationale = if rationale.trim().is_empty() {
        "Auto-reviewer denied the action without a specific rationale."
    } else {
        rationale.trim()
    };
    format!(
        "This action was rejected due to unacceptable risk.\nReason: {rationale}\n{rejection_instructions}"
    )
}

#[cfg(test)]
#[path = "guardian_instructions_tests.rs"]
mod tests;
