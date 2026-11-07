//! Source-backed policy for the fixed `[features]` candidates.

use anyhow::Context;
use anyhow::bail;
use codex_config::GuardianPolicyLoader;
use codex_config::config_toml::ConfigToml;
use codex_features::ComputerUseConfigToml;
use codex_features::Feature;
use codex_features::FeatureToml;
use codex_features::Features;
use codex_features::FeaturesToml;
use codex_features::GuardianV2ConfigToml;
use codex_features::GuardianV2ReviewScopeConfigToml;
use codex_features::RolloutBudgetConfigToml;
use codex_features::RuntimeAuthMode;
use codex_features::SUPPORTED_EXPERIMENTAL_FEATURE_ENABLEMENT;
use codex_features::SleepToolMode;
use codex_features::Stage;
use serde::Serialize;

use super::super::CodeModeConfig;
use super::super::CurrentTimeReminderConfig;
use super::super::DEFAULT_ASYNC_COMPACTION_THRESHOLD_PERCENT;
use super::super::ManagedFeatures;
use super::super::MultiAgentV2Config;
use super::super::RolloutBudgetConfig;
use super::super::ToolRegistryConfig;
use super::super::resolve_rollout_budget_config;
use super::FixedOption;
use super::OptionPath;
use super::Policy;

pub(super) fn classify_features(
    options: &[FixedOption],
) -> anyhow::Result<Vec<(OptionPath, Policy)>> {
    options
        .iter()
        .filter(|option| option.path.first().is_some_and(|part| part == "features"))
        .map(|option| Ok((option.path.clone(), classify(option)?)))
        .collect()
}

fn classify(option: &FixedOption) -> anyhow::Result<Policy> {
    let parts = option.path.iter().map(String::as_str).collect::<Vec<_>>();
    let policy = match parts.as_slice() {
        ["features", "apps_mcp_path_override", "enabled" | "path"] => {
            excluded("The apps MCP path override is removed and ignored.")
        }
        ["features", name] => return scalar(option, name),
        ["features", "token_budget", field] => token_budget_policy(option, field)?,
        ["features", "current_time_reminder", field] => current_time_policy(option, field)?,
        [
            "features",
            "guardianv2",
            "async_classifier_mode" | "free_guardian" | "thread_context",
        ] => excluded("This compatibility setting is ignored by Guardian."),
        ["features", "multi_agent_v2", "usage_hint_enabled"] => {
            excluded("This compatibility setting is ignored.")
        }
        [
            "features",
            section @ ("async_compaction"
            | "code_mode"
            | "code_mode_host"
            | "computer_use"
            | "guardianv2"
            | "guardianv3"
            | "multi_agent_v2"
            | "network_proxy"
            | "non_prefixed_mcp_tool_names"
            | "rollout_budget"
            | "runtime_agent_instances"
            | "sleep_tool"),
            "enabled",
        ]
        | [
            "features",
            section @ "context_management",
            "experimental_mode",
        ] => {
            let spec = option
                .feature
                .context("structured feature has no registry entry")?;
            if spec.key != *section {
                bail!("feature registry mismatch for {}", option.path.join("."));
            }
            active(spec.default_enabled)
        }
        [
            "features",
            "async_compaction",
            "model_async_compact_threshold_percent",
        ] => active(i64::from(DEFAULT_ASYNC_COMPACTION_THRESHOLD_PERCENT)),
        ["features", "code_mode", field] => code_mode_policy(field)?,
        ["features", "code_mode_host", "disable_in_process_fallback"] => {
            active(CodeModeConfig::default().disable_in_process_fallback)
        }
        ["features", "computer_use", field] => computer_use_policy(field)?,
        ["features", "guardianv2", field] => guardian_policy(field)?,
        ["features", "guardianv2", "review_scope", field] => guardian_scope_policy(field)?,
        ["features", "guardianv2", "transcript", field] => guardian_transcript_policy(field)?,
        ["features", "multi_agent_v2", field] => multi_agent_policy(field)?,
        ["features", "multi_agent_v2", "message_board_remote", field] => {
            remote_board_policy(field)?
        }
        ["features", "network_proxy", field] => network_proxy_policy(field)?,
        ["features", "non_prefixed_mcp_tool_names", "server_names"] => commented(
            toml::Value::Array(Vec::new()),
            "Omission applies the unprefixed naming mode to all servers; an explicit list selects servers instead.",
        ),
        ["features", "rollout_budget", field] => rollout_budget_policy(field)?,
        ["features", "runtime_agent_instances", "mode"] => {
            active(serialize(RuntimeAuthMode::default())?)
        }
        ["features", "sleep_tool", "mode"] => active(serialize(SleepToolMode::default())?),
        ["features", "tool_registry", "error_on_tool_collisions"] => {
            active(ToolRegistryConfig::default().error_on_tool_collisions)
        }
        [
            "features",
            "tool_registry",
            "turn_metadata_includes_tool_info",
        ] => active(ToolRegistryConfig::default().turn_metadata_includes_tool_info),
        _ => bail!(
            "unclassified feature config candidate: {}",
            option.path.join(".")
        ),
    };
    Ok(policy)
}

