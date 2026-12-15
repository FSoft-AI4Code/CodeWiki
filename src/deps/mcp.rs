//! Facade of the Python package `mcp` (1.30.0): the low-level `Server` with one `list_tools` and one
//! `call_tool` function, the stdio transport, `Tool`, `TextContent` and `fastmcp.Context`. Built on
//! the crate `rmcp`, which does the JSON-RPC work; the facade answers every request itself, checks
//! tool arguments as the Python library does and shapes the wire as the Python library writes it.

use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::Arc;

use rmcp::model::{
    ClientRequest, ContentBlock, ErrorCode, Implementation, InitializeResult, ListToolsResult,
    ProgressNotificationParam, ProgressToken, ProtocolVersion, ServerCapabilities, ServerResult,
};
use rmcp::service::Peer;
use rmcp::ErrorData;
use serde_json::{json, Map, Value};

use crate::py::exceptions::OsError;
use crate::py::logging::Logger;

/// The rmcp types that are in a public signature of this module.
pub use rmcp::service::RequestContext;
pub use rmcp::RoleServer;

/// The version the server reports as its own (the installed `mcp` package).
pub const PY_MCP_VERSION: &str = "1.30.0";
/// `mcp.types.LATEST_PROTOCOL_VERSION`.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// `mcp.shared.version.SUPPORTED_PROTOCOL_VERSIONS`.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] =
    ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

/// The logger of the low-level server module of the Python library.
static LOGGER: Logger = Logger::new("mcp.server.lowlevel.server");

/// `mcp.types.Tool(name=.., description=.., inputSchema=..)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: String,
    /// `tool.inputSchema`: a JSON object, keys in the written order.
    pub input_schema: Map<String, Value>,
}

impl Tool {
    /// `input_schema` is the literal dict of the source; a value that is no object gives an empty schema.
    pub fn new(name: &str, description: &str, input_schema: Value) -> Tool {
        let input_schema = match input_schema {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        Tool {
            name: name.to_string(),
            description: description.to_string(),
            input_schema,
        }
    }

    /// The rmcp form of the tool: `name`, `description`, `inputSchema` and nothing else.
    fn to_rmcp(&self) -> rmcp::model::Tool {
        rmcp::model::Tool::new(
            self.name.clone(),
            self.description.clone(),
            Arc::new(self.input_schema.clone()),
        )
    }
}

/// `mcp.types.TextContent(type="text", text=..)`.
#[derive(Debug, Clone, PartialEq)]
pub struct TextContent {
    pub text: String,
}

impl TextContent {
    pub fn new(text: impl Into<String>) -> TextContent {
        TextContent { text: text.into() }
    }
}

/// `mcp.types.CallToolResult` as the library builds it for one call.
#[derive(Debug, Clone, PartialEq)]
pub struct CallToolResult {
    pub content: Vec<TextContent>,
    pub is_error: bool,
}

impl CallToolResult {
    /// The rmcp form: `{"content": [..], "isError": ..}`, no `structuredContent`, no `resultType`.
    fn to_rmcp(&self) -> rmcp::model::CallToolResult {
        let blocks: Vec<ContentBlock> = self
            .content
            .iter()
            .map(|t| ContentBlock::text(t.text.clone()))
            .collect();
        let mut result = if self.is_error {
            rmcp::model::CallToolResult::error(blocks)
        } else {
            rmcp::model::CallToolResult::success(blocks)
        };
        // `resultType` belongs to a protocol the Python server does not speak
        result.result_type = None;
        result
    }
}

/// What `server.create_initialization_options()` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct InitializationOptions {
    pub server_name: String,
    pub server_version: String,
    /// `{"experimental": {}, "tools": {"listChanged": false}}`, keys in this order.
    pub capabilities: Value,
}

