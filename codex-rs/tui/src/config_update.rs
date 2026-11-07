//! App-server-backed config read and update helpers for the TUI.
//!
//! This module centralizes the small typed update helpers the TUI uses
//! when a config mutation must be owned by the app server rather than written
//! to the local `config.toml` directly.

use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_client::TypedRequestError;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ConfigBatchWriteParams;
use codex_app_server_protocol::ConfigEdit;
use codex_app_server_protocol::ConfigReadParams;
use codex_app_server_protocol::ConfigReadProjectTrust;
use codex_app_server_protocol::ConfigReadResponse;
use codex_app_server_protocol::ConfigWriteResponse;
use codex_app_server_protocol::EnvironmentInfoParams;
use codex_app_server_protocol::EnvironmentInfoResponse;
use codex_app_server_protocol::MergeStrategy;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::SkillsConfigWriteParams;
use codex_app_server_protocol::SkillsConfigWriteResponse;
use codex_config::loader::project_trust_key;
use codex_exec_server::LOCAL_ENVIRONMENT_ID;
use codex_features::FEATURES;
use codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use codex_protocol::config_types::TrustLevel;
use codex_utils_path_uri::LegacyAppPathString;
use codex_utils_path_uri::PathUri;
use color_eyre::eyre::Result;
use color_eyre::eyre::WrapErr;
use serde_json::Value as JsonValue;
use std::fmt::Display;
use std::path::Path;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteProjectTrust {
    pub trust_level: Option<TrustLevel>,
    pub cwd: PathBuf,
    pub trust_target: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectTrustCheck {
    pub consent: Option<RemoteProjectTrust>,
    pub notice: Option<String>,
    pub cwd: PathBuf,
}

/// The trust observation belongs to one pending destination, not the displayed conversation.
#[derive(Debug, Clone)]
pub(crate) enum ProjectTrustObservation {
    Known {
        observations: Vec<ProjectTrustNotices>,
    },
    Deferred,
    ConfigReadUnsupported,
}

#[derive(Debug, Clone)]
pub(crate) struct ProjectTrustNotices {
    pub cwd: PathBuf,
    pub notices: Vec<String>,
}

impl ProjectTrustObservation {
    pub(crate) fn known(notices: Vec<String>, cwd: PathBuf) -> Self {
        Self::Known {
            observations: vec![ProjectTrustNotices { cwd, notices }],
        }
    }

    pub(crate) fn observed(observations: Vec<ProjectTrustNotices>) -> Self {
        if observations.is_empty() {
            Self::Deferred
        } else {
            Self::Known { observations }
        }
    }

    pub(crate) async fn observe(
        &mut self,
        request_handle: AppServerRequestHandle,
        cwd: &Path,
    ) -> Result<()> {
        if matches!(&*self, Self::ConfigReadUnsupported) {
            color_eyre::eyre::bail!(
                "The server does not support config/read; project trust metadata is unavailable"
            );
        }
        if let Self::Known { observations } = self
            && observations
                .iter()
                .any(|checked| checked.cwd.as_path() == cwd)
        {
            return Ok(());
        }
        let check = read_remote_project_trust(request_handle, cwd).await?;
        *self = Self::known(check.notice.into_iter().collect(), check.cwd);
        Ok(())
    }

    pub(crate) async fn resolve(
        self,
        request_handle: AppServerRequestHandle,
        cwd: &Path,
    ) -> Result<Vec<String>> {
        match self {
            Self::Known { observations } => {
                if let Some(observation) = observations
                    .into_iter()
                    .rev()
                    .find(|observation| observation.cwd.as_path() == cwd)
                {
                    return Ok(observation.notices);
                }
            }
            Self::Deferred => {}
            Self::ConfigReadUnsupported => color_eyre::eyre::bail!(
                "The server does not support config/read; project trust metadata is unavailable"
            ),
        }
        Ok(read_remote_project_trust(request_handle, cwd)
            .await?
            .notice
            .into_iter()
            .collect())
    }
}

pub(crate) fn replace_config_value(key_path: impl Into<String>, value: JsonValue) -> ConfigEdit {
    ConfigEdit {
        key_path: key_path.into(),
        value,
        merge_strategy: MergeStrategy::Replace,
    }
}

pub(crate) fn clear_config_value(key_path: impl Into<String>) -> ConfigEdit {
    replace_config_value(key_path, JsonValue::Null)
}

pub(crate) fn app_scoped_key_path(app_id: &str, key_path: &str) -> String {
    let app_id = serde_json::Value::String(app_id.to_string()).to_string();
    format!("apps.{app_id}.{key_path}")
}

pub(crate) fn format_config_error(err: &impl Display) -> String {
    format!("{err:#}")
}

fn trusted_project_edit(project_path: &Path) -> ConfigEdit {
    trusted_project_key_edit(&project_trust_key(project_path))
}

pub(crate) fn trusted_project_key_edit(project_key: &str) -> ConfigEdit {
    let project_key = project_key.replace('\\', "\\\\").replace('"', "\\\"");
    replace_config_value(
        format!("projects.\"{project_key}\".trust_level"),
        serde_json::json!(TrustLevel::Trusted.to_string()),
    )
}

pub(crate) fn build_model_selection_edits(
    model: &str,
    effort: Option<impl ToString>,
) -> Vec<ConfigEdit> {
    let effort_edit = effort.map_or_else(
        || clear_config_value("model_reasoning_effort"),
        |effort| {
            replace_config_value(
                "model_reasoning_effort",
                serde_json::json!(effort.to_string()),
            )
        },
    );
    vec![
        replace_config_value("model", serde_json::json!(model)),
        effort_edit,
    ]
}

pub(crate) fn build_service_tier_selection_edits(service_tier: Option<&str>) -> Vec<ConfigEdit> {
    let service_tier_edit = service_tier.map_or_else(
        || clear_config_value("service_tier"),
        |service_tier| {
            let config_value = if service_tier == SERVICE_TIER_DEFAULT_REQUEST_VALUE {
                SERVICE_TIER_DEFAULT_REQUEST_VALUE
            } else {
                match codex_protocol::config_types::ServiceTier::from_request_value(service_tier) {
                    Some(codex_protocol::config_types::ServiceTier::Fast) => "fast",
                    Some(codex_protocol::config_types::ServiceTier::Flex) => "flex",
                    None => service_tier,
                }
            };
            replace_config_value("service_tier", serde_json::json!(config_value))
        },
    );
    vec![service_tier_edit]
}

pub(crate) fn build_feature_enabled_edit(feature_key: &str, enabled: bool) -> ConfigEdit {
    let key_path = format!("features.{feature_key}");
    let is_default_false_feature = FEATURES
        .iter()
        .find(|spec| spec.key == feature_key)
        .is_some_and(|spec| !spec.default_enabled);
    if enabled || !is_default_false_feature {
        replace_config_value(key_path, serde_json::json!(enabled))
    } else {
        clear_config_value(key_path)
    }
}

pub(crate) fn build_memory_settings_edits(
    use_memories: bool,
    generate_memories: bool,
) -> Vec<ConfigEdit> {
    vec![
        replace_config_value("memories.use_memories", serde_json::json!(use_memories)),
        replace_config_value(
            "memories.generate_memories",
            serde_json::json!(generate_memories),
        ),
    ]
}

pub(crate) fn build_oss_provider_edit(provider: &str) -> ConfigEdit {
    replace_config_value("oss_provider", serde_json::json!(provider))
}

pub(crate) async fn write_config_batch(
    request_handle: AppServerRequestHandle,
    edits: Vec<ConfigEdit>,
) -> Result<ConfigWriteResponse> {
    let request_id = RequestId::String(format!("tui-config-write-{}", Uuid::new_v4()));
    request_handle
        .request_typed(ClientRequest::ConfigBatchWrite {
            request_id,
            params: ConfigBatchWriteParams {
                edits,
                file_path: None,
                expected_version: None,
                reload_user_config: true,
            },
        })
        .await
        .wrap_err("config/batchWrite failed in TUI")
}

pub(crate) async fn write_trusted_project(
    request_handle: AppServerRequestHandle,
    project_path: &Path,
) -> Result<ConfigWriteResponse> {
    write_config_batch(request_handle, vec![trusted_project_edit(project_path)]).await
}

pub(crate) async fn read_effective_config(
    request_handle: AppServerRequestHandle,
    cwd: String,
) -> Result<ConfigReadResponse> {
    let request_id = RequestId::String(format!("tui-config-read-{}", Uuid::new_v4()));
    request_handle
        .request_typed(ClientRequest::ConfigRead {
            request_id,
            params: ConfigReadParams {
                include_layers: false,
                cwd: Some(cwd),
            },
        })
        .await
        .wrap_err("config/read failed in TUI")
}

pub(crate) async fn read_remote_project_trust(
    request_handle: AppServerRequestHandle,
    cwd: &Path,
) -> Result<ProjectTrustCheck> {
    let cwd_string = cwd
        .to_str()
        .ok_or_else(|| {
            color_eyre::eyre::eyre!("Cannot check folder trust: directory path is not valid UTF-8")
        })?
        .to_owned();
    let cwd = match LegacyAppPathString::from_string(cwd_string.clone()).to_inferred_path_uri() {
        Some(cwd) => cwd,
        None => {
            let request_id = RequestId::String(format!("tui-environment-info-{}", Uuid::new_v4()));
            let environment: EnvironmentInfoResponse = request_handle
                .request_typed(ClientRequest::EnvironmentInfo {
                    request_id,
                    params: EnvironmentInfoParams {
                        environment_id: LOCAL_ENVIRONMENT_ID.to_string(),
                    },
                })
                .await
                .wrap_err("environment/info failed while resolving remote project trust")?;
            environment
                .cwd
                .ok_or_else(|| color_eyre::eyre::eyre!("remote app server did not provide a cwd"))?
                .join(&cwd_string)
                .wrap_err("failed to resolve the remote project directory")?
        }
    };
    let cwd = cwd.inferred_native_path_string();
    let request_id = RequestId::String(format!("tui-project-trust-read-{}", Uuid::new_v4()));
    let response: JsonValue = request_handle
        .request_typed(ClientRequest::ConfigRead {
            request_id,
            params: ConfigReadParams {
                include_layers: true,
                cwd: Some(cwd),
            },
        })
        .await
        .wrap_err("config/read failed while checking remote project trust")?;
    project_trust_from_response(&response)
}

fn project_trust_from_response(response: &JsonValue) -> Result<ProjectTrustCheck> {
    let field = response
        .get("projectTrust")
        .ok_or_else(|| color_eyre::eyre::eyre!("config/read omitted required projectTrust"))?;
    let decision: ConfigReadProjectTrust =
        serde_json::from_value(field.clone()).wrap_err("invalid projectTrust in config/read")?;
    project_trust_from_decision(
        &decision,
        response
            .get("layers")
            .and_then(JsonValue::as_array)
            .map(Vec::as_slice),
    )
}

fn project_trust_from_decision(
    decision: &ConfigReadProjectTrust,
    layers: Option<&[JsonValue]>,
) -> Result<ProjectTrustCheck> {
    let ConfigReadProjectTrust::Evaluated {
        cwd,
        is_projectless,
        admission,
        effective,
    } = decision
    else {
        return Err(color_eyre::eyre::eyre!(
            "config/read did not evaluate project trust for the requested directory"
        ));
    };
    let has_only_enabled_project_layers = project_layers_enabled_without_disabled(layers)?;
    // Merge-safety anchor: consent uses server-effective trust while reporting admission separately.
    let notice = (admission.trust_level != effective.trust_level).then(|| {
        format!(
            "Project trust differs for {cwd}: admission is {}; effective trust is {}.",
            project_trust_level_label(admission.trust_level),
            project_trust_level_label(effective.trust_level),
        )
    });
    let consent = match (effective.trust_level, *is_projectless) {
        (Some(TrustLevel::Trusted), _) | (None, true) => None,
        (None, false)
            if admission.trust_level == Some(TrustLevel::Trusted)
                || has_only_enabled_project_layers =>
        {
            None
        }
        (trust_level, _) => Some(RemoteProjectTrust {
            trust_level,
            cwd: PathBuf::from(cwd.as_str()),
            trust_target: effective.trust_target.clone(),
        }),
    };
    Ok(ProjectTrustCheck {
        consent,
        notice,
        cwd: PathBuf::from(cwd.as_str()),
    })
}

// Layer paths belong to the server's platform, so inspect JSON without native-path decoding.
fn project_layers_enabled_without_disabled(layers: Option<&[JsonValue]>) -> Result<bool> {
    let layers = layers
        .ok_or_else(|| color_eyre::eyre::eyre!("config/read omitted valid requested layers"))?;
    let mut enabled = false;
    let mut disabled = false;
    for layer in layers {
        let layer = layer
            .as_object()
            .ok_or_else(|| color_eyre::eyre::eyre!("invalid config/read layer metadata"))?;
        let name = layer
            .get("name")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| color_eyre::eyre::eyre!("invalid config/read layer name"))?;
        let kind = name
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| color_eyre::eyre::eyre!("invalid config/read layer type"))?;
        if !matches!(
            kind,
            "packagedDefaults"
                | "mdm"
                | "system"
                | "enterpriseManaged"
                | "user"
                | "project"
                | "sessionFlags"
                | "legacyManagedConfigTomlFromFile"
                | "legacyManagedConfigTomlFromMdm"
        ) {
            return Err(color_eyre::eyre::eyre!("invalid config/read layer type"));
        }
        if layer.get("version").and_then(JsonValue::as_str).is_none()
            || !layer.contains_key("config")
        {
            return Err(color_eyre::eyre::eyre!(
                "invalid config/read layer metadata"
            ));
        }
        let is_disabled = match layer.get("disabledReason") {
            None | Some(JsonValue::Null) => false,
            Some(JsonValue::String(_)) => true,
            Some(_) => {
                return Err(color_eyre::eyre::eyre!(
                    "invalid config/read layer disabledReason"
                ));
            }
        };
        if kind == "project" {
            if name
                .get("dotCodexFolder")
                .and_then(JsonValue::as_str)
                .is_none()
            {
                return Err(color_eyre::eyre::eyre!(
                    "invalid config/read project layer path"
                ));
            }
            if is_disabled {
                disabled = true;
            } else {
                enabled = true;
            }
        }
    }
    Ok(enabled && !disabled)
}

