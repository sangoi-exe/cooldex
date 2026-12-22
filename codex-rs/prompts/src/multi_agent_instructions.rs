//! Renders the operational role once, keeping raw text and marker state together for full-history forks.

use codex_context_fragments::ContextualUserFragment;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;
use codex_protocol::protocol::AgentUsageHintInstructions;

const MODEL_OVERRIDES: &str = "Full-history forks (`fork_turns` omitted or `\"all\"`) inherit the parent model and reasoning effort. Only set `model` or `reasoning_effort` when explicitly requested by the user, applicable `AGENTS.md` instructions, or skill instructions; when doing so, set `fork_turns` to `\"none\"`.";
// Merge-safety anchor: a targeted wait can return before completion without consuming the message.
const WAIT_GUIDANCE: &str = "When calling `wait_agent`, prefer longer waits (minutes) for generic mailbox activity or user input. For known targets, use `all_final` or `any_final` with `disable_timeout: true`. Targeted condition waits return for actual pending agent communication even when the targets are not finished. The message arrives separately from the wait result.";
const SHARED_GUIDANCE: &str = r#"Your role and assignment determine whether you may delegate. Other agents can have different tools and permissions. Call directly exposed tools using the recipient shown in their definitions. In Code Mode, use only tools listed for that interface.

Agents share the worktree. Coordinate writes and preserve changes by others. Agent messages identify the sender and recipient by task path. A follow-up task starts a turn on an idle agent; sending a message alone does not."#;

// Merge-safety anchor: full-history identity stores the literal body and marker bit. Never infer either from rendered text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiAgentRoleInstructions(AgentUsageHintInstructions);

impl MultiAgentRoleInstructions {
    pub const KIND: &'static str = "multi_agent.role_instructions";

    pub fn unmarked(text: impl Into<String>) -> Self {
        Self(AgentUsageHintInstructions {
            text: text.into(),
            marked: false,
        })
    }

    pub fn marked(text: impl Into<String>) -> Self {
        Self(AgentUsageHintInstructions {
            text: text.into(),
            marked: true,
        })
    }

    pub fn composed(
        role: &'static str,
        max_concurrency: usize,
        wait_agent_enabled: bool,
        expose_model_overrides: bool,
    ) -> Self {
        let mut text = format!("{role}\n\n{SHARED_GUIDANCE}\n\n");
        if wait_agent_enabled {
            text.push_str(WAIT_GUIDANCE);
            text.push_str("\n\n");
        }
        text.push_str(&format!(
            "There are {max_concurrency} available concurrency slots, meaning that up to {max_concurrency} agents can be active at once, including you."
        ));
        if expose_model_overrides {
            text.push_str("\n\n");
            text.push_str(MODEL_OVERRIDES);
        }
        Self::marked(text)
    }

    pub fn from_agent_usage_hint_instructions(instructions: AgentUsageHintInstructions) -> Self {
        Self(instructions)
    }

    pub fn into_agent_usage_hint_instructions(self) -> AgentUsageHintInstructions {
        self.0
    }
}

impl ContextualUserFragment for MultiAgentRoleInstructions {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind(Self::KIND.to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        if self.0.marked {
            Self::type_markers()
        } else {
            ("", "")
        }
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("<multi_agent_role>", "</multi_agent_role>")
    }

    fn body(&self) -> ContentItem {
        input_text(self.0.text.clone())
    }
}

#[cfg(test)]
#[path = "multi_agent_instructions_tests.rs"]
mod tests;
