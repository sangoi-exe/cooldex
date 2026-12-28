//! Diffs Responses Lite declarations and the catalog documented inside Code Mode Only exec.
//! Missing state starts a fresh catalog; this section does not migrate legacy history.
//! One developer notice precedes each incremental namespace batch; catalog hashes are unchanged.
//! Whole namespace removals subsume their members in the removal notice.
//! Metrics count rendered tool deltas and measure replacement description bytes.

use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateHash;
use super::WorldStateSection;
use super::WorldStateUpdate;
use crate::context::ContextualUserFragment;
use codex_code_mode::ExecDefinitions;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionMetrics;
use codex_otel::TOOL_INCREMENTAL_UPDATES_METRIC;
use codex_otel::TOOL_SPEC_DESCRIPTION_BYTES_METRIC;
use codex_otel::TOOL_SPEC_DESCRIPTION_BYTES_METRIC_BUCKETS;
use codex_prompts::ResolvedIncrementalToolMessages;
use codex_protocol::DEFAULT_FUNCTION_NAMESPACE;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::Result;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::input_text;
use codex_tools::ToolSpec;
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;

const ACTION_ADDED: &str = "added";
const ACTION_REMOVED: &str = "removed";
const ACTION_SCHEMA_CHANGED: &str = "schema_changed";

/// Only ordered specs determine serialization and hashes. Hints and metrics belong to each step.
struct ToolDeclarations {
    specs: Arc<[ToolSpec]>,
    definitions: Vec<Value>,
    hashes: BTreeMap<String, WorldStateHash>,
}

pub(crate) struct TopLevelToolsState {
    messages: ResolvedIncrementalToolMessages,
    declarations: Arc<ToolDeclarations>,
    // Merge-safety anchor: the ordered declaration cache is turn-local; nested entries belong to the captured step.
    exec_definitions: Option<Arc<ExecDefinitions>>,
    metrics: Option<Arc<dyn ExtensionMetrics>>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum TopLevelToolsSnapshot {
    WithExec {
        tools: BTreeMap<String, WorldStateHash>,
        exec: BTreeMap<String, WorldStateHash>,
        exec_helpers: Option<WorldStateHash>,
    },
    ToolsOnly(BTreeMap<String, WorldStateHash>),
}

impl ToolDeclarations {
    fn for_specs(specs: Arc<[ToolSpec]>, turn_data: &ExtensionData) -> Result<Arc<Self>> {
        if let Some(cached) = turn_data.get::<Self>()
            && (Arc::ptr_eq(&cached.specs, &specs) || cached.specs == specs)
        {
            return Ok(cached);
        }

        // Serialize and check collisions outside the attachment lock. A failed build
        // leaves the last valid entry intact.
        // Merge-safety anchor: web search belongs in the incremental catalog alongside callable tools.
        let definitions = codex_tools::create_tools_json_for_responses_lite(&specs)?;
        let declarations = Arc::new(Self::new(specs, definitions)?);
        turn_data.insert_arc(Arc::clone(&declarations));
        Ok(declarations)
    }

    #[expect(
        clippy::expect_used,
        reason = "the Responses Lite serializer emits objects"
    )]
    fn new(specs: Arc<[ToolSpec]>, definitions: Vec<Value>) -> Result<Self> {
        let mut hashes = BTreeMap::new();
        let mut insert_hash = |name: String, definition: &Value| -> Result<()> {
            let hash = WorldStateHash::from_json(definition);
            if hashes.insert(name.clone(), hash).is_some() {
                return Err(CodexErrorDetails::ToolCollision(name).into());
            }
            Ok(())
        };
        for definition in &definitions {
            let name = definition_name(definition);
            let Some(members) = definition["tools"].as_array() else {
                insert_hash(name.to_string(), definition)?;
                continue;
            };
            for tool in members {
                insert_hash(format!("{name}.{}", definition_name(tool)), tool)?;
            }
            // Hash the namespace separately without cloning all of its members.
            let header = definition
                .as_object()
                .expect("serialized namespace")
                .iter()
                .filter(|(key, _)| *key != "tools")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Value>();
            insert_hash(name.to_string(), &header)?;
        }
        Ok(Self {
            specs,
            definitions,
            hashes,
        })
    }
}

