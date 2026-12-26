//! Read-only connection state; observing a server must not start it.

use std::collections::HashMap;

use codex_protocol::mcp::McpServerConnectionStatus;

use super::McpConnectionSet;
use super::McpServerConnection;

impl McpServerConnection {
    async fn status(&self) -> McpServerConnectionStatus {
        if self.startup_is_dormant() && !self.client.cancel_token.is_cancelled() {
            McpServerConnectionStatus::NotStarted
        } else {
            self.client.connection_status().await
        }
    }
}

impl McpConnectionSet {
    pub(crate) async fn has_reusable_status_catalog(&self, name: &str) -> bool {
        let Some(view) = self.servers.get(name) else {
            return false;
        };
        let connection = &view.connection;
        connection
            .identity
            .as_ref()
            .is_some_and(|identity| identity.has_fixed_status_credentials())
            && matches!(
                connection.status().await,
                McpServerConnectionStatus::Connected | McpServerConnectionStatus::Starting
            )
    }
    pub(crate) async fn connection_statuses(&self) -> HashMap<String, McpServerConnectionStatus> {
        use McpServerConnectionStatus as Status;

        let mut statuses = self
            .disabled_servers
            .iter()
            .map(|name| (name.clone(), Status::Disabled))
            .collect::<HashMap<_, _>>();
        for (name, view) in &self.servers {
            statuses.insert(name.clone(), view.connection.status().await);
        }
        statuses
    }
}
