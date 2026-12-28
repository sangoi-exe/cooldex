//! Catalog diffs preserve unchanged definitions, including tools inside namespaces.

use super::*;
use crate::context::world_state::test_support::render_section_cases;
use crate::context_manager::updates::merge_world_state_updates;
use crate::session::extension_metrics::from_session_telemetry;
use codex_otel::MetricsClient;
use codex_otel::MetricsConfig;
use codex_otel::SessionTelemetry;
use codex_protocol::ThreadId;
use codex_protocol::protocol::SessionSource;
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::metrics::data::AggregatedMetrics;
use opentelemetry_sdk::metrics::data::MetricData;
use opentelemetry_sdk::metrics::data::ScopeMetrics;
use pretty_assertions::assert_eq;
use serde_json::json;

impl TopLevelToolsState {
    fn new(
        messages: ResolvedIncrementalToolMessages,
        definitions: Vec<Value>,
        metrics: Option<Arc<dyn ExtensionMetrics>>,
    ) -> Result<Self> {
        Ok(Self {
            messages,
            declarations: Arc::new(ToolDeclarations::new(Arc::from([]), definitions)?),
            exec_definitions: None,
            metrics,
        })
    }
}

#[test]
fn reuse_requires_the_same_ordered_tool_specs_within_a_turn() {
    let turn = ExtensionData::new("turn");
    let search = |parameters| ToolSpec::ToolSearch {
        execution: "client".into(),
        description: "Search tools.".into(),
        parameters,
    };
    let namespace = ToolSpec::Namespace(codex_tools::ResponsesApiNamespace {
        name: "files".into(),
        description: "File tools.".into(),
        tools: vec![],
    });
    let original = search(codex_tools::JsonSchema::default());
    let specs = [original.clone(), namespace.clone()];
    let first = ToolDeclarations::for_specs(Arc::from(specs.clone()), &turn).unwrap();
    let same = ToolDeclarations::for_specs(Arc::from(specs.clone()), &turn).unwrap();
    assert!(Arc::ptr_eq(&first, &same));
    let other =
        ToolDeclarations::for_specs(Arc::from(specs), &ExtensionData::new("other")).unwrap();
    assert!(!Arc::ptr_eq(&first, &other));

    let reversed =
        ToolDeclarations::for_specs(Arc::from([namespace.clone(), original]), &turn).unwrap();
    assert_eq!(
        reversed.definitions,
        first.definitions.iter().rev().cloned().collect::<Vec<_>>()
    );

    let changed = search(codex_tools::JsonSchema::string(/*description*/ None));
    let updated =
        ToolDeclarations::for_specs(Arc::from([namespace.clone(), changed]), &turn).unwrap();
    assert_ne!(updated.hashes, reversed.hashes);
    assert!(ToolDeclarations::for_specs(Arc::from([namespace.clone(), namespace]), &turn).is_err());
    let restored = ToolDeclarations::for_specs(Arc::clone(&updated.specs), &turn).unwrap();
    assert!(Arc::ptr_eq(&updated, &restored));
}

#[test]
fn incremental_catalog_includes_web_search() {
    let web = ToolSpec::WebSearch {
        external_web_access: Some(true),
        indexed_web_access: None,
        filters: None,
        user_location: None,
        search_context_size: None,
        search_content_types: None,
    };
    let declarations =
        ToolDeclarations::for_specs(Arc::from([web]), &ExtensionData::new("turn")).unwrap();
    assert_eq!(
        declarations.definitions,
        vec![json!({"type": "web_search", "external_web_access": true})]
    );
    assert!(declarations.hashes.contains_key("web_search"));
}

fn declaration(name: &str) -> Value {
    json!({"type": "function", "name": name, "description": "Look up a value.",
        "parameters": {"type": "object", "properties": {}}})
}

fn item(tools: Vec<Value>) -> ResponseItem {
    ResponseItem::AdditionalTools {
        id: None,
        role: "developer".to_string(),
        tools: Arc::from(tools),
    }
}