fn scalar(option: &FixedOption, name: &str) -> anyhow::Result<Policy> {
    let spec = option.feature.context("feature has no registry entry")?;
    if spec.key != name {
        return Ok(excluded(
            "A canonical feature key replaces this legacy alias.",
        ));
    }
    if matches!(spec.stage, Stage::Removed)
        || matches!(
            spec.id,
            Feature::WebSearchRequest | Feature::WebSearchCached
        )
    {
        return Ok(excluded(
            "This feature is removed or replaced by a current setting.",
        ));
    }
    if SUPPORTED_EXPERIMENTAL_FEATURE_ENABLEMENT.contains(&name) {
        return Ok(commented(
            toml::Value::Boolean(spec.default_enabled),
            "Omission allows the host to supply a runtime feature default; an explicit value takes precedence.",
        ));
    }
    if spec.id == Feature::UseLegacyLandlock {
        return Ok(commented(
            toml::Value::Boolean(spec.default_enabled),
            "An explicit legacy Landlock setting produces a deprecation notice even at its default value.",
        ));
    }
    if spec.id == Feature::SecretAuthStorage {
        return Ok(commented(
            toml::Value::Boolean(spec.default_enabled),
            "The default depends on the target platform.",
        ));
    }
    if spec.default_enabled && matches!(spec.stage, Stage::UnderDevelopment) {
        return Ok(commented(
            toml::Value::Boolean(spec.default_enabled),
            "Omission preserves the enabled default without an under-development feature warning.",
        ));
    }
    Ok(active(spec.default_enabled))
}

fn token_budget_policy(option: &FixedOption, field: &str) -> anyhow::Result<Policy> {
    let example = match field {
        "enabled" => toml::Value::Boolean(
            option
                .feature
                .context("missing token budget feature")?
                .default_enabled,
        ),
        "use_history_notes_extension" => toml::Value::Boolean(false),
        "reminder_threshold_tokens" | "auto_compact_fallback_buffer_tokens" => {
            toml::Value::Integer(1_000)
        }
        "reminder_message_template" => {
            toml::Value::String("Remaining tokens: {n_remaining}".into())
        }
        "guidance_message" => toml::Value::String("Budget guidance".into()),
        "auto_compact_fallback_prompt" => {
            toml::Value::String("Record the important context.".into())
        }
        _ => bail!("unclassified token budget field: {field}"),
    };
    Ok(commented(
        example,
        "Omission permits model-owned token-budget activation and defaults; an explicit table disables automatic activation.",
    ))
}

fn current_time_policy(option: &FixedOption, field: &str) -> anyhow::Result<Policy> {
    let defaults = CurrentTimeReminderConfig::default();
    let example = match field {
        "enabled" => toml::Value::Boolean(
            option
                .feature
                .context("missing current time feature")?
                .default_enabled,
        ),
        "reminder_interval_seconds" => serialize(defaults.reminder_interval_seconds)?,
        "clock_source" => serialize(defaults.clock_source)?,
        "delivery_mode" => serialize(defaults.delivery_mode)?,
        "sleep_tool" => toml::Value::Boolean(defaults.sleep_tool),
        _ => bail!("unclassified current time reminder field: {field}"),
    };
    Ok(commented(
        example,
        "Omission permits persistent-effort turns to enable their own time reminder and sleep defaults.",
    ))
}

