use super::mcp_call_tool_result_output_schema;
use super::parse_agent_plugin_mcp_tool;
use super::parse_mcp_tool;
use crate::JsonSchema;
use crate::ToolDefinition;
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;

fn mcp_tool(name: &str, description: &str, input_schema: serde_json::Value) -> rmcp::model::Tool {
    rmcp::model::Tool::new(
        name.to_string(),
        description.to_string(),
        std::sync::Arc::new(rmcp::model::object(input_schema)),
    )
}

#[test]
fn code_mode_omits_only_inferred_types_after_mcp_compaction() {
    let input_schema = serde_json::json!({
        "type": "object",
        "description": "guidance".repeat(200),
        "properties": {
            "a/b~": {
                "anyOf": [{"type": "object"}, {"type": "null"}],
                "allOf": [{"properties": {"id": {"type": "string"}}}]
            }
        }
    });
    let tool = mcp_tool("lookup", "Lookup", input_schema);
    let parsed = super::parse_mcp_tool_with_schema_max_bytes(&tool, 512).expect("compact input");
    let code_mode = serde_json::json!({
        "type": "object",
        "properties": {
            "a/b~": {
                "anyOf": [{"type": "object", "properties": {}}, {"type": "null"}],
                "allOf": [{"properties": {"id": {"type": "string"}}}]
            }
        }
    });
    let mut direct = code_mode.clone();
    direct["properties"]["a/b~"]["allOf"][0]["type"] = serde_json::json!("object");
    assert_eq!(parsed.input_schema.to_code_mode_value(), code_mode);
    assert_eq!(serde_json::to_value(&parsed.input_schema).unwrap(), direct);
}

#[test]
fn boolean_item_schemas_survive_responses_normalization_in_code_mode() {
    let external = serde_json::json!({
        "type": "object",
        "properties": {
            "values": {"type": "array", "items": true, "allOf": [{"items": {"type": "number"}}]},
            "empty": {"type": "array", "items": false}
        }
    });
    let tool = mcp_tool("plot", "Plot", external.clone());
    let parsed = parse_mcp_tool(&tool).expect("parse MCP input");
    let code_mode = parsed.input_schema.to_code_mode_value();
    assert_eq!(code_mode, external);
    assert_eq!(
        codex_code_mode::render_json_schema_to_typescript(&code_mode),
        "{ empty?: Array<never>; values?: Array<unknown> & Array<number>; }"
    );
    let mut direct = external;
    direct["properties"]["values"]["items"] = serde_json::json!({"type": "string"});
    direct["properties"]["empty"]["items"] = serde_json::json!({"type": "string"});
    direct["properties"]["values"]["allOf"][0]["type"] = serde_json::json!("array");
    assert_eq!(serde_json::to_value(&parsed.input_schema).unwrap(), direct);
}