fn namespace(name: &str, tools: Vec<Value>) -> Value {
    json!({"type": "namespace", "name": name, "description": "Tools.", "tools": tools})
}

fn exec_state(description: &str, helpers: &str, entries: &[(&str, &str)]) -> TopLevelToolsState {
    let mut state = TopLevelToolsState::new(
        Default::default(),
        vec![namespace(
            "functions",
            vec![
                json!({"type": "custom", "name": "exec", "description": description}),
                declaration("wait"),
            ],
        )],
        None,
    )
    .unwrap();
    state.exec_definitions = Some(Arc::new(ExecDefinitions {
        helper_signatures: helpers.to_string(),
        entries: entries
            .iter()
            .map(|&(key, description)| codex_code_mode::ExecDefinition {
                key: key.to_string(),
                description: description.to_string(),
            })
            .collect(),
    }));
    state
}

#[test]
fn exec_updates_append_complete_changed_entries_and_withdraw_old_documentation() {
    use PreviousSectionState::Absent;
    use PreviousSectionState::Known;

    let stable = ("Tool: tools.stable", "Unchanged documentation");
    let original = exec_state(
        "Original catalog",
        "helpers",
        &[
            stable,
            ("Tool: tools.read", "Old definition"),
            ("Tool: tools.retired", "Obsolete"),
            ("Namespace instructions: files", "Old guidance"),
        ],
    );
    let (snapshot, updates) = original.render_diff(Absent);
    assert_eq!(
        merge_world_state_updates(updates),
        vec![item(original.declarations.definitions.clone())]
    );
    let updated = exec_state(
        "New catalog",
        "helpers",
        &[
            stable,
            ("Tool: tools.read", "New definition\nFull signature"),
            ("Tool: tools.create", "Added definition"),
        ],
    );
    let (snapshot, updates) = updated.render_diff(Known(&snapshot.unwrap()));
    let items = merge_world_state_updates(updates);
    let [update, withdrawal] = items.as_slice() else {
        panic!("expected only a changed batch and a withdrawal: {items:?}");
    };
    let ResponseItem::Message { role, content, .. } = update else {
        panic!("expected a developer update");
    };
    assert_eq!(role, "developer");
    let [ContentItem::InputText { text }] = content.as_slice() else {
        panic!("expected a single batch");
    };
    assert_eq!(
        text.split_once("## Namespace: functions\n").unwrap().1,
        "New definition\nFull signature\n\nAdded definition"
    );
    assert_eq!(
        update,
        &ContextualUserFragment::into(IncrementalToolsHint(text.clone()))
    );
    assert_eq!(
        withdrawal,
        &ContextualUserFragment::into(RemovedTools::exec(vec![
            "Namespace instructions: files".to_string(),
            "Tool: tools.retired".to_string(),
        ]))
    );
    let persisted = serde_json::to_value(snapshot.unwrap()).unwrap();
    let restored = serde_json::from_value(persisted).unwrap();
    assert!(updated.render_diff(Known(&restored)).1.is_empty());
}

#[test]
fn only_the_custom_default_namespace_exec_tracks_entries() {
    let mut state = exec_state("Unadvertised", "helpers", &[("Tool: tools.read", "Read")]);
    let functions = namespace("functions", vec![declaration("exec")]);
    let other = namespace("other", vec![json!({"type":"custom", "name":"exec"})]);
    let declarations = vec![functions, other];
    state.declarations =
        Arc::new(ToolDeclarations::new(Arc::from([]), declarations.clone()).unwrap());
    let (snapshot, updates) = state.render_diff(PreviousSectionState::Absent);
    assert_eq!(merge_world_state_updates(updates), vec![item(declarations)]);
    assert!(matches!(snapshot, Some(TopLevelToolsSnapshot::WithExec {
        exec,
        exec_helpers: None,
        ..
    }) if exec.is_empty()));
}

