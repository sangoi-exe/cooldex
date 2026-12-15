use anyhow::Context;
use codex_config::ConfigLayerEntry;
use codex_config::ConfigRequirements;
use codex_config::ConfigRequirementsToml;
use codex_config::ConfigRequirementsWithSources;
use codex_config::RequirementSource;
use codex_config::config_toml::ConfigToml;
use codex_features::FeatureConfigSource;
use codex_features::Features;
use codex_features::FeaturesToml;

use super::*;

fn source(input: &str) -> anyhow::Result<toml::Value> {
    Ok(toml::from_str(input)?)
}

fn base_user_file() -> anyhow::Result<AbsolutePathBuf> {
    Ok(AbsolutePathBuf::from_absolute_path(
        "/virtual/codex/config.toml",
    )?)
}

fn stack(lower: &[toml::Value]) -> anyhow::Result<ConfigLayerStack> {
    let mut layers = Vec::new();
    for (index, config) in lower.iter().enumerate() {
        layers.push(ConfigLayerEntry::new(
            ConfigLayerSource::System {
                file: AbsolutePathBuf::from_absolute_path(format!("/virtual/system-{index}.toml"))?,
            },
            config.clone(),
        ));
    }
    layers.push(ConfigLayerEntry::new(
        ConfigLayerSource::User {
            file: base_user_file()?,
            profile: None,
        },
        toml::Value::Table(Default::default()),
    ));
    Ok(ConfigLayerStack::new(
        layers,
        Default::default(),
        Default::default(),
    )?)
}

fn packaged_stack(
    packaged: toml::Value,
    system: Option<toml::Value>,
    requirements_toml: ConfigRequirementsToml,
) -> anyhow::Result<ConfigLayerStack> {
    let mut layers = vec![ConfigLayerEntry::new(
        ConfigLayerSource::PackagedDefaults {
            file: AbsolutePathBuf::from_absolute_path("/virtual/package/codex")?,
        },
        packaged,
    )];
    if let Some(system) = system {
        layers.push(ConfigLayerEntry::new(
            ConfigLayerSource::System {
                file: AbsolutePathBuf::from_absolute_path("/virtual/system.toml")?,
            },
            system,
        ));
    }
    layers.push(ConfigLayerEntry::new(
        ConfigLayerSource::User {
            file: base_user_file()?,
            profile: None,
        },
        toml::Value::Table(Default::default()),
    ));
    let mut with_sources = ConfigRequirementsWithSources::default();
    with_sources.merge_unset_fields(RequirementSource::Unknown, requirements_toml.clone());
    Ok(ConfigLayerStack::new(
        layers,
        with_sources.try_into()?,
        requirements_toml,
    )?)
}

fn update(input: &str, lower: &[toml::Value]) -> anyhow::Result<String> {
    update_global_config(input, &stack(lower)?, &base_user_file()?)
}

#[test]
fn update_does_not_enable_the_personal_whatsapp_channel() -> anyhow::Result<()> {
    let output = update("", &[])?;
    let config: ConfigToml = toml::from_str(&output)?;
    assert!(config.whatsapp.is_none());

    let input = "[whatsapp]\ntarget_number = '+15551234567'\nchromium_path = '/usr/bin/chromium'\n";
    let output = update(input, &[])?;
    let config: ConfigToml = toml::from_str(&output)?;
    let channel = config.whatsapp.expect("existing channel settings");
    assert_eq!(channel.target_number.as_deref(), Some("+15551234567"));
    assert!(!channel.include_subagent_messages);
    Ok(())
}

fn merge_sources(lower: &[toml::Value], main: &toml::Value) -> anyhow::Result<toml::Value> {
    Ok(merge_global_layers(&stack(lower)?, &base_user_file()?, main)?.0)
}

fn value_at<'a>(value: &'a toml::Value, path: &[String]) -> Option<&'a toml::Value> {
    path.iter().try_fold(value, |node, key| node.get(key))
}

fn effective_features(value: &toml::Value) -> anyhow::Result<Features> {
    let features: Option<FeaturesToml> = value
        .get("features")
        .cloned()
        .map(|features| features.try_into::<FeaturesToml>())
        .transpose()?;
    Ok(Features::from_sources(
        FeatureConfigSource {
            features: features.as_ref(),
            experimental_use_unified_exec_tool: value
                .get("experimental_use_unified_exec_tool")
                .and_then(toml::Value::as_bool),
        },
        Default::default(),
        Default::default(),
    ))
}

