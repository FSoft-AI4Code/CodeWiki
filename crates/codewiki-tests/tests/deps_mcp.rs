//! Probe tests of the facade `codewiki::deps::mcp` (the Python library `mcp` 1.30.0).
//!
//! One test per probe recorded on the Python package `mcp`. The probes start a server as a child and speak to its
//! stdin and stdout; here the facade's `serve` runs on two in-memory pipes (`tokio::io::duplex`) and the
//! test is the client, line by line, as the probe is. No network.
//!
//! `stdio_wire.py`: `recorded.json` keeps only the last 20000 characters of its output: the head of the first scenario is cut off.
//! The probe was run again on the old library; its output ends with the
//! recorded text exactly, and `STDIO_WIRE_HEAD` is the part before it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use codewiki::deps::mcp::{
    self as mcp, Context, Server, TextContent, Tool, ToolHandler, LATEST_PROTOCOL_VERSION,
    SUPPORTED_PROTOCOL_VERSIONS,
};
use codewiki::py::json::{dumps, DumpOptions};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

/// How long the client waits for one line.
const PATIENCE: Duration = Duration::from_secs(15);

/// `json.dumps(value, ensure_ascii=False)`.
fn dumps_u(v: &Value) -> String {
    dumps(v, &DumpOptions::default().unicode())
}

/// `json.dumps(value)`.
fn dumps_py(v: &Value) -> String {
    dumps(v, &DumpOptions::default())
}

// =====================================================================================================
// The client side of the pipes (the probes' parent process)

struct Client {
    input: Option<DuplexStream>,
    output: Lines<BufReader<DuplexStream>>,
    task: tokio::task::JoinHandle<Result<(), codewiki::py::exceptions::AnyError>>,
    sync: usize,
    out: Vec<String>,
}

enum Step {
    Msg(Value),
    Raw(&'static str),
}

impl Client {
    fn start<H: ToolHandler>(server: Server<H>) -> Client {
        let (client_in, server_in) = tokio::io::duplex(1 << 20);
        let (server_out, client_out) = tokio::io::duplex(1 << 20);
        let task = tokio::spawn(mcp::serve(server, server_in, server_out));
        Client {
            input: Some(client_in),
            output: BufReader::new(client_out).lines(),
            task,
            sync: 0,
            out: Vec::new(),
        }
    }

    async fn send(&mut self, line: &str) {
        let input = self.input.as_mut().expect("stdin is open");
        input
            .write_all(format!("{line}\n").as_bytes())
            .await
            .expect("write");
        input.flush().await.expect("flush");
    }

    async fn next_line(&mut self) -> Option<String> {
        match tokio::time::timeout(PATIENCE, self.output.next_line()).await {
            Ok(Ok(line)) => line,
            Ok(Err(e)) => Some(format!("[read error: {e}]")),
            Err(_) => Some("[no line within the time limit]".to_string()),
        }
    }

    /// The probes' `read_until(rid)`: every line up to the response with that id (`show`: print it too).
    async fn read_until(&mut self, rid: &Value, show: bool) {
        loop {
            let Some(line) = self.next_line().await else {
                self.out.push("<< [stream closed]".to_string());
                return;
            };
            if line.starts_with("[no line within") {
                self.out.push(format!("<< {line}"));
                return;
            }
            let msg: Value = serde_json::from_str(&line).unwrap_or(json!({}));
            if msg.is_object() && msg.get("id") == Some(rid) && msg.get("method").is_none() {
                if show {
                    self.out.push(format!("<< {line}"));
                }
                return;
            }
            self.out.push(format!("<< {line}"));
        }
    }

    /// One step: print it, send it; a request is read until its response, anything else is followed by
    /// a `ping` with the id "sync-N" (its answer is not printed).
    async fn step(&mut self, step: &Step) {
        let line = match step {
            Step::Msg(v) => dumps_u(v),
            Step::Raw(s) => s.to_string(),
        };
        self.out.push(format!(">> {line}"));
        self.send(&line).await;
        match step {
            Step::Msg(v) if v.get("id").is_some() && v.get("method").is_some() => {
                let rid = v["id"].clone();
                self.read_until(&rid, true).await;
            }
            _ => {
                self.sync += 1;
                let rid = format!("sync-{}", self.sync);
                self.send(&dumps_py(
                    &json!({"jsonrpc": "2.0", "id": rid, "method": "ping"}),
                ))
                .await;
                self.read_until(&json!(rid), false).await;
            }
        }
    }

