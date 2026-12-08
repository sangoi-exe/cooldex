//! Base-user configuration for the optional personal WhatsApp channel.

use std::io;
use std::path::Path;
use std::path::PathBuf;

use crate::AbsolutePathBuf;
use crate::ConfigLayerSource;
use crate::ConfigLayerStack;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use toml::Value as TomlValue;

/// The mergeable TOML shape. Required fields are checked against the base user layer, not against a merged config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct WhatsAppToml {
    /// International phone number: 1–15 ASCII digits starting with a nonzero digit, optionally preceded by `+`.
    #[schemars(required)]
    pub target_number: Option<String>,
    /// Absolute path to the Chromium executable; existence is checked only when the service starts.
    #[schemars(required)]
    pub chromium_path: Option<PathBuf>,
    /// Enable the configured channel. Defaults to true.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Include spawned agents' assistant text. Defaults to false.
    #[serde(default)]
    pub include_subagent_messages: bool,
}

const fn default_enabled() -> bool {
    true
}

impl Default for WhatsAppToml {
    fn default() -> Self {
        Self {
            target_number: None,
            chromium_path: None,
            enabled: default_enabled(),
            include_subagent_messages: false,
        }
    }
}

/// Validated personal channel settings selected solely from the base user config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsAppConfig {
    pub target_number: String,
    pub chromium_path: PathBuf,
    pub enabled: bool,
    pub include_subagent_messages: bool,
}

impl WhatsAppConfig {
    /// Select only the `<codex_home>/config.toml` base user layer. Other layers cannot configure or redirect this channel.
    pub fn from_layers(stack: &ConfigLayerStack, codex_home: &Path) -> io::Result<Option<Self>> {
        let base_file =
            AbsolutePathBuf::from_absolute_path_checked(codex_home.join(crate::CONFIG_TOML_FILE))?;
        let mut layers = stack
            .layers_low_to_high()
            .filter(|layer| matches!(&layer.name, ConfigLayerSource::User { file, profile: None } if file == &base_file));
        let Some(base) = layers.next() else {
            return Ok(None);
        };
        if layers.next().is_some() {
            return Err(invalid_config("multiple base user configuration layers"));
        }
        Self::from_base_value(&base.config)
    }

    /// Load the local base user config without selecting a profile or reading project settings.
    pub fn load_base(codex_home: &Path) -> io::Result<Option<Self>> {
        Self::from_base_value(&crate::loader::read_local_base_user_config(codex_home)?)
    }

    /// Validate the channel in an already parsed base user configuration.
    pub fn from_base_value(base: &TomlValue) -> io::Result<Option<Self>> {
        let Some(value) = base.get("whatsapp") else {
            return Ok(None);
        };
        let config: WhatsAppToml = value.clone().try_into().map_err(invalid_config)?;
        let number = config
            .target_number
            .ok_or_else(|| invalid_config("target_number is required"))?;
        let number = number.strip_prefix('+').unwrap_or(&number);
        if number.is_empty()
            || number.len() > 15
            || number.starts_with('0')
            || !number.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(invalid_config(
                "target_number must contain 1–15 ASCII digits starting with a nonzero digit, optionally preceded by +",
            ));
        }
        let chromium_path = config
            .chromium_path
            .ok_or_else(|| invalid_config("chromium_path is required"))?;
        if !chromium_path.is_absolute() {
            return Err(invalid_config("chromium_path must be absolute"));
        }
        Ok(Some(Self {
            target_number: number.to_owned(),
            chromium_path,
            enabled: config.enabled,
            include_subagent_messages: config.include_subagent_messages,
        }))
    }
}

fn invalid_config(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid [whatsapp] configuration: {message}"),
    )
}

#[cfg(test)]
#[path = "whatsapp_tests.rs"]
mod tests;
