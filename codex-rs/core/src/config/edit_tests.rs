use super::*;
use codex_config::types::AppToolApproval;
use codex_config::types::McpServerOAuthConfig;
use codex_config::types::McpServerToolConfig;
use codex_config::types::McpServerTransportConfig;
use codex_config::types::SessionPickerViewMode;
use codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::openai_models::ReasoningEffort;
use pretty_assertions::assert_eq;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use tempfile::tempdir;
use toml::Value as TomlValue;

#[test]
fn blocking_set_model_top_level() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetModel {
            model: Some("gpt-5.4".to_string()),
            effort: Some(ReasoningEffort::High),
        }],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"model = "gpt-5.4"
model_reasoning_effort = "high"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn set_service_tier_saves_default_as_default() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .set_service_tier(Some(SERVICE_TIER_DEFAULT_REQUEST_VALUE.to_string()))
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert_eq!(contents, "service_tier = \"default\"\n");
}

#[test]
fn set_service_tier_saves_priority_as_fast() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .set_service_tier(Some(ServiceTier::Fast.request_value().to_string()))
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert_eq!(contents, "service_tier = \"fast\"\n");
}

#[test]
fn set_service_tier_preserves_unknown_service_tier() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .set_service_tier(Some("experimental-tier-id".to_string()))
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert_eq!(contents, "service_tier = \"experimental-tier-id\"\n");
}

#[test]
fn builder_with_edits_applies_custom_paths() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .with_edits(vec![ConfigEdit::SetPath {
            segments: vec!["enabled".to_string()],
            value: value(true),
        }])
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert_eq!(contents, "enabled = true\n");
}

/// Toggling multi-agent v2 must preserve settings stored in its feature table.
#[test]
fn multi_agent_v2_feature_toggle_preserves_nested_configuration() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let config_path = codex_home.join(CONFIG_TOML_FILE);
    std::fs::write(
        &config_path,
        "[features.multi_agent_v2]\nenabled = true\nsubagent_usage_hint_text = \"Delegate carefully.\"\n",
    )
    .expect("write config");

    ConfigEditsBuilder::new(codex_home)
        .set_feature_enabled("multi_agent_v2", /*enabled*/ false)
        .apply_blocking()
        .expect("disable feature");
    let disabled: TomlValue =
        toml::from_str(&std::fs::read_to_string(&config_path).expect("read disabled config"))
            .expect("parse disabled config");
    assert_eq!(
        disabled,
        toml::from_str::<TomlValue>(
            "[features.multi_agent_v2]\nenabled = false\nsubagent_usage_hint_text = \"Delegate carefully.\"\n",
        )
        .expect("parse expected config")
    );

    ConfigEditsBuilder::new(codex_home)
        .set_feature_enabled("multi_agent_v2", /*enabled*/ true)
        .apply_blocking()
        .expect("enable feature");
    let enabled: TomlValue =
        toml::from_str(&std::fs::read_to_string(&config_path).expect("read enabled config"))
            .expect("parse enabled config");
    assert_eq!(
        enabled,
        toml::from_str::<TomlValue>(
            "[features.multi_agent_v2]\nenabled = true\nsubagent_usage_hint_text = \"Delegate carefully.\"\n",
        )
        .expect("parse expected config")
    );
}

#[test]
fn disabling_multi_agent_v2_rejects_subagent_instruction_file_without_writing() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let config_path = codex_home.join(CONFIG_TOML_FILE);
    let original =
        "[features.multi_agent_v2]\nenabled = true\nsubagent_instructions_file = \"child.md\"\n";
    std::fs::write(&config_path, original).expect("write config");

    let error = ConfigEditsBuilder::new(codex_home)
        .set_feature_enabled("multi_agent_v2", /*enabled*/ false)
        .apply_blocking()
        .expect_err("disabling MultiAgentV2 with subagent instructions must fail");

    assert_eq!(
        error.to_string(),
        "cannot disable features.multi_agent_v2 while features.multi_agent_v2.subagent_instructions_file is configured"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read unchanged config"),
        original
    );
}

#[test]
fn sleep_tool_feature_toggle_preserves_mode() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let config_path = codex_home.join(CONFIG_TOML_FILE);
    std::fs::write(
        &config_path,
        "[features.sleep_tool]\nmode = \"always_on\"\n",
    )
    .expect("write config");

    for enabled in [false, true] {
        ConfigEditsBuilder::new(codex_home)
            .set_feature_enabled("sleep_tool", enabled)
            .apply_blocking()
            .expect("toggle feature");
        let actual: TomlValue =
            toml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
                .expect("parse config");
        let expected: TomlValue = toml::from_str(&format!(
            "[features.sleep_tool]\nenabled = {enabled}\nmode = \"always_on\"\n",
        ))
        .expect("parse expected config");
        assert_eq!(actual, expected);
    }
}

#[test]
fn network_proxy_feature_toggle_preserves_credential_broker_configuration() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let config_path = codex_home.join(CONFIG_TOML_FILE);
    for (initial, disabled, enabled_again) in [
        (
            "[features]\nnetwork_proxy = true\n",
            "[features]\n",
            "[features]\nnetwork_proxy = true\n",
        ),
        (
            "[features.network_proxy]\nenabled = true\ncredential_broker = true\ndomains = { \"github.com\" = \"allow\" }\n",
            "[features.network_proxy]\nenabled = false\ncredential_broker = true\ndomains = { \"github.com\" = \"allow\" }\n",
            "[features.network_proxy]\nenabled = true\ncredential_broker = true\ndomains = { \"github.com\" = \"allow\" }\n",
        ),
        (
            "[features.network_proxy]\nenabled = true\ncredentials = { vendor = { env = [\"VENDOR_TOKEN\"] } }\n",
            "[features.network_proxy]\nenabled = false\ncredentials = { vendor = { env = [\"VENDOR_TOKEN\"] } }\n",
            "[features.network_proxy]\nenabled = true\ncredentials = { vendor = { env = [\"VENDOR_TOKEN\"] } }\n",
        ),
    ] {
        std::fs::write(&config_path, initial).expect("write config");
        for (enabled, expected) in [(false, disabled), (true, enabled_again)] {
            ConfigEditsBuilder::new(codex_home)
                .set_feature_enabled("network_proxy", enabled)
                .apply_blocking()
                .expect("toggle feature");
            let updated: TomlValue =
                toml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
                    .expect("parse config");
            assert_eq!(updated, toml::from_str::<TomlValue>(expected).unwrap());
        }
    }
}

/// Adding nested multi-agent settings must retain an existing legacy boolean toggle.
#[test]
fn multi_agent_v2_nested_edit_preserves_legacy_boolean_toggle() {
    for feature_path in ["features", "profiles.work.features"] {
        let tmp = tempdir().expect("tmpdir");
        let codex_home = tmp.path();
        let config_path = codex_home.join(CONFIG_TOML_FILE);
        std::fs::write(
            &config_path,
            format!("[{feature_path}]\nmulti_agent_v2 = true\n"),
        )
        .expect("write config");
        let mut feature_segments = feature_path
            .split('.')
            .map(str::to_string)
            .collect::<Vec<_>>();
        feature_segments.push("multi_agent_v2".to_string());
        let mut instruction_segments = feature_segments.clone();
        instruction_segments.push("subagent_usage_hint_text".to_string());

        ConfigEditsBuilder::new(codex_home)
            .with_edits([ConfigEdit::SetPath {
                segments: instruction_segments,
                value: value("Delegate carefully."),
            }])
            .apply_blocking()
            .expect("persist nested config");

        let updated: TomlValue =
            toml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
                .expect("parse config");
        assert_eq!(
            updated,
            toml::from_str::<TomlValue>(&format!(
                "[{feature_path}.multi_agent_v2]\nenabled = true\nsubagent_usage_hint_text = \"Delegate carefully.\"\n",
            ))
            .expect("parse expected config")
        );

        ConfigEditsBuilder::new(codex_home)
            .with_edits([ConfigEdit::SetPath {
                segments: feature_segments.clone(),
                value: value(false),
            }])
            .apply_blocking()
            .expect("disable feature");

        let disabled: TomlValue =
            toml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
                .expect("parse config");
        assert_eq!(
            disabled,
            toml::from_str::<TomlValue>(&format!(
                "[{feature_path}.multi_agent_v2]\nenabled = false\nsubagent_usage_hint_text = \"Delegate carefully.\"\n",
            ))
            .expect("parse expected config")
        );

        ConfigEditsBuilder::new(codex_home)
            .with_edits([ConfigEdit::ClearPath {
                segments: feature_segments,
            }])
            .apply_blocking()
            .expect("clear feature toggle");

        let cleared: TomlValue =
            toml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
                .expect("parse config");
        assert_eq!(
            feature_path
                .split('.')
                .try_fold(&cleared, |config, segment| config.get(segment))
                .and_then(|features| features.get("multi_agent_v2")),
            None
        );
    }
}

