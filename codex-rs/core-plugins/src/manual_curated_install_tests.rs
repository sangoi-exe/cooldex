use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn explicit_curated_install_bootstraps_without_auto_sync() {
    const CHILD_HOME: &str = "CODEX_TEST_MANUAL_CURATED_HOME";
    const CHILD_REMOTE: &str = "CODEX_TEST_MANUAL_CURATED_REMOTE";
    const CHILD_PROBE: &str = "CODEX_TEST_MANUAL_CURATED_PROBE";
    const CHILD_SHA: &str = "CODEX_TEST_MANUAL_CURATED_SHA";

    if let Some(home) = std::env::var_os(CHILD_HOME) {
        let home = std::path::PathBuf::from(home);
        let remote = std::path::PathBuf::from(std::env::var_os(CHILD_REMOTE).unwrap());
        let probe_root = std::path::PathBuf::from(std::env::var_os(CHILD_PROBE).unwrap());
        let expected_sha = std::env::var(CHILD_SHA).unwrap();
        let manager = test_plugins_manager(home.clone());
        let marketplace_path = manager
            .selected_local_curated_marketplace_path(OPENAI_API_CURATED_MARKETPLACE_NAME)
            .expect("API curated catalog should be selected without ChatGPT auth");
        assert!(!marketplace_path.as_path().exists());
        assert!(
            manager
                .selected_local_curated_marketplace_path(OPENAI_CURATED_MARKETPLACE_NAME)
                .is_none()
        );
        let mut config = load_config(&home, &home).await;
        assert!(!config.plugin_auto_sync_enabled);
        let network_policy = codex_http_client::NetworkPolicyController::default().policy();
        config.http_client_factory =
            test_http_client_factory().with_network_policy(network_policy.clone());
        let probe = manager
            .list_marketplaces_for_config(
                &config,
                &[AbsolutePathBuf::try_from(probe_root).unwrap()],
                /*include_openai_curated*/ false,
            )
            .unwrap()
            .marketplaces
            .into_iter()
            .flat_map(|marketplace| marketplace.plugins)
            .find(|plugin| plugin.id == "probe@debug")
            .unwrap();
        let cached = manager
            .tool_suggest_metadata_cache
            .metadata_for_plugin(
                "debug",
                &probe,
                manager.restriction_product,
                manager.skill_root_loader.as_ref(),
            )
            .await
            .unwrap();

        let mut denied = plugins_config_input_with_requirements(
            &home,
            "",
            "[marketplaces]\nrestrict_to_allowed_sources = true\n",
        );
        denied.http_client_factory = test_http_client_factory().with_network_policy(network_policy);
        let err = manager
            .prepare_local_curated_plugin_install(&denied, &marketplace_path)
            .await
            .expect_err("source policy must reject acquisition before Git starts");
        assert!(err.to_string().contains("not allowed"));
        assert!(!home.join(".tmp/plugins.sync.lock").exists());
        assert!(!marketplace_path.as_path().exists());

        manager
            .prepare_local_curated_plugin_install(&config, &marketplace_path)
            .await
            .expect("manual bootstrap should use the isolated local Git remote");
        assert!(marketplace_path.as_path().is_file());
        assert_eq!(
            read_curated_plugins_sha(&home).as_deref(),
            Some(expected_sha.as_str())
        );
        assert!(
            home.join("plugins/cache/openai-api-curated/unrelated/local/.codex-plugin/plugin.json")
                .is_file()
        );

        let missing = manager
            .install_plugin(
                &config.config_layer_stack,
                PluginInstallRequest {
                    plugin_name: "missing".to_string(),
                    marketplace_path: marketplace_path.clone(),
                },
            )
            .await;
        assert!(missing.is_err());
        let reloaded = manager
            .tool_suggest_metadata_cache
            .metadata_for_plugin(
                "debug",
                &probe,
                manager.restriction_product,
                manager.skill_root_loader.as_ref(),
            )
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&cached, &reloaded));

        std::fs::rename(&remote, remote.with_extension("unavailable")).unwrap();
        manager
            .prepare_local_curated_plugin_install(&config, &marketplace_path)
            .await
            .expect("a ready catalog and SHA must not reacquire the source");
        let outcome = manager
            .install_plugin(
                &config.config_layer_stack,
                PluginInstallRequest {
                    plugin_name: "sample".to_string(),
                    marketplace_path,
                },
            )
            .await
            .expect("manual install should succeed without enabling the plugin");
        assert_eq!(outcome.plugin_id.as_key(), "sample@openai-api-curated");
        assert_eq!(outcome.plugin_version.as_str(), &expected_sha[..8]);

        let config = load_config(&home, &home).await;
        let entry = config
            .plugins
            .plugins
            .get("sample@openai-api-curated")
            .unwrap();
        assert_eq!(entry.enabled, None);
        let listed = manager
            .list_marketplaces_for_config(&config, &[], /*include_openai_curated*/ true)
            .unwrap()
            .marketplaces
            .into_iter()
            .flat_map(|marketplace| marketplace.plugins)
            .find(|plugin| plugin.id == "sample@openai-api-curated")
            .expect("installed plugin should be listed");
        assert!(listed.installed);
        assert!(!listed.enabled);
        return;
    }

    let fixture = TempDir::new().unwrap();
    let home = fixture.path().join("home");
    let remote = fixture.path().join("remote");
    let probe = fixture.path().join("probe");
    std::fs::create_dir_all(&home).unwrap();
    write_file(
        &home.join(CONFIG_TOML_FILE),
        "[features]\nplugins = true\nplugin_auto_sync = false\n\n[plugins.\"unrelated@openai-api-curated\"]\nenabled = false\n",
    );
    write_file(
        &home.join("plugins/cache/openai-api-curated/unrelated/local/.codex-plugin/plugin.json"),
        r#"{"name":"unrelated"}"#,
    );
    write_openai_curated_marketplace(&remote, &["sample"]);
    write_openai_api_curated_marketplace(&remote, &["sample"]);
    write_plugin(&probe, "probe", "probe");
    write_file(
        &probe.join(".agents/plugins/marketplace.json"),
        r#"{"name":"debug","plugins":[{"name":"probe","source":{"source":"local","path":"./probe"}}]}"#,
    );
    for args in [
        &["init"][..],
        &["add", "."][..],
        &[
            "-c",
            "user.name=Codex Test",
            "-c",
            "user.email=codex@example.com",
            "commit",
            "-qm",
            "fixture",
        ][..],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote)
            .args(args)
            .env("HOME", &home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git fixture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let sha = std::process::Command::new("git")
        .arg("-C")
        .arg(&remote)
        .args(["rev-parse", "HEAD"])
        .env("HOME", &home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(sha.status.success());
    let sha = String::from_utf8(sha.stdout).unwrap();
    let git_config = fixture.path().join("gitconfig");
    std::fs::write(
        &git_config,
        format!(
            "[url \"file://{}\"]\n insteadOf = {OPENAI_PLUGINS_GIT_URL}\n",
            remote.display()
        ),
    )
    .unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "manager::tests::manual_curated_install_tests::explicit_curated_install_bootstraps_without_auto_sync",
            "--nocapture",
        ])
        .env(CHILD_HOME, &home)
        .env(CHILD_REMOTE, &remote)
        .env(CHILD_PROBE, &probe)
        .env(CHILD_SHA, sha.trim())
        .env("HOME", &home)
        .env("GIT_CONFIG_GLOBAL", &git_config)
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("http_proxy", "http://127.0.0.1:9")
        .env("https_proxy", "http://127.0.0.1:9")
        .env("all_proxy", "http://127.0.0.1:9")
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .output()
        .expect("join isolated manual installation test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
