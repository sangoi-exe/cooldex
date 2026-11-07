use crate::CONFIG_TOML_FILE;
use crate::ConfigLayerEntry;
use crate::ConfigLayerSource;
use crate::ConfigLayerStack;
use crate::ConfigRequirementsToml;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_absolute_path::test_support::PathBufExt;
use codex_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::SkillConfigPathIdentity;
use super::SkillConfigRule;
use super::SkillConfigRuleSelector;
use super::SkillConfigRules;
use super::bundled_skills_enabled_from_stack;
use super::skill_config_rules_from_stack;

fn user_layer(codex_home: &TempDir, config: &str) -> ConfigLayerEntry {
    let config_path = AbsolutePathBuf::try_from(codex_home.path().join(CONFIG_TOML_FILE))
        .expect("absolute config path");
    ConfigLayerEntry::new(
        ConfigLayerSource::User {
            file: config_path,
            profile: None,
        },
        toml::from_str(config).expect("valid user config"),
    )
}

fn stack(codex_home: &TempDir, user: &str, session: &str) -> ConfigLayerStack {
    ConfigLayerStack::new(
        vec![
            user_layer(codex_home, user),
            ConfigLayerEntry::new(
                ConfigLayerSource::SessionFlags,
                toml::from_str(session).expect("valid session config"),
            ),
        ],
        Default::default(),
        ConfigRequirementsToml::default(),
    )
    .expect("valid config stack")
}

fn path_toggle_config(path: &std::path::Path, enabled: bool) -> String {
    let path = toml::Value::String(path.display().to_string());
    format!(
        r#"[[skills.config]]
path = {path}
enabled = {enabled}
"#
    )
}

#[test]
fn bundled_skills_follow_effective_configuration() {
    let codex_home = TempDir::new().expect("temp dir");

    assert!(bundled_skills_enabled_from_stack(&stack(
        &codex_home,
        "",
        ""
    )));
    assert!(!bundled_skills_enabled_from_stack(&stack(
        &codex_home,
        "[skills.bundled]\nenabled = false\n",
        ""
    )));
    assert!(bundled_skills_enabled_from_stack(&stack(
        &codex_home,
        "[skills.bundled]\nenabled = false\n",
        "[skills.bundled]\nenabled = true\n"
    )));
}

#[test]
fn malformed_bundled_skills_config_defaults_to_enabled() {
    let codex_home = TempDir::new().expect("temp dir");

    assert!(bundled_skills_enabled_from_stack(&stack(
        &codex_home,
        "[skills]\nbundled = 'invalid'\n",
        ""
    )));
}

#[test]
fn session_flags_can_reenable_user_disabled_path() {
    let codex_home = TempDir::new().expect("temp dir");
    let skill_path = codex_home.path().join("skills/demo/SKILL.md");

    assert_eq!(
        skill_config_rules_from_stack(
            &stack(
                &codex_home,
                &path_toggle_config(&skill_path, /*enabled*/ false),
                &path_toggle_config(&skill_path, /*enabled*/ true),
            ),
            SkillConfigPathIdentity::HostCanonical,
        ),
        SkillConfigRules {
            entries: vec![SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(PathUri::from_abs_path(&skill_path.abs())),
                enabled: true,
            }],
        }
    );
}

#[test]
fn session_flags_can_disable_user_enabled_path() {
    let codex_home = TempDir::new().expect("temp dir");
    let skill_path = codex_home.path().join("skills/demo/SKILL.md");

    assert_eq!(
        skill_config_rules_from_stack(
            &stack(
                &codex_home,
                &path_toggle_config(&skill_path, /*enabled*/ true),
                &path_toggle_config(&skill_path, /*enabled*/ false),
            ),
            SkillConfigPathIdentity::HostCanonical,
        ),
        SkillConfigRules {
            entries: vec![SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(PathUri::from_abs_path(&skill_path.abs())),
                enabled: false,
            }],
        }
    );
}