/// Toggling Computer Use must preserve settings stored in its feature table.
#[test]
fn computer_use_feature_toggle_preserves_nested_configuration() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let config_path = codex_home.join(CONFIG_TOML_FILE);
    std::fs::write(
        &config_path,
        "[features.computer_use]\nenabled = true\nxvfb = \"/usr/bin/Xvfb\"\n",
    )
    .expect("write config");

    ConfigEditsBuilder::new(codex_home)
        .set_feature_enabled("computer_use", /*enabled*/ false)
        .apply_blocking()
        .expect("disable feature");
    let disabled: TomlValue =
        toml::from_str(&std::fs::read_to_string(&config_path).expect("read disabled config"))
            .expect("parse disabled config");
    assert_eq!(
        disabled,
        toml::from_str::<TomlValue>(
            "[features.computer_use]\nenabled = false\nxvfb = \"/usr/bin/Xvfb\"\n",
        )
        .expect("parse expected config")
    );

    ConfigEditsBuilder::new(codex_home)
        .set_feature_enabled("computer_use", /*enabled*/ true)
        .apply_blocking()
        .expect("enable feature");
    let enabled: TomlValue =
        toml::from_str(&std::fs::read_to_string(&config_path).expect("read enabled config"))
            .expect("parse enabled config");
    assert_eq!(
        enabled,
        toml::from_str::<TomlValue>(
            "[features.computer_use]\nenabled = true\nxvfb = \"/usr/bin/Xvfb\"\n",
        )
        .expect("parse expected config")
    );
}

/// Adding nested Computer Use settings must retain an existing legacy boolean toggle.
#[test]
fn computer_use_nested_edit_preserves_legacy_boolean_toggle() {
    for feature_path in ["features", "profiles.work.features"] {
        let tmp = tempdir().expect("tmpdir");
        let codex_home = tmp.path();
        let config_path = codex_home.join(CONFIG_TOML_FILE);
        std::fs::write(
            &config_path,
            format!("[{feature_path}]\ncomputer_use = false\n"),
        )
        .expect("write config");

        let mut feature_segments = feature_path
            .split('.')
            .map(str::to_string)
            .collect::<Vec<_>>();
        feature_segments.push("computer_use".to_string());
        let mut xvfb_segments = feature_segments.clone();
        xvfb_segments.push("xvfb".to_string());

        ConfigEditsBuilder::new(codex_home)
            .with_edits([ConfigEdit::SetPath {
                segments: xvfb_segments,
                value: value("/usr/bin/Xvfb"),
            }])
            .apply_blocking()
            .expect("persist nested config");

        let updated: TomlValue =
            toml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
                .expect("parse config");
        assert_eq!(
            updated,
            toml::from_str::<TomlValue>(&format!(
                "[{feature_path}.computer_use]\nenabled = false\nxvfb = \"/usr/bin/Xvfb\"\n",
            ))
            .expect("parse expected config")
        );
    }
}

#[test]
fn session_picker_view_edit_writes_root_tui_setting() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .with_edits([session_picker_view_edit(SessionPickerViewMode::Dense)])
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[tui]
session_picker_view = "dense"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn keymap_binding_edit_writes_root_action_binding() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .with_edits([keymap_binding_edit("composer", "submit", "ctrl-enter")])
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[tui.keymap.composer]
submit = "ctrl-enter"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn keymap_bindings_edit_writes_single_binding_as_string() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .with_edits([keymap_bindings_edit(
            "composer",
            "submit",
            &["ctrl-enter".to_string()],
        )])
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[tui.keymap.composer]
submit = "ctrl-enter"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn keymap_bindings_edit_writes_multiple_bindings_as_array() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .with_edits([keymap_bindings_edit(
            "composer",
            "submit",
            &["enter".to_string(), "ctrl-enter".to_string()],
        )])
        .apply_blocking()
        .expect("persist");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let value: TomlValue = toml::from_str(&raw).expect("parse config");

    assert_eq!(
        value
            .get("tui")
            .and_then(|value| value.get("keymap"))
            .and_then(|value| value.get("composer"))
            .and_then(|value| value.get("submit"))
            .and_then(TomlValue::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(TomlValue::as_str)
                    .collect::<Vec<_>>()
            }),
        Some(vec!["enter", "ctrl-enter"])
    );
}

#[test]
fn keymap_binding_edit_replaces_existing_binding_without_touching_profile() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"profile = "team"

[tui.keymap.composer]
submit = "enter"

[profiles.team.tui.keymap.composer]
submit = "shift-enter"
"#,
    )
    .expect("seed config");

    ConfigEditsBuilder::new(codex_home)
        .with_edits([keymap_binding_edit("composer", "submit", "ctrl-enter")])
        .apply_blocking()
        .expect("persist");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let value: TomlValue = toml::from_str(&raw).expect("parse config");

    assert_eq!(
        value
            .get("tui")
            .and_then(|value| value.get("keymap"))
            .and_then(|value| value.get("composer"))
            .and_then(|value| value.get("submit"))
            .and_then(TomlValue::as_str),
        Some("ctrl-enter")
    );
    assert_eq!(
        value
            .get("profiles")
            .and_then(|value| value.get("team"))
            .and_then(|value| value.get("tui"))
            .and_then(|value| value.get("keymap"))
            .and_then(|value| value.get("composer"))
            .and_then(|value| value.get("submit"))
            .and_then(TomlValue::as_str),
        Some("shift-enter")
    );
}

#[test]
fn keymap_binding_clear_edit_removes_root_action_binding_without_touching_profile() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"profile = "team"

[tui.keymap.composer]
submit = "enter"

[profiles.team.tui.keymap.composer]
submit = "shift-enter"
"#,
    )
    .expect("seed config");

    ConfigEditsBuilder::new(codex_home)
        .with_edits([keymap_binding_clear_edit("composer", "submit")])
        .apply_blocking()
        .expect("persist");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let value: TomlValue = toml::from_str(&raw).expect("parse config");

    assert_eq!(
        value
            .get("tui")
            .and_then(|value| value.get("keymap"))
            .and_then(|value| value.get("composer"))
            .and_then(|value| value.get("submit")),
        None
    );
    assert_eq!(
        value
            .get("profiles")
            .and_then(|value| value.get("team"))
            .and_then(|value| value.get("tui"))
            .and_then(|value| value.get("keymap"))
            .and_then(|value| value.get("composer"))
            .and_then(|value| value.get("submit"))
            .and_then(TomlValue::as_str),
        Some("shift-enter")
    );
}

#[test]
fn set_model_availability_nux_count_writes_shown_count() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let shown_count = HashMap::from([("gpt-foo".to_string(), 4)]);

    ConfigEditsBuilder::new(codex_home)
        .set_model_availability_nux_count(&shown_count)
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[tui.model_availability_nux]
gpt-foo = 4
"#;
    assert_eq!(contents, expected);
}

#[test]
fn set_skill_config_writes_disabled_entry() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let main = "model = \"base\"\n";
    std::fs::write(codex_home.join(CONFIG_TOML_FILE), main).expect("seed main");

    ConfigEditsBuilder::new(codex_home)
        .with_edits([ConfigEdit::SetSkillConfig {
            path: PathBuf::from("/tmp/skills/demo/SKILL.md"),
            enabled: false,
        }])
        .apply_blocking()
        .expect("persist");

    let contents =
        std::fs::read_to_string(user_config_appendix_path(codex_home)).expect("read appendix");
    let expected = r#"[[skills.config]]