#[test]
fn exec_seeds_matching_flat_state_and_resends_after_helper_or_visibility_changes() {
    use PreviousSectionState::Absent;
    use PreviousSectionState::Known;

    let mut current = exec_state("Complete", "original", &[("Tool: tools.read", "Read")]);
    let definitions = current.exec_definitions.take();
    let flat = current.render_diff(Absent).0.unwrap();
    current.exec_definitions = definitions;
    let (snapshot, updates) = current.render_diff(Known(&flat));
    assert!(updates.is_empty());
    let changed = exec_state(
        "Changed helpers",
        "changed",
        &[("Tool: tools.read", "Read")],
    );
    let (snapshot, updates) = changed.render_diff(Known(&snapshot.unwrap()));
    let full_exec = |description: &str| {
        item(vec![namespace(
            "functions",
            vec![json!({"type":"custom", "name":"exec", "description":description})],
        )])
    };
    let hint = ContextualUserFragment::into(IncrementalToolsHint(
        ResolvedIncrementalToolMessages::default().tool_update_hint,
    ));
    assert_eq!(
        merge_world_state_updates(updates),
        vec![hint.clone(), full_exec("Changed helpers")]
    );

    let mut hidden = exec_state("Hidden", "changed", &[]);
    hidden.declarations = Arc::new(
        ToolDeclarations::new(
            Arc::from([]),
            vec![namespace("functions", vec![declaration("wait")])],
        )
        .unwrap(),
    );
    let (snapshot, updates) = hidden.render_diff(Known(&snapshot.unwrap()));
    assert_eq!(
        merge_world_state_updates(updates),
        vec![ContextualUserFragment::into(RemovedTools {
            tools: vec!["functions.exec".to_string()],
            ..Default::default()
        })]
    );
    let restored = exec_state("Restored", "changed", &[]);
    let (_, updates) = restored.render_diff(Known(&snapshot.unwrap()));
    assert_eq!(
        merge_world_state_updates(updates),
        vec![
            hint,
            full_exec("Restored"),
            ContextualUserFragment::into(RemovedTools::exec(vec!["Tool: tools.read".to_string()])),
        ]
    );
}

#[test]
fn snapshots_catalog_transitions() {
    use PreviousSectionState::Absent;
    use PreviousSectionState::Known;

    let search = json!({"type": "tool_search", "execution": "client",
        "description": "Search tools.",
        "parameters": {"type": "object", "properties": {}}});
    let web = json!({"type": "web_search", "external_web_access": true});
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![search.clone()],
        /*metrics*/ None,
    )
    .unwrap();
    let mut changed = search;
    changed["parameters"]["properties"] = json!({"query": {"type": "string"}});
    let updated = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![changed, web.clone()],
        /*metrics*/ None,
    )
    .unwrap();
    let only_web = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![web],
        /*metrics*/ None,
    )
    .unwrap();
    let empty = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        Vec::new(),
        /*metrics*/ None,
    )
    .unwrap();

    insta::assert_snapshot!(render_section_cases(&[
        (Absent, Known(&original)),
        (Known(&original), Known(&original)),
        (Known(&original), Known(&updated)),
        (Known(&updated), Known(&only_web)),
        (Known(&only_web), Known(&empty)),
        (Known(&empty), Known(&original)),
    ]));
}

