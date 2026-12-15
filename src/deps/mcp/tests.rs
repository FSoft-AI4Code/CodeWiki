//! Tests of the `mcp` facade. The server under test is the twin of the one of the probe
//! `stdio_wire.py` (the same five tools, the same tool function), plus a few tools that are not listed
//! (so the tool list stays the probe's): `report` and `heartbeat` call `ctx.report_progress` as
//! `context_progress.py` does, `aslow` waits, `slow` blocks a worker thread. The expected lines are the
//! probes' output.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::task::JoinHandle;

use super::*;
use crate::py::exceptions::{AnyError, PyException};
use crate::py::json::{dumps, DumpOptions};

/// How long a test waits for one line before it fails.
const PATIENCE: Duration = Duration::from_secs(10);

/// `json.dumps(value)` as the probe's tool function writes it.
fn py_dumps(value: &Value) -> String {
    dumps(value, &DumpOptions::default())
}

/// The tools of `stdio_wire.py`, as `codewiki/mcp/server.py` writes them.
fn wire_tools() -> Vec<Tool> {
    vec![
        Tool::new(
            "analyze_repo",
            "Analyze a code repository's structure, dependencies, and components.",
            json!({
                "type": "object",
                "properties": {
                    "repo_path": {"type": "string", "description": "Absolute path to the repository to analyze"},
                    "output_dir": {"type": "string", "description": "Output directory for generated docs (default: <repo>/docs)"},
                    "use_gitignore": {
                        "type": "boolean",
                        "description": "Apply Git ignore rules before analysis (default: true)",
                        "default": true,
                    },
                },
                "required": ["repo_path"],
            }),
        ),
        Tool::new(
            "read_code_components",
            "Write the source code for a list of component IDs to workspace files.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string", "description": "Session ID from analyze_repo"},
                    "component_ids": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "List of component IDs to read",
                    },
                },
                "required": ["session_id", "component_ids"],
            }),
        ),
        Tool::new(
            "edit_doc_file",
            "Edit an existing documentation file.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string", "description": "Session ID from analyze_repo"},
                    "filename": {"type": "string", "description": "Filename of the doc to edit"},
                    "command": {
                        "type": "string",
                        "enum": ["str_replace", "insert", "undo"],
                        "description": "Edit command to run",
                    },
                    "old_str": {"type": "string", "description": "String to find (required for str_replace)"},
                    "insert_line": {"type": "integer", "description": "Line number for insert (0-indexed)"},
                },
                "required": ["session_id", "filename", "command"],
            }),
        ),
        Tool::new(
            "save_module_tree",
            "Save the IDE agent's module clustering result.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string", "description": "Session ID from analyze_repo"},
                    "module_tree": {"type": "object", "description": "Module tree dict."},
                },
                "required": ["session_id", "module_tree"],
            }),
        ),
        Tool::new(
            "close_session",
            "Close and clean up an analysis session to free memory.",
            json!({
                "type": "object",
                "properties": {"session_id": {"type": "string", "description": "Session ID to close"}},
                "required": ["session_id"],
            }),
        ),
    ]
}

/// The tool functions of the twin server.
struct WireTools {
    /// Calls of `slow` whose blocking work ran to its end.
    slow_done: Arc<AtomicUsize>,
}

impl WireTools {
    fn new() -> WireTools {
        WireTools {
            slow_done: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl ToolHandler for WireTools {
    fn list_tools(&self) -> Vec<Tool> {
        wire_tools()
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        ctx: Context,
    ) -> Result<Vec<TextContent>, String> {
        match name {
            "heartbeat" => {
                // the heartbeat of caw_toolkit.py, three beats
                for beat in 1..=3 {
                    let _ = ctx
                        .report_progress(
                            f64::from(beat),
                            None,
                            Some("sub-module generation in progress"),
                        )
                        .await;
                }
                return Ok(vec![TextContent::new("done: auth, db")]);
            }
            "report" => {
                let progress = arguments
                    .get("progress")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let total = arguments.get("total").and_then(Value::as_f64);
                let message = arguments.get("message").and_then(Value::as_str);
                let result = ctx.report_progress(progress, total, message).await;
                return Ok(vec![TextContent::new(format!(
                    "report_progress returned {result:?}"
                ))]);
            }
            "aslow" => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                return Ok(vec![TextContent::new("aslow done")]);
            }
            "slow" => {
                let done = self.slow_done.clone();
                crate::rt::spawn_blocking(move || {
                    std::thread::sleep(Duration::from_millis(700));
                    done.fetch_add(1, Ordering::SeqCst);
                })
                .await;
                return Ok(vec![TextContent::new("slow done")]);
            }
            _ => {}
        }
        if name == "close_session" {
            let session_id = arguments.get("session_id").cloned().unwrap_or(Value::Null);
            if session_id == json!("boom") {
                return Err("handler exploded: ünïcode \u{2713}".to_string());
            }
            return Ok(vec![TextContent::new(py_dumps(
                &json!({"status": "not_found", "session_id": session_id}),
            ))]);
        }
        if wire_tools().iter().any(|tool| tool.name == name) {
            // blocking work goes to a worker thread, as asyncio.to_thread
            let name = name.to_string();
            let text = crate::rt::spawn_blocking(move || {
                py_dumps(&json!({"tool": name, "arguments": arguments}))
            })
            .await;
            return Ok(vec![TextContent::new(text)]);
        }
        Ok(vec![TextContent::new(py_dumps(
            &json!({"error": format!("Unknown tool: {name}")}),
        ))])
    }
}

/// A client of a server that `serve` runs on two in-memory pipes.
struct Client {
    input: Option<DuplexStream>,
    output: Lines<BufReader<DuplexStream>>,
    task: Option<JoinHandle<Result<(), AnyError>>>,
    sync: usize,
}

impl Client {
    fn start<H: ToolHandler>(handler: H) -> Client {
        let (input, server_reads) = tokio::io::duplex(1 << 16);
        let (server_writes, output) = tokio::io::duplex(1 << 16);
        let task = tokio::spawn(serve(
            Server::new("codewiki", handler),
            server_reads,
            server_writes,
        ));
        Client {
            input: Some(input),
            output: BufReader::new(output).lines(),
            task: Some(task),
            sync: 0,
        }
    }

    async fn send_bytes(&mut self, bytes: &[u8]) {
        let input = self.input.as_mut().expect("the input is open");
        input.write_all(bytes).await.expect("the server reads");
        input.flush().await.expect("the server reads");
    }

    async fn send(&mut self, line: &str) {
        self.send_bytes(format!("{line}\n").as_bytes()).await;
    }

    /// The next line the server writes; `None` when its output ended.
    async fn next_line(&mut self) -> Option<String> {
        tokio::time::timeout(PATIENCE, self.output.next_line())
            .await
            .expect("the server answers in time")
            .expect("the output can be read")
    }

    /// The lines up to the answer for `id` (a line with that id and no `method`), the answer last.
    async fn until(&mut self, id: &Value) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = self
                .next_line()
                .await
                .expect("an answer before the end of the output");
            let message: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let done = message.get("id") == Some(id) && message.get("method").is_none();
            lines.push(line);
            if done {
                return lines;
            }
        }
    }