path = "/tmp/skills/demo/SKILL.md"
enabled = false
"#;
    assert_eq!(contents, expected);
    assert_eq!(
        std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

// Merge-safety anchor: enabling is persisted explicitly because omission leaves skills disabled.
#[test]
fn set_skill_config_writes_enabled_entry() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let main = r#"[[skills.config]]
path = "/tmp/skills/demo/SKILL.md"
enabled = false
"#;
    std::fs::write(codex_home.join(CONFIG_TOML_FILE), main).expect("seed config");

    ConfigEditsBuilder::new(codex_home)
        .with_edits([ConfigEdit::SetSkillConfig {
            path: PathBuf::from("/tmp/skills/demo/SKILL.md"),
            enabled: true,
        }])
        .apply_blocking()
        .expect("persist");

    let contents =
        std::fs::read_to_string(user_config_appendix_path(codex_home)).expect("read appendix");
    let expected = r#"[[skills.config]]
path = "/tmp/skills/demo/SKILL.md"
enabled = true
"#;
    assert_eq!(contents, expected);
    assert_eq!(
        std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

#[test]
fn set_skill_config_writes_name_selector_entry() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .with_edits([ConfigEdit::SetSkillConfigByName {
            name: "github:yeet".to_string(),
            enabled: false,
        }])
        .apply_blocking()
        .expect("persist");

    let contents =
        std::fs::read_to_string(user_config_appendix_path(codex_home)).expect("read appendix");
    let expected = r#"[[skills.config]]
name = "github:yeet"
enabled = false
"#;
    assert_eq!(contents, expected);
    assert!(!codex_home.join(CONFIG_TOML_FILE).exists());
}

#[test]
fn set_skill_config_writes_enabled_name_selector_entry() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .with_edits([ConfigEdit::SetSkillConfigByName {
            name: "github:yeet".to_string(),
            enabled: true,
        }])
        .apply_blocking()
        .expect("persist");

    let contents =
        std::fs::read_to_string(user_config_appendix_path(codex_home)).expect("read appendix");
    let expected = r#"[[skills.config]]
name = "github:yeet"
enabled = true
"#;
    assert_eq!(contents, expected);
    assert!(!codex_home.join(CONFIG_TOML_FILE).exists());
}