#[tokio::test]
async fn snapshots_namespace_transitions() {
    use PreviousSectionState::Absent;
    use PreviousSectionState::Known;

    let metrics = MetricsClient::new(
        MetricsConfig::in_memory(
            "test",
            "tool-updates",
            env!("CARGO_PKG_VERSION"),
            InMemoryMetricExporter::default(),
        )
        .with_runtime_reader(),
    )
    .unwrap();
    let telemetry = from_session_telemetry(
        SessionTelemetry::new(
            ThreadId::new(),
            "test-model",
            "test-model",
            /*account_id*/ None,
            /*account_email*/ None,
            /*auth_mode*/ None,
            "test".to_string(),
            /*log_user_prompts*/ false,
            "test".to_string(),
            SessionSource::Cli,
        )
        .with_metrics_without_metadata_tags(metrics.clone()),
    );
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![
            namespace(
                "functions",
                vec![
                    declaration("unchanged"),
                    declaration("removed"),
                    declaration("changed"),
                ],
            ),
            namespace("other", vec![declaration("lookup")]),
        ],
        Some(Arc::clone(&telemetry)),
    )
    .unwrap();
    let mut changed = declaration("changed");
    changed["parameters"]["properties"] = json!({"query": {"type": "string"}});
    let updated = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![
            namespace(
                "functions",
                vec![declaration("unchanged"), changed, declaration("added")],
            ),
            namespace("other", vec![declaration("lookup")]),
        ],
        Some(Arc::clone(&telemetry)),
    )
    .unwrap();
    let only_other = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![namespace("other", vec![declaration("lookup")])],
        Some(Arc::clone(&telemetry)),
    )
    .unwrap();
    let only_functions = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![namespace("functions", vec![declaration("unchanged")])],
        Some(Arc::clone(&telemetry)),
    )
    .unwrap();
    let empty = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        Vec::new(),
        Some(Arc::clone(&telemetry)),
    )
    .unwrap();
    let restored = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![namespace(
            "functions",
            vec![declaration("unchanged"), declaration("restored")],
        )],
        Some(telemetry),
    )
    .unwrap();

    insta::assert_snapshot!(render_section_cases(&[
        (Absent, Known(&original)),
        (Known(&original), Known(&original)),
        (Known(&original), Known(&updated)),
        (Known(&updated), Known(&only_other)),
        (Known(&only_other), Known(&original)),
        // A whole namespace and individual members can disappear in the same update.
        (Known(&updated), Known(&only_functions)),
        (Known(&updated), Known(&empty)),
        // An empty catalog is known state; do not repeat its removal notice.
        (Known(&empty), Known(&empty)),
        // Restoration declares both an old member and one that has never been available.
        (Known(&empty), Known(&restored)),
    ]));

    let snapshot = metrics.snapshot().unwrap();
    let counter = snapshot
        .scope_metrics()
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == TOOL_INCREMENTAL_UPDATES_METRIC)
        .expect("tool update counter");
    let AggregatedMetrics::U64(MetricData::Sum(sum)) = counter.data() else {
        panic!("tool updates must be a counter");
    };
    let counts = sum
        .data_points()
        .map(|point| {
            let tags = point
                .attributes()
                .map(|attribute| (attribute.key.as_str(), attribute.value.as_str().to_string()))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(tags.len(), 2);
            (
                (tags["action"].clone(), tags["tool"].clone()),
                point.value(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    // Initial/full snapshots and unchanged catalogs contribute nothing; namespace
    // headers do not count, and removing a whole namespace counts each member.
    assert_eq!(
        counts,
        [
            ("added", "functions.added", 1),
            ("added", "functions.changed", 1),
            ("added", "functions.removed", 1),
            ("added", "functions.restored", 1),
            ("added", "functions.unchanged", 2),
            ("removed", "functions.added", 3),
            ("removed", "functions.changed", 3),
            ("removed", "functions.removed", 1),
            ("removed", "functions.unchanged", 2),
            ("removed", "other.lookup", 2),
            ("schema_changed", "functions.changed", 1),
        ]
        .into_iter()
        .map(|(action, tool, count)| ((action.to_string(), tool.to_string()), count))
        .collect()
    );
    let histogram = snapshot
        .scope_metrics()
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == TOOL_SPEC_DESCRIPTION_BYTES_METRIC)
        .expect("tool description byte histogram");
    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = histogram.data() else {
        panic!("tool description bytes must be a histogram");
    };
    assert_eq!(
        histogram
            .data_points()
            .map(|point| (
                point
                    .attributes()
                    .map(|tag| (tag.key.as_str(), tag.value.to_string()))
                    .collect::<Vec<_>>(),
                point.count(),
                point.sum(),
            ))
            .collect::<Vec<_>>(),
        vec![(
            vec![("tool", "functions.changed".to_string())],
            1,
            "Look up a value.".len() as f64
        )],
    );
    metrics.shutdown().unwrap();
}

#[test]
fn initial_catalog_preserves_order_and_unchanged_catalog_emits_nothing() {
    let definitions = vec![
        namespace("zebra", vec![declaration("lookup")]),
        namespace("alpha", vec![declaration("lookup")]),
    ];
    let state = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        definitions.clone(),
        /*metrics*/ None,
    )
    .unwrap();
    let (snapshot, updates) = state.render_diff(PreviousSectionState::Absent);
    assert_eq!(
        merge_world_state_updates(updates),
        vec![item(definitions.clone())]
    );
    let (_, updates) = state.render_diff(PreviousSectionState::Unknown);
    assert_eq!(
        merge_world_state_updates(updates),
        vec![item(definitions.clone())]
    );
    let snapshot = snapshot.unwrap();
    let TopLevelToolsSnapshot::ToolsOnly(tools) = &snapshot else {
        panic!("expected a flat tool catalog");
    };
    assert_eq!(
        tools.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["alpha", "alpha.lookup", "zebra", "zebra.lookup"]
    );
    let (unchanged_snapshot, updates) = state.render_diff(PreviousSectionState::Known(&snapshot));
    assert_eq!(unchanged_snapshot, Some(snapshot.clone()));
    assert!(updates.is_empty());

    let reworded = TopLevelToolsState::new(
        ResolvedIncrementalToolMessages {
            tool_update_hint: "New wording".to_string(),
            removed_tools_header: "Removed".to_string(),
            ..Default::default()
        },
        definitions,
        /*metrics*/ None,
    )
    .unwrap();
    let (reworded_snapshot, updates) = reworded.render_diff(PreviousSectionState::Known(&snapshot));
    assert_eq!(reworded_snapshot, Some(snapshot));
    assert!(updates.is_empty());
}

#[test]
fn empty_catalog_is_persisted_and_can_add_tools_again() {
    let definitions = vec![namespace("functions", vec![declaration("lookup")])];
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        definitions.clone(),
        /*metrics*/ None,
    )
    .unwrap();
    let previous = original
        .render_diff(PreviousSectionState::Absent)
        .0
        .unwrap();
    let empty = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        Vec::new(),
        /*metrics*/ None,
    )
    .unwrap();
    let (snapshot, updates) = empty.render_diff(PreviousSectionState::Known(&previous));
    assert_eq!(
        snapshot,
        Some(TopLevelToolsSnapshot::ToolsOnly(BTreeMap::new()))
    );
    assert_eq!(
        merge_world_state_updates(updates),
        vec![ContextualUserFragment::into(RemovedTools {
            messages: Default::default(),
            namespaces: vec!["functions".to_string()],
            ..Default::default()
        })]
    );
    let (_, updates) = original.render_diff(PreviousSectionState::Known(&snapshot.unwrap()));
    assert_eq!(
        merge_world_state_updates(updates),
        vec![
            ContextualUserFragment::into(IncrementalToolsHint(
                ResolvedIncrementalToolMessages::default().tool_update_hint
            )),
            item(definitions),
        ]
    );
}

