use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateHash;
use super::WorldStateSection;
use super::WorldStateUpdate;
use super::multi_agent_usage_hint::MultiAgentUsageHintState;
use crate::context::ContextualUserFragment;
use crate::context::MultiAgentModeInstructions;
use codex_features::MultiAgentV2Policy;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::ContentItemNamespace;
use serde::Deserialize;
use serde::Serialize;

// Merge-safety anchor: checkpoints use camel case, not TOML names. The fork's adaptive policy is not a public app-server mode.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum RecordedMode {
    ExplicitRequestOnly,
    Proactive,
    Adaptive,
    // These are recorded history, never sources of live delegation instructions.
    Custom(String),
    None,
}

impl From<MultiAgentV2Policy> for RecordedMode {
    fn from(policy: MultiAgentV2Policy) -> Self {
        match policy {
            MultiAgentV2Policy::ExplicitRequestOnly => Self::ExplicitRequestOnly,
            MultiAgentV2Policy::Proactive => Self::Proactive,
            MultiAgentV2Policy::Adaptive => Self::Adaptive,
        }
    }
}

// Merge-safety anchor: serialized mode state retains bounded explanation and usage-hint identity,
// rerendering whenever either changes.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct MultiAgentModeSnapshot {
    mode: Option<RecordedMode>,
    explanation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage_hint_hash: Option<WorldStateHash>,
}

pub(crate) struct MultiAgentModeState {
    instructions: Option<MultiAgentModeInstructions>,
    usage_hint_hash: Option<WorldStateHash>,
    namespace: Option<ContentItemNamespace>,
}

impl MultiAgentModeState {
    pub(crate) fn new(instructions: Option<MultiAgentModeInstructions>) -> Self {
        Self {
            instructions,
            usage_hint_hash: None,
            namespace: None,
        }
    }

    pub(crate) fn with_namespace(mut self, namespace: ContentItemNamespace) -> Self {
        self.namespace = Some(namespace);
        self
    }

    pub(crate) fn with_usage_hint(mut self, usage_hint: &MultiAgentUsageHintState) -> Self {
        self.usage_hint_hash = Some(usage_hint.fingerprint.clone());
        self
    }
}

impl WorldStateSection for MultiAgentModeState {
    const ID: &'static str = "multi_agent_mode";
    type Snapshot = MultiAgentModeSnapshot;

    fn matches_legacy_fragment(role: &str, text: &str) -> bool {
        role == "developer" && MultiAgentModeInstructions::matches_text(text)
    }

    fn has_retained_fragment_matcher() -> bool {
        true
    }

    fn matches_retained_fragment(role: &str, text: &str) -> bool {
        Self::matches_legacy_fragment(role, text)
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let snapshot = MultiAgentModeSnapshot {
            mode: self.instructions.as_ref().map(|mode| mode.policy.into()),
            explanation: self
                .instructions
                .as_ref()
                .and_then(|mode| mode.explanation.clone()),
            usage_hint_hash: self.usage_hint_hash.clone(),
        };
        let instructions = match (&self.instructions, previous) {
            (Some(_), PreviousSectionState::Known(previous)) if *previous == snapshot => {
                return (None, Vec::new());
            }
            (Some(instructions), _) => instructions.clone(),
            (None, PreviousSectionState::Unknown)
            | (
                None,
                PreviousSectionState::Known(MultiAgentModeSnapshot {
                    mode: Some(RecordedMode::Proactive | RecordedMode::Adaptive),
                    ..
                }),
            ) => MultiAgentModeInstructions::new(MultiAgentV2Policy::ExplicitRequestOnly, None),
            (None, PreviousSectionState::Absent | PreviousSectionState::Known(_)) => {
                return (Some(snapshot), Vec::new());
            }
        };

        (
            Some(snapshot),
            vec![WorldStateUpdate::fragment(instructions.with_metadata(
                ContentItemMetadata::tool(self.namespace.clone()),
            ))],
        )
    }
}

#[cfg(test)]
#[path = "multi_agent_mode_tests.rs"]
mod tests;
