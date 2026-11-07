use super::canonicalize;
use super::config_schema_json;
use super::write_config_schema;

use pretty_assertions::assert_eq;
use similar::TextDiff;
use tempfile::TempDir;

fn trim_single_trailing_newline(contents: &str) -> &str {
    contents.strip_suffix('\n').unwrap_or(contents)
}

#[test]
fn config_schema_matches_fixture() {
    let fixture_path = codex_utils_cargo_bin::find_resource!("config.schema.json")
        .expect("resolve config schema fixture path");
    let fixture = std::fs::read_to_string(fixture_path).expect("read config schema fixture");
    let fixture_value: serde_json::Value =
        serde_json::from_str(&fixture).expect("parse config schema fixture");
    let schema_json = config_schema_json().expect("serialize config schema");
    let schema_value: serde_json::Value =
        serde_json::from_slice(&schema_json).expect("decode schema json");
    let fixture_value = canonicalize(&fixture_value);
    let schema_value = canonicalize(&schema_value);
    if fixture_value != schema_value {
        let expected =
            serde_json::to_string_pretty(&fixture_value).expect("serialize fixture json");
        let actual = serde_json::to_string_pretty(&schema_value).expect("serialize schema json");
        let diff = TextDiff::from_lines(&expected, &actual)
            .unified_diff()
            .header("fixture", "generated")
            .to_string();
        panic!(
            "Current schema for `config.toml` doesn't match the fixture. \
Run `just write-config-schema` to overwrite with your changes.\n\n{diff}"
        );
    }

    // Make sure the version in the repo matches exactly: https://github.com/openai/codex/pull/10977.
    let tmp = TempDir::new().expect("create temp dir");
    let tmp_path = tmp.path().join("config.schema.json");
    write_config_schema(&tmp_path).expect("write config schema to temp path");
    let tmp_contents =
        std::fs::read_to_string(&tmp_path).expect("read back config schema from temp path");
    #[cfg(windows)]
    let fixture = fixture.replace("\r\n", "\n");
    #[cfg(windows)]
    let tmp_contents = tmp_contents.replace("\r\n", "\n");

    assert_eq!(
        trim_single_trailing_newline(&fixture),
        trim_single_trailing_newline(&tmp_contents),
        "fixture should match exactly with generated schema"
    );
}

#[test]
fn project_schema_constrains_global_trust_and_path_entries() {
    let schema_json = config_schema_json().expect("serialize config schema");
    let schema: serde_json::Value =
        serde_json::from_slice(&schema_json).expect("decode schema json");
    let projects_ref = schema
        .pointer("/properties/projects/$ref")
        .and_then(serde_json::Value::as_str)
        .expect("projects should reference its schema");
    let projects = schema
        .pointer(
            projects_ref
                .strip_prefix('#')
                .expect("local projects reference"),
        )
        .expect("projects schema should exist");
    assert_eq!(projects["type"], "object");
    assert!(
        !schema
            .get("required")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|required| required.contains(&serde_json::json!("projects")))
    );
    assert!(
        !projects
            .get("required")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|required| required.contains(&serde_json::json!("trust_level")))
    );

    let trust_ref = projects
        .pointer("/properties/trust_level/allOf/0/$ref")
        .and_then(serde_json::Value::as_str)
        .expect("global trust should reference its value schema");
    let trust = schema
        .pointer(trust_ref.strip_prefix('#').expect("local trust reference"))
        .expect("trust schema should exist");
    assert_eq!(trust["enum"], serde_json::json!(["trusted", "untrusted"]));

    let project_ref = projects
        .pointer("/additionalProperties/$ref")
        .and_then(serde_json::Value::as_str)
        .expect("project paths should reference ProjectConfig");
    assert_eq!(project_ref, "#/definitions/ProjectConfig");
    let project = schema
        .pointer(
            project_ref
                .strip_prefix('#')
                .expect("local project reference"),
        )
        .expect("ProjectConfig schema should exist");
    assert_eq!(project["type"], "object");
    assert_eq!(project["additionalProperties"], false);
    assert!(
        project
            .get("required")
            .and_then(serde_json::Value::as_array)
            .is_none_or(Vec::is_empty)
    );
    let properties = project["properties"]
        .as_object()
        .expect("project properties should be an object");
    assert_eq!(properties.len(), 4);
    assert_eq!(properties["trust_level"]["$ref"], trust_ref);
    assert_eq!(
        properties["sandbox_mode"]["$ref"],
        "#/definitions/SandboxMode"
    );
    assert_eq!(
        schema["definitions"]["SandboxMode"]["enum"],
        serde_json::json!(["read-only", "workspace-write", "danger-full-access"]),
    );
    assert_eq!(properties["network_access"]["type"], "boolean");
    assert_eq!(
        properties["inherit_global_writable_roots"]["type"],
        "boolean"
    );
}

#[test]
fn config_schema_hides_unsupported_inline_mcp_bearer_token() {
    let schema_json = config_schema_json().expect("serialize config schema");
    let schema_value: serde_json::Value =
        serde_json::from_slice(&schema_json).expect("decode schema json");
    let properties = schema_value
        .pointer("/definitions/RawMcpServerConfig/properties")
        .expect("RawMcpServerConfig properties should exist")
        .as_object()
        .expect("RawMcpServerConfig properties should be an object");

    assert_eq!(
        (
            properties.contains_key("bearer_token"),
            properties.contains_key("bearer_token_env_var"),
        ),
        (false, true),
    );
}

#[test]
fn shell_environment_policy_schema_rejects_mixed_filter_representations() {
    let schema_json = config_schema_json().expect("serialize config schema");
    let schema_value: serde_json::Value =
        serde_json::from_slice(&schema_json).expect("decode schema json");
    let constraints = schema_value
        .pointer("/definitions/ShellEnvironmentPolicyToml/allOf")
        .and_then(serde_json::Value::as_array)
        .expect("shell environment policy constraints should be an array");
    let required_pairs = constraints
        .iter()
        .map(|constraint| {
            constraint
                .pointer("/not/required")
                .expect("constraint should prohibit a required-field pair")
                .clone()
        })
        .collect::<Vec<_>>();

    assert_eq!(
        required_pairs,
        vec![
            serde_json::json!(["exclude", "filters"]),
            serde_json::json!(["filters", "include_only"]),
        ]
    );
}