#[test]
fn preserves_name_selectors() {
    let codex_home = TempDir::new().expect("temp dir");

    assert_eq!(
        skill_config_rules_from_stack(
            &stack(
                &codex_home,
                r#"
[[skills.config]]
name = "github:yeet"
enabled = false
"#,
                "",
            ),
            SkillConfigPathIdentity::HostCanonical,
        ),
        SkillConfigRules {
            entries: vec![SkillConfigRule {
                selector: SkillConfigRuleSelector::Name("github:yeet".to_string()),
                enabled: false,
            }],
        }
    );
}

#[test]
fn preserves_order_across_path_and_name_selectors() {
    let codex_home = TempDir::new().expect("temp dir");
    let skill_path = codex_home.path().join("skills/demo/SKILL.md");

    assert_eq!(
        skill_config_rules_from_stack(
            &stack(
                &codex_home,
                &path_toggle_config(&skill_path, /*enabled*/ false),
                r#"
[[skills.config]]
name = "github:yeet"
enabled = true
"#,
            ),
            SkillConfigPathIdentity::HostCanonical,
        ),
        SkillConfigRules {
            entries: vec![
                SkillConfigRule {
                    selector: SkillConfigRuleSelector::Path(PathUri::from_abs_path(
                        &skill_path.abs()
                    )),
                    enabled: false,
                },
                SkillConfigRule {
                    selector: SkillConfigRuleSelector::Name("github:yeet".to_string()),
                    enabled: true,
                },
            ],
        }
    );
}

// Merge-safety anchor: executor rules retain the configured alias while host rules use the canonical target.
#[cfg(unix)]
#[test]
fn layer_extraction_preserves_source_specific_path_identity_and_rule_order() {
    use std::os::unix::fs::symlink;

    let codex_home = TempDir::new().expect("temp dir");
    let root = codex_home
        .path()
        .canonicalize()
        .expect("canonical temp dir");
    let target_dir = root.join("actual/demo");
    std::fs::create_dir_all(&target_dir).expect("create skill directory");
    std::fs::write(target_dir.join("SKILL.md"), "skill").expect("write skill");
    symlink(root.join("actual"), root.join("alias")).expect("create skill directory symlink");

    let user_config = r#"
[[skills.config]]
path = "alias/demo/SKILL.md"
enabled = true

[[skills.config]]
name = "demo"
enabled = false
"#;
    let session_config = r#"
[[skills.config]]
path = "actual/demo/SKILL.md"
enabled = true
"#;
    let resolve = |config: &str| {
        crate::loader::resolve_relative_paths_in_config_toml(
            toml::from_str(config).expect("valid config"),
            &root,
        )
        .expect("resolve layer paths")
    };
    let layers = ConfigLayerStack::new(
        vec![
            ConfigLayerEntry::new(
                ConfigLayerSource::User {
                    file: root.join(CONFIG_TOML_FILE).abs(),
                    profile: None,
                },
                resolve(user_config),
            ),
            ConfigLayerEntry::new(ConfigLayerSource::SessionFlags, resolve(session_config)),
        ],
        Default::default(),
        ConfigRequirementsToml::default(),
    )
    .expect("valid config stack");
    let alias = PathUri::from_abs_path(&root.join("alias/demo/SKILL.md").abs());
    let target = PathUri::from_abs_path(&target_dir.join("SKILL.md").canonicalize().unwrap().abs());

    let configured = skill_config_rules_from_stack(&layers, SkillConfigPathIdentity::Configured);
    assert!(configured.is_skill_enabled("other", [&alias]));
    assert!(!configured.is_skill_enabled("demo", [&alias]));
    assert!(configured.is_skill_enabled("demo", [&target]));
    assert!(configured.is_skill_enabled("demo", [&alias, &target]));

    let host = skill_config_rules_from_stack(&layers, SkillConfigPathIdentity::HostCanonical);
    assert!(host.is_skill_enabled("demo", [&target]));
    assert!(!host.is_skill_enabled("other", [&alias]));
    assert!(host.resolve_disabled_paths([("demo", &target)]).is_empty());
}

#[test]
fn path_rule_disables_selected_path() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = codex_home.path().join("disable-by-path/SKILL.md").abs();
    let rules = SkillConfigRules {
        entries: vec![SkillConfigRule {
            selector: SkillConfigRuleSelector::Path(PathUri::from_abs_path(&path)),
            enabled: false,
        }],
    };

    assert_eq!(
        rules.resolve_disabled_paths(std::iter::empty()),
        [PathUri::from_abs_path(&path)].into_iter().collect()
    );
}

