//! Probe tests of the facade `codewiki::deps::pydantic_ai` (the Python library `pydantic-ai` 1.107.7).
//!
//! One test per probe recorded on the Python package `pydantic-ai`. Each test runs the probe's cases through the
//! facade's public API, prints them as the probe prints them (`## <title>` and `json.dumps(.., indent=1,
//! sort_keys=True)`, the probe's masks for tool call ids, times and ports) and compares the sections with
//! the probe's output.
//!
//! The expected text: `recorded.json` keeps only the last 20000 characters of four of the probes. The probes were run
//! again on the old library; the runs end with the recorded text exactly and
//! give the same text every time. That whole output is the expected text below.
//!
//! No network: the OpenAI wire goes to a local listener on 127.0.0.1 (`OpenAIProvider` base URL), the
//! Gemini wire to one too (`GOOGLE_GEMINI_BASE_URL` of the genai client); the pure functions of the
//! contract (`process_response`, `map_messages`, `request_body`, `google_request_body`) need none. The
//! waits of the retries go through the seams `SLEEP` (of this facade and of the genai facade): no waiting.
//!
//! What the facade cannot show is left out of the recorded side, and only that (`project_*`), as the
//! contract says (section 11 and the struct docs):
//! - the `cause` of an error (`raise .. from ..`): the facade's errors have no cause chain;
//! - the usage fields `input_audio_tokens`, `cache_audio_read_tokens`, `output_audio_tokens` (when 0):
//!   `RequestUsage` has no audio counts;
//! - `provider_details.timestamp` and `instructions` (null) of a message: "time stamps and run ids of
//!   messages are left out"; `ModelRequest` has no instructions;
//! - agent_loop `usage_is_a_method` (`callable(result.usage)`): a Python call shape; the facade's run
//!   result has the field `usage`, read the same way in every case;
//! - `system` of a model (`"openai"`, `"google"`, `"fallback:function,function"`): no such field;
//! - `kind`, `sequential`, `takes_ctx` of a tool definition: no such fields;
//! - OpenAI wire: the header names the contract says are not sent (`x-stainless-arch`, `-async`, `-lang`,
//!   `-os`, `-package-version`, `-runtime`, `-runtime-version`) and `connection` (httpx's keep-alive);
//!   of the client defaults the `_map_messages_parameters` (a Python signature) and the httpx `pool`
//!   time limit (the contract names the connect, read and write limits only).
//! The class tree of the errors (`bases`) is the library's, written here: the facade gives the class name.
//!
//! Two translations to note:
//! - a FunctionModel takes its name from the Python function (`function:model:`); a Rust closure has
//!   none, so the scripted models are given that name (`with_model_name`).
//! - agent_loop "shared Tool objects": in Python the shared Tool objects carry the budget of the first
//!   agent (3) into the later agent. The facade does not copy that quirk (contract section 11); the state
//!   the Python tools are in is written here as the tools' own budget, `Tool::max_retries = Some(3)`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use codewiki::deps::genai;
use codewiki::deps::pydantic_ai::{
    google_process_response, Agent, AgentError, AgentOptions, ErrorDetails, FallbackModel,
    FallbackOn, FunctionModel, GoogleModel, GoogleProvider, LocalBoxFuture, Model, ModelError,
    ModelMessage, ModelRequest, ModelRequestParameters, ModelRequestPart, ModelResponse,
    ModelResponsePart, ModelSettings, NoHooks, OpenAIChatModel, OpenAIProvider, RequestUsage,
    RetryContent, RetryPromptPart, RunContext, RunOptions, RunUsage, SystemPromptPart, TextPart,
    Tool, ToolCallArgs, ToolCallPart, ToolError, ToolReturnPart, UsageLimits, UserPromptPart,
    WrapperModel, OPENAI_CONNECT_TIMEOUT, OPENAI_MAX_RETRIES, OPENAI_READ_TIMEOUT, SLEEP,
};
use codewiki::llm::agent_tools::generate_sub_module_documentations::generate_sub_module_documentation_tool;
use codewiki::llm::agent_tools::read_code_components::read_code_components_tool;
use codewiki::llm::agent_tools::str_replace_editor::str_replace_editor_tool;
use codewiki::llm::agent_tools::tool_args::ArgReader;
use codewiki::py::env::{self as pyenv, EnvGuard};
use codewiki::py::exceptions::{downcast, AnyError, BuiltinError, PyException};
use codewiki::py::json::{dumps, loads, DumpOptions};
use regex::Regex;
use serde_json::{json, Map, Value};

type Dict = Map<String, Value>;

// =====================================================================================================
// Printing and comparing

/// The probes' MASKS.
fn mask(text: &str) -> String {
    static MASKS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let masks = MASKS.get_or_init(|| {
        vec![
            (Regex::new(r"pyd_ai_[0-9a-f]{32}").unwrap(), "pyd_ai_<id>"),
            (
                Regex::new(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?(Z|\+00:00)").unwrap(),
                "<time>",
            ),
            (
                Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
                    .unwrap(),
                "<uuid>",
            ),
            (Regex::new(r"127\.0\.0\.1:\d+").unwrap(), "127.0.0.1:<port>"),
        ]
    });
    let mut out = text.to_string();
    for (re, word) in masks {
        out = re.replace_all(&out, *word).into_owned();
    }
    out
}

/// What a probe printed: `## <title>` and the text under it.
#[derive(Default)]
struct Printed(Vec<(String, String)>);

impl Printed {
    /// `show(title, value)`: `json.dumps(value, indent=1, sort_keys=True)`, masked.
    fn show(&mut self, title: &str, value: &Value) {
        self.0.push((
            title.to_string(),
            mask(&dumps(value, &DumpOptions::indent(1).sorted())),
        ));
    }
    /// `show(title, value, sort=False)`.
    fn show_unsorted(&mut self, title: &str, value: &Value) {
        self.0.push((
            title.to_string(),
            mask(&dumps(value, &DumpOptions::indent(1))),
        ));
    }
}

fn sections(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            out.push((title.to_string(), String::new()));
        } else {
            let last = out.last_mut().expect("text before the first `## ` title");
            if !last.1.is_empty() {
                last.1.push('\n');
            }
            last.1.push_str(line);
        }
    }
    out
}

/// The first line where two texts differ, with a few lines around it.
fn first_difference(want: &str, got: &str) -> String {
    let w: Vec<&str> = want.lines().collect();
    let g: Vec<&str> = got.lines().collect();
    let i = (0..w.len().max(g.len()))
        .find(|&i| w.get(i) != g.get(i))
        .unwrap_or(0);
    let from = i.saturating_sub(3);
    let show = |lines: &[&str]| -> String {
        (from..(i + 4).min(lines.len()))
            .map(|k| format!("    {:>4} {}", k + 1, lines[k]))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "  first difference at line {}\n  expected:\n{}\n  actual:\n{}",
        i + 1,
        show(&w),
        show(&g)
    )
}

/// Compares section by section. A section that is one JSON value is read, `project`ed and written again
/// (`indent=1`, keys in the order read) on both sides; the recorded text is first checked to read back to
/// itself, so the writing hides nothing. Any other section is compared as text.
fn compare(probe: &str, recorded: &str, printed: &Printed, project: fn(&str, &mut Value)) {
    let expected = sections(recorded);
    let actual = &printed.0;
    let mut failures = Vec::new();
    if expected.len() != actual.len() {
        failures.push(format!(
            "{} sections recorded, {} printed",
            expected.len(),
            actual.len()
        ));
    }
    for (i, (title, body)) in expected.iter().enumerate() {
        let Some((got_title, got_body)) = actual.get(i) else {
            failures.push(format!("section {} `{title}`: not printed", i + 1));
            continue;
        };
        if got_title != title {
            failures.push(format!(
                "section {}: title `{got_title}`, recorded `{title}`",
                i + 1
            ));
            continue;
        }
        let (want, got) = match loads(body) {
            Ok(mut want) => {
                assert_eq!(
                    &dumps(&want, &DumpOptions::indent(1)),
                    body,
                    "{probe}: `{title}` does not read back to itself"
                );
                project(title, &mut want);
                let got = match loads(got_body) {
                    Ok(mut got) => {
                        project(title, &mut got);
                        dumps(&got, &DumpOptions::indent(1))
                    }
                    Err(_) => got_body.clone(),
                };
                (dumps(&want, &DumpOptions::indent(1)), got)
            }
            Err(_) => (body.clone(), got_body.clone()),
        };
        if want != got {
            failures.push(format!(
                "section {} `{title}`:\n{}",
                i + 1,
                first_difference(&want, &got)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{probe}: {} difference(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn no_projection(_: &str, _: &mut Value) {}

/// Walks a value and applies `f` to every object in it.
fn each_object(v: &mut Value, f: &mut dyn FnMut(&mut Dict)) {
    match v {
        Value::Object(m) => {
            f(m);
            for (_, x) in m.iter_mut() {
                each_object(x, f);
            }
        }
        Value::Array(a) => {
            for x in a.iter_mut() {
                each_object(x, f);
            }
        }
        _ => {}
    }
}

/// The projections every probe shares (see the top of the file).
fn project_common(v: &mut Value) {
    each_object(v, &mut |m| {
        // an error view: no `cause`
        if m.contains_key("bases") && m.contains_key("type") {
            m.shift_remove("cause");
            project_body_dump(m);
        }
        // a usage: no audio counts when they are 0
        if m.contains_key("cache_write_tokens") {
            for k in [
                "input_audio_tokens",
                "cache_audio_read_tokens",
                "output_audio_tokens",
            ] {
                if m.get(k) == Some(&json!(0)) {
                    m.shift_remove(k);
                }
            }
        }
        // `callable(result.usage)`: a Python call shape; the facade's run result has the field `usage`
        m.shift_remove("usage_is_a_method");
        // a message: no time stamp, no (null) instructions
        if m.get("kind") == Some(&json!("request")) && m.get("instructions") == Some(&Value::Null) {
            m.shift_remove("instructions");
        }
        if m.get("kind") == Some(&json!("response")) {
            if let Some(Value::Object(d)) = m.get_mut("provider_details") {
                d.shift_remove("timestamp");
            }
        }
    });
}

/// A ContentFilterError's body is a JSON dump (`indent=2`) of the answer; its time stamps and run ids are
/// left out ("Time stamps and run ids of messages are left out; so the body of a ContentFilterError ...
/// has the same message but not the same body text", contract section 11). The body and the `str`
/// (`<message>, body:\n<body>`) are written again without them.
fn project_body_dump(m: &mut Dict) {
    let (Some(Value::String(body)), Some(Value::String(message))) =
        (m.get("body"), m.get("message"))
    else {
        return;
    };
    let Ok(mut dump) = loads(body) else { return };
    let Value::Array(answers) = &mut dump else {
        return;
    };
    let str_before = format!("{message}, body:\n{body}");
    for answer in answers.iter_mut() {
        if let Value::Object(a) = answer {
            for k in ["timestamp", "run_id", "conversation_id"] {
                a.shift_remove(k);
            }
            if let Some(Value::Object(d)) = a.get_mut("provider_details") {
                d.shift_remove("timestamp");
            }
        }
    }
    let new_body = dumps(&dump, &DumpOptions::indent(2));
    if m.get("str") == Some(&json!(str_before)) {
        m.insert("str".into(), json!(format!("{message}, body:\n{new_body}")));
    }
    m.insert("body".into(), json!(new_body));
}

// =====================================================================================================
// The probes' world

/// No `OPENAI_*` / `GOOGLE_*` variable of the caller's environment.
fn clean_env() -> EnvGuard {
    let guard = pyenv::isolate();
    for (k, _) in pyenv::vars() {
        if k.starts_with("OPENAI_") || k.starts_with("GOOGLE_") || k.starts_with("GEMINI_") {
            pyenv::remove(&k);
        }
    }
    guard
}

fn obj(v: Value) -> Dict {
    match v {
        Value::Object(m) => m,
        other => panic!("not an object: {other}"),
    }
}

fn opt_str(v: &Option<String>) -> Value {
    v.as_ref().map(|s| json!(s)).unwrap_or(Value::Null)
}

/// `json.dumps(value)` as bytes.
fn py_bytes(value: &Value) -> Vec<u8> {
    dumps(value, &DumpOptions::default()).into_bytes()
}

// ---- the views of the probes

#[derive(Clone, Copy, PartialEq)]
enum View {
    AgentLoop,
    Fallback,
    Google,
    OpenAI,
}

/// `vars(usage)` of a RequestUsage (the facade's fields).
fn usage_vars(u: &RequestUsage) -> Value {
    json!({"input_tokens": u.input_tokens, "cache_write_tokens": u.cache_write_tokens,
           "cache_read_tokens": u.cache_read_tokens, "output_tokens": u.output_tokens,
           "details": Value::Object(u.details.iter().map(|(k, v)| (k.clone(), json!(v))).collect())})
}

/// The probes' `usage_view` of a RunUsage; `details` only where the probe prints it.
fn run_usage_view(u: &RunUsage, details: bool) -> Value {
    let mut m = obj(
        json!({"requests": u.requests, "tool_calls": u.tool_calls, "input_tokens": u.input_tokens,
        "output_tokens": u.output_tokens, "cache_read_tokens": u.cache_read_tokens,
        "cache_write_tokens": u.cache_write_tokens, "total_tokens": u.total_tokens()}),
    );
    if details {
        m.insert(
            "details".into(),
            Value::Object(
                u.details
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect(),
            ),
        );
    }
    Value::Object(m)
}

fn args_json(a: &ToolCallArgs) -> Value {
    match a {
        ToolCallArgs::Json(text) => json!(text),
        ToolCallArgs::Dict(d) => Value::Object(d.clone()),
    }
}

fn retry_content(c: &RetryContent) -> Value {
    match c {
        RetryContent::Text(t) => json!(t),
        RetryContent::Errors(errors) => {
            Value::Array(errors.iter().map(ErrorDetails::to_json).collect())
        }
    }
}

/// `part_view(p)`: the part kind and the attributes of the probe's list that are not None.
fn part_view(
    kind: &str,
    attrs: Vec<(&str, Option<Value>)>,
    view: View,
    model_response: Option<String>,
) -> Value {
    let keys: &[&str] = match view {
        View::AgentLoop | View::Fallback => &["content", "tool_name", "args", "tool_call_id"],
        View::Google => &[
            "content",
            "tool_name",
            "args",
            "tool_call_id",
            "id",
            "signature",
            "provider_name",
            "provider_details",
        ],
        View::OpenAI => &[
            "content",
            "tool_name",
            "args",
            "tool_call_id",
            "id",
            "signature",
            "provider_name",
        ],
    };
    let mut d = Dict::new();
    d.insert("kind".into(), json!(kind));
    for (k, v) in attrs {
        if let Some(v) = v.filter(|v| !v.is_null()) {
            if keys.contains(&k) {
                d.insert(k.to_string(), v);
            }
        }
    }
    if view == View::AgentLoop {
        if let Some(text) = model_response {
            d.insert("model_response".into(), json!(text));
        }
    }
    Value::Object(d)
}

fn request_part_view(p: &ModelRequestPart, view: View) -> Value {
    match p {
        ModelRequestPart::SystemPrompt(p) => part_view(
            "system-prompt",
            vec![("content", Some(json!(p.content)))],
            view,
            None,
        ),
        ModelRequestPart::UserPrompt(p) => part_view(
            "user-prompt",
            vec![("content", Some(json!(p.content)))],
            view,
            None,
        ),
        ModelRequestPart::ToolReturn(p) => part_view(
            "tool-return",
            vec![
                ("tool_name", Some(json!(p.tool_name))),
                ("content", Some(json!(p.content))),
                ("tool_call_id", Some(json!(p.tool_call_id))),
            ],
            view,
            None,
        ),
        ModelRequestPart::RetryPrompt(p) => part_view(
            "retry-prompt",
            vec![
                ("content", Some(retry_content(&p.content))),
                ("tool_name", p.tool_name.as_ref().map(|t| json!(t))),
                ("tool_call_id", Some(json!(p.tool_call_id))),
            ],
            view,
            Some(p.model_response()),
        ),
    }
}

fn response_part_view(p: &ModelResponsePart, view: View) -> Value {
    let details = |d: &Option<Dict>| d.as_ref().map(|d| Value::Object(d.clone()));
    match p {
        ModelResponsePart::Text(p) => part_view(
            "text",
            vec![
                ("content", Some(json!(p.content))),
                ("id", p.id.as_ref().map(|x| json!(x))),
                ("provider_name", p.provider_name.as_ref().map(|x| json!(x))),
                ("provider_details", details(&p.provider_details)),
            ],
            view,
            None,
        ),
        ModelResponsePart::Thinking(p) => part_view(
            "thinking",
            vec![
                ("content", Some(json!(p.content))),
                ("id", p.id.as_ref().map(|x| json!(x))),
                ("signature", p.signature.as_ref().map(|x| json!(x))),
                ("provider_name", p.provider_name.as_ref().map(|x| json!(x))),
                ("provider_details", details(&p.provider_details)),
            ],
            view,
            None,
        ),
        ModelResponsePart::ToolCall(p) => part_view(
            "tool-call",
            vec![
                ("tool_name", Some(json!(p.tool_name))),
                ("args", p.args.as_ref().map(args_json)),
                ("tool_call_id", Some(json!(p.tool_call_id))),
                ("id", p.id.as_ref().map(|x| json!(x))),
                ("provider_name", p.provider_name.as_ref().map(|x| json!(x))),
                ("provider_details", details(&p.provider_details)),
            ],
            view,
            None,
        ),
    }
}

/// `message_view(m)`.
fn message_view(m: &ModelMessage, view: View) -> Value {
    match m {
        ModelMessage::Request(r) => {
            json!({"kind": "request", "parts": r.parts.iter().map(|p| request_part_view(p, view)).collect::<Vec<_>>()})
        }
        ModelMessage::Response(r) => {
            let mut d = obj(json!({"kind": "response",
                "parts": r.parts.iter().map(|p| response_part_view(p, view)).collect::<Vec<_>>(),
                "model_name": opt_str(&r.model_name),
                "finish_reason": r.finish_reason.map(|f| json!(f.as_str())).unwrap_or(Value::Null)}));
            if matches!(view, View::Google | View::OpenAI) {
                d.insert("provider_name".into(), opt_str(&r.provider_name));
                d.insert(
                    "provider_response_id".into(),
                    opt_str(&r.provider_response_id),
                );
                d.insert(
                    "provider_details".into(),
                    r.provider_details
                        .clone()
                        .map(Value::Object)
                        .unwrap_or(Value::Null),
                );
                d.insert("usage".into(), usage_vars(&r.usage));
            }
            Value::Object(d)
        }
    }
}

fn messages_view(ms: &[ModelMessage], view: View) -> Value {
    Value::Array(ms.iter().map(|m| message_view(m, view)).collect())
}

/// `type(e).__mro__` of the classes the probes meet.
fn mro(class: &str) -> Vec<String> {
    let tail: &[&str] = match class {
        "ModelHTTPError" => &[
            "ModelAPIError",
            "AgentRunError",
            "RuntimeError",
            "Exception",
        ],
        "ModelAPIError" | "UnexpectedModelBehavior" | "UsageLimitExceeded" => {
            &["AgentRunError", "RuntimeError", "Exception"]
        }
        "ContentFilterError" => &[
            "UnexpectedModelBehavior",
            "AgentRunError",
            "RuntimeError",
            "Exception",
        ],
        "UserError" => &["RuntimeError", "Exception"],
        "FallbackExceptionGroup" => &["ExceptionGroup", "BaseExceptionGroup", "Exception"],
        "IndexError" | "KeyError" => &["LookupError", "Exception"],
        "JSONDecodeError" => &["ValueError", "Exception"],
        _ => &["Exception"],
    };
    let mut out = vec![class.to_string()];
    out.extend(tail.iter().map(|s| s.to_string()));
    out.extend(["BaseException".to_string(), "object".to_string()]);
    out
}

/// The probe's `bases`: `__mro__[1:]` without BaseException and object; openai_wire: `__mro__[1:-3]`.
fn bases(class: &str, view: View) -> Value {
    let m = mro(class);
    let out: Vec<String> = if view == View::OpenAI {
        m[1..m.len().saturating_sub(3).max(1)].to_vec()
    } else {
        m[1..]
            .iter()
            .filter(|c| *c != "BaseException" && *c != "object")
            .cloned()
            .collect()
    };
    json!(out)
}

/// The facade error that is in an `AnyError`, when it is one.
fn as_model_error(e: &AnyError) -> Option<&ModelError> {
    downcast::<ModelError>(e)
}

/// `error_view(e)` of a ModelError.
fn model_error_view(e: &ModelError, view: View) -> Value {
    if let ModelError::Other(inner) = e {
        return any_error_view(inner, view);
    }
    let class = e.class_name().to_string();
    let mut d = obj(json!({"type": class, "bases": bases(&class, view), "str": e.to_string()}));
    if view != View::AgentLoop {
        match e {
            ModelError::ModelHTTPError {
                status_code,
                model_name,
                body,
            } => {
                d.insert("status_code".into(), json!(status_code));
                d.insert("model_name".into(), json!(model_name));
                d.insert("body".into(), body.clone().unwrap_or(Value::Null));
                d.insert("message".into(), json!(e.message()));
            }
            ModelError::ModelAPIError {
                model_name,
                message,
            } => {
                d.insert("model_name".into(), json!(model_name));
                d.insert("message".into(), json!(message));
            }
            ModelError::UnexpectedModelBehavior { message, body }
            | ModelError::ContentFilterError { message, body } => {
                d.insert("body".into(), opt_str(body));
                d.insert("message".into(), json!(message));
            }
            ModelError::FallbackExceptionGroup {
                message,
                exceptions,
            } => {
                d.insert("message".into(), json!(message));
                d.insert(
                    "exceptions".into(),
                    Value::Array(
                        exceptions
                            .iter()
                            .map(|x| model_error_view(x, view))
                            .collect(),
                    ),
                );
            }
            ModelError::Other(_) => {}
        }
    }
    Value::Object(d)
}

fn any_error_view(e: &AnyError, view: View) -> Value {
    if let Some(m) = as_model_error(e) {
        return model_error_view(m, view);
    }
    if let Some(a) = downcast::<AgentError>(e) {
        return agent_error_view(a, view);
    }
    let class = e.class_name().to_string();
    json!({"type": class, "bases": bases(&class, view), "str": e.to_string()})
}

fn agent_error_view(e: &AgentError, view: View) -> Value {
    match e {
        AgentError::Model(m) => model_error_view(m, view),
        AgentError::Tool(t) => any_error_view(t, view),
        AgentError::UsageLimitExceeded(message) | AgentError::UserError(message) => {
            let class = e.class_name().to_string();
            let mut d =
                obj(json!({"type": class, "bases": bases(&class, view), "str": e.to_string()}));
            if view != View::AgentLoop {
                d.insert("message".into(), json!(message));
            }
            Value::Object(d)
        }
    }
}

// ---- a local HTTP server that answers from a script

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    headers: Vec<(String, String)>,
    raw: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    fn body(&self) -> Value {
        loads(std::str::from_utf8(&self.raw).unwrap()).unwrap()
    }
}

/// One answer: status, body bytes, extra headers (`content-type` among them replaces the JSON one).
type Answer = (u16, Vec<u8>, Vec<(String, String)>);

struct Server {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    script: Arc<Mutex<VecDeque<Answer>>>,
}

fn read_request(conn: &mut TcpStream) -> Option<Seen> {
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(k) => data.extend_from_slice(&buf[..k]),
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let target = lines.next()?.split(' ').nth(1)?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut raw = data[head_end + 4..].to_vec();
    while raw.len() < length {
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(k) => raw.extend_from_slice(&buf[..k]),
        }
    }
    Some(Seen {
        path: target,
        headers,
        raw,
    })
}

impl Server {
    /// `default`: the answer when the script is empty.
    fn start(default: Answer) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let script: Arc<Mutex<VecDeque<Answer>>> = Arc::new(Mutex::new(VecDeque::new()));
        let (seen2, script2) = (seen.clone(), script.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let Some(request) = read_request(&mut conn) else {
                    continue;
                };
                seen2.lock().unwrap().push(request);
                let (status, body, extra) = script2
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| default.clone());
                let ctype = extra
                    .iter()
                    .find(|(k, _)| k == "content-type")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| "application/json".to_string());
                let mut head = format!("HTTP/1.1 {status} Answer\r\ncontent-type: {ctype}\r\n");
                for (k, v) in &extra {
                    if k != "content-type" {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                }
                head.push_str(&format!(
                    "content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                ));
                let mut bytes = head.into_bytes();
                bytes.extend_from_slice(&body);
                let _ = conn.write_all(&bytes);
                let _ = conn.flush();
            }
        });
        Server { url, seen, script }
    }
    fn set_script(&self, answers: Vec<Answer>) {
        *self.script.lock().unwrap() = answers.into();
    }
    fn left(&self) -> usize {
        self.script.lock().unwrap().len()
    }
    fn clear_script(&self) {
        self.script.lock().unwrap().clear();
    }
    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

fn ans(status: u16, body: &Value) -> Answer {
    (status, py_bytes(body), Vec::new())
}

fn ans_raw(status: u16, body: &str, extra: &[(&str, &str)]) -> Answer {
    (
        status,
        body.as_bytes().to_vec(),
        extra
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

fn ans_with(status: u16, body: &Value, extra: &[(&str, &str)]) -> Answer {
    (
        status,
        py_bytes(body),
        extra
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

// ---- the read_code_components tool of openai_wire.py and google_wire.py

struct ComponentDeps;

/// `Deps.components`.
fn component_code(id: &str) -> &'static str {
    if id == "a.py::A" {
        "class A: pass"
    } else {
        "not found"
    }
}

fn wire_read_tool() -> Tool<ComponentDeps> {
    Tool::new(
        "read_code_components",
        "Read the code of a given list of component ids",
        json!({"additionalProperties": false, "properties": {"component_ids": {
            "description": "The ids of the components to read", "items": {"type": "string"}, "type": "array"}},
            "required": ["component_ids"], "type": "object"}),
        |args| {
            let mut reader = ArgReader::new(args);
            let ids = reader.take_str_list("component_ids");
            reader.finish_details()?;
            Ok(ids.unwrap_or_default())
        },
        |_ctx: RunContext<ComponentDeps>, ids: Vec<String>| async move {
            Ok(ids
                .iter()
                .map(|c| format!("# Component {c}:\n{}\n\n", component_code(c)))
                .collect::<Vec<_>>()
                .join("\n"))
        },
    )
}

fn wire_agent(
    model: Rc<dyn Model>,
    system_prompt: Option<&str>,
    retries: u32,
    tools: bool,
) -> Agent<ComponentDeps> {
    Agent::new(
        Some(model),
        AgentOptions {
            name: Some("x".into()),
            tools: if tools {
                vec![wire_read_tool()]
            } else {
                vec![]
            },
            system_prompt: system_prompt.map(str::to_string),
            retries,
        },
    )
}

fn deps<T>(d: T) -> Rc<RefCell<T>> {
    Rc::new(RefCell::new(d))
}

// =====================================================================================================
// usage_by_endpoint.py

const RECORDED_USAGE_BY_ENDPOINT: &str = r###"## usage payload: plain
{
 "payload": {
  "completion_tokens": 20,
  "prompt_tokens": 100,
  "total_tokens": 120
 },
 "read at a private gateway": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"same_as_private_gateway": true, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: openai cached
{
 "payload": {
  "completion_tokens": 20,
  "completion_tokens_details": {
   "audio_tokens": 0,
   "reasoning_tokens": 5
  },
  "prompt_tokens": 100,
  "prompt_tokens_details": {
   "audio_tokens": 0,
   "cached_tokens": 40
  },
  "total_tokens": 120
 },
 "read at a private gateway": {
  "cache_read_tokens": 40,
  "cache_write_tokens": 0,
  "details": {
   "audio_tokens": 0,
   "reasoning_tokens": 5
  },
  "input_tokens": 100,
  "output_tokens": 20
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"read": {"cache_read_tokens": 0, "cache_write_tokens": 0, "details": {"audio_tokens": 0, "reasoning_tokens": 5}, "input_tokens": 100, "output_tokens": 20}, "same_as_private_gateway": false, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: litellm anthropic
{
 "payload": {
  "cache_creation_input_tokens": 30,
  "cache_read_input_tokens": 40,
  "completion_tokens": 20,
  "prompt_tokens": 100,
  "prompt_tokens_details": {
   "cached_tokens": 40
  },
  "total_tokens": 120
 },
 "read at a private gateway": {
  "cache_read_tokens": 40,
  "cache_write_tokens": 0,
  "details": {
   "cache_creation_input_tokens": 30,
   "cache_read_input_tokens": 40
  },
  "input_tokens": 100,
  "output_tokens": 20
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"read": {"cache_read_tokens": 0, "cache_write_tokens": 0, "details": {"cache_creation_input_tokens": 30, "cache_read_input_tokens": 40}, "input_tokens": 100, "output_tokens": 20}, "same_as_private_gateway": false, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: openrouter cache write
{
 "payload": {
  "completion_tokens": 20,
  "prompt_tokens": 100,
  "prompt_tokens_details": {
   "cache_write_tokens": 30,
   "cached_tokens": 40
  },
  "total_tokens": 120
 },
 "read at a private gateway": {
  "cache_read_tokens": 40,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"read": {"cache_read_tokens": 40, "cache_write_tokens": 30, "details": {}, "input_tokens": 100, "output_tokens": 20}, "same_as_private_gateway": false, "url": "https://openrouter.ai/api/v1"}
{"read": {"cache_read_tokens": 0, "cache_write_tokens": 0, "details": {}, "input_tokens": 100, "output_tokens": 20}, "same_as_private_gateway": false, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: deepseek
{
 "payload": {
  "completion_tokens": 20,
  "prompt_cache_hit_tokens": 40,
  "prompt_cache_miss_tokens": 60,
  "prompt_tokens": 100,
  "total_tokens": 120
 },
 "read at a private gateway": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {
   "prompt_cache_hit_tokens": 40,
   "prompt_cache_miss_tokens": 60
  },
  "input_tokens": 100,
  "output_tokens": 20
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"same_as_private_gateway": true, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: only totals missing
{
 "payload": {
  "completion_tokens": 20,
  "prompt_tokens": 100
 },
 "read at a private gateway": {
  "raises": "UnexpectedModelBehavior"
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"same_as_private_gateway": true, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: completion missing
{
 "payload": {
  "prompt_tokens": 100,
  "total_tokens": 100
 },
 "read at a private gateway": {
  "raises": "UnexpectedModelBehavior"
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"same_as_private_gateway": true, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: nulls
{
 "payload": {
  "completion_tokens": 20,
  "completion_tokens_details": null,
  "prompt_tokens": 100,
  "prompt_tokens_details": null,
  "total_tokens": 120
 },
 "read at a private gateway": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"same_as_private_gateway": true, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: empty object
{
 "payload": {},
 "read at a private gateway": {
  "raises": "UnexpectedModelBehavior"
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"same_as_private_gateway": true, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}
## usage payload: no usage
{
 "payload": null,
 "read at a private gateway": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 0,
  "output_tokens": 0
 }
}
{"same_as_private_gateway": true, "url": "https://api.openai.com/v1"}
{"same_as_private_gateway": true, "url": "https://openrouter.ai/api/v1"}
{"same_as_private_gateway": true, "url": "https://api.anthropic.com/v1/"}
{"same_as_private_gateway": true, "url": "https://api.deepseek.com"}
{"same_as_private_gateway": true, "url": "https://api.groq.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.x.ai/v1"}
{"same_as_private_gateway": true, "url": "https://generativelanguage.googleapis.com/v1beta/openai/"}
{"same_as_private_gateway": true, "url": "https://my-resource.openai.azure.com/openai/v1"}
{"same_as_private_gateway": true, "url": "https://api.together.xyz/v1"}
{"same_as_private_gateway": true, "url": "https://api.mistral.ai/v1"}"###;

#[test]
fn usage_by_endpoint() {
    let _env = clean_env();
    let urls = [
        "http://localhost:4000/v1",
        "https://api.openai.com/v1",
        "https://openrouter.ai/api/v1",
        "https://api.anthropic.com/v1/",
        "https://api.deepseek.com",
        "https://api.groq.com/openai/v1",
        "https://api.x.ai/v1",
        "https://generativelanguage.googleapis.com/v1beta/openai/",
        "https://my-resource.openai.azure.com/openai/v1",
        "https://api.together.xyz/v1",
        "https://api.mistral.ai/v1",
    ];
    let payloads: Vec<(&str, Value)> = vec![
        (
            "plain",
            json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120}),
        ),
        (
            "openai cached",
            json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
            "prompt_tokens_details": {"cached_tokens": 40, "audio_tokens": 0},
            "completion_tokens_details": {"reasoning_tokens": 5, "audio_tokens": 0}}),
        ),
        (
            "litellm anthropic",
            json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
            "prompt_tokens_details": {"cached_tokens": 40},
            "cache_creation_input_tokens": 30, "cache_read_input_tokens": 40}),
        ),
        (
            "openrouter cache write",
            json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
            "prompt_tokens_details": {"cached_tokens": 40, "cache_write_tokens": 30}}),
        ),
        (
            "deepseek",
            json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
            "prompt_cache_hit_tokens": 40, "prompt_cache_miss_tokens": 60}),
        ),
        (
            "only totals missing",
            json!({"prompt_tokens": 100, "completion_tokens": 20}),
        ),
        (
            "completion missing",
            json!({"prompt_tokens": 100, "total_tokens": 100}),
        ),
        (
            "nulls",
            json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
            "prompt_tokens_details": null, "completion_tokens_details": null}),
        ),
        ("empty object", json!({})),
        ("no usage", Value::Null),
    ];
    // `read(url, usage)`: the answer of the probe's transport, read by the model of that base URL
    // (`process_response`, what the agent run calls; no request needs to be sent for it).
    let read = |url: &str, usage: &Value| -> Value {
        let mut body = json!({"id": "c", "object": "chat.completion", "created": 1700000000, "model": "served",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]});
        if !usage.is_null() {
            body["usage"] = usage.clone();
        }
        let model = OpenAIChatModel::new(
            "main",
            OpenAIProvider::new(Some(url), Some("k")).unwrap(),
            None,
        );
        match model.process_response(&NoHooks, body, None) {
            Ok(r) => {
                let mut v = obj(usage_vars(&r.usage));
                v.shift_remove("cache_write_tokens");
                let u = &r.usage;
                json!({"input_tokens": u.input_tokens, "output_tokens": u.output_tokens,
                       "cache_read_tokens": u.cache_read_tokens, "cache_write_tokens": u.cache_write_tokens,
                       "details": v["details"].clone()})
            }
            Err(e) => json!({"raises": e.class_name()}),
        }
    };
    let mut text = String::new();
    for (name, usage) in &payloads {
        let base = read(urls[0], usage);
        text.push_str(&format!("## usage payload: {name}\n"));
        text.push_str(&dumps(
            &json!({"payload": usage, "read at a private gateway": base}),
            &DumpOptions::indent(1).sorted(),
        ));
        text.push('\n');
        for url in &urls[1..] {
            let got = read(url, usage);
            let mut line = obj(json!({"url": url, "same_as_private_gateway": got == base}));
            if got != base {
                line.insert("read".into(), got);
            }
            text.push_str(&dumps(
                &Value::Object(line),
                &DumpOptions::default().sorted(),
            ));
            text.push('\n');
        }
    }
    let printed = Printed(sections(&text));
    compare(
        "usage_by_endpoint",
        RECORDED_USAGE_BY_ENDPOINT,
        &printed,
        no_projection,
    );
}

// =====================================================================================================
// fallback_wrapper.py

const RECORDED_FALLBACK_WRAPPER: &str = r###"## ModelHTTPError(503, 'main', 'failed')
{
 "bases": [
  "ModelAPIError",
  "AgentRunError",
  "RuntimeError",
  "Exception"
 ],
 "body": "failed",
 "message": "status_code: 503, model_name: main, body: failed",
 "model_name": "main",
 "status_code": 503,
 "str": "status_code: 503, model_name: main, body: failed",
 "type": "ModelHTTPError"
}
## ModelHTTPError without body
{
 "bases": [
  "ModelAPIError",
  "AgentRunError",
  "RuntimeError",
  "Exception"
 ],
 "body": null,
 "message": "status_code: 429, model_name: main, body: None",
 "model_name": "main",
 "status_code": 429,
 "str": "status_code: 429, model_name: main, body: None",
 "type": "ModelHTTPError"
}
## ModelHTTPError with a dict body
{
 "bases": [
  "ModelAPIError",
  "AgentRunError",
  "RuntimeError",
  "Exception"
 ],
 "body": {
  "error": {
   "code": null,
   "message": "bad"
  }
 },
 "message": "status_code: 400, model_name: main, body: {'error': {'message': 'bad', 'code': None}}",
 "model_name": "main",
 "status_code": 400,
 "str": "status_code: 400, model_name: main, body: {'error': {'message': 'bad', 'code': None}}",
 "type": "ModelHTTPError"
}
## ModelAPIError('main', 'Connection error.')
{
 "bases": [
  "AgentRunError",
  "RuntimeError",
  "Exception"
 ],
 "message": "Connection error.",
 "model_name": "main",
 "str": "Connection error.",
 "type": "ModelAPIError"
}
## UnexpectedModelBehavior('odd')
{
 "bases": [
  "AgentRunError",
  "RuntimeError",
  "Exception"
 ],
 "body": null,
 "message": "odd",
 "str": "odd",
 "type": "UnexpectedModelBehavior"
}
## UnexpectedModelBehavior with body
{
 "bases": [
  "AgentRunError",
  "RuntimeError",
  "Exception"
 ],
 "body": "{\n  \"a\": 1\n}",
 "message": "odd",
 "str": "odd, body:\n{\n  \"a\": 1\n}",
 "type": "UnexpectedModelBehavior"
}
## UnexpectedModelBehavior with body that is not json
{
 "bases": [
  "AgentRunError",
  "RuntimeError",
  "Exception"
 ],
 "body": "plain",
 "message": "odd",
 "str": "odd, body:\nplain",
 "type": "UnexpectedModelBehavior"
}
## class tree
{
 "ModelAPIError is ModelHTTPError": false,
 "ModelAPIError is parent of ModelHTTPError": true,
 "UnexpectedModelBehavior is a ModelAPIError": false
}
## main answers
{
 "answered_by": [
  "main"
 ],
 "fallback_model_name": "fallback:main,backup",
 "output": "ok",
 "requests": 1,
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "input_tokens": 100,
   "model_name": "main",
   "model_settings": null,
   "n_messages": 1,
   "requested": "main",
   "tools": [
    "lookup"
   ]
  }
 ]
}
## main fails with ModelHTTPError
{
 "answered_by": [
  "backup"
 ],
 "fallback_model_name": "fallback:main,backup",
 "output": "ok",
 "requests": 1,
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "ModelHTTPError",
   "requested": "main"
  },
  {
   "input_tokens": 100,
   "model_name": "backup",
   "model_settings": null,
   "n_messages": 1,
   "requested": "backup",
   "tools": [
    "lookup"
   ]
  }
 ]
}
## main fails with UnexpectedModelBehavior
{
 "answered_by": [
  "backup"
 ],
 "fallback_model_name": "fallback:main,backup",
 "output": "ok",
 "requests": 1,
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "UnexpectedModelBehavior",
   "requested": "main"
  },
  {
   "input_tokens": 100,
   "model_name": "backup",
   "model_settings": null,
   "n_messages": 1,
   "requested": "backup",
   "tools": [
    "lookup"
   ]
  }
 ]
}
## main fails with ModelAPIError (connection)
{
 "answered_by": [
  "backup"
 ],
 "fallback_model_name": "fallback:main,backup",
 "output": "ok",
 "requests": 1,
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "ModelAPIError",
   "requested": "main"
  },
  {
   "input_tokens": 100,
   "model_name": "backup",
   "model_settings": null,
   "n_messages": 1,
   "requested": "backup",
   "tools": [
    "lookup"
   ]
  }
 ]
}
## main fails with an error not in fallback_on
{
 "error": {
  "bases": [
   "LookupError",
   "Exception"
  ],
  "str": "list index out of range",
  "type": "IndexError"
 },
 "fallback_model_name": "fallback:main,backup",
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "IndexError",
   "requested": "main"
  }
 ]
}
## both fail
{
 "error": {
  "bases": [
   "ExceptionGroup",
   "BaseExceptionGroup",
   "Exception"
  ],
  "exceptions": [
   {
    "bases": [
     "ModelAPIError",
     "AgentRunError",
     "RuntimeError",
     "Exception"
    ],
    "body": "failed",
    "message": "status_code: 503, model_name: main, body: failed",
    "model_name": "main",
    "status_code": 503,
    "str": "status_code: 503, model_name: main, body: failed",
    "type": "ModelHTTPError"
   },
   {
    "bases": [
     "AgentRunError",
     "RuntimeError",
     "Exception"
    ],
    "body": null,
    "message": "bad body",
    "str": "bad body",
    "type": "UnexpectedModelBehavior"
   }
  ],
  "message": "All models from FallbackModel failed",
  "str": "All models from FallbackModel failed (2 sub-exceptions)",
  "type": "FallbackExceptionGroup"
 },
 "fallback_model_name": "fallback:main,backup",
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "ModelHTTPError",
   "requested": "main"
  },
  {
   "error": "UnexpectedModelBehavior",
   "requested": "backup"
  }
 ]
}
## both fail, second with an error not in fallback_on
{
 "error": {
  "bases": [
   "Exception"
  ],
  "str": "boom",
  "type": "RuntimeError"
 },
 "fallback_model_name": "fallback:main,backup",
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "ModelHTTPError",
   "requested": "main"
  },
  {
   "error": "RuntimeError",
   "requested": "backup"
  }
 ]
}
## default fallback_on: UnexpectedModelBehavior is not covered
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": null,
  "message": "Invalid response",
  "str": "Invalid response",
  "type": "UnexpectedModelBehavior"
 },
 "fallback_model_name": "fallback:main,backup",
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "UnexpectedModelBehavior",
   "requested": "main"
  }
 ]
}
## default fallback_on: ModelHTTPError is covered
{
 "answered_by": [
  "backup"
 ],
 "fallback_model_name": "fallback:main,backup",
 "output": "ok",
 "requests": 1,
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "ModelHTTPError",
   "requested": "main"
  },
  {
   "input_tokens": 100,
   "model_name": "backup",
   "model_settings": null,
   "n_messages": 1,
   "requested": "backup",
   "tools": [
    "lookup"
   ]
  }
 ]
}
## main fails on the first request only
{
 "answered_by": [
  "backup",
  "main"
 ],
 "fallback_model_name": "fallback:main,backup",
 "output": "ok",
 "requests": 2,
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "error": "ModelHTTPError",
   "requested": "main"
  },
  {
   "input_tokens": 100,
   "model_name": "backup",
   "model_settings": null,
   "n_messages": 1,
   "requested": "backup",
   "tools": [
    "lookup"
   ]
  },
  {
   "input_tokens": 100,
   "model_name": "main",
   "model_settings": null,
   "n_messages": 3,
   "requested": "main",
   "tools": [
    "lookup"
   ]
  }
 ]
}
## main fails on the second request only
{
 "answered_by": [
  "main",
  "backup"
 ],
 "fallback_model_name": "fallback:main,backup",
 "output": "ok",
 "requests": 2,
 "system": "fallback:function,function",
 "wrappers_saw": [
  {
   "input_tokens": 100,
   "model_name": "main",
   "model_settings": null,
   "n_messages": 1,
   "requested": "main",
   "tools": [
    "lookup"
   ]
  },
  {
   "error": "ModelHTTPError",
   "requested": "main"
  },
  {
   "input_tokens": 100,
   "model_name": "backup",
   "model_settings": null,
   "n_messages": 3,
   "requested": "backup",
   "tools": [
    "lookup"
   ]
  }
 ]
}"###;

