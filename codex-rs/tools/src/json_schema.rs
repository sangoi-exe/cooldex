//! Parse catalog overrides and normalize external tool schemas with their size policy.

mod compaction;
mod traversal;
mod types;

pub use types::AdditionalProperties;
pub use types::JsonSchema;
pub use types::JsonSchemaPrimitiveType;
pub use types::JsonSchemaType;

use compaction::DEFAULT_COMPACT_TOOL_SCHEMA_BYTES;
use compaction::compact_large_tool_schema;
use traversal::for_each_schema_child;
use types::CodeModeProjection;
use types::CodeModeSchemaChange;
use types::CodeModeSchemaHint;

use serde_json::Value as JsonValue;
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;

const DEFINITION_TABLE_KEYS: [&str; 2] = ["$defs", "definitions"];
const SCHEMA_CHILD_KEYS: [&str; 4] = ["items", "anyOf", "oneOf", "allOf"];
const COMPOSITION_SCHEMA_KEYS: [&str; 3] = ["anyOf", "oneOf", "allOf"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SchemaTarget {
    Responses,
    CodeMode,
}

/// Parse catalog parameters without normalization or compaction.
/// Consumers own fallback and transport-specific requirements.
pub fn parse_catalog_tool_parameters(parameters: &str) -> Result<JsonSchema, &'static str> {
    let parameters: JsonValue =
        serde_json::from_str(parameters).map_err(|_| "schema is not valid JSON")?;
    if !parameters.is_object() || parameters["type"] != "object" {
        return Err("schema must declare an object type");
    }
    serde_json::from_value(parameters).map_err(|_| "schema uses unsupported JSON Schema structures")
}

/// Parse the tool `input_schema` or return an error for invalid schema.
pub fn parse_tool_input_schema(input_schema: &JsonValue) -> Result<JsonSchema, serde_json::Error> {
    let (mut value, _) = prepare_tool_input_schema(input_schema, SchemaTarget::Responses);
    compact_large_tool_schema(&mut value, DEFAULT_COMPACT_TOOL_SCHEMA_BYTES);
    deserialize_tool_input_schema(value)
}

/// Keep Responses normalization separate from the constraints supplied by external tools.
pub(crate) fn parse_external_tool_input_schema(
    input_schema: &JsonValue,
    max_bytes: Option<usize>,
) -> Result<JsonSchema, serde_json::Error> {
    let max_bytes = max_bytes.unwrap_or(DEFAULT_COMPACT_TOOL_SCHEMA_BYTES);
    let (mut direct, hints) = prepare_tool_input_schema(input_schema, SchemaTarget::Responses);
    compact_large_tool_schema(&mut direct, max_bytes);
    if !hints
        .iter()
        .any(|hint| matches!(hint.change, CodeModeSchemaChange::PrefixItems(_)))
    {
        return deserialize_with_code_mode_hints(direct, hints);
    }

    // Merge-safety anchor: a position can be the only reference to a definition.
    // Counting that definition in Responses can trigger a lossy compaction pass.
    let mut schema = deserialize_tool_input_schema(direct)?;
    let (mut positional, hints) = prepare_tool_input_schema(input_schema, SchemaTarget::CodeMode);
    compact_large_tool_schema(&mut positional, max_bytes);
    let projected = deserialize_with_code_mode_hints(positional, hints)?;
    schema.code_mode = CodeModeProjection::Prepared(Arc::new(projected.to_code_mode_value()));
    Ok(schema)
}

fn deserialize_with_code_mode_hints(
    mut value: JsonValue,
    mut hints: Vec<CodeModeSchemaHint>,
) -> Result<JsonSchema, serde_json::Error> {
    // Compaction and definition pruning can discard a whole subtree, but never move one.
    hints.retain_mut(|hint| {
        let Some(node) = value.pointer_mut(hint.path.as_str()) else {
            return false;
        };
        if let CodeModeSchemaChange::PrefixItems(prefix) = &mut hint.change {
            let Some(JsonValue::Array(items)) = node.get_mut("prefixItems") else {
                return false;
            };
            *prefix = std::mem::take(items).into_boxed_slice();
            return true;
        }
        node["type"].is_string()
    });
    let mut schema = deserialize_tool_input_schema(value)?;
    schema.code_mode = CodeModeProjection::FromDirect(hints.into_boxed_slice());
    Ok(schema)
}

