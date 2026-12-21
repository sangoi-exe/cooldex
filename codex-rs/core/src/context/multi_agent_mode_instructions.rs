use super::ContextualUserFragment;
use codex_features::MultiAgentV2Policy;
use codex_prompts::ResolvedModelMessages;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;
use codex_protocol::protocol::MULTI_AGENT_MODE_CLOSE_TAG;
use codex_protocol::protocol::MULTI_AGENT_MODE_OPEN_TAG;
use codex_utils_output_truncation::TruncationPolicy;
use codex_utils_output_truncation::approx_bytes_for_tokens;
use codex_utils_output_truncation::truncate_text;

const MULTI_AGENT_MODE_MAX_TOKENS: usize = 400;
const EXPLANATION_SEPARATOR: &str = "\n\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MultiAgentModeInstructions {
    pub(super) policy: MultiAgentV2Policy,
    pub(super) explanation: Option<String>,
}

impl MultiAgentModeInstructions {
    // Merge-safety anchor: bound the explanation once for both the checkpoint and the tagged 400-token message. Never truncate the policy itself.
    pub(crate) fn new(policy: MultiAgentV2Policy, explanation: Option<&str>) -> Self {
        let explanation = explanation
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| {
                let budget = approx_bytes_for_tokens(MULTI_AGENT_MODE_MAX_TOKENS)
                    .saturating_sub(MULTI_AGENT_MODE_OPEN_TAG.len())
                    .saturating_sub(MULTI_AGENT_MODE_CLOSE_TAG.len())
                    .saturating_sub(built_in_mode_text(policy).len())
                    .saturating_sub(EXPLANATION_SEPARATOR.len());
                bound_text(text, budget)
            })
            .filter(|text| !text.is_empty());
        Self {
            policy,
            explanation,
        }
    }
}

fn bound_text(text: &str, max_bytes: usize) -> String {
    let mut bounded = truncate_text(text, TruncationPolicy::Bytes(max_bytes));
    while bounded.len() > max_bytes {
        bounded.pop();
    }
    bounded
}

fn built_in_mode_text(policy: MultiAgentV2Policy) -> &'static str {
    let bundled = ResolvedModelMessages::bundled().multi_agent();
    match policy {
        MultiAgentV2Policy::ExplicitRequestOnly => bundled.explicit.text(),
        MultiAgentV2Policy::Proactive => bundled.proactive.text(),
        MultiAgentV2Policy::Adaptive => bundled.adaptive.text(),
    }
}

impl ContextualUserFragment for MultiAgentModeInstructions {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("multi_agent.mode_instructions".to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        (MULTI_AGENT_MODE_OPEN_TAG, MULTI_AGENT_MODE_CLOSE_TAG)
    }

    fn body(&self) -> ContentItem {
        let base_text = built_in_mode_text(self.policy);
        input_text(match &self.explanation {
            Some(explanation) => format!("{base_text}{EXPLANATION_SEPARATOR}{explanation}"),
            None => base_text.to_owned(),
        })
    }
}
