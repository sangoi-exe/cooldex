//! Source-backed policies for fixed runtime and settings configuration options.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use anyhow::Context;
use anyhow::bail;
use codex_config::config_toml::AutoReviewToml;
use codex_config::config_toml::CircuitBreakAction;
use codex_config::config_toml::ConfigToml;
use codex_config::config_toml::ThreadStoreToml;
use codex_config::types::ApprovalsReviewer;
use codex_config::types::History;
use codex_config::types::MemoriesConfig;
use codex_config::types::MemoryVersion;
use codex_config::types::SandboxWorkspaceWrite;
use codex_config::types::ShellEnvironmentPolicyToml;
use codex_config::types::UriBasedFileOpener;
use codex_model_provider_info::OLLAMA_OSS_PROVIDER_ID;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::config_types::Personality;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::config_types::SandboxMode;
use codex_protocol::config_types::ShellEnvironmentPolicy;
use codex_protocol::config_types::Verbosity;
use codex_protocol::config_types::WebSearchMode;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::AskForApproval;
use serde::Serialize;

use super::super::AGENTS_MD_MAX_BYTES;
use super::super::BUILT_IN_WORKSPACE_PROFILE;
use super::super::DEFAULT_AGENT_INTERRUPT_MESSAGE_ENABLED;
use super::super::DEFAULT_AGENT_MAX_DEPTH;
use super::super::DEFAULT_AGENTS_ENABLED;
use super::super::DEFAULT_INCLUDE_APPS_INSTRUCTIONS;
use super::super::DEFAULT_INCLUDE_COLLABORATION_MODE_INSTRUCTIONS;
use super::super::DEFAULT_INCLUDE_ENVIRONMENT_CONTEXT;
use super::super::DEFAULT_INCLUDE_ENVIRONMENT_CONTEXT_TIME;
use super::super::DEFAULT_INCLUDE_GLOBAL_AGENTS_MD;
use super::super::DEFAULT_INCLUDE_PERMISSIONS_INSTRUCTIONS;
use super::super::DEFAULT_MAX_BACKGROUND_TERMINAL_TIMEOUT_MS;
use super::super::DEFAULT_MULTI_AGENT_V2_MAX_CONCURRENT_THREADS_PER_SESSION;
use super::super::DEFAULT_SUPPRESS_UNSTABLE_FEATURES_WARNING;
use super::super::DEFAULT_THREAD_UNLOAD_DELAY_SECS;
use super::super::MIN_EMPTY_YIELD_TIME_MS;
use super::super::resolve_feature_enabled;
use super::super::thread_store_config;
use super::FixedOption;
use super::OptionPath;
use super::Policy;

