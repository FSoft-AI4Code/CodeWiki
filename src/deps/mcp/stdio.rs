//! The line transport of the MCP server: one JSON-RPC message per line.
//!
//! rmcp reads and answers the lines, joined to the real streams with two in-memory pipes. In front of
//! it a line reader answers what the Python session answers in other words than rmcp (or that rmcp
//! answers before the service is asked): a line that is no JSON-RPC message, a request before
//! `initialize`, an `initialize` with params of the wrong shape, a `tools/list` cursor that is no
//! string, a cancelled call. Behind it a pump passes rmcp's lines on, one answer per request. One
//! writer writes every line to the output.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use rmcp::ServiceExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{McpError, Server, ToolHandler};
use crate::py::exceptions::{AnyError, OsError};
use crate::py::text::{decode_utf8, Errors};

/// Room of each in-memory pipe between the line reader, rmcp and the pump.
const PIPE_SIZE: usize = 1 << 16;

/// `await server.run(read_stream, write_stream, options)` on any pair of byte streams.
/// `Ok(())` when `reader` ends; `Err`: a write failed, or rmcp's own task failed.
pub async fn serve<H, R, W>(server: Server<H>, reader: R, writer: W) -> Result<(), AnyError>
where
    H: ToolHandler,
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
    W: tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let (chunks, chunks_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let feeder = tokio::spawn(async move {
        let mut input = BufReader::new(reader);
        loop {
            let mut chunk = Vec::new();
            match input.read_until(b'\n', &mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if chunks.send(chunk).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let result = serve_chunks(server, chunks_rx, writer).await;
    feeder.abort();
    result
}

/// `async with stdio_server() as (read, write): await server.run(read, write, options)`.
pub async fn run_stdio<H: ToolHandler>(server: Server<H>) -> Result<(), AnyError> {
    let (chunks, chunks_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    // a thread of its own reads stdin: a blocked read must not hold up the end of the runtime
    crate::rt::spawn_thread(move || {
        use std::io::BufRead;
        let mut stdin = std::io::stdin().lock();
        loop {
            let mut chunk = Vec::new();
            match stdin.read_until(b'\n', &mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if chunks.send(chunk).is_err() {
                        break;
                    }
                }
            }
        }
    });
    serve_chunks(server, chunks_rx, tokio::io::stdout()).await
}

/// What the reader and the pump share.
#[derive(Default)]
struct Shared {
    /// The requests rmcp was given and has not answered: the id as its JSON text, a count per id.
    in_flight: HashMap<String, usize>,
    /// The input ended: from now on nothing more is written.
    ended: bool,
}

impl Shared {
    fn add(&mut self, key: String) {
        *self.in_flight.entry(key).or_insert(0) += 1;
    }

    /// Takes one request with this id out of the table; false when there is none.
    fn take(&mut self, key: &str) -> bool {
        match self.in_flight.get_mut(key) {
            Some(count) if *count > 1 => {
                *count -= 1;
                true
            }
            Some(_) => {
                self.in_flight.remove(key);
                true
            }
            None => false,
        }
    }
}

/// A poisoned lock still holds a usable table.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The notification the Python session writes for a line that is no JSON-RPC message.
fn internal_server_error() -> Value {
    json!({
        "method": "notifications/message",
        "params": {"level": "error", "logger": "mcp.server.exception_handler", "data": "Internal Server Error"},
        "jsonrpc": "2.0",
    })
}

/// The answer to a request the Python session refuses before its handler is asked.
fn invalid_request_parameters(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "Invalid request parameters", "data": ""}})
}

/// The answer the Python session writes at once for a call the client cancelled.
fn request_cancelled(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": 0, "message": "Request cancelled"}})
}

/// What the reader does with one input line.
enum Action {
    /// Hand the line to rmcp (`text`, which may differ from the line read). `id`: the request's id;
    /// `initialize`: a good `initialize`.
    Forward {
        text: String,
        id: Option<Value>,
        initialize: bool,
        message: serde_json::Map<String, Value>,
    },
    /// Write this line; rmcp does not see the input line.
    Reply(Value),
    /// Nothing is written.
    Drop,
}

/// Whether the params of an `initialize` have the fields the Python session requires.
fn good_initialize(params: Option<&Value>) -> bool {
    let Some(params) = params.and_then(Value::as_object) else {
        return false;
    };
    let version_ok = params
        .get("protocolVersion")
        .is_some_and(|v| v.is_string() || v.is_i64() || v.is_u64());
    let client_ok = params
        .get("clientInfo")
        .and_then(Value::as_object)
        .is_some_and(|client| {
            client.get("name").is_some_and(Value::is_string)
                && client.get("version").is_some_and(Value::is_string)
        });
    version_ok && params.get("capabilities").is_some_and(Value::is_object) && client_ok
}

/// The `initialize` line as rmcp can read it: a protocol version written as a number (Python takes
/// `str | int`) is handed on as its text, which no supported version equals.
fn initialize_text(line: &str, message: &serde_json::Map<String, Value>) -> String {
    let version = message.get("params").and_then(|p| p.get("protocolVersion"));
    match version {
        Some(Value::Number(n)) => {
            let mut message = message.clone();
            if let Some(Value::Object(params)) = message.get_mut("params") {
                params.insert("protocolVersion".to_string(), Value::String(n.to_string()));
            }
            Value::Object(message).to_string()
        }
        _ => line.to_string(),
    }
}

/// What the Python session does with one line, before its handlers are asked.
fn classify(line: &str, initialized: bool) -> Action {
    let Ok(Value::Object(message)) = serde_json::from_str::<Value>(line) else {
        return Action::Reply(internal_server_error());
    };
    let Some(method) = message
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Action::Reply(internal_server_error());
    };
    let params_ok = matches!(
        message.get("params"),
        None | Some(Value::Null) | Some(Value::Object(_))
    );
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || !params_ok {
        return Action::Reply(internal_server_error());
    }
    let id = match message.get("id") {
        None => {
            return Action::Forward {
                text: line.to_string(),
                id: None,
                initialize: false,
                message,
            };
        }
        Some(id) if id.is_string() || id.is_i64() || id.is_u64() => id.clone(),
        Some(_) => return Action::Drop,
    };
    let params = message.get("params");
    match method.as_str() {
        "initialize" if good_initialize(params) => {
            let text = initialize_text(line, &message);
            Action::Forward {
                text,
                id: Some(id),
                initialize: true,
                message,
            }
        }
        "initialize" => Action::Reply(invalid_request_parameters(&id)),
        "ping" => Action::Forward {
            text: line.to_string(),
            id: Some(id),
            initialize: false,
            message,
        },
        _ if !initialized => Action::Reply(invalid_request_parameters(&id)),
        // rmcp reads a cursor of any type; the Python session takes a string or nothing
        "tools/list"
            if params
                .and_then(|p| p.get("cursor"))
                .is_some_and(|cursor| !cursor.is_string() && !cursor.is_null()) =>
        {
            Action::Reply(invalid_request_parameters(&id))
        }
        _ => Action::Forward {
            text: line.to_string(),
            id: Some(id),
            initialize: false,
            message,
        },
    }
}