fn project_fallback(_: &str, v: &mut Value) {
    project_common(v);
    if let Value::Object(m) = v {
        m.shift_remove("system");
    }
}

fn settings_json(s: Option<&ModelSettings>) -> Value {
    match s {
        None => Value::Null,
        Some(s) => {
            let mut m = s.extra.clone();
            if let Some(n) = s.max_tokens {
                m.insert("max_tokens".into(), json!(n));
            }
            Value::Object(m)
        }
    }
}

/// The probe's UsageModel: looks at each answer or error and passes it on.
struct UsageModel {
    wrapped: Rc<dyn Model>,
    requested: String,
    seen: Rc<RefCell<Vec<Value>>>,
}

impl Model for UsageModel {
    fn model_name(&self) -> String {
        self.wrapped.model_name()
    }
    fn settings(&self) -> Option<ModelSettings> {
        self.wrapped.settings()
    }
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        params: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        Box::pin(async move {
            match self.wrapped.request(messages, model_settings, params).await {
                Err(e) => {
                    self.seen
                        .borrow_mut()
                        .push(json!({"requested": self.requested, "error": e.class_name()}));
                    Err(e)
                }
                Ok(r) => {
                    self.seen.borrow_mut().push(json!({"requested": self.requested, "model_name": opt_str(&r.model_name),
                        "input_tokens": r.usage.input_tokens, "n_messages": messages.len(),
                        "model_settings": settings_json(model_settings),
                        "tools": params.function_tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>()}));
                    Ok(r)
                }
            }
        })
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// One item of a scripted model's behaviour.
#[derive(Clone)]
enum Step {
    Ok,
    Parts(Vec<ModelResponsePart>),
    Http503,
    Unexpected(&'static str),
    ApiConnection,
    Index,
    Runtime(&'static str),
}

fn http503() -> ModelError {
    ModelError::http(503, "main", Some(json!("failed")))
}

fn step_result(name: &str, step: &Step) -> Result<ModelResponse, ModelError> {
    let parts = match step {
        Step::Ok => vec![TextPart::new("ok").into()],
        Step::Parts(p) => p.clone(),
        Step::Http503 => return Err(http503()),
        Step::Unexpected(m) => return Err(ModelError::unexpected(m)),
        Step::ApiConnection => return Err(ModelError::api("main", "Connection error.")),
        Step::Index => {
            return Err(ModelError::other(BuiltinError::IndexError(
                "list index out of range".into(),
            )))
        }
        Step::Runtime(m) => {
            return Err(ModelError::other(BuiltinError::RuntimeError(m.to_string())))
        }
    };
    let mut r = ModelResponse::new(parts);
    r.model_name = Some(name.to_string());
    r.usage = RequestUsage {
        input_tokens: 100,
        output_tokens: 20,
        cache_read_tokens: 40,
        ..Default::default()
    };
    Ok(r)
}

fn model_of(name: &'static str, behaviour: Vec<Step>) -> FunctionModel {
    let n = Cell::new(0usize);
    FunctionModel::new(move |_messages, _info| {
        let step = &behaviour[n.get().min(behaviour.len() - 1)];
        n.set(n.get() + 1);
        step_result(name, step)
    })
    .with_model_name(name)
}

#[test]
fn fallback_wrapper() {
    let _env = clean_env();
    let mut p = Printed::default();
    let v = View::Fallback;
    p.show(
        "ModelHTTPError(503, 'main', 'failed')",
        &model_error_view(&http503(), v),
    );
    p.show(
        "ModelHTTPError without body",
        &model_error_view(&ModelError::http(429, "main", None), v),
    );
    p.show(
        "ModelHTTPError with a dict body",
        &model_error_view(
            &ModelError::http(
                400,
                "main",
                Some(json!({"error": {"message": "bad", "code": null}})),
            ),
            v,
        ),
    );
    p.show(
        "ModelAPIError('main', 'Connection error.')",
        &model_error_view(&ModelError::api("main", "Connection error."), v),
    );
    p.show(
        "UnexpectedModelBehavior('odd')",
        &model_error_view(&ModelError::unexpected("odd"), v),
    );
    p.show(
        "UnexpectedModelBehavior with body",
        &model_error_view(&ModelError::unexpected_with_body("odd", "{\"a\": 1}"), v),
    );
    p.show(
        "UnexpectedModelBehavior with body that is not json",
        &model_error_view(&ModelError::unexpected_with_body("odd", "plain"), v),
    );
    p.show("class tree", &json!({
        "ModelAPIError is parent of ModelHTTPError": http503().is_model_api_error(),
        "ModelAPIError is ModelHTTPError": ModelError::api("main", "x").class_name() == "ModelHTTPError",
        "UnexpectedModelBehavior is a ModelAPIError": ModelError::unexpected("x").is_model_api_error(),
    }));

    let case =
        |p: &mut Printed, title: &str, main: Vec<Step>, backup: Vec<Step>, default_on: bool| {
            let seen = Rc::new(RefCell::new(Vec::new()));
            let a: Rc<dyn Model> = Rc::new(UsageModel {
                wrapped: Rc::new(model_of("main", main)),
                requested: "main".into(),
                seen: seen.clone(),
            });
            let b: Rc<dyn Model> = Rc::new(UsageModel {
                wrapped: Rc::new(model_of("backup", backup)),
                requested: "backup".into(),
                seen: seen.clone(),
            });
            let model = FallbackModel::new(vec![a, b]);
            let model = if default_on {
                model
            } else {
                model.with_fallback_on(vec![
                    FallbackOn::ModelAPIError,
                    FallbackOn::UnexpectedModelBehavior,
                ])
            };
            let mut out = obj(json!({"fallback_model_name": model.model_name()}));
            let lookup: Tool<()> = Tool::plain("lookup", |_ctx| async { Ok("found".to_string()) });
            let agent = Agent::new(
                Some(Rc::new(model) as Rc<dyn Model>),
                AgentOptions {
                    tools: vec![lookup],
                    ..Default::default()
                },
            );
            match codewiki::rt::block_on(agent.run("hi", deps(()), RunOptions::default())) {
                Ok(result) => {
                    out.insert("output".into(), json!(result.output));
                    out.insert("requests".into(), json!(result.usage.requests));
                    let by: Vec<Value> = result
                        .all_messages()
                        .iter()
                        .filter_map(|m| match m {
                            ModelMessage::Response(r) => Some(opt_str(&r.model_name)),
                            _ => None,
                        })
                        .collect();
                    out.insert("answered_by".into(), Value::Array(by));
                }
                Err(e) => {
                    out.insert("error".into(), agent_error_view(&e, View::Fallback));
                }
            }
            out.insert("wrappers_saw".into(), Value::Array(seen.borrow().clone()));
            p.show(title, &Value::Object(out));
        };
    let tool = || {
        Step::Parts(vec![ToolCallPart::with_id(
            "lookup",
            Some(ToolCallArgs::Dict(Dict::new())),
            "t1",
        )
        .into()])
    };
    case(
        &mut p,
        "main answers",
        vec![Step::Ok],
        vec![Step::Ok],
        false,
    );
    case(
        &mut p,
        "main fails with ModelHTTPError",
        vec![Step::Http503],
        vec![Step::Ok],
        false,
    );
    case(
        &mut p,
        "main fails with UnexpectedModelBehavior",
        vec![Step::Unexpected("Invalid response")],
        vec![Step::Ok],
        false,
    );
    case(
        &mut p,
        "main fails with ModelAPIError (connection)",
        vec![Step::ApiConnection],
        vec![Step::Ok],
        false,
    );
    case(
        &mut p,
        "main fails with an error not in fallback_on",
        vec![Step::Index],
        vec![Step::Ok],
        false,
    );
    case(
        &mut p,
        "both fail",
        vec![Step::Http503],
        vec![Step::Unexpected("bad body")],
        false,
    );
    case(
        &mut p,
        "both fail, second with an error not in fallback_on",
        vec![Step::Http503],
        vec![Step::Runtime("boom")],
        false,
    );
    case(
        &mut p,
        "default fallback_on: UnexpectedModelBehavior is not covered",
        vec![Step::Unexpected("Invalid response")],
        vec![Step::Ok],
        true,
    );
    case(
        &mut p,
        "default fallback_on: ModelHTTPError is covered",
        vec![Step::Http503],
        vec![Step::Ok],
        true,
    );
    case(
        &mut p,
        "main fails on the first request only",
        vec![Step::Http503, Step::Ok],
        vec![tool(), Step::Ok],
        false,
    );
    case(
        &mut p,
        "main fails on the second request only",
        vec![tool(), Step::Http503],
        vec![Step::Ok],
        false,
    );
    compare(
        "fallback_wrapper",
        RECORDED_FALLBACK_WRAPPER,
        &p,
        project_fallback,
    );
}

// =====================================================================================================
// tool_definitions.py

const RECORDED_TOOL_DEFINITIONS: &str = r###"## definition of read_code_components
{
 "description": "Read the code of a given list of component ids",
 "kind": "function",
 "max_retries_before_any_agent": null,
 "name": "read_code_components",
 "parameters_json_schema": {
  "additionalProperties": false,
  "properties": {
   "component_ids": {
    "description": "The ids of the components to read, e.g. [\"sweagent/types.py::AgentRunResult\", \"auth/middleware.py::verify_token\"] where the part before :: is the file path and the part after :: is the component name",
    "items": {
     "type": "string"
    },
    "type": "array"
   }
  },
  "required": [
   "component_ids"
  ],
  "type": "object"
 },
 "sequential": false,
 "strict": null,
 "takes_ctx": true
}
## definition of str_replace_editor
{
 "description": "Custom editing tool for viewing, creating and editing files\n    * State is persistent across command calls and discussions with the user\n    * If `path` is a file, `view` displays the result of applying `cat -n`. If `path` is a directory, `view` lists non-hidden files and directories (plus `.github`) up to 2 levels deep.\n    * The `create` command cannot be used if the specified `path` already exists as a file\n    * If a `command` generates a long output, it will be truncated and marked with `<response clipped>`\n    * The `undo_edit` command will revert the last edit made to the file at `path`\n    * Only `view` command is allowed when `working_dir` is `repo`.",
 "kind": "function",
 "max_retries_before_any_agent": null,
 "name": "str_replace_editor",
 "parameters_json_schema": {
  "additionalProperties": false,
  "properties": {
   "command": {
    "description": "The command to run. Allowed options are: `view`, `create`, `str_replace`, `insert`, `undo_edit`.",
    "enum": [
     "view",
     "create",
     "str_replace",
     "insert",
     "undo_edit"
    ],
    "type": "string"
   },
   "file": {
    "anyOf": [
     {
      "type": "string"
     },
     {
      "type": "null"
     }
    ],
    "default": null,
    "description": "Alias for `path` parameter (for compatibility with some models)"
   },
   "file_text": {
    "anyOf": [
     {
      "type": "string"
     },
     {
      "type": "null"
     }
    ],
    "default": null,
    "description": "Required parameter of `create` command, with the content of the file to be created."
   },
   "insert_line": {
    "anyOf": [
     {
      "type": "integer"
     },
     {
      "type": "null"
     }
    ],
    "default": null
   },
   "new_str": {
    "anyOf": [
     {
      "type": "string"
     },
     {
      "type": "null"
     }
    ],
    "default": null,
    "description": "Optional parameter of `str_replace` command containing the new string (if not given, no string will be added). Required parameter of `insert` command containing the string to insert."
   },
   "old_str": {
    "anyOf": [
     {
      "type": "string"
     },
     {
      "type": "null"
     }
    ],
    "default": null,
    "description": "Required parameter of `str_replace` command containing the string in `path` to replace."
   },
   "path": {
    "anyOf": [
     {
      "type": "string"
     },
     {
      "type": "null"
     }
    ],
    "default": null,
    "description": "Path to file or directory, e.g. `./chat_core.md` or `./agents/`"
   },
   "view_range": {
    "anyOf": [
     {
      "items": {
       "type": "integer"
      },
      "type": "array"
     },
     {
      "type": "null"
     }
    ],
    "default": null,
    "description": "Optional parameter of `view` command when `path` points to a file. If none is given, the full file is shown. If provided, the file will be shown in the indicated line number range, e.g. [11, 12] will show lines 11 and 12. Indexing at 1 to start. Setting `[start_line, -1]` shows all lines from `start_line` to the end of the file."
   },
   "working_dir": {
    "description": "The working directory to use. Choose `repo` to view repository files (source code, and build/CI/container/manifest/config artifacts such as Dockerfile, Makefile, .github/workflows/*.yml, pyproject.toml), or `docs` to work with the generated documentation files.",
    "enum": [
     "repo",
     "docs"
    ],
    "type": "string"
   }
  },
  "required": [
   "working_dir",
   "command"
  ],
  "type": "object"
 },
 "sequential": false,
 "strict": null,
 "takes_ctx": true
}
## definition of generate_sub_module_documentation
{
 "description": "Delegate documentation generation of sub-modules to sub-agents. Each sub-module will be documented separately.",
 "kind": "function",
 "max_retries_before_any_agent": null,
 "name": "generate_sub_module_documentation",
 "parameters_json_schema": {
  "additionalProperties": false,
  "properties": {
   "sub_module_specs": {
    "additionalProperties": {
     "items": {
      "type": "string"
     },
     "type": "array"
    },
    "description": "A dictionary mapping sub-module names to their core component IDs.\nExample: {\"authentication\": [\"auth_handler.py::AuthHandler\", \"auth_middleware.py::verify_token\"], \"database\": [\"db_client.py::DBClient\", \"models.py::UserModel\"]}\nEach key is a descriptive sub-module name, and the value is a list of component IDs from the current module's core components that belong to that sub-module.\nSub-module names must be unique across the whole wiki. A name already used by another module is\nprefixed with the current module name; a name that is already documented (plain or prefixed)\nis SKIPPED, not regenerated. The tool result reports the final file names actually saved and\nevery skipped request. Children below the configured minimum code-token size are\nmerged into a nearby sibling. Partitions with fewer than two viable children are\nrejected; document the module directly instead.",
    "type": "object"
   }
  },
  "required": [
   "sub_module_specs"
  ],
  "type": "object"
 },
 "sequential": false,
 "strict": null,
 "takes_ctx": true
}
## key order of the schema of read_code_components
{
 "schema_keys": [
  "additionalProperties",
  "properties",
  "required",
  "type"
 ],
 "properties": [
  "component_ids"
 ]
}
## key order of the schema of str_replace_editor
{
 "schema_keys": [
  "additionalProperties",
  "properties",
  "required",
  "type"
 ],
 "properties": [
  "working_dir",
  "command",
  "path",
  "file",
  "file_text",
  "view_range",
  "old_str",
  "new_str",
  "insert_line"
 ]
}
## key order of the schema of generate_sub_module_documentation
{
 "schema_keys": [
  "additionalProperties",
  "properties",
  "required",
  "type"
 ],
 "properties": [
  "sub_module_specs"
 ]
}
## openai-compatible request with the three tools (model gpt-4o), keys in the order sent
{
 "messages": [
  {
   "role": "system",
   "content": "SYSTEM"
  },
  {
   "role": "user",
   "content": "USER"
  }
 ],
 "model": "gpt-4o",
 "max_completion_tokens": 32768,
 "stream": false,
 "tool_choice": "auto",
 "tools": [
  {
   "type": "function",
   "function": {
    "name": "read_code_components",
    "description": "Read the code of a given list of component ids",
    "parameters": {
     "additionalProperties": false,
     "properties": {
      "component_ids": {
       "description": "The ids of the components to read, e.g. [\"sweagent/types.py::AgentRunResult\", \"auth/middleware.py::verify_token\"] where the part before :: is the file path and the part after :: is the component name",
       "items": {
        "type": "string"
       },
       "type": "array"
      }
     },
     "required": [
      "component_ids"
     ],
     "type": "object"
    },
    "strict": true
   }
  },
  {
   "type": "function",
   "function": {
    "name": "str_replace_editor",
    "description": "Custom editing tool for viewing, creating and editing files\n    * State is persistent across command calls and discussions with the user\n    * If `path` is a file, `view` displays the result of applying `cat -n`. If `path` is a directory, `view` lists non-hidden files and directories (plus `.github`) up to 2 levels deep.\n    * The `create` command cannot be used if the specified `path` already exists as a file\n    * If a `command` generates a long output, it will be truncated and marked with `<response clipped>`\n    * The `undo_edit` command will revert the last edit made to the file at `path`\n    * Only `view` command is allowed when `working_dir` is `repo`.",
    "parameters": {
     "additionalProperties": false,
     "properties": {
      "working_dir": {
       "description": "The working directory to use. Choose `repo` to view repository files (source code, and build/CI/container/manifest/config artifacts such as Dockerfile, Makefile, .github/workflows/*.yml, pyproject.toml), or `docs` to work with the generated documentation files.",
       "enum": [
        "repo",
        "docs"
       ],
       "type": "string"
      },
      "command": {
       "description": "The command to run. Allowed options are: `view`, `create`, `str_replace`, `insert`, `undo_edit`.",
       "enum": [
        "view",
        "create",
        "str_replace",
        "insert",
        "undo_edit"
       ],
       "type": "string"
      },
      "path": {
       "default": null,
       "description": "Path to file or directory, e.g. `./chat_core.md` or `./agents/`",
       "anyOf": [
        {
         "type": "string"
        },
        {
         "type": "null"
        }
       ]
      },
      "file": {
       "default": null,
       "description": "Alias for `path` parameter (for compatibility with some models)",
       "anyOf": [
        {
         "type": "string"
        },
        {
         "type": "null"
        }
       ]
      },
      "file_text": {
       "default": null,
       "description": "Required parameter of `create` command, with the content of the file to be created.",
       "anyOf": [
        {
         "type": "string"
        },
        {
         "type": "null"
        }
       ]
      },
      "view_range": {
       "default": null,
       "description": "Optional parameter of `view` command when `path` points to a file. If none is given, the full file is shown. If provided, the file will be shown in the indicated line number range, e.g. [11, 12] will show lines 11 and 12. Indexing at 1 to start. Setting `[start_line, -1]` shows all lines from `start_line` to the end of the file.",
       "anyOf": [
        {
         "items": {
          "type": "integer"
         },
         "type": "array"
        },
        {
         "type": "null"
        }
       ]
      },
      "old_str": {
       "default": null,
       "description": "Required parameter of `str_replace` command containing the string in `path` to replace.",
       "anyOf": [
        {
         "type": "string"
        },
        {
         "type": "null"
        }
       ]
      },
      "new_str": {
       "default": null,
       "description": "Optional parameter of `str_replace` command containing the new string (if not given, no string will be added). Required parameter of `insert` command containing the string to insert.",
       "anyOf": [
        {
         "type": "string"
        },
        {
         "type": "null"
        }
       ]
      },
      "insert_line": {
       "default": null,
       "anyOf": [
        {
         "type": "integer"
        },
        {
         "type": "null"
        }
       ]
      }
     },
     "required": [
      "working_dir",
      "command"
     ],
     "type": "object"
    }
   }
  },
  {
   "type": "function",
   "function": {
    "name": "generate_sub_module_documentation",
    "description": "Delegate documentation generation of sub-modules to sub-agents. Each sub-module will be documented separately.",
    "parameters": {
     "additionalProperties": false,
     "properties": {
      "sub_module_specs": {
       "additionalProperties": {
        "items": {
         "type": "string"
        },
        "type": "array"
       },
       "description": "A dictionary mapping sub-module names to their core component IDs.\nExample: {\"authentication\": [\"auth_handler.py::AuthHandler\", \"auth_middleware.py::verify_token\"], \"database\": [\"db_client.py::DBClient\", \"models.py::UserModel\"]}\nEach key is a descriptive sub-module name, and the value is a list of component IDs from the current module's core components that belong to that sub-module.\nSub-module names must be unique across the whole wiki. A name already used by another module is\nprefixed with the current module name; a name that is already documented (plain or prefixed)\nis SKIPPED, not regenerated. The tool result reports the final file names actually saved and\nevery skipped request. Children below the configured minimum code-token size are\nmerged into a nearby sibling. Partitions with fewer than two viable children are\nrejected; document the module directly instead.",
       "type": "object",
       "properties": {}
      }
     },
     "required": [
      "sub_module_specs"
     ],
     "type": "object"
    }
   }
  }
 ]
}
## openai-compatible request of a leaf agent: tool names
[
 "read_code_components",
 "str_replace_editor"
]
## openai-compatible request for model gpt-5: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model o3-mini: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model gpt-4.1: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model claude-sonnet-4-5: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model anthropic/claude-sonnet-4: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model gemini-2.5-pro: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model deepseek-chat: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model glm-4.6: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request for model kimi-k2: what differs from gpt-4o
{
 "first_message_role": "system",
 "other_keys": {
  "max_completion_tokens": 32768,
  "stream": false,
  "tool_choice": "auto"
 },
 "tools_equal": true
}
## openai-compatible request without tools
{
 "messages": [
  {
   "role": "system",
   "content": "SYSTEM"
  },
  {
   "role": "user",
   "content": "USER"
  }
 ],
 "model": "gpt-4o",
 "max_completion_tokens": 32768,
 "stream": false
}
## gemini request with the three tools (model gemini-3-pro-preview), keys in the order sent
{
 "contents": [
  {
   "parts": [
    {
     "text": "USER"
    }
   ],
   "role": "user"
  }
 ],
 "systemInstruction": {
  "parts": [
   {
    "text": "SYSTEM"
   }
  ],
  "role": "user"
 },
 "tools": [
  {
   "functionDeclarations": [
    {
     "description": "Read the code of a given list of component ids",
     "name": "read_code_components",
     "parameters_json_schema": {
      "additionalProperties": false,
      "properties": {
       "component_ids": {
        "description": "The ids of the components to read, e.g. [\"sweagent/types.py::AgentRunResult\", \"auth/middleware.py::verify_token\"] where the part before :: is the file path and the part after :: is the component name",
        "items": {
         "type": "string"
        },
        "type": "array"
       }
      },
      "required": [
       "component_ids"
      ],
      "type": "object"
     }
    },
    {
     "description": "Custom editing tool for viewing, creating and editing files\n    * State is persistent across command calls and discussions with the user\n    * If `path` is a file, `view` displays the result of applying `cat -n`. If `path` is a directory, `view` lists non-hidden files and directories (plus `.github`) up to 2 levels deep.\n    * The `create` command cannot be used if the specified `path` already exists as a file\n    * If a `command` generates a long output, it will be truncated and marked with `<response clipped>`\n    * The `undo_edit` command will revert the last edit made to the file at `path`\n    * Only `view` command is allowed when `working_dir` is `repo`.",
     "name": "str_replace_editor",
     "parameters_json_schema": {
      "additionalProperties": false,
      "properties": {
       "working_dir": {
        "description": "The working directory to use. Choose `repo` to view repository files (source code, and build/CI/container/manifest/config artifacts such as Dockerfile, Makefile, .github/workflows/*.yml, pyproject.toml), or `docs` to work with the generated documentation files.",
        "enum": [
         "repo",
         "docs"
        ],
        "type": "string"
       },
       "command": {
        "description": "The command to run. Allowed options are: `view`, `create`, `str_replace`, `insert`, `undo_edit`.",
        "enum": [
         "view",
         "create",
         "str_replace",
         "insert",
         "undo_edit"
        ],
        "type": "string"
       },
       "path": {
        "default": null,
        "description": "Path to file or directory, e.g. `./chat_core.md` or `./agents/`",
        "anyOf": [
         {
          "type": "string"
         },
         {
          "type": "null"
         }
        ]
       },
       "file": {
        "default": null,
        "description": "Alias for `path` parameter (for compatibility with some models)",
        "anyOf": [
         {
          "type": "string"
         },
         {
          "type": "null"
         }
        ]
       },
       "file_text": {
        "default": null,
        "description": "Required parameter of `create` command, with the content of the file to be created.",
        "anyOf": [
         {
          "type": "string"
         },
         {
          "type": "null"
         }
        ]
       },
       "view_range": {
        "default": null,
        "description": "Optional parameter of `view` command when `path` points to a file. If none is given, the full file is shown. If provided, the file will be shown in the indicated line number range, e.g. [11, 12] will show lines 11 and 12. Indexing at 1 to start. Setting `[start_line, -1]` shows all lines from `start_line` to the end of the file.",
        "anyOf": [
         {
          "items": {
           "type": "integer"
          },
          "type": "array"
         },
         {
          "type": "null"
         }
        ]
       },
       "old_str": {
        "default": null,
        "description": "Required parameter of `str_replace` command containing the string in `path` to replace.",
        "anyOf": [
         {
          "type": "string"
         },
         {
          "type": "null"
         }
        ]
       },
       "new_str": {
        "default": null,
        "description": "Optional parameter of `str_replace` command containing the new string (if not given, no string will be added). Required parameter of `insert` command containing the string to insert.",
        "anyOf": [
         {
          "type": "string"
         },
         {
          "type": "null"
         }
        ]
       },
       "insert_line": {
        "default": null,
        "anyOf": [
         {
          "type": "integer"
         },
         {
          "type": "null"
         }
        ]
       }
      },
      "required": [
       "working_dir",
       "command"
      ],
      "type": "object"
     }
    },
    {
     "description": "Delegate documentation generation of sub-modules to sub-agents. Each sub-module will be documented separately.",
     "name": "generate_sub_module_documentation",
     "parameters_json_schema": {
      "additionalProperties": false,
      "properties": {
       "sub_module_specs": {
        "additionalProperties": {
         "items": {
          "type": "string"
         },
         "type": "array"
        },
        "description": "A dictionary mapping sub-module names to their core component IDs.\nExample: {\"authentication\": [\"auth_handler.py::AuthHandler\", \"auth_middleware.py::verify_token\"], \"database\": [\"db_client.py::DBClient\", \"models.py::UserModel\"]}\nEach key is a descriptive sub-module name, and the value is a list of component IDs from the current module's core components that belong to that sub-module.\nSub-module names must be unique across the whole wiki. A name already used by another module is\nprefixed with the current module name; a name that is already documented (plain or prefixed)\nis SKIPPED, not regenerated. The tool result reports the final file names actually saved and\nevery skipped request. Children below the configured minimum code-token size are\nmerged into a nearby sibling. Partitions with fewer than two viable children are\nrejected; document the module directly instead.",
        "type": "object"
       }
      },
      "required": [
       "sub_module_specs"
      ],
      "type": "object"
     }
    }
   ]
  }
 ],
 "toolConfig": {
  "functionCallingConfig": {
   "mode": "AUTO"
  }
 },
 "generationConfig": {
  "maxOutputTokens": 32768,
  "responseModalities": [
   "TEXT"
  ]
 }
}
## gemini request for model gemini-2.5-pro: what differs
{
 "other_keys": {
  "generationConfig": {
   "maxOutputTokens": 32768,
   "responseModalities": [
    "TEXT"
   ]
  },
  "systemInstruction": {
   "parts": [
    {
     "text": "SYSTEM"
    }
   ],
   "role": "user"
  },
  "toolConfig": {
   "functionCallingConfig": {
    "mode": "AUTO"
   }
  }
 },
 "tools_equal": true
}
## gemini request for model gemini-2.5-flash: what differs
{
 "other_keys": {
  "generationConfig": {
   "maxOutputTokens": 32768,
   "responseModalities": [
    "TEXT"
   ]
  },
  "systemInstruction": {
   "parts": [
    {
     "text": "SYSTEM"
    }
   ],
   "role": "user"
  },
  "toolConfig": {
   "functionCallingConfig": {
    "mode": "AUTO"
   }
  }
 },
 "tools_equal": true
}
## gemini request for model gemini-3-flash-preview: what differs
{
 "other_keys": {
  "generationConfig": {
   "maxOutputTokens": 32768,
   "responseModalities": [
    "TEXT"
   ]
  },
  "systemInstruction": {
   "parts": [
    {
     "text": "SYSTEM"
    }
   ],
   "role": "user"
  },
  "toolConfig": {
   "functionCallingConfig": {
    "mode": "AUTO"
   }
  }
 },
 "tools_equal": true
}
## gemini request without tools
{
 "contents": [
  {
   "parts": [
    {
     "text": "USER"
    }
   ],
   "role": "user"
  }
 ],
 "systemInstruction": {
  "parts": [
   {
    "text": "SYSTEM"
   }
  ],
  "role": "user"
 },
 "generationConfig": {
  "maxOutputTokens": 32768,
  "responseModalities": [
   "TEXT"
  ]
 }
}"###;

fn project_tool_definitions(title: &str, v: &mut Value) {
    if title.starts_with("definition of ") {
        if let Value::Object(m) = v {
            m.shift_remove("kind");
            m.shift_remove("sequential");
            m.shift_remove("takes_ctx");
        }
    }
}

#[test]
fn tool_definitions() {
    let _env = clean_env();
    let tools = vec![
        read_code_components_tool(),
        str_replace_editor_tool(),
        generate_sub_module_documentation_tool(),
    ];
    let mut p = Printed::default();
    for tool in &tools {
        let d = tool.tool_def();
        p.show(
            &format!("definition of {}", d.name),
            &json!({"name": d.name, "description": opt_str(&d.description),
            "parameters_json_schema": d.parameters_json_schema, "strict": d.strict,
            "max_retries_before_any_agent": tool.max_retries}),
        );
    }
    for tool in &tools {
        let schema = tool.tool_def().parameters_json_schema;
        let keys: Vec<String> = schema.as_object().unwrap().keys().cloned().collect();
        let props: Vec<String> = schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let mut v = Dict::new();
        v.insert("schema_keys".into(), json!(keys));
        v.insert("properties".into(), json!(props));
        p.show_unsorted(
            &format!("key order of the schema of {}", tool.name),
            &Value::Object(v),
        );
    }
    // The first request of `Agent(model, system_prompt="SYSTEM", tools=..).run("USER")`: the system and the
    // user prompt, the agent's tools and the model's settings.
    let first = vec![ModelMessage::Request(ModelRequest::new(vec![
        ModelRequestPart::SystemPrompt(SystemPromptPart::new("SYSTEM")),
        ModelRequestPart::UserPrompt(UserPromptPart::new("USER")),
    ]))];
    let params = |tools: &[Tool<_>]| ModelRequestParameters {
        function_tools: tools.iter().map(|t| t.tool_def()).collect(),
    };
    let openai_body = |name: &str, tools: &[Tool<_>]| -> Value {
        let model = OpenAIChatModel::new(
            name,
            OpenAIProvider::new(Some("https://llm.example/v1"), Some("k")).unwrap(),
            Some(ModelSettings::max_tokens(32768)),
        );
        let settings = model.settings();
        let params = params(tools);
        let messages = model
            .map_messages(&first, &params, settings.as_ref())
            .unwrap();
        model.request_body(messages, settings.as_ref(), &params)
    };
    let google_body = |tools: &[Tool<_>]| -> Value {
        let settings = Some(ModelSettings::max_tokens(32768));
        codewiki::deps::pydantic_ai::google_request_body(&first, settings.as_ref(), &params(tools))
            .unwrap()
    };
    let base = openai_body("gpt-4o", &tools);
    p.show_unsorted(
        "openai-compatible request with the three tools (model gpt-4o), keys in the order sent",
        &base,
    );
    let leaf = openai_body("gpt-4o", &tools[..2]);
    let names: Vec<Value> = leaf["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].clone())
        .collect();
    p.show(
        "openai-compatible request of a leaf agent: tool names",
        &Value::Array(names),
    );
    for name in [
        "gpt-5",
        "o3-mini",
        "gpt-4.1",
        "claude-sonnet-4-5",
        "anthropic/claude-sonnet-4",
        "gemini-2.5-pro",
        "deepseek-chat",
        "glm-4.6",
        "kimi-k2",
    ] {
        let body = openai_body(name, &tools);
        let other: Dict = body
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| !["tools", "messages", "model"].contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        p.show(&format!("openai-compatible request for model {name}: what differs from gpt-4o"), &json!({
            "tools_equal": body["tools"] == base["tools"], "first_message_role": body["messages"][0]["role"],
            "other_keys": other}));
    }
    p.show_unsorted(
        "openai-compatible request without tools",
        &openai_body("gpt-4o", &[]),
    );
    let gbase = google_body(&tools);
    p.show_unsorted(
        "gemini request with the three tools (model gemini-3-pro-preview), keys in the order sent",
        &gbase,
    );
    for name in [
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-3-flash-preview",
    ] {
        // The model name is not in the body (it is in the URL).
        let body = google_body(&tools);
        let other: Dict = body
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| !["tools", "contents"].contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        p.show(
            &format!("gemini request for model {name}: what differs"),
            &json!({
            "tools_equal": body["tools"] == gbase["tools"], "other_keys": other}),
        );
    }
    p.show_unsorted("gemini request without tools", &google_body(&[]));
    compare(
        "tool_definitions",
        RECORDED_TOOL_DEFINITIONS,
        &p,
        project_tool_definitions,
    );
}

// =====================================================================================================
// agent_loop.py

const RECORDED_AGENT_LOOP: &str = r###"## ToolCallPart built with a dict
{
 "args": {
  "command": "create",
  "path": "./a.md"
 },
 "args_as_dict": {
  "command": "create",
  "path": "./a.md"
 },
 "args_as_json_str": "{\"command\":\"create\",\"path\":\"./a.md\"}",
 "id": "pyd_ai_<id>",
 "tool_name": "str_replace_editor"
}
## ToolCallPart.args_as_dict of json text
{
 "command": "view",
 "path": "x"
}
## ToolCallPart.args_as_dict of empty text
{}
## ToolCallPart.args_as_dict of none
{}
## ToolCallPart.args_as_dict of json list
{
 "INVALID_JSON": "[1, 2]"
}
## ToolCallPart.args_as_dict of broken json
{
 "INVALID_JSON": "{\"command\": "
}
## ToolCallPart.args_as_dict of json null
{
 "INVALID_JSON": "null"
}
## ModelResponse defaults
{
 "finish_reason": null,
 "kind": "response",
 "model_name": null,
 "text_part": [
  "ok",
  "text"
 ],
 "usage": {
  "cache_audio_read_tokens": 0,
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_audio_tokens": 0,
  "input_tokens": 0,
  "output_audio_tokens": 0,
  "output_tokens": 0
 }
}
## RequestUsage
{
 "fields": {
  "cache_audio_read_tokens": 0,
  "cache_read_tokens": 40,
  "cache_write_tokens": 0,
  "details": {},
  "input_audio_tokens": 0,
  "input_tokens": 100,
  "output_audio_tokens": 0,
  "output_tokens": 20
 },
 "has_values": true,
 "requests": 1,
 "total_tokens": 120
}
## RetryPromptPart.model_response of text
"try again\n\nFix the errors and try again."
## RetryPromptPart.model_response of text without tool
"Validation feedback:\nPlease return text.\n\nFix the errors and try again."
## RetryPromptPart.model_response of errors
"1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again."
## ToolReturnPart
{
 "content": "result text",
 "model_response_str": "result text",
 "tool_call_id": "id1",
 "tool_name": "t"
}
## text only
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "Here is the documentation: ...",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "n_new_messages": 2,
 "output": "Here is the documentation: ...",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 56,
  "output_tokens": 5,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 61
 },
 "usage_is_a_method": true
}
## tool call then text
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./repo.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./repo.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./repo.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./repo.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "done",
 "tool_events": [
  [
   "editor",
   "create",
   "./repo.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 118,
  "output_tokens": 27,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 145
 },
 "usage_is_a_method": true
}
## text and tool call in one response
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "I will write.",
     "kind": "text"
    },
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./repo.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./repo.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "content": "I will write.",
      "kind": "text"
     },
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./repo.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./repo.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "done",
 "tool_events": [
  [
   "editor",
   "create",
   "./repo.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 118,
  "output_tokens": 35,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 153
 },
 "usage_is_a_method": true
}
## two text parts
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "one",
     "kind": "text"
    },
    {
     "content": "two",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "n_new_messages": 2,
 "output": "onetwo",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 56,
  "output_tokens": 2,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 58
 },
 "usage_is_a_method": true
}
## two tool calls in one response run together
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "component_ids": [
       "a"
      ]
     },
     "kind": "tool-call",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    },
    {
     "args": {
      "component_ids": [
       "b"
      ]
     },
     "kind": "tool-call",
     "tool_call_id": "r2",
     "tool_name": "read_code_components"
    },
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./x.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c3",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "# Component a not found",
     "kind": "tool-return",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    },
    {
     "content": "# Component b not found",
     "kind": "tool-return",
     "tool_call_id": "r2",
     "tool_name": "read_code_components"
    },
    {
     "content": "File created successfully at: ./x.md",
     "kind": "tool-return",
     "tool_call_id": "c3",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "component_ids": [
        "a"
       ]
      },
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     },
     {
      "args": {
       "component_ids": [
        "b"
       ]
      },
      "kind": "tool-call",
      "tool_call_id": "r2",
      "tool_name": "read_code_components"
     },
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./x.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c3",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "# Component a not found",
      "kind": "tool-return",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     },
     {
      "content": "# Component b not found",
      "kind": "tool-return",
      "tool_call_id": "r2",
      "tool_name": "read_code_components"
     },
     {
      "content": "File created successfully at: ./x.md",
      "kind": "tool-return",
      "tool_call_id": "c3",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "done",
 "tool_events": [
  [
   "read start",
   [
    "a"
   ]
  ],
  [
   "read start",
   [
    "b"
   ]
  ],
  [
   "editor",
   "create",
   "./x.md",
   null,
   null
  ],
  [
   "read end",
   [
    "a"
   ]
  ],
  [
   "read end",
   [
    "b"
   ]
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 128,
  "output_tokens": 51,
  "requests": 2,
  "tool_calls": 3,
  "total_tokens": 179
 },
 "usage_is_a_method": true
}
## tool call id made by the library
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "component_ids": []
     },
     "kind": "tool-call",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "",
     "kind": "tool-return",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "component_ids": []
      },
      "kind": "tool-call",
      "tool_call_id": "pyd_ai_<id>",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "",
      "kind": "tool-return",
      "tool_call_id": "pyd_ai_<id>",
      "tool_name": "read_code_components"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "done",
 "tool_events": [
  [
   "read start",
   []
  ],
  [
   "read end",
   []
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 112,
  "output_tokens": 9,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 121
 },
 "usage_is_a_method": true
}
## arguments given as json text
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": "{\"component_ids\": [\"a\"]}",
     "kind": "tool-call",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "# Component a not found",
     "kind": "tool-return",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": "{\"component_ids\": [\"a\"]}",
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "# Component a not found",
      "kind": "tool-return",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "done",
 "tool_events": [
  [
   "read start",
   [
    "a"
   ]
  ],
  [
   "read end",
   [
    "a"
   ]
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 117,
  "output_tokens": 13,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 130
 },
 "usage_is_a_method": true
}
## the tool refuses in its answer (a normal tool return)
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "#",
      "path": "x.md",
      "working_dir": "repo"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "The `view` command is the only allowed command when `working_dir` is `repo`.",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "I wrote it",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "#",
       "path": "x.md",
       "working_dir": "repo"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "The `view` command is the only allowed command when `working_dir` is `repo`.",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "I wrote it",
 "tool_events": [
  [
   "editor",
   "create",
   "x.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 125,
  "output_tokens": 27,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 152
 },
 "usage_is_a_method": true
}
## missing required arguments
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "giving up",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "giving up",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 142,
  "output_tokens": 12,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 154
 },
 "usage_is_a_method": true
}
## wrong literal and wrong types
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "delete",
      "insert_line": "x",
      "path": 3,
      "view_range": "abc",
      "working_dir": "tmp"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": "tmp",
       "loc": [
        "working_dir"
       ],
       "msg": "Input should be 'repo' or 'docs'",
       "type": "literal_error"
      },
      {
       "input": "delete",
       "loc": [
        "command"
       ],
       "msg": "Input should be 'view', 'create', 'str_replace', 'insert' or 'undo_edit'",
       "type": "literal_error"
      },
      {
       "input": 3,
       "loc": [
        "path"
       ],
       "msg": "Input should be a valid string",
       "type": "string_type"
      },
      {
       "input": "abc",
       "loc": [
        "view_range"
       ],
       "msg": "Input should be a valid list",
       "type": "list_type"
      },
      {
       "input": "x",
       "loc": [
        "insert_line"
       ],
       "msg": "Input should be a valid integer, unable to parse string as an integer",
       "type": "int_parsing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "5 validation errors:\n```json\n[\n  {\n    \"type\": \"literal_error\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Input should be 'repo' or 'docs'\",\n    \"input\": \"tmp\"\n  },\n  {\n    \"type\": \"literal_error\",\n    \"loc\": [\n      \"command\"\n    ],\n    \"msg\": \"Input should be 'view', 'create', 'str_replace', 'insert' or 'undo_edit'\",\n    \"input\": \"delete\"\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"path\"\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 3\n  },\n  {\n    \"type\": \"list_type\",\n    \"loc\": [\n      \"view_range\"\n    ],\n    \"msg\": \"Input should be a valid list\",\n    \"input\": \"abc\"\n  },\n  {\n    \"type\": \"int_parsing\",\n    \"loc\": [\n      \"insert_line\"\n    ],\n    \"msg\": \"Input should be a valid integer, unable to parse string as an integer\",\n    \"input\": \"x\"\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "delete",
       "insert_line": "x",
       "path": 3,
       "view_range": "abc",
       "working_dir": "tmp"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": "tmp",
        "loc": [
         "working_dir"
        ],
        "msg": "Input should be 'repo' or 'docs'",
        "type": "literal_error"
       },
       {
        "input": "delete",
        "loc": [
         "command"
        ],
        "msg": "Input should be 'view', 'create', 'str_replace', 'insert' or 'undo_edit'",
        "type": "literal_error"
       },
       {
        "input": 3,
        "loc": [
         "path"
        ],
        "msg": "Input should be a valid string",
        "type": "string_type"
       },
       {
        "input": "abc",
        "loc": [
         "view_range"
        ],
        "msg": "Input should be a valid list",
        "type": "list_type"
       },
       {
        "input": "x",
        "loc": [
         "insert_line"
        ],
        "msg": "Input should be a valid integer, unable to parse string as an integer",
        "type": "int_parsing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "5 validation errors:\n```json\n[\n  {\n    \"type\": \"literal_error\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Input should be 'repo' or 'docs'\",\n    \"input\": \"tmp\"\n  },\n  {\n    \"type\": \"literal_error\",\n    \"loc\": [\n      \"command\"\n    ],\n    \"msg\": \"Input should be 'view', 'create', 'str_replace', 'insert' or 'undo_edit'\",\n    \"input\": \"delete\"\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"path\"\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 3\n  },\n  {\n    \"type\": \"list_type\",\n    \"loc\": [\n      \"view_range\"\n    ],\n    \"msg\": \"Input should be a valid list\",\n    \"input\": \"abc\"\n  },\n  {\n    \"type\": \"int_parsing\",\n    \"loc\": [\n      \"insert_line\"\n    ],\n    \"msg\": \"Input should be a valid integer, unable to parse string as an integer\",\n    \"input\": \"x\"\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 221,
  "output_tokens": 27,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 248
 },
 "usage_is_a_method": true
}
## argument not in the schema
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "view",
      "extra": 1,
      "path": "a.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": 1,
       "loc": [
        "extra"
       ],
       "msg": "Extra inputs are not permitted",
       "type": "extra_forbidden"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"extra_forbidden\",\n    \"loc\": [\n      \"extra\"\n    ],\n    \"msg\": \"Extra inputs are not permitted\",\n    \"input\": 1\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "view",
       "extra": 1,
       "path": "a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": 1,
        "loc": [
         "extra"
        ],
        "msg": "Extra inputs are not permitted",
        "type": "extra_forbidden"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"extra_forbidden\",\n    \"loc\": [\n      \"extra\"\n    ],\n    \"msg\": \"Extra inputs are not permitted\",\n    \"input\": 1\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 142,
  "output_tokens": 23,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 165
 },
 "usage_is_a_method": true
}
## view_range and insert_line given as json text
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "view",
      "insert_line": "7",
      "path": "a.md",
      "view_range": "[1, 5]",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "view",
       "insert_line": "7",
       "path": "a.md",
       "view_range": "[1, 5]",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [
  [
   "editor",
   "view",
   "a.md",
   [
    1,
    5
   ],
   7
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 118,
  "output_tokens": 31,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 149
 },
 "usage_is_a_method": true
}
## view_range items given as text and whole float
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "view",
      "path": "a.md",
      "view_range": [
       "1",
       5.0
      ],
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "view",
       "path": "a.md",
       "view_range": [
        "1",
        5.0
       ],
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [
  [
   "editor",
   "view",
   "a.md",
   [
    1,
    5
   ],
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 118,
  "output_tokens": 29,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 147
 },
 "usage_is_a_method": true
}
## insert_line with a fraction
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "view",
      "insert_line": 2.5,
      "path": "a.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": 2.5,
       "loc": [
        "insert_line"
       ],
       "msg": "Input should be a valid integer, got a number with a fractional part",
       "type": "int_from_float"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"int_from_float\",\n    \"loc\": [\n      \"insert_line\"\n    ],\n    \"msg\": \"Input should be a valid integer, got a number with a fractional part\",\n    \"input\": 2.5\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "view",
       "insert_line": 2.5,
       "path": "a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": 2.5,
        "loc": [
         "insert_line"
        ],
        "msg": "Input should be a valid integer, got a number with a fractional part",
        "type": "int_from_float"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"int_from_float\",\n    \"loc\": [\n      \"insert_line\"\n    ],\n    \"msg\": \"Input should be a valid integer, got a number with a fractional part\",\n    \"input\": 2.5\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 151,
  "output_tokens": 25,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 176
 },
 "usage_is_a_method": true
}
## explicit nulls for optional arguments
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "view",
      "file": null,
      "old_str": null,
      "path": "a.md",
      "view_range": null,
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "view",
       "file": null,
       "old_str": null,
       "path": "a.md",
       "view_range": null,
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [
  [
   "editor",
   "view",
   "a.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 118,
  "output_tokens": 31,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 149
 },
 "usage_is_a_method": true
}
## path given as a number, file_text as a bool
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "view",
      "file_text": true,
      "path": 3,
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": 3,
       "loc": [
        "path"
       ],
       "msg": "Input should be a valid string",
       "type": "string_type"
      },
      {
       "input": true,
       "loc": [
        "file_text"
       ],
       "msg": "Input should be a valid string",
       "type": "string_type"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "2 validation errors:\n```json\n[\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"path\"\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 3\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"file_text\"\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": true\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "view",
       "file_text": true,
       "path": 3,
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": 3,
        "loc": [
         "path"
        ],
        "msg": "Input should be a valid string",
        "type": "string_type"
       },
       {
        "input": true,
        "loc": [
         "file_text"
        ],
        "msg": "Input should be a valid string",
        "type": "string_type"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "2 validation errors:\n```json\n[\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"path\"\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 3\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"file_text\"\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": true\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 160,
  "output_tokens": 21,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 181
 },
 "usage_is_a_method": true
}
## component_ids given as one string
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "component_ids": "a.py::A"
     },
     "kind": "tool-call",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": "a.py::A",
       "loc": [
        "component_ids"
       ],
       "msg": "Input should be a valid list",
       "type": "list_type"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"list_type\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Input should be a valid list\",\n    \"input\": \"a.py::A\"\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "component_ids": "a.py::A"
      },
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": "a.py::A",
        "loc": [
         "component_ids"
        ],
        "msg": "Input should be a valid list",
        "type": "list_type"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"list_type\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Input should be a valid list\",\n    \"input\": \"a.py::A\"\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 145,
  "output_tokens": 15,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 160
 },
 "usage_is_a_method": true
}
## component_ids with numbers
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "component_ids": [
       "a",
       1,
       null
      ]
     },
     "kind": "tool-call",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": 1,
       "loc": [
        "component_ids",
        1
       ],
       "msg": "Input should be a valid string",
       "type": "string_type"
      },
      {
       "input": null,
       "loc": [
        "component_ids",
        2
       ],
       "msg": "Input should be a valid string",
       "type": "string_type"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "2 validation errors:\n```json\n[\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"component_ids\",\n      1\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 1\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"component_ids\",\n      2\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": null\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "component_ids": [
        "a",
        1,
        null
       ]
      },
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": 1,
        "loc": [
         "component_ids",
         1
        ],
        "msg": "Input should be a valid string",
        "type": "string_type"
       },
       {
        "input": null,
        "loc": [
         "component_ids",
         2
        ],
        "msg": "Input should be a valid string",
        "type": "string_type"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "2 validation errors:\n```json\n[\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"component_ids\",\n      1\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 1\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"component_ids\",\n      2\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": null\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 162,
  "output_tokens": 15,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 177
 },
 "usage_is_a_method": true
}
## sub_module_specs wrong shape
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "sub_module_specs": {
       "auth": "a.py::A",
       "db": [
        "b.py::B",
        3
       ]
      }
     },
     "kind": "tool-call",
     "tool_call_id": "s1",
     "tool_name": "generate_sub_module_documentation"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": "a.py::A",
       "loc": [
        "sub_module_specs",
        "auth"
       ],
       "msg": "Input should be a valid list",
       "type": "list_type"
      },
      {
       "input": 3,
       "loc": [
        "sub_module_specs",
        "db",
        1
       ],
       "msg": "Input should be a valid string",
       "type": "string_type"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "2 validation errors:\n```json\n[\n  {\n    \"type\": \"list_type\",\n    \"loc\": [\n      \"sub_module_specs\",\n      \"auth\"\n    ],\n    \"msg\": \"Input should be a valid list\",\n    \"input\": \"a.py::A\"\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"sub_module_specs\",\n      \"db\",\n      1\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 3\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "s1",
     "tool_name": "generate_sub_module_documentation"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "sub_module_specs": {
        "auth": "a.py::A",
        "db": [
         "b.py::B",
         3
        ]
       }
      },
      "kind": "tool-call",
      "tool_call_id": "s1",
      "tool_name": "generate_sub_module_documentation"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": "a.py::A",
        "loc": [
         "sub_module_specs",
         "auth"
        ],
        "msg": "Input should be a valid list",
        "type": "list_type"
       },
       {
        "input": 3,
        "loc": [
         "sub_module_specs",
         "db",
         1
        ],
        "msg": "Input should be a valid string",
        "type": "string_type"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "2 validation errors:\n```json\n[\n  {\n    \"type\": \"list_type\",\n    \"loc\": [\n      \"sub_module_specs\",\n      \"auth\"\n    ],\n    \"msg\": \"Input should be a valid list\",\n    \"input\": \"a.py::A\"\n  },\n  {\n    \"type\": \"string_type\",\n    \"loc\": [\n      \"sub_module_specs\",\n      \"db\",\n      1\n    ],\n    \"msg\": \"Input should be a valid string\",\n    \"input\": 3\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "s1",
      "tool_name": "generate_sub_module_documentation"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 165,
  "output_tokens": 29,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 194
 },
 "usage_is_a_method": true
}
## sub_module_specs given as json text
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "sub_module_specs": "{\"auth\": [\"a.py::A\"]}"
     },
     "kind": "tool-call",
     "tool_call_id": "s1",
     "tool_name": "generate_sub_module_documentation"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": "{\"auth\": [\"a.py::A\"]}",
       "loc": [
        "sub_module_specs"
       ],
       "msg": "Input should be a valid dictionary",
       "type": "dict_type"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"dict_type\",\n    \"loc\": [\n      \"sub_module_specs\"\n    ],\n    \"msg\": \"Input should be a valid dictionary\",\n    \"input\": \"{\\\"auth\\\": [\\\"a.py::A\\\"]}\"\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "s1",
     "tool_name": "generate_sub_module_documentation"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "sub_module_specs": "{\"auth\": [\"a.py::A\"]}"
      },
      "kind": "tool-call",
      "tool_call_id": "s1",
      "tool_name": "generate_sub_module_documentation"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": "{\"auth\": [\"a.py::A\"]}",
        "loc": [
         "sub_module_specs"
        ],
        "msg": "Input should be a valid dictionary",
        "type": "dict_type"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"dict_type\",\n    \"loc\": [\n      \"sub_module_specs\"\n    ],\n    \"msg\": \"Input should be a valid dictionary\",\n    \"input\": \"{\\\"auth\\\": [\\\"a.py::A\\\"]}\"\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "s1",
      "tool_name": "generate_sub_module_documentation"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 149,
  "output_tokens": 23,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 172
 },
 "usage_is_a_method": true
}
## arguments not an object
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": "[1, 2]",
     "kind": "tool-call",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": [
        1,
        2
       ],
       "loc": [],
       "msg": "Input should be an object",
       "type": "dict_type"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"dict_type\",\n    \"loc\": [],\n    \"msg\": \"Input should be an object\",\n    \"input\": [\n      1,\n      2\n    ]\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": "[1, 2]",
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": [
         1,
         2
        ],
        "loc": [],
        "msg": "Input should be an object",
        "type": "dict_type"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"dict_type\",\n    \"loc\": [],\n    \"msg\": \"Input should be an object\",\n    \"input\": [\n      1,\n      2\n    ]\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 143,
  "output_tokens": 7,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 150
 },
 "usage_is_a_method": true
}
## arguments empty text
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": "",
     "kind": "tool-call",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {},
       "loc": [
        "component_ids"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {}\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": "",
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {},
        "loc": [
         "component_ids"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {}\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 139,
  "output_tokens": 5,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 144
 },
 "usage_is_a_method": true
}
## unknown tool
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "p": 1
     },
     "kind": "tool-call",
     "tool_call_id": "u1",
     "tool_name": "write_file"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "Unknown tool name: 'write_file'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'",
     "kind": "retry-prompt",
     "model_response": "Unknown tool name: 'write_file'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'\n\nFix the errors and try again.",
     "tool_call_id": "u1",
     "tool_name": "write_file"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "p": 1
      },
      "kind": "tool-call",
      "tool_call_id": "u1",
      "tool_name": "write_file"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "Unknown tool name: 'write_file'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'",
      "kind": "retry-prompt",
      "model_response": "Unknown tool name: 'write_file'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'\n\nFix the errors and try again.",
      "tool_call_id": "u1",
      "tool_name": "write_file"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 128,
  "output_tokens": 9,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 137
 },
 "usage_is_a_method": true
}
## rejected more often than retries=1
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "cause": {
   "str": "1 validation error for str_replace_editor\nworking_dir\n  Field required [type=missing, input_value={'command': 'create'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing",
   "type": "ValidationError"
  },
  "str": "Tool 'str_replace_editor' exceeded max retries count of 1",
  "type": "UnexpectedModelBehavior"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "tool_events": []
}
## rejected exactly retries=2 times then fine
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./a.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 4,
 "n_new_messages": 8,
 "output": "done",
 "tool_events": [
  [
   "editor",
   "create",
   "./a.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 380,
  "output_tokens": 62,
  "requests": 4,
  "tool_calls": 1,
  "total_tokens": 442
 },
 "usage_is_a_method": true
}
## retries=0 and one rejected call
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "cause": {
   "str": "1 validation error for str_replace_editor\nworking_dir\n  Field required [type=missing, input_value={'command': 'create'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing",
   "type": "ValidationError"
  },
  "str": "Tool 'str_replace_editor' exceeded max retries count of 0",
  "type": "UnexpectedModelBehavior"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "tool_events": []
}
## unknown tool more often than retries=1
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "cause": {
   "str": "Unknown tool name: 'nope'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'",
   "type": "ModelRetry"
  },
  "str": "Tool 'nope' exceeded max retries count of 1",
  "type": "UnexpectedModelBehavior"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {},
      "kind": "tool-call",
      "tool_call_id": "u1",
      "tool_name": "nope"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "Unknown tool name: 'nope'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'",
      "kind": "retry-prompt",
      "model_response": "Unknown tool name: 'nope'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'\n\nFix the errors and try again.",
      "tool_call_id": "u1",
      "tool_name": "nope"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "tool_events": []
}
## rejections of two tools are counted apart
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {},
     "kind": "tool-call",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {},
       "loc": [
        "component_ids"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {}\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "r1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {},
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {},
        "loc": [
         "component_ids"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {}\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {},
      "kind": "tool-call",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {},
        "loc": [
         "component_ids"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {}\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "r1",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 4,
 "n_new_messages": 8,
 "output": "done",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 398,
  "output_tokens": 37,
  "requests": 4,
  "tool_calls": 0,
  "total_tokens": 435
 },
 "usage_is_a_method": true
}
## a good call resets the count of that tool
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./a.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./b.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./b.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./b.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./b.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./b.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./b.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 6,
 "n_new_messages": 12,
 "output": "done",
 "tool_events": [
  [
   "editor",
   "create",
   "./a.md",
   null,
   null
  ],
  [
   "editor",
   "create",
   "./b.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 642,
  "output_tokens": 165,
  "requests": 6,
  "tool_calls": 2,
  "total_tokens": 807
 },
 "usage_is_a_method": true
}
## default retries (none given) and two rejected calls
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "cause": {
   "str": "1 validation error for str_replace_editor\nworking_dir\n  Field required [type=missing, input_value={'command': 'create'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing",
   "type": "ValidationError"
  },
  "str": "Tool 'str_replace_editor' exceeded max retries count of 1",
  "type": "UnexpectedModelBehavior"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "tool_events": []
}
## shared Tool objects: first agent has retries=3
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "command": "create"
       },
       "loc": [
        "working_dir"
       ],
       "msg": "Field required",
       "type": "missing"
      }
     ],
     "kind": "retry-prompt",
     "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 142,
  "output_tokens": 11,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 153
 },
 "usage_is_a_method": true
}
## shared Tool objects: a later agent with retries=1 still gets 3
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "cause": {
   "str": "1 validation error for str_replace_editor\nworking_dir\n  Field required [type=missing, input_value={'command': 'create'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing",
   "type": "ValidationError"
  },
  "str": "Tool 'str_replace_editor' exceeded max retries count of 3",
  "type": "UnexpectedModelBehavior"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": [
       {
        "input": {
         "command": "create"
        },
        "loc": [
         "working_dir"
        ],
        "msg": "Field required",
        "type": "missing"
       }
      ],
      "kind": "retry-prompt",
      "model_response": "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 4,
 "tool_events": []
}
## text with a tool call, then an empty response
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "I will write.",
     "kind": "text"
    },
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./a.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": []
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "content": "I will write.",
      "kind": "text"
     },
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "I will write.",
 "tool_events": [
  [
   "editor",
   "create",
   "./a.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 118,
  "output_tokens": 34,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 152
 },
 "usage_is_a_method": true
}
## empty response then text
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": []
  },
  {
   "kind": "request",
   "parts": []
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "now",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": []
   },
   {
    "kind": "request",
    "parts": []
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "now",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 112,
  "output_tokens": 1,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 113
 },
 "usage_is_a_method": true
}
## empty responses beyond retries=1
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "str": "Exceeded maximum output retries (1)",
  "type": "UnexpectedModelBehavior"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": []
   },
   {
    "kind": "request",
    "parts": []
   }
  ]
 ],
 "model_calls": 2,
 "tool_events": []
}
## empty text part
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "",
     "kind": "text"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "Please return text or call a tool.",
     "kind": "retry-prompt",
     "model_response": "Validation feedback:\nPlease return text or call a tool.\n\nFix the errors and try again.",
     "tool_call_id": "pyd_ai_<id>"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "now",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "content": "",
      "kind": "text"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "Please return text or call a tool.",
      "kind": "retry-prompt",
      "model_response": "Validation feedback:\nPlease return text or call a tool.\n\nFix the errors and try again.",
      "tool_call_id": "pyd_ai_<id>"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "now",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 128,
  "output_tokens": 1,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 129
 },
 "usage_is_a_method": true
}
## empty response after a tool call
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./a.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": []
  },
  {
   "kind": "request",
   "parts": []
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": []
   },
   {
    "kind": "request",
    "parts": []
   }
  ]
 ],
 "model_calls": 3,
 "n_new_messages": 6,
 "output": "done",
 "tool_events": [
  [
   "editor",
   "create",
   "./a.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 180,
  "output_tokens": 40,
  "requests": 3,
  "tool_calls": 1,
  "total_tokens": 220
 },
 "usage_is_a_method": true
}
## request_limit=2 reached
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "str": "The next request would exceed the request_limit of 2",
  "type": "UsageLimitExceeded"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "component_ids": [
        "a"
       ]
      },
      "kind": "tool-call",
      "tool_call_id": "r0",
      "tool_name": "read_code_components"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "# Component a not found",
      "kind": "tool-return",
      "tool_call_id": "r0",
      "tool_name": "read_code_components"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "tool_events": [
  [
   "read start",
   [
    "a"
   ]
  ],
  [
   "read end",
   [
    "a"
   ]
  ],
  [
   "read start",
   [
    "a"
   ]
  ],
  [
   "read end",
   [
    "a"
   ]
  ]
 ]
}
## request_limit=1 and one request
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "n_new_messages": 2,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 56,
  "output_tokens": 1,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 57
 },
 "usage_is_a_method": true
}
## request_limit=0
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "str": "The next request would exceed the request_limit of 0",
  "type": "UsageLimitExceeded"
 },
 "messages_seen_by_model": [],
 "model_calls": 0,
 "tool_events": []
}
## first run ends with text
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "Here is the documentation: ...",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "n_new_messages": 2,
 "output": "Here is the documentation: ...",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 56,
  "output_tokens": 5,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 61
 },
 "usage_is_a_method": true
}
## second run with message_history
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "Here is the documentation: ...",
     "kind": "text"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "You finished without creating `repo.md`.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./repo.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./repo.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "content": "Here is the documentation: ...",
      "kind": "text"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "You finished without creating `repo.md`.",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "content": "Here is the documentation: ...",
      "kind": "text"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "You finished without creating `repo.md`.",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./repo.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./repo.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "done",
 "tool_events": [
  [
   "editor",
   "create",
   "./repo.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 132,
  "output_tokens": 37,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 169
 },
 "usage_is_a_method": true
}
## no tools and no system prompt
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "n_new_messages": 2,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 52,
  "output_tokens": 1,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 53
 },
 "usage_is_a_method": true
}
## model_name given and usage set by the answer
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "main",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "n_new_messages": 2,
 "output": "ok",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 40,
  "cache_write_tokens": 0,
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 },
 "usage_is_a_method": true
}
## model raises
{
 "error": {
  "bases": [
   "Exception"
  ],
  "str": "model broke",
  "type": "RuntimeError"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "tool_events": []
}
## usage of run one
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "a",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "n_new_messages": 2,
 "output": "a",
 "tool_events": [],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 56,
  "output_tokens": 1,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 57
 },
 "usage_is_a_method": true
}
## usage of run two
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {
      "command": "create",
      "file_text": "# Page\n",
      "path": "./a.md",
      "working_dir": "docs"
     },
     "kind": "tool-call",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "File created successfully at: ./a.md",
     "kind": "tool-return",
     "tool_call_id": "c1",
     "tool_name": "str_replace_editor"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "b",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {
       "command": "create",
       "file_text": "# Page\n",
       "path": "./a.md",
       "working_dir": "docs"
      },
      "kind": "tool-call",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "File created successfully at: ./a.md",
      "kind": "tool-return",
      "tool_call_id": "c1",
      "tool_name": "str_replace_editor"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "n_new_messages": 4,
 "output": "b",
 "tool_events": [
  [
   "editor",
   "create",
   "./a.md",
   null,
   null
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 118,
  "output_tokens": 27,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 145
 },
 "usage_is_a_method": true
}
## usage of two runs added
{
 "cache_read_tokens": 0,
 "cache_write_tokens": 0,
 "input_tokens": 174,
 "output_tokens": 28,
 "requests": 3,
 "tool_calls": 1,
 "total_tokens": 202
}
## tool raises
{
 "error": {
  "bases": [
   "Exception"
  ],
  "str": "tool failed after billing",
  "type": "RuntimeError"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ]
 ],
 "model_calls": 1,
 "tool_events": []
}
## ModelRetry once with retries=1
{
 "all_messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You write documentation.",
     "kind": "system-prompt"
    },
    {
     "content": "document it",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {},
     "kind": "tool-call",
     "tool_call_id": "f1",
     "tool_name": "flaky"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "try again",
     "kind": "retry-prompt",
     "model_response": "try again\n\nFix the errors and try again.",
     "tool_call_id": "f1",
     "tool_name": "flaky"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "args": {},
     "kind": "tool-call",
     "tool_call_id": "f2",
     "tool_name": "flaky"
    }
   ]
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "done",
     "kind": "tool-return",
     "tool_call_id": "f2",
     "tool_name": "flaky"
    }
   ]
  },
  {
   "finish_reason": null,
   "kind": "response",
   "model_name": "function:model:",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ]
  }
 ],
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {},
      "kind": "tool-call",
      "tool_call_id": "f1",
      "tool_name": "flaky"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "try again",
      "kind": "retry-prompt",
      "model_response": "try again\n\nFix the errors and try again.",
      "tool_call_id": "f1",
      "tool_name": "flaky"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {},
      "kind": "tool-call",
      "tool_call_id": "f1",
      "tool_name": "flaky"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "try again",
      "kind": "retry-prompt",
      "model_response": "try again\n\nFix the errors and try again.",
      "tool_call_id": "f1",
      "tool_name": "flaky"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {},
      "kind": "tool-call",
      "tool_call_id": "f2",
      "tool_name": "flaky"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "done",
      "kind": "tool-return",
      "tool_call_id": "f2",
      "tool_name": "flaky"
     }
    ]
   }
  ]
 ],
 "model_calls": 3,
 "n_new_messages": 6,
 "output": "ok",
 "tool_events": [
  [
   "flaky",
   0,
   1,
   "flaky",
   "f1"
  ],
  [
   "flaky",
   1,
   1,
   "flaky",
   "f2"
  ]
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "input_tokens": 187,
  "output_tokens": 11,
  "requests": 3,
  "tool_calls": 1,
  "total_tokens": 198
 },
 "usage_is_a_method": true
}
## ModelRetry beyond retries=1
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "cause": {
   "str": "try again",
   "type": "ModelRetry"
  },
  "str": "Tool 'always_retry' exceeded max retries count of 1",
  "type": "UnexpectedModelBehavior"
 },
 "messages_seen_by_model": [
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   }
  ],
  [
   {
    "kind": "request",
    "parts": [
     {
      "content": "You write documentation.",
      "kind": "system-prompt"
     },
     {
      "content": "document it",
      "kind": "user-prompt"
     }
    ]
   },
   {
    "finish_reason": null,
    "kind": "response",
    "model_name": "function:model:",
    "parts": [
     {
      "args": {},
      "kind": "tool-call",
      "tool_call_id": "f1",
      "tool_name": "always_retry"
     }
    ]
   },
   {
    "kind": "request",
    "parts": [
     {
      "content": "try again",
      "kind": "retry-prompt",
      "model_response": "try again\n\nFix the errors and try again.",
      "tool_call_id": "f1",
      "tool_name": "always_retry"
     }
    ]
   }
  ]
 ],
 "model_calls": 2,
 "tool_events": []
}"###;

