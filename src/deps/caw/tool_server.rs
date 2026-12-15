//! `caw/mcp.py`: `MCPServerHandle`, `create_mcp_http_server_bundle`. One kit served as MCP
//! streamable HTTP on 127.0.0.1.
//!
//! Python serves a FastMCP app with uvicorn on an event loop in a daemon thread. Here it is rmcp's
//! streamable HTTP service mounted on axum, on a multi-thread tokio runtime in a thread of its own.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{json, Value};

use crate::deps::caw::tool_args::validate_arguments;
use crate::deps::caw::{CawError, ToolContext, ToolDef};
use crate::py::exceptions::OsError;

const HOST: &str = "127.0.0.1";
/// `start_sync(timeout=30.0)`: how long the caller waits for the server to accept requests.
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// `stop_sync(timeout=10.0)`: how long the caller waits for the server's thread.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// The SSE keep-alive while a long tool call runs.
const SSE_KEEP_ALIVE: Duration = Duration::from_secs(15);

/// `caw.mcp.MCPServerHandle`. `clone()` is the same server.
#[derive(Clone)]
pub struct ToolServerHandle {
    inner: Arc<ServerInner>,
}

struct ServerInner {
    server_id: String,
    display_name: String,
    path: String,
    port: AtomicU16,
    tools: Vec<ToolDef>,
    /// The bound socket, from `bind` until `start_sync` serves it.
    listener: Mutex<Option<std::net::TcpListener>>,
    running: Mutex<Option<RunningServer>>,
}

/// A server that `start_sync` started: the stop signal and the news that the serve ended.
struct RunningServer {
    stop: tokio::sync::oneshot::Sender<()>,
    done: mpsc::Receiver<()>,
}

/// A lock that still gives its data after a thread panicked while holding it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `_create_bound_socket("127.0.0.1")`: a listening socket on a free port, non-blocking.
fn bind_listener() -> Result<(std::net::TcpListener, u16), CawError> {
    let os_error = |e: std::io::Error| CawError::from(OsError::from_io(&e, None));
    let listener = std::net::TcpListener::bind((HOST, 0)).map_err(os_error)?;
    listener.set_nonblocking(true).map_err(os_error)?;
    let port = listener.local_addr().map_err(os_error)?.port();
    Ok((listener, port))
}

impl ToolServerHandle {
    /// `create_mcp_http_server_bundle`: binds 127.0.0.1 on a free port and picks the path
    /// `/mcp/<server_id>/<6 hex>`. The port answers a connect from now on; nothing is served yet.
    pub fn bind(
        server_id: &str,
        display_name: &str,
        tools: Vec<ToolDef>,
    ) -> Result<ToolServerHandle, CawError> {
        let hex = crate::py::random::uuid4_hex();
        let path = format!("/mcp/{server_id}/{}", &hex[..6]);
        let (listener, port) = bind_listener()?;
        Ok(ToolServerHandle {
            inner: Arc::new(ServerInner {
                server_id: server_id.to_string(),
                display_name: display_name.to_string(),
                path,
                port: AtomicU16::new(port),
                tools,
                listener: Mutex::new(Some(listener)),
                running: Mutex::new(None),
            }),
        })
    }

    pub fn server_id(&self) -> &str {
        &self.inner.server_id
    }

    pub fn display_name(&self) -> &str {
        &self.inner.display_name
    }

    pub fn host(&self) -> &str {
        HOST
    }

    pub fn port(&self) -> u16 {
        self.inner.port.load(Ordering::SeqCst)
    }

    pub fn path(&self) -> &str {
        &self.inner.path
    }

    /// `http://127.0.0.1:<port>/mcp/<server_id>/<6 hex>`.
    pub fn url(&self) -> String {
        format!("http://{HOST}:{}{}", self.port(), self.inner.path)
    }

