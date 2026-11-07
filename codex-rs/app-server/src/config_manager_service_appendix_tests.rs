use super::*;
use anyhow::Result;
use codex_app_server_protocol::ConfigLayerSource as ApiConfigLayerSource;
use codex_config::CloudConfigBundleLoader;
use codex_config::LoaderOverrides;
use codex_config::loader::user_config_appendix_path;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::fs;
use tempfile::tempdir;

fn edit(key_path: &str, value: JsonValue, merge_strategy: MergeStrategy) -> ApiConfigEdit {
    ApiConfigEdit {
        key_path: key_path.to_string(),
        value,
        merge_strategy,
    }
}

async fn batch(
    service: &ConfigManager,
    edits: Vec<ApiConfigEdit>,
    file_path: Option<&Path>,
) -> Result<ConfigWriteResponse, ConfigManagerError> {
    service
        .batch_write(ConfigBatchWriteParams {
            edits,
            file_path: file_path.map(|path| path.to_string_lossy().into_owned()),
            expected_version: None,
            reload_user_config: false,
        })
        .await
}

async fn version_from_read(service: &ConfigManager) -> Result<String> {
    let response = service
        .read(ConfigReadParams {
            include_layers: true,
            cwd: None,
        })
        .await?;
    Ok(response
        .layers
        .expect("requested layers")
        .into_iter()
        .find(|layer| matches!(layer.name, ApiConfigLayerSource::User { .. }))
        .expect("active user layer")
        .version)
}

