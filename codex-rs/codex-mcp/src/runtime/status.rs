//! Read selected-server metadata from one published thread runtime.

use super::PublishedMcpRuntime;
use crate::CODEX_APPS_MCP_SERVER_NAME;
use crate::EffectiveMcpServer;
use codex_login::CodexAuth;
use std::collections::HashMap;
use std::sync::Arc;

use super::McpRuntime;
use super::McpRuntimeContext;
use crate::McpConfig;
use crate::McpServerStatusSnapshot;
use crate::McpSnapshotDetail;
use crate::ResolvedMcpServer;
use crate::mcp::collect_mcp_server_status_snapshot_from_manager;
use crate::mcp::compute_auth_statuses;
use crate::mcp::effective_mcp_servers;

/// Holds a single publication while fresh discovery runs beside it.
pub struct McpStatusSelection {
    runtime: Arc<PublishedMcpRuntime>,
    config: Arc<McpConfig>,
    servers: HashMap<String, EffectiveMcpServer>,
    context: McpRuntimeContext,
}

impl McpRuntime {
    /// Reuses the selected connection and catalog without starting unrelated servers.
    /// Configuration and metadata belong to the same captured runtime publication.
    /// An expected registration excludes mismatched connections before discovery.
    pub async fn server_status_snapshot(
        &self,
        server: &str,
        detail: McpSnapshotDetail,
        expected_registration: Option<&ResolvedMcpServer>,
        runtime_context: &McpRuntimeContext,
    ) -> anyhow::Result<(Arc<McpConfig>, McpServerStatusSnapshot)> {
        let current = self.current.load_full();
        let config = Arc::clone(
            current
                .config
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("MCP runtime is not configured"))?,
        );
        let mut servers = effective_mcp_servers(&config, current.auth.as_ref());
        servers.retain(|name, _| {
            name == server
                && expected_registration
                    .is_none_or(|expected| config.mcp_server_catalog.server(name) == Some(expected))
        });
        if config.xaa_enabled
            && servers
                .values()
                .any(|server| matches!(server.config().auth, codex_config::McpServerAuth::EmaAuth))
        {
            // Finish selected startup and any rejected-grant cleanup before reading auth.
            current
                .connections
                .list_available_server_infos(|name| name == server)
                .await;
        }
        let snapshot = current
            .status_snapshot(&config, servers, detail, runtime_context)
            .await;
        Ok((config, snapshot))
    }

    /// Reserve only active, unchanged registrations, leaving the rest for fresh discovery.
    pub async fn select_status_servers(
        &self,
        expected: &McpConfig,
        auth: Option<&CodexAuth>,
        remaining: &mut HashMap<String, EffectiveMcpServer>,
        context: &McpRuntimeContext,
    ) -> Option<McpStatusSelection> {
        let current = self.current.load_full();
        let config = current.config.as_ref()?;
        // Merge-safety anchor: this catalog stores exposure and client policy on McpConfig, not scoped keys.
        if !current.auth_matches(auth)
            || !current
                .environments_match(&context.environment_selections, &context.ready_environments)
            || expected.host_cwd != config.host_cwd
            || expected.environment_cwds != config.environment_cwds
            || expected.environment_use_mxc != config.environment_use_mxc
            || expected.config_layer_stack.requirements_toml()
                != config.config_layer_stack.requirements_toml()
            || expected.requires_read_only_mcp_tools != config.requires_read_only_mcp_tools
            || expected.client_elicitation_capability != config.client_elicitation_capability
            || expected.protocol_mode != config.protocol_mode
            || expected.discover_local_stdio != config.discover_local_stdio
            || expected.mcp_tool_list_changed != config.mcp_tool_list_changed
            || expected.prefix_mcp_tool_names != config.prefix_mcp_tool_names
            || expected.non_prefixed_mcp_tool_servers != config.non_prefixed_mcp_tool_servers
            || expected.chatgpt_base_url != config.chatgpt_base_url
        {
            return None;
        }
        let mut servers = HashMap::new();
        for (name, server) in std::mem::take(remaining) {
            if name != CODEX_APPS_MCP_SERVER_NAME
                && let Some(registration) = config.mcp_server_catalog.server(&name)
                && expected.mcp_server_catalog.server(&name) == Some(registration)
                && config.permission_profile_for_server(&name)
                    == expected.permission_profile_for_server(&name)
                && current.connections.has_reusable_status_catalog(&name).await
            {
                servers.insert(name, server);
            } else {
                remaining.insert(name, server);
            }
        }
        if servers.is_empty() {
            return None;
        }
        Some(McpStatusSelection {
            config: Arc::clone(config),
            runtime: current,
            servers,
            context: context.clone(),
        })
    }
}

impl McpStatusSelection {
    pub async fn snapshot(self, detail: McpSnapshotDetail) -> McpServerStatusSnapshot {
        self.runtime
            .status_snapshot(&self.config, self.servers, detail, &self.context)
            .await
    }
}

impl PublishedMcpRuntime {
    async fn status_snapshot(
        &self,
        config: &McpConfig,
        servers: HashMap<String, EffectiveMcpServer>,
        detail: McpSnapshotDetail,
        runtime_context: &McpRuntimeContext,
    ) -> McpServerStatusSnapshot {
        let runtime_context = runtime_context.clone().with_selected_environments(
            Arc::clone(&self.environment_selections),
            self.ready_environments.clone(),
        );
        let auth_statuses = compute_auth_statuses(
            servers.iter(),
            config.mcp_oauth_credentials_store_mode,
            config.auth_keyring_backend_kind,
            self.auth.as_ref(),
            self.auth_manager.as_ref(),
            &config.ema_state,
            &runtime_context,
        )
        .await;
        collect_mcp_server_status_snapshot_from_manager(
            &self.connections,
            auth_statuses,
            servers.into_keys().collect(),
            detail,
        )
        .await
    }
}