// Merge-safety anchor: logical skills are opted in independently through ordered name and authorized source path rules.
#[test]
fn logical_skill_is_disabled_without_a_matching_rule() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = PathUri::from_abs_path(&codex_home.path().join("unmatched/SKILL.md").abs());
    let rules = SkillConfigRules {
        entries: vec![SkillConfigRule {
            selector: SkillConfigRuleSelector::Name("other".to_string()),
            enabled: true,
        }],
    };

    assert!(!SkillConfigRules::default().is_skill_enabled("demo", [&path]));
    assert!(!rules.is_skill_enabled("demo", [&path]));
}

#[test]
fn logical_pathless_skill_can_be_enabled_by_name() {
    let rules = SkillConfigRules {
        entries: vec![SkillConfigRule {
            selector: SkillConfigRuleSelector::Name("cloud-skill".to_string()),
            enabled: true,
        }],
    };

    assert!(rules.is_skill_enabled("cloud-skill", []));
    assert!(!rules.is_skill_enabled("other", []));
}

#[test]
fn logical_skill_can_be_enabled_by_any_matching_source_path() {
    let codex_home = TempDir::new().expect("temp dir");
    let first = PathUri::from_abs_path(&codex_home.path().join("first/SKILL.md").abs());
    let second = PathUri::from_abs_path(&codex_home.path().join("second/SKILL.md").abs());
    let rules = SkillConfigRules {
        entries: vec![SkillConfigRule {
            selector: SkillConfigRuleSelector::Path(second.clone()),
            enabled: true,
        }],
    };

    assert!(!rules.is_skill_enabled("demo", [&first]));
    assert!(rules.is_skill_enabled("demo", [&first, &second]));
}

#[test]
fn logical_skill_uses_a_foreign_source_uri_without_host_resolution() {
    let path = PathUri::parse("file:///C:/skills/demo/SKILL.md").expect("valid source URI");
    let rules = SkillConfigRules {
        entries: vec![SkillConfigRule {
            selector: SkillConfigRuleSelector::Path(path.clone()),
            enabled: true,
        }],
    };

    assert!(rules.is_skill_enabled("demo", [&path]));
}

#[test]
fn logical_skill_applies_path_rules_across_all_source_routes_in_order() {
    let codex_home = TempDir::new().expect("temp dir");
    let first = PathUri::from_abs_path(&codex_home.path().join("first/SKILL.md").abs());
    let second = PathUri::from_abs_path(&codex_home.path().join("second/SKILL.md").abs());
    let rules = SkillConfigRules {
        entries: vec![
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(first.clone()),
                enabled: true,
            },
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(second.clone()),
                enabled: false,
            },
        ],
    };

    assert!(rules.is_skill_enabled("demo", [&first]));
    assert!(!rules.is_skill_enabled("demo", [&first, &second]));
    assert!(!rules.is_skill_enabled("demo", [&second, &first]));
}

#[test]
fn logical_skill_later_name_rule_overrides_path_rule() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = PathUri::from_abs_path(&codex_home.path().join("demo/SKILL.md").abs());
    let mut rules = SkillConfigRules {
        entries: vec![
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(path.clone()),
                enabled: true,
            },
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Name("demo".to_string()),
                enabled: false,
            },
        ],
    };

    assert!(!rules.is_skill_enabled("demo", [&path]));
    assert!(rules.is_skill_enabled("other", [&path]));

    rules.entries[0].enabled = false;
    rules.entries[1].enabled = true;
    assert!(rules.is_skill_enabled("demo", [&path]));
    assert!(!rules.is_skill_enabled("other", [&path]));
}

