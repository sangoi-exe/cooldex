use crate::FeatureConfig;
use codex_network_proxy::CredentialProviderConfig;
use codex_utils_redacted_string::RedactedString;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;

/// Connection to a board provisioned by the research host.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteMessageBoardConfigToml {
    pub url: String,
    /// Board credential supplied directly by a runtime config override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<RedactedString>,
    /// Read the credential from this environment variable instead of bearer_token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_token_env_var: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolRegistryConfigToml {
    /// Fail the turn when multiple tools share the same effective name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_on_tool_collisions: Option<bool>,
    /// Include authoritative tool information in per-turn request metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_metadata_includes_tool_info: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeModeConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Default yield timeout for code-mode exec calls, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_exec_yield_time_ms: Option<u64>,
    /// Show handler duration, code-mode host duration, and harness overhead
    /// in each code-mode cell response.
    /// Experimental: this option and the response format may change or be removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experimental_show_cell_overhead: Option<bool>,
    /// Maximum UTF-8 bytes per rendered tool input type, with a 16,000-byte minimum and default.
    /// For ordinary MCP tools, this is also at least their server's explicitly configured input limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_input_schema_max_bytes: Option<NonZeroUsize>,
    /// Exact tool namespaces to omit from the code-mode nested tool surface.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded_tool_namespaces: Option<Vec<String>>,
    /// Exact tool namespaces to expose only as direct model tools.
    /// These tools bypass deferral, remain top-level in code-mode-only sessions, and are omitted
    /// from the nested code-mode tool surface.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_only_tool_namespaces: Option<Vec<String>>,
}

impl FeatureConfig for CodeModeConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

// Merge-safety anchor: typed feature config preserves Computer Use local-runtime settings and V2 policy/child-instruction selection.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputerUseConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Absolute path to the source/development Computer Use MCP binary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_bin: Option<PathBuf>,
    /// Absolute path to the source/development Sky binary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sky_bin: Option<PathBuf>,
    /// Command or path used to start Xvfb for the local desktop session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xvfb: Option<PathBuf>,
    /// Command or path used to start Openbox for the local desktop session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openbox: Option<PathBuf>,
    /// Session temp root for Computer Use working files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_root: Option<PathBuf>,
    /// Directory for screenshots saved with `save_screenshot`. Relative paths resolve against the effective Codex home; defaults to its `screenshots` directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_dir: Option<PathBuf>,
    /// Maximum time to wait for Xvfb/Openbox startup, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_ready_timeout: Option<u64>,
    /// Grace period before force-terminating owned session processes, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shutdown_grace_period: Option<u64>,
}

// Merge-safety anchor: Computer Use runtime defaults and the global catalog share these values.
impl ComputerUseConfigToml {
    pub const DEFAULT_XVFB: &'static str = "Xvfb";
    pub const DEFAULT_OPENBOX: &'static str = "openbox";
    pub const DEFAULT_SCREENSHOT_DIR: &'static str = "screenshots";
    pub const DEFAULT_DISPLAY_READY_TIMEOUT_MS: u64 = 5_000;
    pub const DEFAULT_SHUTDOWN_GRACE_PERIOD_MS: u64 = 2_000;
}

impl FeatureConfig for ComputerUseConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

// Merge-safety anchor: the fork's V2 policy selects model guidance, not app-server modes or tool permissions.
/// Selects the built-in MultiAgentV2 delegation policy.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MultiAgentV2Policy {
    #[default]
    ExplicitRequestOnly,
    Proactive,
    Adaptive,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeModeHostConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Keep code mode fail-closed when the standalone host is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_in_process_fallback: Option<bool>,
}

impl FeatureConfig for CodeModeHostConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NonPrefixedMcpToolNamesConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// MCP servers whose tools should omit the legacy `mcp__` namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_names: Option<Vec<String>>,
}

impl FeatureConfig for NonPrefixedMcpToolNamesConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

/// User-configurable settings for Guardian V3.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuardianV3ConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl FeatureConfig for GuardianV3ConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MultiAgentV2ConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<MultiAgentV2Policy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_concurrent_threads_per_session: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 3600000))]
    pub min_wait_timeout_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 3600000))]
    pub max_wait_timeout_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 3600000))]
    pub default_wait_timeout_ms: Option<i64>,
    /// Deprecated compatibility field. Its value is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_hint_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_hint_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_agent_usage_hint_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_usage_hint_text: Option<String>,
    /// Overrides inherited developer instructions for subagents without role-specific instructions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_developer_instructions: Option<String>,
    /// Preserve the parent's model-visible history on full forks and append child instructions.
    /// Defaults to true. Legacy compaction without a reusable context baseline still rebuilds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preserve_fork_prefix: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_agent_mode_hint_text: Option<String>,
    /// Base instructions for fresh V2 children. The global setting is snapshotted at config load as the child default; a role setting is snapshotted at spawn for that role's own child. The selected child base survives turns and reloads, while fresh descendants use the global default unless their own role overrides it. Relative paths resolve against CODEX_HOME.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_instructions_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[a-zA-Z0-9_-]+$"))]
    pub tool_namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_spawn_agent_metadata: Option<bool>,
    /// Exposes `model` and `reasoning_effort` on the multi-agent v2 spawn tool and adds
    /// corresponding guidance to root and subagent usage hints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expose_spawn_agent_model_overrides: Option<bool>,
    /// Expose the multi-agent v2 `wait_agent` tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_agent_enabled: Option<bool>,
    /// Hide native multi-agent tools while retaining the V2 runtime for host-provided tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_native_tools: Option<bool>,
    /// Disable the model's direct-message tools; spawning and automatic child results remain available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_direct_message: Option<bool>,
    /// Keep the message board in memory for a training session, including ephemeral sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_board_in_memory: Option<bool>,
    /// Use a session-scoped remote board instead of local storage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_board_remote: Option<RemoteMessageBoardConfigToml>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub non_code_mode_only: Option<bool>,
}

