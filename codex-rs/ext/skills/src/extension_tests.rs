use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use codex_config::SkillConfigRule;
use codex_config::SkillConfigRuleSelector;
use codex_config::SkillConfigRules;
use codex_extension_api::ExtensionMetrics;
use codex_extension_api::ExtensionRegistry;
use codex_extension_api::SelectedPluginSnapshot;
use codex_extension_api::StepPreparationInput;
use codex_otel::THREAD_SKILLS_DESCRIPTION_TRUNCATED_CHARS_METRIC;
use codex_otel::THREAD_SKILLS_ENABLED_TOTAL_METRIC;
use codex_otel::THREAD_SKILLS_KEPT_TOTAL_METRIC;
use codex_otel::THREAD_SKILLS_TRUNCATED_METRIC;
use codex_protocol::protocol::SessionSource;
use codex_protocol::user_input::UserInput;
use codex_protocol_test_support::ContentItemTestExt;
use codex_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;

use super::*;
use crate::SkillProviderSource;
use crate::catalog::SkillAuthority;
use crate::catalog::SkillPackageId;
use crate::catalog::SkillResourceId;
use crate::catalog::SkillSearchResult;
use crate::provider::SkillProvider;
use crate::provider::SkillProviderFuture;
use crate::provider::SkillSearchRequest;

#[derive(Default)]
struct RecordingMetrics {
    samples: Mutex<Vec<(String, i64)>>,
}

impl ExtensionMetrics for RecordingMetrics {
    fn histogram_with_boundaries(
        &self,
        name: &str,
        value: i64,
        _boundaries: &[f64],
        tags: &[(&str, &str)],
    ) {
        self.histogram(name, value, tags);
    }

    fn counter(&self, name: &str, _inc: i64, _tags: &[(&str, &str)]) {
        panic!("unexpected counter: {name}");
    }

    fn histogram(&self, name: &str, value: i64, _tags: &[(&str, &str)]) {
        self.samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((name.to_string(), value));
    }
}

#[test]
fn empty_catalog_records_zero_metrics_without_a_fragment() {
    let metrics = RecordingMetrics::default();

    let rendered = render_catalog(
        Some(&metrics),
        CatalogSurface::ThreadContext,
        &SkillCatalog::default(),
        /*include_skills_usage_instructions*/ false,
        SkillCatalogRenderPolicy::EXTENSION_COMPATIBLE,
        SkillMetadataBudget::Characters(8_000),
    );

    assert!(rendered.fragment.is_none());
    assert_eq!(rendered.warning_message, None);

    assert_eq!(
        *metrics
            .samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![
            (THREAD_SKILLS_ENABLED_TOTAL_METRIC.to_string(), 0),
            (THREAD_SKILLS_KEPT_TOTAL_METRIC.to_string(), 0),
            (THREAD_SKILLS_TRUNCATED_METRIC.to_string(), 0),
            (
                THREAD_SKILLS_DESCRIPTION_TRUNCATED_CHARS_METRIC.to_string(),
                0,
            ),
        ]
    );
}

struct CustomProvider {
    catalog: SkillCatalog,
    reads: AtomicUsize,
}

impl SkillProvider for CustomProvider {
    fn list(&self, _query: SkillListQuery) -> SkillProviderFuture<'_, SkillCatalog> {
        Box::pin(async { Ok(self.catalog.clone()) })
    }

    fn read<'a>(
        &'a self,
        request: SkillReadRequest<'a>,
    ) -> SkillProviderFuture<'a, SkillReadResult> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(SkillReadResult {
                resource: request.resource,
                contents: "custom instructions".to_string(),
            })
        })
    }

    fn search(&self, _request: SkillSearchRequest) -> SkillProviderFuture<'_, SkillSearchResult> {
        Box::pin(async { Ok(SkillSearchResult::default()) })
    }
}

fn custom_entry(name: &str, path: &PathUri) -> SkillCatalogEntry {
    SkillCatalogEntry::new(
        SkillPackageId(format!("custom://{name}")),
        SkillAuthority::new(SkillSourceKind::custom("test"), "test"),
        name,
        "custom skill",
        SkillResourceId::environment(format!("custom://{name}/SKILL.md"), "env", path.clone()),
    )
}