const ROOTS: &[&str] = &[
    "agents",
    "allow_login_shell",
    "analytics",
    "approval_policy",
    "approvals_reviewer",
    "auto_review",
    "background_terminal_max_timeout",
    "check_for_update_on_startup",
    "compact_prompt",
    "default_permissions",
    "developer_instructions",
    "developer_instructions_file",
    "experimental_compact_prompt_file",
    "experimental_thread_store",
    "experimental_use_unified_exec_tool",
    "feedback",
    "file_opener",
    "ghost_snapshot",
    "goals",
    "hide_agent_reasoning",
    "history",
    "include_apps_instructions",
    "include_collaboration_mode_instructions",
    "include_environment_context",
    "include_environment_context_time",
    "include_global_agents_md",
    "include_permissions_instructions",
    "instructions",
    "log_dir",
    "memories",
    "model",
    "model_auto_compact_token_limit",
    "model_auto_compact_token_limit_scope",
    "model_catalog_json",
    "model_context_window",
    "model_instructions_file",
    "model_post_turn_compact_threshold_percent",
    "model_provider",
    "model_reasoning_effort",
    "model_reasoning_summary",
    "model_verbosity",
    "notice",
    "notify",
    "orchestrator",
    "oss_provider",
    "personality",
    "plan_mode_reasoning_effort",
    "post_compact_recovery_instructions",
    "profile",
    "profiles",
    "project_doc_fallback_filenames",
    "project_doc_max_bytes",
    "project_root_markers",
    "responses_api_metadata",
    "review_model",
    "sandbox_mode",
    "sandbox_workspace_write",
    "service_tier",
    "shell_environment_policy",
    "show_raw_agent_reasoning",
    "sqlite_home",
    "suppress_unstable_features_warning",
    "thread_unload_delay_secs",
    "tool_output_token_limit",
    "web_search",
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
    Ok(match path.as_slice() {
        ["agents", field] => agent_policy(field)?,
        ["allow_login_shell" | "check_for_update_on_startup"] | ["feedback", "enabled"] => {
            commented(
                true,
                "Omission permits managed requirements without recording an explicit conflicting value.",
            )?
        }
        ["analytics", "enabled"] => commented(
            true,
            "The default depends on the client; an explicit value selects a machine-wide preference.",
        )?,
        ["approval_policy"] => commented(
            AskForApproval::OnRequest,
            "The effective policy depends on project trust and managed requirements; granular approval is an alternative.",
        )?,
        [
            "approval_policy",
            "granular",
            "mcp_elicitations"
            | "request_permissions"
            | "rules"
            | "sandbox_approval"
            | "skill_approval",
        ] => commented(
            true,
            "Granular approval selects a policy instead of the trust- and requirements-dependent default.",
        )?,
        ["approvals_reviewer"] => commented(
            ApprovalsReviewer::User,
            "Managed requirements may choose a different reviewer when no reviewer is explicit.",
        )?,
        ["auto_review", field] => auto_review_policy(field)?,
        ["background_terminal_max_timeout"] => {
            active(DEFAULT_MAX_BACKGROUND_TERMINAL_TIMEOUT_MS.max(MIN_EMPTY_YIELD_TIME_MS))?
        }
        ["compact_prompt"] => commented(
            "Custom compaction instructions.",
            "Omission leaves compaction instructions to the selected model and other configured sources.",
        )?,
        ["default_permissions"] => commented(
            BUILT_IN_WORKSPACE_PROFILE,
            "Omission permits trust, requirements, and existing permission syntax to select the profile.",
        )?,
        ["developer_instructions" | "instructions" | "post_compact_recovery_instructions"] => {
            commented(
                "Custom instructions.",
                "Omission leaves this instruction override unset.",
            )?
        }
        [
            "developer_instructions_file"
            | "experimental_compact_prompt_file"
            | "model_instructions_file",
        ] => commented(
            "/path/to/instructions.md",
            "Omission leaves this file override unset; other instruction sources retain their precedence.",
        )?,
        ["experimental_thread_store", "id"] => commented(
            "example-store",
            "An ID is required only when the in-memory thread store is selected; omission leaves the local default unchanged.",
        )?,
        ["experimental_thread_store", "type"] => active(default_thread_store_type()?)?,
        ["experimental_use_unified_exec_tool"] => {
            excluded("The canonical features.unified_exec setting replaces this legacy toggle.")
        }
        ["file_opener"] => active(UriBasedFileOpener::VsCode)?,
        [
            "ghost_snapshot",
            "disable_warnings" | "ignore_large_untracked_dirs" | "ignore_large_untracked_files",
        ] => excluded("Ghost snapshot settings are compatibility-only and have no runtime effect."),
        ["goals", "max_goal_token_budget"] => commented(
            100_000_i64,
            "Omission leaves the global goal token budget limit unset.",
        )?,
        ["hide_agent_reasoning"] => {
            let empty = ConfigToml::try_from(toml::Value::Table(Default::default()))?;
            active(
                empty
                    .hide_agent_reasoning
                    .context("missing serde default for hide_agent_reasoning")?,
            )?
        }
        ["history", "max_bytes"] => commented(
            1_000_000_i64,
            "Omission does not set a maximum history file size.",
        )?,
        ["history", "persistence"] => active(History::default().persistence)?,
        ["include_apps_instructions"] => active(DEFAULT_INCLUDE_APPS_INSTRUCTIONS)?,
        ["include_collaboration_mode_instructions"] => {
            active(DEFAULT_INCLUDE_COLLABORATION_MODE_INSTRUCTIONS)?
        }
        ["include_environment_context"] => active(DEFAULT_INCLUDE_ENVIRONMENT_CONTEXT)?,
        ["include_environment_context_time"] => active(DEFAULT_INCLUDE_ENVIRONMENT_CONTEXT_TIME)?,
        ["include_global_agents_md"] => active(DEFAULT_INCLUDE_GLOBAL_AGENTS_MD)?,
        ["include_permissions_instructions"] => active(DEFAULT_INCLUDE_PERMISSIONS_INSTRUCTIONS)?,
        ["log_dir"] => commented(
            "/path/to/logs",
            "An explicit directory can route SQLite logs there and enables a TUI text log; omission preserves the default routing.",
        )?,
        ["memories", field] => memories_policy(field)?,
        ["model" | "review_model"] => commented(
            "example-model",
            "Omission leaves model selection to the client or model catalog.",
        )?,
        ["model_auto_compact_token_limit"] => commented(
            100_000_i64,
            "Omission allows the selected model to supply its compaction limit.",
        )?,
        ["model_auto_compact_token_limit_scope"] => active(AutoCompactTokenLimitScope::default())?,
        ["model_catalog_json"] => commented(
            "/path/to/model-catalog.json",
            "Omission uses the available model catalog without a file override.",
        )?,
        ["model_context_window"] => commented(
            128_000_i64,
            "Omission allows the selected model to supply its context window.",
        )?,
        ["model_post_turn_compact_threshold_percent"] => active(u8::default())?,
        ["model_provider"] => commented(
            OPENAI_PROVIDER_ID,
            "Omission permits provider selection by the client and managed requirements.",
        )?,
        ["model_reasoning_effort" | "plan_mode_reasoning_effort"] => commented(
            ReasoningEffort::Medium,
            "Omission permits model or collaboration-mode reasoning defaults.",
        )?,
        ["model_reasoning_summary"] => commented(
            ReasoningSummary::Auto,
            "Omission leaves reasoning-summary selection to the model and client.",
        )?,
        ["model_verbosity"] => commented(
            Verbosity::Medium,
            "Omission leaves verbosity selection to the model and client.",
        )?,
        ["notice", field] => notice_policy(field)?,
        ["notice", "external_config_migration_prompts", "home"] => commented(
            false,
            "Omission leaves the persisted migration-prompt choice unset.",
        )?,
        [
            "notice",
            "external_config_migration_prompts",
            "home_last_prompted_at",
        ] => commented(
            1_700_000_000_i64,
            "Omission means no home migration-prompt time is recorded.",
        )?,
        [
            "notice",
            "external_config_migration_prompts",
            "projects" | "project_last_prompted_at",
        ] => excluded("Per-project migration prompt state is not a global default."),
        ["notify"] => commented(
            vec!["notify-command"],
            "Omission does not configure an external notification command.",
        )?,
        ["orchestrator", "mcp", "enabled"] => active(resolve_feature_enabled(None))?,
        ["orchestrator", "skills", "enabled"] => excluded(
            "This legacy orchestrator skills setting is ignored; cloud.skills replaces it.",
        ),
        ["oss_provider"] => commented(
            OLLAMA_OSS_PROVIDER_ID,
            "Omission leaves the local provider unselected until the client chooses one.",
        )?,
        ["personality"] => commented(
            Personality::None,
            "Omission leaves personality unset; none still removes the personality section from model instructions.",
        )?,
        ["profile"] => excluded(
            "Legacy profile selection in config.toml is rejected; select a profile file instead.",
        ),
        ["profiles"] => excluded("Named profile entries are not global defaults."),
        ["project_doc_fallback_filenames"] => active(Vec::<String>::new())?,
        ["project_doc_max_bytes"] => active(AGENTS_MD_MAX_BYTES)?,
        ["project_root_markers"] => active(codex_config::default_project_root_markers())?,
        ["responses_api_metadata"] => active(BTreeMap::<String, String>::new())?,
        ["sandbox_mode"] => commented(
            SandboxMode::WorkspaceWrite,
            "Omission permits trust and requirements to choose permissions; named profiles are an alternative.",
        )?,
        ["sandbox_workspace_write", field] => workspace_write_policy(field)?,
        ["service_tier"] => commented(
            "default",
            "An explicit standard tier overrides model or client tier selection; omission leaves it open.",
        )?,
        ["shell_environment_policy", field] => shell_policy(field)?,
        ["show_raw_agent_reasoning"] => commented(
            false,
            "Omission allows the caller's raw-reasoning override to take effect.",
        )?,
        ["sqlite_home"] => commented(
            "/path/to/sqlite",
            "Omission permits the environment, managed requirements, and Codex home to select SQLite storage.",
        )?,
        ["suppress_unstable_features_warning"] => {
            active(DEFAULT_SUPPRESS_UNSTABLE_FEATURES_WARNING)?
        }
        ["thread_unload_delay_secs"] => active(DEFAULT_THREAD_UNLOAD_DELAY_SECS)?,
        ["tool_output_token_limit"] => commented(
            10_000_i64,
            "Omission allows the model to supply its tool-output budget.",
        )?,
        ["web_search"] => commented(
            WebSearchMode::Cached,
            "Omission permits legacy feature settings and managed requirements to select the search mode.",
        )?,
        _ => bail!(
            "unclassified runtime config candidate: {}",
            candidate.path.join(".")
        ),
    })
}

