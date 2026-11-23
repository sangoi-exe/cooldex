//! Identifies MCP approval declarations without constructing a review request.

use codex_protocol::mcp_approval_meta::REQUEST_TYPE_APPROVAL_REQUEST;
use codex_protocol::mcp_approval_meta::REQUEST_TYPE_KEY;
use codex_rmcp_client::Elicitation;
use serde_json::Value;

// Merge-safety anchor: declared MCP approvals reach the live policy owner without constructing a private review request.
pub fn is_mcp_approval_request(elicitation: &Elicitation) -> bool {
    matches!(elicitation, Elicitation::Mcp(_))
        && elicitation
            .meta()
            .and_then(|meta| meta.get(REQUEST_TYPE_KEY))
            .and_then(Value::as_str)
            == Some(REQUEST_TYPE_APPROVAL_REQUEST)
}

#[cfg(test)]
#[path = "elicitation_tests.rs"]
mod tests;