#[test]
fn set_skill_config_appends_after_other_rules_and_preserves_comments() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let main = "[[skills.config]]\nname = 'old'\nenabled = false\n";
    std::fs::write(codex_home.join(CONFIG_TOML_FILE), main).expect("seed main");
    let config_path = user_config_appendix_path(codex_home);
    std::fs::write(
        &config_path,
        r#"# config comment
[[skills.config]] # first header
path = "/tmp/skills/demo/SKILL.md" # first path
enabled = true # first state
extra = "keep first"

[[skills.config]]
name = "demo"
enabled = false # overlapping name

[[skills.config]] # last header
path = "/tmp/skills/demo/SKILL.md"
enabled = false # last state
extra = "keep last"

[[skills.config]]
name = "other"
enabled = true # other rule
"#,
    )
    .expect("seed config");

    ConfigEditsBuilder::new(codex_home)
        .with_edits([ConfigEdit::SetSkillConfig {
            path: PathBuf::from("/tmp/skills/demo/SKILL.md"),
            enabled: true,
        }])
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(&config_path).expect("read config");
    for comment in [
        "# config comment",
        "# first header",
        "# first path",
        "# first state",
        "# overlapping name",
        "# last header",
        "# last state",
        "# other rule",
        "extra = \"keep first\"",
        "extra = \"keep last\"",
    ] {
        assert!(contents.contains(comment), "missing {comment}: {contents}");
    }
    assert_eq!(
        skill_config_entries(&contents),
        [
            ("path:/tmp/skills/demo/SKILL.md".to_string(), true),
            ("name:demo".to_string(), false),
            ("path:/tmp/skills/demo/SKILL.md".to_string(), false),
            ("name:other".to_string(), true),
            ("path:/tmp/skills/demo/SKILL.md".to_string(), true),
        ]
    );

    ConfigEditsBuilder::new(codex_home)
        .with_edits([ConfigEdit::SetSkillConfig {
            path: PathBuf::from("/tmp/skills/demo/SKILL.md"),
            enabled: false,
        }])
        .apply_blocking()
        .expect("persist");
    let contents = std::fs::read_to_string(&config_path).expect("read config");
    assert_eq!(
        skill_config_entries(&contents),
        [
            ("path:/tmp/skills/demo/SKILL.md".to_string(), true),
            ("name:demo".to_string(), false),
            ("path:/tmp/skills/demo/SKILL.md".to_string(), false),
            ("name:other".to_string(), true),
            ("path:/tmp/skills/demo/SKILL.md".to_string(), false),
        ]
    );
    assert_eq!(
        std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

#[test]
fn set_skill_config_preserves_inline_array_rules_and_comments() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let main = "[[skills.config]]\nname = 'old'\nenabled = false\n";
    std::fs::write(codex_home.join(CONFIG_TOML_FILE), main).expect("seed main");
    let config_path = user_config_appendix_path(codex_home);
    std::fs::write(
        &config_path,
        r#"[skills]
config = [
    { name = "other", enabled = true }, # other rule
    { path = "/tmp/skills/demo/SKILL.md", enabled = false, extra = "first" }, # first rule
    { path = "/tmp/skills/demo/SKILL.md", enabled = false, extra = "last" }, # last rule
    { name = "demo", enabled = false }, # name rule
]
"#,
    )
    .expect("seed config");

    ConfigEditsBuilder::new(codex_home)
        .with_edits([ConfigEdit::SetSkillConfig {
            path: PathBuf::from("/tmp/skills/demo/SKILL.md"),
            enabled: true,
        }])
        .apply_blocking()
        .expect("persist");

    let contents = std::fs::read_to_string(&config_path).expect("read config");
    for preserved in [
        "# other rule",
        "# first rule",
        "# last rule",
        "# name rule",
        "extra = \"first\"",
        "extra = \"last\"",
    ] {
        assert!(
            contents.contains(preserved),
            "missing {preserved}: {contents}"
        );
    }
    assert!(
        contents.contains("extra = \"first\" }, # first rule"),
        "first rule comment moved: {contents}"
    );
    assert!(
        contents.contains("extra = \"last\" }, # last rule"),
        "last rule comment moved: {contents}"
    );
    assert!(
        contents.contains("name = \"demo\", enabled = false }, # name rule"),
        "final rule comment moved: {contents}"
    );
    assert_eq!(
        skill_config_entries(&contents),
        [
            ("name:other".to_string(), true),
            ("path:/tmp/skills/demo/SKILL.md".to_string(), false),
            ("path:/tmp/skills/demo/SKILL.md".to_string(), false),
            ("name:demo".to_string(), false),
            ("path:/tmp/skills/demo/SKILL.md".to_string(), true),
        ]
    );
    assert_eq!(
        std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

// Merge-safety anchor: relative document rules must not resolve against the writer process cwd.
#[cfg(unix)]
#[test]
fn set_skill_config_does_not_match_document_relative_path_against_process_cwd() {
    let tmp = tempdir().expect("tmpdir");
    let cwd = std::env::current_dir()
        .expect("process cwd")
        .canonicalize()
        .expect("canonical process cwd");
    let cwd_skill = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../skills/src/assets/samples/openai-docs/SKILL.md")
        .canonicalize()
        .expect("sample skill");
    let (shared, suffix) = cwd
        .ancestors()
        .find_map(|ancestor| {
            cwd_skill
                .strip_prefix(ancestor)
                .ok()
                .map(|path| (ancestor, path))
        })
        .expect("cwd and sample share a filesystem root");
    let depth = cwd
        .strip_prefix(shared)
        .expect("cwd is beneath root")
        .components()
        .count();
    let mut relative = PathBuf::new();
    for _ in 0..depth {
        relative.push("..");
    }
    relative.push(suffix);
    assert_eq!(cwd.join(&relative).canonicalize().unwrap(), cwd_skill);

    let mut config_home = tmp.path().to_path_buf();
    for _ in 0..=depth {
        config_home.push("nested");
    }
    std::fs::create_dir_all(&config_home).expect("config directory");
    let other_skill = config_home.join(&relative);
    std::fs::create_dir_all(other_skill.parent().expect("skill parent"))
        .expect("relative skill directory");
    std::fs::write(&other_skill, "other skill").expect("other skill");
    assert_ne!(other_skill.canonicalize().unwrap(), cwd_skill);
    let relative_text = relative.to_string_lossy().into_owned();
    let relative_toml = toml::Value::String(relative_text.clone());
    let main = "[[skills.config]]\nname = 'old'\nenabled = false\n";
    std::fs::write(config_home.join(CONFIG_TOML_FILE), main).expect("seed main");
    let config_path = user_config_appendix_path(&config_home);
    std::fs::write(
        &config_path,
        format!(
            "[[skills.config]] # existing rule\npath = {relative_toml} # document path\nenabled = false # existing choice\nextra = \"preserve\"\n"
        ),
    )
    .expect("seed config");

    ConfigEditsBuilder::new(&config_home)
        .with_edits([ConfigEdit::SetSkillConfig {
            path: cwd_skill.clone(),
            enabled: true,
        }])
        .apply_blocking()
        .expect("persist");
    let contents = std::fs::read_to_string(&config_path).expect("read config");
    for preserved in [
        "# existing rule",
        "# document path",
        "# existing choice",
        "extra = \"preserve\"",
    ] {
        assert!(
            contents.contains(preserved),
            "missing {preserved}: {contents}"
        );
    }
    assert_eq!(
        skill_config_entries(&contents),
        [
            (format!("path:{relative_text}"), false),
            (format!("path:{}", cwd_skill.display()), true),
        ]
    );
    assert_eq!(
        std::fs::read_to_string(config_home.join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

#[test]
fn set_skill_config_compares_path_spelling_literally() {
    let tmp = tempdir().expect("tmpdir");
    let main = "[[skills.config]]\nname = 'old'\nenabled = false\n";
    std::fs::write(tmp.path().join(CONFIG_TOML_FILE), main).expect("seed main");
    let config_path = user_config_appendix_path(tmp.path());
    std::fs::write(
        &config_path,
        "[[skills.config]]\npath = \"./skills/demo/SKILL.md\"\nenabled = false # retain\n",
    )
    .expect("seed config");

    ConfigEditsBuilder::new(tmp.path())
        .with_edits([ConfigEdit::SetSkillConfig {
            path: PathBuf::from("skills/demo/SKILL.md"),
            enabled: true,
        }])
        .apply_blocking()
        .expect("persist");
    let contents = std::fs::read_to_string(&config_path).expect("read config");
    assert!(contents.contains("enabled = false # retain"));
    assert_eq!(
        skill_config_entries(&contents),
        [
            ("path:./skills/demo/SKILL.md".to_string(), false),
            ("path:skills/demo/SKILL.md".to_string(), true),
        ]
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

fn skill_config_entries(contents: &str) -> Vec<(String, bool)> {
    let config: toml::Value = toml::from_str(contents).expect("valid config");
    config["skills"]["config"]
        .as_array()
        .expect("skill rules")
        .iter()
        .map(|entry| {
            let selector = if let Some(path) = entry.get("path").and_then(toml::Value::as_str) {
                format!("path:{path}")
            } else {
                let name = entry["name"].as_str().expect("name selector");
                format!("name:{name}")
            };
            (selector, entry["enabled"].as_bool().expect("enabled state"))
        })
        .collect()
}

#[test]
fn base_path_edits_use_their_single_owner() {
    let tmp = tempdir().expect("tmpdir");
    let home = tmp.path();
    let main_path = home.join(CONFIG_TOML_FILE);
    let appendix_path = user_config_appendix_path(home);
    let main = "[plugins.\"demo@market\"]\nenabled = false # old copy\n";
    std::fs::write(&main_path, main).expect("seed main");

    apply_blocking(
        home,
        &[ConfigEdit::SetPath {
            segments: ["plugins", "demo@market", "enabled"]
                .map(str::to_string)
                .to_vec(),
            value: value(true),
        }],
    )
    .expect("set plugin in appendix");
    let appendix: TomlValue =
        toml::from_str(&std::fs::read_to_string(&appendix_path).unwrap()).expect("parse appendix");
    assert_eq!(
        appendix["plugins"]["demo@market"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(std::fs::read_to_string(&main_path).unwrap(), main);

    apply_blocking(
        home,
        &[ConfigEdit::ClearPath {
            segments: ["plugins", "demo@market"].map(str::to_string).to_vec(),
        }],
    )
    .expect("clear plugin in appendix");
    let appendix: TomlValue =
        toml::from_str(&std::fs::read_to_string(&appendix_path).unwrap()).expect("parse appendix");
    assert!(
        appendix
            .get("plugins")
            .and_then(|plugins| plugins.get("demo@market"))
            .is_none()
    );
    assert_eq!(std::fs::read_to_string(&main_path).unwrap(), main);
}

#[test]
fn base_skill_collection_path_edits_target_the_appendix() {
    let tmp = tempdir().expect("tmpdir");
    let home = tmp.path();
    let main = "[[skills.config]]\nname = 'old'\nenabled = false\n";
    std::fs::write(home.join(CONFIG_TOML_FILE), main).unwrap();
    let segments = vec!["skills".to_string(), "config".to_string()];
    let rules = "[{ name = 'new', enabled = true }]"
        .parse::<toml_edit::Value>()
        .unwrap();
    apply_blocking(
        home,
        &[ConfigEdit::SetPath {
            segments: segments.clone(),
            value: TomlItem::Value(rules),
        }],
    )
    .expect("replace skill rules in appendix");
    let appendix = user_config_appendix_path(home);
    assert_eq!(
        skill_config_entries(&std::fs::read_to_string(&appendix).unwrap()),
        [("name:new".to_string(), true)]
    );
    apply_blocking(home, &[ConfigEdit::ClearPath { segments }])
        .expect("clear skill rules in appendix");
    let contents: TomlValue = toml::from_str(&std::fs::read_to_string(appendix).unwrap()).unwrap();
    assert!(
        contents
            .get("skills")
            .and_then(|skills| skills.get("config"))
            .is_none()
    );
    assert_eq!(
        std::fs::read_to_string(home.join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

#[test]
fn global_only_base_edits_do_not_initialize_the_appendix() {
    let tmp = tempdir().expect("tmpdir");
    let home = tmp.path();
    ConfigEditsBuilder::new(home)
        .with_edits([
            ConfigEdit::SetPath {
                segments: ["skills", "include_instructions"]
                    .map(str::to_string)
                    .to_vec(),
                value: value(false),
            },
            ConfigEdit::SetPath {
                segments: ["plugins", "_default", "enabled"]
                    .map(str::to_string)
                    .to_vec(),
                value: value(true),
            },
        ])
        .apply_blocking()
        .expect("persist globals");
    let main: TomlValue =
        toml::from_str(&std::fs::read_to_string(home.join(CONFIG_TOML_FILE)).unwrap())
            .expect("parse main");
    assert_eq!(
        main["skills"]["include_instructions"].as_bool(),
        Some(false)
    );
    assert_eq!(main["plugins"]["_default"]["enabled"].as_bool(), Some(true));
    assert!(!user_config_appendix_path(home).exists());
}

#[test]
fn mixed_base_edits_are_rejected_before_initialization_or_writes() {
    for with_appendix in [false, true] {
        let tmp = tempdir().expect("tmpdir");
        let home = tmp.path();
        let main_path = home.join(CONFIG_TOML_FILE);
        let appendix_path = user_config_appendix_path(home);
        let main = "model = 'original'\n";
        let appendix = "[plugins.demo]\nenabled = false\n";
        std::fs::write(&main_path, main).unwrap();
        if with_appendix {
            std::fs::write(&appendix_path, appendix).unwrap();
        }
        let batches = [
            vec![
                ConfigEdit::SetSkillConfigByName {
                    name: "demo".to_string(),
                    enabled: true,
                },
                ConfigEdit::SetModel {
                    model: Some("new".to_string()),
                    effort: None,
                },
            ],
            vec![
                ConfigEdit::SetPath {
                    segments: vec![
                        "plugins".to_string(),
                        "_default".to_string(),
                        "enabled".to_string(),
                    ],
                    value: value(true),
                },
                ConfigEdit::ClearPath {
                    segments: vec!["plugins".to_string(), "demo".to_string()],
                },
            ],
            vec![ConfigEdit::ClearPath {
                segments: vec!["skills".to_string()],
            }],
            vec![ConfigEdit::SetPath {
                segments: vec!["skills".to_string()],
                value: TomlItem::Table(TomlTable::new()),
            }],
            vec![ConfigEdit::ClearPath {
                segments: vec!["plugins".to_string()],
            }],
            vec![ConfigEdit::SetPath {
                segments: vec!["plugins".to_string()],
                value: TomlItem::Table(TomlTable::new()),
            }],
        ];
        for edits in batches {
            let error = apply_blocking(home, &edits).expect_err("mixed owners must fail");
            assert!(error.to_string().contains("single physical owner"));
            assert_eq!(std::fs::read_to_string(&main_path).unwrap(), main);
            if with_appendix {
                assert_eq!(std::fs::read_to_string(&appendix_path).unwrap(), appendix);
            } else {
                assert!(!appendix_path.exists());
            }
        }
    }
}

#[test]
fn base_skill_edit_preserves_initializer_appendix_error() {
    let tmp = tempdir().expect("tmpdir");
    let home = tmp.path();
    let appendix_path = user_config_appendix_path(home);
    let malformed = "[[skills.config]]\nname = 'bad'\nenabled = 'not a boolean'\n";
    std::fs::write(&appendix_path, malformed).unwrap();
    let error = apply_blocking(
        home,
        &[ConfigEdit::SetSkillConfigByName {
            name: "demo".to_string(),
            enabled: true,
        }],
    )
    .expect_err("invalid appendix must fail");
    let error = error
        .downcast_ref::<std::io::Error>()
        .expect("initializer IO error");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(codex_config::loader::is_user_config_appendix_error(error));
    assert_eq!(std::fs::read_to_string(appendix_path).unwrap(), malformed);
    assert!(!home.join(CONFIG_TOML_FILE).exists());
}

#[cfg(unix)]
#[test]
fn base_skill_edit_preserves_the_appendix_symlink() {
    let tmp = tempdir().expect("tmpdir");
    let home = tmp.path();
    let main = "[[skills.config]]\nname = 'old'\nenabled = false\n";
    std::fs::write(home.join(CONFIG_TOML_FILE), main).unwrap();
    let target = home.join("linked-appendix.toml");
    std::fs::write(
        &target,
        "[[skills.config]]\nname = 'demo'\nenabled = false # keep\n",
    )
    .unwrap();
    let appendix = user_config_appendix_path(home);
    symlink(&target, &appendix).unwrap();

    apply_blocking(
        home,
        &[ConfigEdit::SetSkillConfigByName {
            name: "demo".to_string(),
            enabled: true,
        }],
    )
    .expect("persist through appendix link");
    assert!(
        std::fs::symlink_metadata(&appendix)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        std::fs::read_to_string(&target)
            .unwrap()
            .contains("enabled = true # keep")
    );
    assert_eq!(
        std::fs::read_to_string(home.join(CONFIG_TOML_FILE)).unwrap(),
        main
    );
}

#[cfg(unix)]
#[test]
fn base_writes_reject_aliased_main_and_appendix_targets() {
    for alias in [
        "appendix-to-main",
        "main-to-appendix",
        "shared-target",
        "aliased-parent",
    ] {
        let tmp = tempdir().expect("tmpdir");
        let home = tmp.path();
        let main = home.join(CONFIG_TOML_FILE);
        let appendix = user_config_appendix_path(home);
        let shared = home.join("shared.toml");
        let contents = "[[skills.config]]\nname = 'demo'\nenabled = false\n";
        match alias {
            "appendix-to-main" => {
                std::fs::write(&main, contents).unwrap();
                symlink(&main, &appendix).unwrap();
            }
            "main-to-appendix" => {
                std::fs::write(&appendix, contents).unwrap();
                symlink(&appendix, &main).unwrap();
            }
            "shared-target" => {
                std::fs::write(&shared, contents).unwrap();
                symlink(&shared, &main).unwrap();
                symlink(&shared, &appendix).unwrap();
            }
            "aliased-parent" => {
                std::fs::write(&main, contents).unwrap();
                let directory_alias = home.join("directory-alias");
                symlink(home, &directory_alias).unwrap();
                symlink(directory_alias.join(CONFIG_TOML_FILE), &appendix).unwrap();
            }
            _ => unreachable!(),
        }
        let main_link = std::fs::read_link(&main).ok();
        let appendix_link = std::fs::read_link(&appendix).ok();
        for edit in [
            ConfigEdit::SetSkillConfigByName {
                name: "demo".to_string(),
                enabled: true,
            },
            ConfigEdit::SetModel {
                model: Some("new".to_string()),
                effort: None,
            },
        ] {
            let error = apply_blocking(home, &[edit]).expect_err("alias must fail");
            let error = error
                .downcast_ref::<std::io::Error>()
                .expect("owner IO error");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{alias}");
            assert_eq!(std::fs::read_to_string(&main).unwrap(), contents, "{alias}");
            assert_eq!(
                std::fs::read_to_string(&appendix).unwrap(),
                contents,
                "{alias}"
            );
            assert_eq!(std::fs::read_link(&main).ok(), main_link, "{alias}");
            assert_eq!(std::fs::read_link(&appendix).ok(), appendix_link, "{alias}");
        }
    }
}

#[cfg(unix)]
#[test]
fn base_skill_edit_rejects_dangling_main_symlink() {
    let tmp = tempdir().expect("tmpdir");
    let home = tmp.path();
    let main = home.join(CONFIG_TOML_FILE);
    symlink(home.join("missing"), &main).unwrap();
    let error = apply_blocking(
        home,
        &[ConfigEdit::SetSkillConfigByName {
            name: "demo".to_string(),
            enabled: true,
        }],
    )
    .expect_err("dangling main must fail");
    let error = error
        .downcast_ref::<std::io::Error>()
        .expect("initializer IO error");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(!codex_config::loader::is_user_config_appendix_error(error));
    assert!(
        std::fs::symlink_metadata(&main)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!user_config_appendix_path(home).exists());
}

#[test]
fn exact_path_builder_does_not_infer_base_ownership_from_filename() {
    let tmp = tempdir().expect("tmpdir");
    let path = tmp.path().join(CONFIG_TOML_FILE);
    ConfigEditsBuilder::for_config_path(&path)
        .with_edits([
            ConfigEdit::SetModel {
                model: Some("selected".to_string()),
                effort: None,
            },
            ConfigEdit::SetSkillConfigByName {
                name: "demo".to_string(),
                enabled: true,
            },
        ])
        .apply_blocking()
        .expect("physical edits");
    let config: TomlValue = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(config["model"].as_str(), Some("selected"));
    assert_eq!(
        config["skills"]["config"][0]["enabled"].as_bool(),
        Some(true)
    );
    assert!(!user_config_appendix_path(tmp.path()).exists());
}

#[tokio::test]
async fn for_config_routes_base_edits_but_keeps_profile_edits_in_one_file() -> anyhow::Result<()> {
    use crate::config::ConfigBuilder;
    use crate::config::LoaderOverrides;
    use codex_utils_absolute_path::AbsolutePathBuf;

    let tmp = tempdir()?;
    let home = tmp.path();
    let base_path = home.join(CONFIG_TOML_FILE);
    let base = "model = 'base'\n[[skills.config]]\nname = 'old'\nenabled = false\n";
    std::fs::write(&base_path, base)?;
    let config = ConfigBuilder::without_managed_config_for_tests()
        .codex_home(home.to_path_buf())
        .build()
        .await?;
    ConfigEditsBuilder::for_config(&config)
        .with_edits([ConfigEdit::SetSkillConfigByName {
            name: "base-skill".to_string(),
            enabled: true,
        }])
        .apply()
        .await?;
    let appendix_path = user_config_appendix_path(home);
    let appendix = std::fs::read_to_string(&appendix_path)?;
    assert_eq!(
        skill_config_entries(&appendix),
        [
            ("name:old".to_string(), false),
            ("name:base-skill".to_string(), true)
        ]
    );
    assert_eq!(std::fs::read_to_string(&base_path)?, base);

    let profile_path = home.join("work.config.toml");
    std::fs::write(&profile_path, "model = 'profile'\n")?;
    let config = ConfigBuilder::without_managed_config_for_tests()
        .codex_home(home.to_path_buf())
        .loader_overrides(LoaderOverrides {
            user_config_path: Some(AbsolutePathBuf::from_absolute_path(&profile_path)?),
            user_config_profile: Some("work".parse().expect("profile name")),
            ..LoaderOverrides::without_managed_config_for_tests()
        })
        .build()
        .await?;
    ConfigEditsBuilder::for_config(&config)
        .with_edits([
            ConfigEdit::SetModel {
                model: Some("new-profile".to_string()),
                effort: None,
            },
            ConfigEdit::SetSkillConfigByName {
                name: "profile-skill".to_string(),
                enabled: true,
            },
        ])
        .apply()
        .await?;
    let profile: TomlValue = toml::from_str(&std::fs::read_to_string(profile_path)?)?;
    assert_eq!(profile["model"].as_str(), Some("new-profile"));
    assert_eq!(
        profile["skills"]["config"][0]["name"].as_str(),
        Some("profile-skill")
    );
    assert_eq!(std::fs::read_to_string(base_path)?, base);
    assert_eq!(std::fs::read_to_string(appendix_path)?, appendix);
    Ok(())
}

#[test]
fn blocking_set_model_ignores_inline_legacy_profile_contents() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    // Seed with inline tables for profiles to simulate common user config.
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"profile = "fast"

profiles = { fast = { model = "gpt-4o", sandbox_mode = "strict" } }
"#,
    )
    .expect("seed");

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetModel {
            model: Some("o4-mini".to_string()),
            effort: None,
        }],
    )
    .expect("persist");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let value: TomlValue = toml::from_str(&raw).expect("parse config");

    assert_eq!(
        value.get("model").and_then(TomlValue::as_str),
        Some("o4-mini")
    );

    // Legacy profile values stay untouched when root settings are updated.
    let profiles_tbl = value
        .get("profiles")
        .and_then(|v| v.as_table())
        .expect("profiles table");
    let fast_tbl = profiles_tbl
        .get("fast")
        .and_then(|v| v.as_table())
        .expect("fast table");
    assert_eq!(
        fast_tbl.get("sandbox_mode").and_then(|v| v.as_str()),
        Some("strict")
    );
    assert_eq!(
        fast_tbl.get("model").and_then(|v| v.as_str()),
        Some("gpt-4o")
    );
}

#[cfg(unix)]
#[test]
fn blocking_set_model_writes_through_symlink_chain() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let target_dir = tempdir().expect("target dir");
    let target_path = target_dir.path().join(CONFIG_TOML_FILE);
    let link_path = codex_home.join("config-link.toml");
    let config_path = codex_home.join(CONFIG_TOML_FILE);

    symlink(&target_path, &link_path).expect("symlink link");
    symlink("config-link.toml", &config_path).expect("symlink config");

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetModel {
            model: Some("gpt-5.4".to_string()),
            effort: Some(ReasoningEffort::High),
        }],
    )
    .expect("persist");

    let meta = std::fs::symlink_metadata(&config_path).expect("config metadata");
    assert!(meta.file_type().is_symlink());

    let contents = std::fs::read_to_string(&target_path).expect("read target");
    let expected = r#"model = "gpt-5.4"
model_reasoning_effort = "high"
"#;
    assert_eq!(contents, expected);
}

#[cfg(unix)]
#[test]
fn blocking_set_model_replaces_symlink_on_cycle() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let link_a = codex_home.join("a.toml");
    let link_b = codex_home.join("b.toml");
    let config_path = codex_home.join(CONFIG_TOML_FILE);

    symlink("b.toml", &link_a).expect("symlink a");
    symlink("a.toml", &link_b).expect("symlink b");
    symlink("a.toml", &config_path).expect("symlink config");

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetModel {
            model: Some("gpt-5.4".to_string()),
            effort: None,
        }],
    )
    .expect("persist");

    let meta = std::fs::symlink_metadata(&config_path).expect("config metadata");
    assert!(!meta.file_type().is_symlink());

    let contents = std::fs::read_to_string(&config_path).expect("read config");
    let expected = r#"model = "gpt-5.4"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn batch_write_table_upsert_preserves_inline_comments() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let original = r#"approval_policy = "never"

[mcp_servers.linear]
name = "linear"
# ok
url = "https://linear.example"

[mcp_servers.linear.http_headers]
foo = "bar"

[sandbox_workspace_write]
# ok 3
network_access = false
"#;
    std::fs::write(codex_home.join(CONFIG_TOML_FILE), original).expect("seed config");

    apply_blocking(
        codex_home,
        &[
            ConfigEdit::SetPath {
                segments: vec![
                    "mcp_servers".to_string(),
                    "linear".to_string(),
                    "url".to_string(),
                ],
                value: value("https://linear.example/v2"),
            },
            ConfigEdit::SetPath {
                segments: vec![
                    "sandbox_workspace_write".to_string(),
                    "network_access".to_string(),
                ],
                value: value(true),
            },
        ],
    )
    .expect("apply");

    let updated = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"approval_policy = "never"

[mcp_servers.linear]
name = "linear"
# ok
url = "https://linear.example/v2"

[mcp_servers.linear.http_headers]
foo = "bar"

[sandbox_workspace_write]
# ok 3
network_access = true
"#;
    assert_eq!(updated, expected);
}

#[test]
fn blocking_clear_model_does_not_follow_legacy_active_profile() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"profile = "fast"

profiles = { fast = { model = "gpt-4o", sandbox_mode = "strict" } }
"#,
    )
    .expect("seed");

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetModel {
            model: None,
            effort: Some(ReasoningEffort::High),
        }],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"profile = "fast"