/// `mcp.shared.exceptions.McpError`: a failure of the session under a call.
#[derive(Debug, Clone, PartialEq)]
pub struct McpError {
    pub message: String,
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for McpError {}

impl crate::py::exceptions::PyException for McpError {
    fn class_name(&self) -> &str {
        "McpError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// The two functions the source registers with `@server.list_tools()` and `@server.call_tool()`.
pub trait ToolHandler: Send + Sync + 'static {
    /// `async def list_tools() -> list[Tool]`.
    fn list_tools(&self) -> Vec<Tool>;
    /// `async def call_tool(name, arguments) -> list[TextContent]`. `Err(text)`: an exception left
    /// the Python function.
    fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        ctx: Context,
    ) -> impl std::future::Future<Output = Result<Vec<TextContent>, String>> + Send;
}

/// `mcp.server.fastmcp.Context`: the `ctx` of a tool call.
#[derive(Clone)]
pub struct Context {
    /// The peer of the session, `None` for a detached context.
    peer: Option<rmcp::service::Peer<RoleServer>>,
    /// `_meta.progressToken` of the request.
    progress_token: Option<rmcp::model::ProgressToken>,
}

impl Context {
    /// From the rmcp request context of one tool call.
    pub fn from_request(context: &RequestContext<RoleServer>) -> Context {
        Context {
            peer: Some(context.peer.clone()),
            progress_token: context.meta.get_progress_token(),
        }
    }

    /// A context with no session and no token.
    pub fn detached() -> Context {
        Context {
            peer: None,
            progress_token: None,
        }
    }