#[test]
fn namespace_diff_contains_only_changed_and_added_tools() {
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![
            namespace(
                "functions",
                vec![
                    declaration("changed"),
                    declaration("unchanged"),
                    declaration("removed"),
                ],
            ),
            namespace("other", vec![declaration("changed")]),
        ],
        /*metrics*/ None,
    )
    .unwrap();
    let snapshot = original
        .render_diff(PreviousSectionState::Absent)
        .0
        .unwrap();
    let mut changed = declaration("changed");
    changed["parameters"]["properties"] = json!({"query": {"type": "string"}});
    let added = declaration("added");
    let current = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![
            namespace(
                "functions",
                vec![changed.clone(), declaration("unchanged"), added.clone()],
            ),
            namespace("other", vec![declaration("changed")]),
        ],
        /*metrics*/ None,
    )
    .unwrap();
    let (snapshot, updates) = current.render_diff(PreviousSectionState::Known(&snapshot));
    let expected = namespace("functions", vec![changed, added]);
    assert_eq!(
        merge_world_state_updates(updates),
        vec![
            ContextualUserFragment::into(IncrementalToolsHint(
                ResolvedIncrementalToolMessages::default().tool_update_hint
            )),
            item(vec![expected]),
            ContextualUserFragment::into(RemovedTools {
                messages: Default::default(),
                tools: vec!["functions.removed".to_string()],
                ..Default::default()
            }),
        ]
    );
    assert!(
        current
            .render_diff(PreviousSectionState::Known(&snapshot.unwrap()))
            .1
            .is_empty()
    );
}

