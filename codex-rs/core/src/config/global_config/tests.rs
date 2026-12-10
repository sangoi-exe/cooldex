use super::*;
use std::collections::BTreeSet;

fn path(parts: &[&str]) -> OptionPath {
    parts.iter().map(|part| (*part).to_string()).collect()
}

fn candidate(parts: &[&str]) -> FixedOption {
    FixedOption {
        path: path(parts),
        schema: serde_json::json!({ "type": "boolean" }),
        feature: None,
    }
}

#[test]
fn schema_candidates_cover_fixed_global_paths_without_instance_entries() -> anyhow::Result<()> {
    let candidates = fixed_options()?;
    let paths: BTreeSet<_> = candidates
        .iter()
        .map(|option| option.path.clone())
        .collect();
    assert_eq!(paths.len(), candidates.len());
    for expected in [
        &["projects", "trust_level"][..],
        &["plugins", "_default", "enabled"],
        &["apps", "_default", "enabled"],
        &["skills", "bundled", "enabled"],
        &["skills", "config"],
        &["tool_suggest", "discoverables"],
        &["tool_suggest", "disabled_tools"],
        &["responses_api_metadata"],
        &["responses_format"],
        &["experimental_thread_store", "id"],
        &["shell_environment_policy", "set"],
        &["shell_environment_policy", "filters"],
        &["otel", "span_attributes"],
        &["otel", "tracestate"],
        &["features", "network_proxy", "domains"],
        &["features", "network_proxy", "unix_sockets"],
        &["features", "network_proxy", "credentials"],
        &["browser_use", "origins"],
        &["computer_use", "macos", "bundle_ids"],
        &["computer_use", "windows", "aumids"],
        &["desktop"],
        &["mcp_servers"],
        &["model_providers"],
        &["profiles"],
        &["tui", "resume_from_last_compaction"],
        &["tui", "keymap", "chat", "interrupt_turn"],
        &["features", "plugin_auto_sync"],
        &["features", "local_thread_store_compression"],
        &["features", "artifact"],
        &["features", "computer_use", "enabled"],
    ] {
        assert!(paths.contains(&path(expected)), "missing {expected:?}");
    }
    for excluded in [
        &["disable_paste_burst"][..],
        &["features", "computer_use"],
        &["features", "guardianv2"],
        &["features", "guardianv2.thread_context"],
        &["auto_review", "policy"],
    ] {
        assert!(!paths.contains(&path(excluded)), "unexpected {excluded:?}");
    }
    assert!(!paths.iter().any(|candidate| {
        candidate.starts_with(&path(&["features", "guardianv2"]))
            || candidate.starts_with(&path(&["auto_review"]))
    }));
    assert!(!paths.iter().any(|path| {
        matches!(
            path.first().map(String::as_str),
            Some("mcp_servers" | "model_providers" | "profiles" | "permissions")
        ) && path.len() > 1
    }));
    assert!(!paths.iter().any(
        |candidate| candidate.starts_with(&path(&["skills", "config"])) && candidate.len() > 2
    ));
    assert!(!paths.iter().any(|candidate| {
        candidate.starts_with(&path(&["tool_suggest", "discoverables"])) && candidate.len() > 2
    }));
    assert!(
        !paths.iter().any(
            |candidate| candidate.first().map(String::as_str) == Some("projects")
                && candidate != &path(&["projects", "trust_level"])
        )
    );
    assert!(
        !paths.iter().any(
            |candidate| candidate.first().map(String::as_str) == Some("plugins")
                && candidate.get(1).map(String::as_str) != Some("_default")
        )
    );
    Ok(())
}