    /// Close stdin, print what is left, then the exit code (`serve` gave `Ok`: 0).
    async fn finish(mut self) -> Vec<String> {
        self.input = None;
        while let Some(line) = self.next_line().await {
            if line.starts_with("[no line within") {
                self.out.push(format!("<< {line}"));
                break;
            }
            self.out.push(format!("<< {line}"));
        }
        let code = match tokio::time::timeout(PATIENCE, self.task).await {
            Ok(Ok(Ok(()))) => "0".to_string(),
            Ok(Ok(Err(e))) => format!("1 ({e})"),
            Ok(Err(e)) => format!("1 (the task failed: {e})"),
            Err(_) => "[serve did not end]".to_string(),
        };
        self.out
            .push(format!("exit code after stdin closed: {code}"));
        self.out
    }
}

/// Runs `f` in the facade's runtime (`mcp::block_on`, the one of the `mcp` command).
fn run<F: std::future::Future>(f: F) -> F::Output {
    mcp::block_on(f).expect("a runtime")
}

/// Compares two texts line by line; `same` says when a printed line matches its recorded line.
fn compare_lines(
    probe: &str,
    recorded: &str,
    printed: &[String],
    same: &dyn Fn(&str, &str) -> bool,
) {
    let want: Vec<&str> = recorded.lines().collect();
    let mut failures = Vec::new();
    if want.len() != printed.len() {
        failures.push(format!(
            "{} lines recorded, {} printed",
            want.len(),
            printed.len()
        ));
    }
    for (i, w) in want.iter().enumerate() {
        let g = printed.get(i).map(String::as_str).unwrap_or("<none>");
        if !same(w, g) {
            failures.push(format!("line {}\n  expected: {w}\n  actual:   {g}", i + 1));
            if failures.len() > 12 {
                break;
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{probe}: {} difference(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// =====================================================================================================
// stdio_wire.py

const STDIO_WIRE_HEAD: &str = r###"=== handshake_and_tools
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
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
>> {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "save_module_tree", "arguments": {"session_id": "s", "module_tree": {"core": {"comp"###;
const RECORDED_STDIO_WIRE: &str = r###"onents": ["a.py::A"], "children": {}}}}}}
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
=== input_validation_errors
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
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
=== protocol_versions
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
=== protocol_version_latest
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
=== protocol_version_unknown
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "1999-01-01", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
=== protocol_version_future
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2099-01-01", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"experimental":{},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki","version":"1.30.0"}}}
exit code after stdin closed: 0
=== before_initialize
>> {"jsonrpc": "2.0", "id": 1, "method": "ping"}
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
=== requests_without_handler
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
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
=== bad_messages
>> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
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
"###;

/// The five tools of the probe, as `codewiki/mcp/server.py` writes them.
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
                    "use_gitignore": {"type": "boolean", "description": "Apply Git ignore rules before analysis (default: true)", "default": true},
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
                    "component_ids": {"type": "array", "items": {"type": "string"}, "description": "List of component IDs to read"},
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
                    "command": {"type": "string", "enum": ["str_replace", "insert", "undo"], "description": "Edit command to run"},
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

/// The probe's tool function (the shape of `codewiki.mcp.server.call_tool`).
struct WireTools;

impl ToolHandler for WireTools {
    fn list_tools(&self) -> Vec<Tool> {
        wire_tools()
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        _ctx: Context,
    ) -> Result<Vec<TextContent>, String> {
        if name == "close_session" {
            if arguments.get("session_id") == Some(&json!("boom")) {
                return Err("handler exploded: \u{fc}n\u{ef}code \u{2713}".to_string());
            }
            let sid = arguments.get("session_id").cloned().unwrap_or(Value::Null);
            return Ok(vec![TextContent::new(dumps_py(
                &json!({"status": "not_found", "session_id": sid}),
            ))]);
        }
        if wire_tools().iter().any(|t| t.name == name) {
            return Ok(vec![TextContent::new(dumps_py(
                &json!({"tool": name, "arguments": arguments}),
            ))]);
        }
        Ok(vec![TextContent::new(dumps_py(
            &json!({"error": format!("Unknown tool: {name}")}),
        ))])
    }
}

fn init(version: &str, rid: Value) -> Step {
    Step::Msg(json!({"jsonrpc": "2.0", "id": rid, "method": "initialize",
        "params": {"protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}))
}

fn call(rid: Value, name: &str, arguments: Option<Value>, meta: Option<Value>) -> Step {
    let mut params = json!({"name": name});
    if let Some(a) = arguments {
        params["arguments"] = a;
    }
    if let Some(m) = meta {
        params["_meta"] = m;
    }
    Step::Msg(json!({"jsonrpc": "2.0", "id": rid, "method": "tools/call", "params": params}))
}

fn msg(v: Value) -> Step {
    Step::Msg(v)
}

fn initialized() -> Step {
    msg(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
}

fn scenarios() -> Vec<(&'static str, Vec<Step>)> {
    let v = "2025-06-18";
    vec![
        (
            "handshake_and_tools",
            vec![
                init(v, json!(1)),
                initialized(),
                msg(json!({"jsonrpc": "2.0", "id": 2, "method": "ping"})),
                msg(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})),
                msg(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {}})),
                call(
                    json!(5),
                    "close_session",
                    Some(json!({"session_id": "abc"})),
                    None,
                ),
                call(
                    json!(6),
                    "analyze_repo",
                    Some(json!({"repo_path": "/tmp/repo", "use_gitignore": false})),
                    None,
                ),
                call(
                    json!(7),
                    "save_module_tree",
                    Some(
                        json!({"session_id": "s", "module_tree": {"core": {"components": ["a.py::A"], "children": {}}}}),
                    ),
                    None,
                ),
                call(
                    json!("str-id"),
                    "close_session",
                    Some(json!({"session_id": "abc", "extra": 1})),
                    None,
                ),
                call(json!(9), "no_such_tool", Some(json!({"x": 1})), None),
                call(
                    json!(10),
                    "close_session",
                    Some(json!({"session_id": "boom"})),
                    None,
                ),
                call(
                    json!(11),
                    "close_session",
                    Some(json!({"session_id": "abc"})),
                    Some(json!({"progressToken": "tok-1"})),
                ),
            ],
        ),
        (
            "input_validation_errors",
            vec![
                init(v, json!(1)),
                initialized(),
                call(json!(2), "close_session", None, None),
                call(json!(3), "close_session", Some(json!({})), None),
                call(
                    json!(4),
                    "close_session",
                    Some(json!({"session_id": 5})),
                    None,
                ),
                call(
                    json!(5),
                    "analyze_repo",
                    Some(json!({"repo_path": "/r", "use_gitignore": "yes"})),
                    None,
                ),
                call(
                    json!(6),
                    "read_code_components",
                    Some(json!({"session_id": "s", "component_ids": "a.py::A"})),
                    None,
                ),
                call(
                    json!(7),
                    "read_code_components",
                    Some(json!({"session_id": "s", "component_ids": ["a.py::A", 3]})),
                    None,
                ),
                call(
                    json!(8),
                    "edit_doc_file",
                    Some(json!({"session_id": "s", "filename": "a.md", "command": "delete"})),
                    None,
                ),
                call(
                    json!(9),
                    "edit_doc_file",
                    Some(
                        json!({"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": "3"}),
                    ),
                    None,
                ),
                call(
                    json!(10),
                    "edit_doc_file",
                    Some(
                        json!({"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 3.0}),
                    ),
                    None,
                ),
                call(
                    json!(11),
                    "edit_doc_file",
                    Some(
                        json!({"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": true}),
                    ),
                    None,
                ),
                call(
                    json!(12),
                    "save_module_tree",
                    Some(json!({"session_id": "s", "module_tree": ["x"]})),
                    None,
                ),
                call(
                    json!(13),
                    "edit_doc_file",
                    Some(json!({"command": 7})),
                    None,
                ),
                call(
                    json!(14),
                    "save_module_tree",
                    Some(json!({"session_id": null, "module_tree": null})),
                    None,
                ),
            ],
        ),
        ("protocol_versions", vec![init("2024-11-05", json!(1))]),
        (
            "protocol_version_latest",
            vec![init("2025-11-25", json!(1))],
        ),
        (
            "protocol_version_unknown",
            vec![init("1999-01-01", json!(1))],
        ),
        (
            "protocol_version_future",
            vec![init("2099-01-01", json!(1))],
        ),
        (
            "before_initialize",
            vec![
                msg(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})),
                msg(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})),
                call(
                    json!(3),
                    "close_session",
                    Some(json!({"session_id": "abc"})),
                    None,
                ),
                init(v, json!(4)),
                msg(json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"})),
                initialized(),
                call(
                    json!(6),
                    "close_session",
                    Some(json!({"session_id": "abc"})),
                    None,
                ),
            ],
        ),
        (
            "requests_without_handler",
            vec![
                init(v, json!(1)),
                initialized(),
                msg(json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"})),
                msg(json!({"jsonrpc": "2.0", "id": 3, "method": "resources/templates/list"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": {"uri": "file:///a"}}),
                ),
                msg(json!({"jsonrpc": "2.0", "id": 5, "method": "resources/read"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 6, "method": "resources/subscribe", "params": {"uri": "file:///a"}}),
                ),
                msg(
                    json!({"jsonrpc": "2.0", "id": 7, "method": "resources/unsubscribe", "params": {"uri": "file:///a"}}),
                ),
                msg(json!({"jsonrpc": "2.0", "id": 8, "method": "prompts/list"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 9, "method": "prompts/get", "params": {"name": "p"}}),
                ),
                msg(json!({"jsonrpc": "2.0", "id": 10, "method": "prompts/get"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 11, "method": "logging/setLevel", "params": {"level": "debug"}}),
                ),
                msg(
                    json!({"jsonrpc": "2.0", "id": 12, "method": "logging/setLevel", "params": {"level": "loud"}}),
                ),
                msg(
                    json!({"jsonrpc": "2.0", "id": 13, "method": "completion/complete",
                "params": {"ref": {"type": "ref/prompt", "name": "p"}, "argument": {"name": "a", "value": "v"}}}),
                ),
                msg(json!({"jsonrpc": "2.0", "id": 14, "method": "tasks/list"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 15, "method": "tasks/get", "params": {"taskId": "t"}}),
                ),
                msg(json!({"jsonrpc": "2.0", "id": 16, "method": "server/discover"})),
                msg(json!({"jsonrpc": "2.0", "id": 17, "method": "roots/list"})),
                msg(json!({"jsonrpc": "2.0", "id": 18, "method": "sampling/createMessage"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 19, "method": "tools/list", "params": {"cursor": "abc"}}),
                ),
                msg(
                    json!({"jsonrpc": "2.0", "id": 20, "method": "tools/list", "params": {"cursor": 5}}),
                ),
                msg(json!({"jsonrpc": "2.0", "id": 21, "method": "ping", "params": {"x": 1}})),
                init(v, json!(22)),
                msg(json!({"jsonrpc": "2.0", "id": 23, "method": "initialize"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 24, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
                ),
            ],
        ),
        (
            "bad_messages",
            vec![
                init(v, json!(1)),
                initialized(),
                msg(json!({"jsonrpc": "2.0", "id": 2, "method": "no/such/method"})),
                msg(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"arguments": {}}}),
                ),
                msg(
                    json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "close_session", "arguments": [1]}}),
                ),
                msg(json!({"jsonrpc": "2.0", "id": 6, "method": "resources/list"})),
                msg(json!({"jsonrpc": "2.0", "id": 7, "method": "prompts/list"})),
                msg(
                    json!({"jsonrpc": "2.0", "id": 8, "method": "logging/setLevel", "params": {"level": "debug"}}),
                ),
                msg(json!({"jsonrpc": "2.0", "method": "notifications/no_such"})),
                msg(
                    json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 999}}),
                ),
                Step::Raw("this is not json"),
                Step::Raw("{\"jsonrpc\": \"2.0\"}"),
                Step::Raw(""),
                msg(json!({"jsonrpc": "2.0", "id": 9, "result": {}})),
                msg(json!({"jsonrpc": "2.0", "id": 10, "method": "ping"})),
            ],
        ),
    ]
}

#[test]
fn stdio_wire() {
    let mut printed = Vec::new();
    for (name, steps) in scenarios() {
        printed.push(format!("=== {name}"));
        let lines = run(async move {
            let mut client = Client::start(Server::new("codewiki", WireTools));
            for step in &steps {
                client.step(step).await;
            }
            client.finish().await
        });
        printed.extend(lines);
    }
    let recorded = format!("{STDIO_WIRE_HEAD}{RECORDED_STDIO_WIRE}");
    compare_lines("stdio_wire", &recorded, &printed, &|w, g| w == g);
}

// =====================================================================================================
// context_progress.py

const RECORDED_CONTEXT_PROGRESS: &str = r###">> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}}
<< {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"experimental":{},"prompts":{"listChanged":false},"resources":{"subscribe":false,"listChanged":false},"tools":{"listChanged":false}},"serverInfo":{"name":"codewiki_tools","version":"1.30.0"}}}
>> {"jsonrpc": "2.0", "method": "notifications/initialized"}
>> {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "generate_sub_module_documentation", "arguments": {"sub_module_specs": {"auth": ["auth_handler.py::AuthHandler"], "db": ["db_client.py::DBClient"]}}}}
<< {"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"done: auth, db"}],"structuredContent":{"result":"done: auth, db"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "generate_sub_module_documentation", "arguments": {"sub_module_specs": {"auth": ["auth_handler.py::AuthHandler"], "db": ["db_client.py::DBClient"]}}, "_meta": {"progressToken": "tok-1"}}}
<< {"method":"notifications/progress","params":{"progressToken":"tok-1","progress":1.0,"message":"sub-module generation in progress"},"jsonrpc":"2.0"}
<< {"method":"notifications/progress","params":{"progressToken":"tok-1","progress":2.0,"message":"sub-module generation in progress"},"jsonrpc":"2.0"}
<< {"method":"notifications/progress","params":{"progressToken":"tok-1","progress":3.0,"message":"sub-module generation in progress"},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"done: auth, db"}],"structuredContent":{"result":"done: auth, db"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "generate_sub_module_documentation", "arguments": {"sub_module_specs": {"auth": ["auth_handler.py::AuthHandler"], "db": ["db_client.py::DBClient"]}}, "_meta": {"progressToken": 42}}}
<< {"method":"notifications/progress","params":{"progressToken":42,"progress":1.0,"message":"sub-module generation in progress"},"jsonrpc":"2.0"}
<< {"method":"notifications/progress","params":{"progressToken":42,"progress":2.0,"message":"sub-module generation in progress"},"jsonrpc":"2.0"}
<< {"method":"notifications/progress","params":{"progressToken":42,"progress":3.0,"message":"sub-module generation in progress"},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"done: auth, db"}],"structuredContent":{"result":"done: auth, db"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "generate_sub_module_documentation", "arguments": {"sub_module_specs": {"auth": ["auth_handler.py::AuthHandler"], "db": ["db_client.py::DBClient"]}}, "_meta": {}}}
<< {"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"done: auth, db"}],"structuredContent":{"result":"done: auth, db"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "report", "arguments": {"progress": 1}, "_meta": {"progressToken": "t"}}}
<< {"method":"notifications/progress","params":{"progressToken":"t","progress":1.0},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"report_progress returned None"}],"structuredContent":{"result":"report_progress returned None"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "report", "arguments": {"progress": 0.5, "total": 2}, "_meta": {"progressToken": "t"}}}
<< {"method":"notifications/progress","params":{"progressToken":"t","progress":0.5,"total":2.0},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"report_progress returned None"}],"structuredContent":{"result":"report_progress returned None"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "report", "arguments": {"progress": 7, "total": 10.5, "message": "ünïcode ✓"}, "_meta": {"progressToken": "t"}}}
<< {"method":"notifications/progress","params":{"progressToken":"t","progress":7.0,"total":10.5,"message":"ünïcode ✓"},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":8,"result":{"content":[{"type":"text","text":"report_progress returned None"}],"structuredContent":{"result":"report_progress returned None"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "report", "arguments": {"progress": 3, "message": ""}, "_meta": {"progressToken": "t"}}}
<< {"method":"notifications/progress","params":{"progressToken":"t","progress":3.0,"message":""},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":9,"result":{"content":[{"type":"text","text":"report_progress returned None"}],"structuredContent":{"result":"report_progress returned None"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "report", "arguments": {"progress": 3}, "_meta": {"progressToken": 0}}}
<< {"method":"notifications/progress","params":{"progressToken":0,"progress":3.0},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":10,"result":{"content":[{"type":"text","text":"report_progress returned None"}],"structuredContent":{"result":"report_progress returned None"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "report", "arguments": {"progress": 3}, "_meta": {"progressToken": ""}}}
<< {"method":"notifications/progress","params":{"progressToken":"","progress":3.0},"jsonrpc":"2.0"}
<< {"jsonrpc":"2.0","id":11,"result":{"content":[{"type":"text","text":"report_progress returned None"}],"structuredContent":{"result":"report_progress returned None"},"isError":false}}
>> {"jsonrpc": "2.0", "id": 12, "method": "tools/call", "params": {"name": "report", "arguments": {"progress": 3}}}
<< {"jsonrpc":"2.0","id":12,"result":{"content":[{"type":"text","text":"report_progress returned None"}],"structuredContent":{"result":"report_progress returned None"},"isError":false}}
exit code after stdin closed: 0
"###;

/// The probe's two tools (a FastMCP server there; the low-level `Server` of the facade here, with the
/// schemas FastMCP made from the two functions, as far as the cases use them).
struct ProgressTools;

impl ToolHandler for ProgressTools {
    fn list_tools(&self) -> Vec<Tool> {
        vec![
            Tool::new(
                "generate_sub_module_documentation",
                "Delegate documentation generation of sub-modules to sub-agents.",
                json!({
                    "type": "object",
                    "properties": {"sub_module_specs": {"type": "object"}},
                    "required": ["sub_module_specs"],
                }),
            ),
            Tool::new(
                "report",
                "One report_progress call with the given values.",
                json!({
                    "type": "object",
                    "properties": {"progress": {"type": "number"}},
                    "required": ["progress"],
                }),
            ),
        ]
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        ctx: Context,
    ) -> Result<Vec<TextContent>, String> {
        if name == "generate_sub_module_documentation" {
            // the heartbeat of caw_toolkit._heartbeat, three beats
            for progress in [1.0, 2.0, 3.0] {
                let _ = ctx
                    .report_progress(progress, None, Some("sub-module generation in progress"))
                    .await;
            }
            let mut names: Vec<String> = arguments
                .get("sub_module_specs")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            names.sort();
            return Ok(vec![TextContent::new(format!(
                "done: {}",
                names.join(", ")
            ))]);
        }
        let progress = arguments
            .get("progress")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let total = arguments.get("total").and_then(Value::as_f64);
        let message = arguments.get("message").and_then(Value::as_str);
        let text = match ctx.report_progress(progress, total, message).await {
            Ok(()) => "report_progress returned None".to_string(),
            Err(e) => format!("report_progress raised {e}"),
        };
        Ok(vec![TextContent::new(text)])
    }
}

/// The probe's server is FastMCP, which adds what the low-level `Server` (the one the facade stands for)
/// does not: the capabilities `prompts` and `resources` of its own handlers, and `structuredContent` for a
/// tool that returns `str`. Those are left out of the recorded lines. `notifications/progress` is compared
/// as parsed JSON (spec: the key order of a notification's envelope differs).
fn same_progress_line(want: &str, got: &str) -> bool {
    let (Some(w), Some(g)) = (want.strip_prefix("<< "), got.strip_prefix("<< ")) else {
        return want == got;
    };
    let (Ok(mut wv), Ok(gv)) = (
        serde_json::from_str::<Value>(w),
        serde_json::from_str::<Value>(g),
    ) else {
        return want == got;
    };
    if wv.get("method").is_some() {
        return wv == gv;
    }
    if let Some(Value::Object(r)) = wv.get_mut("result") {
        r.remove("structuredContent");
        if let Some(Value::Object(c)) = r.get_mut("capabilities") {
            c.remove("prompts");
            c.remove("resources");
        }
    }
    wv.to_string() == g
}

#[test]
fn context_progress() {
    let specs = json!({"sub_module_specs": {"auth": ["auth_handler.py::AuthHandler"], "db": ["db_client.py::DBClient"]}});
    let g = "generate_sub_module_documentation";
    let steps = vec![
        init("2025-06-18", json!(1)),
        initialized(),
        call(json!(2), g, Some(specs.clone()), None),
        call(
            json!(3),
            g,
            Some(specs.clone()),
            Some(json!({"progressToken": "tok-1"})),
        ),
        call(
            json!(4),
            g,
            Some(specs.clone()),
            Some(json!({"progressToken": 42})),
        ),
        call(json!(5), g, Some(specs.clone()), Some(json!({}))),
        call(
            json!(6),
            "report",
            Some(json!({"progress": 1})),
            Some(json!({"progressToken": "t"})),
        ),
        call(
            json!(7),
            "report",
            Some(json!({"progress": 0.5, "total": 2})),
            Some(json!({"progressToken": "t"})),
        ),
        call(
            json!(8),
            "report",
            Some(json!({"progress": 7, "total": 10.5, "message": "\u{fc}n\u{ef}code \u{2713}"})),
            Some(json!({"progressToken": "t"})),
        ),
        call(
            json!(9),
            "report",
            Some(json!({"progress": 3, "message": ""})),
            Some(json!({"progressToken": "t"})),
        ),
        call(
            json!(10),
            "report",
            Some(json!({"progress": 3})),
            Some(json!({"progressToken": 0})),
        ),
        call(
            json!(11),
            "report",
            Some(json!({"progress": 3})),
            Some(json!({"progressToken": ""})),
        ),
        call(json!(12), "report", Some(json!({"progress": 3})), None),
    ];
    let printed = run(async move {
        let mut client = Client::start(Server::new("codewiki_tools", ProgressTools));
        for step in &steps {
            client.step(step).await;
        }
        client.finish().await
    });
    compare_lines(
        "context_progress",
        RECORDED_CONTEXT_PROGRESS,
        &printed,
        &same_progress_line,
    );
}

// =====================================================================================================
// input_validation.py

const RECORDED_INPUT_VALIDATION: &str = r###"{"tool": "close_session", "arguments": {"session_id": "abc"}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "close_session", "arguments": {"session_id": "abc", "not_in_schema": [1, 2]}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "close_session", "arguments": {"session_id": ""}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r"}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": false}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "generate_docs", "arguments": {"repo_path": "/r"}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 0}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": -4}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 3.0}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 12345678901234567890}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": []}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": {}}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "get_prompt", "arguments": {"prompt_type": "user", "variables": {"module_name": "core", "n": 1}}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "no_such_tool", "arguments": {"anything": 1}}
  -> {"called": true, "result": {"content": [{"text": "handler ran", "type": "text"}], "isError": false}}
{"tool": "close_session", "arguments": null}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"filename": "a.md"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'command' is a required property", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"component_ids": ["a"]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "save_module_tree", "arguments": {"module_tree": {}}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": 5}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 5 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": 5.5}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 5.5 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": -1e+100}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: -1e+100 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": null}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: None is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": true}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: True is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": false}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: False is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": ["a", 1, null, true, 2.5]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['a', 1, None, True, 2.5] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": {"a": {"b": [1, "x"]}, "c": null}}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: {'a': {'b': [1, 'x']}, 'c': None} is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": {}}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: {} is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": []}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: [] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": "yes"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'yes' is not of type 'boolean'", "type": "text"}], "isError": true}}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": 1}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 1 is not of type 'boolean'", "type": "text"}], "isError": true}}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": 0}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 0 is not of type 'boolean'", "type": "text"}], "isError": true}}
{"tool": "analyze_repo", "arguments": {"repo_path": "/r", "use_gitignore": null}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: None is not of type 'boolean'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": "3"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: '3' is not of type 'integer'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": 3.5}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 3.5 is not of type 'integer'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": true}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: True is not of type 'integer'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "insert", "insert_line": null}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: None is not of type 'integer'", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": "a.py::A"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'a.py::A' is not of type 'array'", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": {"a": 1}}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: {'a': 1} is not of type 'array'", "type": "text"}], "isError": true}}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": ["x"]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['x'] is not of type 'object'", "type": "text"}], "isError": true}}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": "{}"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: '{}' is not of type 'object'", "type": "text"}], "isError": true}}
{"tool": "save_module_tree", "arguments": {"session_id": "s", "module_tree": null}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: None is not of type 'object'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": ["it's"]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: [\"it's\"] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": ["say \"hi\""]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['say \"hi\"'] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": ["both ' and \""]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['both \\' and \"'] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": ["line\nbreak\ttab\\slash"]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['line\\nbreak\\ttab\\\\slash'] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": ["ünïcode ✓ 日本 😀"]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['ünïcode ✓ 日本 😀'] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": ["\u0000\u001f ​"]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['\\x00\\x1f\\x7f\\xa0\\u200b'] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "close_session", "arguments": {"session_id": [0.1, 1e+16, 1e-07, 100.0, -0.0, 1e+22]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: [0.1, 1e+16, 1e-07, 100.0, -0.0, 1e+22] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "delete"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'delete' is not one of ['str_replace', 'insert', 'undo']", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": ""}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: '' is not one of ['str_replace', 'insert', 'undo']", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": "Insert"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'Insert' is not one of ['str_replace', 'insert', 'undo']", "type": "text"}], "isError": true}}
{"tool": "get_prompt", "arguments": {"prompt_type": "nope"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'nope' is not one of ['cluster', 'system_complex', 'system_leaf', 'user', 'overview_module', 'overview_repo']", "type": "text"}], "isError": true}}
{"tool": "generate_docs", "arguments": {"repo_path": "/r", "doc_type": "tutorial"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'tutorial' is not one of ['api', 'architecture', 'user-guide', 'developer']", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": 7}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 7 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "a.md", "command": null}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: None is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": ["a.py::A", 3]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 3 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": [null, 3, "ok", false]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: False is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"session_id": "s", "component_ids": [["nested"]]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: ['nested'] is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"command": 7}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": 1, "filename": 2, "command": "insert"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 1 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": 2, "command": 3}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 2 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "f", "command": 3, "old_str": 4, "new_str": 5, "insert_line": "x"}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 4 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "edit_doc_file", "arguments": {"session_id": "s", "filename": "f", "command": "insert", "insert_line": "x", "old_str": 4}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 4 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"session_id": 1, "component_ids": [2]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 1 is not of type 'string'", "type": "text"}], "isError": true}}
{"tool": "read_code_components", "arguments": {"component_ids": [2]}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'session_id' is a required property", "type": "text"}], "isError": true}}
{"tool": "analyze_repo", "arguments": {"repo_path": 1, "output_dir": 2, "include_patterns": 3, "exclude_patterns": 4, "use_gitignore": 5}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 5 is not of type 'boolean'", "type": "text"}], "isError": true}}
{"tool": "analyze_repo", "arguments": {"output_dir": 2}}
  -> {"called": false, "result": {"content": [{"text": "Input validation error: 'repo_path' is a required property", "type": "text"}], "isError": true}}
"###;

fn validation_schemas() -> Vec<(&'static str, Value)> {
    vec![
        (
            "close_session",
            json!({"type": "object", "properties": {"session_id": {"type": "string", "description": "Session ID to close"}}, "required": ["session_id"]}),
        ),
        (
            "analyze_repo",
            json!({"type": "object", "properties": {
            "repo_path": {"type": "string"}, "output_dir": {"type": "string"}, "include_patterns": {"type": "string"},
            "exclude_patterns": {"type": "string"}, "use_gitignore": {"type": "boolean", "default": true}}, "required": ["repo_path"]}),
        ),
        (
            "read_code_components",
            json!({"type": "object", "properties": {
            "session_id": {"type": "string"}, "component_ids": {"type": "array", "items": {"type": "string"}}}, "required": ["session_id", "component_ids"]}),
        ),
        (
            "edit_doc_file",
            json!({"type": "object", "properties": {
            "session_id": {"type": "string"}, "filename": {"type": "string"}, "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]},
            "old_str": {"type": "string"}, "new_str": {"type": "string"}, "insert_line": {"type": "integer"}}, "required": ["session_id", "filename", "command"]}),
        ),
        (
            "save_module_tree",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "module_tree": {"type": "object"}}, "required": ["session_id", "module_tree"]}),
        ),
        (
            "get_prompt",
            json!({"type": "object", "properties": {
            "prompt_type": {"type": "string", "enum": ["cluster", "system_complex", "system_leaf", "user", "overview_module", "overview_repo"]},
            "variables": {"type": "object"}}, "required": ["prompt_type"]}),
        ),
        (
            "generate_docs",
            json!({"type": "object", "properties": {
            "repo_path": {"type": "string"}, "output_dir": {"type": "string", "default": "docs"},
            "doc_type": {"type": "string", "enum": ["api", "architecture", "user-guide", "developer"]},
            "use_gitignore": {"type": "boolean", "default": true}}, "required": ["repo_path"]}),
        ),
    ]
}