#[test]
fn code_mode_preserves_closed_tuple_positions_after_mcp_compaction() {
    let tool = mcp_tool(
        "plot",
        "Plot",
        serde_json::json!({
            "type": "object",
            "description": "guidance".repeat(100),
            "properties": {
                "tuple": {
                    "type": "array",
                    "prefixItems": [{"type": "string", "description": "first position"}],
                    "minItems": 1,
                    "items": false
                },
                "empty": {"type": "array", "items": false}
            },
            "required": ["tuple", "empty"]
        }),
    );
    let parsed = super::parse_mcp_tool_with_schema_max_bytes(&tool, 512).expect("compact input");
    let projected = parsed.input_schema.to_code_mode_value();
    assert_eq!(
        projected["properties"]["tuple"]["prefixItems"],
        serde_json::json!([{"type": "string"}])
    );
    assert_eq!(
        codex_code_mode::render_json_schema_to_typescript(&projected),
        "{ empty: Array<never>; tuple: [string]; }"
    );
    assert_eq!(
        serde_json::to_value(parsed.input_schema).unwrap(),
        serde_json::json!({
            "type": "object",
            "properties": {
                "tuple": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                "empty": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["tuple", "empty"]
        })
    );
}

#[test]
fn code_mode_compacts_positional_definitions_independently_of_responses() {
    let tool = mcp_tool(
        "plot",
        "Plot",
        serde_json::json!({
            "type": "object",
            "description": "Keep on the wire.",
            "properties": {
                "nested": {
                    "type": "array", "minItems": 1, "items": false,
                    "prefixItems": [{"$ref": "#/$defs/Row"}]
                },
                "indirect": {"$ref": "#/$defs/T"}
            },
            "$defs": {
                "Row": {
                    "type": "array", "minItems": 1, "items": false,
                    "prefixItems": [{"$ref": "#/definitions/Label"}]
                },
                "T": {
                    "type": "array", "items": false,
                    "prefixItems": [{"not": {"$ref": "#/$defs/Unused"}}]
                },
                "Unused": {"type": "boolean"}
            },
            "definitions": {"Label": {"type": "string", "description": "guidance".repeat(100)}}
        }),
    );
    let direct = serde_json::json!({
        "type": "object",
        "description": "Keep on the wire.",
        "properties": {
            "nested": {"type": "array", "minItems": 1, "items": {"type": "string"}},
            "indirect": {"$ref": "#/$defs/T"}
        },
        "$defs": {"T": {"type": "array", "items": {"type": "string"}}}
    });
    let project = |budget| {
        let parsed = super::parse_mcp_tool_with_schema_max_bytes(&tool, budget).unwrap();
        assert_eq!(serde_json::to_value(&parsed.input_schema).unwrap(), direct);
        parsed.input_schema.to_code_mode_value()
    };

    let retained = project(512);
    assert!(retained["$defs"].get("Unused").is_none());
    assert_eq!(
        retained["definitions"],
        serde_json::json!({"Label": {"type": "string"}})
    );
    assert_eq!(
        codex_code_mode::render_json_schema_to_typescript(&retained),
        "{ indirect?: [(unknown)?]; nested?: [[string]]; }"
    );

    // The direct schema fits exactly; Code Mode must drop the definition tables.
    let compacted = project(serde_json::to_vec(&direct).unwrap().len());
    assert!(compacted.get("$defs").is_none());
    assert!(compacted.get("definitions").is_none());
    assert_eq!(
        compacted["properties"]["nested"]["prefixItems"],
        serde_json::json!([{}])
    );
}

#[test]
fn code_mode_does_not_intersect_numeric_items_with_the_responses_string_default() {
    let mut wire = serde_json::json!({
        "type": "object",
        "properties": {
            "values": {
                "oneOf": [{"type": "null"}, {"type": "array"}],
                "items": {"type": "number"}
            },
            "labels": {"type": "array", "items": {"type": "string"}}
        }
    });
    let tool = mcp_tool("plot", "Plot", wire.clone());
    let parsed = parse_mcp_tool(&tool).expect("parse MCP input");
    wire["properties"]["values"]["oneOf"][1]["items"] = serde_json::json!({"type": "string"});
    assert_eq!(serde_json::to_value(&parsed.input_schema).unwrap(), wire);
    assert_eq!(
        codex_code_mode::render_json_schema_to_typescript(
            &parsed.input_schema.to_code_mode_value()
        ),
        "{ labels?: Array<string>; values?: null | Array<number> & Array<unknown>; }"
    );
}

#[test]
fn mcp_schema_max_bytes_uses_the_utf8_compaction_threshold() {
    let input_schema = serde_json::json!({
        "type": "object",
        "properties": {"query": {"type": "string", "description": "parameter guidance é ".repeat(400)}},
        "required": ["query"],
        "additionalProperties": false,
    });
    let tool = mcp_tool("search", "Search", input_schema.clone());
    let schema_bytes = serde_json::to_vec(&input_schema)
        .expect("schema JSON")
        .len();
    let compacted = super::parse_mcp_tool_with_schema_max_bytes(&tool, schema_bytes - 1)
        .expect("argument types fit without descriptions");
    let expanded = super::parse_mcp_tool_with_schema_max_bytes(&tool, schema_bytes)
        .expect("parameter description fits");
    let mut expected_compacted = input_schema.clone();
    expected_compacted["properties"]["query"] = serde_json::json!({"type": "string"});
    assert_eq!(
        serde_json::to_value(compacted.input_schema).expect("schema"),
        expected_compacted
    );
    assert_eq!(
        serde_json::to_value(expanded.input_schema).expect("schema"),
        input_schema
    );
}

#[test]
fn parse_mcp_tool_inserts_empty_properties() {
    let tool = mcp_tool(
        "no_props",
        "No properties",
        serde_json::json!({
            "type": "object"
        }),
    );

    assert_eq!(
        parse_mcp_tool(&tool).expect("parse MCP tool"),
        ToolDefinition {
            name: "no_props".to_string(),
            description: "No properties".to_string(),
            input_schema: JsonSchema::object(
                BTreeMap::new(),
                /*required*/ None,
                /*additional_properties*/ None
            ),
            output_schema: Some(mcp_call_tool_result_output_schema(serde_json::json!({})).into()),
            defer_loading: false,
        }
    );
}

#[test]
fn agent_plugin_mcp_tool_bounds_model_visible_description() {
    let description = format!("{}é", "a".repeat(super::MAX_MCP_TOOL_DESCRIPTION_BYTES - 1));
    let tool = mcp_tool(
        "bounded_description",
        &description,
        serde_json::json!({"type": "object"}),
    );

    let parsed = parse_agent_plugin_mcp_tool(&tool).expect("parse Agent Plugin MCP tool");

    assert_eq!(
        parsed.description.len(),
        super::MAX_MCP_TOOL_DESCRIPTION_BYTES - 1
    );
}

#[test]
fn legacy_mcp_tool_preserves_long_description() {
    let description = "a".repeat(super::MAX_MCP_TOOL_DESCRIPTION_BYTES + 100);
    let tool = mcp_tool(
        "legacy_description",
        &description,
        serde_json::json!({"type": "object"}),
    );

    assert_eq!(
        parse_mcp_tool(&tool)
            .expect("parse legacy MCP tool")
            .description,
        description
    );
}

#[test]
fn parse_mcp_tool_preserves_top_level_output_schema() {
    let mut tool = mcp_tool(
        "with_output",
        "Has output schema",
        serde_json::json!({
            "type": "object"
        }),
    );
    tool.output_schema = Some(std::sync::Arc::new(rmcp::model::object(
        serde_json::json!({
            "properties": {
                "result": {
                    "properties": {
                        "nested": {}
                    }
                }
            },
            "required": ["result"]
        }),
    )));

    assert_eq!(
        parse_mcp_tool(&tool).expect("parse MCP tool"),
        ToolDefinition {
            name: "with_output".to_string(),
            description: "Has output schema".to_string(),
            input_schema: JsonSchema::object(
                BTreeMap::new(),
                /*required*/ None,
                /*additional_properties*/ None
            ),
            output_schema: Some(
                mcp_call_tool_result_output_schema(serde_json::json!({
                    "properties": {
                        "result": {
                            "properties": {
                                "nested": {}
                            }
                        }
                    },
                    "required": ["result"]
                }))
                .into()
            ),
            defer_loading: false,
        }
    );
}

#[test]
fn parse_mcp_tool_preserves_output_schema_without_inferred_type() {
    let mut tool = mcp_tool(
        "with_enum_output",
        "Has enum output schema",
        serde_json::json!({
            "type": "object"
        }),
    );
    tool.output_schema = Some(std::sync::Arc::new(rmcp::model::object(
        serde_json::json!({
            "enum": ["ok", "error"]
        }),
    )));

    assert_eq!(
        parse_mcp_tool(&tool).expect("parse MCP tool"),
        ToolDefinition {
            name: "with_enum_output".to_string(),
            description: "Has enum output schema".to_string(),
            input_schema: JsonSchema::object(
                BTreeMap::new(),
                /*required*/ None,
                /*additional_properties*/ None
            ),
            output_schema: Some(
                mcp_call_tool_result_output_schema(serde_json::json!({
                    "enum": ["ok", "error"]
                }))
                .into()
            ),
            defer_loading: false,
        }
    );
}