profiles = { fast = { model = "gpt-4o", sandbox_mode = "strict" } }
model_reasoning_effort = "high"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_model_does_not_follow_legacy_active_profile() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"profile = "team"

[profiles.team]
model_reasoning_effort = "low"
"#,
    )
    .expect("seed");

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetModel {
            model: Some("o5-preview".to_string()),
            effort: Some(ReasoningEffort::Minimal),
        }],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"profile = "team"
model = "o5-preview"
model_reasoning_effort = "minimal"

[profiles.team]
model_reasoning_effort = "low"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_hide_full_access_warning_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"# Global comment

[notice]
# keep me
existing = "value"
"#,
    )
    .expect("seed");

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetNoticeHideFullAccessWarning(true)],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"# Global comment

[notice]
# keep me
existing = "value"
hide_full_access_warning = true
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_hide_rate_limit_model_nudge_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetNoticeHideRateLimitModelNudge(true)],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"
hide_rate_limit_model_nudge = true
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_hide_gpt5_1_migration_prompt_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");
    apply_blocking(
        codex_home,
        &[ConfigEdit::SetNoticeHideModelMigrationPrompt(
            "hide_gpt5_1_migration_prompt".to_string(),
            true,
        )],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"
hide_gpt5_1_migration_prompt = true
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_hide_gpt_5_1_codex_max_migration_prompt_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");
    apply_blocking(
        codex_home,
        &[ConfigEdit::SetNoticeHideModelMigrationPrompt(
            "hide_gpt-5.1-codex-max_migration_prompt".to_string(),
            true,
        )],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"
"hide_gpt-5.1-codex-max_migration_prompt" = true
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_record_model_migration_seen_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");
    apply_blocking(
        codex_home,
        &[ConfigEdit::RecordModelMigrationSeen {
            from: "gpt-5.2".to_string(),
            to: "gpt-5.4".to_string(),
        }],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"

[notice.model_migrations]
"gpt-5.2" = "gpt-5.4"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_hide_external_config_migration_prompt_home_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");
    apply_blocking(
        codex_home,
        &[ConfigEdit::SetNoticeHideExternalConfigMigrationPromptHome(
            true,
        )],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"

[notice.external_config_migration_prompts]
home = true
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_hide_external_config_migration_prompt_project_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");
    apply_blocking(
        codex_home,
        &[
            ConfigEdit::SetNoticeHideExternalConfigMigrationPromptProject(
                "/Users/alexsong/code/skills".to_string(),
                true,
            ),
        ],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"

[notice.external_config_migration_prompts.projects]
"/Users/alexsong/code/skills" = true
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_external_config_migration_prompt_home_last_prompted_at_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");
    apply_blocking(
        codex_home,
        &[ConfigEdit::SetNoticeExternalConfigMigrationPromptHomeLastPromptedAt(1_760_000_000)],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"

[notice.external_config_migration_prompts]
home_last_prompted_at = 1760000000
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_set_external_config_migration_prompt_project_last_prompted_at_preserves_table() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[notice]
existing = "value"
"#,
    )
    .expect("seed");
    apply_blocking(
        codex_home,
        &[
            ConfigEdit::SetNoticeExternalConfigMigrationPromptProjectLastPromptedAt(
                "/Users/alexsong/code/skills".to_string(),
                1_760_000_000,
            ),
        ],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[notice]
existing = "value"

[notice.external_config_migration_prompts.project_last_prompted_at]
"/Users/alexsong/code/skills" = 1760000000
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_replace_mcp_servers_round_trips() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    let mut servers = BTreeMap::new();
    servers.insert(
        "ema".to_string(),
        serde_json::from_value(serde_json::json!({
            "url": "https://ema.example/mcp", "auth": "ema_auth", "scopes": ["tools"],
            "oauth_resource": "https://ema.example",
            "oauth": {
                "client_id": "resource-client",
                "client_secret": "test-ema-secret",
                "token_endpoint_auth_method": "client_secret_post",
                "authorization_server_issuer": "https://as.example"
            }
        }))
        .expect("EMA server"),
    );
    servers.insert(
        "stdio".to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::Stdio {
                command: "cmd".to_string(),
                args: vec!["--flag".to_string()],
                env: Some(
                    [
                        ("B".to_string(), "2".to_string()),
                        ("A".to_string(), "1".to_string()),
                    ]
                    .into_iter()
                    .collect(),
                ),
                env_vars: vec!["FOO".into()],
                cwd: None,
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: true,
            required: false,
            startup_readiness: Default::default(),
            supports_parallel_tool_calls: true,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            startup_timeout_sec: None,
            tool_timeout_sec: None,
            default_tools_approval_mode: None,
            enabled_tools: Some(vec!["one".to_string(), "two".to_string()]),
            disabled_tools: None,
            scopes: None,
            oauth: None,
            oauth_resource: None,
            tools: HashMap::new(),
        },
    );

    servers.insert(
        "http".to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::StreamableHttp {
                url: "https://example.com".to_string(),
                bearer_token_env_var: Some("TOKEN".to_string()),
                http_headers: Some(
                    [("Z-Header".to_string(), "z".to_string())]
                        .into_iter()
                        .collect(),
                ),
                env_http_headers: None,
                http_headers_helper: Some("auth-cli headers".to_string()),
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: false,
            required: false,
            startup_readiness: Default::default(),
            supports_parallel_tool_calls: false,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            startup_timeout_sec: Some(std::time::Duration::from_secs(5)),
            tool_timeout_sec: None,
            default_tools_approval_mode: None,
            enabled_tools: None,
            disabled_tools: Some(vec!["forbidden".to_string()]),
            scopes: None,
            oauth: Some(McpServerOAuthConfig {
                client_id: Some("eci-prd-pub-codex-123".to_string()),
                client_secret: Some("test-client-secret".into()),
                callback_url: Some("http://127.0.0.1/callback/example".to_string()),
                callback_port: Some(9876),
                ..Default::default()
            }),
            oauth_resource: Some("https://resource.example.com".to_string()),
            tools: HashMap::new(),
        },
    );

    apply_blocking(
        codex_home,
        &[ConfigEdit::ReplaceMcpServers(servers.clone())],
    )
    .expect("persist");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = "\
[mcp_servers.ema]
url = \"https://ema.example/mcp\"
auth = \"ema_auth\"
scopes = [\"tools\"]
oauth_resource = \"https://ema.example\"

[mcp_servers.ema.oauth]
client_id = \"resource-client\"
client_secret = \"test-ema-secret\"
token_endpoint_auth_method = \"client_secret_post\"
authorization_server_issuer = \"https://as.example\"

[mcp_servers.http]
url = \"https://example.com\"
bearer_token_env_var = \"TOKEN\"
http_headers_helper = \"auth-cli headers\"
enabled = false
startup_timeout_sec = 5.0
disabled_tools = [\"forbidden\"]
oauth_resource = \"https://resource.example.com\"

[mcp_servers.http.http_headers]
Z-Header = \"z\"

[mcp_servers.http.oauth]
client_id = \"eci-prd-pub-codex-123\"
client_secret = \"test-client-secret\"
callback_url = \"http://127.0.0.1/callback/example\"
callback_port = 9876

[mcp_servers.stdio]
command = \"cmd\"
args = [\"--flag\"]
env_vars = [\"FOO\"]
supports_parallel_tool_calls = true
enabled_tools = [\"one\", \"two\"]

[mcp_servers.stdio.env]
A = \"1\"
B = \"2\"
";
    assert_eq!(raw, expected);
}

#[test_case::test_case(30_000; "positive limit")]
#[test_case::test_case(usize::MAX; "largest native limit")]
fn blocking_replace_mcp_servers_serializes_tool_approval_overrides(output_token_limit: usize) {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    let mut servers = BTreeMap::new();
    servers.insert(
        "docs".to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::Stdio {
                command: "docs-server".to_string(),
                args: Vec::new(),
                env: None,
                env_vars: Vec::new(),
                cwd: None,
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: true,
            required: false,
            startup_readiness: Default::default(),
            supports_parallel_tool_calls: false,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            startup_timeout_sec: None,
            tool_timeout_sec: None,
            default_tools_approval_mode: Some(AppToolApproval::Prompt),
            enabled_tools: None,
            disabled_tools: None,
            scopes: None,
            oauth: None,
            oauth_resource: None,
            tools: HashMap::from([(
                "search".to_string(),
                McpServerToolConfig {
                    approval_mode: Some(AppToolApproval::Approve),
                    output_token_limit: std::num::NonZeroUsize::new(output_token_limit),
                },
            )]),
        },
    );

    let result = apply_blocking(codex_home, &[ConfigEdit::ReplaceMcpServers(servers)]);
    if i64::try_from(output_token_limit).is_err() {
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("output_token_limit exceeds the TOML integer range")
        );
        return;
    }
    result.expect("persist");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = format!(
        "\
[mcp_servers.docs]
command = \"docs-server\"
default_tools_approval_mode = \"prompt\"

[mcp_servers.docs.tools.search]
approval_mode = \"approve\"
output_token_limit = {output_token_limit}
"
    );
    assert_eq!(raw, expected);
}

#[test]
fn blocking_replace_mcp_servers_preserves_inline_comments() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[mcp_servers]
# keep me
foo = { command = "cmd" }
"#,
    )
    .expect("seed");

    let mut servers = BTreeMap::new();
    servers.insert(
        "foo".to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::Stdio {
                command: "cmd".to_string(),
                args: Vec::new(),
                env: None,
                env_vars: Vec::new(),
                cwd: None,
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: true,
            required: false,
            startup_readiness: Default::default(),
            supports_parallel_tool_calls: false,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            startup_timeout_sec: None,
            tool_timeout_sec: None,
            default_tools_approval_mode: None,
            enabled_tools: None,
            disabled_tools: None,
            scopes: None,
            oauth: None,
            oauth_resource: None,
            tools: HashMap::new(),
        },
    );

    apply_blocking(codex_home, &[ConfigEdit::ReplaceMcpServers(servers)]).expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[mcp_servers]
# keep me
foo = { command = "cmd" }
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_replace_mcp_servers_preserves_inline_comment_suffix() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[mcp_servers]
foo = { command = "cmd" } # keep me
"#,
    )
    .expect("seed");

    let mut servers = BTreeMap::new();
    servers.insert(
        "foo".to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::Stdio {
                command: "cmd".to_string(),
                args: Vec::new(),
                env: None,
                env_vars: Vec::new(),
                cwd: None,
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: false,
            required: false,
            startup_readiness: Default::default(),
            supports_parallel_tool_calls: false,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            startup_timeout_sec: None,
            tool_timeout_sec: None,
            default_tools_approval_mode: None,
            enabled_tools: None,
            disabled_tools: None,
            scopes: None,
            oauth: None,
            oauth_resource: None,
            tools: HashMap::new(),
        },
    );

    apply_blocking(codex_home, &[ConfigEdit::ReplaceMcpServers(servers)]).expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[mcp_servers]
foo = { command = "cmd" , enabled = false } # keep me
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_replace_mcp_servers_preserves_inline_comment_after_removing_keys() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[mcp_servers]
foo = { command = "cmd", args = ["--flag"] } # keep me
"#,
    )
    .expect("seed");

    let mut servers = BTreeMap::new();
    servers.insert(
        "foo".to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::Stdio {
                command: "cmd".to_string(),
                args: Vec::new(),
                env: None,
                env_vars: Vec::new(),
                cwd: None,
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: true,
            required: false,
            startup_readiness: Default::default(),
            supports_parallel_tool_calls: false,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            startup_timeout_sec: None,
            tool_timeout_sec: None,
            default_tools_approval_mode: None,
            enabled_tools: None,
            disabled_tools: None,
            scopes: None,
            oauth: None,
            oauth_resource: None,
            tools: HashMap::new(),
        },
    );

    apply_blocking(codex_home, &[ConfigEdit::ReplaceMcpServers(servers)]).expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[mcp_servers]
foo = { command = "cmd"} # keep me
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_replace_mcp_servers_preserves_inline_comment_prefix_on_update() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        r#"[mcp_servers]
# keep me
foo = { command = "cmd" }
"#,
    )
    .expect("seed");

    let mut servers = BTreeMap::new();
    servers.insert(
        "foo".to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::Stdio {
                command: "cmd".to_string(),
                args: Vec::new(),
                env: None,
                env_vars: Vec::new(),
                cwd: None,
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: false,
            required: false,
            startup_readiness: Default::default(),
            supports_parallel_tool_calls: false,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            startup_timeout_sec: None,
            tool_timeout_sec: None,
            default_tools_approval_mode: None,
            enabled_tools: None,
            disabled_tools: None,
            scopes: None,
            oauth: None,
            oauth_resource: None,
            tools: HashMap::new(),
        },
    );

    apply_blocking(codex_home, &[ConfigEdit::ReplaceMcpServers(servers)]).expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"[mcp_servers]
# keep me
foo = { command = "cmd" , enabled = false }
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_clear_path_noop_when_missing() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    apply_blocking(
        codex_home,
        &[ConfigEdit::ClearPath {
            segments: vec!["missing".to_string()],
        }],
    )
    .expect("apply");

    assert!(
        !codex_home.join(CONFIG_TOML_FILE).exists(),
        "config.toml should not be created on noop"
    );
}

#[test]
fn blocking_notification_toggle_updates_boolean_and_preserves_custom_filters() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    let config_path = codex_home.join(CONFIG_TOML_FILE);

    apply_blocking(
        codex_home,
        &[ConfigEdit::SetTuiNotificationsEnabled { enabled: false }],
    )
    .expect("apply");
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        "[tui]\nnotifications = false\n"
    );

    let custom_filters = "[tui]\nnotifications = [\"approval-requested\"]\n";
    std::fs::write(&config_path, custom_filters).expect("write config");
    let error = apply_blocking(
        codex_home,
        &[ConfigEdit::SetTuiNotificationsEnabled { enabled: false }],
    )
    .expect_err("custom filters should reject a boolean toggle");
    assert_eq!(
        error.to_string(),
        "Event-specific notifications are configured. Edit those filters in the config file."
    );
    assert_eq!(
        std::fs::read_to_string(config_path).expect("read config"),
        custom_filters
    );
}

#[tokio::test]
async fn async_builder_set_model_persists() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path().to_path_buf();

    ConfigEditsBuilder::new(&codex_home)
        .set_model(Some("gpt-5.4"), Some(ReasoningEffort::High))
        .apply()
        .await
        .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let expected = r#"model = "gpt-5.4"
model_reasoning_effort = "high"
"#;
    assert_eq!(contents, expected);
}

#[test]
fn blocking_builder_set_model_round_trips_back_and_forth() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    let initial_expected = r#"model = "o4-mini"
model_reasoning_effort = "low"
"#;
    ConfigEditsBuilder::new(codex_home)
        .set_model(Some("o4-mini"), Some(ReasoningEffort::Low))
        .apply_blocking()
        .expect("persist initial");
    let mut contents =
        std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert_eq!(contents, initial_expected);

    let updated_expected = r#"model = "gpt-5.4"
model_reasoning_effort = "high"
"#;
    ConfigEditsBuilder::new(codex_home)
        .set_model(Some("gpt-5.4"), Some(ReasoningEffort::High))
        .apply_blocking()
        .expect("persist update");
    contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert_eq!(contents, updated_expected);

    ConfigEditsBuilder::new(codex_home)
        .set_model(Some("o4-mini"), Some(ReasoningEffort::Low))
        .apply_blocking()
        .expect("persist revert");
    contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert_eq!(contents, initial_expected);
}