fn custom_config(rules: SkillConfigRules) -> SkillsExtensionConfig {
    SkillsExtensionConfig {
        include_instructions: true,
        catalog_deltas_enabled: false,
        omit_descriptions: false,
        max_context_tokens: None,
        bundled_skills_enabled: false,
        cloud_skill_enabled: false,
        skill_config_rules: rules,
        shadow_selection_enabled: false,
    }
}

async fn prepare_custom_step(
    registry: &ExtensionRegistry<SkillsExtensionConfig>,
    session: &ExtensionData,
    thread: &ExtensionData,
    turn: &ExtensionData,
    step: &ExtensionData,
) {
    registry.tool_contributors()[0]
        .prepare_for_step(StepPreparationInput {
            turn_id: "turn",
            ready_selected_capability_roots: &[],
            executor_capability_discovery: None,
            executor_capability_discovery_v2: None,
            selected_plugins: &SelectedPluginSnapshot::default(),
            session_store: session,
            thread_store: thread,
            turn_store: turn,
            step_store: step,
        })
        .await;
}

async fn custom_turn_text(
    registry: &ExtensionRegistry<SkillsExtensionConfig>,
    session: &ExtensionData,
    thread: &ExtensionData,
    turn: &ExtensionData,
    step: &ExtensionData,
    text: &str,
) -> Vec<String> {
    registry.turn_input_contributors()[0]
        .contribute(
            TurnInputContext {
                step_store: step,
                turn_id: "turn".to_string(),
                user_input: vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }],
                environments: Vec::new(),
            },
            /*extension_metrics*/ None,
            session,
            thread,
            turn,
        )
        .await
        .iter()
        .map(|fragment| fragment.render().expect_text())
        .collect()
}