fn agent_policy(field: &str) -> anyhow::Result<Policy> {
    Ok(match field {
        "default_subagent_model" => commented(
            "example-model",
            "Omission allows a spawned agent to inherit or select its model.",
        )?,
        "default_subagent_reasoning_effort" => commented(
            ReasoningEffort::Medium,
            "Omission allows a spawned agent to inherit or select its reasoning effort.",
        )?,
        "enabled" => active(DEFAULT_AGENTS_ENABLED)?,
        "interrupt_message" => active(DEFAULT_AGENT_INTERRUPT_MESSAGE_ENABLED)?,
        "max_concurrent_threads_per_session" => commented(
            DEFAULT_MULTI_AGENT_V2_MAX_CONCURRENT_THREADS_PER_SESSION,
            "This example is the V2 default; omission uses the selected backend's own concurrency default.",
        )?,
        "max_depth" => active(DEFAULT_AGENT_MAX_DEPTH)?,
        _ => bail!("unclassified agents config candidate: {field}"),
    })
}

fn auto_review_policy(field: &str) -> anyhow::Result<Policy> {
    Ok(match field {
        "circuit_break_action" => active(CircuitBreakAction::default())?,
        "conversation_history_max_output_tokens" => active(
            NonZeroUsize::new(AutoReviewToml::DEFAULT_CONVERSATION_HISTORY_MAX_OUTPUT_TOKENS)
                .context("Guardian history default must be nonzero")?
                .get(),
        )?,
        "timeout_ms" => active(u32::try_from(
            codex_guardian_reviewer::REVIEW_TIMEOUT.as_millis(),
        )?)?,
        "experimental_policy_template" => commented(
            "Policy: {{ tenant_policy_config }}\nAdditional: {{ extra_policy }}",
            "A custom template replaces the built-in Guardian prompt; supply a complete review template.",
        )?,
        "experimental_conversation_history_prompt"
        | "experimental_denial_reconsideration_prompt" => commented(
            "Custom review instructions.",
            "Omission uses the built-in Guardian instructions.",
        )?,
        "extra_policy" | "policy" => commented(
            "Custom review policy.",
            "Omission leaves the local policy unset; managed policy may take precedence.",
        )?,
        _ => bail!("unclassified auto_review config candidate: {field}"),
    })
}

