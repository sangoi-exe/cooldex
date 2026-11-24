//! Covers policy substitution, terminal output contracts, and rejection-text overrides.

use codex_context_fragments::ContextualUserFragment;
use codex_guardian_context::TRANSCRIPT_JSON_INSTRUCTIONS;
use codex_protocol::TranscriptFormat;
use codex_protocol_test_support::ContentItemTestExt;
use pretty_assertions::assert_eq;

use super::GuardianPolicyInstructions;
use super::render_guardian_rejection;

#[test]
fn reviewer_policy_substitution_preserves_template_layout_and_appends_contract() {
    for (template, policy, expected) in [
        (
            " Review:\n{{ tenant_policy_config }}\nAgain: {{ tenant_policy_config }}\n \t",
            " \nTenant policy.\n ",
            " Review:\nTenant policy.\nAgain: Tenant policy.\n\nReview contract.\n",
        ),
        (
            "Policy: {{ tenant_policy_config }}",
            "",
            "Policy: \n\nReview contract.\n",
        ),
        (
            "Tenant: {{ tenant_policy_config }}\nAdditional: {{ extra_policy }}",
            "Tenant policy.",
            "Tenant: Tenant policy.\nAdditional: \n\nReview contract.\n",
        ),
        ("", "Tenant policy.", "\n\nReview contract.\n"),
    ] {
        assert_eq!(
            GuardianPolicyInstructions::new(
                TranscriptFormat::Json,
                policy,
                "",
                template,
                "Review contract."
            )
            .render()
            .expect_text(),
            format!("{TRANSCRIPT_JSON_INSTRUCTIONS}\n\n{expected}"),
        );
    }
}

#[test]
fn reviewer_extra_policy_substitution_preserves_tenant_policy() {
    for (template, extra_policy, expected) in [
        (
            "Tenant: {{ tenant_policy_config }}\nAdditional: {{ extra_policy }}\nAgain: {{ extra_policy }}",
            " \nAdditional policy.\n ",
            "Tenant: Tenant policy.\nAdditional: Additional policy.\nAgain: Additional policy.\n\nReview contract.\n",
        ),
        (
            "Tenant: {{ tenant_policy_config }}\nAdditional: {{ extra_policy }}",
            " \n\t",
            "Tenant: Tenant policy.\nAdditional: \n\nReview contract.\n",
        ),
        (
            "Tenant: {{ tenant_policy_config }}",
            "Additional policy.",
            "Tenant: Tenant policy.\n\nReview contract.\n",
        ),
    ] {
        assert_eq!(
            GuardianPolicyInstructions::new(
                TranscriptFormat::Json,
                "Tenant policy.",
                extra_policy,
                template,
                "Review contract.",
            )
            .render()
            .expect_text(),
            format!("{TRANSCRIPT_JSON_INSTRUCTIONS}\n\n{expected}"),
        );
    }
}

#[test]
fn reviewer_policy_substitution_keeps_inserted_policy_text_literal() {
    assert_eq!(
        GuardianPolicyInstructions::new(
            TranscriptFormat::Json,
            "Tenant says {{ tenant_policy_config }} and {{ extra_policy }}.",
            "Additional says {{ tenant_policy_config }} and {{ extra_policy }}.",
            "Tenant: {{ tenant_policy_config }}\nAdditional: {{ extra_policy }}",
            "Review contract.",
        )
        .render()
        .expect_text(),
        format!(
            "{TRANSCRIPT_JSON_INSTRUCTIONS}\n\nTenant: Tenant says {{{{ tenant_policy_config }}}} and {{{{ extra_policy }}}}.\nAdditional: Additional says {{{{ tenant_policy_config }}}} and {{{{ extra_policy }}}}.\n\nReview contract.\n"
        ),
    );
}

#[test]
fn rejection_feedback_trims_rationale_and_preserves_instruction_overrides() {
    for (rationale, instructions, expected) in [
        (
            " \nSensitive data would leave the workspace.\t ",
            " Ask for approval.\n",
            "This action was rejected due to unacceptable risk.\nReason: Sensitive data would leave the workspace.\n Ask for approval.\n",
        ),
        (
            " \n\t",
            "",
            "This action was rejected due to unacceptable risk.\nReason: Auto-reviewer denied the action without a specific rationale.\n",
        ),
    ] {
        assert_eq!(render_guardian_rejection(rationale, instructions), expected);
    }
}
