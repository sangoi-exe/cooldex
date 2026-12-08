//! Source-backed policies for fixed integration and permission settings.

use anyhow::bail;
use codex_config::config_toml::RealtimeConfig;
use codex_config::types::AuthCredentialsStoreMode;
use codex_config::types::OAuthCredentialsStoreMode;
use codex_config::types::OtelConfig;
use codex_config::types::PluginsConfigToml;
use codex_mcp::DEFAULT_OPTIONAL_MCP_STARTUP_GRACE;
use serde::Serialize;

use super::FixedOption;
use super::OptionPath;
use super::Policy;

const ROOTS: &[&str] = &[
    "allow_symlinked_codex_home",
    "apps",
    "apps_mcp_product_sku",
    "audio",
    "browser_use",
    "chatgpt_base_url",
    "cli_auth_credentials_store",
    "cloud",
    "computer_use",
    "daybreak",
    "desktop",
    "experimental_realtime_start_instructions",
    "experimental_realtime_webrtc_call_base_url",
    "experimental_realtime_ws_backend_prompt",
    "experimental_realtime_ws_base_url",
    "experimental_realtime_ws_model",
    "experimental_realtime_ws_startup_context",
    "forced_chatgpt_workspace_id",
    "forced_login_method",
    "hooks",
    "marketplaces",
    "mcp_enterprise_managed_auth",
    "mcp_oauth_callback_port",
    "mcp_oauth_callback_url",
    "mcp_oauth_credentials_store",
    "mcp_optional_startup_grace_ms",
    "mcp_servers",
    "model_providers",
    "openai_base_url",
    "otel",
    "permissions",
    "plugins",
    "projects",
    "realtime",
    "skills",
    "tool_suggest",
    "tools",
    "whatsapp",
    "windows",
];

pub(super) fn policies(candidates: &[FixedOption]) -> anyhow::Result<Vec<(OptionPath, Policy)>> {
    candidates
        .iter()
        .filter(|candidate| {
            candidate
                .path
                .first()
                .is_some_and(|root| ROOTS.contains(&root.as_str()))
        })
        .map(|candidate| Ok((candidate.path.clone(), classify(candidate)?)))
        .collect()
}

