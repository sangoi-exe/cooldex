//! Prepares nested tool definitions for execution and search.
//! Cached definitions stay borrowed; the collector owns signature preparation.

use crate::tools::registry::CoreToolRuntime;
use codex_code_mode::ToolDefinition;
use codex_tools::ToolSpec;
use std::borrow::Cow;

pub(crate) fn prepare_code_mode_tool_definitions<'a>(
    runtime: Option<&'a dyn CoreToolRuntime>,
    spec: &ToolSpec,
    code_mode_input_schema_max_bytes: Option<usize>,
) -> Cow<'a, [ToolDefinition]> {
    if let Some(definitions) = runtime
        .and_then(|runtime| runtime.cached_code_mode_definitions(code_mode_input_schema_max_bytes))
    {
        return Cow::Borrowed(definitions);
    }

    Cow::Owned(codex_tools::collect_code_mode_tool_definitions(
        std::iter::once(spec),
        code_mode_input_schema_max_bytes,
    ))
}