#[test]
fn new_namespaces_share_one_notice_before_their_declarations() {
    let original = namespace("original", vec![declaration("lookup")]);
    let state = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![original.clone()],
        /*metrics*/ None,
    )
    .unwrap();
    let previous = state.render_diff(PreviousSectionState::Absent).0.unwrap();
    let additions = vec![
        namespace("second", vec![declaration("lookup")]),
        namespace("third", vec![declaration("lookup")]),
    ];
    let mut state = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        std::iter::once(original).chain(additions.clone()).collect(),
        /*metrics*/ None,
    )
    .unwrap();
    let (snapshot, updates) = state.render_diff(PreviousSectionState::Known(&previous));
    let (prefix, remaining) = super::super::split_prefix_updates(updates);
    assert_eq!(
        prefix,
        vec![
            ContextualUserFragment::into(IncrementalToolsHint(
                ResolvedIncrementalToolMessages::default().tool_update_hint
            )),
            item(additions.clone()),
        ]
    );
    assert!(remaining.is_empty());
    state.messages.tool_update_hint.clear();
    let (_, updates) = state.render_diff(PreviousSectionState::Known(&previous));
    let (prefix, remaining) = super::super::split_prefix_updates(updates);
    assert_eq!(prefix, vec![item(additions)]);
    assert!(remaining.is_empty());
    assert!(
        state
            .render_diff(PreviousSectionState::Known(&snapshot.unwrap()))
            .1
            .is_empty()
    );
}

#[test_case::test_case(
    None,
    "Updated namespace guidance.",
    "Updated instructions for the functions namespace:\nUpdated namespace guidance."
)]
#[test_case::test_case(
    Some(("Catalog {name}: ", "Cleared {name}.")),
    "Literal {name} and {instructions}.",
    "Catalog functions: Literal {name} and {instructions}."
)]
#[test_case::test_case(
    Some(("", "Cleared {name}.")),
    "Runtime instructions.",
    "Runtime instructions."
)]
#[test_case::test_case(
    Some(("Catalog {name}: ", "Cleared {name}.")),
    "",
    "Cleared functions."
)]
#[test_case::test_case(Some(("Catalog {name}: ", "")), "", "")]
fn namespace_description_change_does_not_repeat_unchanged_tools(
    wording: Option<(&str, &str)>,
    instructions: &str,
    expected: &str,
) {
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![namespace("functions", vec![declaration("lookup")])],
        /*metrics*/ None,
    )
    .unwrap();
    let snapshot = original
        .render_diff(PreviousSectionState::Absent)
        .0
        .unwrap();
    let mut updated = namespace("functions", vec![declaration("lookup")]);
    updated["description"] = json!(instructions);
    let mut messages = ResolvedIncrementalToolMessages::default();
    if let Some((prefix, cleared_template)) = wording {
        messages.namespace_instructions_prefix = prefix.to_string();
        messages.namespace_instructions_cleared = cleared_template.to_string();
    }
    let current = TopLevelToolsState::new(messages, vec![updated], /*metrics*/ None).unwrap();
    let (snapshot, updates) = current.render_diff(PreviousSectionState::Known(&snapshot));
    assert_eq!(
        merge_world_state_updates(updates),
        if expected.is_empty() {
            Vec::new()
        } else {
            vec![ContextualUserFragment::into(
                IncrementalToolsHint(expected.to_string()).with_metadata(
                    codex_protocol::models::ContentItemMetadata::tool(Some(
                        codex_protocol::models::ContentItemNamespace::Functions,
                    )),
                ),
            )]
        }
    );
    assert!(
        current
            .render_diff(PreviousSectionState::Known(&snapshot.unwrap()))
            .1
            .is_empty()
    );
}