    /// The lines up to the answers for all of `ids`, sorted: requests sent together are served at
    /// the same time, so their answers may come in either order.
    async fn until_all(&mut self, ids: &[Value]) -> Vec<String> {
        let mut left: Vec<&Value> = ids.iter().collect();
        let mut lines = Vec::new();
        while !left.is_empty() {
            let line = self
                .next_line()
                .await
                .expect("an answer before the end of the output");
            let message: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            if message.get("method").is_none() {
                if let Some(id) = message.get("id") {
                    left.retain(|wanted| *wanted != id);
                }
            }
            lines.push(line);
        }
        lines.sort();
        lines
    }

    /// Sends a request and gives the lines up to its answer.
    async fn request(&mut self, message: Value) -> Vec<String> {
        let id = message.get("id").cloned().expect("a request has an id");
        self.send(&message.to_string()).await;
        self.until(&id).await
    }

    /// A `ping` with a new id, as the probe sends after a line that gets no answer: the lines written
    /// before its answer.
    async fn sync(&mut self) -> Vec<String> {
        self.sync += 1;
        let id = json!(format!("sync-{}", self.sync));
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": "ping"}).to_string())
            .await;
        let mut lines = self.until(&id).await;
        lines.pop();
        lines
    }

    async fn initialize(&mut self) {
        let lines = self.request(init("2025-06-18", json!(1))).await;
        assert_eq!(lines.len(), 1);
    }

    /// Closes the input; gives what `serve` returned and the lines written after the close.
    async fn close(&mut self) -> (Result<(), AnyError>, Vec<String>) {
        drop(self.input.take());
        let task = self.task.take().expect("the server runs");
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("serve returns at once when the input ends")
            .expect("the server task ends");
        let mut rest = Vec::new();
        while let Some(line) = self.next_line().await {
            rest.push(line);
        }
        (result, rest)
    }
}

/// The probe's `init(version, rid)`.
fn init(version: &str, id: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "probe", "version": "0.0.1"},
        },
    })
}

