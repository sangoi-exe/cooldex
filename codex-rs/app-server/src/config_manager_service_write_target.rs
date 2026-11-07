//! Select the single physical target for a logical user-config write.

use super::ConfigManagerError;
use super::paths_match;
use codex_app_server_protocol::ConfigWriteErrorCode;
use codex_app_server_protocol::MergeStrategy;
use codex_config::CONFIG_TOML_FILE;
use codex_config::loader::UserConfigPathOwner;
use codex_config::loader::ensure_user_config_write_targets_distinct;
use codex_config::loader::initialize_user_config_appendix;
use codex_config::loader::user_config_appendix_path;
use codex_config::loader::user_config_path_owner;
use codex_utils_absolute_path::AbsolutePathBuf;
use std::path::Path;
use std::path::PathBuf;
use tokio::task;
use toml::Value as TomlValue;

pub(super) struct WriteTarget {
    logical_path: AbsolutePathBuf,
    appendix_path: AbsolutePathBuf,
    requested_path: Option<AbsolutePathBuf>,
    is_base: bool,
    owner: Option<UserConfigPathOwner>,
}

pub(super) struct SelectedWriteTarget {
    path: AbsolutePathBuf,
    base_owner: Option<UserConfigPathOwner>,
}

impl WriteTarget {
    pub(super) fn new(
        codex_home: &Path,
        logical_path: &AbsolutePathBuf,
        requested_path: Option<String>,
    ) -> Result<Self, ConfigManagerError> {
        let main_path = AbsolutePathBuf::from_absolute_path(codex_home.join(CONFIG_TOML_FILE))
            .map_err(|err| ConfigManagerError::io("failed to resolve user config path", err))?;
        let appendix_path =
            AbsolutePathBuf::from_absolute_path(user_config_appendix_path(codex_home))
                .map_err(|err| ConfigManagerError::io("failed to resolve appendix path", err))?;
        let requested_path = requested_path
            .map(|path| AbsolutePathBuf::from_absolute_path(PathBuf::from(path)))
            .transpose()
            .map_err(|err| ConfigManagerError::io("failed to resolve user config path", err))?;
        Ok(Self {
            logical_path: logical_path.clone(),
            appendix_path,
            requested_path,
            // The loader uses this path identity to decide whether a second User layer exists.
            is_base: logical_path == &main_path,
            owner: None,
        })
    }

    /// Return child paths only when a mixed parent upsert must be projected after merging.
    pub(super) fn classify(
        &mut self,
        segments: &[String],
        value: Option<&TomlValue>,
        strategy: &MergeStrategy,
    ) -> Result<Option<Vec<Vec<String>>>, ConfigManagerError> {
        if !self.is_base {
            return Ok(None);
        }
        let owner = user_config_path_owner(segments);
        if owner != UserConfigPathOwner::Mixed {
            self.add_owner(owner)?;
            return Ok(None);
        }

        let Some(table) = value
            .filter(|_| matches!(strategy, MergeStrategy::Upsert))
            .and_then(TomlValue::as_table)
        else {
            return Err(mixed_owners_error());
        };
        let mut paths = Vec::with_capacity(table.len());
        for child in table.keys() {
            let mut path = segments.to_vec();
            path.push(child.clone());
            self.add_owner(user_config_path_owner(&path))?;
            paths.push(path);
        }
        Ok(Some(paths))
    }

    pub(super) fn claim_empty_container(&mut self) -> Result<(), ConfigManagerError> {
        self.add_owner(UserConfigPathOwner::Main)
    }

    fn add_owner(&mut self, owner: UserConfigPathOwner) -> Result<(), ConfigManagerError> {
        if owner == UserConfigPathOwner::Mixed
            || self.owner.is_some_and(|selected| selected != owner)
        {
            return Err(mixed_owners_error());
        }
        self.owner = Some(owner);
        Ok(())
    }

    pub(super) fn finish(self) -> Result<SelectedWriteTarget, ConfigManagerError> {
        let base_owner = self
            .is_base
            .then_some(self.owner.unwrap_or(UserConfigPathOwner::Main));
        let path = if base_owner == Some(UserConfigPathOwner::Appendix) {
            self.appendix_path
        } else {
            self.logical_path
        };
        if self
            .requested_path
            .as_ref()
            .is_some_and(|requested| !paths_match(&path, requested))
        {
            return Err(ConfigManagerError::write(
                ConfigWriteErrorCode::ConfigLayerReadonly,
                "The requested file is not the physical owner of these user config edits",
            ));
        }
        Ok(SelectedWriteTarget { path, base_owner })
    }
}

impl SelectedWriteTarget {
    pub(super) fn is_appendix(&self) -> bool {
        self.base_owner == Some(UserConfigPathOwner::Appendix)
    }

    pub(super) fn path(&self) -> &AbsolutePathBuf {
        &self.path
    }

    pub(super) fn into_path(self) -> AbsolutePathBuf {
        self.path
    }

    pub(super) async fn prepare(&self, codex_home: &Path) -> Result<(), ConfigManagerError> {
        let Some(owner) = self.base_owner else {
            return Ok(());
        };
        let codex_home = codex_home.to_path_buf();
        task::spawn_blocking(move || {
            ensure_user_config_write_targets_distinct(&codex_home)?;
            if owner == UserConfigPathOwner::Appendix {
                initialize_user_config_appendix(&codex_home)?;
            }
            Ok(())
        })
        .await
        .map_err(|err| {
            ConfigManagerError::anyhow("config target preparation task panicked", err.into())
        })?
        .map_err(|err| ConfigManagerError::io("failed to prepare user config target", err))
    }
}

fn mixed_owners_error() -> ConfigManagerError {
    ConfigManagerError::write(
        ConfigWriteErrorCode::ConfigValidationError,
        "Base user config edits must have a single physical owner",
    )
}