fn memories_policy(field: &str) -> anyhow::Result<Policy> {
    let defaults = MemoriesConfig::default();
    Ok(match field {
        "version" => commented(
            MemoryVersion::V1,
            "Omission may choose V2 for a fresh profile when memories are enabled.",
        )?,
        "dual_write" => commented(
            defaults.dual_write,
            "Explicitly disabling dual-write also prevents automatic V2 selection for a fresh profile.",
        )?,
        "disable_on_external_context" => active(defaults.disable_on_external_context)?,
        "generate_memories" => active(defaults.generate_memories)?,
        "use_memories" => active(defaults.use_memories)?,
        "dedicated_tools" => active(defaults.dedicated_tools)?,
        "max_raw_memories_for_consolidation" => {
            active(defaults.max_raw_memories_for_consolidation)?
        }
        "max_unused_days" => active(defaults.max_unused_days)?,
        "max_rollout_age_days" => active(defaults.max_rollout_age_days)?,
        "max_rollouts_per_startup" => active(defaults.max_rollouts_per_startup)?,
        "min_rollout_idle_hours" => active(defaults.min_rollout_idle_hours)?,
        "min_rate_limit_remaining_percent" => active(defaults.min_rate_limit_remaining_percent)?,
        "extract_model" | "consolidation_model" => commented(
            "example-model",
            "Omission leaves the memory model selection to the runtime.",
        )?,
        "consolidation_service_tier" => active(defaults.consolidation_service_tier)?,
        _ => bail!("unclassified memories config candidate: {field}"),
    })
}