#[tokio::test]
async fn appendix_parent_upserts_merge_children_and_preserve_main() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let original = r#"model = 'example'
[skills]
include_instructions = true
[[skills.config]]
name = 'old'
enabled = true
[plugins._default]
enabled = false
[plugins."demo@market"]
enabled = false
release_id = 'pinned'
[plugins."demo@market".mcp_servers.old]
enabled = true
[plugins.other]
enabled = true
"#;
    fs::write(&main, original)?;
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let response = batch(
        &service,
        vec![
            edit(
                "plugins",
                json!({"demo@market": {"enabled": true, "mcp_servers": {"new": {"enabled": false}}}}),
                MergeStrategy::Upsert,
            ),
            edit(
                "skills",
                json!({"config": [{"name": "new", "enabled": false}]}),
                MergeStrategy::Upsert,
            ),
            edit(
                "plugins.\"demo@market\".release_id",
                json!("updated-pin"),
                MergeStrategy::Replace,
            ),
            edit(
                "plugins",
                json!({"demo@market": {"mcp_servers": {"old": {"enabled": false}}}}),
                MergeStrategy::Upsert,
            ),
        ],
        None,
    )
    .await?;

    assert_eq!(response.file_path.as_path(), appendix.as_path());
    assert_eq!(fs::read_to_string(&main)?, original);
    let saved: TomlValue = toml::from_str(&fs::read_to_string(&appendix)?)?;
    assert_eq!(saved["skills"]["config"].as_array().unwrap().len(), 1);
    assert_eq!(saved["skills"]["config"][0]["name"].as_str(), Some("new"));
    assert_eq!(
        saved["plugins"]["demo@market"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        saved["plugins"]["demo@market"]["release_id"].as_str(),
        Some("updated-pin")
    );
    assert_eq!(
        saved["plugins"]["demo@market"]["mcp_servers"]["old"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        saved["plugins"]["demo@market"]["mcp_servers"]["new"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(saved["plugins"]["other"]["enabled"].as_bool(), Some(true));
    assert!(saved["plugins"].get("_default").is_none());
    assert_eq!(response.version, version_from_read(&service).await?);
    Ok(())
}

#[tokio::test]
async fn main_parent_upserts_leave_appendix_and_old_collections_untouched() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let original_main = r#"[skills]
include_instructions = true
[[skills.config]]
name = 'old'
enabled = false
[plugins._default]
enabled = false
[plugins.old]
enabled = false
"#;
    let original_appendix = r#"[[skills.config]]
name = 'current'
enabled = true
[plugins.current]
enabled = true
"#;
    fs::write(&main, original_main)?;
    fs::write(&appendix, original_appendix)?;
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let response = batch(
        &service,
        vec![
            edit(
                "skills",
                json!({"include_instructions": false}),
                MergeStrategy::Upsert,
            ),
            edit(
                "plugins",
                json!({"_default": {"enabled": true}}),
                MergeStrategy::Upsert,
            ),
        ],
        None,
    )
    .await?;

    assert_eq!(response.file_path.as_path(), main.as_path());
    assert_eq!(fs::read_to_string(&appendix)?, original_appendix);
    let before: TomlValue = toml::from_str(original_main)?;
    let main_contents = fs::read_to_string(&main)?;
    assert!(main_contents.contains("[[skills.config]]\nname = 'old'\nenabled = false"));
    assert!(main_contents.contains("[plugins.old]\nenabled = false"));
    let saved: TomlValue = toml::from_str(&main_contents)?;
    assert_eq!(saved["skills"]["config"], before["skills"]["config"]);
    assert_eq!(saved["plugins"]["old"], before["plugins"]["old"]);
    assert!(saved["plugins"].get("current").is_none());
    assert_eq!(
        saved["skills"]["include_instructions"].as_bool(),
        Some(false)
    );
    assert_eq!(
        saved["plugins"]["_default"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(response.version, version_from_read(&service).await?);
    Ok(())
}

#[tokio::test]
async fn mixed_and_misdirected_requests_do_not_create_or_change_files() -> Result<()> {
    for existing in [false, true] {
        let home = tempdir()?;
        let main = home.path().join(CONFIG_TOML_FILE);
        let appendix = user_config_appendix_path(home.path());
        let original_main = "model = 'before'\n";
        let original_appendix = "[plugins.demo]\nenabled = false\n";
        if existing {
            fs::write(&main, original_main)?;
            fs::write(&appendix, original_appendix)?;
        }
        let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
        let attempts = vec![
            (
                vec![edit(
                    "skills",
                    json!({"config": []}),
                    MergeStrategy::Replace,
                )],
                None,
                ConfigWriteErrorCode::ConfigValidationError,
            ),
            (
                vec![edit("plugins", JsonValue::Null, MergeStrategy::Replace)],
                None,
                ConfigWriteErrorCode::ConfigValidationError,
            ),
            (
                vec![edit(
                    "plugins",
                    json!({"_default": {"enabled": true}, "demo": {"enabled": true}}),
                    MergeStrategy::Upsert,
                )],
                None,
                ConfigWriteErrorCode::ConfigValidationError,
            ),
            (
                vec![edit(
                    "skills",
                    json!({"include_instructions": true, "config": [{"name": "demo", "enabled": true}]}),
                    MergeStrategy::Upsert,
                )],
                None,
                ConfigWriteErrorCode::ConfigValidationError,
            ),
            (
                vec![
                    edit("model", json!("after"), MergeStrategy::Replace),
                    edit("plugins.demo.enabled", json!(true), MergeStrategy::Replace),
                ],
                None,
                ConfigWriteErrorCode::ConfigValidationError,
            ),
            (
                vec![
                    edit("skills", json!({}), MergeStrategy::Upsert),
                    edit("plugins.demo.enabled", json!(true), MergeStrategy::Replace),
                ],
                None,
                ConfigWriteErrorCode::ConfigValidationError,
            ),
            (
                vec![edit(
                    "plugins.demo.enabled",
                    json!(true),
                    MergeStrategy::Replace,
                )],
                Some(main.as_path()),
                ConfigWriteErrorCode::ConfigLayerReadonly,
            ),
            (
                vec![edit("model", json!("after"), MergeStrategy::Replace)],
                Some(appendix.as_path()),
                ConfigWriteErrorCode::ConfigLayerReadonly,
            ),
        ];
        for (edits, requested, expected_error) in attempts {
            let error = batch(&service, edits, requested)
                .await
                .expect_err("request must be rejected");
            assert_eq!(error.write_error_code(), Some(expected_error));
            if existing {
                assert_eq!(fs::read_to_string(&main)?, original_main);
                assert_eq!(fs::read_to_string(&appendix)?, original_appendix);
            } else {
                assert!(!main.exists());
                assert!(!appendix.exists());
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn empty_parent_upserts_without_changes_contribute_no_owner() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let original = "[skills]\ninclude_instructions = false\n[plugins._default]\nenabled = false\n";
    fs::write(&main, original)?;
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let before = version_from_read(&service).await?;
    let response = batch(
        &service,
        vec![
            edit("skills", json!({}), MergeStrategy::Upsert),
            edit("plugins", json!({}), MergeStrategy::Upsert),
        ],
        None,
    )
    .await?;
    assert_eq!(response.file_path.as_path(), main.as_path());
    assert_eq!(response.version, before);
    assert_eq!(fs::read_to_string(&main)?, original);
    assert!(!appendix.exists());

    let response = batch(
        &service,
        vec![
            edit("skills", json!({}), MergeStrategy::Upsert),
            edit("plugins.demo.enabled", json!(true), MergeStrategy::Replace),
        ],
        None,
    )
    .await?;
    assert_eq!(response.file_path.as_path(), appendix.as_path());
    assert_eq!(fs::read_to_string(&main)?, original);
    assert_eq!(response.version, version_from_read(&service).await?);
    Ok(())
}

#[tokio::test]
async fn empty_parent_upsert_creates_main_owned_namespace() -> Result<()> {
    for namespace in ["skills", "plugins"] {
        let home = tempdir()?;
        let main = home.path().join(CONFIG_TOML_FILE);
        let appendix = user_config_appendix_path(home.path());
        let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
        let response = batch(
            &service,
            vec![edit(namespace, json!({}), MergeStrategy::Upsert)],
            None,
        )
        .await?;
        assert_eq!(response.file_path.as_path(), main.as_path());
        let saved: TomlValue = toml::from_str(&fs::read_to_string(&main)?)?;
        assert!(
            saved[namespace]
                .as_table()
                .is_some_and(|table| table.is_empty())
        );
        assert!(!appendix.exists());
        assert_eq!(response.version, version_from_read(&service).await?);
    }
    Ok(())
}

#[tokio::test]
async fn parent_override_reports_original_logical_path() -> Result<()> {
    let home = tempdir()?;
    let managed = home.path().join("managed_config.toml");
    fs::write(&managed, "[plugins.demo]\nenabled = false\n")?;
    let service = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        vec![],
        LoaderOverrides::with_managed_config_path_for_tests(managed),
        CloudConfigBundleLoader::default(),
    );
    let response = service
        .write_value(ConfigValueWriteParams {
            key_path: "plugins".to_string(),
            value: json!({"demo": {"enabled": true}}),
            merge_strategy: MergeStrategy::Upsert,
            file_path: None,
            expected_version: None,
        })
        .await?;
    assert_eq!(response.status, WriteStatus::OkOverridden);
    assert_eq!(
        response.overridden_metadata.unwrap().effective_value,
        json!({"demo": {"enabled": false}})
    );
    assert_eq!(response.version, version_from_read(&service).await?);
    Ok(())
}

#[tokio::test]
async fn appendix_skips_hook_normalization_but_main_retains_it() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let original = "[hooks.state.demo]\ntrusted_hash = 'declaration/content'\n";
    fs::write(&main, original)?;
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let appendix_response = service
        .write_value(ConfigValueWriteParams {
            key_path: "plugins.demo.enabled".to_string(),
            value: json!(true),
            merge_strategy: MergeStrategy::Replace,
            file_path: None,
            expected_version: None,
        })
        .await?;
    assert_eq!(fs::read_to_string(&main)?, original);
    assert!(!fs::read_to_string(&appendix)?.contains("hooks"));
    assert_eq!(
        appendix_response.version,
        version_from_read(&service).await?
    );

    let response = service
        .write_value(ConfigValueWriteParams {
            key_path: "hooks.state.demo.trusted_hash".to_string(),
            value: json!("updated/content2"),
            merge_strategy: MergeStrategy::Replace,
            file_path: None,
            expected_version: Some(appendix_response.version),
        })
        .await?;
    let saved: TomlValue = toml::from_str(&fs::read_to_string(&main)?)?;
    assert_eq!(
        saved["hooks"]["state"]["demo"]["trusted_hash"].as_str(),
        Some("updated")
    );
    assert_eq!(
        saved["hooks"]["state"]["demo"]["trusted_content_hash"].as_str(),
        Some("content2")
    );
    assert_eq!(response.version, version_from_read(&service).await?);
    Ok(())
}

#[tokio::test]
async fn profile_batch_keeps_mixed_edits_in_selected_file() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let profile = home.path().join("work.config.toml");
    let main_contents = "model = 'base'\n";
    let appendix_contents = "[plugins.base]\nenabled = false\n";
    fs::write(&main, main_contents)?;
    fs::write(&appendix, appendix_contents)?;
    fs::write(&profile, "model = 'old'\n")?;
    let mut overrides = LoaderOverrides::without_managed_config_for_tests();
    overrides.user_config_path = Some(AbsolutePathBuf::from_absolute_path(&profile)?);
    overrides.user_config_profile = Some("work".parse()?);
    let service = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        vec![],
        overrides,
        CloudConfigBundleLoader::default(),
    );
    let response = batch(
        &service,
        vec![
            edit("model", json!("profile"), MergeStrategy::Replace),
            edit("skills", json!({"include_instructions": true, "config": [{"name": "demo", "enabled": true}]}), MergeStrategy::Upsert),
            edit("plugins", json!({"_default": {"enabled": true}, "demo": {"enabled": false}}), MergeStrategy::Upsert),
        ],
        Some(&profile),
    ).await?;
    assert_eq!(response.file_path.as_path(), profile.as_path());
    assert_eq!(fs::read_to_string(&main)?, main_contents);
    assert_eq!(fs::read_to_string(&appendix)?, appendix_contents);
    let saved: TomlValue = toml::from_str(&fs::read_to_string(&profile)?)?;
    assert_eq!(saved["model"].as_str(), Some("profile"));
    assert_eq!(saved["skills"]["config"][0]["name"].as_str(), Some("demo"));
    assert_eq!(
        saved["plugins"]["_default"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(saved["plugins"]["demo"]["enabled"].as_bool(), Some(false));
    assert_eq!(response.version, version_from_read(&service).await?);
    let before_profile = fs::read_to_string(&profile)?;
    let rejected = batch(
        &service,
        vec![edit(
            "plugins.demo.enabled",
            json!(true),
            MergeStrategy::Replace,
        )],
        Some(&appendix),
    )
    .await
    .expect_err("a selected profile cannot write its base appendix");
    assert_eq!(
        rejected.write_error_code(),
        Some(ConfigWriteErrorCode::ConfigLayerReadonly)
    );
    assert_eq!(fs::read_to_string(&profile)?, before_profile);
    assert_eq!(fs::read_to_string(&appendix)?, appendix_contents);
    Ok(())
}

#[tokio::test]
async fn versions_follow_reload_and_preserve_relative_skill_source_on_plugin_clear() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let original_main = "model = 'example'\n";
    fs::write(&main, original_main)?;
    fs::write(
        &appendix,
        "[[skills.config]]\npath = './relative/SKILL.md'\nenabled = true\n[plugins.demo]\nenabled = true\n",
    )?;
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let before = version_from_read(&service).await?;
    let response = service
        .write_value(ConfigValueWriteParams {
            key_path: "plugins.demo".to_string(),
            value: JsonValue::Null,
            merge_strategy: MergeStrategy::Replace,
            file_path: Some(appendix.to_string_lossy().into_owned()),
            expected_version: Some(before),
        })
        .await?;
    assert_eq!(response.file_path.as_path(), appendix.as_path());
    assert_eq!(response.version, version_from_read(&service).await?);
    assert_eq!(fs::read_to_string(&main)?, original_main);
    let saved = fs::read_to_string(&appendix)?;
    assert!(saved.contains("./relative/SKILL.md"));
    let saved: TomlValue = toml::from_str(&saved)?;
    assert!(
        saved
            .get("plugins")
            .and_then(|plugins| plugins.get("demo"))
            .is_none()
    );
    let layers = service.load_thread_agnostic_config().await?;
    assert!(
        layers
            .get_active_user_layer()
            .unwrap()
            .config
            .get("plugins")
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn stale_version_and_noop_do_not_initialize_appendix() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let original = "[plugins.demo]\nenabled = true\n";
    fs::write(&main, original)?;
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let before = version_from_read(&service).await?;
    let conflict = service
        .write_value(ConfigValueWriteParams {
            key_path: "plugins.demo.enabled".to_string(),
            value: json!(false),
            merge_strategy: MergeStrategy::Replace,
            file_path: None,
            expected_version: Some("stale".to_string()),
        })
        .await
        .expect_err("stale version must not initialize the appendix");
    assert_eq!(
        conflict.write_error_code(),
        Some(ConfigWriteErrorCode::ConfigVersionConflict)
    );
    assert!(!appendix.exists());
    let response = service
        .write_value(ConfigValueWriteParams {
            key_path: "plugins.demo.enabled".to_string(),
            value: json!(true),
            merge_strategy: MergeStrategy::Replace,
            file_path: None,
            expected_version: Some(before.clone()),
        })
        .await?;
    assert_eq!(response.file_path.as_path(), appendix.as_path());
    assert_eq!(response.version, before);
    assert_eq!(fs::read_to_string(&main)?, original);
    assert!(!appendix.exists());
    Ok(())
}

#[tokio::test]
async fn relative_skill_input_is_not_newly_accepted() -> Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let err = service
        .write_value(ConfigValueWriteParams {
            key_path: "skills.config".to_string(),
            value: json!([{"path": "./relative/SKILL.md", "enabled": true}]),
            merge_strategy: MergeStrategy::Replace,
            file_path: None,
            expected_version: None,
        })
        .await
        .expect_err("new relative path values retain existing validation");
    assert_eq!(
        err.write_error_code(),
        Some(ConfigWriteErrorCode::ConfigValidationError)
    );
    assert!(!main.exists());
    assert!(!appendix.exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn appendix_read_through_home_alias_distinguishes_absence_from_dangling_link() -> Result<()> {
    use std::os::unix::fs::symlink;

    let temp = tempdir()?;
    let real_home = temp.path().join("real-home");
    let alias = temp.path().join("home-alias");
    fs::create_dir(&real_home)?;
    symlink(&real_home, &alias)?;
    let main = alias.join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(&alias);
    let original = "model = 'base'\n[plugins.old]\nenabled = true\n";
    fs::write(&main, original)?;
    let service = ConfigManager::without_managed_config_for_tests(alias.clone());
    let response = service
        .read(ConfigReadParams {
            include_layers: true,
            cwd: None,
        })
        .await?;
    assert_eq!(response.config.model.as_deref(), Some("base"));
    let user = response.layers.expect("requested layers").into_iter().find(|layer| {
        matches!(&layer.name, ApiConfigLayerSource::User { file, profile: None } if file.as_path() == main.as_path())
    }).expect("logical user layer retains the alias path");
    assert_eq!(user.config["plugins"]["old"]["enabled"], json!(true));
    assert_eq!(fs::read_to_string(&main)?, original);
    assert!(!appendix.exists());
    assert!(fs::symlink_metadata(&alias)?.file_type().is_symlink());

    symlink(real_home.join("missing-target.toml"), &appendix)?;
    let error = service
        .read(ConfigReadParams {
            include_layers: true,
            cwd: None,
        })
        .await
        .expect_err("a dangling final appendix must not fall back to main");
    match error {
        ConfigManagerError::Io { context, source } => {
            assert_eq!(context, "failed to read configuration layers");
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            assert!(codex_config::loader::is_user_config_appendix_error(&source));
            assert!(source.to_string().contains(&appendix.display().to_string()));
        }
        error => panic!("unexpected error: {error}"),
    }
    assert_eq!(fs::read_to_string(main)?, original);
    assert!(fs::symlink_metadata(&appendix)?.file_type().is_symlink());
    assert!(fs::symlink_metadata(alias)?.file_type().is_symlink());
    assert!(!real_home.join("missing-target.toml").exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn appendix_write_preserves_valid_symlinks_and_rejects_shared_target() -> Result<()> {
    use std::os::unix::fs::symlink;

    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    let main_target = home.path().join("main-target.toml");
    let appendix_target = home.path().join("appendix-target.toml");
    fs::write(&main_target, "model = 'base'\n")?;
    fs::write(&appendix_target, "[plugins.demo]\nenabled = false\n")?;
    symlink(&main_target, &main)?;
    symlink(&appendix_target, &appendix)?;
    let service = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf());
    let response = batch(
        &service,
        vec![edit(
            "plugins.demo.enabled",
            json!(true),
            MergeStrategy::Replace,
        )],
        Some(&appendix_target),
    )
    .await?;
    assert_eq!(response.file_path.as_path(), appendix.as_path());
    assert!(fs::symlink_metadata(&main)?.file_type().is_symlink());
    assert!(fs::symlink_metadata(&appendix)?.file_type().is_symlink());
    assert_eq!(fs::read_to_string(&main_target)?, "model = 'base'\n");
    let saved: TomlValue = toml::from_str(&fs::read_to_string(&appendix_target)?)?;
    assert_eq!(saved["plugins"]["demo"]["enabled"].as_bool(), Some(true));
    assert_eq!(response.version, version_from_read(&service).await?);

    let other = tempdir()?;
    let shared = other.path().join("shared.toml");
    let other_main = other.path().join(CONFIG_TOML_FILE);
    let other_appendix = user_config_appendix_path(other.path());
    fs::write(&shared, "")?;
    symlink(&shared, &other_main)?;
    symlink(&shared, &other_appendix)?;
    let other_service = ConfigManager::without_managed_config_for_tests(other.path().to_path_buf());
    let error = batch(
        &other_service,
        vec![edit(
            "plugins.demo.enabled",
            json!(true),
            MergeStrategy::Replace,
        )],
        None,
    )
    .await
    .expect_err("shared write target must be rejected");
    match error {
        ConfigManagerError::Io { context, source } => {
            assert_eq!(context, "failed to prepare user config target");
            assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput);
        }
        error => panic!("unexpected error: {error}"),
    }
    assert_eq!(fs::read_to_string(&shared)?, "");
    assert!(fs::symlink_metadata(&other_main)?.file_type().is_symlink());
    assert!(
        fs::symlink_metadata(&other_appendix)?
            .file_type()
            .is_symlink()
    );
    Ok(())
}