    /// Serves in a thread of its own and returns when the server accepts requests (or after 30 seconds
    /// with no answer from the thread, as Python's `ready.wait(timeout)` does).
    pub fn start_sync(&self) -> Result<(), CawError> {
        let mut running = lock(&self.inner.running);
        if running.is_some() {
            return Err(CawError::Runtime(
                "Server already running (sync)".to_string(),
            ));
        }
        let failed = |e: &dyn std::fmt::Display| {
            CawError::Runtime(format!("MCP server failed to start: {e}"))
        };
        // After a stop the old socket is closed: Python's `start` binds a new one (a new port).
        let taken = lock(&self.inner.listener).take();
        let listener = match taken {
            Some(listener) => listener,
            None => {
                let (listener, port) = bind_listener().map_err(|e| failed(&e))?;
                self.inner.port.store(port, Ordering::SeqCst);
                listener
            }
        };
        let kit = KitServer {
            display_name: self.inner.display_name.clone(),
            tools: Arc::new(self.inner.tools.clone()),
            listed: Arc::new(self.inner.tools.iter().map(wire_tool).collect()),
            context: crate::rt::thread_context(),
        };
        let path = self.inner.path.clone();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        crate::rt::spawn_thread(move || {
            serve_in_thread(listener, path, kit, stop_rx, ready_tx, done_tx)
        });
        match ready_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) | Err(mpsc::RecvTimeoutError::Timeout) => {
                *running = Some(RunningServer {
                    stop: stop_tx,
                    done: done_rx,
                });
                Ok(())
            }
            Ok(Err(text)) => Err(failed(&text)),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(failed(&"the server thread ended")),
        }
    }

    /// Stops the server and waits up to 10 seconds for its thread; then the port does not answer. A second
    /// call, or a call before `start_sync`, does nothing. Never fails.
    pub fn stop_sync(&self) {
        let taken = lock(&self.inner.running).take();
        let Some(server) = taken else {
            return;
        };
        let _ = server.stop.send(());
        let _ = server.done.recv_timeout(STOP_TIMEOUT);
    }

    pub fn is_running(&self) -> bool {
        lock(&self.inner.running).is_some()
    }
}

/// The server's thread: its own multi-thread runtime, the axum app on the bound socket until the stop
/// signal, then "done" and the runtime shut down (a tool body that still runs cannot hold the caller).
fn serve_in_thread(
    listener: std::net::TcpListener,
    path: String,
    kit: KitServer,
    stop_rx: tokio::sync::oneshot::Receiver<()>,
    ready_tx: mpsc::Sender<Result<(), String>>,
    done_tx: mpsc::Sender<()>,
) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            let _ = ready_tx.send(Err(e.to_string()));
            return;
        }
    };
    runtime.block_on(async move {
        let listener = match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(e) => {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
        };
        let config =
            StreamableHttpServerConfig::default().with_sse_keep_alive(Some(SSE_KEEP_ALIVE));
        let sessions = config.cancellation_token.clone();
        let service = StreamableHttpService::new(
            move || Ok(kit.clone()),
            Arc::new(LocalSessionManager::default()),
            config,
        );
        let app = axum::Router::new().route_service(&path, service);
        let _ = ready_tx.send(Ok(()));
        let shutdown = async move {
            // Only `stop_sync` stops the server: a handle that is dropped leaves it running, as Python's
            // daemon thread runs to the end of the process.
            if stop_rx.await.is_err() {
                std::future::pending::<()>().await;
            }
            sessions.cancel();
        };
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await;
    });
    let _ = done_tx.send(());
    runtime.shutdown_timeout(STOP_TIMEOUT);
}

/// A tool as `tools/list` sends it: name, description, inputSchema, outputSchema (keys as written).
fn wire_tool(def: &ToolDef) -> Tool {
    Tool::new(
        def.name.clone(),
        def.description.clone(),
        Arc::new(schema_object(&def.input_schema)),
    )
    .with_raw_output_schema(Arc::new(schema_object(&def.output_schema)))
}

fn schema_object(value: &Value) -> JsonObject {
    match value {
        Value::Object(map) => map.clone(),
        _ => JsonObject::new(),
    }
}

