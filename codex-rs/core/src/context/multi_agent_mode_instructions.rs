use super::ContextualUserFragment;
use codex_features::MultiAgentV2Policy;
use codex_prompts::multi_agent;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;
use codex_protocol::protocol::MULTI_AGENT_MODE_CLOSE_TAG;
use codex_protocol::protocol::MULTI_AGENT_MODE_OPEN_TAG;

// Merge-safety anchor: each policy renders one complete local message, independent of catalog wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MultiAgentModeInstructions {
    pub(crate) policy: MultiAgentV2Policy,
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
        input_text(match self.policy {
            MultiAgentV2Policy::ExplicitRequestOnly => multi_agent::EXPLICIT_REQUEST_ONLY,
            MultiAgentV2Policy::Proactive => multi_agent::PROACTIVE,
            MultiAgentV2Policy::Adaptive => multi_agent::ADAPTIVE,
        })
    }
}