fn classify(candidate: &FixedOption) -> anyhow::Result<Policy> {
    let path: Vec<_> = candidate.path.iter().map(String::as_str).collect();
    let otel = OtelConfig::default();
    let realtime = RealtimeConfig::default();
    Ok(match path.as_slice() {
        ["allow_symlinked_codex_home"] => active(false)?,
        [
            "apps",
            "_default",
            "enabled" | "destructive_enabled" | "open_world_enabled",
        ] => commented(
            true,
            "An apps default table overrides source enablement even for otherwise unconfigured apps.",
        )?,
        ["apps", "_default", "approvals_reviewer"] => commented(
            "user",
            "Omission inherits the thread reviewer; an apps default table also overrides source enablement.",
        )?,
        ["apps", "_default", "default_tools_approval_mode"] => commented(
            "auto",
            "Omission retains app/tool overrides and automatic approval defaults; an apps default table also overrides source enablement.",
        )?,
        ["apps_mcp_product_sku"] => commented(
            "product-sku",
            "No product SKU is forwarded unless one is configured.",
        )?,
        ["audio", "microphone" | "speaker"] => commented(
            "device name",
            "Omission lets the host select its audio device.",
        )?,
        ["audio", "microphone_channel"] => commented(
            1,
            "Omission mixes all input channels; explicit channel numbers are one-based.",
        )?,
        ["browser_use", "allow_history_access"] => commented(
            false,
            "Omission leaves this preference unset; managed and client policy may apply.",
        )?,
        [
            "browser_use",
            "default_origin_policy",
            "access" | "downloads" | "full_cdp_access" | "uploads",
        ] => commented(
            "deny",
            "Omission leaves this origin preference unset; managed and client policy may apply.",
        )?,
        ["browser_use", "origins"] => commented(
            toml::Table::new(),
            "Omission leaves origin-specific preferences unset; managed and client policy may apply.",
        )?,
        ["chatgpt_base_url"] => commented(
            super::super::DEFAULT_CHATGPT_BASE_URL,
            "Omission keeps default auth-aware routing; an explicitly configured URL selects configured routing.",
        )?,
        ["cli_auth_credentials_store"] => active(AuthCredentialsStoreMode::default())?,
        ["cloud", "skills", "enabled"] => active(true)?,
        ["computer_use", "default_app_access"] => commented(
            "deny",
            "Omission leaves this preference unset; managed and client policy may apply.",
        )?,
        ["computer_use", "macos", "bundle_ids"] | ["computer_use", "windows", "aumids"] => {
            commented(
                toml::Table::new(),
                "Omission leaves application-specific preferences unset; managed and client policy may apply.",
            )?
        }
        ["computer_use", "windows", "exes"] => commented(
            Vec::<String>::new(),
            "Executable rules are named application entries, not global defaults.",
        )?,
        ["daybreak"] => active(false)?,
        ["desktop"] => commented(
            toml::Table::new(),
            "Desktop settings are application-owned and may be constrained by managed storage requirements.",
        )?,
        ["experimental_realtime_start_instructions"] => commented(
            "Custom realtime instructions.",
            "Omission keeps the built-in realtime start instructions.",
        )?,
        ["experimental_realtime_webrtc_call_base_url"] => commented(
            "https://example.com",
            "Omission uses the selected provider for WebRTC call creation.",
        )?,
        ["experimental_realtime_ws_backend_prompt"] => commented(
            "Custom realtime backend instructions.",
            "Omission leaves realtime backend instructions to the active request and transport.",
        )?,
        ["experimental_realtime_ws_base_url"] => commented(
            "wss://example.com",
            "Omission uses the selected provider and transport URL.",
        )?,
        ["experimental_realtime_ws_model"] => commented(
            "realtime-model",
            "Omission selects the model from the request or realtime version.",
        )?,
        ["experimental_realtime_ws_startup_context"] => commented(
            "Custom startup context.",
            "Omission permits synthesized startup context; an empty override disables it.",
        )?,
        ["forced_chatgpt_workspace_id"] => commented(
            "123e4567-e89b-42d3-a456-426614174000",
            "Omission adds no user-level workspace restriction.",
        )?,
        ["forced_login_method"] => commented(
            "chatgpt",
            "Omission adds no user-level login method restriction.",
        )?,
        [
            "hooks",
            "Interrupt" | "PermissionRequest" | "PostCompact" | "PostModelRequest" | "PostToolUse"
            | "PreCompact" | "PreModelRequest" | "PreToolUse" | "SessionEnd" | "SessionStart"
            | "Stop" | "SubagentStart" | "SubagentStop" | "UserPromptSubmit",
        ] => commented(
            Vec::<String>::new(),
            "Hooks are configured handler entries; an explicit array can replace another layer's entries.",
        )?,
        ["hooks", "state"] => {
            excluded("Hook trust and enablement state belongs to individual hooks.")
        }
        ["marketplaces" | "mcp_servers" | "model_providers" | "permissions"] => {
            excluded("Named instance entries are not global defaults.")
        }
        ["mcp_enterprise_managed_auth", "idp", "client_id"] => commented(
            "client-id",
            "Enterprise identity settings require a real issuer and client registration.",
        )?,
        ["mcp_enterprise_managed_auth", "idp", "client_secret"] => commented(
            "replace-with-secret",
            "Omission selects a public client; confidential clients require a provisioned secret.",
        )?,
        ["mcp_enterprise_managed_auth", "idp", "issuer"] => commented(
            "https://idp.example.com",
            "Enterprise identity settings require a real issuer and client registration.",
        )?,
        [
            "mcp_enterprise_managed_auth",
            "idp",
            "token_endpoint_auth_method",
        ] => commented(
            "client_secret_basic",
            "The authentication method is conditional on a configured client secret.",
        )?,
        ["mcp_oauth_callback_port"] => commented(
            1455,
            "Omission lets the operating system choose an ephemeral callback port.",
        )?,
        ["mcp_oauth_callback_url"] => commented(
            "http://127.0.0.1:1455/callback",
            "Omission uses the local callback listener address.",
        )?,
        ["mcp_oauth_credentials_store"] => active(OAuthCredentialsStoreMode::default())?,
        ["mcp_optional_startup_grace_ms"] => active(i64::try_from(
            DEFAULT_OPTIONAL_MCP_STARTUP_GRACE.as_millis(),
        )?)?,
        ["openai_base_url"] => commented(
            "https://api.example.com/v1",
            "Omission uses the selected provider's endpoint and leaves the broker override unset.",
        )?,
        ["otel", "environment"] => active(otel.environment)?,
        ["otel", "exporter"] => active(otel.exporter)?,
        ["otel", "trace_exporter"] => active(otel.trace_exporter)?,
        ["otel", "metrics_exporter"] => active(otel.metrics_exporter)?,
        ["otel", "log_agent_responses"] => active(otel.log_agent_responses)?,
        ["otel", "log_guardian_assessments"] => active(otel.log_guardian_assessments)?,
        ["otel", "log_sse_deltas"] => active(otel.log_sse_deltas)?,
        ["otel", "log_user_prompt"] => active(otel.log_user_prompt)?,
        ["otel", "span_attributes"] => active(otel.span_attributes)?,
        ["otel", "tracestate"] => active(otel.tracestate)?,
        ["otel", "tool_result", "max_bytes"] => active(otel.tool_result.max_bytes)?,
        [
            "otel",
            "exporter" | "trace_exporter" | "metrics_exporter",
            "otlp-http" | "otlp-grpc",
            "endpoint",
        ] => commented(
            "https://otel.example.com",
            "An OTLP endpoint selects an alternate exporter; replace the scalar exporter setting when configuring it.",
        )?,
        [
            "otel",
            "exporter" | "trace_exporter" | "metrics_exporter",
            "otlp-http" | "otlp-grpc",
            "headers",
        ] => commented(
            toml::Table::new(),
            "Headers apply only to an explicitly configured OTLP exporter.",
        )?,
        [
            "otel",
            "exporter" | "trace_exporter" | "metrics_exporter",
            "otlp-http",
            "protocol",
        ] => commented(
            "binary",
            "An OTLP HTTP exporter requires an explicit protocol and endpoint.",
        )?,
        [
            "otel",
            "exporter" | "trace_exporter" | "metrics_exporter",
            "otlp-http" | "otlp-grpc",
            "tls",
            "ca-certificate" | "client-certificate" | "client-private-key",
        ] => commented(
            "/path/to/certificate-or-key",
            "TLS files are host-specific and apply only to an explicitly configured OTLP exporter.",
        )?,
        ["plugins", "_default", "enabled"] => {
            active(PluginsConfigToml::default().allows_plugin(""))?
        }
        ["projects", "trust_level"] => commented(
            "untrusted",
            "Omission leaves projects without an applicable decision undecided; an explicit value sets the global trust default.",
        )?,
        ["realtime", "transport"] => commented(
            realtime.transport,
            "The inspected realtime start path selects request transport; other effects of this setting are not established.",
        )?,
        ["realtime", "type"] => active(realtime.session_type)?,
        ["realtime", "version"] => active(realtime.version)?,
        ["realtime", "voice"] => commented(
            codex_protocol::protocol::RealtimeVoicesList::builtin().default_v2,
            "Omission selects a voice for the active realtime version; this v2 example may not support other versions.",
        )?,
        ["skills", "bundled", "enabled"] => {
            active(codex_config::types::BundledSkillsConfig::default().enabled)?
        }
        ["skills", "config"] => excluded(
            "Skill selector entries belong to the user config appendix; omission leaves skills disabled until explicitly selected.",
        ),
        ["skills", "include_instructions"] => active(true)?,
        ["skills", "max_context_tokens"] => commented(
            1_000,
            "Omission derives the skill catalog budget from the active model context window.",
        )?,
        ["tool_suggest", "disabled_tools" | "discoverables"] => commented(
            Vec::<String>::new(),
            "Tool suggestions contain named entries; an empty list does not define one.",
        )?,
        ["tools", "client_search_provider"] => commented(
            "standalone",
            "Omission leaves the client provider preference unset.",
        )?,
        ["tools", "experimental_request_user_input", "enabled"] => active(true)?,
        ["tools", "update_plan", "enabled"] => active(false)?,
        ["tools", "web_search", "allowed_domains"] => commented(
            Vec::<String>::new(),
            "Omission leaves search domains unrestricted by this setting; an explicit list is a filter.",
        )?,
        ["tools", "web_search", "context_size"] => commented(
            "medium",
            "Omission leaves the search context size to the service.",
        )?,
        ["tools", "web_search", "location", "city"] => commented(
            "New York",
            "Omission does not provide an explicit search city.",
        )?,
        ["tools", "web_search", "location", "country"] => commented(
            "US",
            "Omission does not provide an explicit search country.",
        )?,
        ["tools", "web_search", "location", "region"] => commented(
            "New York",
            "Omission does not provide an explicit search region.",
        )?,
        ["tools", "web_search", "location", "timezone"] => commented(
            "America/New_York",
            "Omission does not provide an explicit search timezone.",
        )?,
        ["whatsapp", "target_number"] => commented(
            "+15551234567",
            "The personal channel is disabled until the base user config explicitly supplies a target and Chromium path.",
        )?,
        ["whatsapp", "chromium_path"] => commented(
            "/usr/bin/chromium",
            "The personal channel requires an explicitly configured absolute Chromium path.",
        )?,
        ["whatsapp", "enabled"] => commented(
            true,
            "The configured personal channel is enabled by default; omission alone does not configure it.",
        )?,
        ["whatsapp", "include_subagent_messages"] => commented(
            false,
            "Spawned agents' assistant text is not mirrored unless explicitly enabled in the base user config.",
        )?,
        ["windows", "allow_mxc"] => active(true)?,
        ["windows", "sandbox"] => commented(
            "elevated",
            "Omission leaves the mode to legacy settings, platform selection, and managed policy.",
        )?,
        _ => bail!(
            "unclassified integration config candidate: {}",
            candidate.path.join(".")
        ),
    })
}

