//! Tests partial Cloud reconciliation without changing source-specific enablement.

use super::*;
use codex_config::SkillConfigRule;
use codex_config::SkillConfigRuleSelector;
use codex_config::SkillConfigRules;
use codex_core_plugin_common::PluginIdentity;
use codex_extension_api::SelectedPluginIdentity;
use pretty_assertions::assert_eq;

fn skill(kind: SkillSourceKind, name: &str) -> SkillCatalogEntry {
    SkillCatalogEntry::new(
        SkillPackageId(format!("skill://{kind}/{name}")),
        SkillAuthority::new(kind.clone(), kind.to_string()),
        name,
        "",
        SkillResourceId::new(format!("skill://{kind}/{name}/SKILL.md")),
    )
    .with_remote_plugin_id(Some("plugin_a".to_string()))
}

#[test]
fn partial_cloud_merges_matches_without_disabling_unmatched_installations() {
    for (cloud_is_partial, cloud_has_match) in [
        (None, false),
        (Some(false), false),
        (Some(true), false),
        (Some(false), true),
        (Some(true), true),
    ] {
        for executor_is_partial in [false, true] {
            let cloud_entry = skill(SkillSourceKind::Cloud, "matched");
            let matched = skill(SkillSourceKind::Executor, "matched").disabled();
            let mut unmatched = skill(SkillSourceKind::Executor, "unmatched");
            let mut denied_source = unmatched.primary_source();
            denied_source.enabled = false;
            unmatched.sources.push(denied_source);
            let denied = skill(SkillSourceKind::Executor, "denied").disabled();
            let mut executor = SkillCatalog::default();
            executor.extend(SkillCatalog {
                entries: vec![matched.clone(), unmatched.clone(), denied.clone()],
                is_partial: executor_is_partial,
                ..Default::default()
            });
            // Appending a complete provider must not clear an earlier partial result.
            executor.extend(SkillCatalog::default());
            let cloud = cloud_is_partial.map(|is_partial| SkillCatalog {
                entries: if cloud_has_match {
                    vec![cloud_entry.clone()]
                } else {
                    Vec::new()
                },
                is_partial,
                // Diagnostic warnings alone do not make membership incomplete.
                warnings: vec!["diagnostic".to_string()],
            });
            let expected_match = if cloud_has_match {
                let mut entry = cloud_entry;
                entry.sources.push(matched.primary_source());
                entry
            } else {
                matched
            };
            if cloud_is_partial == Some(false) {
                unmatched.enabled = false;
            }
            assert_eq!(
                merge_catalogs(cloud, executor),
                SkillCatalog {
                    entries: vec![expected_match, unmatched, denied],
                    warnings: if cloud_is_partial.is_some() {
                        vec!["diagnostic".to_string()]
                    } else {
                        Vec::new()
                    },
                    is_partial: cloud_is_partial.unwrap_or(false) || executor_is_partial,
                },
                "cloud_is_partial={cloud_is_partial:?}, cloud_has_match={cloud_has_match}, executor_is_partial={executor_is_partial}",
            );
        }
    }
}

fn path_rule(path: &PathUri, enabled: bool) -> SkillConfigRule {
    SkillConfigRule {
        selector: SkillConfigRuleSelector::Path(path.clone()),
        enabled,
    }
}

fn name_rule(name: &str, enabled: bool) -> SkillConfigRule {
    SkillConfigRule {
        selector: SkillConfigRuleSelector::Name(name.to_string()),
        enabled,
    }
}

fn step_catalog(
    cloud: Option<SkillCatalog>,
    executor: SkillCatalog,
    rules: &SkillConfigRules,
) -> crate::step_state::SkillStepCatalog {
    crate::step_state::SkillStepCatalog::new(
        cloud,
        executor,
        /*discovery_v2*/ true,
        Default::default(),
        rules,
    )
}

fn executor_with_path(name: &str, environment: &str, path: &PathUri) -> SkillCatalogEntry {
    let mut entry = skill(SkillSourceKind::Executor, name);
    entry.main_prompt = SkillResourceId::environment(
        format!("skill://executor/{environment}/{name}/SKILL.md"),
        environment,
        path.clone(),
    );
    entry
}