#[test]
fn complete_catalog_renders_current_defaults_without_instance_entries() -> anyhow::Result<()> {
    use codex_config::config_toml::ConfigToml;

    let candidates = fixed_options()?;
    let entries = finalized_global_options()?;
    assert_eq!(entries.len(), candidates.len());
    let rendered = render_global_config()?;
    assert_eq!(rendered, render_finalized(&entries)?);
    let table: toml::Table = toml::from_str(&rendered)?;
    let config: ConfigToml = toml::from_str(&rendered)?;

    assert_eq!(config.responses_api_metadata, Some(Default::default()));
    assert_eq!(config.responses_format, None);
    assert!(rendered.contains("# responses_format = \"catalog\""));
    assert_eq!(
        config.shell_environment_policy.r#set,
        Some(Default::default())
    );
    assert!(config.shell_environment_policy.filters.is_none());
    let otel = config.otel.as_ref().expect("OTEL defaults are present");
    assert_eq!(otel.span_attributes, Some(Default::default()));
    assert_eq!(otel.tracestate, Some(Default::default()));
    assert!(!config.plugins.allows_plugin("example@marketplace"));
    assert!(
        config
            .skills
            .as_ref()
            .expect("skills defaults")
            .config
            .is_empty()
    );
    assert!(
        !config
            .tui
            .as_ref()
            .expect("TUI defaults")
            .resume_from_last_compaction
    );
    let features = config
        .features
        .as_ref()
        .expect("feature defaults")
        .entries();
    assert_eq!(features.get("plugin_auto_sync"), Some(&false));
    assert_eq!(features.get("local_thread_store_compression"), Some(&false));
    assert!(!features.contains_key("auth_elicitation"));
    assert!(!features.contains_key(codex_features::Feature::InstantInterrupt.key()));
    assert!(rendered.contains("# instant_interrupt = true"));
    let omitted = codex_features::Features::from_sources(
        Default::default(),
        Default::default(),
        Default::default(),
    );
    let configured = codex_features::Features::from_sources(
        codex_features::FeatureConfigSource {
            features: config.features.as_ref(),
            experimental_use_unified_exec_tool: config.experimental_use_unified_exec_tool,
        },
        Default::default(),
        Default::default(),
    );
    assert_eq!(configured, omitted);
    assert!(
        codex_features::unstable_features_warning_event(
            table.get("features").and_then(toml::Value::as_table),
            false,
            &configured,
            "config.toml",
        )
        .is_none()
    );
    let store = table["experimental_thread_store"]
        .as_table()
        .expect("thread store defaults");
    assert_eq!(
        store.get("type").and_then(toml::Value::as_str),
        Some("local")
    );
    assert!(!store.contains_key("id"));
    assert!(rendered.contains("# id = \"example-store\""));
    assert!(!table.contains_key("mcp_servers"));
    assert!(!table.contains_key("model_providers"));
    assert!(!table.contains_key("profiles"));
    assert!(!table.contains_key("permissions"));
    assert!(!table.contains_key("desktop"));
    assert!(!table.contains_key("approval_policy"));
    assert!(!table.contains_key("sandbox_mode"));
    assert!(!table.contains_key("default_permissions"));
    assert!(!table.contains_key("web_search"));
    assert!(!table.contains_key("projects"));
    assert!(
        !table["skills"]
            .as_table()
            .expect("skills table")
            .contains_key("config")
    );
    assert!(
        !table["tui"]
            .as_table()
            .expect("TUI table")
            .contains_key("animations")
    );
    assert!(
        !table["tui"]
            .as_table()
            .expect("TUI table")
            .contains_key("screen_reader_detection_done")
    );
    assert!(!table.contains_key("log_dir"));
    let memories = table["memories"].as_table().expect("memory defaults");
    assert!(!memories.contains_key("version"));
    assert!(!memories.contains_key("dual_write"));
    Ok(())
}

#[test]
fn traversal_follows_references_unions_and_fixed_properties_only() -> anyhow::Result<()> {
    let schema = serde_json::json!({
        "definitions": {
            "Named": { "type": "object", "properties": { "enabled": { "type": "boolean" } } },
            "Strings": { "type": "array", "items": { "type": "string" } }
        },
        "type": "object",
        "properties": {
            "agents": {
                "type": "object",
                "properties": { "enabled": { "type": "boolean" } },
                "additionalProperties": { "$ref": "#/definitions/Named" }
            },
            "array": { "$ref": "#/definitions/Strings" },
            "instances": { "type": "array", "items": { "$ref": "#/definitions/Named" } },
            "map": { "type": "object", "additionalProperties": { "type": "string" } },
            "closed_empty": { "type": "object", "additionalProperties": false },
            "union": { "anyOf": [{ "type": "string" }, { "$ref": "#/definitions/Named" }] },
            "features": {
                "type": "object",
                "properties": {
                    "code_mode": { "anyOf": [{ "type": "boolean" }, { "$ref": "#/definitions/Named" }] }
                }
            }
        }
    });
    let mut options = BTreeMap::new();
    collect_options(&schema, &schema, &mut Vec::new(), &mut options)?;
    let paths: Vec<_> = options.into_keys().collect();
    assert_eq!(
        paths,
        vec![
            path(&["agents", "enabled"]),
            path(&["array"]),
            path(&["features", "code_mode", "enabled"]),
            path(&["instances"]),
            path(&["map"]),
            path(&["union"]),
            path(&["union", "enabled"]),
        ]
    );
    Ok(())
}