fn project_agent_loop(_: &str, v: &mut Value) {
    project_common(v);
}

/// The probe's `Deps`: the events of the tools.
#[derive(Default)]
struct Events {
    events: Vec<Value>,
}

/// `path or file` of the editor.
fn path_or_file(path: &Option<String>, file: &Option<String>) -> Option<String> {
    match path {
        Some(p) if !p.is_empty() => Some(p.clone()),
        _ => file.clone(),
    }
}

struct EditorArgs {
    working_dir: String,
    command: String,
    path: Option<String>,
    file: Option<String>,
    view_range: Option<Vec<i64>>,
    insert_line: Option<i64>,
}

/// pydantic words two messages after the form of the arguments; `ArgReader` uses the words of JSON
/// text (its module doc). The scripted model of agent_loop gives its arguments as a dict (pydantic's
/// validate_python), so the words of a dict are used here.
fn dict_words(errors: Vec<ErrorDetails>) -> Vec<ErrorDetails> {
    errors
        .into_iter()
        .map(|mut e| {
            if e.msg == "Input should be a valid array" {
                e.msg = "Input should be a valid list".into();
            } else if e.msg == "Input should be an object" {
                e.msg = "Input should be a valid dictionary".into();
            }
            e
        })
        .collect()
}

/// The probe's three tools: their signatures checked the pydantic way (ArgReader, words of a dict),
/// their bodies the probe's.
fn make_tools() -> Vec<Tool<Events>> {
    let read = Tool::new(
        "read_code_components",
        "Read the code of a given list of component ids",
        json!({"additionalProperties": false, "properties": {"component_ids": {
            "description": "The ids of the components to read", "items": {"type": "string"}, "type": "array"}},
            "required": ["component_ids"], "type": "object"}),
        |args| {
            let mut reader = ArgReader::new(args);
            let ids = reader.take_str_list("component_ids");
            reader.finish_details().map_err(dict_words)?;
            Ok(ids.unwrap_or_default())
        },
        |ctx: RunContext<Events>, ids: Vec<String>| async move {
            ctx.deps
                .borrow_mut()
                .events
                .push(json!(["read start", ids]));
            tokio::task::yield_now().await; // await asyncio.sleep(0)
            ctx.deps.borrow_mut().events.push(json!(["read end", ids]));
            Ok(ids
                .iter()
                .map(|c| format!("# Component {c} not found"))
                .collect::<Vec<_>>()
                .join("\n"))
        },
    );
    let editor = Tool::new(
        "str_replace_editor",
        "Edit files",
        json!({"type": "object"}),
        |args| {
            let mut reader = ArgReader::new(args);
            let working_dir = reader.take_literal("working_dir", &["repo", "docs"]);
            let command = reader.take_literal(
                "command",
                &["view", "create", "str_replace", "insert", "undo_edit"],
            );
            let path = reader.take_opt_str("path");
            let file = reader.take_opt_str("file");
            let _file_text = reader.take_opt_str("file_text");
            let view_range = reader.take_opt_int_list("view_range", true);
            let _old_str = reader.take_opt_str("old_str");
            let _new_str = reader.take_opt_str("new_str");
            let insert_line = reader.take_opt_int("insert_line", true);
            reader.finish_details().map_err(dict_words)?;
            Ok(EditorArgs {
                working_dir: working_dir.unwrap_or_default(),
                command: command.unwrap_or_default(),
                path,
                file,
                view_range,
                insert_line,
            })
        },
        |ctx: RunContext<Events>, a: EditorArgs| async move {
            let target = path_or_file(&a.path, &a.file);
            ctx.deps.borrow_mut().events.push(json!([
                "editor",
                a.command,
                target,
                a.view_range,
                a.insert_line
            ]));
            if a.command != "view" && a.working_dir == "repo" {
                return Ok(
                    "The `view` command is the only allowed command when `working_dir` is `repo`."
                        .to_string(),
                );
            }
            Ok(format!(
                "File created successfully at: {}",
                target.unwrap_or_else(|| "None".into())
            ))
        },
    );
    let split = Tool::new(
        "generate_sub_module_documentation",
        "Delegate.",
        json!({"type": "object"}),
        |args| {
            let mut reader = ArgReader::new(args);
            let specs = reader.take_str_list_map("sub_module_specs");
            reader.finish_details().map_err(dict_words)?;
            Ok(specs.unwrap_or_default())
        },
        |ctx: RunContext<Events>, specs: indexmap::IndexMap<String, Vec<String>>| async move {
            ctx.deps.borrow_mut().events.push(json!(["split", specs]));
            Ok("ok".to_string())
        },
    );
    vec![read, editor, split]
}