#[test]
fn update_preserves_unstable_default_warning_semantics() -> anyhow::Result<()> {
    let before = merge_sources(&[], &source("")?)?;
    let output = update("", &[])?;
    let after = merge_sources(&[], &source(&output)?)?;
    let before_features = effective_features(&before)?;
    let after_features = effective_features(&after)?;
    assert_eq!(before_features, after_features);
    for (value, features) in [(&before, &before_features), (&after, &after_features)] {
        assert!(
            codex_features::unstable_features_warning_event(
                value.get("features").and_then(toml::Value::as_table),
                false,
                features,
                "config.toml",
            )
            .is_none()
        );
    }
    assert!(output.contains("# instant_interrupt = true"));
    assert!(
        !after["features"]
            .as_table()
            .expect("feature defaults")
            .contains_key("instant_interrupt")
    );

    let input = "[features]\ninstant_interrupt = true # explicit opt-in\n";
    let before = merge_sources(&[], &source(input)?)?;
    let output = update(input, &[])?;
    let after = merge_sources(&[], &source(&output)?)?;
    let before_features = effective_features(&before)?;
    let after_features = effective_features(&after)?;
    assert_eq!(before_features, after_features);
    assert_eq!(after["features"]["instant_interrupt"].as_bool(), Some(true));
    assert!(output.contains("# explicit opt-in"));
    for (value, features) in [(&before, &before_features), (&after, &after_features)] {
        let event = codex_features::unstable_features_warning_event(
            value.get("features").and_then(toml::Value::as_table),
            false,
            features,
            "config.toml",
        )
        .context("explicit instant_interrupt should emit a warning")?;
        assert!(matches!(
            event.msg,
            codex_protocol::protocol::EventMsg::Warning(warning)
                if warning.message.contains("instant_interrupt")
        ));
    }
    Ok(())
}

#[test]
fn update_preserves_in_memory_store_in_inline_and_section_tables() -> anyhow::Result<()> {
    for (input, comments) in [
        (
            "experimental_thread_store = { type = \"in_memory\", id = \"session-42\" } # inline store\n",
            &["# inline store"][..],
        ),
        (
            "[experimental_thread_store]\ntype = \"in_memory\" # selected store\nid = \"session-42\" # selected id\n",
            &["# selected store", "# selected id"][..],
        ),
    ] {
        let before: ConfigToml = toml::from_str(input)?;
        let output = update(input, &[])?;
        let after: ConfigToml = toml::from_str(&output)?;
        assert_eq!(
            before.experimental_thread_store,
            Some(codex_config::config_toml::ThreadStoreToml::InMemory {
                id: "session-42".into(),
            })
        );
        assert_eq!(
            after.experimental_thread_store,
            before.experimental_thread_store
        );
        for &comment in comments {
            assert!(output.contains(comment), "lost {comment}");
        }
    }
    Ok(())
}

