use super::*;
use rmcp::model::RequestMetaObject;
use serde_json::json;

fn form(meta: Value, properties: Value) -> Elicitation {
    Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
        meta: Some(RequestMetaObject::from(meta.as_object().unwrap().clone())),
        message: "Allow action?".to_string(),
        requested_schema: serde_json::from_value(json!({
            "type": "object", "properties": properties
        }))
        .unwrap(),
    })
}

#[test]
fn approval_declaration_is_independent_of_the_form_shape() {
    assert!(!is_mcp_approval_request(&form(json!({}), json!({}))));
    for meta in [
        json!({"codex_request_type": "approval_request", "codex_approval_kind": "mcp_tool_call", "tool_name": "write_record", "tool_params": {"value": 42}}),
        json!({"codex_request_type": "approval_request", "codex_approval_kind": "wrong"}),
        json!({"codex_request_type": "approval_request", "tool_params": []}),
    ] {
        assert!(is_mcp_approval_request(&form(meta.clone(), json!({}))));
        assert!(is_mcp_approval_request(&form(
            meta,
            json!({"answer": {"type": "string"}})
        )));
    }
    let meta = json!({"codex_request_type": "approval_request"});
    let url = Elicitation::Mcp(rmcp::model::ElicitRequestParams::UrlElicitationParams {
        meta: Some(RequestMetaObject::from(meta.as_object().unwrap().clone())),
        message: "Open URL".to_string(),
        url: "https://example.com".to_string(),
        elicitation_id: "approval".to_string(),
    });
    assert!(is_mcp_approval_request(&url));
    let openai = Elicitation::OpenAiElicitationForm {
        meta: Some(meta),
        message: "Input".to_string(),
        requested_schema: json!({"type": "object", "properties": {}}),
    };
    assert!(!is_mcp_approval_request(&openai));
}