fn project_trust_level_label(trust_level: Option<TrustLevel>) -> &'static str {
    match trust_level {
        Some(TrustLevel::Trusted) => "trusted",
        Some(TrustLevel::Untrusted) => "untrusted",
        None => "undecided",
    }
}

pub(crate) async fn write_skill_enabled(
    request_handle: AppServerRequestHandle,
    path: PathUri,
    enabled: bool,
) -> Result<()> {
    // TODO(anp): Support foreign skill paths through skills/config/write and persisted config.
    // Both still require host-native paths, so retain that restriction here.
    let path = path.to_abs_path()?;
    let request_id = RequestId::String(format!("tui-skill-config-write-{}", Uuid::new_v4()));
    let _: SkillsConfigWriteResponse = request_handle
        .request_typed(ClientRequest::SkillsConfigWrite {
            request_id,
            params: SkillsConfigWriteParams {
                path: Some(path),
                name: None,
                enabled,
            },
        })
        .await
        .wrap_err("skills/config/write failed in TUI")?;
    Ok(())
}

#[cfg(test)]
#[path = "config_update_tests.rs"]
mod tests;

/// Settings and layer kinds used by the TUI; ignore server-native paths and origins.
#[derive(serde::Deserialize)]
pub(crate) struct EffectiveConfig {
    pub config: codex_app_server_protocol::Config,
    pub layers: Option<Vec<JsonValue>>,
    // Merge-safety anchor: successful config reads retain the mandatory server trust decision.
    #[serde(rename = "projectTrust")]
    pub project_trust: ConfigReadProjectTrust,
}

