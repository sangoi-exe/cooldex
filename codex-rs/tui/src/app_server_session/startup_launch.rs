//! First-thread overrides come from invocation inputs and deliberate product choices.
//! Explicit profile launches retain their existing resolved-config path until server profile
//! selection is available for connected launches.

use crate::legacy_core::config::Config;
use crate::legacy_core::config::ConfigOverrides;
use codex_app_server_protocol::ApprovalsReviewer;
use codex_app_server_protocol::AskForApproval;
use codex_app_server_protocol::SandboxMode;
use codex_app_server_protocol::ThreadStartParams;
use codex_config::LoaderOverrides;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::AskForApproval as CoreAskForApproval;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(crate) struct StartupLaunchChoices {
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<serde_json::Value>,
    provider: Option<String>,
    selected_profile: bool,
    pub(super) approval_policy: StartupApprovalPolicy,
    pub(super) approvals_reviewer: StartupApprovalsReviewer,
    pub(super) sandbox: SandboxLaunchChoices,
}

#[derive(Clone, Default)]
pub(crate) struct SandboxLaunchChoices {
    mode: Option<SandboxMode>,
    config_overrides: HashMap<String, serde_json::Value>,
}

impl SandboxLaunchChoices {
    pub(crate) fn from_launch(
        cli_overrides: &[(String, toml::Value)],
        harness_overrides: &ConfigOverrides,
    ) -> Self {
        let layer = codex_config::build_cli_overrides_layer(cli_overrides);
        let config_overrides = layer
            .get("sandbox_mode")
            .map(|value| {
                cli_overrides
                    .iter()
                    .filter_map(|(path, _)| {
                        let mut keys = path.split('.');
                        if keys.next()? != "sandbox_mode"
                            || cli_overrides.iter().any(|(parent, _)| {
                                path.strip_prefix(parent)
                                    .is_some_and(|suffix| suffix.starts_with('.'))
                            })
                        {
                            return None;
                        }
                        let value = keys.try_fold(value, |value, key| value.get(key))?;
                        Some((path.clone(), serde_json::json!(value)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            mode: harness_overrides.sandbox_mode.map(Into::into),
            config_overrides,
        }
    }

    pub(crate) fn with_permission_profile(
        mut self,
        profile: &PermissionProfile,
        config: &Config,
    ) -> Self {
        let profile = profile
            .clone()
            .materialize_project_roots_with_workspace_roots(&config.workspace_roots);
        self.mode = super::sandbox_mode_from_permission_profile(&profile, config.cwd.as_path());
        self
    }

    pub(super) fn apply_remote(&self, params: &mut ThreadStartParams) {
        // Merge-safety anchor: remote starts forward actual sandbox choices, not the client's resolved default.
        params.sandbox = self.mode;
        if !self.config_overrides.is_empty() {
            params
                .config
                .get_or_insert_default()
                .extend(self.config_overrides.clone());
        }
    }
}

#[derive(Clone, Default)]
pub(super) enum StartupApprovalPolicy {
    #[default]
    ResolvedConfig,
    Invocation(Option<AskForApproval>),
    ConfigOverride(HashMap<String, serde_json::Value>),
}

#[derive(Clone, Copy, Default)]
pub(super) enum StartupApprovalsReviewer {
    #[default]
    Config,
    Invocation(Option<ApprovalsReviewer>),
}

impl StartupLaunchChoices {
    pub(crate) fn from_launch(
        cli_overrides: &[(String, toml::Value)],
        harness_overrides: &ConfigOverrides,
        loader_overrides: &LoaderOverrides,
    ) -> Self {
        let sandbox = SandboxLaunchChoices::from_launch(cli_overrides, harness_overrides);
        if loader_overrides.user_config_profile.is_some() {
            return Self {
                provider: harness_overrides.model_provider.clone(),
                selected_profile: true,
                sandbox,
                ..Self::default()
            };
        }
        let value = |key| {
            cli_overrides
                .iter()
                .rev()
                .find(|(path, _)| path == key)
                .map(|(_, value)| value)
        };
        let approval_policy = if let Some(policy) = harness_overrides.approval_policy {
            StartupApprovalPolicy::Invocation(Some(policy.into()))
        } else if let Some(value) =
            codex_config::build_cli_overrides_layer(cli_overrides).get("approval_policy")
        {
            if value.is_str()
                && let Ok(policy) = value.clone().try_into::<CoreAskForApproval>()
            {
                StartupApprovalPolicy::Invocation(Some(policy.into()))
            } else {
                // Preserve each original assignment boundary: parent assignments replace,
                // while dotted assignments merge with the server's CLI layer.
                let overrides = cli_overrides
                    .iter()
                    .filter_map(|(path, _)| {
                        let mut keys = path.split('.');
                        if keys.next()? != "approval_policy"
                            || cli_overrides.iter().any(|(parent, _)| {
                                path.strip_prefix(parent)
                                    .is_some_and(|suffix| suffix.starts_with('.'))
                            })
                        {
                            return None;
                        }
                        let value = keys.try_fold(value, |value, key| value.get(key))?;
                        Some((path.clone(), serde_json::json!(value)))
                    })
                    .collect();
                StartupApprovalPolicy::ConfigOverride(overrides)
            }
        } else {
            StartupApprovalPolicy::Invocation(None)
        };
        Self {
            model: harness_overrides.model.clone().or_else(|| {
                value("model")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned)
            }),
            effort: value("model_reasoning_effort")
                .and_then(|value| serde_json::to_value(value).ok()),
            provider: harness_overrides.model_provider.clone().or_else(|| {
                value("model_provider")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned)
            }),
            selected_profile: false,
            approval_policy,
            sandbox,
            approvals_reviewer: StartupApprovalsReviewer::Invocation(
                harness_overrides
                    .approvals_reviewer
                    .or_else(|| value("approvals_reviewer")?.clone().try_into().ok())
                    .map(Into::into),
            ),
        }
    }

    pub(crate) fn apply_projectless_approval_policy(
        &mut self,
        policy: Option<CoreAskForApproval>,
        allowed: Option<&[AskForApproval]>,
    ) {
        if let StartupApprovalPolicy::Invocation(None) = self.approval_policy
            && let Some(policy) = policy.map(AskForApproval::from)
            && allowed.is_none_or(|allowed| allowed.contains(&policy))
        {
            self.approval_policy = StartupApprovalPolicy::Invocation(Some(policy));
        }
    }

    pub(super) fn configure(self, params: &mut ThreadStartParams) {
        if self.selected_profile {
            params.model_provider = self.provider.or(params.model_provider.take());
            return;
        }
        if let StartupApprovalPolicy::ConfigOverride(overrides) = self.approval_policy {
            params.config.get_or_insert_default().extend(overrides);
        }
        params.model = self.model;
        params.model_provider = self.provider;
        if let Some(overrides) = params.config.as_mut() {
            overrides.remove("model_reasoning_effort");
        }
        if let Some(effort) = self.effort {
            params
                .config
                .get_or_insert_default()
                .insert("model_reasoning_effort".into(), effort);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_raw_assignments_preserve_the_native_override_shape() {
        for (cli, expected) in [
            (
                vec![
                    ("sandbox_mode".into(), "read-only".into()),
                    ("sandbox_mode".into(), "unrecognized".into()),
                ],
                HashMap::from([("sandbox_mode".into(), serde_json::json!("unrecognized"))]),
            ),
            (
                vec![("sandbox_mode.unrecognized".into(), true.into())],
                HashMap::from([("sandbox_mode.unrecognized".into(), serde_json::json!(true))]),
            ),
        ] {
            let mut params = ThreadStartParams {
                sandbox: Some(SandboxMode::WorkspaceWrite),
                ..Default::default()
            };
            SandboxLaunchChoices::from_launch(&cli, &ConfigOverrides::default())
                .apply_remote(&mut params);
            assert_eq!(params.sandbox, None);
            assert_eq!(params.config, Some(expected));
        }
    }
}