struct ValidationTools {
    called: Arc<AtomicBool>,
}

impl ToolHandler for ValidationTools {
    fn list_tools(&self) -> Vec<Tool> {
        validation_schemas()
            .into_iter()
            .map(|(n, s)| Tool::new(n, n, s))
            .collect()
    }

    async fn call_tool(
        &self,
        _name: &str,
        _arguments: Map<String, Value>,
        _ctx: Context,
    ) -> Result<Vec<TextContent>, String> {
        self.called.store(true, Ordering::SeqCst);
        Ok(vec![TextContent::new("handler ran")])
    }
}

/// `{**EDIT, key: value}`.
fn edit(key: &str, value: Value) -> Value {
    let mut m = json!({"session_id": "s", "filename": "a.md", "command": "insert"});
    m[key] = value;
    m
}

fn validation_cases() -> Vec<(&'static str, Value)> {
    vec![
        // --- valid: the handler runs
        ("close_session", json!({"session_id": "abc"})),
        (
            "close_session",
            json!({"session_id": "abc", "not_in_schema": [1, 2]}),
        ),
        ("close_session", json!({"session_id": ""})),
        ("analyze_repo", json!({"repo_path": "/r"})),
        (
            "analyze_repo",
            json!({"repo_path": "/r", "use_gitignore": false}),
        ),
        ("generate_docs", json!({"repo_path": "/r"})),
        ("edit_doc_file", edit("insert_line", json!(0))),
        ("edit_doc_file", edit("insert_line", json!(-4))),
        ("edit_doc_file", edit("insert_line", json!(3.0))),
        (
            "edit_doc_file",
            edit("insert_line", json!(12345678901234567890u64)),
        ),
        (
            "read_code_components",
            json!({"session_id": "s", "component_ids": []}),
        ),
        (
            "save_module_tree",
            json!({"session_id": "s", "module_tree": {}}),
        ),
        (
            "get_prompt",
            json!({"prompt_type": "user", "variables": {"module_name": "core", "n": 1}}),
        ),
        ("no_such_tool", json!({"anything": 1})),
        // --- required
        ("close_session", Value::Null),
        ("close_session", json!({})),
        ("edit_doc_file", json!({})),
        ("edit_doc_file", json!({"filename": "a.md"})),
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "a.md"}),
        ),
        ("read_code_components", json!({"component_ids": ["a"]})),
        ("save_module_tree", json!({"module_tree": {}})),
        // --- type
        ("close_session", json!({"session_id": 5})),
        ("close_session", json!({"session_id": 5.5})),
        ("close_session", json!({"session_id": -1e100})),
        ("close_session", json!({"session_id": null})),
        ("close_session", json!({"session_id": true})),
        ("close_session", json!({"session_id": false})),
        (
            "close_session",
            json!({"session_id": ["a", 1, null, true, 2.5]}),
        ),
        (
            "close_session",
            json!({"session_id": {"a": {"b": [1, "x"]}, "c": null}}),
        ),
        ("close_session", json!({"session_id": {}})),
        ("close_session", json!({"session_id": []})),
        (
            "analyze_repo",
            json!({"repo_path": "/r", "use_gitignore": "yes"}),
        ),
        (
            "analyze_repo",
            json!({"repo_path": "/r", "use_gitignore": 1}),
        ),
        (
            "analyze_repo",
            json!({"repo_path": "/r", "use_gitignore": 0}),
        ),
        (
            "analyze_repo",
            json!({"repo_path": "/r", "use_gitignore": null}),
        ),
        ("edit_doc_file", edit("insert_line", json!("3"))),
        ("edit_doc_file", edit("insert_line", json!(3.5))),
        ("edit_doc_file", edit("insert_line", json!(true))),
        ("edit_doc_file", edit("insert_line", Value::Null)),
        (
            "read_code_components",
            json!({"session_id": "s", "component_ids": "a.py::A"}),
        ),
        (
            "read_code_components",
            json!({"session_id": "s", "component_ids": {"a": 1}}),
        ),
        (
            "save_module_tree",
            json!({"session_id": "s", "module_tree": ["x"]}),
        ),
        (
            "save_module_tree",
            json!({"session_id": "s", "module_tree": "{}"}),
        ),
        (
            "save_module_tree",
            json!({"session_id": "s", "module_tree": null}),
        ),
        // --- how a wrong value is written in the message (Python repr)
        ("close_session", json!({"session_id": ["it's"]})),
        ("close_session", json!({"session_id": ["say \"hi\""]})),
        ("close_session", json!({"session_id": ["both ' and \""]})),
        (
            "close_session",
            json!({"session_id": ["line\nbreak\ttab\\slash"]}),
        ),
        (
            "close_session",
            json!({"session_id": ["\u{fc}n\u{ef}code \u{2713} \u{65e5}\u{672c} \u{1f600}"]}),
        ),
        (
            "close_session",
            json!({"session_id": ["\x00\x1f\x7f\u{a0}\u{200b}"]}),
        ),
        (
            "close_session",
            json!({"session_id": [0.1, 1e16, 1e-7, 100.0, -0.0, 1e22]}),
        ),
        // --- enum
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "a.md", "command": "delete"}),
        ),
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "a.md", "command": ""}),
        ),
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "a.md", "command": "Insert"}),
        ),
        ("get_prompt", json!({"prompt_type": "nope"})),
        (
            "generate_docs",
            json!({"repo_path": "/r", "doc_type": "tutorial"}),
        ),
        // --- two errors on one value: `type` comes before `enum` in the schema
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "a.md", "command": 7}),
        ),
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "a.md", "command": null}),
        ),
        // --- items
        (
            "read_code_components",
            json!({"session_id": "s", "component_ids": ["a.py::A", 3]}),
        ),
        (
            "read_code_components",
            json!({"session_id": "s", "component_ids": [null, 3, "ok", false]}),
        ),
        (
            "read_code_components",
            json!({"session_id": "s", "component_ids": [["nested"]]}),
        ),
        // --- several errors: which one is reported
        ("edit_doc_file", json!({"command": 7})),
        (
            "edit_doc_file",
            json!({"session_id": 1, "filename": 2, "command": "insert"}),
        ),
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": 2, "command": 3}),
        ),
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "f", "command": 3, "old_str": 4, "new_str": 5, "insert_line": "x"}),
        ),
        (
            "edit_doc_file",
            json!({"session_id": "s", "filename": "f", "command": "insert", "insert_line": "x", "old_str": 4}),
        ),
        (
            "read_code_components",
            json!({"session_id": 1, "component_ids": [2]}),
        ),
        ("read_code_components", json!({"component_ids": [2]})),
        (
            "analyze_repo",
            json!({"repo_path": 1, "output_dir": 2, "include_patterns": 3, "exclude_patterns": 4, "use_gitignore": 5}),
        ),
        ("analyze_repo", json!({"output_dir": 2})),
    ]
}

