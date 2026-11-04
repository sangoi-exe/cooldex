//! Bounded observations for foreground callers. This module never exports telemetry;
//! in particular, the detached updater must not create a telemetry provider.

use std::path::Path;

use codex_install_context::LocalPackageLane;

/// Failure of a foreground auto-start, with the original diagnostic kept separate from the metric.
#[derive(Debug)]
pub struct StartError {
    pub error: anyhow::Error,
    during_install: bool,
}

impl StartError {
    pub fn failure_reason(&self) -> &'static str {
        #[cfg(windows)]
        if self.error.is::<crate::DetachedLaunchRestricted>() {
            return "spawn";
        }
        match self.error.downcast_ref::<StartFailure>() {
            Some(StartFailure::Spawn(_)) => "spawn",
            Some(StartFailure::EarlyChildExit(_)) => "early_child_exit",
            Some(StartFailure::ReadinessTimeout(_)) => "readiness_timeout",
            None if self.during_install => "install",
            None => "other",
        }
    }

    pub(crate) fn install(error: anyhow::Error) -> Self {
        Self {
            error,
            during_install: true,
        }
    }
}

impl From<anyhow::Error> for StartError {
    fn from(error: anyhow::Error) -> Self {
        Self {
            error,
            during_install: false,
        }
    }
}

/// Typed anyhow context preserves both the original diagnostic and downcasts through it.
#[derive(Debug)]
pub(crate) enum StartFailure {
    Spawn(String),
    EarlyChildExit(String),
    ReadinessTimeout(String),
}

impl std::fmt::Display for StartFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(message)
            | Self::EarlyChildExit(message)
            | Self::ReadinessTimeout(message) => f.write_str(message),
        }
    }
}

/// Suppress child reporting when the foreground TUI handoff owns the observation.
pub const HANDOFF_ENV: &str = "CODEX_DAEMON_TELEMETRY_HANDOFF";

/// Only presence and enabled state leave the settings reader, never values or contents.
/// Missing files mean defaults; unreadable or invalid settings remain unknown.
pub async fn settings_tags(codex_home: &Path) -> [(&'static str, &'static str); 4] {
    settings_tags_for_path(
        codex_home
            .join(crate::STATE_DIR_NAME)
            .join(crate::SETTINGS_FILE_NAME),
    )
    .await
}

/// Reads daemon telemetry settings for one typed local package lane.
pub async fn settings_tags_for_local_package_lane(
    codex_home: &Path,
    local_package_lane: LocalPackageLane,
) -> [(&'static str, &'static str); 4] {
    settings_tags_for_path(
        codex_home
            .join(crate::STATE_DIR_NAME)
            .join(local_package_lane.package_root_component())
            .join(crate::SETTINGS_FILE_NAME),
    )
    .await
}

// Merge-safety anchor: foreground telemetry receives a resolved typed package lane here so local packages read only their own daemon settings while unbound execution retains the generic settings path.
/// Reads daemon telemetry settings for a local package lane, or generic settings when unbound.
pub async fn settings_tags_for_local_package_lane_or_default(
    codex_home: &Path,
    local_package_lane: Option<LocalPackageLane>,
) -> [(&'static str, &'static str); 4] {
    match local_package_lane {
        Some(local_package_lane) => {
            settings_tags_for_local_package_lane(codex_home, local_package_lane).await
        }
        None => settings_tags(codex_home).await,
    }
}

async fn settings_tags_for_path(path: impl AsRef<Path>) -> [(&'static str, &'static str); 4] {
    crate::settings::telemetry_tags(path.as_ref())
        .await
        .unwrap_or([
            ("auto_update", "unknown"),
            ("auto_update_setting", "unknown"),
            ("update_interval_setting", "unknown"),
            ("shutdown_grace_setting", "unknown"),
        ])
}
