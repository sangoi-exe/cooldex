use super::*;
use crate::history_cell::HistoryCell;
use crate::legacy_core::config::ConfigBuilder;
use crate::legacy_core::config::ConfigOverrides;
use codex_app_server_client::AppServerClient;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use color_eyre::eyre::WrapErr;
use pretty_assertions::assert_eq;
use std::path::Path;

#[test]
fn app_scoped_key_path_quotes_dotted_app_ids() {
    assert_eq!(
        app_scoped_key_path("plugin.linear", "enabled"),
        "apps.\"plugin.linear\".enabled"
    );
}

#[test]
fn trusted_project_edit_targets_project_trust_level() {
    assert_eq!(
        trusted_project_edit(Path::new("/workspace/team.project")),
        ConfigEdit {
            key_path: "projects.\"/workspace/team.project\".trust_level".to_string(),
            value: serde_json::json!("trusted"),
            merge_strategy: MergeStrategy::Replace,
        }
    );
}

#[test]
fn empty_project_trust_observations_are_deferred_but_checked_empty_notices_are_known() {
    assert!(matches!(
        ProjectTrustObservation::observed(Vec::new()),
        ProjectTrustObservation::Deferred
    ));

    let cwd = PathBuf::from("/project");
    let observation = ProjectTrustObservation::observed(vec![ProjectTrustNotices {
        cwd: cwd.clone(),
        notices: Vec::new(),
    }]);
    let ProjectTrustObservation::Known { observations } = observation else {
        panic!("a checked destination must remain known even without a notice");
    };
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].cwd, cwd);
    assert!(observations[0].notices.is_empty());
}

#[test]
fn effective_config_requires_and_reuses_server_project_trust() -> Result<()> {
    let missing = serde_json::from_value::<EffectiveConfig>(serde_json::json!({
        "config": {}, "layers": []
    }))
    .err()
    .expect("projectTrust is mandatory");
    assert!(missing.to_string().contains("projectTrust"));
    let response = serde_json::json!({
        "config": {}, "layers": [],
        "projectTrust": {
            "type": "evaluated", "cwd": "/project", "isProjectless": false,
            "admission": {"trustLevel": "untrusted", "source": null, "trustTarget": "/project"},
            "effective": {"trustLevel": "trusted", "source": null, "trustTarget": "/project"}
        }
    });
    let check = project_trust_from_response(&response)?;
    let defaults: EffectiveConfig = serde_json::from_value(response)?;
    let ProjectTrustObservation::Known { observations } = defaults.project_trust_observation()?
    else {
        panic!("the evaluated decision must be retained");
    };
    assert_eq!(observations.len(), 1);
    assert_eq!(
        observations[0].notices,
        check.notice.into_iter().collect::<Vec<_>>()
    );
    assert_eq!(observations[0].cwd, PathBuf::from("/project"));
    Ok(())
}

#[test]
fn project_trust_response_requires_evaluated_decision_and_preserves_foreign_paths() -> Result<()> {
    let missing = project_trust_from_response(&serde_json::json!({})).unwrap_err();
    assert!(
        missing
            .to_string()
            .contains("omitted required projectTrust")
    );
    let not_evaluated =
        project_trust_from_response(&serde_json::json!({"projectTrust": {"type": "notEvaluated"}}))
            .unwrap_err();
    assert!(
        not_evaluated
            .to_string()
            .contains("did not evaluate project trust")
    );
    let cwd = r"C:\Workspace\project\child";
    let target = "C:\\Workspace\\project\\\"quoted\"\nfolder";
    let response = serde_json::json!({
        "origins": {"model": {"name": {"type": "user", "file": r"C:\Users\user\config.toml"}}},
        "layers": [{"name": {"type": "project", "dotCodexFolder": r"C:\Workspace\project\.codex"}, "version": "1", "config": {}}],
        "projectTrust": {
            "type": "evaluated", "cwd": cwd, "isProjectless": false,
            "admission": {"trustLevel": "trusted", "source": null, "trustTarget": target},
            "effective": {"trustLevel": "untrusted", "source": null, "trustTarget": target},
        },
    });
    let check = project_trust_from_response(&response)?;
    let consent = check.consent.unwrap();
    assert_eq!(consent.cwd, PathBuf::from(cwd));
    assert_eq!(consent.trust_target, target);
    assert_eq!(consent.trust_level, Some(TrustLevel::Untrusted));
    let notice = check.notice.unwrap();
    assert!(notice.contains(cwd));
    assert!(notice.contains("admission is trusted"));
    assert!(notice.contains("effective trust is untrusted"));
    Ok(())
}