/// A `ping` as the probe writes it (`json.dumps`).
fn ping_line(id: i64) -> String {
    format!(r#"{{"jsonrpc": "2.0", "id": {id}, "method": "ping"}}"#)
}

/// Runs a transcript of `stdio_wire.py` against the twin server: the `>>` lines are sent as they are,
/// and the whole transcript the client sees is given back in the probe's form.
async fn replay(expected: &str) -> String {
    let mut client = Client::start(WireTools::new());
    let mut transcript = String::new();
    for sent in expected.lines().filter_map(|line| line.strip_prefix(">> ")) {
        transcript.push_str(&format!(">> {sent}\n"));
        client.send(sent).await;
        let message: Value = serde_json::from_str(sent).unwrap_or(Value::Null);
        let lines = match (message.get("id"), message.get("method")) {
            (Some(id), Some(_)) => client.until(id).await,
            _ => client.sync().await,
        };
        for line in lines {
            transcript.push_str(&format!("<< {line}\n"));
        }
    }
    let (result, rest) = client.close().await;
    for line in rest {
        transcript.push_str(&format!("<< {line}\n"));
    }
    transcript.push_str(&format!(
        "exit code after stdin closed: {}\n",
        if result.is_ok() { 0 } else { 1 }
    ));
    transcript
}

// ---------------------------------------------------------------------------------------------------
// The check of tool arguments (input_validation.py)

/// The handler of `input_validation.py`: every listed tool runs and says so.
struct ValidationTools {
    schemas: Map<String, Value>,
    called: Arc<Mutex<Vec<String>>>,
}

impl ToolHandler for ValidationTools {
    fn list_tools(&self) -> Vec<Tool> {
        self.schemas
            .iter()
            .map(|(name, schema)| Tool::new(name, name, schema.clone()))
            .collect()
    }

    async fn call_tool(
        &self,
        name: &str,
        _arguments: Map<String, Value>,
        _ctx: Context,
    ) -> Result<Vec<TextContent>, String> {
        self.called
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(name.to_string());
        Ok(vec![TextContent::new("handler ran")])
    }
}

fn validation_server() -> (Server<ValidationTools>, Arc<Mutex<Vec<String>>>) {
    let schemas = match serde_json::from_str(VALIDATION_SCHEMAS) {
        Ok(Value::Object(map)) => map,
        _ => panic!("the schemas of the probe are a JSON object"),
    };
    let called = Arc::new(Mutex::new(Vec::new()));
    (
        Server::new(
            "codewiki",
            ValidationTools {
                schemas,
                called: called.clone(),
            },
        ),
        called,
    )
}

#[tokio::test]
async fn validation_messages() {
    let (server, called) = validation_server();
    let mut count = 0;
    for line in VALIDATION_CASES.lines() {
        let case: Value = serde_json::from_str(line).expect("a case of the probe");
        let tool = case["tool"].as_str().expect("a tool name");
        let arguments = case["arguments"].as_object().cloned();
        called.lock().unwrap_or_else(|p| p.into_inner()).clear();
        let result = server.call_tool(tool, arguments, Context::detached()).await;
        let ran = !called.lock().unwrap_or_else(|p| p.into_inner()).is_empty();
        let expected = CallToolResult {
            content: vec![TextContent::new(case["text"].as_str().expect("a text"))],
            is_error: case["is_error"].as_bool().expect("a bool"),
        };
        assert_eq!(result, expected, "case {line}");
        assert_eq!(
            ran,
            case["called"].as_bool().expect("a bool"),
            "case {line}"
        );
        count += 1;
    }
    assert_eq!(count, 70);
}

#[test]
fn validation_best_match() {
    let edit = json!({
        "type": "object",
        "properties": {
            "session_id": {"type": "string"},
            "filename": {"type": "string"},
            "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]},
            "old_str": {"type": "string"},
            "new_str": {"type": "string"},
            "insert_line": {"type": "integer"},
        },
        "required": ["session_id", "filename", "command"],
    });
    let schema = edit.as_object().expect("an object");
    let check =
        |arguments: Value| validation_error(arguments.as_object().expect("an object"), schema);
    // a missing name is at the top: it wins over every wrong value inside
    assert_eq!(
        check(json!({"command": 7})).as_deref(),
        Some("'session_id' is a required property")
    );
    assert_eq!(
        check(json!({"session_id": "s"})).as_deref(),
        Some("'filename' is a required property")
    );
    // of two wrong values at one depth, the name that sorts last
    assert_eq!(
        check(json!({"session_id": 1, "filename": 2, "command": "insert"})).as_deref(),
        Some("1 is not of type 'string'")
    );
    assert_eq!(
        check(json!({"session_id": "s", "filename": 2, "command": 3})).as_deref(),
        Some("2 is not of type 'string'")
    );
    assert_eq!(
        check(json!({"session_id": "s", "filename": "f", "command": 3, "old_str": 4, "new_str": 5, "insert_line": "x"}))
            .as_deref(),
        Some("4 is not of type 'string'")
    );
    // two errors of one value: `type` is written before `enum`
    assert_eq!(
        check(json!({"session_id": "s", "filename": "a", "command": 7})).as_deref(),
        Some("7 is not of type 'string'")
    );
    // items: the greatest index
    let components = json!({"type": "object", "properties": {"ids": {"type": "array", "items": {"type": "string"}}}});
    let schema = components.as_object().expect("an object");
    assert_eq!(
        validation_error(
            json!({"ids": [null, 3, "ok", false]})
                .as_object()
                .expect("an object"),
            schema
        )
        .as_deref(),
        Some("False is not of type 'string'")
    );
    // the fit: extra names, 3.0 as an integer, a big integer
    assert_eq!(
        check(
            json!({"session_id": "s", "filename": "a", "command": "insert", "insert_line": 3.0, "x": [1]})
        ),
        None
    );
    assert_eq!(
        check(
            json!({"session_id": "s", "filename": "a", "command": "undo", "insert_line": 12345678901234567890u64})
        ),
        None
    );
    // enum compares numbers by value and keeps bools apart
    let numbers = json!({"type": "object", "properties": {"n": {"enum": [1, "a"]}}});
    let schema = numbers.as_object().expect("an object");
    assert_eq!(
        validation_error(json!({"n": 1.0}).as_object().expect("an object"), schema),
        None
    );
    assert_eq!(
        validation_error(json!({"n": true}).as_object().expect("an object"), schema).as_deref(),
        Some("True is not one of [1, 'a']")
    );
}

// ---------------------------------------------------------------------------------------------------
// The types and the server's own values (types_dump.py)

/// A handler with the tool and the texts of `types_dump.py`.
struct TypesTools;

impl ToolHandler for TypesTools {
    fn list_tools(&self) -> Vec<Tool> {
        vec![Tool::new(
            "analyze_repo",
            "Analyze a code repository's structure — ünïcode ✓",
            json!({
                "type": "object",
                "properties": {
                    "repo_path": {"type": "string", "description": "Absolute path to the repository to analyze"},
                    "use_gitignore": {
                        "type": "boolean",
                        "description": "Apply Git ignore rules before analysis (default: true)",
                        "default": true,
                    },
                    "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]},
                    "insert_line": {"type": "integer"},
                    "component_ids": {"type": "array", "items": {"type": "string"}},
                    "module_tree": {"type": "object"},
                },
                "required": ["repo_path"],
            }),
        )]
    }

    async fn call_tool(
        &self,
        name: &str,
        _arguments: Map<String, Value>,
        _ctx: Context,
    ) -> Result<Vec<TextContent>, String> {
        match name {
            "texts" => Ok(vec![
                TextContent::new(r#"{"status": "closed", "session_id": "abc"}"#),
                TextContent::new(""),
                TextContent::new("multi\nline\ttab"),
                TextContent::new("quote \" backslash \\"),
                TextContent::new("ünïcode ✓ \u{1f600}"),
            ]),
            "empty" => Ok(Vec::new()),
            _ => Err("boom".to_string()),
        }
    }
}

#[tokio::test]
async fn initialization_options_and_types() {
    assert_eq!(LATEST_PROTOCOL_VERSION, "2025-11-25");
    assert_eq!(
        SUPPORTED_PROTOCOL_VERSIONS,
        ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"]
    );
    assert_eq!(PY_MCP_VERSION, "1.30.0");

    let server = Server::new("codewiki", TypesTools);
    assert_eq!(server.name(), "codewiki");
    let options = server.create_initialization_options();
    assert_eq!(options.server_name, "codewiki");
    assert_eq!(options.server_version, "1.30.0");
    assert_eq!(
        options.capabilities.to_string(),
        r#"{"experimental":{},"tools":{"listChanged":false}}"#
    );
    assert_eq!(server.handler().list_tools().len(), 1);

    // a schema that is no object is an empty one
    assert_eq!(Tool::new("t2", "", json!(null)).input_schema, Map::new());
    assert_eq!(TextContent::new("a").text, "a");

    let error = McpError {
        message: "Connection closed".to_string(),
    };
    assert_eq!(error.to_string(), "Connection closed");
    assert_eq!(error.class_name(), "McpError");

    let mut client = Client::start(TypesTools);
    client.initialize().await;
    let tool_line = r#"{"name":"analyze_repo","description":"Analyze a code repository's structure — ünïcode ✓","inputSchema":{"type":"object","properties":{"repo_path":{"type":"string","description":"Absolute path to the repository to analyze"},"use_gitignore":{"type":"boolean","description":"Apply Git ignore rules before analysis (default: true)","default":true},"command":{"type":"string","enum":["str_replace","insert","undo"]},"insert_line":{"type":"integer"},"component_ids":{"type":"array","items":{"type":"string"}},"module_tree":{"type":"object"}},"required":["repo_path"]}}"#;
    let lines = client
        .request(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .await;
    assert_eq!(
        lines,
        vec![format!(
            r#"{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{tool_line}]}}}}"#
        )]
    );

    let text_lines = [
        r#"{"type":"text","text":"{\"status\": \"closed\", \"session_id\": \"abc\"}"}"#,
        r#"{"type":"text","text":""}"#,
        r#"{"type":"text","text":"multi\nline\ttab"}"#,
        r#"{"type":"text","text":"quote \" backslash \\"}"#,
        "{\"type\":\"text\",\"text\":\"ünïcode ✓ \u{1f600}\"}",
    ];
    let call = |id: i64, name: &str| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name}});
    let lines = client.request(call(3, "texts")).await;
    let expected = format!(
        r#"{{"jsonrpc":"2.0","id":3,"result":{{"content":[{}],"isError":false}}}}"#,
        text_lines.join(",")
    );
    assert_eq!(lines, vec![expected]);
    let lines = client.request(call(4, "empty")).await;
    assert_eq!(
        lines,
        vec![r#"{"jsonrpc":"2.0","id":4,"result":{"content":[],"isError":false}}"#.to_string()]
    );
    let lines = client.request(call(5, "fails")).await;
    assert_eq!(
        lines,
        vec![r#"{"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"boom"}],"isError":true}}"#.to_string()]
    );
    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty());
}

// ---------------------------------------------------------------------------------------------------
// The wire (stdio_wire.py)

#[tokio::test(flavor = "multi_thread")]
async fn handshake_and_tools() {
    assert_eq!(
        replay(WIRE_HANDSHAKE_AND_TOOLS).await,
        WIRE_HANDSHAKE_AND_TOOLS
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn input_validation_errors() {
    assert_eq!(
        replay(WIRE_INPUT_VALIDATION_ERRORS).await,
        WIRE_INPUT_VALIDATION_ERRORS
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn protocol_versions() {
    for expected in [
        WIRE_PROTOCOL_VERSIONS,
        WIRE_PROTOCOL_VERSION_LATEST,
        WIRE_PROTOCOL_VERSION_UNKNOWN,
        WIRE_PROTOCOL_VERSION_FUTURE,
    ] {
        assert_eq!(replay(expected).await, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn before_initialize() {
    assert_eq!(replay(WIRE_BEFORE_INITIALIZE).await, WIRE_BEFORE_INITIALIZE);
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_without_handler() {
    assert_eq!(
        replay(WIRE_REQUESTS_WITHOUT_HANDLER).await,
        WIRE_REQUESTS_WITHOUT_HANDLER
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_messages() {
    assert_eq!(replay(WIRE_BAD_MESSAGES).await, WIRE_BAD_MESSAGES);
}

/// The answer to `ping` number `id`.
fn pong(id: i64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#)
}

const INTERNAL_SERVER_ERROR: &str = r#"{"method":"notifications/message","params":{"level":"error","logger":"mcp.server.exception_handler","data":"Internal Server Error"},"jsonrpc":"2.0"}"#;

#[tokio::test(flavor = "multi_thread")]
async fn line_ends_and_bad_bytes() {
    let mut client = Client::start(WireTools::new());
    client.initialize().await;
    let (p2, p3) = (ping_line(2), ping_line(3));

    // `\r\n` ends a line
    client
        .send_bytes(format!("{p2}\r\n{p3}\r\n").as_bytes())
        .await;
    assert_eq!(
        client.until_all(&[json!(2), json!(3)]).await,
        vec![pong(2), pong(3)]
    );

    // so does a lone `\r`
    client.send_bytes(format!("{p2}\r{p3}\n").as_bytes()).await;
    assert_eq!(
        client.until_all(&[json!(2), json!(3)]).await,
        vec![pong(2), pong(3)]
    );

    // a `\r` inside a message cuts it in two lines that are no messages
    client
        .send_bytes(b"{\"jsonrpc\": \"2.0\",\r \"id\": 2, \"method\": \"ping\"}\n")
        .await;
    assert_eq!(
        client.sync().await,
        vec![INTERNAL_SERVER_ERROR, INTERNAL_SERVER_ERROR]
    );

    // a bad byte inside a string becomes U+FFFD
    let mut call = br#"{"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": "a"#.to_vec();
    call.push(0xff);
    call.extend_from_slice(b"b\"}}}\n");
    client.send_bytes(&call).await;
    assert_eq!(
        client.until(&json!(4)).await,
        vec![
            r#"{"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"{\"status\": \"not_found\", \"session_id\": \"a\\ufffdb\"}"}],"isError":false}}"#
        ]
    );

    // a bad byte outside a string spoils its line only
    let mut bytes = vec![0xff];
    bytes.extend_from_slice(format!("{p2}\n{p3}\n").as_bytes());
    client.send_bytes(&bytes).await;
    assert_eq!(
        client.until(&json!(3)).await,
        vec![INTERNAL_SERVER_ERROR.to_string(), pong(3)]
    );

    // an id that is no string and no integer: no answer at all
    for id in ["null", "1.5", "true"] {
        client
            .send(&format!(
                r#"{{"jsonrpc": "2.0", "id": {id}, "method": "ping"}}"#
            ))
            .await;
    }
    client.send(&ping_line(9)).await;
    assert_eq!(client.until(&json!(9)).await, vec![pong(9)]);

    // an array, a line of spaces
    client
        .send_bytes(format!("[{p2}]\n   \n{p3}\n").as_bytes())
        .await;
    assert_eq!(
        client.until(&json!(3)).await,
        vec![
            INTERNAL_SERVER_ERROR.to_string(),
            INTERNAL_SERVER_ERROR.to_string(),
            pong(3)
        ]
    );

    // two lines in one write; a string id and an integer id of the same digits are two requests
    client
        .send_bytes(
            format!(
                "{p2}\n{}\n",
                r#"{"jsonrpc": "2.0", "id": "2", "method": "ping"}"#
            )
            .as_bytes(),
        )
        .await;
    assert_eq!(
        client.until_all(&[json!(2), json!("2")]).await,
        vec![
            r#"{"jsonrpc":"2.0","id":"2","result":{}}"#.to_string(),
            pong(2)
        ]
    );

    // a blank line, and a `tools/list` cursor that is no string
    client.send_bytes(b"\r\n").await;
    assert_eq!(client.sync().await, vec![INTERNAL_SERVER_ERROR]);
    let lines = client
        .request(
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list", "params": {"cursor": [1]}}),
        )
        .await;
    assert_eq!(
        lines,
        vec![
            r#"{"jsonrpc":"2.0","id":5,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}"#
        ]
    );

    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_notifications() {
    let mut client = Client::start(WireTools::new());
    client.initialize().await;
    let call = |id: i64, name: &str, arguments: Value, token: Option<Value>| {
        let mut params = json!({"name": name, "arguments": arguments});
        if let Some(token) = token {
            params["_meta"] = json!({"progressToken": token});
        }
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params})
    };
    let beats = |token: Value| -> Vec<Value> {
        (1..=3)
            .map(|n| json!({"progressToken": token, "progress": f64::from(n), "message": "sub-module generation in progress"}))
            .collect()
    };
    let cases: Vec<(Value, Vec<Value>)> = vec![
        // no token: nothing is sent
        (call(2, "heartbeat", json!({}), None), vec![]),
        (
            call(3, "heartbeat", json!({}), Some(json!("tok-1"))),
            beats(json!("tok-1")),
        ),
        (
            call(4, "heartbeat", json!({}), Some(json!(42))),
            beats(json!(42)),
        ),
        // `_meta` without a token
        (
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "heartbeat", "arguments": {}, "_meta": {}}}),
            vec![],
        ),
        (
            call(6, "report", json!({"progress": 1}), Some(json!("t"))),
            vec![json!({"progressToken": "t", "progress": 1.0})],
        ),
        (
            call(
                7,
                "report",
                json!({"progress": 0.5, "total": 2}),
                Some(json!("t")),
            ),
            vec![json!({"progressToken": "t", "progress": 0.5, "total": 2.0})],
        ),
        (
            call(
                8,
                "report",
                json!({"progress": 7, "total": 10.5, "message": "ünïcode ✓"}),
                Some(json!("t")),
            ),
            vec![
                json!({"progressToken": "t", "progress": 7.0, "total": 10.5, "message": "ünïcode ✓"}),
            ],
        ),
        (
            call(
                9,
                "report",
                json!({"progress": 3, "message": ""}),
                Some(json!("t")),
            ),
            vec![json!({"progressToken": "t", "progress": 3.0, "message": ""})],
        ),
        (
            call(10, "report", json!({"progress": 3}), Some(json!(0))),
            vec![json!({"progressToken": 0, "progress": 3.0})],
        ),
        (
            call(11, "report", json!({"progress": 3}), Some(json!(""))),
            vec![json!({"progressToken": "", "progress": 3.0})],
        ),
        (call(12, "report", json!({"progress": 3}), None), vec![]),
    ];
    for (request, expected) in cases {
        let mut lines = client.request(request.clone()).await;
        let answer: Value = serde_json::from_str(&lines.pop().expect("an answer")).expect("JSON");
        assert_eq!(answer["result"]["isError"], json!(false), "{request}");
        let notes: Vec<Value> = lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("JSON"))
            .collect();
        let expected: Vec<Value> = expected
            .into_iter()
            .map(|params| json!({"method": "notifications/progress", "params": params, "jsonrpc": "2.0"}))
            .collect();
        assert_eq!(notes, expected, "{request}");
    }
    // the progress is written as a float
    let lines = client
        .request(call(13, "report", json!({"progress": 1}), Some(json!("t"))))
        .await;
    assert!(lines[0].contains(r#""progress":1.0"#), "{}", lines[0]);

    // a detached context sends nothing and succeeds
    assert_eq!(
        Context::detached().report_progress(1.0, None, None).await,
        Ok(())
    );
    let (result, _) = client.close().await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn unknown_tool_is_logged() {
    let capture = crate::py::logging::capture();
    let server = Server::new("codewiki", WireTools::new());
    let result = server
        .call_tool(
            "no_such_tool",
            Some(json!({"x": 1}).as_object().cloned().unwrap_or_default()),
            Context::detached(),
        )
        .await;
    assert_eq!(
        result,
        CallToolResult {
            content: vec![TextContent::new(
                r#"{"error": "Unknown tool: no_such_tool"}"#
            )],
            is_error: false
        }
    );
    let records = capture.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name, "mcp.server.lowlevel.server");
    assert_eq!(records[0].levelname, "WARNING");
    assert_eq!(
        records[0].message,
        "Tool 'no_such_tool' not listed, no validation will be performed"
    );

    // a listed tool is not logged
    capture.clear();
    let arguments = json!({"session_id": "abc"}).as_object().cloned();
    let result = server
        .call_tool("close_session", arguments, Context::detached())
        .await;
    assert!(!result.is_error);
    assert!(capture.records().is_empty());
}

/// A `tools/call` of a tool with no arguments.
fn call_line(id: Value, name: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": {}}})
}

/// A `notifications/cancelled` with these params.
fn cancel_line(params: Value) -> String {
    json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": params}).to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_call() {
    let tools = WireTools::new();
    let slow_done = tools.slow_done.clone();
    let mut client = Client::start(tools);
    client.initialize().await;

    // a call that awaits: the answer comes at once, with code 0
    client.send(&call_line(json!(2), "aslow").to_string()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .send(&cancel_line(json!({"requestId": 2, "reason": "user"})))
        .await;
    let started = std::time::Instant::now();
    assert_eq!(
        client.until(&json!(2)).await,
        vec![r#"{"jsonrpc":"2.0","id":2,"error":{"code":0,"message":"Request cancelled"}}"#]
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    // a call whose work runs on a worker thread
    client
        .send(&call_line(json!("s3"), "slow").to_string())
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client.send(&cancel_line(json!({"requestId": "s3"}))).await;
    assert_eq!(
        client.until(&json!("s3")).await,
        vec![r#"{"jsonrpc":"2.0","id":"s3","error":{"code":0,"message":"Request cancelled"}}"#]
    );
    // a second cancel of the same call, one for an unknown id, one with no id: nothing
    client.send(&cancel_line(json!({"requestId": "s3"}))).await;
    client.send(&cancel_line(json!({"requestId": 77}))).await;
    client.send(&cancel_line(json!({}))).await;
    assert_eq!(
        client
            .request(json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}))
            .await,
        vec![pong(4)]
    );

    // the work of `slow` runs to its end, and no second answer comes for it
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(slow_done.load(Ordering::SeqCst), 1);
    assert!(client.sync().await.is_empty());

    // a call that was answered: its cancel does nothing
    let lines = client.request(call_line(json!(5), "close_session")).await;
    assert_eq!(lines.len(), 1);
    client.send(&cancel_line(json!({"requestId": 5}))).await;
    assert!(client.sync().await.is_empty());

    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_side_by_side() {
    let mut client = Client::start(WireTools::new());
    client.initialize().await;
    client.send(&call_line(json!(2), "aslow").to_string()).await;
    let started = std::time::Instant::now();
    assert_eq!(
        client
            .request(json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}))
            .await,
        vec![pong(3)]
    );
    let lines = client
        .request(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}))
        .await;
    assert!(lines[0].starts_with(r#"{"jsonrpc":"2.0","id":4,"result":{"tools":["#));
    let lines = client.request(call_line(json!(5), "close_session")).await;
    assert!(lines[0].contains(r#""isError":true"#), "{}", lines[0]);
    assert!(started.elapsed() < Duration::from_secs(5));
    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn end_of_input() {
    // before `initialize`
    let mut client = Client::start(WireTools::new());
    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty());

    // before `initialize`, with a ping answered
    let mut client = Client::start(WireTools::new());
    assert_eq!(
        client
            .request(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
            .await,
        vec![pong(1)]
    );
    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty());

    // idle
    let mut client = Client::start(WireTools::new());
    client.initialize().await;
    let started = std::time::Instant::now();
    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty());
    assert!(started.elapsed() < Duration::from_secs(1));

    // with a call running: no answer for it, and no wait
    let mut client = Client::start(WireTools::new());
    client.initialize().await;
    client.send(&call_line(json!(2), "aslow").to_string()).await;
    assert!(client.sync().await.is_empty());
    let started = std::time::Instant::now();
    let (result, rest) = client.close().await;
    assert!(result.is_ok());
    assert!(rest.is_empty(), "{rest:?}");
    assert!(started.elapsed() < Duration::from_secs(1));

    // a write that fails ends `serve` with an error
    let (mut input, server_reads) = tokio::io::duplex(1 << 16);
    let (server_writes, output) = tokio::io::duplex(1 << 16);
    drop(output);
    let task = tokio::spawn(serve(
        Server::new("codewiki", WireTools::new()),
        server_reads,
        server_writes,
    ));
    input
        .write_all(format!("{}\n", ping_line(1)).as_bytes())
        .await
        .expect("the server reads");
    let result = tokio::time::timeout(PATIENCE, task)
        .await
        .expect("serve ends")
        .expect("the task ends");
    assert!(result.is_err());
}

#[test]
fn block_on_waits_for_blocking_work() {
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let output = block_on(async move {
        let (started, wait) = tokio::sync::oneshot::channel::<()>();
        // started and not awaited: the end of `block_on` waits for it, as asyncio.run for its threads
        drop(tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        }));
        let _ = wait.await;
        7
    });
    assert_eq!(output.ok(), Some(7));
    assert!(done.load(Ordering::SeqCst));

    // the runtime's threads work in the caller's seams (here: its log capture)
    let capture = crate::py::logging::capture();
    let logged = block_on(async {
        tokio::spawn(async { LOGGER.warning("from a worker thread") })
            .await
            .is_ok()
    });
    assert_eq!(logged.ok(), Some(true));
    assert_eq!(capture.messages(), vec!["from a worker thread".to_string()]);
}

// ---- generated from the probes' output (stdio_wire.py run again, recorded.json)

const WIRE_HANDSHAKE_AND_TOOLS: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
>> {"jsonrpc": "2.0", "method": "notifications/initialized"}
>> {"jsonrpc": "2.0", "id": 2, "method": "ping"}
<< {"jsonrpc":"2.0","id":2,"result":{}}
>> {"jsonrpc": "2.0", "id": 3, "method": "tools/list"}
<< {"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"analyze_repo","description":"Analyze a code repository's structure, dependencies, and components.","inputSchema":{"type":"object","properties":{"repo_path":{"type":"string","description":"Absolute path to the repository to analyze"},"output_dir":{"type":"string","description":"Output directory for generated docs (default: <repo>/docs)"},"use_gitignore":{"type":"boolean","description":"Apply Git ignore rules before analysis (default: true)","default":true}},"required":["repo_path"]}},{"name":"read_code_components","description":"Write the source code for a list of component IDs to workspace files.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"component_ids":{"type":"array","items":{"type":"string"},"description":"List of component IDs to read"}},"required":["session_id","component_ids"]}},{"name":"edit_doc_file","description":"Edit an existing documentation file.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"filename":{"type":"string","description":"Filename of the doc to edit"},"command":{"type":"string","enum":["str_replace","insert","undo"],"description":"Edit command to run"},"old_str":{"type":"string","description":"String to find (required for str_replace)"},"insert_line":{"type":"integer","description":"Line number for insert (0-indexed)"}},"required":["session_id","filename","command"]}},{"name":"save_module_tree","description":"Save the IDE agent's module clustering result.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"module_tree":{"type":"object","description":"Module tree dict."}},"required":["session_id","module_tree"]}},{"name":"close_session","description":"Close and clean up an analysis session to free memory.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID to close"}},"required":["session_id"]}}]}}
>> {"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {}}
<< {"jsonrpc":"2.0","id":4,"result":{"tools":[{"name":"analyze_repo","description":"Analyze a code repository's structure, dependencies, and components.","inputSchema":{"type":"object","properties":{"repo_path":{"type":"string","description":"Absolute path to the repository to analyze"},"output_dir":{"type":"string","description":"Output directory for generated docs (default: <repo>/docs)"},"use_gitignore":{"type":"boolean","description":"Apply Git ignore rules before analysis (default: true)","default":true}},"required":["repo_path"]}},{"name":"read_code_components","description":"Write the source code for a list of component IDs to workspace files.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"component_ids":{"type":"array","items":{"type":"string"},"description":"List of component IDs to read"}},"required":["session_id","component_ids"]}},{"name":"edit_doc_file","description":"Edit an existing documentation file.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"filename":{"type":"string","description":"Filename of the doc to edit"},"command":{"type":"string","enum":["str_replace","insert","undo"],"description":"Edit command to run"},"old_str":{"type":"string","description":"String to find (required for str_replace)"},"insert_line":{"type":"integer","description":"Line number for insert (0-indexed)"}},"required":["session_id","filename","command"]}},{"name":"save_module_tree","description":"Save the IDE agent's module clustering result.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"module_tree":{"type":"object","description":"Module tree dict."}},"required":["session_id","module_tree"]}},{"name":"close_session","description":"Close and clean up an analysis session to free memory.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID to close"}},"required":["session_id"]}}]}}
>> {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": "abc"}}}
<< {"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"{\"status\": \"not_found\", \"session_id\": \"abc\"}"}],"isError":false}}
>> {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "analyze_repo", "arguments": {"repo_path": "/tmp/repo", "use_gitignore": false}}}
<< {"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"{\"tool\": \"analyze_repo\", \"arguments\": {\"repo_path\": \"/tmp/repo\", \"use_gitignore\": false}}"}],"isError":false}}
>> {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "save_module_tree", "arguments": {"session_id": "s", "module_tree": {"core": {"components": ["a.py::A"], "children": {}}}}}}
<< {"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"{\"tool\": \"save_module_tree\", \"arguments\": {\"session_id\": \"s\", \"module_tree\": {\"core\": {\"components\": [\"a.py::A\"], \"children\": {}}}}}"}],"isError":false}}
>> {"jsonrpc": "2.0", "id": "str-id", "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": "abc", "extra": 1}}}
<< {"jsonrpc":"2.0","id":"str-id","result":{"content":[{"type":"text","text":"{\"status\": \"not_found\", \"session_id\": \"abc\"}"}],"isError":false}}
>> {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "no_such_tool", "arguments": {"x": 1}}}
<< {"jsonrpc":"2.0","id":9,"result":{"content":[{"type":"text","text":"{\"error\": \"Unknown tool: no_such_tool\"}"}],"isError":false}}
>> {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": "boom"}}}
<< {"jsonrpc":"2.0","id":10,"result":{"content":[{"type":"text","text":"handler exploded: ünïcode ✓"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": "abc"}, "_meta": {"progressToken": "tok-1"}}}
<< {"jsonrpc":"2.0","id":11,"result":{"content":[{"type":"text","text":"{\"status\": \"not_found\", \"session_id\": \"abc\"}"}],"isError":false}}
exit code after stdin closed: 0
"##;

const WIRE_INPUT_VALIDATION_ERRORS: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
>> {"jsonrpc": "2.0", "method": "notifications/initialized"}
>> {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "close_session"}}
<< {"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"Input validation error: 'session_id' is a required property"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "close_session", "arguments": {}}}
<< {"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"Input validation error: 'session_id' is a required property"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": 5}}}
<< {"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"Input validation error: 5 is not of type 'string'"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": "yes"}}}
<< {"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"Input validation error: 'yes' is not of type 'boolean'"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "read_code_components", "arguments": {"session_id": "s", "component_ids": "a.py::A"}}}
<< {"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"Input validation error: 'a.py::A' is not of type 'array'"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "read_code_components", "arguments": {"session_id": "s", "component_ids": ["a.py::A", 3]}}}
<< {"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"Input validation error: 3 is not of type 'string'"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "delete"}}}
<< {"jsonrpc":"2.0","id":8,"result":{"content":[{"type":"text","text":"Input validation error: 'delete' is not one of ['str_replace', 'insert', 'undo']"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": "3"}}}
<< {"jsonrpc":"2.0","id":9,"result":{"content":[{"type":"text","text":"Input validation error: '3' is not of type 'integer'"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 3.0}}}
<< {"jsonrpc":"2.0","id":10,"result":{"content":[{"type":"text","text":"{\"tool\": \"edit_doc_file\", \"arguments\": {\"session_id\": \"s\", \"filename\": \"a.md\", \"command\": \"insert\", \"insert_line\": 3.0}}"}],"isError":false}}
>> {"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": true}}}
<< {"jsonrpc":"2.0","id":11,"result":{"content":[{"type":"text","text":"Input validation error: True is not of type 'integer'"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 12, "method": "tools/call", "params": {"name": "save_module_tree", "arguments": {"session_id": "s", "module_tree": ["x"]}}}
<< {"jsonrpc":"2.0","id":12,"result":{"content":[{"type":"text","text":"Input validation error: ['x'] is not of type 'object'"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 13, "method": "tools/call", "params": {"name": "edit_doc_file", "arguments": {"command": 7}}}
<< {"jsonrpc":"2.0","id":13,"result":{"content":[{"type":"text","text":"Input validation error: 'session_id' is a required property"}],"isError":true}}
>> {"jsonrpc": "2.0", "id": 14, "method": "tools/call", "params": {"name": "save_module_tree", "arguments": {"session_id": null, "module_tree": null}}}
<< {"jsonrpc":"2.0","id":14,"result":{"content":[{"type":"text","text":"Input validation error: None is not of type 'string'"}],"isError":true}}
exit code after stdin closed: 0
"##;

const WIRE_PROTOCOL_VERSIONS: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
"##;

const WIRE_PROTOCOL_VERSION_LATEST: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
"##;

const WIRE_PROTOCOL_VERSION_UNKNOWN: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "1999-01-01", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
"##;

const WIRE_PROTOCOL_VERSION_FUTURE: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2099-01-01", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
"##;

const WIRE_BEFORE_INITIALIZE: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "ping"}
<< {"jsonrpc":"2.0","id":1,"result":{}}
>> {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}
<< {"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": "abc"}}}
<< {"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 4, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":4,"result":{"protocolVersion":"2025-06-18","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
>> {"jsonrpc": "2.0", "id": 5, "method": "tools/list"}
<< {"jsonrpc":"2.0","id":5,"result":{"tools":[{"name":"analyze_repo","description":"Analyze a code repository's structure, dependencies, and components.","inputSchema":{"type":"object","properties":{"repo_path":{"type":"string","description":"Absolute path to the repository to analyze"},"output_dir":{"type":"string","description":"Output directory for generated docs (default: <repo>/docs)"},"use_gitignore":{"type":"boolean","description":"Apply Git ignore rules before analysis (default: true)","default":true}},"required":["repo_path"]}},{"name":"read_code_components","description":"Write the source code for a list of component IDs to workspace files.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"component_ids":{"type":"array","items":{"type":"string"},"description":"List of component IDs to read"}},"required":["session_id","component_ids"]}},{"name":"edit_doc_file","description":"Edit an existing documentation file.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"filename":{"type":"string","description":"Filename of the doc to edit"},"command":{"type":"string","enum":["str_replace","insert","undo"],"description":"Edit command to run"},"old_str":{"type":"string","description":"String to find (required for str_replace)"},"insert_line":{"type":"integer","description":"Line number for insert (0-indexed)"}},"required":["session_id","filename","command"]}},{"name":"save_module_tree","description":"Save the IDE agent's module clustering result.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"module_tree":{"type":"object","description":"Module tree dict."}},"required":["session_id","module_tree"]}},{"name":"close_session","description":"Close and clean up an analysis session to free memory.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID to close"}},"required":["session_id"]}}]}}
>> {"jsonrpc": "2.0", "method": "notifications/initialized"}
>> {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "close_session", "arguments": {"session_id": "abc"}}}
<< {"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"{\"status\": \"not_found\", \"session_id\": \"abc\"}"}],"isError":false}}
exit code after stdin closed: 0
"##;

const WIRE_REQUESTS_WITHOUT_HANDLER: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
>> {"jsonrpc": "2.0", "method": "notifications/initialized"}
>> {"jsonrpc": "2.0", "id": 2, "method": "resources/list"}
<< {"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 3, "method": "resources/templates/list"}
<< {"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": {"uri": "file:///a"}}
<< {"jsonrpc":"2.0","id":4,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 5, "method": "resources/read"}
<< {"jsonrpc":"2.0","id":5,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 6, "method": "resources/subscribe", "params": {"uri": "file:///a"}}
<< {"jsonrpc":"2.0","id":6,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 7, "method": "resources/unsubscribe", "params": {"uri": "file:///a"}}
<< {"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 8, "method": "prompts/list"}
<< {"jsonrpc":"2.0","id":8,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 9, "method": "prompts/get", "params": {"name": "p"}}
<< {"jsonrpc":"2.0","id":9,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 10, "method": "prompts/get"}
<< {"jsonrpc":"2.0","id":10,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 11, "method": "logging/setLevel", "params": {"level": "debug"}}
<< {"jsonrpc":"2.0","id":11,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 12, "method": "logging/setLevel", "params": {"level": "loud"}}
<< {"jsonrpc":"2.0","id":12,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 13, "method": "completion/complete", "params": {"ref": {"type": "ref/prompt", "name": "p"}, "argument": {"name": "a", "value": "v"}}}
<< {"jsonrpc":"2.0","id":13,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 14, "method": "tasks/list"}
<< {"jsonrpc":"2.0","id":14,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 15, "method": "tasks/get", "params": {"taskId": "t"}}
<< {"jsonrpc":"2.0","id":15,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 16, "method": "server/discover"}
<< {"jsonrpc":"2.0","id":16,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 17, "method": "roots/list"}
<< {"jsonrpc":"2.0","id":17,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 18, "method": "sampling/createMessage"}
<< {"jsonrpc":"2.0","id":18,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 19, "method": "tools/list", "params": {"cursor": "abc"}}
<< {"jsonrpc":"2.0","id":19,"result":{"tools":[{"name":"analyze_repo","description":"Analyze a code repository's structure, dependencies, and components.","inputSchema":{"type":"object","properties":{"repo_path":{"type":"string","description":"Absolute path to the repository to analyze"},"output_dir":{"type":"string","description":"Output directory for generated docs (default: <repo>/docs)"},"use_gitignore":{"type":"boolean","description":"Apply Git ignore rules before analysis (default: true)","default":true}},"required":["repo_path"]}},{"name":"read_code_components","description":"Write the source code for a list of component IDs to workspace files.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"component_ids":{"type":"array","items":{"type":"string"},"description":"List of component IDs to read"}},"required":["session_id","component_ids"]}},{"name":"edit_doc_file","description":"Edit an existing documentation file.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"filename":{"type":"string","description":"Filename of the doc to edit"},"command":{"type":"string","enum":["str_replace","insert","undo"],"description":"Edit command to run"},"old_str":{"type":"string","description":"String to find (required for str_replace)"},"insert_line":{"type":"integer","description":"Line number for insert (0-indexed)"}},"required":["session_id","filename","command"]}},{"name":"save_module_tree","description":"Save the IDE agent's module clustering result.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID from analyze_repo"},"module_tree":{"type":"object","description":"Module tree dict."}},"required":["session_id","module_tree"]}},{"name":"close_session","description":"Close and clean up an analysis session to free memory.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","description":"Session ID to close"}},"required":["session_id"]}}]}}
>> {"jsonrpc": "2.0", "id": 20, "method": "tools/list", "params": {"cursor": 5}}
<< {"jsonrpc":"2.0","id":20,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 21, "method": "ping", "params": {"x": 1}}
<< {"jsonrpc":"2.0","id":21,"result":{}}
>> {"jsonrpc": "2.0", "id": 22, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":22,"result":{"protocolVersion":"2025-06-18","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
>> {"jsonrpc": "2.0", "id": 23, "method": "initialize"}
<< {"jsonrpc":"2.0","id":23,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 24, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}
<< {"jsonrpc":"2.0","id":24,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
exit code after stdin closed: 0
"##;

const WIRE_BAD_MESSAGES: &str = r##">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
>> {"jsonrpc": "2.0", "method": "notifications/initialized"}
>> {"jsonrpc": "2.0", "id": 2, "method": "no/such/method"}
<< {"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 3, "method": "tools/call"}
<< {"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"arguments": {}}}
<< {"jsonrpc":"2.0","id":4,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "close_session", "arguments": [1]}}
<< {"jsonrpc":"2.0","id":5,"error":{"code":-32602,"message":"Invalid request parameters","data":""}}
>> {"jsonrpc": "2.0", "id": 6, "method": "resources/list"}
<< {"jsonrpc":"2.0","id":6,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 7, "method": "prompts/list"}
<< {"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "id": 8, "method": "logging/setLevel", "params": {"level": "debug"}}
<< {"jsonrpc":"2.0","id":8,"error":{"code":-32601,"message":"Method not found"}}
>> {"jsonrpc": "2.0", "method": "notifications/no_such"}
>> {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 999}}
>> this is not json
<< {"method":"notifications/message","params":{"level":"error","logger":"mcp.server.exception_handler","data":"Internal Server Error"},"jsonrpc":"2.0"}
>> {"jsonrpc": "2.0"}
<< {"method":"notifications/message","params":{"level":"error","logger":"mcp.server.exception_handler","data":"Internal Server Error"},"jsonrpc":"2.0"}
>> 
<< {"method":"notifications/message","params":{"level":"error","logger":"mcp.server.exception_handler","data":"Internal Server Error"},"jsonrpc":"2.0"}
>> {"jsonrpc": "2.0", "id": 9, "result": {}}
<< {"method":"notifications/message","params":{"level":"error","logger":"mcp.server.exception_handler","data":"Internal Server Error"},"jsonrpc":"2.0"}
>> {"jsonrpc": "2.0", "id": 10, "method": "ping"}
<< {"jsonrpc":"2.0","id":10,"result":{}}
exit code after stdin closed: 0
"##;

const VALIDATION_SCHEMAS: &str = r##"{"close_session": {"type": "object", "properties": {"session_id": {"type": "string", "description": "Session ID to close"}}, "required": ["session_id"]}, "analyze_repo": {"type": "object", "properties": {"repo_path": {"type": "string"}, "output_dir": {"type": "string"}, "include_patterns": {"type": "string"}, "exclude_patterns": {"type": "string"}, "use_gitignore": {"type": "boolean", "default": true}}, "required": ["repo_path"]}, "read_code_components": {"type": "object", "properties": {"session_id": {"type": "string"}, "component_ids": {"type": "array", "items": {"type": "string"}}}, "required": ["session_id", "component_ids"]}, "edit_doc_file": {"type": "object", "properties": {"session_id": {"type": "string"}, "filename": {"type": "string"}, "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]}, "old_str": {"type": "string"}, "new_str": {"type": "string"}, "insert_line": {"type": "integer"}}, "required": ["session_id", "filename", "command"]}, "save_module_tree": {"type": "object", "properties": {"session_id": {"type": "string"}, "module_tree": {"type": "object"}}, "required": ["session_id", "module_tree"]}, "get_prompt": {"type": "object", "properties": {"prompt_type": {"type": "string", "enum": ["cluster", "system_complex", "system_leaf", "user", "overview_module", "overview_repo"]}, "variables": {"type": "object"}}, "required": ["prompt_type"]}, "generate_docs": {"type": "object", "properties": {"repo_path": {"type": "string"}, "output_dir": {"type": "string", "default": "docs"}, "doc_type": {"type": "string", "enum": ["api", "architecture", "user-guide", "developer"]}, "use_gitignore": {"type": "boolean", "default": true}}, "required": ["repo_path"]}}"##;

const VALIDATION_CASES: &str = r##"{"tool": "close_session", "arguments": {"session_id": "abc"}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "close_session", "arguments": {"session_id": "abc", "not_in_schema": [1, 2]}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "close_session", "arguments": {"session_id": ""}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r"}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": false}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "generate_docs", "arguments": {"repo_path": "/r"}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 0}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": -4}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 3.0}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 12345678901234567890}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": []}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": {}}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "get_prompt", "arguments": {"prompt_type": "user", "variables": {"module_name": "core", "n": 1}}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "no_such_tool", "arguments": {"anything": 1}, "called": true, "text": "handler ran", "is_error": false}
{"tool": "close_session", "arguments": null, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "close_session", "arguments": {}, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "edit_doc_file", "arguments": {}, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"filename": "a.md"}, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md"}, "called": false, "text": "Input validation error: 'command' is a required property", "is_error": true}
{"tool": "read_code_components", "arguments": {"component_ids": ["a"]}, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "save_module_tree", "arguments": {"module_tree": {}}, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": 5}, "called": false, "text": "Input validation error: 5 is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": 5.5}, "called": false, "text": "Input validation error: 5.5 is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": -1e+100}, "called": false, "text": "Input validation error: -1e+100 is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": null}, "called": false, "text": "Input validation error: None is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": true}, "called": false, "text": "Input validation error: True is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": false}, "called": false, "text": "Input validation error: False is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": ["a", 1, null, true, 2.5]}, "called": false, "text": "Input validation error: ['a', 1, None, True, 2.5] is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": {"a": {"b": [1, "x"]}, "c": null}}, "called": false, "text": "Input validation error: {'a': {'b': [1, 'x']}, 'c': None} is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": {}}, "called": false, "text": "Input validation error: {} is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": []}, "called": false, "text": "Input validation error: [] is not of type 'string'", "is_error": true}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": "yes"}, "called": false, "text": "Input validation error: 'yes' is not of type 'boolean'", "is_error": true}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": 1}, "called": false, "text": "Input validation error: 1 is not of type 'boolean'", "is_error": true}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": 0}, "called": false, "text": "Input validation error: 0 is not of type 'boolean'", "is_error": true}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": null}, "called": false, "text": "Input validation error: None is not of type 'boolean'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": "3"}, "called": false, "text": "Input validation error: '3' is not of type 'integer'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 3.5}, "called": false, "text": "Input validation error: 3.5 is not of type 'integer'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": true}, "called": false, "text": "Input validation error: True is not of type 'integer'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": null}, "called": false, "text": "Input validation error: None is not of type 'integer'", "is_error": true}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": "a.py::A"}, "called": false, "text": "Input validation error: 'a.py::A' is not of type 'array'", "is_error": true}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": {"a": 1}}, "called": false, "text": "Input validation error: {'a': 1} is not of type 'array'", "is_error": true}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": ["x"]}, "called": false, "text": "Input validation error: ['x'] is not of type 'object'", "is_error": true}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": "{}"}, "called": false, "text": "Input validation error: '{}' is not of type 'object'", "is_error": true}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": null}, "called": false, "text": "Input validation error: None is not of type 'object'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": ["it's"]}, "called": false, "text": "Input validation error: [\"it's\"] is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": ["say \"hi\""]}, "called": false, "text": "Input validation error: ['say \"hi\"'] is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": ["both ' and \""]}, "called": false, "text": "Input validation error: ['both \\' and \"'] is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": ["line\nbreak\ttab\\slash"]}, "called": false, "text": "Input validation error: ['line\\nbreak\\ttab\\\\slash'] is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": ["ünïcode ✓ 日本 😀"]}, "called": false, "text": "Input validation error: ['ünïcode ✓ 日本 😀'] is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": ["\u0000\u001f ​"]}, "called": false, "text": "Input validation error: ['\\x00\\x1f\\x7f\\xa0\\u200b'] is not of type 'string'", "is_error": true}
{"tool": "close_session", "arguments": {"session_id": [0.1, 1e+16, 1e-07, 100.0, -0.0, 1e+22]}, "called": false, "text": "Input validation error: [0.1, 1e+16, 1e-07, 100.0, -0.0, 1e+22] is not of type 'string'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "delete"}, "called": false, "text": "Input validation error: 'delete' is not one of ['str_replace', 'insert', 'undo']", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": ""}, "called": false, "text": "Input validation error: '' is not one of ['str_replace', 'insert', 'undo']", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "Insert"}, "called": false, "text": "Input validation error: 'Insert' is not one of ['str_replace', 'insert', 'undo']", "is_error": true}
{"tool": "get_prompt", "arguments": {"prompt_type": "nope"}, "called": false, "text": "Input validation error: 'nope' is not one of ['cluster', 'system_complex', 'system_leaf', 'user', 'overview_module', 'overview_repo']", "is_error": true}
{"tool": "generate_docs", "arguments": {"repo_path": "/r", "doc_type": "tutorial"}, "called": false, "text": "Input validation error: 'tutorial' is not one of ['api', 'architecture', 'user-guide', 'developer']", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": 7}, "called": false, "text": "Input validation error: 7 is not of type 'string'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": null}, "called": false, "text": "Input validation error: None is not of type 'string'", "is_error": true}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": ["a.py::A", 3]}, "called": false, "text": "Input validation error: 3 is not of type 'string'", "is_error": true}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": [null, 3, "ok", false]}, "called": false, "text": "Input validation error: False is not of type 'string'", "is_error": true}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": [["nested"]]}, "called": false, "text": "Input validation error: ['nested'] is not of type 'string'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"command": 7}, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": 1, "filename": 2, "command": "insert"}, "called": false, "text": "Input validation error: 1 is not of type 'string'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": 2, "command": 3}, "called": false, "text": "Input validation error: 2 is not of type 'string'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "f", "command": 3, "old_str": 4, "new_str": 5, "insert_line": "x"}, "called": false, "text": "Input validation error: 4 is not of type 'string'", "is_error": true}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "f", "command": "insert", "insert_line": "x", "old_str": 4}, "called": false, "text": "Input validation error: 4 is not of type 'string'", "is_error": true}
{"tool": "read_code_components", "arguments": {"session_id": 1, "component_ids": [2]}, "called": false, "text": "Input validation error: 1 is not of type 'string'", "is_error": true}
{"tool": "read_code_components", "arguments": {"component_ids": [2]}, "called": false, "text": "Input validation error: 'session_id' is a required property", "is_error": true}
{"tool": "analyze_repo", "arguments": {"repo_path": 1, "output_dir": 2, "include_patterns": 3, "exclude_patterns": 4, "use_gitignore": 5}, "called": false, "text": "Input validation error: 5 is not of type 'boolean'", "is_error": true}
{"tool": "analyze_repo", "arguments": {"output_dir": 2}, "called": false, "text": "Input validation error: 'repo_path' is a required property", "is_error": true}"##;