#[test]
fn tool_type_change_keeps_the_callable_name_available() {
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![namespace(
            "functions",
            vec![declaration("lookup"), declaration("removed")],
        )],
        /*metrics*/ None,
    )
    .unwrap();
    let snapshot = original
        .render_diff(PreviousSectionState::Absent)
        .0
        .unwrap();
    let custom = json!({"type": "custom", "name": "lookup", "description": "Look up a value.",
        "format": {"type": "text"}});
    let updated = namespace("functions", vec![custom]);
    let current = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![updated.clone()],
        /*metrics*/ None,
    )
    .unwrap();
    let (_, updates) = current.render_diff(PreviousSectionState::Known(&snapshot));
    assert_eq!(
        merge_world_state_updates(updates),
        vec![
            ContextualUserFragment::into(IncrementalToolsHint(
                ResolvedIncrementalToolMessages::default().tool_update_hint
            )),
            item(vec![updated]),
            ContextualUserFragment::into(RemovedTools {
                messages: Default::default(),
                tools: vec!["functions.removed".to_string()],
                ..Default::default()
            }),
        ]
    );
}

#[test]
fn namespace_removals_emit_one_notice() {
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![
            namespace(
                "functions",
                vec![
                    declaration("lookup"),
                    declaration("removed"),
                    declaration("also_removed"),
                ],
            ),
            namespace("function", vec![declaration("lookup")]),
            namespace("other", vec![declaration("lookup")]),
            json!({"type": "web_search"}),
        ],
        /*metrics*/ None,
    )
    .unwrap();
    let snapshot = original
        .render_diff(PreviousSectionState::Absent)
        .0
        .unwrap();
    let current = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![namespace("functions", vec![declaration("lookup")])],
        /*metrics*/ None,
    )
    .unwrap();
    let (_, updates) = current.render_diff(PreviousSectionState::Known(&snapshot));
    assert_eq!(
        merge_world_state_updates(updates),
        vec![ContextualUserFragment::into(RemovedTools {
            messages: Default::default(),
            namespaces: vec!["function".to_string(), "other".to_string()],
            tools: vec![
                "functions.also_removed".to_string(),
                "functions.removed".to_string(),
                "web_search".to_string(),
            ],
        })]
    );
}

#[test]
fn namespace_replaced_by_builtin_keeps_the_replacement_available() {
    let original = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![namespace("web_search", vec![declaration("lookup")])],
        /*metrics*/ None,
    )
    .unwrap();
    let snapshot = original
        .render_diff(PreviousSectionState::Absent)
        .0
        .unwrap();
    let replacement = json!({"type": "web_search"});
    let current = TopLevelToolsState::new(
        /*messages*/ Default::default(),
        vec![replacement.clone()],
        /*metrics*/ None,
    )
    .unwrap();
    let (_, updates) = current.render_diff(PreviousSectionState::Known(&snapshot));
    assert_eq!(
        merge_world_state_updates(updates),
        vec![
            item(vec![replacement]),
            ContextualUserFragment::into(RemovedTools {
                messages: Default::default(),
                tools: vec!["web_search.lookup".to_string()],
                ..Default::default()
            }),
        ],
    );
}