    /// `await ctx.report_progress(progress=.., total=.., message=..)`.
    pub async fn report_progress(
        &self,
        progress: f64,
        total: Option<f64>,
        message: Option<&str>,
    ) -> Result<(), McpError> {
        let (Some(peer), Some(token)) = (&self.peer, &self.progress_token) else {
            return Ok(());
        };
        let param = progress_param(token.clone(), progress, total, message);
        notify(peer, param).await
    }
}

/// The params of one `notifications/progress`: `total` and `message` only when given.
fn progress_param(
    token: ProgressToken,
    progress: f64,
    total: Option<f64>,
    message: Option<&str>,
) -> ProgressNotificationParam {
    let mut param = ProgressNotificationParam::new(token, progress);
    if let Some(total) = total {
        param = param.with_total(total);
    }
    if let Some(message) = message {
        param = param.with_message(message);
    }
    param
}

/// Sends the notification; a failure of the session is an `McpError` with rmcp's text.
async fn notify(peer: &Peer<RoleServer>, param: ProgressNotificationParam) -> Result<(), McpError> {
    peer.notify_progress(param).await.map_err(|e| McpError {
        message: e.to_string(),
    })
}

/// `mcp.server.Server(name)` with its two registered functions.
pub struct Server<H: ToolHandler> {
    name: String,
    handler: H,
}

/// The answer to a method the Python library does not know, or to one with params of the wrong shape.
fn invalid_request_parameters() -> ErrorData {
    ErrorData::new(
        ErrorCode::INVALID_PARAMS,
        "Invalid request parameters",
        Some(Value::String(String::new())),
    )
}

/// The answer to a method the library knows and the server registered no function for.
fn method_not_found() -> ErrorData {
    ErrorData::new(ErrorCode::METHOD_NOT_FOUND, "Method not found", None)
}

/// What a call whose request was cancelled gives (never written: the transport drops it).
fn request_cancelled() -> ErrorData {
    ErrorData::new(ErrorCode(0), "Request cancelled", None)
}

impl<H: ToolHandler> Server<H> {
    /// `Server("codewiki")` plus the two decorators.
    pub fn new(name: &str, handler: H) -> Server<H> {
        Server {
            name: name.to_string(),
            handler,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn handler(&self) -> &H {
        &self.handler
    }

    /// `server.create_initialization_options()`.
    pub fn create_initialization_options(&self) -> InitializationOptions {
        InitializationOptions {
            server_name: self.name.clone(),
            server_version: PY_MCP_VERSION.to_string(),
            capabilities: json!({"experimental": {}, "tools": {"listChanged": false}}),
        }
    }

    /// What the library does for one `tools/call` request, without a transport.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Option<Map<String, Value>>,
        ctx: Context,
    ) -> CallToolResult {
        let arguments = arguments.unwrap_or_default();
        match self
            .handler
            .list_tools()
            .into_iter()
            .find(|tool| tool.name == name)
        {
            Some(tool) => {
                if let Some(message) = validate::validation_error(&arguments, &tool.input_schema) {
                    return CallToolResult {
                        content: vec![TextContent::new(format!(
                            "Input validation error: {message}"
                        ))],
                        is_error: true,
                    };
                }
            }
            None => LOGGER.warning(&format!(
                "Tool '{name}' not listed, no validation will be performed"
            )),
        }
        match self.handler.call_tool(name, arguments, ctx).await {
            Ok(content) => CallToolResult {
                content,
                is_error: false,
            },
            Err(text) => CallToolResult {
                content: vec![TextContent::new(text)],
                is_error: true,
            },
        }
    }
}

/// `Server` is the rmcp service of the stdio server.
impl<H: ToolHandler> rmcp::Service<RoleServer> for Server<H> {
    async fn handle_request(
        &self,
        request: rmcp::model::ClientRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ServerResult, rmcp::ErrorData> {
        match request {
            ClientRequest::InitializeRequest(request) => {
                context.peer.set_peer_info(request.params.clone());
                let mut info = self.get_info();
                let supported =
                    <Self as rmcp::Service<RoleServer>>::supported_protocol_versions(self);
                if supported.contains(&request.params.protocol_version) {
                    info.protocol_version = request.params.protocol_version.clone();
                }
                Ok(ServerResult::InitializeResult(info))
            }
            ClientRequest::PingRequest(_) => Ok(ServerResult::empty(())),
            ClientRequest::ListToolsRequest(_) => {
                let tools = self
                    .handler
                    .list_tools()
                    .iter()
                    .map(Tool::to_rmcp)
                    .collect();
                let mut result = ListToolsResult::with_all_items(tools);
                result.result_type = None;
                Ok(ServerResult::ListToolsResult(result))
            }
            ClientRequest::CallToolRequest(request) => {
                let ctx = Context::from_request(&context);
                let params = request.params;
                let call = self.call_tool(&params.name, params.arguments, ctx);
                // a cancelled request (or the end of input) drops the call at its next await
                tokio::select! {
                    result = call => Ok(ServerResult::CallToolResult(result.to_rmcp())),
                    _ = context.ct.cancelled() => Err(request_cancelled()),
                }
            }
            // a method mcp 1.30.0 knows and rmcp has no type for
            ClientRequest::CustomRequest(request) if request.method == "tasks/list" => {
                Err(method_not_found())
            }
            // a method the Python library does not know, or one it knows with params of the wrong shape
            ClientRequest::CustomRequest(_) | ClientRequest::DiscoverRequest(_) => {
                Err(invalid_request_parameters())
            }
            // a method it knows and this server has no function for
            _ => Err(method_not_found()),
        }
    }

    async fn handle_notification(
        &self,
        _notification: rmcp::model::ClientNotification,
        _context: rmcp::service::NotificationContext<RoleServer>,
    ) -> Result<(), rmcp::ErrorData> {
        Ok(())
    }

    fn get_info(&self) -> rmcp::model::InitializeResult {
        let mut capabilities = ServerCapabilities::builder()
            .enable_experimental()
            .enable_tools()
            .build();
        if let Some(tools) = capabilities.tools.as_mut() {
            tools.list_changed = Some(false);
        }
        InitializeResult::new(capabilities)
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new(self.name.clone(), PY_MCP_VERSION))
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        // mcp 1.30.0 speaks up to 2025-11-25; any other version is answered with that one
        Cow::Borrowed(ProtocolVersion::known_up_to(&ProtocolVersion::V_2025_11_25))
    }
}

thread_local! {
    /// The caller's seams, entered on a thread of the runtime `block_on` builds.
    static ENTERED: RefCell<Option<crate::rt::ThreadContextGuard>> = const { RefCell::new(None) };
}

/// `asyncio.run(main())` for the MCP server: a multi-thread tokio runtime, `future` run to its end.
/// `Err`: the system could not start the runtime's threads.
pub fn block_on<F: std::future::Future>(future: F) -> Result<F::Output, OsError> {
    let context = crate::rt::thread_context();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .on_thread_start(move || {
            let guard = context.enter();
            ENTERED.with(|slot| *slot.borrow_mut() = Some(guard));
        })
        .on_thread_stop(|| {
            ENTERED.with(|slot| drop(slot.borrow_mut().take()));
        })
        .build()
        .map_err(|e| OsError::from_io(&e, None))?;
    let output = runtime.block_on(future);
    // the plain drop waits for blocking work that already started, as asyncio.run waits for its threads
    drop(runtime);
    Ok(output)
}

mod stdio;
mod validate;

pub use stdio::{run_stdio, serve};
pub use validate::validation_error;

#[cfg(test)]
mod tests;