/// The reader's side: takes input lines, answers some itself, hands the rest to rmcp.
struct LineReader {
    initialized: bool,
    shared: Arc<Mutex<Shared>>,
    out: mpsc::UnboundedSender<String>,
    to_rmcp: DuplexStream,
}

impl LineReader {
    /// One chunk of input: bytes up to and with a `\n`, or the last bytes before the end. Decoded as
    /// Python reads stdin (UTF-8, errors="replace", universal newlines: `\r\n`, `\r` and `\n` end a line).
    async fn take_chunk(&mut self, bytes: &[u8]) {
        let text = decode_utf8(bytes, Errors::Replace)
            .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned());
        let body = text.strip_suffix('\n').unwrap_or(&text);
        let body = body.strip_suffix('\r').unwrap_or(body);
        for line in body.split('\r') {
            self.take_line(line).await;
        }
    }

    async fn take_line(&mut self, line: &str) {
        match classify(line, self.initialized) {
            Action::Reply(value) => {
                let _ = self.out.send(value.to_string());
            }
            Action::Drop => {}
            Action::Forward {
                text,
                id,
                initialize,
                message,
            } => {
                self.initialized |= initialize;
                {
                    let mut shared = lock(&self.shared);
                    match &id {
                        Some(id) => shared.add(id.to_string()),
                        None => self.answer_cancel(&mut shared, &message),
                    }
                }
                let mut bytes = text.into_bytes();
                bytes.push(b'\n');
                // rmcp gone: the line has no one to answer it, as after a failed session
                let _ = self.to_rmcp.write_all(&bytes).await;
            }
        }
    }

    /// `notifications/cancelled` for a request in flight: its answer "Request cancelled" is written at
    /// once, and the request leaves the table (what rmcp still writes for it is dropped).
    fn answer_cancel(&self, shared: &mut Shared, message: &serde_json::Map<String, Value>) {
        if message.get("method").and_then(Value::as_str) != Some("notifications/cancelled") {
            return;
        }
        let Some(request_id) = message.get("params").and_then(|p| p.get("requestId")) else {
            return;
        };
        let key = request_id.to_string();
        if shared.in_flight.remove(&key).is_some() {
            let _ = self.out.send(request_cancelled(request_id).to_string());
        }
    }
}