fn active(value: impl Serialize) -> anyhow::Result<Policy> {
    Ok(Policy::Active(toml::Value::try_from(value)?))
}

fn commented(value: impl Serialize, reason: &str) -> anyhow::Result<Policy> {
    Ok(Policy::Commented {
        example: toml::Value::try_from(value)?,
        reason: reason.to_string(),
    })
}

fn excluded(reason: &str) -> Policy {
    Policy::Excluded {
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::finalize_options;
    use super::super::fixed_options;
    use super::super::render_finalized;
    use super::*;
    use codex_config::SkillConfigRules;
    use codex_config::config_toml::ConfigToml;

    fn owned(options: &[FixedOption]) -> Vec<FixedOption> {
        options
            .iter()
            .filter(|option| {
                option
                    .path
                    .first()
                    .is_some_and(|root| ROOTS.contains(&root.as_str()))
            })
            .cloned()
            .collect()
    }

    fn policy<'a>(policies: &'a [(OptionPath, Policy)], path: &[&str]) -> &'a Policy {
        &policies
            .iter()
            .find(|(candidate, _)| {
                candidate
                    .iter()
                    .map(String::as_str)
                    .eq(path.iter().copied())
            })
            .expect("integration candidate must be classified")
            .1
    }

    #[test]
    fn current_integration_candidates_are_complete_and_renderable() -> anyhow::Result<()> {
        let candidates = owned(&fixed_options()?);
        let policies = policies(&candidates)?;
        let entries = finalize_options(&candidates, policies)?;
        let rendered = render_finalized(&entries)?;
        let _: ConfigToml = toml::from_str(&rendered)?;
        Ok(())
    }

    #[test]
    fn plugin_and_skill_defaults_keep_inventory_unset() -> anyhow::Result<()> {
        let candidates = owned(&fixed_options()?);
        let policies = policies(&candidates)?;
        assert_eq!(
            policy(&policies, &["plugins", "_default", "enabled"]),
            &active(false)?
        );
        assert_eq!(
            policy(&policies, &["cloud", "skills", "enabled"]),
            &active(true)?
        );
        assert!(matches!(
            policy(&policies, &["skills", "config"]),
            Policy::Excluded { .. }
        ));
        let rendered = render_finalized(&finalize_options(&candidates, policies)?)?;
        let parsed: ConfigToml = toml::from_str(&rendered)?;
        assert!(!parsed.plugins.allows_plugin("installed@marketplace"));
        assert!(!SkillConfigRules::default().is_skill_enabled("installed", std::iter::empty()));
        assert!(parsed.plugins.plugins.is_empty());
        assert!(parsed.skills.as_ref().unwrap().config.is_empty());
        assert!(
            parsed
                .cloud
                .as_ref()
                .unwrap()
                .skills
                .as_ref()
                .unwrap()
                .enabled
                .unwrap()
        );
        assert!(
            parsed
                .skills
                .as_ref()
                .unwrap()
                .bundled
                .as_ref()
                .unwrap()
                .enabled
        );

        let configured: PluginsConfigToml = toml::from_str(
            "[_default]\nenabled = false\n[\"chosen@marketplace\"]\nenabled = true\n",
        )?;
        assert!(configured.allows_plugin("chosen@marketplace"));
        assert!(!configured.allows_plugin("other@marketplace"));
        Ok(())
    }

    #[test]
    fn presence_sensitive_settings_remain_inactive() -> anyhow::Result<()> {
        let candidates = owned(&fixed_options()?);
        let policies = policies(&candidates)?;
        for path in [
            &["apps", "_default", "enabled"][..],
            &["apps", "_default", "destructive_enabled"],
            &["apps", "_default", "open_world_enabled"],
            &["apps", "_default", "approvals_reviewer"],
            &["apps", "_default", "default_tools_approval_mode"],
            &["projects", "trust_level"],
            &["chatgpt_base_url"],
            &["mcp_oauth_callback_port"],
            &["desktop"],
            &["browser_use", "origins"],
            &["computer_use", "macos", "bundle_ids"],
            &["computer_use", "windows", "aumids"],
            &["otel", "exporter", "otlp-http", "headers"],
            &["realtime", "transport"],
            &["realtime", "voice"],
            &["tools", "web_search", "allowed_domains"],
            &["whatsapp", "enabled"],
        ] {
            assert!(
                matches!(policy(&policies, path), Policy::Commented { .. }),
                "{path:?}"
            );
        }
        let rendered = render_finalized(&finalize_options(&candidates, policies)?)?;
        let table: toml::Table = toml::from_str(&rendered)?;
        assert!(!table.contains_key("apps"));
        assert!(!table.contains_key("projects"));
        assert!(!table.contains_key("chatgpt_base_url"));
        assert!(!table.contains_key("mcp_oauth_callback_port"));
        assert!(!table.contains_key("whatsapp"));
        assert!(!table["realtime"].as_table().unwrap().contains_key("voice"));
        Ok(())
    }

    #[test]
    fn explicit_effective_defaults_match_resolvers() -> anyhow::Result<()> {
        let candidates = owned(&fixed_options()?);
        let policies = policies(&candidates)?;
        let rendered = render_finalized(&finalize_options(&candidates, policies)?)?;
        let configured: ConfigToml = toml::from_str(&rendered)?;
        let omitted = ConfigToml::default();
        assert_eq!(
            super::super::super::resolve_experimental_request_user_input_enabled(&configured),
            super::super::super::resolve_experimental_request_user_input_enabled(&omitted),
        );
        assert_eq!(
            super::super::super::resolve_update_plan_enabled(&configured),
            super::super::super::resolve_update_plan_enabled(&omitted),
        );
        for version in ["0.0.0", "1.0.0"] {
            assert_eq!(
                super::super::super::resolve_mcp_oauth_credentials_store_mode(
                    configured.mcp_oauth_credentials_store.unwrap_or_default(),
                    version,
                ),
                super::super::super::resolve_mcp_oauth_credentials_store_mode(
                    omitted.mcp_oauth_credentials_store.unwrap_or_default(),
                    version,
                ),
            );
        }
        let mut warnings = Vec::new();
        let resolved = super::super::super::otel::resolve_config(
            configured.otel.unwrap_or_default(),
            &mut warnings,
        );
        let baseline = super::super::super::otel::resolve_config(
            omitted.otel.unwrap_or_default(),
            &mut warnings,
        );
        assert_eq!(resolved, baseline);
        assert!(warnings.is_empty());
        Ok(())
    }

    #[test]
    fn unknown_owned_paths_fail_and_other_domains_are_untouched() {
        let candidate = |parts: &[&str]| FixedOption {
            path: parts.iter().map(|part| (*part).to_string()).collect(),
            schema: serde_json::json!({ "type": "boolean" }),
            feature: None,
        };
        let error = policies(&[candidate(&["projects", "future_setting"])])
            .expect_err("unknown owned paths must fail");
        assert!(
            error
                .to_string()
                .contains("unclassified integration config candidate")
        );
        assert!(
            policies(&[candidate(&["tui", "show_tooltips"])])
                .unwrap()
                .is_empty()
        );
    }
}
