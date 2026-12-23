use std::sync::Arc;
use std::sync::Mutex;

use base64::Engine as _;
use codex_protocol::mcp::CallToolResult as ProtocolCallToolResult;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageDetail;
use codex_protocol::models::ImageReference;
use pretty_assertions::assert_eq;
use rmcp::handler::server::ServerHandler;
use rmcp::model::CallToolRequestParams;
use rmcp::model::CallToolResult;
use rmcp::model::ToolAnnotations;
use serde_json::Value;
use serde_json::json;

use crate::ComputerUseServer;
use crate::computer_use_tools;
use crate::dispatch_tool_call;
use crate::protocol::CLICK_TOOL_NAME;
use crate::protocol::ClickArgs;
use crate::protocol::ComputerUseError;
use crate::protocol::ComputerUseOutput;
use crate::protocol::ComputerUseRequest;
use crate::protocol::DesktopEnvironment;
use crate::protocol::GET_ENVIRONMENT_TOOL_NAME;
use crate::protocol::GET_SCREENSHOT_TOOL_NAME;
use crate::protocol::GetScreenshotArgs;
use crate::protocol::InputOperation;
use crate::protocol::MOVE_TOOL_NAME;
use crate::protocol::PRESS_KEY_TOOL_NAME;
use crate::protocol::SAVE_SCREENSHOT_TOOL_NAME;
use crate::protocol::SCREENSHOT_MIME_TYPE;
use crate::protocol::SCROLL_TOOL_NAME;
use crate::protocol::SET_HUMAN_CONTROL_TOOL_NAME;
use crate::protocol::START_TOOL_NAME;
use crate::protocol::STOP_TOOL_NAME;
use crate::protocol::SaveScreenshotArgs;
use crate::protocol::SetHumanControlArgs;
use crate::protocol::TYPE_TEXT_TOOL_NAME;
use crate::protocol::ViewerStatus;
use crate::sky::validated_screenshot_payload_from_jpeg;
use image::DynamicImage;
use image::ImageBuffer;
use image::Rgb;
use image::codecs::jpeg::JpegEncoder;

#[derive(Clone)]
struct FakeRuntime {
    response: Result<ComputerUseOutput, ComputerUseError>,
    requests: Arc<Mutex<Vec<ComputerUseRequest>>>,
}