fn notice_policy(field: &str) -> anyhow::Result<Policy> {
    match field {
        "fast_default_opt_out"
        | "hide_full_access_warning"
        | "hide_gov_cloud_guidance"
        | "hide_gpt-5.1-codex-max_migration_prompt"
        | "hide_gpt5_1_migration_prompt"
        | "hide_rate_limit_model_nudge"
        | "hide_world_writable_warning" => commented(
            false,
            "Omission leaves this persisted notice or opt-out choice unset.",
        ),
        "model_migrations" => Ok(excluded(
            "Per-model migration state is not a global default.",
        )),
        _ => bail!("unclassified notice config candidate: {field}"),
    }
}

fn workspace_write_policy(field: &str) -> anyhow::Result<Policy> {
    let defaults = SandboxWorkspaceWrite::default();
    let reason = "An explicit legacy workspace-write table changes implicit permission-profile metadata, even at nominal defaults.";
    Ok(match field {
        "exclude_slash_tmp" => commented(defaults.exclude_slash_tmp, reason)?,
        "exclude_tmpdir_env_var" => commented(defaults.exclude_tmpdir_env_var, reason)?,
        "network_access" => commented(defaults.network_access, reason)?,
        "writable_roots" => commented(defaults.writable_roots, reason)?,
        _ => bail!("unclassified sandbox_workspace_write config candidate: {field}"),
    })
}

