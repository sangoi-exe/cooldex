use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use codex_protocol::computer_use::DesktopViewer;
use codex_protocol::computer_use::VIEWER_URI;
use rmcp::ErrorData;
use rmcp::handler::server::ServerHandler;
use rmcp::model::CacheScope;
use rmcp::model::CallToolRequestParams;
use rmcp::model::CallToolResult;
use rmcp::model::ContentBlock;
use rmcp::model::JsonObject;
use rmcp::model::ListToolsResult;
use rmcp::model::PaginatedRequestParams;
use rmcp::model::ReadResourceRequestParams;
use rmcp::model::ReadResourceResponse;
use rmcp::model::ReadResourceResult;
use rmcp::model::ResourceContents;
use rmcp::model::ServerCapabilities;
use rmcp::model::ServerConfig;
use rmcp::model::Tool;
use rmcp::model::ToolAnnotations;
use rmcp::service::RequestContext;
use rmcp::service::RoleServer;
use serde::de::DeserializeOwned;
use serde_json::Value;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(test)]
use tokio::sync::Notify;

use crate::protocol::CLICK_TOOL_NAME;
use crate::protocol::ClickArgs;
use crate::protocol::ComputerUseError;
use crate::protocol::ComputerUseOutput;
use crate::protocol::ComputerUseRequest;
use crate::protocol::DRAG_TOOL_NAME;
use crate::protocol::DragArgs;
use crate::protocol::GET_ENVIRONMENT_TOOL_NAME;
use crate::protocol::GET_SCREENSHOT_TOOL_NAME;
use crate::protocol::GetEnvironmentArgs;
use crate::protocol::GetScreenshotArgs;
use crate::protocol::MOVE_TOOL_NAME;
use crate::protocol::MoveArgs;
use crate::protocol::PRESS_KEY_TOOL_NAME;
use crate::protocol::PressKeyArgs;
use crate::protocol::SAVE_SCREENSHOT_TOOL_NAME;
use crate::protocol::SCROLL_TOOL_NAME;
use crate::protocol::SET_HUMAN_CONTROL_TOOL_NAME;
use crate::protocol::START_TOOL_NAME;
use crate::protocol::STOP_TOOL_NAME;
use crate::protocol::SaveScreenshotArgs;
use crate::protocol::ScrollArgs;
use crate::protocol::SetHumanControlArgs;
use crate::protocol::StartArgs;
use crate::protocol::StopArgs;
use crate::protocol::TYPE_TEXT_TOOL_NAME;
use crate::protocol::TypeTextArgs;
use crate::sky::screenshot_content_block;

const COMPUTER_USE_SERVER_INSTRUCTIONS: &str = "Control the owned WSL/Linux desktop. Call start first and immediately relay viewer.url and environment.display to the user through the caller. Use get_environment before launching GUI apps with the returned DISPLAY and XAUTHORITY. Use get_environment to check viewer.connected before granting control on request or when needed. Never ask for secrets in chat. During human control do not observe or act on the desktop. Revoke with set_human_control or check get_environment until viewer.human_control is false, then take a fresh screenshot. Take one action at a time. Use get_screenshot before coordinate input and after each action. Call stop when done.";
const START_TOOL_DESCRIPTION: &str = "Start or reuse the owned desktop. Immediately relay viewer.url and environment.display to the user through the caller.";
const GET_ENVIRONMENT_TOOL_DESCRIPTION: &str =
    "Return DISPLAY, XAUTHORITY, the viewer link, connection status and who controls the desktop.";
const SET_HUMAN_CONTROL_TOOL_DESCRIPTION: &str = "Set enabled=true to grant exclusive control to the connected viewer, or false to revoke it. Returns the updated session state.";
const GET_SCREENSHOT_TOOL_DESCRIPTION: &str = "Capture the current desktop as an original-detail JPEG. Use this to observe state before \
coordinate-based input and again after each mutating action.";
const SAVE_SCREENSHOT_TOOL_DESCRIPTION: &str = "Capture the current desktop as an original-detail JPEG and save it to the configured screenshot directory. Returns the image and its saved path.";
const CLICK_TOOL_DESCRIPTION: &str = "Click one desktop coordinate in the Computer Use display, then refresh your observation \
before the next action.";
const DRAG_TOOL_DESCRIPTION: &str = "Drag from one desktop coordinate to another in the Computer Use display, then refresh your \
observation before the next action.";
const MOVE_TOOL_DESCRIPTION: &str = "Move the pointer to one desktop coordinate in the Computer Use display. Treat hover or \
focus changes as state changes and refresh before the next action.";
const PRESS_KEY_TOOL_DESCRIPTION: &str = "Press one X11 keysym-style key or chord in the Computer Use display, then refresh your \
observation before the next action.";
const SCROLL_TOOL_DESCRIPTION: &str = "Scroll inside the Computer Use display by direction and optional coordinate, then refresh \
your observation before the next action.";
const TYPE_TEXT_TOOL_DESCRIPTION: &str = "Type literal text into the current focus in the Computer Use display. Verify focus first, \
then refresh your observation after typing.";
const STOP_TOOL_DESCRIPTION: &str =
    "Stop and clean up the owned Computer Use desktop session when you are done.";

type CancellationFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Immutable view of RMCP's original per-request cancellation token.
///
/// This wrapper deliberately keeps protocol request parsing out of the runtime
/// while preserving the token's cancellation state and notification future.
#[derive(Clone)]
pub(crate) struct RequestCancellation {
    is_cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    cancelled: Arc<dyn Fn() -> CancellationFuture + Send + Sync>,
}

impl RequestCancellation {
    pub(crate) fn uncancellable() -> Self {
        Self {
            is_cancelled: Arc::new(|| false),
            cancelled: Arc::new(|| Box::pin(std::future::pending())),
        }
    }

    pub(crate) fn from_request_context(context: &RequestContext<RoleServer>) -> Self {
        let cancellation_token = context.ct.clone();
        let wait_token = cancellation_token.clone();
        Self {
            is_cancelled: Arc::new(move || cancellation_token.is_cancelled()),
            cancelled: Arc::new(move || Box::pin(wait_token.clone().cancelled_owned())),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        (self.is_cancelled)()
    }

    pub(crate) fn cancelled(&self) -> CancellationFuture {
        (self.cancelled)()
    }

    #[cfg(test)]
    pub(crate) fn test_pair() -> (Self, TestRequestCancellation) {
        let cancelled = Arc::new(AtomicBool::new(false));
        let notified = Arc::new(Notify::new());
        let is_cancelled = cancelled.clone();
        let wait_cancelled = cancelled.clone();
        let wait_notified = notified.clone();
        let cancellation = Self {
            is_cancelled: Arc::new(move || is_cancelled.load(Ordering::Acquire)),
            cancelled: Arc::new(move || {
                let cancelled = wait_cancelled.clone();
                let notified = wait_notified.clone();
                Box::pin(async move {
                    while !cancelled.load(Ordering::Acquire) {
                        notified.notified().await;
                    }
                })
            }),
        };
        (
            cancellation,
            TestRequestCancellation {
                cancelled,
                notified,
            },
        )
    }
}

#[cfg(test)]
pub(crate) struct TestRequestCancellation {
    cancelled: Arc<AtomicBool>,
    notified: Arc<Notify>,
}

#[cfg(test)]
impl TestRequestCancellation {
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notified.notify_waiters();
    }
}

/// Runtime owner for the Computer Use MCP surface.
///
/// Implementations receive already-parsed tool requests and return stable domain
/// outputs or stable domain failures. The cancellable entrypoint receives the
/// original RMCP request context only to preserve cancellation.
pub trait ComputerUseRuntime: Send + Sync + 'static {
    fn current_viewer(
        &self,
    ) -> impl Future<Output = Result<Option<DesktopViewer>, ComputerUseError>> + Send;

    fn execute(
        &self,
        request: ComputerUseRequest,
    ) -> impl Future<Output = Result<ComputerUseOutput, ComputerUseError>> + Send;

    fn execute_cancellable(
        &self,
        request: ComputerUseRequest,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ComputerUseOutput, ComputerUseError>> + Send {
        self.execute(request)
    }
}

#[derive(Clone)]
pub struct ComputerUseServer<Runtime> {
    runtime: Runtime,
    tools: Arc<Vec<Tool>>,
}

impl<Runtime> ComputerUseServer<Runtime> {
    pub fn new(runtime: Runtime) -> Self {
        Self {
            runtime,
            tools: Arc::new(computer_use_tools()),
        }
    }
}