/// What the scripted model answers to one request.
enum Script {
    Parts(Vec<ModelResponsePart>),
    Response(ModelResponse),
    Fail(&'static str),
}

fn call(name: &str, args: Value, call_id: Option<&str>) -> ModelResponsePart {
    // a text is the model's JSON text as it is (`args="..."`); an object is a dict
    let args: ToolCallArgs = match args {
        Value::String(text) => ToolCallArgs::Json(text),
        other => other.into(),
    };
    match call_id {
        Some(id) => ToolCallPart::with_id(name, Some(args), id).into(),
        None => ToolCallPart::new(name, args).into(),
    }
}

fn create(path: &str, call_id: &str) -> ModelResponsePart {
    call(
        "str_replace_editor",
        json!({"working_dir": "docs", "command": "create", "path": path, "file_text": "# Page\n"}),
        Some(call_id),
    )
}

fn text(t: &str) -> ModelResponsePart {
    TextPart::new(t).into()
}

#[derive(Default)]
struct LoopCase {
    tools: Option<Vec<Tool<Events>>>,
    /// None: the agent's default.
    retries: Option<u32>,
    limit: Option<u32>,
    prompt: Option<&'static str>,
    history: Option<Vec<ModelMessage>>,
    no_system_prompt: bool,
    model_name: Option<&'static str>,
}

fn loop_case(
    p: &mut Printed,
    title: &str,
    responses: Vec<Script>,
    c: LoopCase,
) -> Option<codewiki::deps::pydantic_ai::AgentRunResult> {
    let seen: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let calls = Rc::new(Cell::new(0usize));
    let responses = Rc::new(RefCell::new(
        responses.into_iter().map(Some).collect::<Vec<_>>(),
    ));
    let (seen2, calls2) = (seen.clone(), calls.clone());
    let model = FunctionModel::new(move |messages, _info| {
        seen2
            .borrow_mut()
            .push(messages_view(messages, View::AgentLoop));
        let i = calls2.get();
        calls2.set(i + 1);
        match responses.borrow_mut()[i].take().expect("a scripted answer") {
            Script::Parts(parts) => Ok(ModelResponse::new(parts)),
            Script::Response(r) => Ok(r),
            Script::Fail(m) => Err(ModelError::other(BuiltinError::RuntimeError(m.to_string()))),
        }
    })
    .with_model_name(c.model_name.unwrap_or("function:model:"));
    let mut options = AgentOptions {
        name: Some("m".into()),
        tools: c.tools.unwrap_or_else(make_tools),
        system_prompt: if c.no_system_prompt {
            None
        } else {
            Some("You write documentation.".into())
        },
        ..Default::default()
    };
    if let Some(r) = c.retries {
        options.retries = r;
    }
    let agent = Agent::new(Some(Rc::new(model) as Rc<dyn Model>), options);
    let d = deps(Events::default());
    let run_options = RunOptions {
        usage_limits: c.limit.map(|n| UsageLimits::new(Some(n))),
        message_history: c.history,
    };
    let mut out = Dict::new();
    let result = match codewiki::rt::block_on(agent.run(
        c.prompt.unwrap_or("document it"),
        d.clone(),
        run_options,
    )) {
        Ok(result) => {
            out.insert("output".into(), json!(result.output));
            out.insert("usage".into(), run_usage_view(&result.usage, false));
            out.insert(
                "all_messages".into(),
                messages_view(result.all_messages(), View::AgentLoop),
            );
            out.insert("n_new_messages".into(), json!(result.new_messages().len()));
            Some(result)
        }
        Err(e) => {
            out.insert("error".into(), agent_error_view(&e, View::AgentLoop));
            None
        }
    };
    out.insert("model_calls".into(), json!(calls.get()));
    out.insert(
        "messages_seen_by_model".into(),
        Value::Array(seen.borrow().clone()),
    );
    out.insert(
        "tool_events".into(),
        Value::Array(d.borrow().events.clone()),
    );
    p.show(title, &Value::Object(out));
    result
}

#[test]
fn agent_loop() {
    let _env = clean_env();
    let mut p = Printed::default();
    // the parts and messages the source builds by hand
    let part = ToolCallPart::new(
        "str_replace_editor",
        ToolCallArgs::Dict(obj(json!({"command": "create", "path": "./a.md"}))),
    );
    p.show("ToolCallPart built with a dict", &json!({"tool_name": part.tool_name, "args": part.args.as_ref().map(args_json),
        "id": part.tool_call_id, "args_as_dict": part.args_as_dict(), "args_as_json_str": part.args_as_json_str()}));
    for (label, args) in [
        ("json text", Some(r#"{"command": "view", "path": "x"}"#)),
        ("empty text", Some("")),
        ("none", None),
        ("json list", Some("[1, 2]")),
        ("broken json", Some(r#"{"command": "#)),
        ("json null", Some("null")),
    ] {
        let part = ToolCallPart::with_id("t", args.map(ToolCallArgs::from), "id1");
        p.show(
            &format!("ToolCallPart.args_as_dict of {label}"),
            &Value::Object(part.args_as_dict()),
        );
    }
    let r = ModelResponse::new(vec![text("ok")]);
    p.show("ModelResponse defaults", &json!({"model_name": opt_str(&r.model_name),
        "finish_reason": r.finish_reason.map(|f| json!(f.as_str())).unwrap_or(Value::Null),
        "usage": usage_vars(&r.usage), "kind": "response", "text_part": [TextPart::new("ok").content, "text"]}));
    let u = RequestUsage {
        input_tokens: 100,
        output_tokens: 20,
        cache_read_tokens: 40,
        ..Default::default()
    };
    p.show("RequestUsage", &json!({"fields": usage_vars(&u), "total_tokens": u.total_tokens(), "requests": u.requests(),
        "has_values": u.has_values()}));
    let retry_parts = [
        (
            "text",
            RetryPromptPart::new(
                RetryContent::Text("try again".into()),
                Some("t"),
                Some("id1"),
            ),
        ),
        (
            "text without tool",
            RetryPromptPart::new(RetryContent::Text("Please return text.".into()), None, None),
        ),
        (
            "errors",
            RetryPromptPart::new(
                RetryContent::Errors(vec![ErrorDetails::new(
                    "missing",
                    vec![json!("working_dir")],
                    "Field required",
                    json!({"command": "create"}),
                )]),
                Some("t"),
                Some("id1"),
            ),
        ),
    ];
    for (label, part) in &retry_parts {
        p.show(
            &format!("RetryPromptPart.model_response of {label}"),
            &json!(part.model_response()),
        );
    }
    let rt = ToolReturnPart::new("t", "result text", "id1");
    p.show(
        "ToolReturnPart",
        &json!({"tool_name": rt.tool_name, "content": rt.content, "tool_call_id": rt.tool_call_id,
        "model_response_str": rt.model_response_str()}),
    );

    let parts = Script::Parts;
    let three = |retries: u32| LoopCase {
        retries: Some(retries),
        ..Default::default()
    };
    let c3 = || three(3);
    let rc = |name: &str, args: Value, id: &str| call(name, args, Some(id));
    // plain runs
    loop_case(
        &mut p,
        "text only",
        vec![parts(vec![text("Here is the documentation: ...")])],
        c3(),
    );
    loop_case(
        &mut p,
        "tool call then text",
        vec![
            parts(vec![create("./repo.md", "c1")]),
            parts(vec![text("done")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "text and tool call in one response",
        vec![
            parts(vec![text("I will write."), create("./repo.md", "c1")]),
            parts(vec![text("done")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "two text parts",
        vec![parts(vec![text("one"), text("two")])],
        c3(),
    );
    loop_case(
        &mut p,
        "two tool calls in one response run together",
        vec![
            parts(vec![
                rc(
                    "read_code_components",
                    json!({"component_ids": ["a"]}),
                    "r1",
                ),
                rc(
                    "read_code_components",
                    json!({"component_ids": ["b"]}),
                    "r2",
                ),
                create("./x.md", "c3"),
            ]),
            parts(vec![text("done")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "tool call id made by the library",
        vec![
            parts(vec![call(
                "read_code_components",
                json!({"component_ids": []}),
                None,
            )]),
            parts(vec![text("done")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "arguments given as json text",
        vec![
            parts(vec![rc(
                "read_code_components",
                json!(r#"{"component_ids": ["a"]}"#),
                "r1",
            )]),
            parts(vec![text("done")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "the tool refuses in its answer (a normal tool return)",
        vec![
            parts(vec![rc(
                "str_replace_editor",
                json!({"working_dir": "repo", "command": "create", "path": "x.md", "file_text": "#"}),
                "c1",
            )]),
            parts(vec![text("I wrote it")]),
        ],
        c3(),
    );
    // rejected calls: validation before the tool runs
    loop_case(
        &mut p,
        "missing required arguments",
        vec![
            parts(vec![rc(
                "str_replace_editor",
                json!({"command": "create"}),
                "c1",
            )]),
            parts(vec![text("giving up")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "wrong literal and wrong types",
        vec![
            parts(vec![rc(
                "str_replace_editor",
                json!({"working_dir": "tmp", "command": "delete", "path": 3, "view_range": "abc", "insert_line": "x"}),
                "c1",
            )]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    let view = |more: Value| {
        let mut a = obj(json!({"working_dir": "docs", "command": "view", "path": "a.md"}));
        for (k, v) in obj(more) {
            a.insert(k, v);
        }
        parts(vec![rc("str_replace_editor", Value::Object(a), "c1")])
    };
    loop_case(
        &mut p,
        "argument not in the schema",
        vec![view(json!({"extra": 1})), parts(vec![text("ok")])],
        c3(),
    );
    loop_case(
        &mut p,
        "view_range and insert_line given as json text",
        vec![
            view(json!({"view_range": "[1, 5]", "insert_line": "7"})),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "view_range items given as text and whole float",
        vec![
            view(json!({"view_range": ["1", 5.0]})),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "insert_line with a fraction",
        vec![view(json!({"insert_line": 2.5})), parts(vec![text("ok")])],
        c3(),
    );
    loop_case(
        &mut p,
        "explicit nulls for optional arguments",
        vec![
            view(json!({"view_range": null, "old_str": null, "file": null})),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "path given as a number, file_text as a bool",
        vec![
            view(json!({"path": 3, "file_text": true})),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "component_ids given as one string",
        vec![
            parts(vec![rc(
                "read_code_components",
                json!({"component_ids": "a.py::A"}),
                "r1",
            )]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "component_ids with numbers",
        vec![
            parts(vec![rc(
                "read_code_components",
                json!({"component_ids": ["a", 1, null]}),
                "r1",
            )]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "sub_module_specs wrong shape",
        vec![
            parts(vec![rc(
                "generate_sub_module_documentation",
                json!({"sub_module_specs": {"auth": "a.py::A", "db": ["b.py::B", 3]}}),
                "s1",
            )]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "sub_module_specs given as json text",
        vec![
            parts(vec![rc(
                "generate_sub_module_documentation",
                json!({"sub_module_specs": "{\"auth\": [\"a.py::A\"]}"}),
                "s1",
            )]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "arguments not an object",
        vec![
            parts(vec![rc("read_code_components", json!("[1, 2]"), "r1")]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "arguments empty text",
        vec![
            parts(vec![rc("read_code_components", json!(""), "r1")]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "unknown tool",
        vec![
            parts(vec![rc("write_file", json!({"p": 1}), "u1")]),
            parts(vec![text("ok")]),
        ],
        c3(),
    );
    // retries
    let bad = || {
        parts(vec![rc(
            "str_replace_editor",
            json!({"command": "create"}),
            "c1",
        )])
    };
    loop_case(
        &mut p,
        "rejected more often than retries=1",
        vec![bad(), bad(), parts(vec![text("never")])],
        three(1),
    );
    loop_case(
        &mut p,
        "rejected exactly retries=2 times then fine",
        vec![
            bad(),
            bad(),
            parts(vec![create("./a.md", "c1")]),
            parts(vec![text("done")]),
        ],
        three(2),
    );
    loop_case(
        &mut p,
        "retries=0 and one rejected call",
        vec![bad(), parts(vec![text("never")])],
        three(0),
    );
    loop_case(
        &mut p,
        "unknown tool more often than retries=1",
        vec![
            parts(vec![rc("nope", json!({}), "u1")]),
            parts(vec![rc("nope", json!({}), "u2")]),
            parts(vec![text("never")]),
        ],
        three(1),
    );
    loop_case(
        &mut p,
        "rejections of two tools are counted apart",
        vec![
            bad(),
            parts(vec![rc("read_code_components", json!({}), "r1")]),
            bad(),
            parts(vec![text("done")]),
        ],
        three(2),
    );
    loop_case(
        &mut p,
        "a good call resets the count of that tool",
        vec![
            bad(),
            parts(vec![create("./a.md", "c1")]),
            bad(),
            parts(vec![create("./b.md", "c1")]),
            bad(),
            parts(vec![text("done")]),
        ],
        three(1),
    );
    loop_case(
        &mut p,
        "default retries (none given) and two rejected calls",
        vec![bad(), bad(), parts(vec![text("never")])],
        LoopCase::default(),
    );
    // The shared Tool objects carry the first agent's budget, 3 (see the top of the file).
    let shared = || {
        make_tools()
            .into_iter()
            .map(|mut t| {
                t.max_retries = Some(3);
                t
            })
            .collect::<Vec<_>>()
    };
    loop_case(
        &mut p,
        "shared Tool objects: first agent has retries=3",
        vec![bad(), parts(vec![text("ok")])],
        LoopCase {
            tools: Some(shared()),
            retries: Some(3),
            ..Default::default()
        },
    );
    loop_case(
        &mut p,
        "shared Tool objects: a later agent with retries=1 still gets 3",
        vec![bad(), bad(), bad(), bad(), parts(vec![text("never")])],
        LoopCase {
            tools: Some(shared()),
            retries: Some(1),
            ..Default::default()
        },
    );
    // empty answers
    loop_case(
        &mut p,
        "text with a tool call, then an empty response",
        vec![
            parts(vec![text("I will write."), create("./a.md", "c1")]),
            parts(vec![]),
            parts(vec![text("never")]),
        ],
        c3(),
    );
    loop_case(
        &mut p,
        "empty response then text",
        vec![parts(vec![]), parts(vec![text("now")])],
        c3(),
    );
    loop_case(
        &mut p,
        "empty responses beyond retries=1",
        vec![parts(vec![]), parts(vec![]), parts(vec![text("never")])],
        three(1),
    );
    loop_case(
        &mut p,
        "empty text part",
        vec![parts(vec![text("")]), parts(vec![text("now")])],
        c3(),
    );
    loop_case(
        &mut p,
        "empty response after a tool call",
        vec![
            parts(vec![create("./a.md", "c1")]),
            parts(vec![]),
            parts(vec![text("done")]),
        ],
        c3(),
    );
    // limits
    let looping = || {
        (0..6)
            .map(|i| {
                parts(vec![rc(
                    "read_code_components",
                    json!({"component_ids": ["a"]}),
                    &format!("r{i}"),
                )])
            })
            .collect::<Vec<_>>()
    };
    loop_case(
        &mut p,
        "request_limit=2 reached",
        looping(),
        LoopCase {
            retries: Some(3),
            limit: Some(2),
            ..Default::default()
        },
    );
    loop_case(
        &mut p,
        "request_limit=1 and one request",
        vec![parts(vec![text("ok")])],
        LoopCase {
            retries: Some(3),
            limit: Some(1),
            ..Default::default()
        },
    );
    loop_case(
        &mut p,
        "request_limit=0",
        vec![parts(vec![text("ok")])],
        LoopCase {
            retries: Some(3),
            limit: Some(0),
            ..Default::default()
        },
    );
    // the reminder: a second run on the same conversation
    let first = loop_case(
        &mut p,
        "first run ends with text",
        vec![parts(vec![text("Here is the documentation: ...")])],
        c3(),
    )
    .unwrap();
    loop_case(
        &mut p,
        "second run with message_history",
        vec![
            parts(vec![create("./repo.md", "c1")]),
            parts(vec![text("done")]),
        ],
        LoopCase {
            retries: Some(3),
            prompt: Some("You finished without creating `repo.md`."),
            history: Some(first.all_messages().to_vec()),
            ..Default::default()
        },
    );
    // no system prompt, model name, usage of a scripted model
    loop_case(
        &mut p,
        "no tools and no system prompt",
        vec![parts(vec![text("ok")])],
        LoopCase {
            tools: Some(vec![]),
            retries: Some(3),
            no_system_prompt: true,
            ..Default::default()
        },
    );
    let mut answer = ModelResponse::new(vec![text("ok")]);
    answer.model_name = Some("main".into());
    answer.usage = RequestUsage {
        input_tokens: 100,
        output_tokens: 20,
        cache_read_tokens: 40,
        ..Default::default()
    };
    loop_case(
        &mut p,
        "model_name given and usage set by the answer",
        vec![Script::Response(answer)],
        LoopCase {
            retries: Some(3),
            model_name: Some("main"),
            ..Default::default()
        },
    );
    // errors of the model and of a tool reach the caller as they are
    loop_case(
        &mut p,
        "model raises",
        vec![Script::Fail("model broke")],
        c3(),
    );
    let first = loop_case(
        &mut p,
        "usage of run one",
        vec![parts(vec![text("a")])],
        c3(),
    )
    .unwrap();
    let second = loop_case(
        &mut p,
        "usage of run two",
        vec![parts(vec![create("./a.md", "c1")]), parts(vec![text("b")])],
        c3(),
    )
    .unwrap();
    p.show(
        "usage of two runs added",
        &run_usage_view(&(first.usage.clone() + second.usage.clone()), false),
    );
    let boom: Tool<Events> = Tool::plain("boom", |_ctx| async {
        Err(ToolError::Other(Box::new(BuiltinError::RuntimeError(
            "tool failed after billing".into(),
        ))))
    });
    loop_case(
        &mut p,
        "tool raises",
        vec![
            parts(vec![rc("boom", json!({}), "b1")]),
            parts(vec![text("never")]),
        ],
        LoopCase {
            tools: Some(vec![boom]),
            retries: Some(3),
            ..Default::default()
        },
    );
    let flaky: Tool<Events> = Tool::plain("flaky", |ctx: RunContext<Events>| async move {
        let n = {
            let mut d = ctx.deps.borrow_mut();
            d.events.push(json!([
                "flaky",
                ctx.retry,
                ctx.max_retries,
                ctx.tool_name,
                ctx.tool_call_id
            ]));
            d.events.len()
        };
        if n < 2 {
            return Err(ToolError::ModelRetry("try again".into()));
        }
        Ok("done".to_string())
    });
    loop_case(
        &mut p,
        "ModelRetry once with retries=1",
        vec![
            parts(vec![rc("flaky", json!({}), "f1")]),
            parts(vec![rc("flaky", json!({}), "f2")]),
            parts(vec![text("ok")]),
        ],
        LoopCase {
            tools: Some(vec![flaky]),
            retries: Some(1),
            ..Default::default()
        },
    );
    let always_retry: Tool<Events> = Tool::plain("always_retry", |_ctx| async {
        Err(ToolError::ModelRetry("try again".into()))
    });
    loop_case(
        &mut p,
        "ModelRetry beyond retries=1",
        vec![
            parts(vec![rc("always_retry", json!({}), "f1")]),
            parts(vec![rc("always_retry", json!({}), "f2")]),
            parts(vec![text("never")]),
        ],
        LoopCase {
            tools: Some(vec![always_retry]),
            retries: Some(1),
            ..Default::default()
        },
    );
    compare("agent_loop", RECORDED_AGENT_LOOP, &p, project_agent_loop);
}

// =====================================================================================================
// openai_wire.py

const RECORDED_OPENAI_WIRE: &str = r###"## client defaults
{
 "_map_messages_parameters": [
  "self",
  "messages",
  "model_request_parameters",
  "model_settings"
 ],
 "base_url": "http://127.0.0.1:<port>/v1/",
 "max_retries": 2,
 "provider_name": "openai",
 "timeout_seconds": {
  "connect": 5,
  "pool": 600,
  "read": 600,
  "write": 600
 }
}
## OpenAIProvider: base url and key it ends up with
{
 "base_url None, key None": {
  "raises": "OpenAIError",
  "str": "The api_key client option must be set either by passing api_key to the client or by setting the OPENAI_API_KEY environment variable"
 },
 "base_url None, key given": {
  "api_key": "k",
  "base_url": "https://api.openai.com/v1/"
 },
 "base_url None, key given, OPENAI_BASE_URL set": {
  "api_key": "k",
  "base_url": "http://env.example/v1/"
 },
 "base_url empty text, key given": {
  "api_key": "k",
  "base_url": ""
 },
 "base_url given, key None": {
  "api_key": "api-key-not-set",
  "base_url": "http://x.example/v1/"
 },
 "base_url given, key None, OPENAI_API_KEY set": {
  "api_key": "env-key",
  "base_url": "http://x.example/v1/"
 },
 "base_url given, key empty text": {
  "api_key": "",
  "base_url": "http://x.example/v1/"
 },
 "base_url with a trailing slash": {
  "api_key": "k",
  "base_url": "http://x.example/v1/"
 },
 "base_url without a path": {
  "api_key": "k",
  "base_url": "http://x.example"
 }
}
## one request as sent
{
 "header_names": [
  "accept",
  "accept-encoding",
  "authorization",
  "connection",
  "content-length",
  "content-type",
  "host",
  "user-agent",
  "x-stainless-arch",
  "x-stainless-async",
  "x-stainless-lang",
  "x-stainless-os",
  "x-stainless-package-version",
  "x-stainless-read-timeout",
  "x-stainless-retry-count",
  "x-stainless-runtime",
  "x-stainless-runtime-version"
 ],
 "raw_body": "{\"messages\":[{\"role\":\"system\",\"content\":\"You are a documentation writer.\"},{\"role\":\"user\",\"content\":\"Document module x.\"}],\"model\":\"main-model\",\"max_completion_tokens\":32768,\"stream\":false,\"tool_choice\":\"auto\",\"tools\":[{\"type\":\"function\",\"function\":{\"name\":\"read_code_components\",\"description\":\"Read the code of a given list of component ids\",\"parameters\":{\"additionalProperties\":false,\"properties\":{\"component_ids\":{\"description\":\"The ids of the components to read\",\"items\":{\"type\":\"string\"},\"type\":\"array\"}},\"required\":[\"component_ids\"],\"type\":\"object\"},\"strict\":true}}]}",
 "user_agent": "pydantic-ai/1.107.7"
}
## tool call then text
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "tool_call",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "args": "{\"component_ids\": [\"a.py::A\", \"b.py::B\"]}",
     "kind": "tool-call",
     "tool_call_id": "call_1",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "tool_calls",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "# Component a.py::A:\nclass A: pass\n\n\n# Component b.py::B:\nnot found\n\n",
     "kind": "tool-return",
     "tool_call_id": "call_1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "The page is written.",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 120,
    "cache_write_tokens": 0,
    "details": {
     "reasoning_tokens": 3
    },
    "input_audio_tokens": 0,
    "input_tokens": 300,
    "output_audio_tokens": 0,
    "output_tokens": 7
   }
  }
 ],
 "output": "The page is written.",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     },
     {
      "content": null,
      "role": "assistant",
      "tool_calls": [
       {
        "function": {
         "arguments": "{\"component_ids\": [\"a.py::A\", \"b.py::B\"]}",
         "name": "read_code_components"
        },
        "id": "call_1",
        "type": "function"
       }
      ]
     },
     {
      "content": "# Component a.py::A:\nclass A: pass\n\n\n# Component b.py::B:\nnot found\n\n",
      "role": "tool",
      "tool_call_id": "call_1"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 120,
  "cache_write_tokens": 0,
  "details": {
   "reasoning_tokens": 3
  },
  "input_tokens": 400,
  "output_tokens": 27,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 427
 }
}
## text with two tool calls
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "tool_call",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "Let me read.",
     "kind": "text"
    },
    {
     "args": "{\"component_ids\": [\"a.py::A\"]}",
     "kind": "tool-call",
     "tool_call_id": "call_a",
     "tool_name": "read_code_components"
    },
    {
     "args": "{\"component_ids\": []}",
     "kind": "tool-call",
     "tool_call_id": "call_b",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "tool_calls",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "# Component a.py::A:\nclass A: pass\n\n",
     "kind": "tool-return",
     "tool_call_id": "call_a",
     "tool_name": "read_code_components"
    },
    {
     "content": "",
     "kind": "tool-return",
     "tool_call_id": "call_b",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "done",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     },
     {
      "content": "Let me read.",
      "role": "assistant",
      "tool_calls": [
       {
        "function": {
         "arguments": "{\"component_ids\": [\"a.py::A\"]}",
         "name": "read_code_components"
        },
        "id": "call_a",
        "type": "function"
       },
       {
        "function": {
         "arguments": "{\"component_ids\": []}",
         "name": "read_code_components"
        },
        "id": "call_b",
        "type": "function"
       }
      ]
     },
     {
      "content": "# Component a.py::A:\nclass A: pass\n\n",
      "role": "tool",
      "tool_call_id": "call_a"
     },
     {
      "content": "",
      "role": "tool",
      "tool_call_id": "call_b"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 2,
  "total_tokens": 240
 }
}
## body keys for settings=max_tokens model=claude-sonnet-4
{
 "max_completion_tokens": 4096,
 "model": "claude-sonnet-4",
 "stream": false
}
## body keys for settings=max_tokens model=gpt-4o
{
 "max_completion_tokens": 4096,
 "model": "gpt-4o",
 "stream": false
}
## body keys for settings=max_tokens model=gpt-5
{
 "max_completion_tokens": 4096,
 "model": "gpt-5",
 "stream": false
}
## body keys for settings=max_tokens model=o3-mini
{
 "max_completion_tokens": 4096,
 "model": "o3-mini",
 "stream": false
}
## body keys for settings=max_completion_tokens model=claude-sonnet-4
{
 "model": "claude-sonnet-4",
 "stream": false
}
## body keys for settings=max_completion_tokens model=gpt-4o
{
 "model": "gpt-4o",
 "stream": false
}
## body keys for settings=max_completion_tokens model=gpt-5
{
 "model": "gpt-5",
 "stream": false
}
## body keys for settings=max_completion_tokens model=o3-mini
{
 "model": "o3-mini",
 "stream": false
}
## body keys for settings=empty model=claude-sonnet-4
{
 "model": "claude-sonnet-4",
 "stream": false
}
## body keys for settings=empty model=gpt-4o
{
 "model": "gpt-4o",
 "stream": false
}
## body keys for settings=empty model=gpt-5
{
 "model": "gpt-5",
 "stream": false
}
## body keys for settings=empty model=o3-mini
{
 "model": "o3-mini",
 "stream": false
}
## http 400
{
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError"
  ],
  "body": {
   "code": "bad",
   "message": "cache_control not allowed",
   "type": "invalid_request_error"
  },
  "cause": "BadRequestError",
  "message": "status_code: 400, model_name: main-model, body: {'message': 'cache_control not allowed', 'type': 'invalid_request_error', 'code': 'bad'}",
  "model_name": "main-model",
  "status_code": 400,
  "str": "status_code: 400, model_name: main-model, body: {'message': 'cache_control not allowed', 'type': 'invalid_request_error', 'code': 'bad'}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## http 422 plain text body
{
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError"
  ],
  "body": "nope",
  "cause": "UnprocessableEntityError",
  "message": "status_code: 422, model_name: main-model, body: nope",
  "model_name": "main-model",
  "status_code": 422,
  "str": "status_code: 422, model_name: main-model, body: nope",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## http 401
{
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError"
  ],
  "body": {
   "message": "bad key"
  },
  "cause": "AuthenticationError",
  "message": "status_code: 401, model_name: main-model, body: {'message': 'bad key'}",
  "model_name": "main-model",
  "status_code": 401,
  "str": "status_code: 401, model_name: main-model, body: {'message': 'bad key'}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## http 404
{
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError"
  ],
  "body": {
   "detail": "no such model"
  },
  "cause": "NotFoundError",
  "message": "status_code: 404, model_name: main-model, body: {'detail': 'no such model'}",
  "model_name": "main-model",
  "status_code": 404,
  "str": "status_code: 404, model_name: main-model, body: {'detail': 'no such model'}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## http 307 redirect is not followed
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError"
  ],
  "cause": "APIStatusError",
  "message": "Error code: 307",
  "model_name": "main-model",
  "str": "Error code: 307",
  "type": "ModelAPIError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## http 429 then ok
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "after retry",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "after retry",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "1"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## http 500 every time
{
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError"
  ],
  "body": {
   "message": "boom"
  },
  "cause": "InternalServerError",
  "message": "status_code: 500, model_name: main-model, body: {'message': 'boom'}",
  "model_name": "main-model",
  "status_code": 500,
  "str": "status_code: 500, model_name: main-model, body: {'message': 'boom'}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "1"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "2"
  }
 ]
}
## answers left unused after http 500 every time
1
## choices null
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError"
  ],
  "body": null,
  "cause": "ValidationError",
  "message": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion\nchoices\n  Input should be a valid list [type=list_type, input_value=None, input_type=NoneType]\n    For further information visit https://errors.pydantic.dev/2.12/v/list_type",
  "str": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion\nchoices\n  Input should be a valid list [type=list_type, input_value=None, input_type=NoneType]\n    For further information visit https://errors.pydantic.dev/2.12/v/list_type",
  "type": "UnexpectedModelBehavior"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## choices empty
{
 "error": {
  "bases": [
   "LookupError"
  ],
  "str": "list index out of range",
  "type": "IndexError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## plain text 200
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError"
  ],
  "body": null,
  "message": "Invalid response from openai chat completions endpoint, expected JSON data",
  "str": "Invalid response from openai chat completions endpoint, expected JSON data",
  "type": "UnexpectedModelBehavior"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## choice index null (the proxy quirk CompatibleOpenAIModel patches)
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError"
  ],
  "body": null,
  "cause": "ValidationError",
  "message": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion\nchoices.0.index\n  Input should be a valid integer [type=int_type, input_value=None, input_type=NoneType]\n    For further information visit https://errors.pydantic.dev/2.12/v/int_type",
  "str": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion\nchoices.0.index\n  Input should be a valid integer [type=int_type, input_value=None, input_type=NoneType]\n    For further information visit https://errors.pydantic.dev/2.12/v/int_type",
  "type": "UnexpectedModelBehavior"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## finish_reason null and no usage
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "m",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "1970-01-01 00:00:01+00:00"
   },
   "provider_name": "openai",
   "provider_response_id": "x",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 0,
    "output_audio_tokens": 0,
    "output_tokens": 0
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 0,
  "output_tokens": 0,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 0
 }
}
## finish_reason length with null content
{
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError"
  ],
  "body": null,
  "message": "Model token limit (32768) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit.",
  "str": "Model token limit (32768) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit.",
  "type": "UnexpectedModelBehavior"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## empty content then text
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": []
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "now text",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "now text",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 240
 }
}
## content filter finish
{
 "error": {
  "bases": [
   "UnexpectedModelBehavior",
   "AgentRunError",
   "RuntimeError"
  ],
  "body": "[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 100,\n      \"cache_write_tokens\": 0,\n      \"cache_read_tokens\": 0,\n      \"output_tokens\": 20,\n      \"input_audio_tokens\": 0,\n      \"cache_audio_read_tokens\": 0,\n      \"output_audio_tokens\": 0,\n      \"details\": {}\n    },\n    \"model_name\": \"served-model\",\n    \"timestamp\": \"<time>\",\n    \"kind\": \"response\",\n    \"provider_name\": \"openai\",\n    \"provider_url\": \"http://127.0.0.1:<port>/v1/\",\n    \"provider_details\": {\n      \"finish_reason\": \"content_filter\",\n      \"timestamp\": \"<time>\"\n    },\n    \"provider_response_id\": \"chatcmpl-1\",\n    \"finish_reason\": \"content_filter\",\n    \"run_id\": \"<uuid>\",\n    \"conversation_id\": \"<uuid>\",\n    \"metadata\": null,\n    \"state\": \"complete\"\n  }\n]",
  "message": "Content filter triggered. Finish reason: 'content_filter'",
  "str": "Content filter triggered. Finish reason: 'content_filter', body:\n[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 100,\n      \"cache_write_tokens\": 0,\n      \"cache_read_tokens\": 0,\n      \"output_tokens\": 20,\n      \"input_audio_tokens\": 0,\n      \"cache_audio_read_tokens\": 0,\n      \"output_audio_tokens\": 0,\n      \"details\": {}\n    },\n    \"model_name\": \"served-model\",\n    \"timestamp\": \"<time>\",\n    \"kind\": \"response\",\n    \"provider_name\": \"openai\",\n    \"provider_url\": \"http://127.0.0.1:<port>/v1/\",\n    \"provider_details\": {\n      \"finish_reason\": \"content_filter\",\n      \"timestamp\": \"<time>\"\n    },\n    \"provider_response_id\": \"chatcmpl-1\",\n    \"finish_reason\": \"content_filter\",\n    \"run_id\": \"<uuid>\",\n    \"conversation_id\": \"<uuid>\",\n    \"metadata\": null,\n    \"state\": \"complete\"\n  }\n]",
  "type": "ContentFilterError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## tool arguments not json
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "tool_call",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "args": "{\"component_ids\": [\"a.py",
     "kind": "tool-call",
     "tool_call_id": "call_x",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "tool_calls",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": "{\"component_ids\": [\"a.py",
       "loc": [],
       "msg": "Invalid JSON: EOF while parsing a string at line 1 column 24",
       "type": "json_invalid"
      }
     ],
     "kind": "retry-prompt",
     "tool_call_id": "call_x",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     },
     {
      "content": null,
      "role": "assistant",
      "tool_calls": [
       {
        "function": {
         "arguments": "{\"component_ids\": [\"a.py",
         "name": "read_code_components"
        },
        "id": "call_x",
        "type": "function"
       }
      ]
     },
     {
      "content": "1 validation error:\n```json\n[\n  {\n    \"type\": \"json_invalid\",\n    \"loc\": [],\n    \"msg\": \"Invalid JSON: EOF while parsing a string at line 1 column 24\",\n    \"input\": \"{\\\"component_ids\\\": [\\\"a.py\"\n  }\n]\n```\n\nFix the errors and try again.",
      "role": "tool",
      "tool_call_id": "call_x"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 240
 }
}
## unknown tool
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "tool_call",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "args": "{\"p\": 1}",
     "kind": "tool-call",
     "tool_call_id": "call_u",
     "tool_name": "write_file"
    }
   ],
   "provider_details": {
    "finish_reason": "tool_calls",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "Unknown tool name: 'write_file'. Available tools: 'read_code_components'",
     "kind": "retry-prompt",
     "tool_call_id": "call_u",
     "tool_name": "write_file"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     },
     {
      "content": null,
      "role": "assistant",
      "tool_calls": [
       {
        "function": {
         "arguments": "{\"p\": 1}",
         "name": "write_file"
        },
        "id": "call_u",
        "type": "function"
       }
      ]
     },
     {
      "content": "Unknown tool name: 'write_file'. Available tools: 'read_code_components'\n\nFix the errors and try again.",
      "role": "tool",
      "tool_call_id": "call_u"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 240
 }
}
## first run
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "Here is the documentation: ...",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "Here is the documentation: ...",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## reminder run with message_history
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "Here is the documentation: ...",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You finished without creating `x.md`.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "done",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     },
     {
      "content": "Here is the documentation: ...",
      "role": "assistant"
     },
     {
      "content": "You finished without creating `x.md`.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## reasoning_content round trip
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "tool_call",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "I should read A.",
     "id": "reasoning_content",
     "kind": "thinking",
     "provider_name": "openai"
    },
    {
     "args": "{\"component_ids\": [\"a.py::A\"]}",
     "kind": "tool-call",
     "tool_call_id": "call_r",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "tool_calls",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "# Component a.py::A:\nclass A: pass\n\n",
     "kind": "tool-return",
     "tool_call_id": "call_r",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "done",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     },
     {
      "content": null,
      "reasoning_content": "I should read A.",
      "role": "assistant",
      "tool_calls": [
       {
        "function": {
         "arguments": "{\"component_ids\": [\"a.py::A\"]}",
         "name": "read_code_components"
        },
        "id": "call_r",
        "type": "function"
       }
      ]
     },
     {
      "content": "# Component a.py::A:\nclass A: pass\n\n",
      "role": "tool",
      "tool_call_id": "call_r"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 240
 }
}
## think tags in content round trip
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "tool_call",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "I should read A.",
     "id": "content",
     "kind": "thinking",
     "provider_name": "openai"
    },
    {
     "content": "Reading.",
     "kind": "text"
    },
    {
     "args": "{\"component_ids\": [\"a.py::A\"]}",
     "kind": "tool-call",
     "tool_call_id": "call_t",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "tool_calls",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "# Component a.py::A:\nclass A: pass\n\n",
     "kind": "tool-return",
     "tool_call_id": "call_t",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "done",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 32768,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     },
     {
      "content": "<think>\nI should read A.\n</think>\n\nReading.",
      "role": "assistant",
      "tool_calls": [
       {
        "function": {
         "arguments": "{\"component_ids\": [\"a.py::A\"]}",
         "name": "read_code_components"
        },
        "id": "call_t",
        "type": "function"
       }
      ]
     },
     {
      "content": "# Component a.py::A:\nclass A: pass\n\n",
      "role": "tool",
      "tool_call_id": "call_t"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 240
 }
}
## answers of proxies: accepted or not
{
 "choice index as text": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "choice index missing": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "choices.0.index",
   "  Input should be a valid integer [type=int_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "content as parts list": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "choices.0.message.content",
   "  Input should be a valid string [type=string_type, input_value=[{'type': 'text', 'text': 'ok'}], input_type=list]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "content missing": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "second answer",
  "parts": [],
  "requests": 2
 },
 "created as float": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "created",
   "  Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value=1700000000.5, input_type=float]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "created as text": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "created missing": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "created null": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "error object with http 200": {
  "first_line": "Invalid response from openai chat completions endpoint: 4 validation errors for ChatCompletion",
  "lines_2_3": [
   "id",
   "  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "extra unknown fields": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "finish_reason function_call": {
  "finish_reason": "tool_call",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "finish_reason missing": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "finish_reason other": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "choices.0.finish_reason",
   "  Input should be 'stop', 'length', 'tool_calls', 'content_filter' or 'function_call' [type=literal_error, input_value='end_turn', input_type=str]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "id missing": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "id",
   "  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "id null": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "id",
   "  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "model missing": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "model",
   "  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "model null": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "model",
   "  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "object missing": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "object",
   "  Input should be 'chat.completion' [type=literal_error, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "object other": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "object",
   "  Input should be 'chat.completion' [type=literal_error, input_value='chat.completion.chunk', input_type=str]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "refusal text": {
  "first_line": "Content filter triggered. Refusal: 'I cannot', body:",
  "lines_2_3": [
   "[",
   "  {"
  ],
  "raises": "ContentFilterError",
  "requests": 1
 },
 "role missing": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "choices.0.message.role",
   "  Input should be 'assistant' [type=literal_error, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "role other": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "choices.0.message.role",
   "  Input should be 'assistant' [type=literal_error, input_value='model', input_type=str]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "tool call arguments as object": {
  "first_line": "Invalid response from openai chat completions endpoint: 3 validation errors for ChatCompletion",
  "lines_2_3": [
   "choices.0.message.tool_calls.0.ChatCompletionMessageFunctionToolCall.function.arguments",
   "  Input should be a valid string [type=string_type, input_value={'component_ids': []}, input_type=dict]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "tool call arguments null": {
  "first_line": "Invalid response from openai chat completions endpoint: 3 validation errors for ChatCompletion",
  "lines_2_3": [
   "choices.0.message.tool_calls.0.ChatCompletionMessageFunctionToolCall.function.arguments",
   "  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "tool call with empty id": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "second answer",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   },
   {
    "args": "{\"component_ids\": []}",
    "kind": "tool-call",
    "tool_call_id": "pyd_ai_<id>",
    "tool_name": "read_code_components"
   }
  ],
  "requests": 2
 },
 "tool call without id": {
  "first_line": "Invalid response from openai chat completions endpoint: 4 validation errors for ChatCompletion",
  "lines_2_3": [
   "choices.0.message.tool_calls.0.ChatCompletionMessageFunctionToolCall.id",
   "  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "tool call without type": {
  "first_line": "Invalid response from openai chat completions endpoint: 3 validation errors for ChatCompletion",
  "lines_2_3": [
   "choices.0.message.tool_calls.0.ChatCompletionMessageFunctionToolCall.type",
   "  Input should be 'function' [type=literal_error, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 },
 "tool_calls empty list": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "tool_calls null": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "two choices": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "usage missing": {
  "finish_reason": "stop",
  "input_tokens": 0,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "usage null": {
  "finish_reason": "stop",
  "input_tokens": 0,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "usage prompt_tokens as text": {
  "finish_reason": "stop",
  "input_tokens": 100,
  "model_name": "served-model",
  "output": "ok",
  "parts": [
   {
    "content": "ok",
    "kind": "text"
   }
  ],
  "requests": 1
 },
 "usage total_tokens missing": {
  "first_line": "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion",
  "lines_2_3": [
   "usage.total_tokens",
   "  Input should be a valid integer [type=int_type, input_value=None, input_type=NoneType]"
  ],
  "raises": "UnexpectedModelBehavior",
  "requests": 1
 }
}
## fallback chain: main answers
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "served-model",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 1000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## fallback chain: main gets http 400, backup answers
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "backup-served",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 1000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 2000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "backup-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## fallback chain: main answer does not parse, backup answers
{
 "messages": [
  {
   "instructions": null,
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "backup-served",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "stop",
    "timestamp": "<time>"
   },
   "provider_name": "openai",
   "provider_response_id": "chatcmpl-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "max_completion_tokens": 1000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 2000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "backup-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## fallback chain: both get http 400
{
 "error": {
  "bases": [
   "ExceptionGroup",
   "BaseExceptionGroup"
  ],
  "exceptions": [
   {
    "bases": [
     "ModelAPIError",
     "AgentRunError",
     "RuntimeError"
    ],
    "body": {
     "message": "no"
    },
    "cause": "BadRequestError",
    "message": "status_code: 400, model_name: main-model, body: {'message': 'no'}",
    "model_name": "main-model",
    "status_code": 400,
    "str": "status_code: 400, model_name: main-model, body: {'message': 'no'}",
    "type": "ModelHTTPError"
   },
   {
    "bases": [
     "ModelAPIError",
     "AgentRunError",
     "RuntimeError"
    ],
    "body": {
     "message": "no"
    },
    "cause": "BadRequestError",
    "message": "status_code: 400, model_name: backup-model, body: {'message': 'no'}",
    "model_name": "backup-model",
    "status_code": 400,
    "str": "status_code: 400, model_name: backup-model, body: {'message': 'no'}",
    "type": "ModelHTTPError"
   }
  ],
  "message": "All models from FallbackModel failed",
  "str": "All models from FallbackModel failed (2 sub-exceptions)",
  "type": "FallbackExceptionGroup"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 1000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  },
  {
   "body": {
    "max_completion_tokens": 2000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "backup-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}
## fallback chain: empty choices list is not covered
{
 "error": {
  "bases": [
   "LookupError"
  ],
  "str": "list index out of range",
  "type": "IndexError"
 },
 "requests": [
  {
   "body": {
    "max_completion_tokens": 1000,
    "messages": [
     {
      "content": "You are a documentation writer.",
      "role": "system"
     },
     {
      "content": "Document module x.",
      "role": "user"
     }
    ],
    "model": "main-model",
    "stream": false,
    "tool_choice": "auto",
    "tools": [
     {
      "function": {
       "description": "Read the code of a given list of component ids",
       "name": "read_code_components",
       "parameters": {
        "additionalProperties": false,
        "properties": {
         "component_ids": {
          "description": "The ids of the components to read",
          "items": {
           "type": "string"
          },
          "type": "array"
         }
        },
        "required": [
         "component_ids"
        ],
        "type": "object"
       },
       "strict": true
      },
      "type": "function"
     }
    ]
   },
   "headers": {
    "accept": "application/json",
    "authorization": "Bearer test-key",
    "content-type": "application/json",
    "user-agent": "pydantic-ai/1.107.7"
   },
   "method": "POST",
   "path": "/v1/chat/completions",
   "retry_count": "0"
  }
 ]
}"###;

/// The header names the facade does not send (contract section 11) and httpx's `connection`.
const NOT_SENT: [&str; 8] = [
    "x-stainless-arch",
    "x-stainless-async",
    "x-stainless-lang",
    "x-stainless-os",
    "x-stainless-package-version",
    "x-stainless-runtime",
    "x-stainless-runtime-version",
    "connection",
];

fn project_openai_wire(title: &str, v: &mut Value) {
    project_common(v);
    if title == "client defaults" {
        let m = v.as_object_mut().unwrap();
        m.shift_remove("_map_messages_parameters");
        if let Some(Value::Object(t)) = m.get_mut("timeout_seconds") {
            t.shift_remove("pool");
        }
    }
    if title == "one request as sent" {
        if let Some(Value::Array(names)) = v.get_mut("header_names") {
            names.retain(|n| !NOT_SENT.contains(&n.as_str().unwrap_or("")));
        }
    }
}

const KEEP_HEADERS: [&str; 4] = ["authorization", "content-type", "accept", "user-agent"];

fn openai_seen(srv: &Server) -> Value {
    Value::Array(
        srv.take()
            .iter()
            .map(|r| {
                let heads: Dict = r
                    .headers
                    .iter()
                    .filter(|(k, _)| KEEP_HEADERS.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect();
                json!({"method": "POST", "path": r.path, "headers": heads,
               "retry_count": r.header("x-stainless-retry-count"), "body": r.body()})
            })
            .collect(),
    )
}

fn completion(message: Value, finish: &str, usage: Option<Value>, model: &str) -> Value {
    let mut msg = obj(json!({"role": "assistant"}));
    for (k, v) in obj(message) {
        msg.insert(k, v);
    }
    json!({"id": "chatcmpl-1", "object": "chat.completion", "created": 1700000000, "model": model,
        "choices": [{"index": 0, "message": msg, "finish_reason": finish}],
        "usage": usage.unwrap_or_else(|| json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120}))})
}

fn content(text: &str) -> Value {
    completion(json!({"content": text}), "stop", None, "served-model")
}

fn tool_call(id: &str, name: &str, args: &str) -> Value {
    json!({"id": id, "type": "function", "function": {"name": name, "arguments": args}})
}

fn openai_model(base: &str, name: &str, settings: Option<ModelSettings>) -> Rc<dyn Model> {
    Rc::new(OpenAIChatModel::new(
        name,
        OpenAIProvider::new(Some(base), Some("test-key")).unwrap(),
        Some(settings.unwrap_or_else(|| ModelSettings::max_tokens(32768))),
    ))
}

#[test]
fn openai_wire() {
    let _env = clean_env();
    let _sleep = SLEEP.set(Arc::new(|_: f64| {}));
    let srv = Server::start(ans(500, &json!({"error": {"message": "no script"}})));
    let base = format!("{}/v1", srv.url);
    let mut p = Printed::default();

    let provider = OpenAIProvider::new(Some(&base), Some("test-key")).unwrap();
    p.show("client defaults", &json!({"provider_name": provider.name(), "base_url": provider.base_url(),
        "max_retries": OPENAI_MAX_RETRIES,
        "timeout_seconds": {"connect": OPENAI_CONNECT_TIMEOUT, "read": OPENAI_READ_TIMEOUT, "write": OPENAI_READ_TIMEOUT}}));
    let mut env_cases = Dict::new();
    for (label, env, base_url, key) in [
        ("base_url None, key given", vec![], None, Some("k")),
        (
            "base_url None, key given, OPENAI_BASE_URL set",
            vec![("OPENAI_BASE_URL", "http://env.example/v1")],
            None,
            Some("k"),
        ),
        (
            "base_url empty text, key given",
            vec![],
            Some(""),
            Some("k"),
        ),
        (
            "base_url given, key None",
            vec![],
            Some("http://x.example/v1"),
            None,
        ),
        (
            "base_url given, key None, OPENAI_API_KEY set",
            vec![("OPENAI_API_KEY", "env-key")],
            Some("http://x.example/v1"),
            None,
        ),
        (
            "base_url given, key empty text",
            vec![],
            Some("http://x.example/v1"),
            Some(""),
        ),
        ("base_url None, key None", vec![], None, None),
        (
            "base_url without a path",
            vec![],
            Some("http://x.example"),
            Some("k"),
        ),
        (
            "base_url with a trailing slash",
            vec![],
            Some("http://x.example/v1/"),
            Some("k"),
        ),
    ] {
        for (k, v) in &env {
            pyenv::set(k, v);
        }
        let got = match OpenAIProvider::new(base_url, key) {
            Ok(pr) => json!({"base_url": pr.base_url(), "api_key": pr.api_key()}),
            Err(e) => json!({"raises": e.class_name(), "str": e.to_string()}),
        };
        env_cases.insert(label.to_string(), got);
        for (k, _) in &env {
            pyenv::remove(k);
        }
    }
    p.show(
        "OpenAIProvider: base url and key it ends up with",
        &Value::Object(env_cases),
    );

    let run = |agent: &Agent<ComponentDeps>, prompt: &str, options: RunOptions| {
        codewiki::rt::block_on(agent.run(prompt, deps(ComponentDeps), options))
    };
    // the first request as it is sent
    srv.set_script(vec![ans(200, &content("ok"))]);
    let agent = wire_agent(
        openai_model(&base, "main-model", None),
        Some("You are a documentation writer."),
        1,
        true,
    );
    run(&agent, "Document module x.", RunOptions::default()).unwrap();
    let sent = srv.take().remove(0);
    let mut names: Vec<String> = sent.headers.iter().map(|(k, _)| k.clone()).collect();
    names.sort();
    p.show(
        "one request as sent",
        &json!({"header_names": names, "user_agent": sent.header("user-agent"),
        "raw_body": String::from_utf8(sent.raw.clone()).unwrap()}),
    );

    let case = |p: &mut Printed,
                title: &str,
                script: Vec<Answer>,
                model: Option<Rc<dyn Model>>,
                prompt: &str,
                history: Option<Vec<ModelMessage>>| {
        srv.set_script(script);
        let agent = wire_agent(
            model.unwrap_or_else(|| openai_model(&base, "main-model", None)),
            Some("You are a documentation writer."),
            3,
            true,
        );
        let mut out = Dict::new();
        let options = RunOptions {
            usage_limits: Some(UsageLimits::new(Some(100))),
            message_history: history,
        };
        let result = match run(&agent, prompt, options) {
            Ok(result) => {
                out.insert("output".into(), json!(result.output));
                out.insert("usage".into(), run_usage_view(&result.usage, true));
                out.insert(
                    "messages".into(),
                    messages_view(result.all_messages(), View::OpenAI),
                );
                Some(result)
            }
            Err(e) => {
                out.insert("error".into(), agent_error_view(&e, View::OpenAI));
                None
            }
        };
        out.insert("requests".into(), openai_seen(&srv));
        p.show(title, &Value::Object(out));
        result
    };
    let doc = "Document module x.";
    case(
        &mut p,
        "tool call then text",
        vec![
            ans(
                200,
                &completion(
                    json!({"content": null, "tool_calls": [
            tool_call("call_1", "read_code_components", r#"{"component_ids": ["a.py::A", "b.py::B"]}"#)]}),
                    "tool_calls",
                    None,
                    "served-model",
                ),
            ),
            ans(
                200,
                &completion(
                    json!({"content": "The page is written."}),
                    "stop",
                    Some(json!({"prompt_tokens": 300,
            "completion_tokens": 7, "total_tokens": 307, "prompt_tokens_details": {"cached_tokens": 120, "audio_tokens": 0},
            "completion_tokens_details": {"reasoning_tokens": 3}})),
                    "served-model",
                ),
            ),
        ],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "text with two tool calls",
        vec![
            ans(
                200,
                &completion(
                    json!({"content": "Let me read.", "tool_calls": [
            tool_call("call_a", "read_code_components", r#"{"component_ids": ["a.py::A"]}"#),
            tool_call("call_b", "read_code_components", r#"{"component_ids": []}"#)]}),
                    "tool_calls",
                    None,
                    "served-model",
                ),
            ),
            ans(200, &content("done")),
        ],
        None,
        doc,
        None,
    );
    for (label, settings) in [
        ("max_tokens", ModelSettings::max_tokens(4096)),
        (
            "max_completion_tokens",
            ModelSettings::default().with("max_completion_tokens", 4096),
        ),
        ("empty", ModelSettings::default()),
    ] {
        for name in ["claude-sonnet-4", "gpt-4o", "gpt-5", "o3-mini"] {
            srv.set_script(vec![ans(200, &content("ok"))]);
            let agent: Agent<()> = Agent::new(
                Some(openai_model(&base, name, Some(settings.clone()))),
                AgentOptions::default(),
            );
            codewiki::rt::block_on(agent.run("hi", deps(()), RunOptions::default())).unwrap();
            let body = srv.take().remove(0).body();
            let keys: Dict = body
                .as_object()
                .unwrap()
                .iter()
                .filter(|(k, _)| *k != "messages")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            p.show(
                &format!("body keys for settings={label} model={name}"),
                &Value::Object(keys),
            );
        }
    }
    case(
        &mut p,
        "http 400",
        vec![ans(
            400,
            &json!({"error": {"message": "cache_control not allowed", "type": "invalid_request_error", "code": "bad"}}),
        )],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "http 422 plain text body",
        vec![ans_raw(422, "nope", &[("content-type", "text/plain")])],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "http 401",
        vec![ans(401, &json!({"error": {"message": "bad key"}}))],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "http 404",
        vec![ans(404, &json!({"detail": "no such model"}))],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "http 307 redirect is not followed",
        vec![
            ans_raw(307, "", &[("location", "/v2/chat/completions")]),
            ans(200, &content("never asked for")),
        ],
        None,
        doc,
        None,
    );
    srv.clear_script();
    case(
        &mut p,
        "http 429 then ok",
        vec![
            ans_with(
                429,
                &json!({"error": {"message": "slow down"}}),
                &[("retry-after-ms", "1")],
            ),
            ans(200, &content("after retry")),
        ],
        None,
        doc,
        None,
    );
    let boom = || {
        ans_with(
            500,
            &json!({"error": {"message": "boom"}}),
            &[("retry-after-ms", "1")],
        )
    };
    case(
        &mut p,
        "http 500 every time",
        vec![boom(), boom(), boom(), boom()],
        None,
        doc,
        None,
    );
    let left = srv.left();
    srv.clear_script();
    p.show(
        "answers left unused after http 500 every time",
        &json!(left),
    );
    let choices_null = json!({"id": "x", "object": "chat.completion", "created": 1, "model": "m", "choices": null});
    let with_choices = |choices: Value| {
        let mut b = content("x");
        b["choices"] = choices;
        b
    };
    case(
        &mut p,
        "choices null",
        vec![ans(200, &choices_null)],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "choices empty",
        vec![ans(200, &with_choices(json!([])))],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "plain text 200",
        vec![ans_raw(
            200,
            "upstream says hello",
            &[("content-type", "text/plain")],
        )],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "choice index null (the proxy quirk CompatibleOpenAIModel patches)",
        vec![ans(
            200,
            &with_choices(json!([
        {"index": null, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}])),
        )],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "finish_reason null and no usage",
        vec![ans(
            200,
            &json!({"id": "x", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": null}]}),
        )],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "finish_reason length with null content",
        vec![
            ans(
                200,
                &completion(json!({"content": null}), "length", None, "served-model"),
            ),
            ans(200, &content("second try")),
        ],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "empty content then text",
        vec![ans(200, &content("")), ans(200, &content("now text"))],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "content filter finish",
        vec![ans(
            200,
            &completion(
                json!({"content": null}),
                "content_filter",
                None,
                "served-model",
            ),
        )],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "tool arguments not json",
        vec![
            ans(
                200,
                &completion(
                    json!({"content": null, "tool_calls": [tool_call("call_x", "read_code_components", r#"{"component_ids": ["a.py"#)]}),
                    "tool_calls",
                    None,
                    "served-model",
                ),
            ),
            ans(200, &content("ok")),
        ],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "unknown tool",
        vec![
            ans(
                200,
                &completion(
                    json!({"content": null, "tool_calls": [tool_call("call_u", "write_file", r#"{"p": 1}"#)]}),
                    "tool_calls",
                    None,
                    "served-model",
                ),
            ),
            ans(200, &content("ok")),
        ],
        None,
        doc,
        None,
    );
    let first = case(
        &mut p,
        "first run",
        vec![ans(200, &content("Here is the documentation: ..."))],
        None,
        doc,
        None,
    )
    .unwrap();
    case(
        &mut p,
        "reminder run with message_history",
        vec![ans(200, &content("done"))],
        None,
        "You finished without creating `x.md`.",
        Some(first.all_messages().to_vec()),
    );
    case(
        &mut p,
        "reasoning_content round trip",
        vec![
            ans(
                200,
                &completion(
                    json!({"content": null, "reasoning_content": "I should read A.", "tool_calls": [
            tool_call("call_r", "read_code_components", r#"{"component_ids": ["a.py::A"]}"#)]}),
                    "tool_calls",
                    None,
                    "served-model",
                ),
            ),
            ans(200, &content("done")),
        ],
        None,
        doc,
        None,
    );
    case(
        &mut p,
        "think tags in content round trip",
        vec![
            ans(
                200,
                &completion(
                    json!({"content": "<think>I should read A.</think>Reading.", "tool_calls": [
            tool_call("call_t", "read_code_components", r#"{"component_ids": ["a.py::A"]}"#)]}),
                    "tool_calls",
                    None,
                    "served-model",
                ),
            ),
            ans(200, &content("done")),
        ],
        None,
        doc,
        None,
    );

    // answers of proxies that leave fields out or use other values: accepted or not
    type Change = Box<dyn Fn(&mut Value)>;
    fn at<'v>(body: &'v mut Value, path: &[&str]) -> &'v mut Value {
        let mut node = body;
        for key in path {
            node = match key.parse::<usize>() {
                Ok(i) => &mut node[i],
                Err(_) => &mut node[*key],
            };
        }
        node
    }
    let drop = |path: &'static [&'static str]| -> Change {
        Box::new(move |body: &mut Value| {
            let (last, parent) = path.split_last().unwrap();
            at(body, parent)
                .as_object_mut()
                .unwrap()
                .shift_remove(*last);
        })
    };
    let put = |value: Value, path: &'static [&'static str]| -> Change {
        Box::new(move |body: &mut Value| {
            *at(body, path) = value.clone();
        })
    };
    let calls = |c: Value| put(c, &["choices", "0", "message", "tool_calls"]);
    let variants: Vec<(&str, Change)> = vec![
        ("id missing", drop(&["id"])),
        ("id null", put(Value::Null, &["id"])),
        ("object missing", drop(&["object"])),
        (
            "object other",
            put(json!("chat.completion.chunk"), &["object"]),
        ),
        ("created missing", drop(&["created"])),
        ("created null", put(Value::Null, &["created"])),
        ("created as text", put(json!("1700000000"), &["created"])),
        ("created as float", put(json!(1700000000.5), &["created"])),
        ("model missing", drop(&["model"])),
        ("model null", put(Value::Null, &["model"])),
        ("usage missing", drop(&["usage"])),
        ("usage null", put(Value::Null, &["usage"])),
        (
            "usage total_tokens missing",
            drop(&["usage", "total_tokens"]),
        ),
        (
            "usage prompt_tokens as text",
            put(json!("100"), &["usage", "prompt_tokens"]),
        ),
        ("choice index missing", drop(&["choices", "0", "index"])),
        (
            "choice index as text",
            put(json!("0"), &["choices", "0", "index"]),
        ),
        (
            "finish_reason missing",
            drop(&["choices", "0", "finish_reason"]),
        ),
        (
            "finish_reason other",
            put(json!("end_turn"), &["choices", "0", "finish_reason"]),
        ),
        (
            "finish_reason function_call",
            put(json!("function_call"), &["choices", "0", "finish_reason"]),
        ),
        ("role missing", drop(&["choices", "0", "message", "role"])),
        (
            "role other",
            put(json!("model"), &["choices", "0", "message", "role"]),
        ),
        (
            "content missing",
            drop(&["choices", "0", "message", "content"]),
        ),
        (
            "content as parts list",
            put(
                json!([{"type": "text", "text": "ok"}]),
                &["choices", "0", "message", "content"],
            ),
        ),
        ("tool_calls null", calls(Value::Null)),
        ("tool_calls empty list", calls(json!([]))),
        (
            "tool call without type",
            calls(
                json!([{"id": "c", "function": {"name": "read_code_components", "arguments": "{}"}}]),
            ),
        ),
        (
            "tool call without id",
            calls(
                json!([{"type": "function", "function": {"name": "read_code_components", "arguments": "{}"}}]),
            ),
        ),
        (
            "tool call with empty id",
            calls(
                json!([{"id": "", "type": "function", "function": {"name": "read_code_components", "arguments": "{\"component_ids\": []}"}}]),
            ),
        ),
        (
            "tool call arguments as object",
            calls(
                json!([{"id": "c", "type": "function", "function": {"name": "read_code_components", "arguments": {"component_ids": []}}}]),
            ),
        ),
        (
            "tool call arguments null",
            calls(
                json!([{"id": "c", "type": "function", "function": {"name": "read_code_components", "arguments": null}}]),
            ),
        ),
        (
            "refusal text",
            put(json!("I cannot"), &["choices", "0", "message", "refusal"]),
        ),
        (
            "extra unknown fields",
            put(json!({"x": 1}), &["provider_specific"]),
        ),
        (
            "two choices",
            Box::new(|body: &mut Value| {
                let mut second = body["choices"][0].clone();
                second["index"] = json!(1);
                second["message"] = json!({"role": "assistant", "content": "second"});
                body["choices"].as_array_mut().unwrap().push(second);
            }),
        ),
        (
            "error object with http 200",
            Box::new(|body: &mut Value| {
                *body = json!({"error": {"message": "overloaded", "code": 529}});
            }),
        ),
    ];
    let mut outcomes = Dict::new();
    for (label, change) in &variants {
        let mut body = content("ok");
        change(&mut body);
        srv.set_script(vec![ans(200, &body), ans(200, &content("second answer"))]);
        let agent: Agent<ComponentDeps> = Agent::new(
            Some(openai_model(&base, "main-model", None)),
            AgentOptions {
                tools: vec![wire_read_tool()],
                ..Default::default()
            },
        );
        let got = match codewiki::rt::block_on(agent.run(
            "hi",
            deps(ComponentDeps),
            RunOptions::default(),
        )) {
            Ok(result) => {
                let ModelMessage::Response(last) = &result.all_messages()[1] else {
                    panic!("no answer at index 1")
                };
                json!({"output": result.output, "requests": srv.count(), "model_name": opt_str(&last.model_name),
                    "finish_reason": last.finish_reason.map(|f| json!(f.as_str())).unwrap_or(Value::Null),
                    "parts": last.parts.iter().map(|p| response_part_view(p, View::OpenAI)).collect::<Vec<_>>(),
                    "input_tokens": last.usage.input_tokens})
            }
            Err(e) => {
                let text = e.to_string();
                let lines: Vec<&str> = text.lines().collect();
                json!({"raises": e.class_name(), "first_line": lines.first().copied().unwrap_or(""),
                    "lines_2_3": lines.iter().skip(1).take(2).collect::<Vec<_>>(), "requests": srv.count()})
            }
        };
        outcomes.insert(label.to_string(), got);
        srv.take();
        srv.clear_script();
    }
    p.show(
        "answers of proxies: accepted or not",
        &Value::Object(outcomes),
    );

    // the chain of create_fallback_models: FallbackModel over two wrapped models, each with its own settings
    let chain = || -> Option<Rc<dyn Model>> {
        let a: Rc<dyn Model> = Rc::new(WrapperModel::new(openai_model(
            &base,
            "main-model",
            Some(ModelSettings::max_tokens(1000)),
        )));
        let b: Rc<dyn Model> = Rc::new(WrapperModel::new(openai_model(
            &base,
            "backup-model",
            Some(ModelSettings::max_tokens(2000)),
        )));
        Some(Rc::new(FallbackModel::new(vec![a, b]).with_fallback_on(
            vec![
                FallbackOn::ModelAPIError,
                FallbackOn::UnexpectedModelBehavior,
            ],
        )))
    };
    let bad = || ans(400, &json!({"error": {"message": "no"}}));
    let backup_ok = || {
        ans(
            200,
            &completion(json!({"content": "ok"}), "stop", None, "backup-served"),
        )
    };
    case(
        &mut p,
        "fallback chain: main answers",
        vec![ans(200, &content("ok"))],
        chain(),
        doc,
        None,
    );
    case(
        &mut p,
        "fallback chain: main gets http 400, backup answers",
        vec![bad(), backup_ok()],
        chain(),
        doc,
        None,
    );
    case(
        &mut p,
        "fallback chain: main answer does not parse, backup answers",
        vec![ans(200, &choices_null), backup_ok()],
        chain(),
        doc,
        None,
    );
    case(
        &mut p,
        "fallback chain: both get http 400",
        vec![bad(), bad()],
        chain(),
        doc,
        None,
    );
    case(
        &mut p,
        "fallback chain: empty choices list is not covered",
        vec![ans(200, &with_choices(json!([]))), ans(200, &content("ok"))],
        chain(),
        doc,
        None,
    );
    srv.clear_script();
    compare("openai_wire", RECORDED_OPENAI_WIRE, &p, project_openai_wire);
}

// =====================================================================================================
// google_wire.py

const RECORDED_GOOGLE_WIRE: &str = r###"## model
{
 "base_url": "http://127.0.0.1:<port>",
 "model_name": "gemini-3-pro-preview",
 "system": "google"
}
## tool call then text
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "args": {
      "component_ids": [
       "a.py::A",
       "b.py::B"
      ]
     },
     "kind": "tool-call",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "# Component a.py::A:\nclass A: pass\n\n\n# Component b.py::B:\nnot found\n\n",
     "kind": "tool-return",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "The page is written.",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 120,
    "cache_write_tokens": 0,
    "details": {
     "cached_content_tokens": 120,
     "text_cache_tokens": 120,
     "text_prompt_tokens": 300,
     "thoughts_tokens": 23,
     "tool_use_prompt_tokens": 5
    },
    "input_audio_tokens": 0,
    "input_tokens": 305,
    "output_audio_tokens": 0,
    "output_tokens": 30
   }
  }
 ],
 "output": "The page is written.",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     },
     {
      "parts": [
       {
        "functionCall": {
         "args": {
          "component_ids": [
           "a.py::A",
           "b.py::B"
          ]
         },
         "id": "pyd_ai_<id>",
         "name": "read_code_components"
        },
        "thoughtSignature": "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I="
       }
      ],
      "role": "model"
     },
     {
      "parts": [
       {
        "functionResponse": {
         "id": "pyd_ai_<id>",
         "name": "read_code_components",
         "response": {
          "return_value": "# Component a.py::A:\nclass A: pass\n\n\n# Component b.py::B:\nnot found\n\n"
         }
        }
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 120,
  "cache_write_tokens": 0,
  "details": {
   "cached_content_tokens": 120,
   "text_cache_tokens": 120,
   "text_prompt_tokens": 300,
   "thoughts_tokens": 23,
   "tool_use_prompt_tokens": 5
  },
  "input_tokens": 405,
  "output_tokens": 50,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 455
 }
}
## thought signature round trip
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "I should read A.",
     "kind": "thinking"
    },
    {
     "args": {
      "component_ids": [
       "a.py::A"
      ]
     },
     "kind": "tool-call",
     "provider_details": {
      "thought_signature": "c2lnbmF0dXJlLTE="
     },
     "provider_name": "google",
     "tool_call_id": "fc-1",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "# Component a.py::A:\nclass A: pass\n\n",
     "kind": "tool-return",
     "tool_call_id": "fc-1",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "done",
     "kind": "text",
     "provider_details": {
      "thought_signature": "c2lnbmF0dXJlLTI="
     },
     "provider_name": "google"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "done",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     },
     {
      "parts": [
       {
        "text": "I should read A.",
        "thought": true
       },
       {
        "functionCall": {
         "args": {
          "component_ids": [
           "a.py::A"
          ]
         },
         "id": "fc-1",
         "name": "read_code_components"
        },
        "thoughtSignature": "c2lnbmF0dXJlLTE="
       }
      ],
      "role": "model"
     },
     {
      "parts": [
       {
        "functionResponse": {
         "id": "fc-1",
         "name": "read_code_components",
         "response": {
          "return_value": "# Component a.py::A:\nclass A: pass\n\n"
         }
        }
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 1,
  "total_tokens": 240
 }
}
## text with two function calls
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "Let me read.",
     "kind": "text"
    },
    {
     "args": {
      "component_ids": [
       "a.py::A"
      ]
     },
     "kind": "tool-call",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    },
    {
     "args": {
      "component_ids": []
     },
     "kind": "tool-call",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "# Component a.py::A:\nclass A: pass\n\n",
     "kind": "tool-return",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    },
    {
     "content": "",
     "kind": "tool-return",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "done",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     },
     {
      "parts": [
       {
        "text": "Let me read."
       },
       {
        "functionCall": {
         "args": {
          "component_ids": [
           "a.py::A"
          ]
         },
         "id": "pyd_ai_<id>",
         "name": "read_code_components"
        },
        "thoughtSignature": "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I="
       },
       {
        "functionCall": {
         "args": {
          "component_ids": []
         },
         "id": "pyd_ai_<id>",
         "name": "read_code_components"
        }
       }
      ],
      "role": "model"
     },
     {
      "parts": [
       {
        "functionResponse": {
         "id": "pyd_ai_<id>",
         "name": "read_code_components",
         "response": {
          "return_value": "# Component a.py::A:\nclass A: pass\n\n"
         }
        }
       },
       {
        "functionResponse": {
         "id": "pyd_ai_<id>",
         "name": "read_code_components",
         "response": {
          "return_value": ""
         }
        }
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 2,
  "total_tokens": 240
 }
}
## rejected arguments and unknown tool
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "args": {
      "ids": 1
     },
     "kind": "tool-call",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    },
    {
     "args": {},
     "kind": "tool-call",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "write_file"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": [
      {
       "input": {
        "ids": 1
       },
       "loc": [
        "component_ids"
       ],
       "msg": "Field required",
       "type": "missing"
      },
      {
       "input": 1,
       "loc": [
        "ids"
       ],
       "msg": "Extra inputs are not permitted",
       "type": "extra_forbidden"
      }
     ],
     "kind": "retry-prompt",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "read_code_components"
    },
    {
     "content": "Unknown tool name: 'write_file'. Available tools: 'read_code_components'",
     "kind": "retry-prompt",
     "tool_call_id": "pyd_ai_<id>",
     "tool_name": "write_file"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     },
     {
      "parts": [
       {
        "functionCall": {
         "args": {
          "ids": 1
         },
         "id": "pyd_ai_<id>",
         "name": "read_code_components"
        },
        "thoughtSignature": "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I="
       },
       {
        "functionCall": {
         "args": {},
         "id": "pyd_ai_<id>",
         "name": "write_file"
        }
       }
      ],
      "role": "model"
     },
     {
      "parts": [
       {
        "functionResponse": {
         "id": "pyd_ai_<id>",
         "name": "read_code_components",
         "response": {
          "error": "2 validation errors:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"ids\": 1\n    }\n  },\n  {\n    \"type\": \"extra_forbidden\",\n    \"loc\": [\n      \"ids\"\n    ],\n    \"msg\": \"Extra inputs are not permitted\",\n    \"input\": 1\n  }\n]\n```\n\nFix the errors and try again."
         }
        }
       },
       {
        "functionResponse": {
         "id": "pyd_ai_<id>",
         "name": "write_file",
         "response": {
          "error": "Unknown tool name: 'write_file'. Available tools: 'read_code_components'\n\nFix the errors and try again."
         }
        }
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 200,
  "output_tokens": 40,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 240
 }
}
## first run
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "Here is the documentation: ...",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "Here is the documentation: ...",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## reminder run with message_history
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "Here is the documentation: ...",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  },
  {
   "kind": "request",
   "parts": [
    {
     "content": "You finished without creating `x.md`.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "done",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "done",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     },
     {
      "parts": [
       {
        "text": "Here is the documentation: ..."
       }
      ],
      "role": "model"
     },
     {
      "parts": [
       {
        "text": "You finished without creating `x.md`."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## no system prompt
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## MAX_TOKENS with no parts
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": null,
  "message": "Model token limit (32768) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit.",
  "str": "Model token limit (32768) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit.",
  "type": "UnexpectedModelBehavior"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## MAX_TOKENS with some text
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "length",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "partial",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "MAX_TOKENS"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "partial",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## SAFETY finish
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "UnexpectedModelBehavior",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": "[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 10,\n      \"cache_write_tokens\": 0,\n      \"cache_read_tokens\": 0,\n      \"output_tokens\": 0,\n      \"input_audio_tokens\": 0,\n      \"cache_audio_read_tokens\": 0,\n      \"output_audio_tokens\": 0,\n      \"details\": {}\n    },\n    \"model_name\": \"gemini-served\",\n    \"timestamp\": \"<time>\",\n    \"kind\": \"response\",\n    \"provider_name\": \"google\",\n    \"provider_url\": \"http://127.0.0.1:<port>\",\n    \"provider_details\": {\n      \"finish_reason\": \"SAFETY\"\n    },\n    \"provider_response_id\": null,\n    \"finish_reason\": \"content_filter\",\n    \"run_id\": \"<uuid>\",\n    \"conversation_id\": \"<uuid>\",\n    \"metadata\": null,\n    \"state\": \"complete\"\n  }\n]",
  "message": "Content filter triggered. Finish reason: 'SAFETY'",
  "str": "Content filter triggered. Finish reason: 'SAFETY', body:\n[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 10,\n      \"cache_write_tokens\": 0,\n      \"cache_read_tokens\": 0,\n      \"output_tokens\": 0,\n      \"input_audio_tokens\": 0,\n      \"cache_audio_read_tokens\": 0,\n      \"output_audio_tokens\": 0,\n      \"details\": {}\n    },\n    \"model_name\": \"gemini-served\",\n    \"timestamp\": \"<time>\",\n    \"kind\": \"response\",\n    \"provider_name\": \"google\",\n    \"provider_url\": \"http://127.0.0.1:<port>\",\n    \"provider_details\": {\n      \"finish_reason\": \"SAFETY\"\n    },\n    \"provider_response_id\": null,\n    \"finish_reason\": \"content_filter\",\n    \"run_id\": \"<uuid>\",\n    \"conversation_id\": \"<uuid>\",\n    \"metadata\": null,\n    \"state\": \"complete\"\n  }\n]",
  "type": "ContentFilterError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## no candidates, prompt blocked
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "UnexpectedModelBehavior",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": "[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 10,\n      \"cache_write_tokens\": 0,\n      \"cache_read_tokens\": 0,\n      \"output_tokens\": 0,\n      \"input_audio_tokens\": 0,\n      \"cache_audio_read_tokens\": 0,\n      \"output_audio_tokens\": 0,\n      \"details\": {}\n    },\n    \"model_name\": \"gemini-served\",\n    \"timestamp\": \"<time>\",\n    \"kind\": \"response\",\n    \"provider_name\": \"google\",\n    \"provider_url\": \"http://127.0.0.1:<port>\",\n    \"provider_details\": {\n      \"block_reason\": \"SAFETY\"\n    },\n    \"provider_response_id\": null,\n    \"finish_reason\": \"content_filter\",\n    \"run_id\": \"<uuid>\",\n    \"conversation_id\": \"<uuid>\",\n    \"metadata\": null,\n    \"state\": \"complete\"\n  }\n]",
  "message": "Content filter triggered. Block reason: 'SAFETY'",
  "str": "Content filter triggered. Block reason: 'SAFETY', body:\n[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 10,\n      \"cache_write_tokens\": 0,\n      \"cache_read_tokens\": 0,\n      \"output_tokens\": 0,\n      \"input_audio_tokens\": 0,\n      \"cache_audio_read_tokens\": 0,\n      \"output_audio_tokens\": 0,\n      \"details\": {}\n    },\n    \"model_name\": \"gemini-served\",\n    \"timestamp\": \"<time>\",\n    \"kind\": \"response\",\n    \"provider_name\": \"google\",\n    \"provider_url\": \"http://127.0.0.1:<port>\",\n    \"provider_details\": {\n      \"block_reason\": \"SAFETY\"\n    },\n    \"provider_response_id\": null,\n    \"finish_reason\": \"content_filter\",\n    \"run_id\": \"<uuid>\",\n    \"conversation_id\": \"<uuid>\",\n    \"metadata\": null,\n    \"state\": \"complete\"\n  }\n]",
  "type": "ContentFilterError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## STOP with empty parts then text
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": null,
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 10,
    "output_audio_tokens": 0,
    "output_tokens": 0
   }
  },
  {
   "kind": "request",
   "parts": []
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "now text",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "now text",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 110,
  "output_tokens": 20,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 130
 }
}
## MALFORMED_FUNCTION_CALL then text
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "error",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [],
   "provider_details": {
    "finish_reason": "MALFORMED_FUNCTION_CALL"
   },
   "provider_name": "google",
   "provider_response_id": null,
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 10,
    "output_audio_tokens": 0,
    "output_tokens": 0
   }
  },
  {
   "kind": "request",
   "parts": []
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "now text",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "now text",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 110,
  "output_tokens": 20,
  "requests": 2,
  "tool_calls": 0,
  "total_tokens": 130
 }
}
## no usageMetadata and no modelVersion
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-3-pro-preview",
   "parts": [
    {
     "content": "ok",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": null,
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 0,
    "output_audio_tokens": 0,
    "output_tokens": 0
   }
  }
 ],
 "output": "ok",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 0,
  "output_tokens": 0,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 0
 }
}
## http 400
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 400,
    "message": "nope",
    "status": "INVALID_ARGUMENT"
   }
  },
  "cause": "ClientError",
  "message": "status_code: 400, model_name: gemini-3-pro-preview, body: {'error': {'code': 400, 'message': 'nope', 'status': 'INVALID_ARGUMENT'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 400,
  "str": "status_code: 400, model_name: gemini-3-pro-preview, body: {'error': {'code': 400, 'message': 'nope', 'status': 'INVALID_ARGUMENT'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 403
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 403,
    "message": "nope",
    "status": "PERMISSION_DENIED"
   }
  },
  "cause": "ClientError",
  "message": "status_code: 403, model_name: gemini-3-pro-preview, body: {'error': {'code': 403, 'message': 'nope', 'status': 'PERMISSION_DENIED'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 403,
  "str": "status_code: 403, model_name: gemini-3-pro-preview, body: {'error': {'code': 403, 'message': 'nope', 'status': 'PERMISSION_DENIED'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 404
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 404,
    "message": "nope",
    "status": "NOT_FOUND"
   }
  },
  "cause": "ClientError",
  "message": "status_code: 404, model_name: gemini-3-pro-preview, body: {'error': {'code': 404, 'message': 'nope', 'status': 'NOT_FOUND'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 404,
  "str": "status_code: 404, model_name: gemini-3-pro-preview, body: {'error': {'code': 404, 'message': 'nope', 'status': 'NOT_FOUND'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 429 without retry options
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 429,
    "message": "nope",
    "status": "RESOURCE_EXHAUSTED"
   }
  },
  "cause": "ClientError",
  "message": "status_code: 429, model_name: gemini-3-pro-preview, body: {'error': {'code': 429, 'message': 'nope', 'status': 'RESOURCE_EXHAUSTED'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 429,
  "str": "status_code: 429, model_name: gemini-3-pro-preview, body: {'error': {'code': 429, 'message': 'nope', 'status': 'RESOURCE_EXHAUSTED'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 500 without retry options
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 500,
    "message": "nope",
    "status": "INTERNAL"
   }
  },
  "cause": "ServerError",
  "message": "status_code: 500, model_name: gemini-3-pro-preview, body: {'error': {'code': 500, 'message': 'nope', 'status': 'INTERNAL'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 500,
  "str": "status_code: 500, model_name: gemini-3-pro-preview, body: {'error': {'code': 500, 'message': 'nope', 'status': 'INTERNAL'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 503 without retry options
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 503,
    "message": "nope",
    "status": "UNAVAILABLE"
   }
  },
  "cause": "ServerError",
  "message": "status_code: 503, model_name: gemini-3-pro-preview, body: {'error': {'code': 503, 'message': 'nope', 'status': 'UNAVAILABLE'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 503,
  "str": "status_code: 503, model_name: gemini-3-pro-preview, body: {'error': {'code': 503, 'message': 'nope', 'status': 'UNAVAILABLE'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 200 that is not json
{
 "answers_left_unused": 0,
 "error": {
  "bases": [
   "ValueError",
   "Exception"
  ],
  "str": "Expecting value: line 1 column 1 (char 0)",
  "type": "JSONDecodeError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 503 every time with retry_options attempts=3
{
 "answers_left_unused": 2,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 503,
    "message": "nope",
    "status": "UNAVAILABLE"
   }
  },
  "cause": "ServerError",
  "message": "status_code: 503, model_name: gemini-3-pro-preview, body: {'error': {'code': 503, 'message': 'nope', 'status': 'UNAVAILABLE'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 503,
  "str": "status_code: 503, model_name: gemini-3-pro-preview, body: {'error': {'code': 503, 'message': 'nope', 'status': 'UNAVAILABLE'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}
## http 429 then ok with retry_options attempts=3
{
 "answers_left_unused": 0,
 "messages": [
  {
   "kind": "request",
   "parts": [
    {
     "content": "You are a documentation writer.",
     "kind": "system-prompt"
    },
    {
     "content": "Document module x.",
     "kind": "user-prompt"
    }
   ]
  },
  {
   "finish_reason": "stop",
   "kind": "response",
   "model_name": "gemini-served",
   "parts": [
    {
     "content": "after retry",
     "kind": "text"
    }
   ],
   "provider_details": {
    "finish_reason": "STOP"
   },
   "provider_name": "google",
   "provider_response_id": "resp-1",
   "usage": {
    "cache_audio_read_tokens": 0,
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "details": {},
    "input_audio_tokens": 0,
    "input_tokens": 100,
    "output_audio_tokens": 0,
    "output_tokens": 20
   }
  }
 ],
 "output": "after retry",
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  },
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ],
 "usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "details": {},
  "input_tokens": 100,
  "output_tokens": 20,
  "requests": 1,
  "tool_calls": 0,
  "total_tokens": 120
 }
}
## http 400 with retry_options attempts=3 is not asked again
{
 "answers_left_unused": 1,
 "error": {
  "bases": [
   "ModelAPIError",
   "AgentRunError",
   "RuntimeError",
   "Exception"
  ],
  "body": {
   "error": {
    "code": 400,
    "message": "nope",
    "status": "INVALID_ARGUMENT"
   }
  },
  "cause": "ClientError",
  "message": "status_code: 400, model_name: gemini-3-pro-preview, body: {'error': {'code': 400, 'message': 'nope', 'status': 'INVALID_ARGUMENT'}}",
  "model_name": "gemini-3-pro-preview",
  "status_code": 400,
  "str": "status_code: 400, model_name: gemini-3-pro-preview, body: {'error': {'code': 400, 'message': 'nope', 'status': 'INVALID_ARGUMENT'}}",
  "type": "ModelHTTPError"
 },
 "requests": [
  {
   "body": {
    "contents": [
     {
      "parts": [
       {
        "text": "Document module x."
       }
      ],
      "role": "user"
     }
    ],
    "generationConfig": {
     "maxOutputTokens": 32768,
     "responseModalities": [
      "TEXT"
     ]
    },
    "systemInstruction": {
     "parts": [
      {
       "text": "You are a documentation writer."
      }
     ],
     "role": "user"
    },
    "toolConfig": {
     "functionCallingConfig": {
      "mode": "AUTO"
     }
    },
    "tools": [
     {
      "functionDeclarations": [
       {
        "description": "Read the code of a given list of component ids",
        "name": "read_code_components",
        "parameters_json_schema": {
         "additionalProperties": false,
         "properties": {
          "component_ids": {
           "description": "The ids of the components to read",
           "items": {
            "type": "string"
           },
           "type": "array"
          }
         },
         "required": [
          "component_ids"
         ],
         "type": "object"
        }
       }
      ]
     }
    ]
   },
   "headers": {
    "content-type": "application/json",
    "x-goog-api-key": "test-key"
   },
   "method": "POST",
   "path": "/v1beta/models/gemini-3-pro-preview:generateContent"
  }
 ]
}"###;

/// Of the cases the probe runs on a client without retry options, the first request (see `google_wire`).
fn project_google_wire(title: &str, v: &mut Value) {
    project_common(v);
    if title == "model" {
        v.as_object_mut().unwrap().shift_remove("system");
    }
    if NO_RETRY_CASES.contains(&title) {
        if let Some(Value::Array(reqs)) = v.get_mut("requests") {
            reqs.truncate(1);
        }
    }
}

const NO_RETRY_CASES: [&str; 3] = [
    "http 429 without retry options",
    "http 500 without retry options",
    "http 503 without retry options",
];

fn candidate(parts: Value, finish: &str, usage: Option<Value>) -> Value {
    json!({"candidates": [{"content": {"role": "model", "parts": parts}, "finishReason": finish, "index": 0}],
        "usageMetadata": usage.unwrap_or_else(|| json!({"promptTokenCount": 100, "candidatesTokenCount": 20, "totalTokenCount": 120})),
        "modelVersion": "gemini-served", "responseId": "resp-1"})
}

fn google_seen(srv: &Server) -> Value {
    Value::Array(
        srv.take()
            .iter()
            .map(|r| {
                let heads: Dict = r
                    .headers
                    .iter()
                    .filter(|(k, _)| {
                        ["x-goog-api-key", "content-type", "authorization"].contains(&k.as_str())
                    })
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect();
                json!({"method": "POST", "path": r.path, "headers": heads, "body": r.body()})
            })
            .collect(),
    )
}

#[test]
fn google_wire() {
    let _env = clean_env();
    let _sleep = genai::SLEEP.set(Arc::new(|_: f64| {}));
    let srv = Server::start(ans(
        500,
        &json!({"error": {"code": 500, "message": "no script", "status": "INTERNAL"}}),
    ));
    pyenv::set("GOOGLE_GEMINI_BASE_URL", &srv.url);
    // `genai.Client(vertexai=False, api_key="test-key", http_options=HttpOptions(base_url=..))`: the genai
    // facade reads the base URL from GOOGLE_GEMINI_BASE_URL.
    let client = genai::Client::new(genai::Auth::ApiKey("test-key".into())).unwrap();
    let make_model = |name: &str| -> Rc<dyn Model> {
        Rc::new(GoogleModel::new(
            name,
            GoogleProvider::new(client.clone()),
            Some(ModelSettings::max_tokens(32768)),
        ))
    };
    let mut p = Printed::default();
    let m = GoogleModel::new(
        "gemini-3-pro-preview",
        GoogleProvider::new(client.clone()),
        Some(ModelSettings::max_tokens(32768)),
    );
    p.show(
        "model",
        &json!({"model_name": m.model_name(), "base_url": m.client().base_url()}),
    );

    let case = |p: &mut Printed,
                title: &str,
                script: Vec<Answer>,
                prompt: &str,
                history: Option<Vec<ModelMessage>>,
                system_prompt: Option<&str>| {
        srv.set_script(script);
        let agent = wire_agent(make_model("gemini-3-pro-preview"), system_prompt, 3, true);
        let mut out = Dict::new();
        let options = RunOptions {
            usage_limits: Some(UsageLimits::new(Some(100))),
            message_history: history,
        };
        let result = match codewiki::rt::block_on(agent.run(prompt, deps(ComponentDeps), options)) {
            Ok(result) => {
                out.insert("output".into(), json!(result.output));
                out.insert("usage".into(), run_usage_view(&result.usage, true));
                out.insert(
                    "messages".into(),
                    messages_view(result.all_messages(), View::Google),
                );
                Some(result)
            }
            Err(e) => {
                out.insert("error".into(), agent_error_view(&e, View::Google));
                None
            }
        };
        out.insert("requests".into(), google_seen(&srv));
        out.insert("answers_left_unused".into(), json!(srv.left()));
        srv.clear_script();
        p.show(title, &Value::Object(out));
        result
    };
    let doc = "Document module x.";
    let sys = Some("You are a documentation writer.");
    let call = json!({"functionCall": {"name": "read_code_components", "args": {"component_ids": ["a.py::A", "b.py::B"]}}});
    case(
        &mut p,
        "tool call then text",
        vec![
            ans(200, &candidate(json!([call]), "STOP", None)),
            ans(
                200,
                &candidate(
                    json!([{"text": "The page is written."}]),
                    "STOP",
                    Some(json!({"promptTokenCount": 300,
            "candidatesTokenCount": 7, "totalTokenCount": 330, "thoughtsTokenCount": 23, "cachedContentTokenCount": 120,
            "toolUsePromptTokenCount": 5, "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 300}],
            "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": 120}]})),
                ),
            ),
        ],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "thought signature round trip",
        vec![
            ans(
                200,
                &candidate(
                    json!([{"text": "I should read A.", "thought": true},
            {"functionCall": {"name": "read_code_components", "args": {"component_ids": ["a.py::A"]}, "id": "fc-1"},
             "thoughtSignature": "c2lnbmF0dXJlLTE="}]),
                    "STOP",
                    None,
                ),
            ),
            ans(
                200,
                &candidate(
                    json!([{"text": "done", "thoughtSignature": "c2lnbmF0dXJlLTI="}]),
                    "STOP",
                    None,
                ),
            ),
        ],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "text with two function calls",
        vec![
            ans(
                200,
                &candidate(
                    json!([{"text": "Let me read."},
            {"functionCall": {"name": "read_code_components", "args": {"component_ids": ["a.py::A"]}}},
            {"functionCall": {"name": "read_code_components", "args": {"component_ids": []}}}]),
                    "STOP",
                    None,
                ),
            ),
            ans(200, &candidate(json!([{"text": "done"}]), "STOP", None)),
        ],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "rejected arguments and unknown tool",
        vec![
            ans(
                200,
                &candidate(
                    json!([{"functionCall": {"name": "read_code_components", "args": {"ids": 1}}},
            {"functionCall": {"name": "write_file", "args": {}}}]),
                    "STOP",
                    None,
                ),
            ),
            ans(200, &candidate(json!([{"text": "ok"}]), "STOP", None)),
        ],
        doc,
        None,
        sys,
    );
    let first = case(
        &mut p,
        "first run",
        vec![ans(
            200,
            &candidate(
                json!([{"text": "Here is the documentation: ..."}]),
                "STOP",
                None,
            ),
        )],
        doc,
        None,
        sys,
    )
    .unwrap();
    case(
        &mut p,
        "reminder run with message_history",
        vec![ans(
            200,
            &candidate(json!([{"text": "done"}]), "STOP", None),
        )],
        "You finished without creating `x.md`.",
        Some(first.all_messages().to_vec()),
        sys,
    );
    case(
        &mut p,
        "no system prompt",
        vec![ans(200, &candidate(json!([{"text": "ok"}]), "STOP", None))],
        doc,
        None,
        None,
    );
    let small = json!({"promptTokenCount": 10, "totalTokenCount": 10});
    case(
        &mut p,
        "MAX_TOKENS with no parts",
        vec![ans(
            200,
            &json!({"candidates": [{"content": {"role": "model"}, "finishReason": "MAX_TOKENS", "index": 0}],
        "usageMetadata": small, "modelVersion": "gemini-served"}),
        )],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "MAX_TOKENS with some text",
        vec![ans(
            200,
            &candidate(json!([{"text": "partial"}]), "MAX_TOKENS", None),
        )],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "SAFETY finish",
        vec![ans(
            200,
            &json!({"candidates": [{"finishReason": "SAFETY", "index": 0}],
        "usageMetadata": small, "modelVersion": "gemini-served"}),
        )],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "no candidates, prompt blocked",
        vec![ans(
            200,
            &json!({"promptFeedback": {"blockReason": "SAFETY"},
        "usageMetadata": small, "modelVersion": "gemini-served"}),
        )],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "STOP with empty parts then text",
        vec![
            ans(
                200,
                &json!({"candidates": [{"content": {"role": "model", "parts": []}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": small, "modelVersion": "gemini-served"}),
            ),
            ans(200, &candidate(json!([{"text": "now text"}]), "STOP", None)),
        ],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "MALFORMED_FUNCTION_CALL then text",
        vec![
            ans(
                200,
                &json!({"candidates": [{"content": {"role": "model"}, "finishReason": "MALFORMED_FUNCTION_CALL", "index": 0}],
            "usageMetadata": small, "modelVersion": "gemini-served"}),
            ),
            ans(200, &candidate(json!([{"text": "now text"}]), "STOP", None)),
        ],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "no usageMetadata and no modelVersion",
        vec![ans(
            200,
            &json!({"candidates": [
        {"content": {"role": "model", "parts": [{"text": "ok"}]}, "finishReason": "STOP", "index": 0}]}),
        )],
        doc,
        None,
        sys,
    );
    let err = |code: u16, status: &str| json!({"error": {"code": code, "message": "nope", "status": status}});
    case(
        &mut p,
        "http 400",
        vec![ans(400, &err(400, "INVALID_ARGUMENT"))],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 403",
        vec![ans(403, &err(403, "PERMISSION_DENIED"))],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 404",
        vec![ans(404, &err(404, "NOT_FOUND"))],
        doc,
        None,
        sys,
    );
    // The probe's client without retry options sends once. The genai facade's client always has the
    // source's retry options (3 tries): the answer is given for each try, the error is the same, and the
    // first request is compared (`project_google_wire`).
    case(
        &mut p,
        "http 429 without retry options",
        vec![ans(429, &err(429, "RESOURCE_EXHAUSTED")); 3],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 500 without retry options",
        vec![ans(500, &err(500, "INTERNAL")); 3],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 503 without retry options",
        vec![ans(503, &err(503, "UNAVAILABLE")); 3],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 200 that is not json",
        vec![ans_raw(200, "upstream says hello", &[])],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 503 every time with retry_options attempts=3",
        vec![ans(503, &err(503, "UNAVAILABLE")); 5],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 429 then ok with retry_options attempts=3",
        vec![
            ans(429, &err(429, "RESOURCE_EXHAUSTED")),
            ans(
                200,
                &candidate(json!([{"text": "after retry"}]), "STOP", None),
            ),
        ],
        doc,
        None,
        sys,
    );
    case(
        &mut p,
        "http 400 with retry_options attempts=3 is not asked again",
        vec![ans(400, &err(400, "INVALID_ARGUMENT")); 2],
        doc,
        None,
        sys,
    );
    let _ = google_process_response;
    compare("google_wire", RECORDED_GOOGLE_WIRE, &p, project_google_wire);
}