#[tokio::test]
async fn blocking_set_asynchronous_helpers_available() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path().to_path_buf();

    ConfigEditsBuilder::new(&codex_home)
        .set_hide_full_access_warning(/*acknowledged*/ true)
        .apply()
        .await
        .expect("persist");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let notice = toml::from_str::<TomlValue>(&raw)
        .expect("parse config")
        .get("notice")
        .and_then(|item| item.as_table())
        .and_then(|tbl| tbl.get("hide_full_access_warning"))
        .and_then(toml::Value::as_bool);
    assert_eq!(notice, Some(true));
}

#[test]
fn blocking_builder_set_realtime_audio_persists_and_clears() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .set_realtime_microphone(Some("USB Mic"))
        .set_realtime_speaker(Some("Desk Speakers"))
        .apply_blocking()
        .expect("persist realtime audio");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let config: TomlValue = toml::from_str(&raw).expect("parse config");
    let realtime_audio = config
        .get("audio")
        .and_then(TomlValue::as_table)
        .expect("audio table should exist");
    assert_eq!(
        realtime_audio.get("microphone").and_then(TomlValue::as_str),
        Some("USB Mic")
    );
    assert_eq!(
        realtime_audio.get("speaker").and_then(TomlValue::as_str),
        Some("Desk Speakers")
    );

    ConfigEditsBuilder::new(codex_home)
        .set_realtime_microphone(/*microphone*/ None)
        .apply_blocking()
        .expect("clear realtime microphone");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let config: TomlValue = toml::from_str(&raw).expect("parse config");
    let realtime_audio = config
        .get("audio")
        .and_then(TomlValue::as_table)
        .expect("audio table should exist");
    assert_eq!(realtime_audio.get("microphone"), None);
    assert_eq!(
        realtime_audio.get("speaker").and_then(TomlValue::as_str),
        Some("Desk Speakers")
    );
}