fn code_mode_policy(field: &str) -> anyhow::Result<Policy> {
    let default = CodeModeConfig::default();
    Ok(match field {
        "default_exec_yield_time_ms" => active(serialize(default.default_exec_yield_time_ms)?),
        "experimental_show_cell_overhead" => active(default.experimental_show_cell_overhead),
        "excluded_tool_namespaces" => active(serialize(default.excluded_tool_namespaces)?),
        "direct_only_tool_namespaces" => active(serialize(default.direct_only_tool_namespaces)?),
        "tool_input_schema_max_bytes" => commented(
            toml::Value::Integer(16_000),
            "Omission leaves the tool schema budget to its consumer and server-specific limits.",
        ),
        _ => bail!("unclassified code mode field: {field}"),
    })
}

fn computer_use_policy(field: &str) -> anyhow::Result<Policy> {
    Ok(match field {
        "mcp_bin" | "sky_bin" => commented(
            toml::Value::String("/path/to/binary".into()),
            "The MCP and Sky binaries are selected as a pair from environment, package, or explicit configuration.",
        ),
        "temp_root" => commented(
            toml::Value::String("/path/to/session-temp".into()),
            "Omission uses the environment override or the platform temporary directory.",
        ),
        "xvfb" => active(ComputerUseConfigToml::DEFAULT_XVFB),
        "openbox" => active(ComputerUseConfigToml::DEFAULT_OPENBOX),
        "screenshot_dir" => active(ComputerUseConfigToml::DEFAULT_SCREENSHOT_DIR),
        "display_ready_timeout" => active(serialize(
            ComputerUseConfigToml::DEFAULT_DISPLAY_READY_TIMEOUT_MS,
        )?),
        "shutdown_grace_period" => active(serialize(
            ComputerUseConfigToml::DEFAULT_SHUTDOWN_GRACE_PERIOD_MS,
        )?),
        _ => bail!("unclassified computer use field: {field}"),
    })
}

fn guardian_policy(field: &str) -> anyhow::Result<Policy> {
    let example = match field {
        "transcript_mode" => {
            return Ok(active(serialize(
                codex_protocol::TranscriptFormat::default(),
            )?));
        }
        "persist_scores" => return Ok(active(GuardianV2ConfigToml::DEFAULT_PERSIST_SCORES)),
        "classifier_instructions" => toml::Value::String("Custom classifier instructions.".into()),
        "review_threshold" => toml::Value::Float(0.5),
        "reasoning_effort" => toml::Value::String("low".into()),
        "async_classifier_conversation_token_limit"
        | "max_action_tokens"
        | "max_classifier_instruction_tokens"
        | "max_parent_compaction_tokens"
        | "max_tool_call_lag" => toml::Value::Integer(1_000),
        "reuse_parent_compaction" => toml::Value::Boolean(true),
        _ => bail!("unclassified Guardian field: {field}"),
    };
    Ok(commented(
        example,
        "Omission permits Guardian's model-owned or conditional default.",
    ))
}

fn guardian_scope_policy(field: &str) -> anyhow::Result<Policy> {
    let mut config = GuardianV2ConfigToml {
        enabled: Some(true),
        ..Default::default()
    };
    if field == "sandboxed_exec_commands" {
        config.review_scope = Some(GuardianV2ReviewScopeConfigToml {
            computer_use_only: Some(false),
            ..Default::default()
        });
    }
    let feature = FeatureToml::Config(config);
    let policy = GuardianPolicyLoader::new(Some(&feature), &Default::default()).resolve(None);
    let default = match field {
        "computer_use_only" => policy.initial_cua_call,
        "sandboxed_exec_commands" => policy.sandboxed_exec_commands,
        _ => bail!("unclassified Guardian review scope field: {field}"),
    }
    .context("Guardian review scope default was not provided")?;
    Ok(active(default))
}

fn guardian_transcript_policy(field: &str) -> anyhow::Result<Policy> {
    let example = match field {
        "sources" => toml::Value::Array(vec![toml::Value::String("tool_calls".into())]),
        "include_images" => toml::Value::Boolean(true),
        "max_message_entry_tokens"
        | "max_message_transcript_tokens"
        | "max_recent_non_user_entries"
        | "max_tool_entry_tokens"
        | "max_tool_transcript_tokens" => toml::Value::Integer(1_000),
        _ => bail!("unclassified Guardian transcript field: {field}"),
    };
    Ok(commented(
        example,
        "Omission permits the selected model to supply this transcript setting.",
    ))
}