#[test]
fn logical_skill_later_path_rule_overrides_name_rule() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = PathUri::from_abs_path(&codex_home.path().join("demo/SKILL.md").abs());
    let mut rules = SkillConfigRules {
        entries: vec![
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Name("demo".to_string()),
                enabled: false,
            },
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(path.clone()),
                enabled: true,
            },
        ],
    };

    assert!(rules.is_skill_enabled("demo", [&path]));
    assert!(!rules.is_skill_enabled("demo", []));

    rules.entries[0].enabled = true;
    rules.entries[1].enabled = false;
    assert!(!rules.is_skill_enabled("demo", [&path]));
    assert!(rules.is_skill_enabled("demo", []));
}

#[test]
fn logical_skills_with_a_shared_path_have_independent_name_rules() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = PathUri::from_abs_path(&codex_home.path().join("shared/SKILL.md").abs());
    let rules = SkillConfigRules {
        entries: vec![SkillConfigRule {
            selector: SkillConfigRuleSelector::Name("first".to_string()),
            enabled: true,
        }],
    };

    assert!(rules.is_skill_enabled("first", [&path]));
    assert!(!rules.is_skill_enabled("second", [&path]));
}

// Merge-safety anchor: discovered skills require explicit opt-in.
#[test]
fn discovered_skills_are_disabled_without_a_matching_rule() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = PathUri::from_abs_path(&codex_home.path().join("unmatched/SKILL.md").abs());

    assert_eq!(
        SkillConfigRules::default().resolve_disabled_paths([("demo", &path)]),
        [path.clone()].into_iter().collect()
    );
}

#[test]
fn explicit_path_and_name_rules_enable_matching_skills() {
    let codex_home = TempDir::new().expect("temp dir");
    let root = codex_home.path().join("enabled");
    let by_path = PathUri::from_abs_path(&root.join("path/SKILL.md").abs());
    let by_name = PathUri::from_abs_path(&root.join("name/SKILL.md").abs());
    let unmatched = PathUri::from_abs_path(&root.join("unmatched/SKILL.md").abs());
    let rules = SkillConfigRules {
        entries: vec![
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(by_path.clone()),
                enabled: true,
            },
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Name("name".to_string()),
                enabled: true,
            },
        ],
    };

    assert_eq!(
        rules.resolve_disabled_paths([
            ("path", &by_path),
            ("name", &by_name),
            ("unmatched", &unmatched),
        ]),
        [unmatched.clone()].into_iter().collect()
    );
}

#[test]
fn later_name_rule_disables_path_enabled_skill() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = PathUri::from_abs_path(&codex_home.path().join("disable-by-name/SKILL.md").abs());
    let rules = SkillConfigRules {
        entries: vec![
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(path.clone()),
                enabled: true,
            },
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Name("demo".to_string()),
                enabled: false,
            },
        ],
    };

    assert_eq!(
        rules.resolve_disabled_paths([("demo", &path)]),
        [path.clone()].into_iter().collect()
    );
}

#[test]
fn later_name_rule_reenables_path_disabled_skill() {
    let codex_home = TempDir::new().expect("temp dir");
    let path = codex_home.path().join("reenable-by-name/SKILL.md").abs();
    let rules = SkillConfigRules {
        entries: vec![
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(PathUri::from_abs_path(&path)),
                enabled: false,
            },
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Name("demo".to_string()),
                enabled: true,
            },
        ],
    };

    assert_eq!(
        rules.resolve_disabled_paths([("demo", &PathUri::from_abs_path(&path))]),
        Default::default()
    );
}

#[test]
fn later_path_rule_reenables_one_skill_disabled_by_name() {
    let codex_home = TempDir::new().expect("temp dir");
    let root = codex_home.path().join("reenable-by-path");
    let first_path = root.join("first/SKILL.md").abs();
    let second_path = root.join("second/SKILL.md").abs();
    let rules = SkillConfigRules {
        entries: vec![
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Name("demo".to_string()),
                enabled: false,
            },
            SkillConfigRule {
                selector: SkillConfigRuleSelector::Path(PathUri::from_abs_path(&first_path)),
                enabled: true,
            },
        ],
    };

    assert_eq!(
        rules.resolve_disabled_paths([
            ("demo", &PathUri::from_abs_path(&first_path)),
            ("demo", &PathUri::from_abs_path(&second_path)),
        ]),
        [PathUri::from_abs_path(&second_path)].into_iter().collect()
    );
}
