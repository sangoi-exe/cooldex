use crate::agent::types::ResolvedMultiAgentV2UsageHints;
use crate::config::MultiAgentV2Config;
use crate::context::ContextualUserFragment;
use crate::context::MultiAgentModeInstructions;
use crate::context::MultiAgentRoleInstructions;
use crate::session::turn_context::TurnContext;
use codex_prompts::multi_agent;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::ContentItem;
use codex_protocol::protocol::AgentUsageHintBinding;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;

pub(crate) const MAX_MULTI_AGENT_USAGE_HINT_TOKENS: usize = 10_000;

enum V2Role {
    Root,
    Subagent,
}

// Merge-safety anchor: only V2 roots and thread-spawn children receive delegation
// guidance. The selected model and its reasoning effort do not decide eligibility or policy.
fn v2_role(turn: &TurnContext) -> Option<V2Role> {
    if turn.multi_agent_version != MultiAgentVersion::V2 {
        return None;
    }

    match &turn.session_source {
        SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. }) => Some(V2Role::Subagent),
        SessionSource::Cli
        | SessionSource::VSCode
        | SessionSource::Exec
        | SessionSource::Mcp
        | SessionSource::Custom(_)
        | SessionSource::Unknown => Some(V2Role::Root),
        SessionSource::Internal(_) | SessionSource::SubAgent(_) => None,
    }
}

pub(crate) fn effective_multi_agent_mode(turn: &TurnContext) -> Option<MultiAgentModeInstructions> {
    v2_role(turn)?;
    Some(MultiAgentModeInstructions {
        policy: turn.config.multi_agent_v2.policy,
    })
}

// Merge-safety anchor: a full-history binding freezes both the role and its absence. Never
// re-resolve an inherited hint through the child's current settings.
pub(crate) fn usage_hint_text_for_turn(
    turn: &TurnContext,
) -> CodexResult<Option<MultiAgentRoleInstructions>> {
    let Some(role) = v2_role(turn) else {
        return Ok(None);
    };
    if let AgentUsageHintBinding::Inherited { instructions } = &turn.config.agent_usage_hint_binding
    {
        validate_usage_hint_binding(
            &turn.config.agent_usage_hint_binding,
            "agent_usage_hint_binding",
        )?;
        return Ok(instructions
            .clone()
            .map(MultiAgentRoleInstructions::from_agent_usage_hint_instructions));
    }

    let hints = resolve_usage_hints(&turn.config.multi_agent_v2)?;
    Ok(match role {
        V2Role::Root => hints.root,
        V2Role::Subagent => hints.subagent,
    })
}

/// Freeze the invoking turn's identity. Spawn admission validates the captured binding.
pub(super) fn usage_hint_text_for_identity_snapshot(
    turn: &TurnContext,
) -> Option<MultiAgentRoleInstructions> {
    let role = v2_role(turn)?;
    match &turn.config.agent_usage_hint_binding {
        AgentUsageHintBinding::Inherited { instructions } => instructions
            .clone()
            .map(MultiAgentRoleInstructions::from_agent_usage_hint_instructions),
        AgentUsageHintBinding::Resolve => role.instructions(&turn.config.multi_agent_v2),
    }
}

// Merge-safety anchor: full-history capture freezes the typed effective hint at the parent turn;
// later child turns must use this binding rather than resolve current config or model catalog data.
pub(crate) fn full_history_usage_hint_binding(
    turn_context: &TurnContext,
) -> CodexResult<AgentUsageHintBinding> {
    Ok(AgentUsageHintBinding::Inherited {
        instructions: usage_hint_text_for_turn(turn_context)?
            .map(MultiAgentRoleInstructions::into_agent_usage_hint_instructions),
    })
}

impl V2Role {
    fn instructions(self, config: &MultiAgentV2Config) -> Option<MultiAgentRoleInstructions> {
        let (configured, role) = match self {
            Self::Root => (
                config.root_agent_usage_hint_text.as_deref(),
                multi_agent::ROOT_ROLE,
            ),
            Self::Subagent => (
                config.subagent_usage_hint_text.as_deref(),
                multi_agent::SUBAGENT_ROLE,
            ),
        };
        match configured {
            Some("") => None,
            Some(text) => Some(MultiAgentRoleInstructions::unmarked(text)),
            None => Some(MultiAgentRoleInstructions::composed(
                role,
                config.max_concurrent_threads_per_session,
                config.wait_agent_enabled,
                config.expose_spawn_agent_model_overrides,
            )),
        }
    }
}

pub(crate) fn resolve_usage_hints(
    config: &MultiAgentV2Config,
) -> CodexResult<ResolvedMultiAgentV2UsageHints> {
    let hints = resolve_usage_hints_unchecked(config);
    if let Some(root) = &hints.root {
        validate_usage_hint_instructions(
            "features.multi_agent_v2.root_agent_usage_hint_text",
            root,
        )?;
    }
    if let Some(subagent) = &hints.subagent {
        validate_usage_hint_instructions(
            "features.multi_agent_v2.subagent_usage_hint_text",
            subagent,
        )?;
    }
    Ok(hints)
}

// Merge-safety anchor: legacy history recognition does not revalidate activation-time identity.
// The captured birth binding separately decides which role survives a full-history fork.
pub(crate) fn resolve_usage_hints_unchecked(
    config: &MultiAgentV2Config,
) -> ResolvedMultiAgentV2UsageHints {
    ResolvedMultiAgentV2UsageHints {
        root: V2Role::Root.instructions(config),
        subagent: V2Role::Subagent.instructions(config),
    }
}

pub(crate) fn validate_usage_hint_binding(
    binding: &AgentUsageHintBinding,
    source: &str,
) -> CodexResult<()> {
    let AgentUsageHintBinding::Inherited {
        instructions: Some(instructions),
    } = binding
    else {
        return Ok(());
    };
    let instructions =
        MultiAgentRoleInstructions::from_agent_usage_hint_instructions(instructions.clone());
    validate_usage_hint_instructions(source, &instructions)
}

fn validate_usage_hint_instructions(
    source: &str,
    instructions: &MultiAgentRoleInstructions,
) -> CodexResult<()> {
    let ContentItem::InputText { text } = instructions.render() else {
        unreachable!("multi-agent role instructions render input text");
    };
    validate_usage_hint_rendered(source, &text)
}

pub(crate) fn validate_usage_hint_rendered(source: &str, rendered: &str) -> CodexResult<()> {
    let estimated_tokens = codex_utils_string::approx_token_count(rendered);
    if estimated_tokens > MAX_MULTI_AGENT_USAGE_HINT_TOKENS {
        return Err(CodexErr::InvalidRequest(format!(
            "{source} exceeds the {MAX_MULTI_AGENT_USAGE_HINT_TOKENS}-token limit after rendering ({estimated_tokens} estimated tokens)"
        )));
    }
    Ok(())
}