impl TopLevelToolsState {
    pub(crate) fn for_specs(
        messages: ResolvedIncrementalToolMessages,
        specs: Arc<[ToolSpec]>,
        exec_definitions: Option<Arc<ExecDefinitions>>,
        turn_data: &ExtensionData,
        metrics: Arc<dyn ExtensionMetrics>,
    ) -> Result<Self> {
        Ok(Self {
            messages,
            declarations: ToolDeclarations::for_specs(specs, turn_data)?,
            exec_definitions,
            metrics: Some(metrics),
        })
    }
}

// Input comes from create_tools_json_for_responses_lite: namespaces and their members have
// names; built-ins are identified by type. Namespace members cannot contain namespaces.
#[expect(
    clippy::expect_used,
    reason = "the Responses Lite serializer gives every declaration a name or type"
)]
fn definition_name(definition: &Value) -> &str {
    definition["name"]
        .as_str()
        .unwrap_or_else(|| definition["type"].as_str().expect("serialized tool type"))
}

fn record_changed_tool_metrics(
    name: &str,
    definition: &Value,
    previous: Option<&BTreeMap<String, WorldStateHash>>,
    metrics: Option<&dyn ExtensionMetrics>,
) {
    const ACTION_TAG: &str = "action";
    const TOOL_TAG: &str = "tool";

    let (Some(previous), Some(metrics)) = (previous, metrics) else {
        return;
    };
    let action = if previous.contains_key(name) {
        ACTION_SCHEMA_CHANGED
    } else {
        ACTION_ADDED
    };
    metrics.counter(
        TOOL_INCREMENTAL_UPDATES_METRIC,
        /*inc*/ 1,
        &[(ACTION_TAG, action), (TOOL_TAG, name)],
    );
    if action == ACTION_SCHEMA_CHANGED
        && let Some(description) = definition["description"].as_str()
    {
        metrics.histogram_with_boundaries(
            TOOL_SPEC_DESCRIPTION_BYTES_METRIC,
            i64::try_from(description.len()).unwrap_or(i64::MAX),
            TOOL_SPEC_DESCRIPTION_BYTES_METRIC_BUCKETS.as_slice(),
            &[(TOOL_TAG, name)],
        );
    }
}