#[test]
fn traversal_fails_on_unknown_schema() {
    for schema in [
        serde_json::json!({ "type": "object", "properties": { "unknown": true } }),
        serde_json::json!({ "type": "object", "properties": { "unknown": {} } }),
    ] {
        let error = collect_options(&schema, &schema, &mut Vec::new(), &mut BTreeMap::new())
            .expect_err("unsupported shape must not disappear");
        assert!(format!("{error:#}").contains("unsupported schema"));
    }
}

#[test]
fn finalization_requires_one_explicit_policy_per_candidate() {
    let candidates = [candidate(&["alpha"]), candidate(&["beta"])];
    let active = || Policy::Active(toml::Value::Boolean(false));
    let error =
        finalize_options(&candidates, [(path(&["alpha"]), active())]).expect_err("missing policy");
    assert!(
        error
            .to_string()
            .contains("unclassified config candidate: beta")
    );

    let error = finalize_options(
        &candidates,
        [(path(&["alpha"]), active()), (path(&["alpha"]), active())],
    )
    .expect_err("duplicate policy");
    assert!(error.to_string().contains("duplicate config policy: alpha"));

    let error = finalize_options(&candidates, [(path(&["other"]), active())])
        .expect_err("unknown candidate");
    assert!(
        error
            .to_string()
            .contains("unknown config candidate: other")
    );

    let entries = finalize_options(
        &candidates,
        [
            (
                path(&["beta"]),
                Policy::Excluded {
                    reason: "obsolete".into(),
                },
            ),
            (path(&["alpha"]), active()),
        ],
    )
    .expect("complete policy set");
    assert_eq!(entries[0].path, path(&["alpha"]));
    assert_eq!(entries[1].path, path(&["beta"]));
}

#[test]
fn renderer_groups_sections_without_activating_comment_only_sections() -> anyhow::Result<()> {
    let entries = vec![
        FinalizedEntry {
            path: path(&["features", "code_mode", "enabled"]),
            policy: Policy::Active(toml::Value::Boolean(false)),
        },
        FinalizedEntry {
            path: path(&["model"]),
            policy: Policy::Commented {
                example: toml::Value::String("example\nmodel".into()),
                reason: "Explicit override.\nKeeps the model-selected default otherwise.".into(),
            },
        },
        FinalizedEntry {
            path: path(&["odd.section", "key name"]),
            policy: Policy::Commented {
                example: toml::Value::String("example".into()),
                reason: "Explicit only.".into(),
            },
        },
        FinalizedEntry {
            path: path(&["tui", "resume_from_last_compaction"]),
            policy: Policy::Active(toml::Value::Boolean(false)),
        },
        FinalizedEntry {
            path: path(&["tui", "animations"]),
            policy: Policy::Commented {
                example: toml::Value::Boolean(true),
                reason: "Absence permits detection.".into(),
            },
        },
        FinalizedEntry {
            path: path(&["excluded"]),
            policy: Policy::Excluded {
                reason: "No effect.".into(),
            },
        },
        FinalizedEntry {
            path: path(&["skills", "config"]),
            policy: Policy::Excluded {
                reason: "Per-skill instances are not global defaults.".into(),
            },
        },
    ];
    let output = render_finalized(&entries)?;
    let reverse = entries.iter().cloned().rev().collect::<Vec<_>>();
    assert_eq!(output, render_finalized(&reverse)?);
    assert!(output.contains("[features.code_mode]\nenabled = false"));
    assert!(output.contains("# [\"odd.section\"]\n# \"odd.section\".\"key name\": Explicit only.\n# \"key name\" = \"example\""));
    assert!(output.contains("[tui]\n# tui.animations: Absence permits detection.\n# animations = true\nresume_from_last_compaction = false"));
    let parsed: toml::Table = toml::from_str(&output)?;
    assert!(!parsed.contains_key("model"));
    assert!(!parsed.contains_key("odd.section"));
    assert!(!parsed.contains_key("excluded"));
    assert!(!parsed.contains_key("skills"));
    assert_eq!(
        parsed["tui"]["resume_from_last_compaction"].as_bool(),
        Some(false)
    );
    let _: codex_config::config_toml::ConfigToml = toml::from_str(&output)?;
    Ok(())
}

#[test]
fn renderer_rejects_conflicting_active_paths_and_duplicate_entries() {
    let parent = FinalizedEntry {
        path: path(&["parent"]),
        policy: Policy::Active(toml::Value::Boolean(false)),
    };
    let child = FinalizedEntry {
        path: path(&["parent", "child"]),
        policy: Policy::Active(toml::Value::Boolean(true)),
    };
    assert!(render_finalized(&[parent.clone(), child]).is_err());
    assert!(render_finalized(&[parent.clone(), parent]).is_err());
}