/// FastMCP's capabilities: experimental {}, prompts, resources and tools with no change notices.
fn capabilities() -> ServerCapabilities {
    let wanted = json!({
        "experimental": {},
        "prompts": {"listChanged": false},
        "resources": {"subscribe": false, "listChanged": false},
        "tools": {"listChanged": false}
    });
    serde_json::from_value(wanted)
        .unwrap_or_else(|_| ServerCapabilities::builder().enable_tools().build())
}

/// One text block, isError true, no structured content (FastMCP's error result).
fn error_result(text: String) -> CallToolResponse {
    let mut result = CallToolResult::error(vec![ContentBlock::text(text)]);
    result.result_type = None;
    result.into()
}

/// The text of a tool body that panicked or did not run.
fn join_error_text(error: tokio::task::JoinError) -> String {
    if !error.is_panic() {
        return error.to_string();
    }
    let payload = error.into_panic();
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "the tool panicked".to_string()
    }
}

/// The rmcp handler of one kit.
#[derive(Clone)]
struct KitServer {
    display_name: String,
    tools: Arc<Vec<ToolDef>>,
    listed: Arc<Vec<Tool>>,
    /// The test state of the thread that called `start_sync`, entered by each tool body.
    context: crate::rt::ThreadContext,
}

impl ServerHandler for KitServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(capabilities()).with_server_info(Implementation::new(
            self.display_name.clone(),
            crate::deps::mcp::PY_MCP_VERSION,
        ));
        info.protocol_version = ProtocolVersion::V_2025_11_25;
        info
    }

    /// The versions Python's mcp 1.30.0 speaks.
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(ProtocolVersion::known_up_to(&ProtocolVersion::V_2025_11_25))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.listed.as_ref().clone(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let Some(tool) = self.tools.iter().find(|t| t.name == name).cloned() else {
            return Ok(error_result(format!("Unknown tool: {name}")));
        };
        let arguments = request.arguments.unwrap_or_default();
        let args = match validate_arguments(&tool.name, &tool.params, &arguments) {
            Ok(args) => args,
            Err(text) => return Ok(error_result(format!("Error executing tool {name}: {text}"))),
        };
        let ctx = ToolContext::from_server(
            crate::deps::mcp::Context::from_request(&context),
            tokio::runtime::Handle::current(),
        );
        // The body is blocking code (a sub-module run takes hours): off the server's async threads, in
        // the test state of the caller of `start_sync` (rt::spawn_blocking would carry this worker's).
        let thread_context = self.context.clone();
        let call = tool.call.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let _entered = thread_context.enter();
            call(args, ctx)
        })
        .await;
        let text = match outcome {
            Ok(Ok(text)) => text,
            Ok(Err(message)) => {
                return Ok(error_result(format!(
                    "Error executing tool {name}: {message}"
                )))
            }
            Err(error) => {
                return Ok(error_result(format!(
                    "Error executing tool {name}: {}",
                    join_error_text(error)
                )))
            }
        };
        let mut result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
        result.structured_content = Some(json!({ "result": text }));
        result.result_type = None;
        Ok(result.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::caw::{ParamKind, ParamSpec, ToolKit};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn port_answers(port: u16) -> bool {
        TcpStream::connect_timeout(
            &(std::net::Ipv4Addr::LOCALHOST, port).into(),
            Duration::from_secs(2),
        )
        .is_ok()
    }

    /// One POST of a JSON-RPC message; gives the response's head and its body text.
    fn post(handle: &ToolServerHandle, session: Option<&str>, body: &Value) -> (String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", handle.port())).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .expect("timeout");
        let text = body.to_string();
        let mut request = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-11-25\r\nConnection: close\r\nContent-Length: {}\r\n",
            handle.path(),
            handle.port(),
            text.len()
        );
        if let Some(id) = session {
            request.push_str(&format!("Mcp-Session-Id: {id}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(&text);
        stream.write_all(request.as_bytes()).expect("write");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        let raw = String::from_utf8_lossy(&raw).to_string();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
        (head.to_string(), body.to_string())
    }

    /// The JSON-RPC message of an SSE body (`data: {..}`).
    fn sse_message(body: &str) -> Value {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .find(|v| v.get("id").is_some())
            .unwrap_or_else(|| panic!("no message in {body:?}"))
    }

    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    fn kit() -> ToolKit {
        let call: crate::deps::caw::ToolCall = Arc::new(|_, _| Ok(String::new()));
        ToolKit::new(
            "codewiki_tools",
            "CodeWiki Tools",
            vec![
                ToolDef::new(
                    "str_replace_editor",
                    "edit",
                    vec![ParamSpec::new("working_dir", ParamKind::Str)],
                    call.clone(),
                ),
                ToolDef::new(
                    "read_code_components",
                    "read",
                    vec![ParamSpec::new("component_ids", ParamKind::StrList)],
                    call,
                ),
            ],
        )
    }

    #[test]
    fn test_bind_start_stop_and_the_port() {
        let handle = kit().as_server().expect("bound");
        // probe 06: bound, not served
        assert!(port_answers(handle.port()));
        assert!(!handle.is_running());
        handle.stop_sync(); // before start: nothing
        handle.start_sync().expect("started");
        assert!(handle.is_running());
        assert_eq!(
            handle.start_sync().unwrap_err().to_string(),
            "Server already running (sync)"
        );
        handle.stop_sync();
        assert!(!handle.is_running());
        assert!(!port_answers(handle.port()));
        handle.stop_sync(); // twice: nothing
    }

    #[test]
    fn test_initialize_and_tools_list_over_http() {
        let handle = kit().as_server().expect("bound");
        handle.start_sync().expect("started");
        let (head, body) = post(
            &handle,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25",
                "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}}),
        );
        let init = sse_message(&body);
        let result = &init["result"];
        assert_eq!(result["protocolVersion"], json!("2025-11-25"));
        assert_eq!(result["serverInfo"]["name"], json!("CodeWiki Tools"));
        assert_eq!(result["serverInfo"]["version"], json!("1.30.0"));
        assert_eq!(result["capabilities"]["experimental"], json!({}));
        assert_eq!(
            result["capabilities"]["prompts"],
            json!({"listChanged": false})
        );
        assert_eq!(
            result["capabilities"]["resources"],
            json!({"subscribe": false, "listChanged": false})
        );
        assert_eq!(
            result["capabilities"]["tools"],
            json!({"listChanged": false})
        );
        let session = header(&head, "mcp-session-id")
            .expect("session id")
            .to_string();

        post(
            &handle,
            Some(&session),
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        );
        let (_, body) = post(
            &handle,
            Some(&session),
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        );
        let listed = sse_message(&body);
        let tools = listed["result"]["tools"].as_array().expect("tools").clone();
        // as the kit gave them to bind: `as_server` sorts them by name
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names, vec!["read_code_components", "str_replace_editor"]);
        let keys: Vec<&String> = tools[0].as_object().expect("object").keys().collect();
        assert_eq!(
            keys,
            vec!["name", "description", "inputSchema", "outputSchema"]
        );
        assert_eq!(
            tools[0]["inputSchema"]["title"],
            json!("read_code_componentsArguments")
        );
        assert_eq!(
            tools[0]["outputSchema"]["title"],
            json!("read_code_componentsOutput")
        );
        // a client keeps a GET stream open (as the CLIs do): the stop still ends the server at once
        let mut stream = TcpStream::connect(("127.0.0.1", handle.port())).expect("connect");
        let get = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: text/event-stream\r\nMcp-Session-Id: {session}\r\nMCP-Protocol-Version: 2025-11-25\r\n\r\n",
            handle.path(),
            handle.port()
        );
        stream.write_all(get.as_bytes()).expect("write");
        let mut first = [0u8; 12];
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        stream.read_exact(&mut first).expect("stream answered");
        assert_eq!(&first, b"HTTP/1.1 200");
        let started = std::time::Instant::now();
        handle.stop_sync();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(!port_answers(handle.port()));
    }

    fn call_kit() -> ToolKit {
        let specs: crate::deps::caw::ToolCall = Arc::new(|args, ctx| {
            for i in 1..=3 {
                ctx.report_progress(
                    f64::from(i),
                    None,
                    Some("sub-module generation in progress"),
                )
                .map_err(|e| e.to_string())?;
            }
            // the test state of the thread that called start_sync reaches the body
            let seen = crate::py::env::var("CAW_TOOL_SERVER_TEST").unwrap_or_default();
            Ok(format!(
                "{} {seen}",
                crate::py::fmt::repr_value(args.get("sub_module_specs").unwrap_or(&Value::Null))
            ))
        });
        let boom: crate::deps::caw::ToolCall = Arc::new(|_, _| Err("bad thing".to_string()));
        ToolKit::new(
            "probe_kit",
            "Probe Kit",
            vec![
                ToolDef::new(
                    "specs",
                    "",
                    vec![ParamSpec::new("sub_module_specs", ParamKind::StrListMap)],
                    specs,
                ),
                ToolDef::new("boom", "Always fails.", vec![], boom),
            ],
        )
    }

    fn session_of(handle: &ToolServerHandle) -> String {
        let (head, _) = post(
            handle,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25",
                "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}}),
        );
        let session = header(&head, "mcp-session-id")
            .expect("session id")
            .to_string();
        post(
            handle,
            Some(&session),
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        );
        session
    }

    fn call(handle: &ToolServerHandle, session: &str, params: Value) -> (Value, Vec<Value>) {
        let (_, body) = post(
            handle,
            Some(session),
            &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": params}),
        );
        let notes: Vec<Value> = body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .filter(|v| v.get("method") == Some(&json!("notifications/progress")))
            .map(|v| v["params"].clone())
            .collect();
        (sse_message(&body)["result"].clone(), notes)
    }

    #[test]
    fn test_tools_call_over_http() {
        let _env = crate::py::env::isolate();
        crate::py::env::set("CAW_TOOL_SERVER_TEST", "carried");
        let handle = call_kit().as_server().expect("bound");
        handle.start_sync().expect("started");
        let session = session_of(&handle);

        let (result, notes) = call(
            &handle,
            &session,
            json!({"name": "specs", "arguments": {"sub_module_specs": {"b": ["x.py::X"], "a": []}}, "_meta": {"progressToken": 7}}),
        );
        let text = "{'b': ['x.py::X'], 'a': []} carried";
        assert_eq!(result["content"], json!([{"type": "text", "text": text}]));
        assert_eq!(result["structuredContent"], json!({"result": text}));
        assert_eq!(result["isError"], json!(false));
        assert_eq!(notes.len(), 3);
        assert_eq!(notes[0]["progressToken"], json!(7));
        assert_eq!(notes[2]["progress"], json!(3.0));
        assert_eq!(
            notes[2]["message"],
            json!("sub-module generation in progress")
        );
        assert!(notes[2].get("total").is_none());

        // no progress token: nothing is sent, the call goes on
        let (result, notes) = call(
            &handle,
            &session,
            json!({"name": "specs", "arguments": {"sub_module_specs": {}}}),
        );
        assert_eq!(result["structuredContent"], json!({"result": "{} carried"}));
        assert!(notes.is_empty());

        let (result, _) = call(
            &handle,
            &session,
            json!({"name": "specs", "arguments": {"sub_module_specs": ["a"]}}),
        );
        assert_eq!(result["isError"], json!(true));
        assert!(result.get("structuredContent").is_none());
        assert_eq!(
            result["content"][0]["text"],
            json!("Error executing tool specs: 1 validation error for specsArguments\nsub_module_specs\n  Input should be a valid dictionary [type=dict_type, input_value=['a'], input_type=list]\n    For further information visit https://errors.pydantic.dev/2.12/v/dict_type")
        );

        let (result, _) = call(&handle, &session, json!({"name": "boom", "arguments": {}}));
        assert_eq!(result["isError"], json!(true));
        assert_eq!(
            result["content"],
            json!([{"type": "text", "text": "Error executing tool boom: bad thing"}])
        );

        let (result, _) = call(
            &handle,
            &session,
            json!({"name": "plain", "arguments": {"text": "abc"}}),
        );
        assert_eq!(result["isError"], json!(true));
        assert_eq!(
            result["content"],
            json!([{"type": "text", "text": "Unknown tool: plain"}])
        );
        handle.stop_sync();
    }
}
