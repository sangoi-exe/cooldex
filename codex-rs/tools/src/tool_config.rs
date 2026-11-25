use codex_features::Feature;
use codex_features::Features;
use codex_protocol::config_types::ModeKind;

pub fn request_user_input_available_modes(features: &Features) -> Vec<ModeKind> {
    features
        .enabled(Feature::DefaultModeRequestUserInput)
        .then_some(ModeKind::Default)
        .into_iter()
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolEnvironmentMode {
    None,
    Single,
    Multiple,
}

impl ToolEnvironmentMode {
    pub fn from_count(count: usize) -> Self {
        match count {
            0 => Self::None,
            1 => Self::Single,
            _ => Self::Multiple,
        }
    }

    pub fn has_environment(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[cfg(test)]
#[path = "tool_config_tests.rs"]
mod tests;