#[test]
fn project_trust_response_queues_notice_even_without_consent() -> Result<()> {
    for (admission, effective, projectless, expected_consent) in [
        (Some("untrusted"), Some("trusted"), false, false),
        (Some("untrusted"), None, true, false),
        (Some("trusted"), Some("untrusted"), false, true),
    ] {
        let response = serde_json::json!({"layers": [], "projectTrust": {
            "type": "evaluated", "cwd": "/project", "isProjectless": projectless,
            "admission": {"trustLevel": admission, "source": null, "trustTarget": "/project"},
            "effective": {"trustLevel": effective, "source": null, "trustTarget": "/project"},
        }});
        let check = project_trust_from_response(&response)?;
        assert_eq!(check.consent.is_some(), expected_consent);
        assert!(check.notice.is_some());
    }
    Ok(())
}

#[test]
fn undecided_effective_trust_uses_admission_and_project_layer_status() -> Result<()> {
    let project_layer = |disabled_reason: Option<&str>| {
        let mut layer = serde_json::json!({
            "name": {"type": "project", "dotCodexFolder": r"C:\project\.codex"},
            "version": "1", "config": {},
        });
        if let Some(reason) = disabled_reason {
            layer["disabledReason"] = serde_json::json!(reason);
        }
        layer
    };
    let response = |admission, layers| {
        serde_json::json!({
            "layers": layers,
            "projectTrust": {
                "type": "evaluated", "cwd": r"C:\project\child", "isProjectless": false,
                "admission": {"trustLevel": admission, "source": null, "trustTarget": r"C:\project"},
                "effective": {"trustLevel": null, "source": null, "trustTarget": r"C:\project\child"},
            },
        })
    };

    let admitted = project_trust_from_response(&response(
        Some("trusted"),
        vec![project_layer(Some("disabled"))],
    ))?;
    assert_eq!(admitted.consent, None);
    assert!(admitted.notice.unwrap().contains("admission is trusted"));

    let enabled = project_trust_from_response(&response(None, vec![project_layer(None)]))?;
    assert_eq!(enabled.consent, None);
    assert_eq!(enabled.notice, None);

    let mixed = project_trust_from_response(&response(
        None,
        vec![project_layer(None), project_layer(Some("disabled"))],
    ))?;
    assert_eq!(mixed.consent.unwrap().trust_level, None);
    Ok(())
}

#[test]
fn malformed_requested_layers_do_not_establish_trust() {
    let decision = serde_json::json!({
        "type": "evaluated", "cwd": "/project", "isProjectless": false,
        "admission": {"trustLevel": null, "source": null, "trustTarget": "/project"},
        "effective": {"trustLevel": null, "source": null, "trustTarget": "/project"},
    });
    for layers in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!([{}]),
        serde_json::json!([{"name": {"type": "unknown"}, "version": "1", "config": {}}]),
        serde_json::json!([{"name": {"type": "project", "dotCodexFolder": "/project/.codex"}, "config": {}}]),
        serde_json::json!([{"name": {"type": "project"}, "version": "1", "config": {}}]),
        serde_json::json!([{"name": {"type": "project", "dotCodexFolder": "/project/.codex"}, "version": "1", "config": {}, "disabledReason": false}]),
    ] {
        assert!(
            project_trust_from_response(
                &serde_json::json!({"projectTrust": decision, "layers": layers})
            )
            .is_err()
        );
    }
    assert!(project_trust_from_response(&serde_json::json!({"projectTrust": decision})).is_err());
}