impl FakeRuntime {
    fn success(response: ComputerUseOutput) -> Self {
        Self {
            response: Ok(response),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<ComputerUseRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl crate::ComputerUseRuntime for FakeRuntime {
    async fn current_viewer(
        &self,
    ) -> Result<Option<codex_protocol::computer_use::DesktopViewer>, ComputerUseError> {
        Ok(None)
    }

    async fn execute(
        &self,
        request: ComputerUseRequest,
    ) -> Result<ComputerUseOutput, ComputerUseError> {
        self.requests.lock().expect("requests lock").push(request);
        self.response.clone()
    }
}

#[test]
fn tool_inventory_matches_contract() {
    let tools = computer_use_tools();
    let names = tools
        .iter()
        .map(|tool| tool.name.as_ref().to_string())
        .collect::<Vec<_>>();
    let descriptions = tools
        .iter()
        .map(|tool| {
            tool.description
                .as_ref()
                .expect("tool description")
                .to_string()
        })
        .collect::<Vec<_>>();

    assert_eq!(
        names,
        vec![
            START_TOOL_NAME.to_string(),
            GET_ENVIRONMENT_TOOL_NAME.to_string(),
            "set_human_control".to_string(),
            GET_SCREENSHOT_TOOL_NAME.to_string(),
            SAVE_SCREENSHOT_TOOL_NAME.to_string(),
            CLICK_TOOL_NAME.to_string(),
            "drag".to_string(),
            MOVE_TOOL_NAME.to_string(),
            PRESS_KEY_TOOL_NAME.to_string(),
            SCROLL_TOOL_NAME.to_string(),
            TYPE_TEXT_TOOL_NAME.to_string(),
            STOP_TOOL_NAME.to_string(),
        ]
    );
    assert_eq!(
        descriptions,
        vec![
            "Start or reuse the owned desktop. Immediately relay viewer.url and environment.display to the user through the caller.".to_string(),
            "Return DISPLAY, XAUTHORITY, the viewer link, connection status and who controls the desktop.".to_string(),
            "Set enabled=true to grant exclusive control to the connected viewer, or false to revoke it. Returns the updated session state.".to_string(),
            "Capture the current desktop as an original-detail JPEG. Use this to observe state before coordinate-based input and again after each mutating action.".to_string(),
            "Capture the current desktop as an original-detail JPEG and save it to the configured screenshot directory. Returns the image and its saved path.".to_string(),
            "Click one desktop coordinate in the Computer Use display, then refresh your observation before the next action.".to_string(),
            "Drag from one desktop coordinate to another in the Computer Use display, then refresh your observation before the next action.".to_string(),
            "Move the pointer to one desktop coordinate in the Computer Use display. Treat hover or focus changes as state changes and refresh before the next action.".to_string(),
            "Press one X11 keysym-style key or chord in the Computer Use display, then refresh your observation before the next action.".to_string(),
            "Scroll inside the Computer Use display by direction and optional coordinate, then refresh your observation before the next action.".to_string(),
            "Type literal text into the current focus in the Computer Use display. Verify focus first, then refresh your observation after typing.".to_string(),
            "Stop and clean up the owned Computer Use desktop session when you are done.".to_string(),
        ]
    );

    let expected_annotations = vec![
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(true)
            .open_world(false),
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(true)
            .open_world(true),
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(false),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true),
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(true)
            .open_world(false),
    ];

    let annotations = tools
        .iter()
        .map(|tool| tool.annotations.clone().expect("tool annotations"))
        .collect::<Vec<_>>();
    assert_eq!(annotations, expected_annotations);
}

#[test]
fn server_info_instructions_match_operating_sequence() {
    let runtime = FakeRuntime::success(ComputerUseOutput::Stopped {
        session_id: "session-seq".to_string(),
    });
    let server = ComputerUseServer::new(runtime);
    let info = server.get_info();

    assert_eq!(
        info.instructions.as_deref(),
        Some(
            "Control the owned WSL/Linux desktop. Call start first and immediately relay viewer.url and environment.display to the user through the caller. Use get_environment before launching GUI apps with the returned DISPLAY and XAUTHORITY. Use get_environment to check viewer.connected before granting control on request or when needed. Never ask for secrets in chat. During human control do not observe or act on the desktop. Revoke with set_human_control or check get_environment until viewer.human_control is false, then take a fresh screenshot. Take one action at a time. Use get_screenshot before coordinate input and after each action. Call stop when done."
        )
    );
}

#[test]
fn input_schemas_expose_local_contract_descriptions() {
    let tools = computer_use_tools();
    let control = tools
        .iter()
        .find(|tool| tool.name.as_ref() == SET_HUMAN_CONTROL_TOOL_NAME)
        .expect("set_human_control tool");
    assert_eq!(control.input_schema["required"], json!(["enabled"]));
    assert_eq!(
        control.input_schema["properties"]["enabled"]["type"],
        "boolean"
    );
    assert_eq!(control.input_schema["additionalProperties"], false);
    let click_tool = tools
        .iter()
        .find(|tool| tool.name.as_ref() == CLICK_TOOL_NAME)
        .expect("click tool");
    let scroll_tool = tools
        .iter()
        .find(|tool| tool.name.as_ref() == SCROLL_TOOL_NAME)
        .expect("scroll tool");
    let type_text_tool = tools
        .iter()
        .find(|tool| tool.name.as_ref() == TYPE_TEXT_TOOL_NAME)
        .expect("type_text tool");

    assert_eq!(
        schema_property_description(click_tool.input_schema.as_ref(), "x"),
        Some("Required desktop X coordinate within the 1440 by 900 Computer Use display.")
    );
    assert_eq!(
        schema_property_description(click_tool.input_schema.as_ref(), "y"),
        Some("Required desktop Y coordinate within the 1440 by 900 Computer Use display.")
    );
    assert_eq!(
        schema_property_description(scroll_tool.input_schema.as_ref(), "pixels"),
        Some("Optional positive scroll distance in pixels.")
    );
    assert_eq!(
        schema_property_description(scroll_tool.input_schema.as_ref(), "x"),
        Some(
            "Optional desktop X coordinate. Supply both x and y together when targeting a specific origin point."
        )
    );
    assert_eq!(
        schema_property_description(type_text_tool.input_schema.as_ref(), "text"),
        Some("Required literal text to type into the current focus.")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dispatch_routes_click_to_runtime_and_returns_structured_operation() {
    let runtime = FakeRuntime::success(ComputerUseOutput::Operation {
        session_id: "session-123".to_string(),
        operation: InputOperation::Click,
    });

    let result = dispatch_tool_call(
        &runtime,
        CallToolRequestParams::new(CLICK_TOOL_NAME).with_arguments(arguments(json!({
            "x": 10,
            "y": 20,
            "click_count": 2,
            "mouse_button": "right",
            "key": "Shift+Tab",
        }))),
    )
    .await
    .expect("dispatch click");

    assert_eq!(
        runtime.requests(),
        vec![ComputerUseRequest::Click(ClickArgs {
            x: 10,
            y: 20,
            click_count: Some(2),
            mouse_button: Some(crate::protocol::MouseButton::Right),
            key: Some("Shift+Tab".to_string()),
        })]
    );
    assert_structured_success(
        &result,
        json!({
            "ok": true,
            "state": "running",
            "session_id": "session-123",
            "operation": CLICK_TOOL_NAME,
        }),
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dispatch_returns_visible_session_state_on_start_and_stop() {
    let cases = [
        (
            START_TOOL_NAME,
            ComputerUseOutput::Running {
                session_id: "session-123".to_string(),
                environment: DesktopEnvironment::new(":99", "/tmp/.Xauthority"),
                viewer: ViewerStatus {
                    url: "http://127.0.0.1:1234/example/".to_string(),
                    connected: false,
                    human_control: false,
                },
            },
            json!({
                "ok": true,
                "state": "running",
                "session_id": "session-123",
                "environment": {
                    "display": ":99",
                    "xauthority": "/tmp/.Xauthority",
                    "width": 1440,
                    "height": 900,
                    "depth": 24,
                    "dpi": 96,
                    "scale": 1,
                },
                "viewer": {
                    "url": "http://127.0.0.1:1234/example/",
                    "connected": false,
                    "human_control": false,
                },
            }),
        ),
        (
            STOP_TOOL_NAME,
            ComputerUseOutput::Stopped {
                session_id: "session-123".to_string(),
            },
            json!({
                "ok": true,
                "state": "stopped",
                "session_id": "session-123",
            }),
        ),
    ];

    for (tool_name, output, expected) in cases {
        let runtime = FakeRuntime::success(output);
        let result = dispatch_tool_call(&runtime, CallToolRequestParams::new(tool_name))
            .await
            .expect("dispatch session state");
        assert_structured_success(&result, expected);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn dispatch_returns_original_detail_image_for_screenshot() {
    let screenshot_payload = validated_screenshot_payload_from_jpeg(&valid_jpeg(
        crate::SCREENSHOT_VIEWPORT_WIDTH,
        crate::SCREENSHOT_VIEWPORT_HEIGHT,
    ))
    .expect("valid screenshot payload");
    let runtime = FakeRuntime::success(ComputerUseOutput::Screenshot {
        session_id: "session-456".to_string(),
        screenshot: screenshot_payload.clone(),
    });

    let result = dispatch_tool_call(
        &runtime,
        CallToolRequestParams::new(GET_SCREENSHOT_TOOL_NAME).with_arguments(arguments(json!({}))),
    )
    .await
    .expect("dispatch screenshot");

    assert_eq!(
        runtime.requests(),
        vec![ComputerUseRequest::GetScreenshot(GetScreenshotArgs {})]
    );
    assert_eq!(result.structured_content, None);
    assert_eq!(result.is_error, Some(false));
    assert_eq!(result.content.len(), 1);
    let image = result.content[0].as_image().expect("image content");
    assert_eq!(image.mime_type, SCREENSHOT_MIME_TYPE);
    assert_eq!(
        image
            .meta
            .as_ref()
            .and_then(|meta| meta.0.get(crate::IMAGE_DETAIL_META_KEY)),
        Some(&json!(crate::IMAGE_DETAIL_ORIGINAL))
    );

    let model_result = ProtocolCallToolResult {
        content: result
            .content
            .into_iter()
            .map(|content| serde_json::to_value(content).expect("serialize MCP content"))
            .collect(),
        structured_content: result.structured_content,
        is_error: result.is_error,
        meta: result.meta.and_then(|meta| serde_json::to_value(meta).ok()),
    };
    let payload = model_result.into_function_call_output_payload();
    assert_eq!(
        payload.content_items(),
        Some(
            [FunctionCallOutputContentItem::InputImage {
                image: ImageReference::Inline {
                    image_url: format!(
                        "data:{SCREENSHOT_MIME_TYPE};base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(&screenshot_payload.bytes),
                    ),
                },
                detail: Some(ImageDetail::Original),
            }]
            .as_slice()
        )
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dispatch_save_screenshot_projects_image_and_absolute_path() {
    let screenshot = validated_screenshot_payload_from_jpeg(&valid_jpeg(
        crate::SCREENSHOT_VIEWPORT_WIDTH,
        crate::SCREENSHOT_VIEWPORT_HEIGHT,
    ))
    .expect("valid screenshot payload");
    let path = std::path::PathBuf::from("/home/test/screenshots/one.jpg");
    let runtime = FakeRuntime::success(ComputerUseOutput::SavedScreenshot {
        session_id: "session-saved".to_string(),
        screenshot: screenshot.clone(),
        path: path.clone(),
    });
    let result = dispatch_tool_call(
        &runtime,
        CallToolRequestParams::new(SAVE_SCREENSHOT_TOOL_NAME).with_arguments(arguments(json!({}))),
    )
    .await
    .expect("dispatch save_screenshot");
    assert_eq!(
        runtime.requests(),
        vec![ComputerUseRequest::SaveScreenshot(SaveScreenshotArgs {})]
    );
    assert_eq!(result.is_error, Some(false));
    assert_eq!(result.structured_content, None);
    assert_eq!(result.content.len(), 2);
    let image = result.content[0].as_image().expect("image content");
    assert_eq!(image.mime_type, SCREENSHOT_MIME_TYPE);
    assert_eq!(
        image
            .meta
            .as_ref()
            .and_then(|meta| meta.0.get(crate::IMAGE_DETAIL_META_KEY)),
        Some(&json!(crate::IMAGE_DETAIL_ORIGINAL))
    );
    let text = format!("Saved screenshot: {}", path.display());
    assert_eq!(result.content[1].as_text().expect("path text").text, text);

    let model_result = ProtocolCallToolResult {
        content: result
            .content
            .into_iter()
            .map(|content| serde_json::to_value(content).expect("serialize MCP content"))
            .collect(),
        structured_content: result.structured_content,
        is_error: result.is_error,
        meta: result.meta.and_then(|meta| serde_json::to_value(meta).ok()),
    };
    let payload = model_result.into_function_call_output_payload();
    assert_eq!(
        payload.content_items(),
        Some(
            [
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline {
                        image_url: format!(
                            "data:{SCREENSHOT_MIME_TYPE};base64,{}",
                            base64::engine::general_purpose::STANDARD.encode(&screenshot.bytes)
                        )
                    },
                    detail: Some(ImageDetail::Original),
                },
                FunctionCallOutputContentItem::InputText { text },
            ]
            .as_slice()
        )
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dispatch_save_screenshot_rejects_arguments_and_preserves_error_format() {
    let runtime = FakeRuntime {
        response: Err(ComputerUseError::new(
            crate::ComputerUseErrorCode::ScreenshotSaveFailed,
            "failed to save",
            true,
        )),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let invalid = dispatch_tool_call(
        &runtime,
        CallToolRequestParams::new(SAVE_SCREENSHOT_TOOL_NAME)
            .with_arguments(arguments(json!({ "path": "ignored" }))),
    )
    .await
    .expect("invalid arguments");
    assert_eq!(invalid.is_error, Some(true));
    assert!(runtime.requests().is_empty());
    let result = dispatch_tool_call(
        &runtime,
        CallToolRequestParams::new(SAVE_SCREENSHOT_TOOL_NAME),
    )
    .await
    .expect("save failure");
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        result.content[0].as_text().expect("error text").text,
        "failed to save"
    );
    assert_eq!(
        result.structured_content,
        Some(
            json!({ "ok": false, "error": { "code": "screenshot_save_failed", "message": "failed to save", "retryable": true } })
        )
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dispatch_requires_a_boolean_for_human_control() {
    let runtime = FakeRuntime::success(ComputerUseOutput::Running {
        session_id: "session-789".to_string(),
        environment: DesktopEnvironment::new(":99", "/tmp/.Xauthority"),
        viewer: ViewerStatus {
            url: "http://127.0.0.1:1234/example/".to_string(),
            connected: true,
            human_control: true,
        },
    });
    for args in [
        json!({}),
        json!({"enabled": "true"}),
        json!({"enabled": true, "extra": 1}),
    ] {
        let result = dispatch_tool_call(
            &runtime,
            CallToolRequestParams::new(SET_HUMAN_CONTROL_TOOL_NAME).with_arguments(arguments(args)),
        )
        .await
        .expect("dispatch invalid control arguments");
        assert_eq!(result.is_error, Some(true));
    }
    let result = dispatch_tool_call(
        &runtime,
        CallToolRequestParams::new(SET_HUMAN_CONTROL_TOOL_NAME)
            .with_arguments(arguments(json!({"enabled": true}))),
    )
    .await
    .expect("dispatch grant");
    assert_eq!(
        runtime.requests(),
        vec![ComputerUseRequest::SetHumanControl(SetHumanControlArgs {
            enabled: true
        })]
    );
    assert_eq!(
        result.structured_content.expect("running state")["viewer"]["human_control"],
        true
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dispatch_maps_parse_failures_to_invalid_argument_without_runtime_call() {
    let runtime = FakeRuntime::success(ComputerUseOutput::Stopped {
        session_id: "session-789".to_string(),
    });

    let result = dispatch_tool_call(
        &runtime,
        CallToolRequestParams::new(PRESS_KEY_TOOL_NAME).with_arguments(arguments(json!({}))),
    )
    .await
    .expect("dispatch parse failure");

    assert!(runtime.requests().is_empty());
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        result.structured_content,
        Some(json!({
            "ok": false,
            "error": {
                "code": "invalid_argument",
                "message": format!("invalid arguments for {PRESS_KEY_TOOL_NAME}: missing field `key`"),
                "retryable": false,
            }
        }))
    );
}

fn assert_structured_success(result: &CallToolResult, expected: Value) {
    assert_eq!(result.is_error, Some(false));
    assert_eq!(result.structured_content.as_ref(), Some(&expected));
    assert_eq!(result.content.len(), 1);
    assert_eq!(
        result.content[0].as_text().expect("text content").text,
        expected.to_string()
    );
}

fn arguments(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    value.as_object().expect("object arguments").clone()
}

fn schema_property_description<'a>(
    schema: &'a serde_json::Map<String, Value>,
    property: &str,
) -> Option<&'a str> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .and_then(|properties| properties.get(property))
        .and_then(Value::as_object)
        .and_then(|value| value.get("description"))
        .and_then(Value::as_str)
}

fn valid_jpeg(width: u32, height: u32) -> Vec<u8> {
    let image = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(width, height, Rgb([17, 34, 51])));
    let mut encoded = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut encoded, /*quality*/ 90);
    encoder.encode_image(&image).expect("encode jpeg");
    encoded
}