impl WorldStateSection for TopLevelToolsState {
    const ID: &'static str = "top_level_tools";
    type Snapshot = TopLevelToolsSnapshot;

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let (previous, previous_exec, previous_helpers) = match previous {
            PreviousSectionState::Known(TopLevelToolsSnapshot::WithExec {
                tools,
                exec,
                exec_helpers,
            }) => (Some(tools), Some(exec), exec_helpers.as_ref()),
            PreviousSectionState::Known(TopLevelToolsSnapshot::ToolsOnly(tools)) => {
                (Some(tools), None, None)
            }
            PreviousSectionState::Absent | PreviousSectionState::Unknown => (None, None, None),
        };
        let mut exec_helpers = None;
        let changed = |name: &str| {
            previous.and_then(|previous| previous.get(name)) != self.declarations.hashes.get(name)
        };
        let mut namespace_updates = Vec::new();
        let mut tools = Vec::new();
        for definition in &self.declarations.definitions {
            let name = definition_name(definition);
            let Some(members) = definition["tools"].as_array() else {
                if changed(name) {
                    record_changed_tool_metrics(
                        name,
                        definition,
                        previous,
                        self.metrics.as_deref(),
                    );
                    tools.push(definition.clone());
                }
                continue;
            };
            let mut changed_members = Vec::new();
            for tool in members {
                let tool_name = format!("{name}.{}", definition_name(tool));
                let replace = if let Some(definitions) = &self.exec_definitions
                    && name == DEFAULT_FUNCTION_NAMESPACE
                    && tool["type"] == "custom"
                    && tool["name"] == codex_code_mode::PUBLIC_TOOL_NAME
                {
                    exec_helpers = Some(WorldStateHash::from_text(&definitions.helper_signatures));
                    // A matching flat declaration seeds granular tracking without a resend.
                    // Restoring a hidden declaration always requires the complete catalog.
                    if previous_exec.is_some() {
                        previous_helpers != exec_helpers.as_ref()
                    } else {
                        changed(&tool_name)
                    }
                } else {
                    changed(&tool_name)
                };
                if replace {
                    record_changed_tool_metrics(
                        &tool_name,
                        tool,
                        previous,
                        self.metrics.as_deref(),
                    );
                    changed_members.push(tool.clone());
                }
            }
            if !changed_members.is_empty() {
                let mut namespace = definition.clone();
                namespace["tools"] = Value::Array(changed_members);
                tools.push(namespace);
            } else if changed(name) {
                // Namespace declarations require a member. Update metadata as text without
                // repeating unchanged tool definitions.
                let instructions = definition["description"].as_str().unwrap_or_default();
                let text = if instructions.is_empty() {
                    self.messages
                        .namespace_instructions_cleared
                        .replace("{name}", name)
                } else {
                    let mut text = self
                        .messages
                        .namespace_instructions_prefix
                        .replace("{name}", name);
                    text.push_str(instructions);
                    text
                };
                if !text.is_empty() {
                    namespace_updates.push(WorldStateUpdate::fragment(
                        // Merge-safety anchor: namespace-only deltas follow the catalog, not arbitrary tool guidance.
                        IncrementalToolsHint(text).with_metadata(ContentItemMetadata::tool(Some(
                            name.to_string().into(),
                        ))),
                    ));
                }
            }
        }
        let mut updates = Vec::new();
        if !tools.is_empty() {
            if previous.is_some()
                && tools.iter().any(|tool| tool["type"] == "namespace")
                && !self.messages.tool_update_hint.is_empty()
            {
                updates.push(WorldStateUpdate::prefix_item(ContextualUserFragment::into(
                    IncrementalToolsHint(self.messages.tool_update_hint.clone()),
                )));
            }
            updates.push(WorldStateUpdate::prefix_item(
                ResponseItem::AdditionalTools {
                    id: None,
                    role: "developer".to_string(),
                    tools: Arc::from(tools),
                },
            ));
        }
        updates.extend(namespace_updates);
        if let Some(previous) = previous {
            // Namespace and member names cannot contain dots. A qualified key identifies
            // its old namespace without changing the persisted header/member hash format.
            let namespaces = previous
                .keys()
                .filter_map(|key| key.split_once('.').map(|(namespace, _)| namespace))
                .filter(|namespace| {
                    previous.contains_key(*namespace)
                        && !self.declarations.hashes.contains_key(*namespace)
                })
                .collect::<BTreeSet<_>>();
            let tools = previous
                .keys()
                .filter(|key| !self.declarations.hashes.contains_key(*key))
                .filter(|key| !namespaces.contains(key.as_str()))
                .inspect(|name| {
                    // Count members even when the notice collapses their removed namespace.
                    if let Some(metrics) = self.metrics.as_deref() {
                        metrics.counter(
                            TOOL_INCREMENTAL_UPDATES_METRIC,
                            /*inc*/ 1,
                            &[("action", ACTION_REMOVED), ("tool", name.as_str())],
                        );
                    }
                })
                .filter(|key| {
                    !key.split_once('.')
                        .is_some_and(|(namespace, _)| namespaces.contains(namespace))
                })
                .cloned()
                .collect::<Vec<_>>();
            if !namespaces.is_empty() || !tools.is_empty() {
                updates.push(
                    WorldStateUpdate::fragment(RemovedTools {
                        messages: self.messages.clone(),
                        namespaces: namespaces.into_iter().map(str::to_string).collect(),
                        tools,
                    })
                    .standalone(),
                );
            }
        }
        // Persist the empty map too: it is a known empty catalog, not missing state.
        let tools = self.declarations.hashes.clone();
        let snapshot = if let Some(definitions) = &self.exec_definitions {
            let exec = if exec_helpers.is_some() {
                exec_entry_updates(
                    definitions,
                    previous_exec,
                    previous_helpers == exec_helpers.as_ref(),
                    &mut updates,
                )
            } else {
                // Retain the last visible entries so restoration can withdraw stale documentation.
                previous_exec.cloned().unwrap_or_default()
            };
            TopLevelToolsSnapshot::WithExec {
                tools,
                exec,
                exec_helpers,
            }
        } else {
            TopLevelToolsSnapshot::ToolsOnly(tools)
        };
        (Some(snapshot), updates)
    }
}