/// Parse a trusted tool `input_schema` without running large-schema compaction.
pub fn parse_tool_input_schema_without_compaction(
    input_schema: &JsonValue,
) -> Result<JsonSchema, serde_json::Error> {
    let (value, _) = prepare_tool_input_schema(input_schema, SchemaTarget::Responses);
    deserialize_tool_input_schema(value)
}

fn prepare_tool_input_schema(
    input_schema: &JsonValue,
    target: SchemaTarget,
) -> (JsonValue, Vec<CodeModeSchemaHint>) {
    let mut schema = input_schema.clone();
    let hints = sanitize_json_schema(&mut schema, target);
    prune_unreachable_definitions(&mut schema, target);
    (schema, hints)
}

fn deserialize_tool_input_schema(input_schema: JsonValue) -> Result<JsonSchema, serde_json::Error> {
    let schema: JsonSchema = serde_json::from_value(input_schema)?;
    if matches!(
        schema.schema_type,
        Some(JsonSchemaType::Single(JsonSchemaPrimitiveType::Null))
    ) {
        return Err(singleton_null_schema_error());
    }
    Ok(schema)
}

fn has_composition_keyword(map: &serde_json::Map<String, JsonValue>) -> bool {
    COMPOSITION_SCHEMA_KEYS
        .into_iter()
        .any(|key| map.contains_key(key))
}

/// Sanitize a JSON Schema (as serde_json::Value) so it can fit our limited
/// schema representation. This function:
/// - Ensures every typed schema object has a `"type"` when required.
/// - Preserves explicit `anyOf`, `oneOf`, and `allOf`.
/// - Preserves `$ref` and reachable local `$defs` / `definitions`.
/// - Collapses `const` into single-value `enum`.
/// - Fills required child fields for object/array schema types, including
///   nullable unions, with permissive defaults when absent.
/// - Coerces object schemas with no recognized schema hints into `{}`.
fn sanitize_json_schema(value: &mut JsonValue, target: SchemaTarget) -> Vec<CodeModeSchemaHint> {
    // Build pointers on the way out, so an explicit type needs no path allocation.
    let mut hints = Vec::new();
    match value {
        JsonValue::Bool(original) => {
            // Merge-safety anchor: the wire placeholder is not an explicit string constraint.
            hints.push(CodeModeSchemaHint {
                change: CodeModeSchemaChange::Boolean(*original),
                ..Default::default()
            });
            *value = json!({ "type": "string" });
        }
        JsonValue::Array(values) => {
            for (index, value) in values.iter_mut().enumerate() {
                for mut hint in sanitize_json_schema(value, target) {
                    hint.path.push_front(index);
                    hints.push(hint);
                }
            }
        }
        JsonValue::Object(map) => {
            for key in ["properties"].into_iter().chain(DEFINITION_TABLE_KEYS) {
                let Some(table) = map.get_mut(key) else {
                    continue;
                };
                let Some(table) = table.as_object_mut() else {
                    if key != "properties" {
                        map.remove(key);
                    }
                    continue;
                };
                for (name, value) in table {
                    for mut hint in sanitize_json_schema(value, target) {
                        hint.path.push_front(name.as_str());
                        hint.path.push_front(key);
                        hints.push(hint);
                    }
                }
            }
            // Merge-safety anchor: Responses omits positions but examines their
            // sanitized values inside reachable definitions. Code Mode renders them.
            if let Some(prefix) = map.get_mut("prefixItems") {
                if target == SchemaTarget::Responses {
                    let _ = sanitize_json_schema(prefix, target);
                }
                if prefix.as_array().is_some_and(|items| !items.is_empty()) {
                    hints.push(CodeModeSchemaHint {
                        change: CodeModeSchemaChange::PrefixItems(Box::default()),
                        ..Default::default()
                    });
                }
            }
            for key in SCHEMA_CHILD_KEYS
                .into_iter()
                .chain(["additionalProperties"])
            {
                if let Some(value) = map.get_mut(key)
                    && !(key == "additionalProperties" && value.is_boolean())
                {
                    for mut hint in sanitize_json_schema(value, target) {
                        hint.path.push_front(key);
                        hints.push(hint);
                    }
                }
            }

            if let Some(const_value) = map.remove("const") {
                map.insert("enum".to_string(), JsonValue::Array(vec![const_value]));
            }

            let mut schema_types = normalized_schema_types(map);

            if schema_types.is_empty() && (map.contains_key("$ref") || has_composition_keyword(map))
            {
                return hints;
            }

            if schema_types.is_empty() {
                if map.contains_key("properties")
                    || map.contains_key("required")
                    || map.contains_key("additionalProperties")
                {
                    schema_types.push(JsonSchemaPrimitiveType::Object);
                } else if map.contains_key("items") || map.contains_key("prefixItems") {
                    schema_types.push(JsonSchemaPrimitiveType::Array);
                } else if map.contains_key("enum") || map.contains_key("format") {
                    schema_types.push(JsonSchemaPrimitiveType::String);
                } else if map.contains_key("minimum")
                    || map.contains_key("maximum")
                    || map.contains_key("exclusiveMinimum")
                    || map.contains_key("exclusiveMaximum")
                    || map.contains_key("multipleOf")
                {
                    schema_types.push(JsonSchemaPrimitiveType::Number);
                } else {
                    map.clear();
                    return hints;
                }
                hints.push(CodeModeSchemaHint::default());
            }

            write_schema_types(map, &schema_types);
            ensure_default_children_for_schema_types(map, &schema_types, &mut hints);
        }
        _ => {}
    }
    hints
}