fn multi_agent_policy(field: &str) -> anyhow::Result<Policy> {
    let default = MultiAgentV2Config::default();
    Ok(match field {
        "policy" => active(serialize(default.policy)?),
        "max_concurrent_threads_per_session" => commented(
            serialize(default.max_concurrent_threads_per_session)?,
            "Omission may inherit the agents concurrency limit plus the root thread.",
        ),
        "min_wait_timeout_ms" => active(default.min_wait_timeout_ms),
        "max_wait_timeout_ms" => active(default.max_wait_timeout_ms),
        "default_wait_timeout_ms" => active(default.default_wait_timeout_ms),
        "preserve_fork_prefix" => active(default.preserve_fork_prefix),
        "tool_namespace" => active(
            default
                .tool_namespace
                .context("default V2 tool namespace is absent")?,
        ),
        "hide_spawn_agent_metadata" => active(default.hide_spawn_agent_metadata),
        "expose_spawn_agent_model_overrides" => active(default.expose_spawn_agent_model_overrides),
        "wait_agent_enabled" => active(default.wait_agent_enabled),
        "disable_native_tools" => active(default.disable_native_tools),
        "disable_direct_message" => active(default.disable_direct_message),
        "message_board_in_memory" => active(default.message_board_in_memory),
        "non_code_mode_only" => active(default.non_code_mode_only),
        "usage_hint_text"
        | "root_agent_usage_hint_text"
        | "subagent_usage_hint_text"
        | "subagent_developer_instructions"
        | "multi_agent_mode_hint_text" => commented(
            toml::Value::String("Custom instructions".into()),
            "Omission preserves the built-in or inherited instructions.",
        ),
        "subagent_instructions_file" => commented(
            toml::Value::String("/path/to/instructions.md".into()),
            "Omission does not load a subagent instructions file.",
        ),
        _ => bail!("unclassified multi-agent V2 field: {field}"),
    })
}

fn remote_board_policy(field: &str) -> anyhow::Result<Policy> {
    let example = match field {
        "url" => "https://example.invalid/board",
        "bearer_token" => "replace-with-token",
        "bearer_token_env_var" => "BOARD_TOKEN",
        _ => bail!("unclassified remote message board field: {field}"),
    };
    Ok(commented(
        toml::Value::String(example.into()),
        "No remote message board is configured by default.",
    ))
}

fn network_proxy_policy(field: &str) -> anyhow::Result<Policy> {
    let example = match field {
        "credential_broker" => {
            return Ok(commented(
                toml::Value::Boolean(
                    codex_network_proxy::NetworkProxyConfig::default().credential_broker,
                ),
                "An explicit broker setting is retained by feature-toggle edits; omission leaves it unconfigured.",
            ));
        }
        "domains" | "unix_sockets" | "credentials" => {
            return Ok(commented(
                toml::Value::Table(Default::default()),
                "Omission preserves the selected permission profile and its network and credential settings.",
            ));
        }
        "proxy_url" | "socks_url" => toml::Value::String("http://127.0.0.1:8080".into()),
        "mode" => toml::Value::String("full".into()),
        "allow_local_binding"
        | "allow_upstream_proxy"
        | "dangerously_allow_all_unix_sockets"
        | "dangerously_allow_non_loopback_proxy"
        | "enable_socks5"
        | "enable_socks5_udp" => toml::Value::Boolean(false),
        _ => bail!("unclassified network proxy field: {field}"),
    };
    Ok(commented(
        example,
        "Omission preserves the selected permission profile or sandbox-specific network setting.",
    ))
}

fn rollout_budget_policy(field: &str) -> anyhow::Result<Policy> {
    let default = match field {
        "enforce_limit" | "sampling_token_weight" | "prefill_token_weight" => {
            Some(resolve_rollout_defaults()?)
        }
        _ => None,
    };
    Ok(match field {
        "enforce_limit" => active(
            default
                .context("missing rollout budget defaults")?
                .enforce_limit,
        ),
        "sampling_token_weight" => active(
            default
                .context("missing rollout budget defaults")?
                .sampling_token_weight,
        ),
        "prefill_token_weight" => active(
            default
                .context("missing rollout budget defaults")?
                .prefill_token_weight,
        ),
        "limit_tokens" => commented(
            toml::Value::Integer(100_000),
            "A rollout budget limit is required when the feature is enabled.",
        ),
        "reminder_at_remaining_tokens" => commented(
            toml::Value::Array(vec![toml::Value::Integer(10_000)]),
            "Reminder thresholds are required when the feature is enabled and must be below its limit.",
        ),
        _ => bail!("unclassified rollout budget field: {field}"),
    })
}