impl<Runtime> ComputerUseServer<Runtime>
where
    Runtime: ComputerUseRuntime,
{
    pub async fn dispatch(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, ErrorData> {
        dispatch_tool_call(&self.runtime, request).await
    }
}

impl<Runtime> ServerHandler for ComputerUseServer<Runtime>
where
    Runtime: ComputerUseRuntime,
{
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_instructions(COMPUTER_USE_SERVER_INSTRUCTIONS)
    }

    // Keep the private status read out of the resource and template inventories.
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        if request.uri != VIEWER_URI {
            return Err(ErrorData::resource_not_found("resource not found", None));
        }
        let viewer = self
            .runtime
            .current_viewer()
            .await
            .map_err(|_| ErrorData::internal_error("viewer status unavailable", None))?;
        let text = serde_json::to_string(&viewer)
            .map_err(|_| ErrorData::internal_error("cannot encode viewer status", None))?;
        Ok(
            ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
                uri: request.uri,
                mime_type: Some("application/json".to_string()),
                text,
                meta: None,
            }])
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private)
            .into(),
        )
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        let tools = self.tools.clone();
        async move { Ok(ListToolsResult::with_all_items((*tools).clone())) }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        Ok(
            dispatch_tool_call_with_context(&self.runtime, request, context)
                .await?
                .into(),
        )
    }
}

