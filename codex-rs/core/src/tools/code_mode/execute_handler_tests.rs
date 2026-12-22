//! Check the catalog at the Core-to-host boundary, including the JS-visible guidance.

use super::*;
use crate::code_mode_host::ProcessOwnedGrpcCodeModeSessionProvider;
use crate::tools::code_mode::execute_spec::create_code_mode_tool;
use codex_code_mode::CodeModeSessionProvider;
use codex_code_mode::ExecuteRequest;
use codex_code_mode::FunctionCallOutputContentItem;
use codex_code_mode::NoopCodeModeSessionDelegate;
use codex_code_mode::RuntimeResponse;
use codex_protocol::openai_models::IndirectDescriptionPrefixes;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ResponsesApiTool;
use pretty_assertions::assert_eq;
use std::ops::Range;

fn namespace(instructions: &str, description: &str, tools: Range<usize>) -> CodeModeNestedTool {
    let spec = ToolSpec::Namespace(ResponsesApiNamespace {
        name: "sample".into(),
        description: instructions.into(),
        tools: tools
            .map(|index| {
                ResponsesApiNamespaceTool::Function(ResponsesApiTool {
                    name: format!("lookup_{index}"),
                    description: description.into(),
                    strict: false,
                    defer_loading: None,
                    parameters: JsonSchema::default(),
                    output_schema: None,
                })
            })
            .collect(),
    });
    (Arc::new(spec), None)
}

fn catalog(
    specs: Vec<CodeModeNestedTool>,
) -> (
    Vec<codex_code_mode::ToolDefinition>,
    HashMap<String, String>,
) {
    let handler = CodeModeExecuteHandler::new(create_code_mode_tool(String::new()), specs);
    let config = IndirectDescriptionPrefixes {
        namespaces: Some([("sample".into(), "Prefix".into())].into()),
        ..Default::default()
    };
    let prefixes = IndirectNamespacePrefixes::new(Some(&config), []).unwrap();
    (
        handler.tool_catalog(None, &prefixes),
        handler.namespace_instructions,
    )
}

#[test]
fn conflicting_namespace_instructions_stay_with_their_tools() {
    let (tools, shared) = catalog(vec![
        namespace("First", "Read", 0..1),
        namespace("Second", "Write", 1..2),
        namespace("First", "List", 2..3),
    ]);
    assert!(shared.is_empty());
    assert_eq!(tools[0].description, "Prefix\n\nRead\n\nFirst");
    assert_eq!(tools[1].description, "Prefix\n\nWrite\n\nSecond");
    assert_eq!(tools[2].description, "Prefix\n\nList\n\nFirst");
}

#[tokio::test]
async fn large_namespace_preserves_instructions_across_catalog_refreshes() -> anyhow::Result<()> {
    let host = codex_utils_cargo_bin::cargo_bin("codex-code-mode-host")?;
    let provider = ProcessOwnedGrpcCodeModeSessionProvider::with_host_program(host);
    let session = provider
        .create_session()
        .await
        .map_err(anyhow::Error::msg)?;
    // Repeating 56,000 bytes on 1,418 tools would exceed the 64 MiB frame limit.
    for marker in ["A", "A", "B"] {
        let instructions = marker.repeat(56_000);
        let (enabled_tools, namespace_instructions) = catalog(vec![
            namespace(&instructions, "", 0..1),
            namespace(&instructions, "Read", 1..1418),
        ]);
        assert_eq!(
            namespace_instructions,
            HashMap::from([("sample".into(), instructions)])
        );
        let source = format!(
            r#"
const instructions = "{marker}".repeat(56000);
const empty = ALL_TOOLS.find(t => t.name === "sample__lookup_0");
const others = ALL_TOOLS.filter(t => t.description === "Prefix\n\nRead\n\n" + instructions);
text([empty.description === "Prefix\n\n\n\n" + instructions, others.length]);
"#
        );
        let response = session
            .execute(
                ExecuteRequest {
                    tool_call_id: "catalog".into(),
                    enabled_tools,
                    namespace_instructions,
                    source,
                    yield_time_ms: None,
                    max_output_tokens: None,
                },
                Arc::new(NoopCodeModeSessionDelegate),
                None,
            )
            .await
            .map_err(anyhow::Error::msg)?
            .initial_response()
            .await
            .map_err(anyhow::Error::msg)?;
        let RuntimeResponse::Result {
            content_items,
            error_text: None,
            ..
        } = response
        else {
            anyhow::bail!("unexpected catalog response: {response:?}");
        };
        assert_eq!(
            content_items,
            vec![FunctionCallOutputContentItem::InputText {
                text: "[true,1417]".into(),
            }]
        );
    }
    session.shutdown().await.map_err(anyhow::Error::msg)
}