// Merge-safety anchor: opt-in is applied to the merged logical entry using only enabled routes.
#[test]
fn logical_skill_opt_in_uses_authorized_executor_path_without_changing_cloud_primary() {
    let allowed_path = PathUri::parse("file:///skills/allowed/SKILL.md").unwrap();
    let denied_path = PathUri::parse("file:///skills/denied/SKILL.md").unwrap();
    let cloud_entry = skill(SkillSourceKind::Cloud, "matched");
    let allowed = executor_with_path("matched", "allowed", &allowed_path);
    let denied = executor_with_path("matched", "denied", &denied_path).disabled();
    let cloud = || SkillCatalog {
        entries: vec![cloud_entry.clone()],
        ..Default::default()
    };
    let executor = || SkillCatalog {
        entries: vec![allowed.clone(), denied.clone()],
        ..Default::default()
    };

    assert!(
        step_catalog(Some(cloud()), executor(), &SkillConfigRules::default())
            .merged
            .entries
            .is_empty()
    );
    let allowed_rules = SkillConfigRules {
        entries: vec![path_rule(&allowed_path, true)],
    };
    let enabled = step_catalog(Some(cloud()), executor(), &allowed_rules);
    let entry = &enabled.merged.entries[0];
    assert_eq!(entry.authority, cloud_entry.authority);
    assert_eq!(entry.main_prompt, cloud_entry.main_prompt);
    assert_eq!(entry.sources, vec![allowed.primary_source()]);

    let denied_rules = SkillConfigRules {
        entries: vec![path_rule(&denied_path, true)],
    };
    assert!(
        step_catalog(Some(cloud()), executor(), &denied_rules)
            .merged
            .entries
            .is_empty()
    );
}

#[test]
fn logical_skill_opt_in_preserves_name_and_path_rule_order() {
    let path = PathUri::parse("file:///skills/matched/SKILL.md").unwrap();
    let cloud = || SkillCatalog {
        entries: vec![skill(SkillSourceKind::Cloud, "matched")],
        ..Default::default()
    };
    let executor = || SkillCatalog {
        entries: vec![executor_with_path("matched", "env", &path)],
        ..Default::default()
    };
    let later_name = SkillConfigRules {
        entries: vec![path_rule(&path, true), name_rule("matched", false)],
    };
    assert!(
        step_catalog(Some(cloud()), executor(), &later_name)
            .merged
            .entries
            .is_empty()
    );
    let later_path = SkillConfigRules {
        entries: vec![name_rule("matched", false), path_rule(&path, true)],
    };
    assert_eq!(
        step_catalog(Some(cloud()), executor(), &later_path)
            .merged
            .entries
            .len(),
        1
    );
    let pathless_name = SkillConfigRules {
        entries: vec![name_rule("matched", true)],
    };
    assert_eq!(
        step_catalog(Some(cloud()), SkillCatalog::default(), &pathless_name)
            .merged
            .entries
            .len(),
        1
    );
}

#[test]
fn denied_executor_source_cannot_supply_a_matching_path() {
    let path = PathUri::parse("file:///skills/denied/SKILL.md").unwrap();
    let mut cloud = SkillCatalog {
        entries: vec![skill(SkillSourceKind::Cloud, "matched")],
        ..Default::default()
    };
    let mut executor = SkillCatalog {
        entries: vec![
            executor_with_path("matched", "env", &path)
                .with_plugin_id(Some("local-plugin".to_string())),
        ],
        ..Default::default()
    };
    let selected = SelectedPluginSnapshot {
        plugins: vec![SelectedPluginIdentity {
            selected_root_id: None,
            plugin_id: PluginIdentity::Remote {
                remote_plugin_id: "plugin_a".into(),
            },
        }],
        ..Default::default()
    };
    apply_plugin_denials(&mut cloud, &selected);
    apply_plugin_denials(&mut executor, &selected);
    assert!(cloud.entries[0].enabled);
    assert!(!executor.entries[0].enabled);
    let path_rules = SkillConfigRules {
        entries: vec![path_rule(&path, true)],
    };
    assert!(
        step_catalog(Some(cloud.clone()), executor.clone(), &path_rules)
            .merged
            .entries
            .is_empty()
    );
    let name_rules = SkillConfigRules {
        entries: vec![name_rule("matched", true)],
    };
    let enabled = step_catalog(Some(cloud), executor, &name_rules);
    assert_eq!(enabled.merged.entries.len(), 1);
    assert!(enabled.merged.entries[0].sources.is_empty());
}

#[test]
fn host_entry_retains_its_existing_source_decision() {
    let host = skill(SkillSourceKind::Host, "host");
    let catalog = SkillCatalog {
        entries: vec![host.clone()],
        ..Default::default()
    };
    let step = step_catalog(None, catalog, &SkillConfigRules::default());
    assert_eq!(step.merged.entries, vec![host]);
}

#[test]
fn custom_filter_does_not_reapply_rules_to_host_entries() {
    let host = skill(SkillSourceKind::Host, "host");
    let custom = skill(SkillSourceKind::custom("test"), "custom");
    let mut catalog = SkillCatalog {
        entries: vec![host.clone(), custom],
        ..Default::default()
    };
    catalog.apply_custom_skill_rules(&SkillConfigRules::default());
    assert_eq!(catalog.entries, vec![host]);
}
