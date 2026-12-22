//! A full-history child uses the parent's rendered role, not a new choice from its current model.

use super::*;
use codex_context_fragments::AnnotatedContent;
use codex_context_fragments::RenderedFragment;
use codex_protocol::models::ContentItemMetadata;
use pretty_assertions::assert_eq;

// Merge-safety anchor: the typed capture preserves the literal body, marker and attribution across restoration.
#[test]
fn local_role_round_trips_the_captured_body_and_attribution() {
    let role = MultiAgentRoleInstructions::composed(crate::multi_agent::ROOT_ROLE, 2, true, true);
    let captured = role.clone().into_agent_usage_hint_instructions();
    assert!(captured.marked);
    assert!(captured.text.starts_with("If your task path is `/root`"));
    assert!(captured.text.contains("up to 2 agents"));
    assert!(captured.text.contains("different tools and permissions"));
    assert!(!captured.text.contains("functions.collaboration"));
    assert_eq!(
        role.render_fragment(),
        RenderedFragment::new(
            "developer",
            AnnotatedContent::text(
                format!("<multi_agent_role>{}</multi_agent_role>", captured.text),
                ContentItemKind("multi_agent.role_instructions".to_string()),
                ContentItemMetadata::harness(),
            ),
        ),
    );
    assert_eq!(
        MultiAgentRoleInstructions::from_agent_usage_hint_instructions(captured),
        role
    );
}
