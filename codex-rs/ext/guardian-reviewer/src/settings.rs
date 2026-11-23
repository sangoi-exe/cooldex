//! Tool restrictions for recognized historical Guardian reviewer sources.

use codex_extension_api::ToolName;
use codex_extension_api::ToolPolicy;

/// Reviewer tool selection and construction restrictions, enforced by core.
pub fn reviewer_tool_policy() -> ToolPolicy {
    ToolPolicy {
        allowed_tools: Some(
            ["exec_command", "write_stdin", "view_image", "exec", "wait"]
                .into_iter()
                .map(ToolName::plain)
                .collect(),
        ),
        require_managed_sandbox: true,
        require_unified_exec: true,
        expose_additional_permissions: false,
    }
}