pub fn computer_use_tools() -> Vec<Tool> {
    vec![
        tool_definition::<StartArgs>(
            START_TOOL_NAME,
            START_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(false),
        ),
        tool_definition::<GetEnvironmentArgs>(
            GET_ENVIRONMENT_TOOL_NAME,
            GET_ENVIRONMENT_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        tool_definition::<SetHumanControlArgs>(
            SET_HUMAN_CONTROL_TOOL_NAME,
            SET_HUMAN_CONTROL_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(true),
        ),
        tool_definition::<GetScreenshotArgs>(
            GET_SCREENSHOT_TOOL_NAME,
            GET_SCREENSHOT_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        tool_definition::<SaveScreenshotArgs>(
            SAVE_SCREENSHOT_TOOL_NAME,
            SAVE_SCREENSHOT_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(false),
        ),
        tool_definition::<ClickArgs>(
            CLICK_TOOL_NAME,
            CLICK_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        tool_definition::<DragArgs>(
            DRAG_TOOL_NAME,
            DRAG_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        tool_definition::<MoveArgs>(
            MOVE_TOOL_NAME,
            MOVE_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        tool_definition::<PressKeyArgs>(
            PRESS_KEY_TOOL_NAME,
            PRESS_KEY_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        tool_definition::<ScrollArgs>(
            SCROLL_TOOL_NAME,
            SCROLL_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        tool_definition::<TypeTextArgs>(
            TYPE_TEXT_TOOL_NAME,
            TYPE_TEXT_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        tool_definition::<StopArgs>(
            STOP_TOOL_NAME,
            STOP_TOOL_DESCRIPTION,
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(false),
        ),
    ]
}

pub async fn dispatch_tool_call<Runtime>(
    runtime: &Runtime,
    request: CallToolRequestParams,
) -> Result<CallToolResult, ErrorData>
where
    Runtime: ComputerUseRuntime,
{
    let parsed_request = match parse_call_tool_request(request) {
        Ok(parsed_request) => parsed_request,
        Err(ParseToolRequestError::UnknownTool(name)) => {
            return Err(ErrorData::invalid_params(
                format!("unknown tool: {name}"),
                None,
            ));
        }
        Err(ParseToolRequestError::InvalidArguments(error)) => {
            return Ok(error_call_tool_result(error));
        }
    };

    match runtime.execute(parsed_request).await {
        Ok(output) => success_call_tool_result(output),
        Err(error) => Ok(error_call_tool_result(error)),
    }
}

async fn dispatch_tool_call_with_context<Runtime>(
    runtime: &Runtime,
    request: CallToolRequestParams,
    context: RequestContext<RoleServer>,
) -> Result<CallToolResult, ErrorData>
where
    Runtime: ComputerUseRuntime,
{
    let parsed_request = match parse_call_tool_request(request) {
        Ok(parsed_request) => parsed_request,
        Err(ParseToolRequestError::UnknownTool(name)) => {
            return Err(ErrorData::invalid_params(
                format!("unknown tool: {name}"),
                None,
            ));
        }
        Err(ParseToolRequestError::InvalidArguments(error)) => {
            return Ok(error_call_tool_result(error));
        }
    };

    match runtime.execute_cancellable(parsed_request, context).await {
        Ok(output) => success_call_tool_result(output),
        Err(error) => Ok(error_call_tool_result(error)),
    }
}

enum ParseToolRequestError {
    UnknownTool(String),
    InvalidArguments(ComputerUseError),
}

fn parse_call_tool_request(
    request: CallToolRequestParams,
) -> Result<ComputerUseRequest, ParseToolRequestError> {
    let tool_name = request.name.to_string();
    let arguments = request.arguments.unwrap_or_default();

    match tool_name.as_str() {
        START_TOOL_NAME => {
            parse_tool_args::<StartArgs>(arguments, &tool_name).map(ComputerUseRequest::Start)
        }
        GET_ENVIRONMENT_TOOL_NAME => parse_tool_args::<GetEnvironmentArgs>(arguments, &tool_name)
            .map(ComputerUseRequest::GetEnvironment),
        SET_HUMAN_CONTROL_TOOL_NAME => {
            parse_tool_args::<SetHumanControlArgs>(arguments, &tool_name)
                .map(ComputerUseRequest::SetHumanControl)
        }
        GET_SCREENSHOT_TOOL_NAME => parse_tool_args::<GetScreenshotArgs>(arguments, &tool_name)
            .map(ComputerUseRequest::GetScreenshot),
        SAVE_SCREENSHOT_TOOL_NAME => parse_tool_args::<SaveScreenshotArgs>(arguments, &tool_name)
            .map(ComputerUseRequest::SaveScreenshot),
        CLICK_TOOL_NAME => {
            parse_tool_args::<ClickArgs>(arguments, &tool_name).map(ComputerUseRequest::Click)
        }
        DRAG_TOOL_NAME => {
            parse_tool_args::<DragArgs>(arguments, &tool_name).map(ComputerUseRequest::Drag)
        }
        MOVE_TOOL_NAME => {
            parse_tool_args::<MoveArgs>(arguments, &tool_name).map(ComputerUseRequest::Move)
        }
        PRESS_KEY_TOOL_NAME => {
            parse_tool_args::<PressKeyArgs>(arguments, &tool_name).map(ComputerUseRequest::PressKey)
        }
        SCROLL_TOOL_NAME => {
            parse_tool_args::<ScrollArgs>(arguments, &tool_name).map(ComputerUseRequest::Scroll)
        }
        TYPE_TEXT_TOOL_NAME => {
            parse_tool_args::<TypeTextArgs>(arguments, &tool_name).map(ComputerUseRequest::TypeText)
        }
        STOP_TOOL_NAME => {
            parse_tool_args::<StopArgs>(arguments, &tool_name).map(ComputerUseRequest::Stop)
        }
        _ => Err(ParseToolRequestError::UnknownTool(tool_name)),
    }
}

fn parse_tool_args<Arguments>(
    arguments: JsonObject,
    tool_name: &str,
) -> Result<Arguments, ParseToolRequestError>
where
    Arguments: DeserializeOwned,
{
    serde_json::from_value(Value::Object(arguments)).map_err(|error| {
        ParseToolRequestError::InvalidArguments(ComputerUseError::invalid_argument(format!(
            "invalid arguments for {tool_name}: {error}",
        )))
    })
}

fn tool_definition<Arguments>(
    name: &'static str,
    description: &'static str,
    annotations: ToolAnnotations,
) -> Tool
where
    Arguments: schemars::JsonSchema + 'static,
{
    Tool::new(name, description, Arc::new(JsonObject::new()))
        .with_input_schema::<Arguments>()
        .with_annotations(annotations)
}

fn success_call_tool_result(output: ComputerUseOutput) -> Result<CallToolResult, ErrorData> {
    Ok(match &output {
        ComputerUseOutput::Screenshot { screenshot, .. } => {
            CallToolResult::success(vec![ContentBlock::Image(screenshot_content_block(
                screenshot,
            ))])
        }
        ComputerUseOutput::SavedScreenshot {
            screenshot, path, ..
        } => CallToolResult::success(vec![
            ContentBlock::Image(screenshot_content_block(screenshot)),
            ContentBlock::text(format!("Saved screenshot: {}", path.display())),
        ]),
        ComputerUseOutput::Running { .. }
        | ComputerUseOutput::Operation { .. }
        | ComputerUseOutput::Stopped { .. } => {
            CallToolResult::structured(output.structured_content())
        }
    })
}

fn error_call_tool_result(error: ComputerUseError) -> CallToolResult {
    let mut result = CallToolResult::error(vec![ContentBlock::text(error.message.clone())]);
    result.structured_content = Some(error.structured_content());
    result
}