fn ensure_default_children_for_schema_types(
    map: &mut serde_json::Map<String, JsonValue>,
    schema_types: &[JsonSchemaPrimitiveType],
    hints: &mut Vec<CodeModeSchemaHint>,
) {
    if schema_types.contains(&JsonSchemaPrimitiveType::Object) && !map.contains_key("properties") {
        map.insert(
            "properties".to_string(),
            JsonValue::Object(serde_json::Map::new()),
        );
    }

    if schema_types.contains(&JsonSchemaPrimitiveType::Array) && !map.contains_key("items") {
        // Merge-safety anchor: the Responses item default must not constrain a sibling array schema in Code Mode.
        map.insert("items".to_string(), json!({ "type": "string" }));
        let mut hint = CodeModeSchemaHint::default();
        hint.path.push_front("items");
        hints.push(hint);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DefinitionPointer {
    table: &'static str,
    name: String,
}

/// Prune unused root definition entries to avoid sending tokens for definitions
/// the tool schema never references.
fn prune_unreachable_definitions(value: &mut JsonValue, target: SchemaTarget) {
    let reachable = collect_reachable_definitions(value, target);
    let JsonValue::Object(map) = value else {
        return;
    };

    for table in DEFINITION_TABLE_KEYS {
        prune_schema_table(map, table, &reachable);
    }
}

fn prune_schema_table(
    map: &mut serde_json::Map<String, JsonValue>,
    table: &'static str,
    reachable: &BTreeSet<DefinitionPointer>,
) {
    let Some(JsonValue::Object(definitions)) = map.get_mut(table) else {
        return;
    };

    definitions.retain(|name, _| {
        reachable.contains(&DefinitionPointer {
            table,
            name: name.clone(),
        })
    });

    if definitions.is_empty() {
        map.remove(table);
    }
}

fn collect_reachable_definitions(
    value: &JsonValue,
    target: SchemaTarget,
) -> BTreeSet<DefinitionPointer> {
    let mut reachable = BTreeSet::new();
    let mut pending = Vec::new();

    collect_schema_refs(value, target, &mut pending);

    while let Some(pointer) = pending.pop() {
        if !reachable.insert(pointer.clone()) {
            continue;
        }

        if let Some(definition) = definition_for_pointer(value, &pointer) {
            // Merge-safety anchor: Responses scans all values of a reached definition.
            // Code Mode must not treat instance data as schema references.
            match target {
                SchemaTarget::Responses => collect_refs(definition, &mut pending),
                SchemaTarget::CodeMode => collect_schema_refs(definition, target, &mut pending),
            }
        }
    }

    reachable
}

fn collect_schema_refs(value: &JsonValue, target: SchemaTarget, refs: &mut Vec<DefinitionPointer>) {
    match value {
        JsonValue::Array(values) => {
            for value in values {
                collect_schema_refs(value, target, refs);
            }
        }
        JsonValue::Object(map) => {
            collect_ref_from_map(map, refs);
            for_each_schema_child(map, target, &mut |value| {
                collect_schema_refs(value, target, refs);
            });
        }
        _ => {}
    }
}

fn collect_refs(value: &JsonValue, refs: &mut Vec<DefinitionPointer>) {
    match value {
        JsonValue::Array(values) => {
            for value in values {
                collect_refs(value, refs);
            }
        }
        JsonValue::Object(map) => {
            collect_ref_from_map(map, refs);
            for value in map.values() {
                collect_refs(value, refs);
            }
        }
        _ => {}
    }
}

fn collect_ref_from_map(
    map: &serde_json::Map<String, JsonValue>,
    refs: &mut Vec<DefinitionPointer>,
) {
    if let Some(JsonValue::String(schema_ref)) = map.get("$ref")
        && let Some(pointer) = parse_local_definition_ref(schema_ref)
    {
        refs.push(pointer);
    }
}

fn definition_for_pointer<'a>(
    value: &'a JsonValue,
    pointer: &DefinitionPointer,
) -> Option<&'a JsonValue> {
    let JsonValue::Object(map) = value else {
        return None;
    };

    map.get(pointer.table)
        .and_then(JsonValue::as_object)
        .and_then(|definitions| definitions.get(&pointer.name))
}