impl FeatureConfig for MultiAgentV2ConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextManagementConfigToml {
    /// Enables experimental context management.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experimental_mode: Option<bool>,
}

impl FeatureConfig for ContextManagementConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.experimental_mode
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TokenBudgetConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Whether to expose the built-in history and notes extension.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_history_notes_extension: Option<bool>,
    /// Number of tokens remaining before auto-compaction when the wrap-up reminder is emitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub reminder_threshold_tokens: Option<i64>,
    /// Reminder template. `{n_remaining}` is replaced with the tokens remaining before
    /// auto-compaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 2000))]
    pub reminder_message_template: Option<String>,
    /// Guidance appended to the context-window metadata in a developer message.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 2000))]
    pub guidance_message: Option<String>,
    /// Developer message sampled before an automatic context-window rollover.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 2000))]
    pub auto_compact_fallback_prompt: Option<String>,
    /// Additional tokens available after the compaction threshold for fallback note-taking.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub auto_compact_fallback_buffer_tokens: Option<i64>,
}

impl FeatureConfig for TokenBudgetConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RolloutBudgetConfigToml {
    /// Stop when the shared budget is exhausted. Defaults to true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enforce_limit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub limit_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Remaining weighted-token values that trigger reminders when crossed.
    pub reminder_at_remaining_tokens: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0))]
    pub sampling_token_weight: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0))]
    pub prefill_token_weight: Option<f64>,
}

impl FeatureConfig for RolloutBudgetConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CurrentTimeSource {
    #[default]
    System,
    External,
}

/// Which inference boundaries may receive current-time reminders.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CurrentTimeReminderDeliveryMode {
    /// Allow a reminder before any inference request once the interval is due.
    #[default]
    AnyInference,
    /// Allow reminders after user input or tool output; new context windows still force one.
    AfterUserOrToolOutput,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CurrentTimeReminderConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminder_interval_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_source: Option<CurrentTimeSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_mode: Option<CurrentTimeReminderDeliveryMode>,
    /// Expose the input-interruptible `clock.sleep` tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sleep_tool: Option<bool>,
}

impl FeatureConfig for CurrentTimeReminderConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

/// How the sleep tool is selected when its feature gate is enabled.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SleepToolMode {
    /// Preserve the existing model and legacy clock configuration defaults.
    #[default]
    ModelDriven,
    /// Register sleep regardless of the model or legacy clock configuration.
    AlwaysOn,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SleepToolConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<SleepToolMode>,
}

impl FeatureConfig for SleepToolConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemovedAppsMcpPathOverrideConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkProxyConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_socks5: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socks_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_socks5_udp: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_upstream_proxy: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dangerously_allow_non_loopback_proxy: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dangerously_allow_all_unix_sockets: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<NetworkProxyModeToml>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domains: Option<BTreeMap<String, NetworkProxyDomainPermissionToml>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unix_sockets: Option<BTreeMap<String, NetworkProxyUnixSocketPermissionToml>>,
    /// Permits local servers and direct host-loopback connections and skips the proxy's
    /// additional private-network destination checks. Proxy domain rules still apply.
    /// Defaults to true for MXC, which cannot enforce false; otherwise defaults to false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_local_binding: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_broker: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials: Option<BTreeMap<String, CredentialProviderConfig>>,
}

impl FeatureConfig for NetworkProxyConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NetworkProxyModeToml {
    Limited,
    Full,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NetworkProxyDomainPermissionToml {
    Allow,
    Deny,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NetworkProxyUnixSocketPermissionToml {
    Allow,
    Deny,
}

/// Background compaction settings. A threshold alone does not enable the feature.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AsyncCompactionConfigToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Percentage of the model's full context window that starts background compaction.
    /// Defaults to 65; valid values are 1–100, including when disabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 100))]
    pub model_async_compact_threshold_percent: Option<u8>,
}

impl FeatureConfig for AsyncCompactionConfigToml {
    fn enabled(&self) -> Option<bool> {
        self.enabled
    }
}