// Merge-safety anchor: both custom contribution boundaries use the captured opt-in rules.
#[tokio::test]
async fn custom_contributions_obey_rules_and_keep_each_step_snapshot() {
    let path = PathUri::parse("file:///skills/custom/SKILL.md").unwrap();
    let other_path = PathUri::parse("file:///skills/other/SKILL.md").unwrap();
    let provider = Arc::new(CustomProvider {
        catalog: SkillCatalog {
            entries: vec![
                custom_entry("custom-match", &path),
                custom_entry("denied", &path).disabled(),
                custom_entry("other", &other_path),
            ],
            ..Default::default()
        },
        reads: AtomicUsize::new(0),
    });
    let providers = SkillProviders::new().with_provider(SkillProviderSource::new(
        SkillSourceKind::custom("test"),
        "custom",
        provider.clone(),
    ));
    let mut builder = ExtensionRegistryBuilder::new();
    install_with_providers(&mut builder, providers, SkillsExtensionConfig::clone);
    let registry = builder.build();
    let session = ExtensionData::new("session");
    let thread = ExtensionData::new("thread");
    let turn = ExtensionData::new("turn");
    let disabled = custom_config(SkillConfigRules::default());
    registry.thread_lifecycle_contributors()[0]
        .on_thread_start(ThreadStartInput {
            config: &disabled,
            session_source: &SessionSource::Cli,
            persistent_thread_state_available: true,
            environments: &[],
            mcp_resource_client: None,
            extension_metrics: None,
            session_store: &session,
            thread_store: &thread,
        })
        .await;
    let old_step = ExtensionData::new("old-step");
    prepare_custom_step(&registry, &session, &thread, &turn, &old_step).await;
    assert!(
        registry.context_contributors()[0]
            .contribute_thread_context(&session, &thread)
            .await
            .is_empty()
    );
    assert!(
        custom_turn_text(
            &registry,
            &session,
            &thread,
            &turn,
            &old_step,
            "$custom-match"
        )
        .await
        .is_empty()
    );
    assert_eq!(provider.reads.load(Ordering::SeqCst), 0);

    let mut enabled = disabled.clone();
    enabled.skill_config_rules.entries.push(SkillConfigRule {
        selector: SkillConfigRuleSelector::Path(path.clone()),
        enabled: true,
    });
    registry.config_contributors()[0].on_config_changed(&session, &thread, &disabled, &enabled);
    let thread_context = registry.context_contributors()[0]
        .contribute_thread_context(&session, &thread)
        .await;
    assert_eq!(thread_context.len(), 1);
    let rendered = thread_context[0].content().clone().expect_text();
    assert!(rendered.contains("custom-match"));
    assert!(!rendered.contains("- denied:"));
    assert!(!rendered.contains("- other:"));
    assert!(
        custom_turn_text(
            &registry,
            &session,
            &thread,
            &turn,
            &old_step,
            "$custom-match"
        )
        .await
        .is_empty()
    );
    let enabled_step = ExtensionData::new("enabled-step");
    prepare_custom_step(&registry, &session, &thread, &turn, &enabled_step).await;
    let rendered = custom_turn_text(
        &registry,
        &session,
        &thread,
        &turn,
        &enabled_step,
        "$custom-match",
    )
    .await;
    assert!(
        rendered
            .iter()
            .any(|text| text.contains("custom instructions"))
    );
    assert_eq!(provider.reads.load(Ordering::SeqCst), 1);
    let denied_output = custom_turn_text(
        &registry,
        &session,
        &thread,
        &turn,
        &enabled_step,
        "$denied",
    )
    .await;
    assert!(
        !denied_output
            .iter()
            .any(|text| text.contains("custom instructions"))
    );
    assert_eq!(provider.reads.load(Ordering::SeqCst), 1);

    let mut name_disabled = enabled.clone();
    name_disabled
        .skill_config_rules
        .entries
        .push(SkillConfigRule {
            selector: SkillConfigRuleSelector::Name("custom-match".to_string()),
            enabled: false,
        });
    registry.config_contributors()[0].on_config_changed(
        &session,
        &thread,
        &enabled,
        &name_disabled,
    );
    assert!(
        registry.context_contributors()[0]
            .contribute_thread_context(&session, &thread)
            .await
            .is_empty()
    );
    let still_enabled = custom_turn_text(
        &registry,
        &session,
        &thread,
        &turn,
        &enabled_step,
        "$custom-match",
    )
    .await;
    assert!(
        still_enabled
            .iter()
            .any(|text| text.contains("custom instructions"))
    );
    let name_disabled_step = ExtensionData::new("name-disabled-step");
    prepare_custom_step(&registry, &session, &thread, &turn, &name_disabled_step).await;
    assert!(
        custom_turn_text(
            &registry,
            &session,
            &thread,
            &turn,
            &name_disabled_step,
            "$custom-match"
        )
        .await
        .is_empty()
    );

    let mut path_reenabled = name_disabled.clone();
    path_reenabled
        .skill_config_rules
        .entries
        .push(SkillConfigRule {
            selector: SkillConfigRuleSelector::Path(path),
            enabled: true,
        });
    registry.config_contributors()[0].on_config_changed(
        &session,
        &thread,
        &name_disabled,
        &path_reenabled,
    );
    let path_reenabled_step = ExtensionData::new("path-reenabled-step");
    prepare_custom_step(&registry, &session, &thread, &turn, &path_reenabled_step).await;
    assert!(
        custom_turn_text(
            &registry,
            &session,
            &thread,
            &turn,
            &path_reenabled_step,
            "$custom-match"
        )
        .await
        .iter()
        .any(|text| text.contains("custom instructions"))
    );

    let by_name = custom_config(SkillConfigRules {
        entries: vec![SkillConfigRule {
            selector: SkillConfigRuleSelector::Name("custom-match".to_string()),
            enabled: true,
        }],
    });
    registry.config_contributors()[0].on_config_changed(
        &session,
        &thread,
        &path_reenabled,
        &by_name,
    );
    let name_enabled_step = ExtensionData::new("name-enabled-step");
    prepare_custom_step(&registry, &session, &thread, &turn, &name_enabled_step).await;
    assert!(
        custom_turn_text(
            &registry,
            &session,
            &thread,
            &turn,
            &name_enabled_step,
            "$custom-match"
        )
        .await
        .iter()
        .any(|text| text.contains("custom instructions"))
    );
}