fn parse_local_definition_ref(schema_ref: &str) -> Option<DefinitionPointer> {
    let fragment = schema_ref.strip_prefix('#')?;
    let pointer = urlencoding::decode(fragment).ok()?;
    let pointer = jsonptr::Pointer::parse(pointer.as_ref()).ok()?;

    let (table_token, pointer) = pointer.split_front()?;
    let table = table_token.decoded();
    let table = DEFINITION_TABLE_KEYS
        .into_iter()
        .find(|candidate| table.as_ref() == *candidate)?;

    // Responses API non-strict mode accepts nested local refs such as
    // `#/$defs/User/properties/name`, so keep the parent definition reachable.
    let (name, _) = pointer.split_front()?;
    Some(DefinitionPointer {
        table,
        name: name.decoded().into_owned(),
    })
}

fn normalized_schema_types(
    map: &serde_json::Map<String, JsonValue>,
) -> Vec<JsonSchemaPrimitiveType> {
    let Some(schema_type) = map.get("type") else {
        return Vec::new();
    };

    match schema_type {
        JsonValue::String(schema_type) => schema_type_from_str(schema_type).into_iter().collect(),
        JsonValue::Array(schema_types) => schema_types
            .iter()
            .filter_map(JsonValue::as_str)
            .filter_map(schema_type_from_str)
            .collect(),
        _ => Vec::new(),
    }
}

fn write_schema_types(
    map: &mut serde_json::Map<String, JsonValue>,
    schema_types: &[JsonSchemaPrimitiveType],
) {
    match schema_types {
        [] => {
            map.remove("type");
        }
        [schema_type] => {
            map.insert(
                "type".to_string(),
                JsonValue::String(schema_type_name(*schema_type).to_string()),
            );
        }
        _ => {
            map.insert(
                "type".to_string(),
                JsonValue::Array(
                    schema_types
                        .iter()
                        .map(|schema_type| {
                            JsonValue::String(schema_type_name(*schema_type).to_string())
                        })
                        .collect(),
                ),
            );
        }
    }
}

fn schema_type_from_str(schema_type: &str) -> Option<JsonSchemaPrimitiveType> {
    match schema_type {
        "string" => Some(JsonSchemaPrimitiveType::String),
        "number" => Some(JsonSchemaPrimitiveType::Number),
        "boolean" => Some(JsonSchemaPrimitiveType::Boolean),
        "integer" => Some(JsonSchemaPrimitiveType::Integer),
        "object" => Some(JsonSchemaPrimitiveType::Object),
        "array" => Some(JsonSchemaPrimitiveType::Array),
        "null" => Some(JsonSchemaPrimitiveType::Null),
        _ => None,
    }
}

fn schema_type_name(schema_type: JsonSchemaPrimitiveType) -> &'static str {
    match schema_type {
        JsonSchemaPrimitiveType::String => "string",
        JsonSchemaPrimitiveType::Number => "number",
        JsonSchemaPrimitiveType::Boolean => "boolean",
        JsonSchemaPrimitiveType::Integer => "integer",
        JsonSchemaPrimitiveType::Object => "object",
        JsonSchemaPrimitiveType::Array => "array",
        JsonSchemaPrimitiveType::Null => "null",
    }
}

fn singleton_null_schema_error() -> serde_json::Error {
    serde_json::Error::io(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "tool input schema must not be a singleton null type",
    ))
}

#[cfg(test)]
#[path = "json_schema_tests.rs"]
mod tests;