fn resolve_rollout_defaults() -> anyhow::Result<RolloutBudgetConfig> {
    let mut features = Features::with_defaults();
    features.enable(Feature::RolloutBudget);
    let features = ManagedFeatures::from_configured(features, None)?;
    let mut feature_config = FeaturesToml::default();
    feature_config.rollout_budget = Some(FeatureToml::Config(RolloutBudgetConfigToml {
        limit_tokens: Some(1),
        reminder_at_remaining_tokens: Some(Vec::new()),
        ..Default::default()
    }));
    let config = ConfigToml {
        features: Some(feature_config),
        ..Default::default()
    };
    resolve_rollout_budget_config(&config, &features)?
        .context("rollout budget defaults were not resolved")
}

fn serialize(value: impl Serialize) -> anyhow::Result<toml::Value> {
    Ok(toml::Value::try_from(value)?)
}

fn active(value: impl Into<toml::Value>) -> Policy {
    Policy::Active(value.into())
}

fn commented(example: toml::Value, reason: &str) -> Policy {
    Policy::Commented {
        example,
        reason: reason.into(),
    }
}

fn excluded(reason: &str) -> Policy {
    Policy::Excluded {
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use codex_features::FeatureConfigSource;
    use codex_features::FeatureOverrides;

    fn candidate(parts: &[&str]) -> FixedOption {
        let path: OptionPath = parts.iter().map(|part| (*part).to_string()).collect();
        FixedOption {
            feature: super::super::feature_for_path(&path),
            path,
            schema: serde_json::json!({ "type": "boolean" }),
        }
    }

    fn policy(parts: &[&str]) -> Policy {
        classify(&candidate(parts)).expect("known feature policy")
    }

    #[test]
    fn registry_defaults_preserve_effective_scalar_settings() {
        for feature in [
            Feature::ShellTool,
            Feature::PluginAutoSync,
            Feature::LocalThreadStoreCompression,
        ] {
            let option = candidate(&["features", feature.key()]);
            let Policy::Active(toml::Value::Boolean(value)) = classify(&option).unwrap() else {
                panic!("{} must be an active scalar", feature.key());
            };
            let defaults = Features::from_sources(
                FeatureConfigSource::default(),
                FeatureConfigSource::default(),
                FeatureOverrides::default(),
            );
            let explicit = FeaturesToml::from(BTreeMap::from([(feature.key().to_string(), value)]));
            let configured = Features::from_sources(
                FeatureConfigSource {
                    features: Some(&explicit),
                    ..Default::default()
                },
                FeatureConfigSource::default(),
                FeatureOverrides::default(),
            );
            assert_eq!(configured, defaults, "{}", feature.key());
        }
        assert_eq!(policy(&["features", "plugin_auto_sync"]), active(false));
        assert_eq!(
            policy(&["features", "local_thread_store_compression"]),
            active(false)
        );
    }

    #[test]
    fn live_scalar_defaults_preserve_the_complete_feature_state() -> anyhow::Result<()> {
        let defaults = Features::from_sources(
            FeatureConfigSource::default(),
            FeatureConfigSource::default(),
            FeatureOverrides::default(),
        );
        assert!(
            codex_features::unstable_features_warning_event(None, false, &defaults, "config.toml")
                .is_none()
        );
        for option in super::super::fixed_options()?.iter().filter(|option| {
            option.path.len() == 2 && option.path.first().is_some_and(|part| part == "features")
        }) {
            let Policy::Active(value) = classify(option)? else {
                continue;
            };
            let toml::Value::Boolean(value) = value else {
                bail!(
                    "scalar feature policy is not boolean: {}",
                    option.path.join(".")
                );
            };
            let configured = FeaturesToml::from(BTreeMap::from([(option.path[1].clone(), value)]));
            let result = Features::from_sources(
                FeatureConfigSource {
                    features: Some(&configured),
                    ..Default::default()
                },
                FeatureConfigSource::default(),
                FeatureOverrides::default(),
            );
            assert_eq!(result, defaults, "{}", option.path.join("."));
            let effective =
                toml::Table::from_iter([(option.path[1].clone(), toml::Value::Boolean(value))]);
            assert!(
                codex_features::unstable_features_warning_event(
                    Some(&effective),
                    false,
                    &result,
                    "config.toml",
                )
                .is_none(),
                "{} produces an unstable feature warning",
                option.path.join(".")
            );
        }
        assert!(matches!(
            policy(&["features", Feature::InstantInterrupt.key()]),
            Policy::Commented {
                example: toml::Value::Boolean(true),
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn host_runtime_features_do_not_become_explicit_defaults() {
        for name in SUPPORTED_EXPERIMENTAL_FEATURE_ENABLEMENT {
            let option = candidate(&["features", name]);
            let spec = option.feature.expect("runtime feature must be registered");
            let disposition = classify(&option).unwrap();
            if matches!(spec.stage, Stage::Removed) {
                assert!(matches!(disposition, Policy::Excluded { .. }), "{name}");
            } else {
                assert!(matches!(disposition, Policy::Commented { .. }), "{name}");
            }
        }
    }

    #[test]
    fn replaced_and_ignored_settings_are_excluded() {
        for parts in [
            &["features", "remote_control"][..],
            &["features", "remote_compaction_v2"][..],
            &["features", "transcript_v2"][..],
            &["features", "web_search_request"][..],
            &["features", "guardianv2", "thread_context"][..],
            &["features", "guardianv2", "async_classifier_mode"][..],
            &["features", "guardianv2", "free_guardian"][..],
            &["features", "multi_agent_v2", "usage_hint_enabled"][..],
        ] {
            assert!(
                matches!(policy(parts), Policy::Excluded { .. }),
                "{parts:?}"
            );
        }
        for feature in [
            Feature::RemoteControl,
            Feature::RemoteCompactionV2,
            Feature::GuardianThreadContext,
        ] {
            let mut configured = Features::with_defaults();
            let before = configured.enabled(feature);
            configured.apply_map(&BTreeMap::from([(feature.key().to_string(), !before)]));
            assert_eq!(configured.enabled(feature), before, "{}", feature.key());
        }
    }

    #[test]
    fn legacy_landlock_remains_available_without_a_spurious_notice() {
        let defaults = Features::from_sources(
            FeatureConfigSource::default(),
            FeatureConfigSource::default(),
            FeatureOverrides::default(),
        );
        let explicit = FeaturesToml::from(BTreeMap::from([(
            Feature::UseLegacyLandlock.key().to_string(),
            Feature::UseLegacyLandlock.default_enabled(),
        )]));
        let configured = Features::from_sources(
            FeatureConfigSource {
                features: Some(&explicit),
                ..Default::default()
            },
            FeatureConfigSource::default(),
            FeatureOverrides::default(),
        );
        assert_eq!(defaults.legacy_feature_usages().count(), 0);
        assert_eq!(configured.legacy_feature_usages().count(), 1);
        assert!(matches!(
            policy(&["features", "use_legacy_landlock"]),
            Policy::Commented { .. }
        ));
    }

    #[test]
    fn absence_sensitive_feature_tables_stay_commented() {
        for parts in [
            &["features", "token_budget", "enabled"][..],
            &["features", "token_budget", "use_history_notes_extension"][..],
            &["features", "current_time_reminder", "enabled"][..],
            &["features", "current_time_reminder", "sleep_tool"][..],
            &[
                "features",
                "multi_agent_v2",
                "max_concurrent_threads_per_session",
            ][..],
            &["features", "non_prefixed_mcp_tool_names", "server_names"][..],
            &["features", "network_proxy", "allow_local_binding"][..],
            &["features", "network_proxy", "credential_broker"][..],
            &["features", "network_proxy", "domains"][..],
            &["features", "network_proxy", "unix_sockets"][..],
            &["features", "network_proxy", "credentials"][..],
            &["features", "use_legacy_landlock"][..],
        ] {
            assert!(
                matches!(policy(parts), Policy::Commented { .. }),
                "{parts:?}"
            );
        }
    }

    #[test]
    fn unknown_paths_fail_loudly() {
        assert!(classify(&candidate(&["features", "code_mode", "unknown"])).is_err());
    }

    #[test]
    fn live_feature_candidates_are_complete_and_renderable() -> anyhow::Result<()> {
        let options = super::super::fixed_options()?;
        let features = options
            .iter()
            .filter(|option| option.path.first().is_some_and(|part| part == "features"))
            .cloned()
            .collect::<Vec<_>>();
        let policies = classify_features(&options)?;
        let finalized = super::super::finalize_options(&features, policies)?;
        let rendered = super::super::render_finalized(&finalized)?;
        let _: ConfigToml = toml::from_str(&rendered)?;
        Ok(())
    }
}