#[test]
fn packaged_defaults_materialize_without_overriding_configured_owners() -> anyhow::Result<()> {
    let packaged = source(include_str!("../../../../config/defaults.toml"))?;
    let base = base_user_file()?;
    let stack = packaged_stack(packaged.clone(), None, Default::default())?;
    let output = update_global_config("", &stack, &base)?;
    let main = source(&output)?;
    for key in [
        "include_permissions_instructions",
        "include_apps_instructions",
        "include_collaboration_mode_instructions",
        "include_environment_context",
        "include_environment_context_time",
    ] {
        assert_eq!(main[key].as_bool(), Some(true), "{key}");
    }
    assert_eq!(main["cli_auth_credentials_store"].as_str(), Some("file"));
    assert_eq!(main["mcp_oauth_credentials_store"].as_str(), Some("auto"));
    assert_eq!(main["project_doc_max_bytes"].as_integer(), Some(32_768));
    assert_eq!(main["history"]["persistence"].as_str(), Some("save-all"));
    assert!(!main.as_table().unwrap().contains_key("chatgpt_base_url"));
    assert_eq!(output, update_global_config(&output, &stack, &base)?);

    let mut overridden_package = packaged;
    overridden_package.as_table_mut().unwrap().insert(
        "include_permissions_instructions".into(),
        toml::Value::Boolean(false),
    );
    let system = source("include_apps_instructions = true\ninclude_environment_context = false\n")?;
    let requirements: ConfigRequirementsToml =
        toml::from_str("cli_auth_credentials_store = 'keyring'\n")?;
    let stack = packaged_stack(overridden_package, Some(system), requirements)?;
    let output = update_global_config("", &stack, &base)?;
    let main = source(&output)?;
    for key in [
        "include_permissions_instructions",
        "include_apps_instructions",
        "include_environment_context",
        "cli_auth_credentials_store",
    ] {
        assert!(!main.as_table().unwrap().contains_key(key), "{key}");
        assert!(output.contains(&format!("# {key}:")), "{key}");
    }
    assert_eq!(
        main["include_environment_context_time"].as_bool(),
        Some(true)
    );
    let (effective, _) = merge_global_layers(&stack, &base, &main)?;
    assert_eq!(
        effective["include_permissions_instructions"].as_bool(),
        Some(false)
    );
    assert_eq!(effective["include_apps_instructions"].as_bool(), Some(true));
    assert_eq!(
        effective["include_environment_context"].as_bool(),
        Some(false)
    );
    assert_eq!(output, update_global_config(&output, &stack, &base)?);
    Ok(())
}