#[tokio::test]
async fn server_admission_and_enabled_layers_prevent_redundant_consent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("home");
    let root = temp.path().join("project");
    let middle = root.join("middle");
    let cwd = middle.join("child");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(root.join(".git"))?;
    std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    std::fs::create_dir_all(middle.join(".codex"))?;
    std::fs::create_dir_all(&cwd)?;
    let middle_key = toml::Value::String(project_trust_key(&middle));
    let root_key = toml::Value::String(project_trust_key(&root));
    let cwd_key = toml::Value::String(project_trust_key(&cwd));
    let home_config = home.join("config.toml");
    std::fs::write(
        &home_config,
        format!("[projects.{middle_key}]\ntrust_level = 'trusted'\n"),
    )?;
    let config = ConfigBuilder::default()
        .codex_home(home)
        .harness_overrides(ConfigOverrides {
            cwd: Some(cwd.clone()),
            ..ConfigOverrides::default()
        })
        .build()
        .await?;
    let app_server =
        AppServerClient::InProcess(crate::tests::start_test_embedded_app_server(config).await?);
    let read_raw = async || -> Result<JsonValue> {
        Ok(app_server
            .request_handle()
            .request_typed(ClientRequest::ConfigRead {
                request_id: RequestId::String(format!("test-project-layers-{}", Uuid::new_v4())),
                params: ConfigReadParams {
                    include_layers: true,
                    cwd: Some(cwd.to_str().expect("test path is UTF-8").to_string()),
                },
            })
            .await?)
    };
    let project_counts = |response: &JsonValue| {
        let layers = response["layers"].as_array().unwrap();
        layers
            .iter()
            .filter(|layer| layer["name"]["type"] == "project")
            .fold((0, 0), |(enabled, disabled), layer| {
                if layer
                    .get("disabledReason")
                    .and_then(JsonValue::as_str)
                    .is_some()
                {
                    (enabled, disabled + 1)
                } else {
                    (enabled + 1, disabled)
                }
            })
    };

    let raw = read_raw().await?;
    assert!(raw["projectTrust"]["admission"]["trustLevel"].is_null());
    assert!(raw["projectTrust"]["effective"]["trustLevel"].is_null());
    assert_eq!(project_counts(&raw), (1, 0));
    let check = read_remote_project_trust(app_server.request_handle(), &cwd).await?;
    assert_eq!(check.consent, None);
    assert_eq!(check.notice, None);

    std::fs::create_dir(root.join(".codex"))?;
    let raw = read_raw().await?;
    assert_eq!(project_counts(&raw), (1, 1));
    let check = read_remote_project_trust(app_server.request_handle(), &cwd).await?;
    assert_eq!(check.consent.unwrap().trust_level, None);

    std::fs::write(
        &home_config,
        format!("[projects.{root_key}]\ntrust_level = 'trusted'\n[projects.{cwd_key}]\n"),
    )?;
    let raw = read_raw().await?;
    assert_eq!(raw["projectTrust"]["admission"]["trustLevel"], "trusted");
    assert!(raw["projectTrust"]["effective"]["trustLevel"].is_null());
    let check = read_remote_project_trust(app_server.request_handle(), &cwd).await?;
    assert_eq!(check.consent, None);
    let notice = check.notice.unwrap();
    assert!(notice.contains("admission is trusted"));
    assert!(notice.contains("effective trust is undecided"));
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn trusted_server_key_is_written_without_local_path_normalization() -> Result<()> {
    let home = tempfile::tempdir()?;
    let config = ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .harness_overrides(ConfigOverrides {
            cwd: Some(home.path().to_path_buf()),
            ..ConfigOverrides::default()
        })
        .build()
        .await?;
    let app_server =
        AppServerClient::InProcess(crate::tests::start_test_embedded_app_server(config).await?);
    let target = "C:\\Project.With.Dots\\\"quoted\"\nfolder";
    write_config_batch(
        app_server.request_handle(),
        vec![trusted_project_key_edit(target)],
    )
    .await?;
    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(home.path().join("config.toml"))?)?;
    assert_eq!(
        saved["projects"][target]["trust_level"].as_str(),
        Some("trusted")
    );
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn remote_project_trust_guards_thread_start_and_preserves_repository_decisions() -> Result<()>
{
    let temp_dir = tempfile::tempdir()?;
    let codex_home = temp_dir.path().join("codex-home");
    let project_root = temp_dir
        .path()
        .join("project as a trusted project in sibling");
    let project_cwd = project_root.join("nested");
    std::fs::create_dir_all(&codex_home)?;
    std::fs::create_dir_all(&project_cwd)?;
    std::fs::create_dir(project_root.join(".git"))?;
    std::fs::write(project_root.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    std::fs::create_dir(project_cwd.join(".codex"))?;
    let undecided_config = format!(
        "[{}]\n",
        trusted_project_edit(&project_root)
            .key_path
            .trim_end_matches(".trust_level")
    );
    std::fs::write(codex_home.join("config.toml"), &undecided_config)?;
    std::fs::write(
        project_cwd.join(".codex/config.toml"),
        "model_reasoning_effort = \"high\"\n",
    )?;
    let config = ConfigBuilder::default()
        .codex_home(codex_home.clone())
        .harness_overrides(ConfigOverrides {
            cwd: Some(codex_home.clone()),
            ..ConfigOverrides::default()
        })
        .build()
        .await?;
    let app_server =
        AppServerClient::InProcess(crate::tests::start_test_embedded_app_server(config).await?);
    let read_trust = async |cwd: &Path| -> Result<Option<RemoteProjectTrust>> {
        Ok(read_remote_project_trust(app_server.request_handle(), cwd)
            .await?
            .consent)
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let non_utf8 = project_root.join(std::ffi::OsString::from_vec(vec![0xff]));
        let error = read_trust(&non_utf8)
            .await
            .expect_err("trust checks must not inspect a lossy replacement path");
        assert!(
            error
                .to_string()
                .contains("directory path is not valid UTF-8")
        );
    }
    let relative_cwd = pathdiff::diff_paths(&project_cwd, std::env::current_dir()?)
        .ok_or_else(|| color_eyre::eyre::eyre!("failed to calculate relative project path"))?;

    assert_eq!(
        read_trust(&relative_cwd).await?,
        Some(RemoteProjectTrust {
            trust_level: None,
            cwd: project_cwd.clone(),
            trust_target: project_trust_key(&project_root),
        })
    );
    assert_eq!(
        std::fs::read_to_string(codex_home.join("config.toml"))?,
        undecided_config
    );

    write_trusted_project(app_server.request_handle(), &project_root).await?;
    let persisted_config: toml::Value =
        toml::from_str(&std::fs::read_to_string(codex_home.join("config.toml"))?)?;
    assert_eq!(
        persisted_config["projects"][project_trust_key(&project_root)]["trust_level"].as_str(),
        Some("trusted")
    );

    let _: ThreadStartResponse = app_server
        .request_typed(ClientRequest::ThreadStart {
            request_id: RequestId::Integer(1),
            params: ThreadStartParams {
                cwd: Some(project_cwd.to_string_lossy().into_owned()),
                ephemeral: Some(true),
                ..ThreadStartParams::default()
            },
        })
        .await?;
    assert_eq!(read_trust(&project_cwd).await?, None);

    let mut untrusted_project = trusted_project_edit(&project_root);
    untrusted_project.value = serde_json::json!("untrusted");
    write_config_batch(app_server.request_handle(), vec![untrusted_project]).await?;
    assert_eq!(
        read_trust(&project_cwd).await?,
        Some(RemoteProjectTrust {
            trust_level: Some(TrustLevel::Untrusted),
            cwd: project_cwd.clone(),
            trust_target: project_trust_key(&project_root),
        })
    );

    let response: JsonValue = app_server
        .request_typed(ClientRequest::ConfigRead {
            request_id: RequestId::String("untrusted-project-warning".to_string()),
            params: ConfigReadParams {
                include_layers: true,
                cwd: Some(project_cwd.to_string_lossy().into_owned()),
            },
        })
        .await?;
    let reason = response["layers"]
        .as_array()
        .expect("config layers")
        .iter()
        .find(|layer| layer["name"]["type"] == "project")
        .and_then(|layer| layer["disabledReason"].as_str())
        .expect("explicitly untrusted project warning");
    let warning = crate::history_cell::new_warning_event(
        reason.replace(&project_trust_key(&project_root), "<PROJECT>"),
    );
    insta::assert_snapshot!(
        warning
            .transcript_lines(/*width*/ 80)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
        @"
    ⚠ <PROJECT> was untrusted when project configuration was discovered. To load
      project configuration, update its trust setting. If that setting is managed by
      your organization, contact your administrator.
    "
    );

    std::fs::create_dir(project_root.join(".codex"))?;
    std::fs::write(
        project_root.join(".codex/config.toml"),
        "model_reasoning_effort = \"low\"\n",
    )?;
    for (parent, child) in [("untrusted", "trusted"), ("trusted", "untrusted")] {
        write_config_batch(
            app_server.request_handle(),
            vec![replace_config_value(
                "projects",
                serde_json::json!({
                    project_trust_key(&project_root): {"trust_level": parent},
                    project_trust_key(&project_cwd): {"trust_level": child}
                }),
            )],
        )
        .await?;
        let consent = read_trust(&project_cwd).await?;
        assert_eq!(
            consent.map(|project| project.trust_level),
            (child == "untrusted").then_some(Some(TrustLevel::Untrusted))
        );
    }
    std::fs::remove_dir_all(project_root.join(".codex"))?;
    let untrusted_projects = replace_config_value(
        "projects",
        serde_json::json!({
            project_trust_key(&project_root): {"trust_level": "untrusted"}
        }),
    );
    write_config_batch(
        app_server.request_handle(),
        vec![untrusted_projects.clone()],
    )
    .await?;

    std::fs::remove_file(project_cwd.join(".codex/config.toml"))?;
    std::fs::remove_dir(project_cwd.join(".codex"))?;
    let canonical_project_cwd = PathBuf::from(project_trust_key(&project_root)).join("nested");
    assert_eq!(
        read_trust(&canonical_project_cwd).await?,
        Some(RemoteProjectTrust {
            trust_level: Some(TrustLevel::Untrusted),
            cwd: canonical_project_cwd.clone(),
            trust_target: project_trust_key(&project_root),
        })
    );
    write_trusted_project(app_server.request_handle(), &project_root).await?;
    assert_eq!(read_trust(&canonical_project_cwd).await?, None);

    let key = project_trust_key(&project_root);
    #[cfg(windows)]
    let (legacy_key, lookup_cwd) = (key.to_ascii_uppercase(), canonical_project_cwd.clone());
    #[cfg(unix)]
    let (legacy_key, lookup_cwd) = {
        let alias = temp_dir.path().join("project-alias");
        std::os::unix::fs::symlink(&project_root, &alias)?;
        (alias.to_string_lossy().into_owned(), alias.join("nested"))
    };
    for (trust_level, canonical_key) in [
        ("trusted", true),
        ("untrusted", true),
        ("trusted", false),
        ("untrusted", false),
    ] {
        // Canonical decisions win over legacy symlink or case aliases.
        let mut projects = serde_json::json!({&legacy_key: {"trust_level": trust_level}});
        projects[&key] = serde_json::json!({});
        if canonical_key {
            projects[&legacy_key]["trust_level"] = serde_json::json!(if trust_level == "trusted" {
                "untrusted"
            } else {
                "trusted"
            });
            projects[&key] = serde_json::json!({"trust_level": trust_level});
        }
        write_config_batch(
            app_server.request_handle(),
            vec![replace_config_value("projects", projects)],
        )
        .await?;
        let consent = read_trust(&lookup_cwd).await?;
        assert_eq!(
            consent.map(|project| project.trust_level),
            if canonical_key {
                (trust_level == "untrusted").then_some(Some(TrustLevel::Untrusted))
            } else {
                (trust_level == "untrusted").then_some(None)
            },
        );
    }
    std::fs::remove_dir_all(project_root.join(".git"))?;
    write_config_batch(app_server.request_handle(), vec![untrusted_projects]).await?;
    for marked_root in [false, true] {
        if marked_root {
            std::fs::write(project_root.join(".project-root"), "")?;
            write_config_batch(
                app_server.request_handle(),
                vec![replace_config_value(
                    "project_root_markers",
                    serde_json::json!([".project-root"]),
                )],
            )
            .await?;
        }
        assert_eq!(
            read_trust(&canonical_project_cwd).await?,
            marked_root.then(|| RemoteProjectTrust {
                trust_level: None,
                cwd: canonical_project_cwd.clone(),
                trust_target: project_trust_key(&project_root),
            })
        );
    }
    // A gitfile checkout is still a project when configured markers exclude Git.
    write_config_batch(
        app_server.request_handle(),
        vec![replace_config_value(
            "project_root_markers",
            serde_json::json!([]),
        )],
    )
    .await?;
    std::fs::write(project_cwd.join(".git"), "gitdir: ../separate-git-dir\n")?;
    assert!(read_trust(&canonical_project_cwd).await?.is_some());
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn project_trust_consent_respects_global_default_and_explicit_decisions() -> Result<()> {
    let temp_dir = tempfile::tempdir()?;
    let codex_home = temp_dir.path().join("home");
    let project_root = temp_dir.path().join("project");
    let cwd = project_root.join("nested");
    std::fs::create_dir_all(&codex_home)?;
    std::fs::create_dir_all(project_root.join(".git"))?;
    std::fs::write(project_root.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    std::fs::create_dir_all(cwd.join(".codex"))?;
    std::fs::write(
        cwd.join(".codex/config.toml"),
        "model_reasoning_effort = \"high\"\n",
    )?;
    std::fs::write(
        codex_home.join("config.toml"),
        "[projects]\ntrust_level = \"trusted\"\n",
    )?;
    let config = ConfigBuilder::default()
        .codex_home(codex_home.clone())
        .harness_overrides(ConfigOverrides {
            cwd: Some(codex_home),
            ..ConfigOverrides::default()
        })
        .build()
        .await?;
    let app_server =
        AppServerClient::InProcess(crate::tests::start_test_embedded_app_server(config).await?);
    let read_trust = async || read_remote_project_trust(app_server.request_handle(), &cwd).await;
    assert_eq!(read_trust().await?.consent, None);

    write_config_batch(
        app_server.request_handle(),
        vec![replace_config_value(
            "projects",
            serde_json::json!({
                "trust_level": "trusted",
                project_trust_key(&project_root): {"trust_level": "untrusted"},
            }),
        )],
    )
    .await?;
    assert_eq!(
        read_trust()
            .await?
            .consent
            .map(|project| project.trust_level),
        Some(Some(TrustLevel::Untrusted)),
    );
    std::fs::remove_dir_all(cwd.join(".codex"))?;
    assert_eq!(
        read_trust()
            .await?
            .consent
            .map(|project| project.trust_level),
        Some(Some(TrustLevel::Untrusted)),
    );

    std::fs::create_dir(cwd.join(".codex"))?;
    write_config_batch(
        app_server.request_handle(),
        vec![replace_config_value("projects", serde_json::json!({}))],
    )
    .await?;
    assert_eq!(
        read_trust()
            .await?
            .consent
            .map(|project| project.trust_level),
        Some(None)
    );
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn server_trust_divergence_is_reported_with_and_without_consent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("home");
    let root = temp.path().join("project");
    let cwd = root.join("child");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(root.join(".git"))?;
    std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    std::fs::create_dir_all(root.join(".codex"))?;
    std::fs::create_dir_all(cwd.join(".codex"))?;
    let root_key = toml::Value::String(project_trust_key(&root));
    let cwd_key = toml::Value::String(project_trust_key(&cwd));
    let home_config = home.join("config.toml");
    std::fs::write(
        &home_config,
        format!(
            "[projects]\ntrust_level = 'untrusted'\n[projects.{root_key}]\ntrust_level = 'trusted'\n"
        ),
    )?;
    std::fs::write(
        root.join(".codex/config.toml"),
        format!("[projects.{cwd_key}]\ntrust_level = 'untrusted'\n"),
    )?;
    let config = ConfigBuilder::default()
        .codex_home(home)
        .harness_overrides(ConfigOverrides {
            cwd: Some(cwd.clone()),
            ..ConfigOverrides::default()
        })
        .build()
        .await?;
    let app_server =
        AppServerClient::InProcess(crate::tests::start_test_embedded_app_server(config).await?);
    let check = read_remote_project_trust(app_server.request_handle(), &cwd).await?;
    assert_eq!(
        check.consent.unwrap().trust_level,
        Some(TrustLevel::Untrusted)
    );
    let notice = check.notice.unwrap();
    assert!(notice.contains("admission is trusted"));
    assert!(notice.contains("effective trust is untrusted"));

    std::fs::write(
        &home_config,
        format!(
            "[projects]\ntrust_level = 'trusted'\n[projects.{cwd_key}]\ntrust_level = 'untrusted'\n"
        ),
    )?;
    std::fs::write(
        root.join(".codex/config.toml"),
        format!("[projects.{cwd_key}]\ntrust_level = 'trusted'\n"),
    )?;
    let check = read_remote_project_trust(app_server.request_handle(), &cwd).await?;
    assert_eq!(check.consent, None);
    let notice = check.notice.unwrap();
    assert!(notice.contains("admission is untrusted"));
    assert!(notice.contains("effective trust is trusted"));
    app_server.shutdown().await?;
    Ok(())
}

#[test]
fn format_config_error_preserves_server_validation_message() {
    let err = Err::<(), _>(color_eyre::eyre::eyre!(
        "config/batchWrite failed: Invalid configuration: features.fast_mode=true violates \
         managed requirements; allowed set [fast_mode=false]"
    ))
    .wrap_err("config/batchWrite failed in TUI")
    .unwrap_err();

    assert_eq!(
        format_config_error(&err),
        "config/batchWrite failed in TUI: config/batchWrite failed: Invalid configuration: \
         features.fast_mode=true violates managed requirements; allowed set [fast_mode=false]"
    );
}

#[test]
fn effective_defaults_accept_foreign_layer_paths() -> Result<()> {
    let layers = serde_json::json!([
        {"name": {"type": "system", "file": "/etc/codex/config.toml"}, "version": "1", "config": {}},
        {"name": {"type": "project", "dotCodexFolder": "C:\\work\\.codex"}, "disabledReason": "untrusted", "version": "1", "config": {}}
    ]);
    let response: EffectiveConfig = serde_json::from_value(serde_json::json!({
        "config": {"model": "server-model"},
        "origins": {"model": {"name": {"type": "user", "file": "C:\\Users\\user\\.codex\\config.toml", "profile": null}, "version": "1"}},
        "layers": layers,
        "projectTrust": {"type": "notEvaluated"},
    }))?;
    assert_eq!(
        (
            response.config.model.as_deref(),
            serde_json::to_value(response.layers)?
        ),
        (Some("server-model"), layers)
    );
    Ok(())
}
