use std::io;
use std::path::Path;

use codex_config::ConfigLayerSource;
use codex_config::ConfigLayerStack;
use codex_config::ProjectPermissionMatch;
use codex_config::ProjectPermissionMatches;
use codex_config::ProjectPermissionOverrides;
use codex_config::config_toml::ConfigToml;
use codex_protocol::config_types::SandboxMode;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::SandboxPolicy;
use codex_utils_path_uri::Platform;

use super::permissions::BUILT_IN_DANGER_FULL_ACCESS_PROFILE;
use super::permissions::BUILT_IN_READ_ONLY_PROFILE;
use super::permissions::BUILT_IN_WORKSPACE_PROFILE;

/// Select the native implicit profile after the normal platform fallback.
pub(super) fn implicit_builtin_for_project_mode(
    mode: SandboxMode,
    windows_sandbox_level: WindowsSandboxLevel,
) -> &'static str {
    match codex_config::effective_sandbox_mode(mode, Platform::native(), windows_sandbox_level) {
        SandboxMode::ReadOnly => BUILT_IN_READ_ONLY_PROFILE,
        SandboxMode::WorkspaceWrite => BUILT_IN_WORKSPACE_PROFILE,
        SandboxMode::DangerFullAccess => BUILT_IN_DANGER_FULL_ACCESS_PROFILE,
    }
}

/// Compare the matched path field with the actual enabled generic-field producer.
fn project_value_if_effective<T: Copy>(
    matched: Option<&ProjectPermissionMatch<T>>,
    field: &str,
    generic_path: &[&str],
    layers: &ConfigLayerStack,
) -> io::Result<Option<T>> {
    let Some(matched) = matched else {
        return Ok(None);
    };
    // The key is already matched by the config owner; ordered positions distinguish project layers with the same precedence.
    let mut project_index = None;
    let mut generic_index = None;
    for (index, layer) in layers.layers_high_to_low().enumerate() {
        if project_index.is_none()
            && layer
                .config
                .get("projects")
                .and_then(|projects| projects.get(&matched.key))
                .and_then(|project| project.get(field))
                .is_some()
        {
            project_index = Some(index);
        }
        if generic_index.is_none()
            && generic_path
                .iter()
                .try_fold(&layer.config, |value, key| value.get(*key))
                .is_some()
        {
            generic_index = Some(index);
        }
    }
    let project_index = project_index.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "cannot determine the source of project {field} for {:?}",
                matched.key
            ),
        )
    })?;
    Ok((!generic_index.is_some_and(|index| index < project_index)).then_some(matched.value))
}

/// Apply enabled-layer and real harness precedence to independently matched fields.
pub(super) fn effective_project_overrides(
    matched: &ProjectPermissionMatches,
    layers: &ConfigLayerStack,
    harness_sandbox_mode: Option<SandboxMode>,
    harness_permission_profile: bool,
) -> io::Result<ProjectPermissionOverrides> {
    let mut effective = matched.values();
    if harness_permission_profile {
        effective.sandbox_mode = None;
        effective.network_access = None;
    } else {
        effective.sandbox_mode = if harness_sandbox_mode.is_some() {
            None
        } else {
            project_value_if_effective(
                matched.sandbox_mode.as_ref(),
                "sandbox_mode",
                &["sandbox_mode"],
                layers,
            )?
        };
        effective.network_access = project_value_if_effective(
            matched.network_access.as_ref(),
            "network_access",
            &["sandbox_workspace_write", "network_access"],
            layers,
        )?;
    }
    Ok(effective)
}

/// Remove only the winning global legacy roots before native profile construction.
pub(super) fn omit_inherited_global_roots(
    cfg: &mut ConfigToml,
    layers: &ConfigLayerStack,
) -> io::Result<()> {
    let Some(settings) = cfg.sandbox_workspace_write.as_mut() else {
        return Ok(());
    };
    if settings.writable_roots.is_empty() {
        return Ok(());
    }
    // An empty parent table does not replace an array supplied by a lower layer.
    let source = layers
        .layers_high_to_low()
        .find(|layer| {
            layer
                .config
                .get("sandbox_workspace_write")
                .and_then(|value| value.get("writable_roots"))
                .is_some()
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "cannot determine the source of sandbox_workspace_write.writable_roots",
            )
        })?;
    if !matches!(
        source.name,
        ConfigLayerSource::Project { .. } | ConfigLayerSource::SessionFlags
    ) {
        settings.writable_roots.clear();
    }
    Ok(())
}

/// Change only the network component of a native implicit or legacy profile.
pub(super) fn apply_project_network(
    profile: &mut PermissionProfile,
    network_access: bool,
) -> io::Result<bool> {
    if matches!(&*profile, PermissionProfile::Disabled) && !network_access {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "project network_access = false is incompatible with danger-full-access",
        ));
    }
    if profile.network_sandbox_policy().is_enabled() == network_access {
        return Ok(false);
    }
    let requested = if network_access {
        NetworkSandboxPolicy::Enabled
    } else {
        NetworkSandboxPolicy::Restricted
    };
    match profile {
        PermissionProfile::Managed { network, .. } | PermissionProfile::External { network } => {
            *network = requested;
        }
        PermissionProfile::Disabled => unreachable!("disabled profile always enables network"),
    }
    Ok(true)
}

/// An explicitly selected profile accepts project settings only when redundant.
pub(super) fn validate_named_profile_overrides(
    profile: &PermissionProfile,
    cwd: &Path,
    sandbox_mode: Option<SandboxMode>,
    network_access: Option<bool>,
) -> io::Result<()> {
    if let Some(network_access) = network_access
        && profile.network_sandbox_policy().is_enabled() != network_access
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "project network_access conflicts with the selected permission profile",
        ));
    }
    let Some(sandbox_mode) = sandbox_mode else {
        return Ok(());
    };
    let legacy = profile.to_legacy_sandbox_policy(cwd).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "project sandbox_mode is incompatible with the selected permission profile: {error}"
            ),
        )
    })?;
    let matching_mode = matches!(
        (sandbox_mode, &legacy),
        (SandboxMode::ReadOnly, SandboxPolicy::ReadOnly { .. })
            | (
                SandboxMode::WorkspaceWrite,
                SandboxPolicy::WorkspaceWrite { .. }
            )
            | (
                SandboxMode::DangerFullAccess,
                SandboxPolicy::DangerFullAccess
            )
    );
    let roundtrip = PermissionProfile::from_legacy_sandbox_policy_for_cwd(&legacy, cwd);
    // A successful projection can still discard profile carveouts, so require filesystem equivalence as well as the mode.
    if !matching_mode
        || profile.enforcement() != roundtrip.enforcement()
        || !profile
            .file_system_sandbox_policy()
            .is_semantically_equivalent_to(&roundtrip.file_system_sandbox_policy(), cwd)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "project sandbox_mode conflicts with the selected permission profile",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "project_permissions_tests.rs"]
mod tests;