#[test]
fn blocking_builder_set_realtime_voice_persists_and_clears() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();

    ConfigEditsBuilder::new(codex_home)
        .set_realtime_voice(Some("cedar"))
        .apply_blocking()
        .expect("persist realtime voice");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let config: TomlValue = toml::from_str(&raw).expect("parse config");
    let realtime = config
        .get("realtime")
        .and_then(TomlValue::as_table)
        .expect("realtime table should exist");
    assert_eq!(
        realtime.get("voice").and_then(TomlValue::as_str),
        Some("cedar")
    );

    ConfigEditsBuilder::new(codex_home)
        .set_realtime_voice(/*voice*/ None)
        .apply_blocking()
        .expect("clear realtime voice");

    let raw = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    let config: TomlValue = toml::from_str(&raw).expect("parse config");
    let realtime = config
        .get("realtime")
        .and_then(TomlValue::as_table)
        .expect("realtime table should exist");
    assert_eq!(realtime.get("voice"), None);
}

#[test]
fn replace_mcp_servers_blocking_clears_table_when_empty() {
    let tmp = tempdir().expect("tmpdir");
    let codex_home = tmp.path();
    std::fs::write(
        codex_home.join(CONFIG_TOML_FILE),
        "[mcp_servers]\nfoo = { command = \"cmd\" }\n",
    )
    .expect("seed");

    apply_blocking(
        codex_home,
        &[ConfigEdit::ReplaceMcpServers(BTreeMap::new())],
    )
    .expect("persist");

    let contents = std::fs::read_to_string(codex_home.join(CONFIG_TOML_FILE)).expect("read config");
    assert!(!contents.contains("mcp_servers"));
}