fn shell_policy(field: &str) -> anyhow::Result<Policy> {
    let defaults: ShellEnvironmentPolicy = ShellEnvironmentPolicyToml::default().into();
    Ok(match field {
        "exclude" | "include_only" => commented(
            Vec::<String>::new(),
            "These legacy lists cannot be combined with the canonical filters table; omission keeps either form available.",
        )?,
        "experimental_use_profile" => active(defaults.use_profile)?,
        "filters" => commented(
            BTreeMap::<String, String>::new(),
            "The filters table conflicts with legacy exclude and include_only, even when empty.",
        )?,
        "ignore_default_excludes" => active(defaults.ignore_default_excludes)?,
        "inherit" => active(defaults.inherit)?,
        "set" => active(defaults.r#set)?,
        _ => bail!("unclassified shell_environment_policy config candidate: {field}"),
    })
}

fn default_thread_store_type() -> anyhow::Result<toml::Value> {
    let explicit = ThreadStoreToml::Local {};
    if thread_store_config(None) != thread_store_config(Some(explicit.clone())) {
        bail!("the local thread store is no longer the omission default");
    }
    toml::Value::try_from(explicit)?
        .get("type")
        .cloned()
        .context("serialized local thread store has no type")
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
    use codex_config::ConfigRequirements;
    use codex_config::RequirementSource;
    use codex_config::Sourced;

    use super::super::finalize_options;
    use super::super::fixed_options;
    use super::super::render_finalized;
    use super::*;

    fn runtime_candidates() -> anyhow::Result<Vec<FixedOption>> {
        Ok(fixed_options()?
            .into_iter()
            .filter(|candidate| {
                candidate
                    .path
                    .first()
                    .is_some_and(|root| ROOTS.contains(&root.as_str()))
            })
            .collect())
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
            .expect("runtime candidate must be classified")
            .1
    }

    #[test]
    fn runtime_catalog_uses_owner_defaults() -> anyhow::Result<()> {
        let candidates = runtime_candidates()?;
        let policies = policies(&candidates)?;
        for (path, default) in [
            (&["agents", "enabled"][..], DEFAULT_AGENTS_ENABLED),
            (
                &["agents", "interrupt_message"],
                DEFAULT_AGENT_INTERRUPT_MESSAGE_ENABLED,
            ),
            (
                &["include_apps_instructions"],
                DEFAULT_INCLUDE_APPS_INSTRUCTIONS,
            ),
            (
                &["include_collaboration_mode_instructions"],
                DEFAULT_INCLUDE_COLLABORATION_MODE_INSTRUCTIONS,
            ),
            (
                &["include_environment_context"],
                DEFAULT_INCLUDE_ENVIRONMENT_CONTEXT,
            ),
            (
                &["include_environment_context_time"],
                DEFAULT_INCLUDE_ENVIRONMENT_CONTEXT_TIME,
            ),
            (
                &["include_global_agents_md"],
                DEFAULT_INCLUDE_GLOBAL_AGENTS_MD,
            ),
            (
                &["include_permissions_instructions"],
                DEFAULT_INCLUDE_PERMISSIONS_INSTRUCTIONS,
            ),
            (
                &["suppress_unstable_features_warning"],
                DEFAULT_SUPPRESS_UNSTABLE_FEATURES_WARNING,
            ),
        ] {
            assert_eq!(policy(&policies, path), &active(default)?);
        }
        assert_eq!(
            policy(&policies, &["thread_unload_delay_secs"]),
            &active(DEFAULT_THREAD_UNLOAD_DELAY_SECS)?
        );
        assert_eq!(
            policy(
                &policies,
                &["auto_review", "conversation_history_max_output_tokens"]
            ),
            &active(AutoReviewToml::DEFAULT_CONVERSATION_HISTORY_MAX_OUTPUT_TOKENS)?,
        );
        assert_eq!(
            policy(&policies, &["memories", "max_rollouts_per_startup"]),
            &active(MemoriesConfig::default().max_rollouts_per_startup)?
        );
        assert_eq!(
            policy(&policies, &["project_root_markers"]),
            &active(codex_config::default_project_root_markers())?
        );
        assert!(matches!(
            policy(&policies, &["experimental_thread_store", "id"]),
            Policy::Commented {
                example: toml::Value::String(value),
                ..
            } if value == "example-store"
        ));
        let shell_defaults: ShellEnvironmentPolicy = ShellEnvironmentPolicyToml::default().into();
        assert_eq!(
            policy(
                &policies,
                &["shell_environment_policy", "ignore_default_excludes"]
            ),
            &active(shell_defaults.ignore_default_excludes)?,
        );
        let entries = finalize_options(&candidates, policies)?;
        let rendered = render_finalized(&entries)?;
        let parsed: ConfigToml = toml::from_str(&rendered)?;
        assert_eq!(
            thread_store_config(parsed.experimental_thread_store),
            thread_store_config(None)
        );
        assert_eq!(
            parsed.agents.and_then(|agents| agents.enabled),
            Some(DEFAULT_AGENTS_ENABLED)
        );
        assert_eq!(
            parsed.thread_unload_delay_secs,
            Some(DEFAULT_THREAD_UNLOAD_DELAY_SECS)
        );
        Ok(())
    }

    #[test]
    fn omission_sensitive_choices_do_not_become_active() -> anyhow::Result<()> {
        let candidates = runtime_candidates()?;
        let policies = policies(&candidates)?;
        for path in [
            &["allow_login_shell"][..],
            &["check_for_update_on_startup"],
            &["feedback", "enabled"],
            &["approval_policy"],
            &["default_permissions"],
            &["sandbox_workspace_write", "network_access"],
            &["log_dir"],
            &["memories", "dual_write"],
            &["memories", "version"],
            &["show_raw_agent_reasoning"],
            &["shell_environment_policy", "exclude"],
            &["shell_environment_policy", "include_only"],
            &["notice", "fast_default_opt_out"],
        ] {
            assert!(matches!(policy(&policies, path), Policy::Commented { .. }));
        }
        for path in [
            &["experimental_use_unified_exec_tool"][..],
            &["ghost_snapshot", "disable_warnings"],
            &["orchestrator", "skills", "enabled"],
            &["profile"],
        ] {
            assert!(matches!(policy(&policies, path), Policy::Excluded { .. }));
        }
        assert!(matches!(
            policy(&policies, &["profiles"]),
            Policy::Excluded { .. }
        ));
        assert!(matches!(
            policy(&policies, &["shell_environment_policy", "filters"]),
            Policy::Commented { .. }
        ));
        let entries = finalize_options(&candidates, policies)?;
        let rendered = render_finalized(&entries)?;
        let parsed: ConfigToml = toml::from_str(&rendered)?;
        assert!(parsed.allow_login_shell.is_none());
        assert!(parsed.check_for_update_on_startup.is_none());
        assert!(parsed.feedback.is_none());
        assert!(parsed.approval_policy.is_none());
        assert!(parsed.default_permissions.is_none());
        assert!(parsed.sandbox_workspace_write.is_none());
        assert!(parsed.log_dir.is_none());
        let memories = parsed
            .memories
            .as_ref()
            .context("active memory defaults should be present")?;
        assert!(memories.dual_write.is_none());
        assert!(memories.version.is_none());
        assert!(parsed.notice.is_none());
        assert!(parsed.shell_environment_policy.exclude.is_none());
        assert!(parsed.shell_environment_policy.include_only.is_none());
        assert!(
            toml::from_str::<ShellEnvironmentPolicyToml>("[filters]\n\"SECRET_*\" = \"exclude\"\n")
                .is_ok()
        );
        assert!(
            toml::from_str::<ShellEnvironmentPolicyToml>(
                "exclude = []\n[filters]\n\"SECRET_*\" = \"exclude\"\n"
            )
            .is_err()
        );
        assert_eq!(parsed.responses_api_metadata, Some(Default::default()));
        assert_eq!(
            parsed.shell_environment_policy.r#set,
            Some(Default::default())
        );
        assert!(!candidates.iter().any(|candidate| {
            candidate
                .path
                .first()
                .is_some_and(|root| root == "profiles")
                && candidate.path.len() > 1
        }));
        assert!(
            candidates
                .iter()
                .filter(|candidate| candidate.path.first().is_some_and(|root| root == "agents"))
                .all(|candidate| candidate.path.len() == 2)
        );
        assert!(!candidates.iter().any(|candidate| {
            let path: Vec<_> = candidate.path.iter().map(String::as_str).collect();
            matches!(
                path.as_slice(),
                ["notice", "model_migrations", _, ..]
                    | [
                        "notice",
                        "external_config_migration_prompts",
                        "projects" | "project_last_prompted_at",
                        _,
                        ..
                    ]
            )
        }));

        let requirements = ConfigRequirements {
            allow_login_shell: Some(Sourced::new(false, RequirementSource::Unknown)),
            ..Default::default()
        };
        let mut omitted = parsed.clone();
        let mut warnings = Vec::new();
        super::super::super::requirements::apply_to_config(
            &mut omitted,
            &requirements,
            &mut warnings,
        );
        assert!(warnings.is_empty());
        let mut explicit = parsed;
        explicit.allow_login_shell = Some(true);
        super::super::super::requirements::apply_to_config(
            &mut explicit,
            &requirements,
            &mut warnings,
        );
        assert_eq!(omitted.allow_login_shell, explicit.allow_login_shell);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("allow_login_shell"));
        Ok(())
    }
}