#[test]
fn input_validation() {
    let called = Arc::new(AtomicBool::new(false));
    let server = Server::new(
        "codewiki",
        ValidationTools {
            called: called.clone(),
        },
    );
    let capture = codewiki::py::logging::capture();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let mut printed = Vec::new();
    for (name, arguments) in validation_cases() {
        called.store(false, Ordering::SeqCst);
        let args = arguments.as_object().cloned();
        let res = runtime.block_on(server.call_tool(name, args, Context::detached()));
        let content: Vec<Value> = res
            .content
            .iter()
            .map(|t| json!({"type": "text", "text": t.text}))
            .collect();
        printed.push(dumps_u(&json!({"tool": name, "arguments": arguments})));
        printed.push(format!("  -> {}", dumps(
            &json!({"called": called.load(Ordering::SeqCst), "result": {"content": content, "isError": res.is_error}}),
            &DumpOptions::default().sorted().unicode(),
        )));
    }
    compare_lines(
        "input_validation",
        RECORDED_INPUT_VALIDATION,
        &printed,
        &|w, g| w == g,
    );
    // stderr of the probe: the library's one warning, for the tool that is not listed
    let warnings: Vec<String> = capture
        .records()
        .iter()
        .filter(|r| r.levelname == "WARNING")
        .map(|r| r.message.clone())
        .collect();
    let recorded_stderr = r###"Tool 'no_such_tool' not listed, no validation will be performed
"###;
    let want: Vec<String> = recorded_stderr.lines().map(str::to_string).collect();
    assert_eq!(
        warnings, want,
        "input_validation: the warnings (the probe's stderr)"
    );
}