fn exec_entry_updates(
    definitions: &ExecDefinitions,
    previous: Option<&BTreeMap<String, WorldStateHash>>,
    helpers_unchanged: bool,
    updates: &mut Vec<WorldStateUpdate>,
) -> BTreeMap<String, WorldStateHash> {
    let current: BTreeMap<_, _> = definitions
        .entries
        .iter()
        .map(|entry| {
            (
                entry.key.clone(),
                WorldStateHash::from_text(&entry.description),
            )
        })
        .collect();
    let Some(previous) = previous else {
        return current;
    };
    if helpers_unchanged {
        let changed = definitions
            .entries
            .iter()
            .filter(|entry| previous.get(&entry.key) != current.get(&entry.key))
            .map(|entry| entry.description.as_str())
            .collect::<Vec<_>>();
        if !changed.is_empty() {
            let text = format!(
                "Use these definitions and namespace instructions with `functions.exec`. Each replaces its earlier version in full. Unlisted tools keep their latest definitions and `tools` methods.\n\n## Namespace: functions\n{}",
                changed.join("\n\n")
            );
            updates.push(WorldStateUpdate::fragment(IncrementalToolsHint(text)).standalone());
        }
    }
    let removed = previous
        .keys()
        .filter(|key| !current.contains_key(*key))
        .cloned()
        .collect::<Vec<_>>();
    if !removed.is_empty() {
        updates.push(WorldStateUpdate::fragment(RemovedTools::exec(removed)).standalone());
    }
    current
}

/// Guidance for an appended catalog batch, retained or discarded with its declarations.
pub(crate) struct IncrementalToolsHint(pub(crate) String);

impl IncrementalToolsHint {
    pub(crate) const KIND: &str = "tools.incremental_update";
}

impl ContextualUserFragment for IncrementalToolsHint {
    fn role(&self) -> &'static str {
        "developer"
    }

    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind(Self::KIND.to_string())
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }

    fn body(&self) -> ContentItem {
        input_text(self.0.clone())
    }
}

#[derive(Default)]
pub(crate) struct RemovedTools {
    messages: ResolvedIncrementalToolMessages,
    namespaces: Vec<String>,
    tools: Vec<String>,
}

impl RemovedTools {
    pub(crate) const KIND: &str = "tools.removed_definition";

    pub(crate) fn exec(keys: Vec<String>) -> Self {
        Self {
            messages: ResolvedIncrementalToolMessages {
                removed_tools_header: "The following `functions.exec` definitions are withdrawn. Discard their earlier documentation. Tools may still be available through discovery; removing namespace instructions only withdraws guidance:".to_string(),
                ..Default::default()
            },
            namespaces: Vec::new(),
            tools: keys,
        }
    }
}

impl ContextualUserFragment for RemovedTools {
    fn role(&self) -> &'static str {
        "developer"
    }

    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind(Self::KIND.to_string())
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }

    /// Lists removed namespaces and individual tools in separate sections of one notice.
    fn body(&self) -> ContentItem {
        let sections = [
            (
                self.messages.removed_namespaces_header.as_str(),
                &self.namespaces,
            ),
            (self.messages.removed_tools_header.as_str(), &self.tools),
        ];
        let mut body = String::new();
        for (header, names) in sections {
            if names.is_empty() {
                continue;
            }
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(header);
            for name in names {
                body.push_str("\n- ");
                body.push_str(name);
            }
        }
        input_text(body)
    }
}

#[cfg(test)]
#[path = "top_level_tools_tests.rs"]
mod tests;