/// The pump: passes on the lines rmcp writes. An answer is passed on only for a request in flight
/// (one answer per request); nothing is passed on after the end of input.
async fn pump(
    from_rmcp: DuplexStream,
    shared: Arc<Mutex<Shared>>,
    out: mpsc::UnboundedSender<String>,
) {
    let mut lines = BufReader::new(from_rmcp).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message = serde_json::from_str::<Value>(&line).ok();
        let mut state = lock(&shared);
        if state.ended {
            break;
        }
        let is_answer = message
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|m| !m.contains_key("method"));
        if is_answer {
            let key = message
                .as_ref()
                .and_then(|m| m.get("id"))
                .map(Value::to_string);
            if !key.is_some_and(|key| state.take(&key)) {
                continue;
            }
        }
        let _ = out.send(line);
    }
}

/// The one writer: each line and `\n` in one write, then a flush.
async fn write_lines<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut lines: mpsc::UnboundedReceiver<String>,
) -> std::io::Result<()> {
    while let Some(line) = lines.recv().await {
        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        writer.write_all(&bytes).await?;
        writer.flush().await?;
    }
    Ok(())
}

/// rmcp's cancel switch of the running session, once `initialize` was answered.
type CancelSlot = Arc<Mutex<Option<rmcp::service::RunningServiceCancellationToken>>>;

/// rmcp's session on the two pipes, until it is cancelled. `Err`: the session failed (rmcp's text).
async fn run_rmcp<H: ToolHandler>(
    server: Server<H>,
    reads: DuplexStream,
    writes: DuplexStream,
    slot: CancelSlot,
) -> Result<(), String> {
    let running = server
        .serve((reads, writes))
        .await
        .map_err(|e| e.to_string())?;
    *lock(&slot) = Some(running.cancellation_token());
    running
        .waiting()
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Aborts a task and waits until it is gone.
async fn stop<T>(task: JoinHandle<T>) {
    task.abort();
    let _ = task.await;
}

/// `server.run(..)` on input chunks and an output stream.
async fn serve_chunks<H, W>(
    server: Server<H>,
    mut chunks: mpsc::UnboundedReceiver<Vec<u8>>,
    writer: W,
) -> Result<(), AnyError>
where
    H: ToolHandler,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let (to_rmcp, rmcp_reads) = tokio::io::duplex(PIPE_SIZE);
    let (rmcp_writes, from_rmcp) = tokio::io::duplex(PIPE_SIZE);
    let (out, out_rx) = mpsc::unbounded_channel::<String>();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let slot: CancelSlot = Arc::new(Mutex::new(None));

    let mut writer_task = tokio::spawn(write_lines(writer, out_rx));
    let pump_task = tokio::spawn(pump(from_rmcp, shared.clone(), out.clone()));
    let mut rmcp_task = tokio::spawn(run_rmcp(server, rmcp_reads, rmcp_writes, slot.clone()));
    let mut reader = LineReader {
        initialized: false,
        shared: shared.clone(),
        out,
        to_rmcp,
    };

    let mut rmcp_running = true;
    let mut written: Option<std::io::Result<()>> = None;
    let outcome: Result<(), AnyError> = loop {
        tokio::select! {
            chunk = chunks.recv() => match chunk {
                Some(bytes) => reader.take_chunk(&bytes).await,
                None => break Ok(()),
            },
            done = &mut rmcp_task, if rmcp_running => {
                rmcp_running = false;
                if let Ok(Err(message)) = done {
                    break Err(McpError { message }.into());
                }
            }
            result = &mut writer_task => {
                let result = result.unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                written = Some(result);
                break Ok(());
            }
        }
    };

    // the end: nothing more is written; the calls still running are dropped, rmcp is not waited for
    lock(&shared).ended = true;
    let token = lock(&slot).take();
    if let Some(token) = token {
        token.cancel();
    }
    if rmcp_running {
        stop(rmcp_task).await;
    }
    stop(pump_task).await;
    drop(reader);

    let written = match written {
        Some(result) => result,
        None => writer_task
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string()))),
    };
    if let Err(e) = written {
        return Err(OsError::from_io(&e, None).into());
    }
    outcome
}