// =====================================================================================================
// types_dump.py

const RECORDED_TYPES_DUMP: &str = r###"LATEST_PROTOCOL_VERSION: "2025-11-25"
SUPPORTED_PROTOCOL_VERSIONS: ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"]
error codes: {"PARSE_ERROR": -32700, "INVALID_REQUEST": -32600, "METHOD_NOT_FOUND": -32601, "INVALID_PARAMS": -32602, "INTERNAL_ERROR": -32603}
init options, no handler: {"server_name": "codewiki", "server_version": "1.30.0", "capabilities": {"experimental": {}}}
init options, list_tools + call_tool: {"server_name": "codewiki", "server_version": "1.30.0", "capabilities": {"experimental": {}, "tools": {"listChanged": false}}}
server.name: "codewiki"
server.version: null
server.instructions: null
Tool wire: {"name": "analyze_repo", "description": "Analyze a code repository's structure — ünïcode ✓", "inputSchema": {"type": "object", "properties": {"repo_path": {"type": "string", "description": "Absolute path to the repository to analyze"}, "use_gitignore": {"type": "boolean", "description": "Apply Git ignore rules before analysis (default: true)", "default": true}, "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]}, "insert_line": {"type": "integer"}, "component_ids": {"type": "array", "items": {"type": "string"}}, "module_tree": {"type": "object"}}, "required": ["repo_path"]}}
Tool line: {"name":"analyze_repo","description":"Analyze a code repository's structure — ünïcode ✓","inputSchema":{"type":"object","properties":{"repo_path":{"type":"string","description":"Absolute path to the repository to analyze"},"use_gitignore":{"type":"boolean","description":"Apply Git ignore rules before analysis (default: true)","default":true},"command":{"type":"string","enum":["str_replace","insert","undo"]},"insert_line":{"type":"integer"},"component_ids":{"type":"array","items":{"type":"string"}},"module_tree":{"type":"object"}},"required":["repo_path"]}}
Tool fields set: ["description", "inputSchema", "name"]
Tool all fields: {"name": "analyze_repo", "title": null, "description": "Analyze a code repository's structure — ünïcode ✓", "inputSchema": {"type": "object", "properties": {"repo_path": {"type": "string", "description": "Absolute path to the repository to analyze"}, "use_gitignore": {"type": "boolean", "description": "Apply Git ignore rules before analysis (default: true)", "default": true}, "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]}, "insert_line": {"type": "integer"}, "component_ids": {"type": "array", "items": {"type": "string"}}, "module_tree": {"type": "object"}}, "required": ["repo_path"]}, "outputSchema": null, "icons": null, "annotations": null, "_meta": null, "execution": null}
ListToolsResult wire: {"tools": [{"name": "analyze_repo", "description": "Analyze a code repository's structure — ünïcode ✓", "inputSchema": {"type": "object", "properties": {"repo_path": {"type": "string", "description": "Absolute path to the repository to analyze"}, "use_gitignore": {"type": "boolean", "description": "Apply Git ignore rules before analysis (default: true)", "default": true}, "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]}, "insert_line": {"type": "integer"}, "component_ids": {"type": "array", "items": {"type": "string"}}, "module_tree": {"type": "object"}}, "required": ["repo_path"]}}, {"name": "t2", "inputSchema": {"type": "object"}}]}
TextContent wire: {"type": "text", "text": "{\"status\": \"closed\", \"session_id\": \"abc\"}"}
TextContent line: {"type":"text","text":"{\"status\": \"closed\", \"session_id\": \"abc\"}"}
TextContent wire: {"type": "text", "text": ""}
TextContent line: {"type":"text","text":""}
TextContent wire: {"type": "text", "text": "multi\nline\ttab"}
TextContent line: {"type":"text","text":"multi\nline\ttab"}
TextContent wire: {"type": "text", "text": "quote \" backslash \\"}
TextContent line: {"type":"text","text":"quote \" backslash \\"}
TextContent wire: {"type": "text", "text": "ünïcode ✓ 😀"}
TextContent line: {"type":"text","text":"ünïcode ✓ 😀"}
CallToolResult ok: {"content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}], "isError": false}
CallToolResult empty: {"content": [], "isError": false}
CallToolResult error: {"content": [{"type": "text", "text": "boom"}], "isError": true}
response line: {"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}],"isError":false}}
error line: {"jsonrpc":"2.0","id":"x","error":{"code":-32601,"message":"Method not found"}}
"###;

fn analyze_tool() -> Tool {
    Tool::new(
        "analyze_repo",
        "Analyze a code repository's structure \u{2014} \u{fc}n\u{ef}code \u{2713}",
        json!({
            "type": "object",
            "properties": {
                "repo_path": {"type": "string", "description": "Absolute path to the repository to analyze"},
                "use_gitignore": {"type": "boolean", "description": "Apply Git ignore rules before analysis (default: true)", "default": true},
                "command": {"type": "string", "enum": ["str_replace", "insert", "undo"]},
                "insert_line": {"type": "integer"},
                "component_ids": {"type": "array", "items": {"type": "string"}},
                "module_tree": {"type": "object"},
            },
            "required": ["repo_path"],
        }),
    )
}

/// Lists the one tool; `texts` answers the texts of its arguments, `fail` fails with its text (both are
/// not listed, so their arguments are not checked).
struct TypeTools;

impl ToolHandler for TypeTools {
    fn list_tools(&self) -> Vec<Tool> {
        vec![analyze_tool()]
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        _ctx: Context,
    ) -> Result<Vec<TextContent>, String> {
        let texts: Vec<String> = arguments
            .get("texts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if name == "fail" {
            return Err(texts.join(""));
        }
        Ok(texts.into_iter().map(TextContent::new).collect())
    }
}

/// What the Python script prints that the facade has nothing for, left out of the recorded text:
/// - the error codes PARSE_ERROR, INVALID_REQUEST and INTERNAL_ERROR: constants of the Python module that
///   the server never sends (a bad line gets a notification, spec); the two it sends are read off the wire;
/// - "init options, no handler": a facade `Server` always has its two functions (`ToolHandler`);
/// - `server.version`, `server.instructions`, "Tool fields set", "Tool all fields": pydantic's and the
///   Python class's own fields; the facade's `Server::new` takes neither, and the wire shows only what
///   the other lines show;
/// - in "ListToolsResult wire", the tool `t2` built with no description: the facade's `Tool` always has
///   one (CodeWiki writes one for every tool).
fn project_types(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let (label, rest) = line.split_once(": ").unwrap_or((line, ""));
        match label {
            "init options, no handler"
            | "server.version"
            | "server.instructions"
            | "Tool fields set"
            | "Tool all fields" => continue,
            "error codes" => {
                let v: Value = serde_json::from_str(rest).expect("JSON");
                let kept = json!({"METHOD_NOT_FOUND": v["METHOD_NOT_FOUND"], "INVALID_PARAMS": v["INVALID_PARAMS"]});
                out.push_str(&format!("error codes: {}\n", dumps_u(&kept)));
            }
            "ListToolsResult wire" => {
                let mut v: Value = serde_json::from_str(rest).expect("JSON");
                if let Some(Value::Array(tools)) = v.get_mut("tools") {
                    tools.retain(|t| t["name"] != json!("t2"));
                }
                out.push_str(&format!("ListToolsResult wire: {}\n", dumps_u(&v)));
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// One request, its one answer line.
async fn ask(client: &mut Client, request: Value) -> String {
    client.send(&dumps_py(&request)).await;
    client.next_line().await.unwrap_or_default()
}

#[test]
fn types_dump() {
    let server = Server::new("codewiki", TypeTools);
    let opts = server.create_initialization_options();
    let name = server.name().to_string();
    let lines = run(async move {
        let mut client = Client::start(server);
        let _ = ask(&mut client, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0.0.1"}}})).await;
        let mut out: Vec<String> = Vec::new();
        out.push(
            ask(
                &mut client,
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            )
            .await,
        );
        out.push(
            ask(
                &mut client,
                json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}),
            )
            .await,
        );
        out.push(
            ask(
                &mut client,
                json!({"jsonrpc": "2.0", "id": 4, "method": "no/such/method"}),
            )
            .await,
        );
        for text in [
            "{\"status\": \"closed\", \"session_id\": \"abc\"}",
            "",
            "multi\nline\ttab",
            "quote \" backslash \\",
            "\u{fc}n\u{ef}code \u{2713} \u{1f600}",
        ] {
            out.push(ask(&mut client, json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "texts", "arguments": {"texts": [text]}}})).await);
        }
        out.push(ask(&mut client, json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "texts", "arguments": {"texts": ["a", "b"]}}})).await);
        out.push(ask(&mut client, json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "texts", "arguments": {"texts": []}}})).await);
        out.push(ask(&mut client, json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "fail", "arguments": {"texts": ["boom"]}}})).await);
        out.push(
            ask(
                &mut client,
                json!({"jsonrpc": "2.0", "id": "x", "method": "resources/list"}),
            )
            .await,
        );
        drop(client.finish().await);
        out
    });
    let parse = |l: &str| -> Value {
        serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON ({e}): {l}"))
    };
    let tools_line = parse(&lines[0]);
    let tool = tools_line["result"]["tools"][0].clone();
    let mut out = String::new();
    let show = |out: &mut String, label: &str, v: &Value| {
        out.push_str(&format!("{label}: {}\n", dumps_u(v)))
    };
    show(
        &mut out,
        "LATEST_PROTOCOL_VERSION",
        &json!(LATEST_PROTOCOL_VERSION),
    );
    show(
        &mut out,
        "SUPPORTED_PROTOCOL_VERSIONS",
        &json!(SUPPORTED_PROTOCOL_VERSIONS),
    );
    show(
        &mut out,
        "error codes",
        &json!({"METHOD_NOT_FOUND": parse(&lines[1])["error"]["code"], "INVALID_PARAMS": parse(&lines[2])["error"]["code"]}),
    );
    show(
        &mut out,
        "init options, list_tools + call_tool",
        &json!({"server_name": opts.server_name, "server_version": opts.server_version, "capabilities": opts.capabilities}),
    );
    show(&mut out, "server.name", &json!(name));
    show(&mut out, "Tool wire", &tool);
    out.push_str(&format!("Tool line: {}\n", tool));
    show(&mut out, "ListToolsResult wire", &tools_line["result"]);
    for line in &lines[3..8] {
        let block = parse(line)["result"]["content"][0].clone();
        show(&mut out, "TextContent wire", &block);
        out.push_str(&format!("TextContent line: {}\n", block));
    }
    show(&mut out, "CallToolResult ok", &parse(&lines[8])["result"]);
    show(
        &mut out,
        "CallToolResult empty",
        &parse(&lines[9])["result"],
    );
    show(
        &mut out,
        "CallToolResult error",
        &parse(&lines[10])["result"],
    );
    out.push_str(&format!("response line: {}\n", lines[8]));
    out.push_str(&format!("error line: {}\n", lines[11]));
    let want = project_types(RECORDED_TYPES_DUMP);
    let (wl, gl): (Vec<&str>, Vec<&str>) = (want.lines().collect(), out.lines().collect());
    let mut failures = Vec::new();
    if wl.len() != gl.len() {
        failures.push(format!("{} lines recorded, {} printed", wl.len(), gl.len()));
    }
    for (i, w) in wl.iter().enumerate() {
        let g = gl.get(i).copied().unwrap_or("<none>");
        if *w != g {
            failures.push(format!("line {}\n  expected: {w}\n  actual:   {g}", i + 1));
        }
    }
    assert!(
        failures.is_empty(),
        "types_dump: {} difference(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