impl EffectiveConfig {
    pub(crate) fn project_trust_observation(&self) -> Result<ProjectTrustObservation> {
        let check = project_trust_from_decision(&self.project_trust, self.layers.as_deref())?;
        Ok(ProjectTrustObservation::known(
            check.notice.into_iter().collect(),
            check.cwd,
        ))
    }
}

/// Read effective server settings, retaining compatibility with servers without config/read.
pub(crate) async fn read_effective_config_if_supported(
    request_handle: AppServerRequestHandle,
    cwd: &Path,
) -> Result<Option<EffectiveConfig>> {
    match request_handle
        .request_typed(ClientRequest::ConfigRead {
            request_id: RequestId::String(format!("tui-config-read-{}", Uuid::new_v4())),
            params: ConfigReadParams {
                include_layers: true,
                cwd: Some(cwd.display().to_string()),
            },
        })
        .await
        .wrap_err("config/read failed in TUI")
    {
        Ok(response) => Ok(Some(response)),
        Err(err)
            if matches!(
                err.downcast_ref::<TypedRequestError>(),
                Some(TypedRequestError::Server { source, .. })
                    if source.code == -32601
                        || source.code == -32600
                            && source.message.contains("config/read")
                            && (source.message.contains("unknown variant")
                                || source.message.contains("unknown method"))
            ) =>
        {
            // Callers retain their legacy behavior when the server lacks config/read.
            Ok(None)
        }
        Err(err) => Err(err),
    }
}