#[test]
fn existing_values_and_comments_survive_while_missing_defaults_are_added() -> anyhow::Result<()> {
    let input = r#"
model = "selected" # model comment
unknown = "keep" # unknown comment

[features]
plugin_auto_sync = true # explicit preference

[mcp_servers.example]
command = "existing-command" # existing server

[projects."/existing"]
trust_level = "trusted" # existing project

[plugins."chosen@market"]
enabled = true # existing plugin
"#;
    let output = update(input, &[])?;
    let doc = source(&output)?;
    assert_eq!(doc["model"].as_str(), Some("selected"));
    assert_eq!(doc["unknown"].as_str(), Some("keep"));
    assert_eq!(doc["features"]["plugin_auto_sync"].as_bool(), Some(true));
    assert_eq!(
        doc["features"]["local_thread_store_compression"].as_bool(),
        Some(false)
    );
    assert_eq!(
        doc["tui"]["resume_from_last_compaction"].as_bool(),
        Some(false)
    );
    assert_eq!(
        doc["mcp_servers"]["example"]["command"].as_str(),
        Some("existing-command")
    );
    assert_eq!(
        doc["projects"]["/existing"]["trust_level"].as_str(),
        Some("trusted")
    );
    assert_eq!(
        doc["plugins"]["chosen@market"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(!doc.as_table().unwrap().contains_key("log_dir"));
    assert!(
        !doc["features"]
            .as_table()
            .unwrap()
            .contains_key("token_budget")
    );
    assert!(!doc["skills"].as_table().unwrap().contains_key("config"));
    assert_eq!(doc["mcp_servers"].as_table().unwrap().len(), 1);
    assert_eq!(doc["projects"].as_table().unwrap().len(), 1);
    assert_eq!(
        doc["plugins"]
            .as_table()
            .unwrap()
            .keys()
            .filter(|key| key.as_str() != "_default")
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["chosen@market"]
    );
    assert!(!doc.as_table().unwrap().contains_key("profiles"));
    for comment in [
        "model comment",
        "unknown comment",
        "explicit preference",
        "existing server",
        "existing project",
        "existing plugin",
    ] {
        assert!(output.contains(comment), "lost {comment}");
    }
    assert!(output.contains("# log_dir:"));
    assert!(output.contains("# features.token_budget.enabled:"));
    Ok(())
}

#[test]
fn aliases_and_lower_global_values_are_not_overridden() -> anyhow::Result<()> {
    let lower = source(
        r#"
[tui]
whimsy = false
[agents]
max_threads = 2
[memories]
no_memories_if_mcp_or_web_search = false
[features]
collab = false
"#,
    )?;
    let input = "unknown = 'keep'\n";
    let before = merge_sources(std::slice::from_ref(&lower), &source(input)?)?;
    let output = update(input, std::slice::from_ref(&lower))?;
    let main = source(&output)?;
    let after = merge_sources(std::slice::from_ref(&lower), &main)?;
    for path in [
        &["tui", "effects", "starfield"][..],
        &["agents", "max_concurrent_threads_per_session"],
        &["memories", "disable_on_external_context"],
    ] {
        let path = path
            .iter()
            .map(|part| (*part).to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            lookup(&main, &path),
            Lookup::Missing,
            "{}",
            display_path(&path)
        );
        assert_eq!(
            value_at(&before, &path),
            value_at(&after, &path),
            "{}",
            display_path(&path)
        );
        assert!(output.contains(&format!("# {}:", display_path(&path))));
    }
    assert!(
        !main["features"]
            .as_table()
            .unwrap()
            .contains_key("multi_agent")
    );
    assert!(output.contains("# features.multi_agent:"));
    assert_eq!(effective_features(&before)?, effective_features(&after)?);
    Ok(())
}

#[test]
fn aliases_in_existing_main_remain_owners() -> anyhow::Result<()> {
    let input = r#"
[tui]
whimsy = false # preserve old name
[agents]
max_threads = 2
[memories]
no_memories_if_mcp_or_web_search = false
[features]
collab = false
"#;
    let before = merge_sources(&[], &source(input)?)?;
    let output = update(input, &[])?;
    let main = source(&output)?;
    let after = merge_sources(&[], &main)?;
    assert_eq!(main["tui"]["whimsy"].as_bool(), Some(false));
    assert_eq!(main["agents"]["max_threads"].as_integer(), Some(2));
    assert_eq!(
        main["memories"]["no_memories_if_mcp_or_web_search"].as_bool(),
        Some(false)
    );
    assert!(output.contains("preserve old name"));
    for path in [
        &["tui", "effects", "starfield"][..],
        &["agents", "max_concurrent_threads_per_session"],
        &["memories", "disable_on_external_context"],
        &["features", "multi_agent"],
    ] {
        let path = path
            .iter()
            .map(|part| (*part).to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            lookup(&main, &path),
            Lookup::Missing,
            "{}",
            display_path(&path)
        );
        assert_eq!(
            value_at(&before, &path),
            value_at(&after, &path),
            "{}",
            display_path(&path)
        );
    }
    assert_eq!(effective_features(&before)?, effective_features(&after)?);
    Ok(())
}

#[test]
fn existing_main_feature_alias_and_scalar_tables_keep_their_effects() -> anyhow::Result<()> {
    let input = r#"
experimental_use_unified_exec_tool = false
[features]
collab = false
code_mode = true # keep scalar
context_management = true # keep context scalar
token_budget = false # keep budget scalar
"#;
    let before = merge_sources(&[], &source(input)?)?;
    let output = update(input, &[])?;
    let after_main = source(&output)?;
    let after = merge_sources(&[], &after_main)?;
    let features = after_main["features"].as_table().unwrap();
    assert_eq!(features["collab"].as_bool(), Some(false));
    assert!(!features.contains_key("multi_agent"));
    assert!(!features.contains_key("unified_exec"));
    assert_eq!(features["code_mode"].as_bool(), Some(true));
    assert_eq!(features["context_management"].as_bool(), Some(true));
    assert_eq!(features["token_budget"].as_bool(), Some(false));
    assert!(output.contains("keep scalar"));
    assert!(output.contains("keep context scalar"));
    assert!(output.contains("# features.code_mode.enabled:"));
    assert!(output.contains("# features.context_management.experimental_mode:"));
    assert_eq!(effective_features(&before)?, effective_features(&after)?);
    Ok(())
}

#[test]
fn paste_burst_move_preserves_current_location_and_old_comments() -> anyhow::Result<()> {
    let input = "# old explanation\ndisable_paste_burst = true # old suffix\n[tui]\nvim_mode_default = true\n";
    let output = update(input, &[])?;
    let main = source(&output)?;
    assert!(!main.as_table().unwrap().contains_key("disable_paste_burst"));
    assert_eq!(main["tui"]["disable_paste_burst"].as_bool(), Some(true));
    assert!(output.contains("# old explanation"));
    assert!(output.contains("# old suffix"));

    let input = "# old explanation\ndisable_paste_burst = true # old suffix\n[tui]\ndisable_paste_burst = false # current suffix\n";
    let output = update(input, &[])?;
    let main = source(&output)?;
    assert!(!main.as_table().unwrap().contains_key("disable_paste_burst"));
    assert_eq!(main["tui"]["disable_paste_burst"].as_bool(), Some(false));
    for comment in ["old explanation", "old suffix", "current suffix"] {
        assert!(output.contains(comment), "lost {comment}");
    }

    let lower = source("[tui]\ndisable_paste_burst = true\n")?;
    let input = "disable_paste_burst = false # ignored legacy\n";
    let output = update(input, std::slice::from_ref(&lower))?;
    let main = source(&output)?;
    assert!(!main.as_table().unwrap().contains_key("disable_paste_burst"));
    assert!(
        !main["tui"]
            .as_table()
            .unwrap()
            .contains_key("disable_paste_burst")
    );
    let effective = merge_sources(&[lower], &main)?;
    assert_eq!(
        effective["tui"]["disable_paste_burst"].as_bool(),
        Some(true)
    );
    assert!(output.contains("ignored legacy"));
    Ok(())
}

#[test]
fn inline_tui_move_preserves_value_and_comments() -> anyhow::Result<()> {
    let input = "# old preference\ndisable_paste_burst = true # old suffix\ntui = { vim_mode_default = true } # inline settings\n";
    let output = update(input, &[])?;
    let main = source(&output)?;
    assert_eq!(main["tui"]["disable_paste_burst"].as_bool(), Some(true));
    assert_eq!(main["tui"]["vim_mode_default"].as_bool(), Some(true));
    for comment in ["old preference", "old suffix", "inline settings"] {
        assert!(output.contains(comment), "lost {comment}");
    }
    Ok(())
}

#[test]
fn repeated_update_is_byte_stable_and_qualifies_same_named_examples() -> anyhow::Result<()> {
    let once = update("# existing comment\n", &[])?;
    let twice = update(&once, &[])?;
    assert_eq!(once, twice);
    assert!(once.contains("# tui.keymap.global.submit:"));
    assert!(once.contains("# tui.keymap.composer.submit:"));
    let parsed = source(&once)?;
    assert!(!parsed.as_table().unwrap().contains_key("model"));
    assert!(!parsed.as_table().unwrap().contains_key("log_dir"));
    assert!(
        !parsed["features"]
            .as_table()
            .unwrap()
            .contains_key("token_budget")
    );
    assert!(
        !parsed["tui"]
            .as_table()
            .context("TUI table")?
            .contains_key("keymap")
    );
    Ok(())
}

#[test]
fn managed_requirements_do_not_receive_conflicting_defaults() -> anyhow::Result<()> {
    let requirements_toml: ConfigRequirementsToml = toml::from_str(
        r#"
cli_auth_credentials_store = "keyring"
[features]
plugin_auto_sync = true
[otel]
log_user_prompt = true
"#,
    )?;
    let mut with_sources = ConfigRequirementsWithSources::default();
    with_sources.merge_unset_fields(RequirementSource::Unknown, requirements_toml.clone());
    let requirements: ConfigRequirements = with_sources.try_into()?;
    let base = base_user_file()?;
    let layer = ConfigLayerEntry::new(
        ConfigLayerSource::User {
            file: base.clone(),
            profile: None,
        },
        toml::Value::Table(Default::default()),
    );
    let stack = ConfigLayerStack::new(vec![layer], requirements.clone(), requirements_toml)?;
    let output = update_global_config("", &stack, &base)?;
    let mut configured: ConfigToml = toml::from_str(&output)?;
    assert!(
        !configured
            .features
            .as_ref()
            .unwrap()
            .entries()
            .contains_key("plugin_auto_sync")
    );
    assert!(configured.cli_auth_credentials_store.is_none());
    assert!(configured.otel.as_ref().unwrap().log_user_prompt.is_none());
    for path in [
        "features.plugin_auto_sync",
        "cli_auth_credentials_store",
        "otel.log_user_prompt",
    ] {
        assert!(output.contains(&format!("# {path}:")), "missing {path}");
    }
    super::super::super::managed_features::validate_explicit_feature_settings_in_config_toml(
        &configured,
        requirements.feature_requirements.as_ref(),
    )?;
    let mut warnings = Vec::new();
    super::super::super::requirements::apply_to_config(
        &mut configured,
        &requirements,
        &mut warnings,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    Ok(())
}

#[test]
fn global_layer_identity_and_native_precedence_are_respected() -> anyhow::Result<()> {
    let base = base_user_file()?;
    let other = AbsolutePathBuf::from_absolute_path("/virtual/other/config.toml")?;
    let layers = vec![
        ConfigLayerEntry::new(
            ConfigLayerSource::PackagedDefaults {
                file: AbsolutePathBuf::from_absolute_path("/virtual/package.toml")?,
            },
            source("[tui]\nvim_mode_default = true\n")?,
        ),
        ConfigLayerEntry::new_disabled(
            ConfigLayerSource::System {
                file: AbsolutePathBuf::from_absolute_path("/virtual/disabled.toml")?,
            },
            source("[tui]\nauto_recap = false\n")?,
            "disabled",
        ),
        ConfigLayerEntry::new(
            ConfigLayerSource::User {
                file: base.clone(),
                profile: None,
            },
            source("model = 'stale-main'\n")?,
        ),
        ConfigLayerEntry::new(
            ConfigLayerSource::User {
                file: other,
                profile: None,
            },
            source("[tui]\nraw_output_mode = true\n")?,
        ),
        ConfigLayerEntry::new(
            ConfigLayerSource::User {
                file: base.clone(),
                profile: Some("work".into()),
            },
            source("[tui]\nquestion_esc_back = false\n")?,
        ),
        ConfigLayerEntry::new(
            ConfigLayerSource::Project {
                dot_codex_folder: AbsolutePathBuf::from_absolute_path("/virtual/work/.codex")?,
            },
            source("[tui]\ncopy_on_select_clear_selection = true\n")?,
        ),
        ConfigLayerEntry::new(
            ConfigLayerSource::SessionFlags,
            source("[tui]\nstatus_line_use_colors = false\n")?,
        ),
        ConfigLayerEntry::new(
            ConfigLayerSource::LegacyManagedConfigTomlFromFile {
                file: AbsolutePathBuf::from_absolute_path("/virtual/legacy.toml")?,
            },
            source("[tui]\nshow_tooltips = false\ndisable_paste_burst = true\n")?,
        ),
    ];
    let stack = ConfigLayerStack::new(layers, Default::default(), Default::default())?;
    let input = "model = 'selected'\ndisable_paste_burst = false # legacy comment\n[tui]\nvim_mode_default = false\n";
    let output = update_global_config(input, &stack, &base)?;
    let main = source(&output)?;
    assert_eq!(main["model"].as_str(), Some("selected"));
    assert_eq!(main["tui"]["vim_mode_default"].as_bool(), Some(false));
    assert_eq!(main["tui"]["auto_recap"].as_bool(), Some(true));
    assert_eq!(main["tui"]["raw_output_mode"].as_bool(), Some(false));
    assert_eq!(main["tui"]["question_esc_back"].as_bool(), Some(true));
    assert_eq!(
        main["tui"]["copy_on_select_clear_selection"].as_bool(),
        Some(false)
    );
    assert_eq!(main["tui"]["status_line_use_colors"].as_bool(), Some(true));
    assert!(
        !main["tui"]
            .as_table()
            .unwrap()
            .contains_key("show_tooltips")
    );
    assert!(
        !main["tui"]
            .as_table()
            .unwrap()
            .contains_key("disable_paste_burst")
    );
    let (effective, _) = merge_global_layers(&stack, &base, &main)?;
    assert_eq!(effective["tui"]["show_tooltips"].as_bool(), Some(false));
    assert_eq!(
        effective["tui"]["disable_paste_burst"].as_bool(),
        Some(true)
    );
    assert!(output.contains("legacy comment"));
    let missing = AbsolutePathBuf::from_absolute_path("/virtual/missing/config.toml")?;
    assert!(update_global_config(input, &stack, &missing).is_err());
    Ok(())
}
