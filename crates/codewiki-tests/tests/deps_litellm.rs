//! Probe tests of the facade `codewiki::deps::litellm` (the Python library `litellm` 1.100.4).
//!
//! One test per probe recorded on the Python package `litellm`. Each test runs the probe's cases through
//! `completion_with` (contract section 4) with the probe's world: a recording transport that answers with
//! the canned reply, the clock 2025-01-02T03:04:05Z, a map as the environment (the probe's cleaned
//! environment, its HOME a temp folder) and a collecting stdout. It prints each case as the probe prints it
//! (`json.dumps(.., sort_keys=True, ensure_ascii=False)`) and compares the lines with the recorded stdout.
//!
//! No network. The only real HTTP is the "302 redirect" cases: redirects are the transport's job (contract
//! 4.1), so they run the real `ReqwestTransport` against a listener on 127.0.0.1 that always redirects.
//!
//! What the facade cannot show is left out of the recorded lines, and only that (`project`):
//! - `usage_full` (the whole Python usage object, "for reference; only the fields above are part of the
//!   contract", contract of `ModelResponse`);
//! - `python_traceback_follows` (the facade's message is the first line only, by its contract);
//! - the client headers `accept-encoding` and `connection` (the spec: the facade turns compression off and
//!   sends no accept-encoding); `user-agent` is printed from `USER_AGENT`, the real transport's default
//!   header, and the `timeout` object from `TransportOptions::from_env` (the same transport's settings);
//! - in p02, the download of litellm's beta-header table from GitHub at the first OAuth call (the spec:
//!   "What `import litellm` does and the facade does not").
//! `host` and `content-length` are added to the request's headers as the transport adds them (contract 4.1).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use codewiki::deps::litellm::{
    self as ll, AwsChain, BedrockRoute, HttpRequest, HttpResponse, Io, LitellmError, Message,
    ModelResponse, ReqwestTransport, SendError, Transport, TransportOptions, Usage, USER_AGENT,
};
use codewiki::py::json::{dumps, loads, DumpOptions};
use serde_json::{json, Map, Value};

// =====================================================================================================
// The probes' world

/// 2025-01-02T03:04:05Z, the clock botocore signs with in the probes.
const NOW_SECS: u64 = 1_735_787_045;

/// What the provider answers.
#[derive(Clone)]
enum Reply {
    Http {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// The transport raises (httpx's ConnectError, ReadTimeout, ..): the text is httpx's.
    Fail(SendError),
}

/// The probes' `reply(body, status, headers)`: a JSON body written by `json.dumps`, content-type JSON
/// unless the headers say otherwise.
fn reply(body: &Value, status: u16, headers: &[(&str, &str)]) -> Reply {
    reply_bytes(
        dumps(body, &DumpOptions::default()).as_bytes(),
        status,
        headers,
    )
}

fn reply_bytes(body: &[u8], status: u16, headers: &[(&str, &str)]) -> Reply {
    let mut all: Vec<(String, String)> =
        vec![("content-type".to_string(), "application/json".to_string())];
    for (k, v) in headers {
        match all.iter_mut().find(|(n, _)| n == k) {
            Some(h) => h.1 = v.to_string(),
            None => all.push((k.to_string(), v.to_string())),
        }
    }
    Reply::Http {
        status,
        headers: all,
        body: body.to_vec(),
    }
}

/// The recorder that stands in for httpx's transport.
struct Fake {
    seen: Mutex<Vec<HttpRequest>>,
    reply: Mutex<Reply>,
}

impl Transport for Fake {
    fn post(&self, request: &HttpRequest) -> Result<HttpResponse, SendError> {
        self.seen.lock().unwrap().push(request.clone());
        match self.reply.lock().unwrap().clone() {
            Reply::Http {
                status,
                headers,
                body,
            } => Ok(HttpResponse {
                status,
                headers,
                body,
            }),
            Reply::Fail(e) => Err(e),
        }
    }
}

/// One call of `llm_services._call_llm_via_litellm`.
#[derive(Clone)]
struct Call {
    model: String,
    prompt: String,
    system: Option<String>,
    api_key: Option<String>,
    max_tokens: u64,
}

impl Call {
    fn prompt(mut self, p: &str) -> Call {
        self.prompt = p.to_string();
        self
    }
    fn system(mut self, s: Option<&str>) -> Call {
        self.system = s.map(str::to_string);
        self
    }
    fn key(mut self, k: Option<&str>) -> Call {
        self.api_key = k.map(str::to_string);
        self
    }
    fn max(mut self, n: u64) -> Call {
        self.max_tokens = n;
        self
    }
    /// `llm_services._messages`.
    fn messages(&self) -> Vec<Message> {
        let mut out = Vec::new();
        if let Some(s) = self.system.as_deref().filter(|s| !s.is_empty()) {
            out.push(Message::new("system", s));
        }
        out.push(Message::new("user", self.prompt.clone()));
        out
    }
}

/// The probes' `completion(litellm_model, ..)` (provider anthropic).
fn completion(model: &str) -> Call {
    Call {
        model: model.to_string(),
        prompt: "Group these components.".to_string(),
        system: None,
        api_key: Some("sk-ant-test".to_string()),
        max_tokens: 32768,
    }
}

/// The probes' `bedrock(model_id, ..)`: api_key is None.
fn bedrock(model_id: &str) -> Call {
    Call {
        model: format!("bedrock/{model_id}"),
        prompt: "Group these components.".to_string(),
        system: None,
        api_key: None,
        max_tokens: 32768,
    }
}

/// What one call gave.
struct Outcome {
    result: Result<ModelResponse, LitellmError>,
    requests: Vec<HttpRequest>,
    stdout: String,
    timeout: f64,
}

/// What CodeWiki reads of response.usage (the probes' `usage_read`).
fn usage_read(usage: Option<&Usage>) -> Value {
    let Some(u) = usage else { return Value::Null };
    json!({
        "usage_to_dict": {"completion_tokens": u.completion_tokens, "prompt_tokens": u.prompt_tokens, "total_tokens": u.total_tokens},
        "prompt_tokens_details.cached_tokens": u.prompt_tokens_details.as_ref().and_then(|d| d.cached_tokens),
    })
}

/// What CodeWiki reads of the answer (the probes' `view`).
fn view(r: &ModelResponse) -> Value {
    let c = r.choices.first();
    json!({
        "type": "ModelResponse",
        "model": r.model,
        "choices": r.choices.len(),
        "content": c.and_then(|c| c.message.content.clone()),
        "finish_reason": c.and_then(|c| c.finish_reason.clone()),
        "usage": usage_read(r.usage.as_ref()),
    })
}

/// `[c.__name__ for c in type(e).__mro__[1:-3]]`: litellm's class tree, as the probes record it.
fn bases(class: &str) -> Vec<&'static str> {
    let status = ["APIStatusError", "APIError", "OpenAIError"];
    let mut out: Vec<&'static str> = match class {
        "BadRequestError" => vec!["BadRequestError"],
        "ContextWindowExceededError" => vec!["BadRequestError", "BadRequestError"],
        "AuthenticationError" => vec!["AuthenticationError"],
        "PermissionDeniedError" => vec!["PermissionDeniedError"],
        "NotFoundError" => vec!["NotFoundError"],
        "RateLimitError" => vec!["RateLimitError"],
        "InternalServerError" => vec!["InternalServerError"],
        "ServiceUnavailableError" | "BadGatewayError" => vec![],
        "Timeout" => {
            return vec![
                "APITimeoutError",
                "APIConnectionError",
                "APIError",
                "OpenAIError",
            ]
        }
        "APIConnectionError" => return vec!["APIConnectionError", "APIError", "OpenAIError"],
        other => panic!("no Python class {other}"),
    };
    out.extend(status);
    out
}

fn host_and_path(url: &str) -> (String, String) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    match rest.find('/') {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.to_string(), "/".to_string()),
    }
}

struct Probe {
    lines: Vec<String>,
    /// FIRST: the client's own headers and timeouts are shown on the first request only
    first: bool,
    body: bool,
    requests: bool,
    headers: Option<Vec<&'static str>>,
    result: Option<Vec<&'static str>>,
    /// os.environ after the probe's clean-up (and what a probe sets for all its cases)
    env: BTreeMap<String, String>,
    fake: Fake,
    home: tempfile::TempDir,
}

impl Probe {
    fn new() -> Probe {
        let home = tempfile::Builder::new()
            .prefix("litellm-probe-")
            .tempdir()
            .expect("a temp folder");
        let mut env = BTreeMap::new();
        env.insert(
            "LITELLM_LOCAL_MODEL_COST_MAP".to_string(),
            "True".to_string(),
        );
        env.insert("AWS_EC2_METADATA_DISABLED".to_string(), "true".to_string());
        env.insert(
            "HOME".to_string(),
            home.path().to_string_lossy().into_owned(),
        );
        Probe {
            lines: Vec::new(),
            first: true,
            body: true,
            requests: true,
            headers: None,
            result: None,
            env,
            fake: Fake {
                seen: Mutex::new(Vec::new()),
                reply: Mutex::new(Reply::Fail(SendError::Other("no reply".into()))),
            },
            home,
        }
    }

    fn reply(&self, r: Reply) {
        *self.fake.reply.lock().unwrap() = r;
    }

    /// One call with the probe's world; `transport` replaces the recorder.
    fn call(
        &self,
        call: &Call,
        env: &[(&str, &str)],
        transport: Option<&dyn Transport>,
    ) -> Outcome {
        let mut map = self.env.clone();
        for (k, v) in env {
            map.insert(k.to_string(), v.to_string());
        }
        let lookup = move |k: &str| map.get(k).cloned();
        let timeout = TransportOptions::from_env(&lookup).timeout_seconds;
        let printed = RefCell::new(String::new());
        let write = |s: &str| printed.borrow_mut().push_str(s);
        let now = || UNIX_EPOCH + Duration::from_secs(NOW_SECS);
        // litellm's credentials cache is flushed before each case: a new chain per call
        let chain = AwsChain::new();
        self.fake.seen.lock().unwrap().clear();
        let io = Io {
            env: &lookup,
            now: &now,
            credentials: &chain,
            transport: transport.unwrap_or(&self.fake),
            stdout: &write,
            timeout_seconds: timeout,
        };
        let result = ll::completion_with(
            &io,
            &call.model,
            &call.messages(),
            call.max_tokens,
            call.api_key.as_deref(),
        );
        let requests = self.fake.seen.lock().unwrap().clone();
        Outcome {
            result,
            requests,
            stdout: printed.into_inner(),
            timeout,
        }
    }

    /// One request as the recorder of the probes shows it.
    fn request_json(&mut self, q: &HttpRequest, timeout: f64) -> Value {
        let (host, path) = host_and_path(&q.url);
        let mut heads = Map::new();
        for (k, v) in &q.headers {
            heads.insert(k.to_ascii_lowercase(), json!(v));
        }
        heads.entry("host").or_insert(json!(host));
        heads
            .entry("content-length")
            .or_insert(json!(q.body.len().to_string()));
        let mut o = json!({
            "method": "POST",
            "url": q.url,
            "path_bytes": path,
            "headers": sorted_map(heads),
            "client_headers": {"user-agent": USER_AGENT},
            "timeout": {"connect": timeout, "pool": timeout, "read": timeout, "write": timeout},
            "body": String::from_utf8_lossy(&q.body),
        });
        let m = o.as_object_mut().unwrap();
        if !self.first {
            m.remove("client_headers");
            m.remove("timeout");
        }
        if !self.body {
            m.remove("body");
        }
        if let Some(keep) = &self.headers {
            let kept: Map<String, Value> = m["headers"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(k, _)| keep.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            m.insert("headers".to_string(), Value::Object(kept));
            m.remove("path_bytes");
        }
        self.first = false;
        o
    }

    /// The probes' `show(case, call, env)`.
    fn show(&mut self, case: &str, call: &Call, env: &[(&str, &str)]) {
        let got = self.call(call, env, None);
        let mut res = match &got.result {
            Ok(r) => view(r),
            Err(e) => {
                json!({"error": e.class_name(), "module": "litellm.exceptions", "message": e.message, "status_code": e.status_code})
            }
        };
        let mut reqs = Vec::new();
        for q in &got.requests {
            reqs.push(self.request_json(q, got.timeout));
        }
        if let Some(keep) = &self.result {
            if res.get("error").is_none() {
                let kept: Map<String, Value> = res
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(k, _)| keep.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                res = Value::Object(kept);
            }
        }
        let mut out = json!({"case": case, "requests": if self.requests { json!(reqs) } else { json!(reqs.len()) }, "result": res});
        if !env.is_empty() {
            let m: Map<String, Value> =
                env.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
            out["env"] = Value::Object(m);
        }
        if !got.stdout.is_empty() {
            out["stdout"] = json!(got.stdout);
        }
        self.lines
            .push(dumps(&out, &DumpOptions::default().sorted().unicode()));
    }

    /// The `case()` of p05 and p10: the error with its bases, provider and model; stdout always.
    fn error_line(&mut self, case: &str, got: &Outcome, requests: usize) {
        let res = match &got.result {
            Ok(r) => view(r),
            Err(e) => {
                json!({"error": e.class_name(), "bases": bases(e.class_name()), "message": e.message,
                "status_code": e.status_code, "llm_provider": e.llm_provider, "model": e.model})
            }
        };
        let out = json!({"case": case, "requests": requests, "result": res, "stdout": got.stdout});
        self.lines
            .push(dumps(&out, &DumpOptions::default().sorted().unicode()));
    }

    fn error_case(&mut self, case: &str, r: Reply, call: &Call) {
        self.reply(r);
        let got = self.call(call, &[], None);
        let n = got.requests.len();
        self.error_line(case, &got, n);
    }

    /// "302 redirect": the real transport against a listener that redirects every request.
    fn redirect_case(&mut self, case: &str, call: &Call, base_var: &str) {
        let (base, count) = redirect_server();
        let mut options = TransportOptions::from_env(&|_: &str| None);
        options.proxies = false;
        let transport = ReqwestTransport::new(&options).expect("the real transport");
        let got = self.call(call, &[(base_var, base.as_str())], Some(&transport));
        let n = count.load(Ordering::SeqCst);
        self.error_line(case, &got, n);
    }
}

fn sorted_map(m: Map<String, Value>) -> Value {
    let b: BTreeMap<String, Value> = m.into_iter().collect();
    Value::Object(b.into_iter().collect())
}

/// A listener that answers every request with a redirect to a new path of itself.
fn redirect_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let base = format!("http://{}", listener.local_addr().expect("the address"));
    let count = Arc::new(AtomicUsize::new(0));
    let (c2, b2) = (count.clone(), base.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let n = c2.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            let head_end = loop {
                if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(i);
                }
                match conn.read(&mut buf) {
                    Ok(0) | Err(_) => break None,
                    Ok(k) => data.extend_from_slice(&buf[..k]),
                }
            };
            let Some(head_end) = head_end else { continue };
            let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            let mut have = data.len() - head_end - 4;
            while have < length {
                match conn.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => have += k,
                }
            }
            let answer = format!("HTTP/1.1 302 Found\r\nlocation: {b2}/r/{n}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            let _ = conn.write_all(answer.as_bytes());
        }
    });
    (base, count)
}

// =====================================================================================================
// Comparing

/// The recorded line with what the facade cannot show left out (see the top of the file).
fn project(line: &str) -> String {
    let mut v =
        loads(line).unwrap_or_else(|e| panic!("a recorded line that is not JSON: {e:?}\n{line}"));
    if let Some(Value::Object(r)) = v.get_mut("result") {
        r.remove("usage_full");
        r.remove("python_traceback_follows");
    }
    if let Some(Value::Array(reqs)) = v.get_mut("requests") {
        reqs.retain(|q| {
            !q["url"]
                .as_str()
                .is_some_and(|u| u.starts_with("https://raw.githubusercontent.com/"))
        });
        for q in reqs.iter_mut() {
            if let Some(Value::Object(c)) = q.get_mut("client_headers") {
                c.remove("accept-encoding");
                c.remove("connection");
            }
        }
    }
    dumps(&v, &DumpOptions::default().sorted().unicode())
}

fn compare(probe: &str, recorded: &str, lines: &[String]) {
    let expected: Vec<String> = recorded.lines().map(project).collect();
    let actual: Vec<String> = lines.iter().map(|l| project(l)).collect();
    let mut failures = Vec::new();
    if expected.len() != actual.len() {
        failures.push(format!(
            "{} lines recorded, {} printed",
            expected.len(),
            actual.len()
        ));
    }
    for (i, want) in expected.iter().enumerate() {
        let got = actual.get(i).map(String::as_str).unwrap_or("<none>");
        if want != got {
            failures.push(format!(
                "line {}\n  expected: {want}\n  actual:   {got}",
                i + 1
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

// =====================================================================================================
// Anthropic

const M: &str = "anthropic/claude-sonnet-4-20250514";

fn anthropic_answer() -> Value {
    json!({"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-sonnet-4-20250514",
        "content": [{"type": "text", "text": "hello"}], "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 11, "output_tokens": 2}})
}

/// The probes' `body = dict(BASE); body[k] = v` (`None` value: the key is popped).
fn changed(base: &Value, changes: &[(&str, Option<Value>)]) -> Value {
    let mut out = Map::new();
    for (k, v) in base.as_object().unwrap() {
        match changes.iter().find(|(n, _)| n == k) {
            Some((_, None)) => {}
            Some((_, Some(nv))) => {
                out.insert(k.clone(), nv.clone());
            }
            None => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    for (k, v) in changes {
        if let Some(v) = v {
            if !out.contains_key(*k) {
                out.insert(k.to_string(), v.clone());
            }
        }
    }
    Value::Object(out)
}

const RECORDED_P01: &str = r###"{"case": "no system prompt", "requests": [{"body": "{\"model\": \"claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768}", "client_headers": {"accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "user-agent": "litellm/1.100.4"}, "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "156", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "timeout": {"connect": 600.0, "pool": 600.0, "read": 600.0, "write": 600.0}, "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}, "usage_full": {"cache_creation_input_tokens": 0, "cache_read_input_tokens": 0, "completion_tokens": 2, "completion_tokens_details": {"accepted_prediction_tokens": null, "audio_tokens": null, "image_tokens": null, "reasoning_tokens": 0, "rejected_prediction_tokens": null, "text_tokens": 2, "video_tokens": null}, "inference_geo": null, "iterations": null, "prompt_tokens": 11, "prompt_tokens_details": {"audio_tokens": null, "cache_creation_tokens": 0, "cache_write_tokens": 0, "cached_tokens": 0, "image_tokens": null, "text_tokens": 11, "video_tokens": null}, "service_tier": null, "speed": null, "total_tokens": 13}}}
{"case": "system prompt", "requests": [{"body": "{\"model\": \"claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768, \"system\": [{\"type\": \"text\", \"text\": \"You are a helpful assistant.\"}]}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "226", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "non-ascii, quotes, newlines, control chars, trailing spaces", "requests": [{"body": "{\"model\": \"claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Ti\\u1ebfng Vi\\u1ec7t \\\"q\\\" 'a' \\\\ /\\n\\ttab \\u0001\\u007f \\u00e9 \\u65e5\\u672c \\ud83d\\ude00 </script>  \"}]}], \"max_tokens\": 32768, \"system\": [{\"type\": \"text\", \"text\": \"sys\\r\\n \"}]}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "283", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "empty prompt", "requests": [{"body": "{\"model\": \"claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"[System: Empty message content sanitised to satisfy protocol]\"}]}], \"max_tokens\": 32768}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "194", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "whitespace prompt", "requests": [{"body": "{\"model\": \"claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"[System: Empty message content sanitised to satisfy protocol]\"}]}], \"max_tokens\": 32768}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "194", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "max_tokens 1", "requests": [{"body": "{\"model\": \"claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 1}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "152", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "model already prefixed twice", "requests": [{"body": "{\"model\": \"anthropic/claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "166", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "model name with dots and a colon", "requests": [{"body": "{\"model\": \"claude-3.5:beta\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "147", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "model not in litellm's model map", "requests": [{"body": "{\"model\": \"my-own-model\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "144", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "a retired model name, not in the map either", "requests": [{"body": "{\"model\": \"claude-3-5-haiku-20241022\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "157", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "a known name of another provider", "requests": [{"body": "{\"model\": \"gpt-4o\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768}", "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "138", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stdout for model name claude-opus-4-5", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name claude-sonnet-4-5-20250929", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name claude-haiku-4-5", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name claude-3-opus-20240229", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name claude-3-5-sonnet-20241022", "requests": 1, "result": {"content": "hello"}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "stdout for model name claude-3-5-sonnet-latest", "requests": 1, "result": {"content": "hello"}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "stdout for model name claude-3-7-sonnet-latest", "requests": 1, "result": {"content": "hello"}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "stdout for model name claude-sonnet-9", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name claude-opus-9-20270101", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name CLAUDE-SONNET-4-5", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name glm-4.7", "requests": 1, "result": {"content": "hello"}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "stdout for model name kimi-k2", "requests": 1, "result": {"content": "hello"}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "stdout for model name deepseek-chat", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name openrouter/x", "requests": 1, "result": {"content": "hello"}}
{"case": "stdout for model name foo/bar", "requests": 1, "result": {"content": "hello"}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
"###;

#[test]
fn p01_anthropic_request() {
    let mut p = Probe::new();
    p.reply(reply(&anthropic_answer(), 200, &[]));
    p.show("no system prompt", &completion(M), &[]);
    p.show(
        "system prompt",
        &completion(M).system(Some("You are a helpful assistant.")),
        &[],
    );
    p.show("non-ascii, quotes, newlines, control chars, trailing spaces",
        &completion(M).prompt("Ti\u{1ebf}ng Vi\u{1ec7}t \"q\" 'a' \\ /\n\ttab \x01\x7f \u{e9} \u{65e5}\u{672c} \u{1F600} </script>  ").system(Some("sys\r\n ")), &[]);
    p.show("empty prompt", &completion(M).prompt(""), &[]);
    p.show("whitespace prompt", &completion(M).prompt(" \n\t"), &[]);
    p.show("max_tokens 1", &completion(M).max(1), &[]);
    p.show(
        "model already prefixed twice",
        &completion("anthropic/anthropic/claude-sonnet-4-20250514"),
        &[],
    );
    p.show(
        "model name with dots and a colon",
        &completion("anthropic/claude-3.5:beta"),
        &[],
    );
    p.show(
        "model not in litellm's model map",
        &completion("anthropic/my-own-model"),
        &[],
    );
    p.show(
        "a retired model name, not in the map either",
        &completion("anthropic/claude-3-5-haiku-20241022"),
        &[],
    );
    p.show(
        "a known name of another provider",
        &completion("anthropic/gpt-4o"),
        &[],
    );
    p.requests = false;
    p.result = Some(vec!["content"]);
    for name in [
        "claude-opus-4-5",
        "claude-sonnet-4-5-20250929",
        "claude-haiku-4-5",
        "claude-3-opus-20240229",
        "claude-3-5-sonnet-20241022",
        "claude-3-5-sonnet-latest",
        "claude-3-7-sonnet-latest",
        "claude-sonnet-9",
        "claude-opus-9-20270101",
        "CLAUDE-SONNET-4-5",
        "glm-4.7",
        "kimi-k2",
        "deepseek-chat",
        "openrouter/x",
        "foo/bar",
    ] {
        p.show(
            &format!("stdout for model name {name}"),
            &completion(&format!("anthropic/{name}")).prompt("p").max(1),
            &[],
        );
    }
    compare("p01_anthropic_request", RECORDED_P01, &p.lines);
}

const RECORDED_P02: &str = r###"{"case": "key from the call", "requests": [{"body": "{\"model\": \"claude-sonnet-4-20250514\", \"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"p\"}]}], \"max_tokens\": 1}", "client_headers": {"accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "user-agent": "litellm/1.100.4"}, "headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "timeout": {"connect": 600.0, "pool": 600.0, "read": 600.0, "write": 600.0}, "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "key None, nothing in env", "requests": [], "result": {"error": "AuthenticationError", "message": "litellm.AuthenticationError: Missing Anthropic API Key - A call is being made to anthropic but no key is set either in the environment variables or via params. Please set `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` in your environment vars", "module": "litellm.exceptions", "status_code": 401}}
{"case": "key empty, nothing in env", "requests": [], "result": {"error": "AuthenticationError", "message": "litellm.AuthenticationError: Missing Anthropic API Key - A call is being made to anthropic but no key is set either in the environment variables or via params. Please set `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` in your environment vars", "module": "litellm.exceptions", "status_code": 401}}
{"case": "key None, ANTHROPIC_API_KEY", "env": {"ANTHROPIC_API_KEY": "sk-env"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-env"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "key empty, ANTHROPIC_API_KEY", "env": {"ANTHROPIC_API_KEY": "sk-env"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-env"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "key from the call wins over ANTHROPIC_API_KEY", "env": {"ANTHROPIC_API_KEY": "sk-env"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-param"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "key None, ANTHROPIC_AUTH_TOKEN", "env": {"ANTHROPIC_AUTH_TOKEN": "tok-env"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "authorization": "Bearer tok-env", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "key None, ANTHROPIC_API_KEY and ANTHROPIC_AUTH_TOKEN", "env": {"ANTHROPIC_API_KEY": "sk-env", "ANTHROPIC_AUTH_TOKEN": "tok-env"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-env"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "key from the call and ANTHROPIC_AUTH_TOKEN", "env": {"ANTHROPIC_AUTH_TOKEN": "tok-env"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-param"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "key None, OPENAI_API_KEY only", "env": {"OPENAI_API_KEY": "sk-openai"}, "requests": [], "result": {"error": "AuthenticationError", "message": "litellm.AuthenticationError: Missing Anthropic API Key - A call is being made to anthropic but no key is set either in the environment variables or via params. Please set `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` in your environment vars", "module": "litellm.exceptions", "status_code": 401}}
{"case": "OAuth token as key", "requests": [{"headers": {"accept": "*/*", "host": "raw.githubusercontent.com"}, "method": "GET", "path_bytes": "/BerriAI/litellm/main/litellm/anthropic_beta_headers_config.json", "url": "https://raw.githubusercontent.com/BerriAI/litellm/main/litellm/anthropic_beta_headers_config.json"}, {"headers": {"accept": "application/json", "anthropic-beta": "oauth-2025-04-20", "anthropic-dangerous-direct-browser-access": "true", "anthropic-version": "2023-06-01", "authorization": "Bearer sk-ant-oat01-abc", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "OAuth token as key, second call", "requests": [{"headers": {"accept": "application/json", "anthropic-beta": "oauth-2025-04-20", "anthropic-dangerous-direct-browser-access": "true", "anthropic-version": "2023-06-01", "authorization": "Bearer sk-ant-oat01-abc", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "ANTHROPIC_API_BASE", "env": {"ANTHROPIC_API_BASE": "https://proxy.example/anthropic"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "proxy.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/anthropic/v1/messages", "url": "https://proxy.example/anthropic/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "ANTHROPIC_API_BASE with trailing slash", "env": {"ANTHROPIC_API_BASE": "https://proxy.example/anthropic/"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "proxy.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/anthropic//v1/messages", "url": "https://proxy.example/anthropic//v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "ANTHROPIC_API_BASE ending in /v1", "env": {"ANTHROPIC_API_BASE": "https://proxy.example/v1"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "proxy.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/v1/messages", "url": "https://proxy.example/v1/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "ANTHROPIC_API_BASE ending in /v1/messages", "env": {"ANTHROPIC_API_BASE": "https://proxy.example/v1/messages"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "proxy.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://proxy.example/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "ANTHROPIC_API_BASE with a query", "env": {"ANTHROPIC_API_BASE": "https://proxy.example/a?tenant=x"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "proxy.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/a?tenant=x/v1/messages", "url": "https://proxy.example/a?tenant=x/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "ANTHROPIC_BASE_URL", "env": {"ANTHROPIC_BASE_URL": "http://localhost:4000"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "localhost:4000", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "http://localhost:4000/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "ANTHROPIC_API_BASE wins over ANTHROPIC_BASE_URL", "env": {"ANTHROPIC_API_BASE": "https://first.example", "ANTHROPIC_BASE_URL": "https://second.example"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "first.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://first.example/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "empty ANTHROPIC_API_BASE falls to ANTHROPIC_BASE_URL", "env": {"ANTHROPIC_API_BASE": "", "ANTHROPIC_BASE_URL": "https://second.example"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "second.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://second.example/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX=true", "env": {"ANTHROPIC_BASE_URL": "https://proxy.example/custom/path", "LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX": "true"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "proxy.example", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/custom/path", "url": "https://proxy.example/custom/path"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "OPENAI_BASE_URL is not read", "env": {"OPENAI_BASE_URL": "https://openai.example/v1"}, "requests": [{"headers": {"accept": "application/json", "anthropic-version": "2023-06-01", "content-length": "130", "content-type": "application/json", "host": "api.anthropic.com", "x-api-key": "sk-ant-test"}, "method": "POST", "path_bytes": "/v1/messages", "url": "https://api.anthropic.com/v1/messages"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
"###;

#[test]
fn p02_anthropic_auth_base() {
    let mut p = Probe::new();
    p.reply(reply(&anthropic_answer(), 200, &[]));
    let c = |key: Option<&str>| completion(M).prompt("p").key(key).max(1);
    let t = Some("sk-ant-test");
    p.show("key from the call", &c(t), &[]);
    p.body = false;
    p.show("key None, nothing in env", &c(None), &[]);
    p.show("key empty, nothing in env", &c(Some("")), &[]);
    p.show(
        "key None, ANTHROPIC_API_KEY",
        &c(None),
        &[("ANTHROPIC_API_KEY", "sk-env")],
    );
    p.show(
        "key empty, ANTHROPIC_API_KEY",
        &c(Some("")),
        &[("ANTHROPIC_API_KEY", "sk-env")],
    );
    p.show(
        "key from the call wins over ANTHROPIC_API_KEY",
        &c(Some("sk-param")),
        &[("ANTHROPIC_API_KEY", "sk-env")],
    );
    p.show(
        "key None, ANTHROPIC_AUTH_TOKEN",
        &c(None),
        &[("ANTHROPIC_AUTH_TOKEN", "tok-env")],
    );
    p.show(
        "key None, ANTHROPIC_API_KEY and ANTHROPIC_AUTH_TOKEN",
        &c(None),
        &[
            ("ANTHROPIC_API_KEY", "sk-env"),
            ("ANTHROPIC_AUTH_TOKEN", "tok-env"),
        ],
    );
    p.show(
        "key from the call and ANTHROPIC_AUTH_TOKEN",
        &c(Some("sk-param")),
        &[("ANTHROPIC_AUTH_TOKEN", "tok-env")],
    );
    p.show(
        "key None, OPENAI_API_KEY only",
        &c(None),
        &[("OPENAI_API_KEY", "sk-openai")],
    );
    p.show("OAuth token as key", &c(Some("sk-ant-oat01-abc")), &[]);
    p.show(
        "OAuth token as key, second call",
        &c(Some("sk-ant-oat01-abc")),
        &[],
    );
    p.show(
        "ANTHROPIC_API_BASE",
        &c(t),
        &[("ANTHROPIC_API_BASE", "https://proxy.example/anthropic")],
    );
    p.show(
        "ANTHROPIC_API_BASE with trailing slash",
        &c(t),
        &[("ANTHROPIC_API_BASE", "https://proxy.example/anthropic/")],
    );
    p.show(
        "ANTHROPIC_API_BASE ending in /v1",
        &c(t),
        &[("ANTHROPIC_API_BASE", "https://proxy.example/v1")],
    );
    p.show(
        "ANTHROPIC_API_BASE ending in /v1/messages",
        &c(t),
        &[("ANTHROPIC_API_BASE", "https://proxy.example/v1/messages")],
    );
    p.show(
        "ANTHROPIC_API_BASE with a query",
        &c(t),
        &[("ANTHROPIC_API_BASE", "https://proxy.example/a?tenant=x")],
    );
    p.show(
        "ANTHROPIC_BASE_URL",
        &c(t),
        &[("ANTHROPIC_BASE_URL", "http://localhost:4000")],
    );
    p.show(
        "ANTHROPIC_API_BASE wins over ANTHROPIC_BASE_URL",
        &c(t),
        &[
            ("ANTHROPIC_API_BASE", "https://first.example"),
            ("ANTHROPIC_BASE_URL", "https://second.example"),
        ],
    );
    p.show(
        "empty ANTHROPIC_API_BASE falls to ANTHROPIC_BASE_URL",
        &c(t),
        &[
            ("ANTHROPIC_API_BASE", ""),
            ("ANTHROPIC_BASE_URL", "https://second.example"),
        ],
    );
    p.show(
        "LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX=true",
        &c(t),
        &[
            ("ANTHROPIC_BASE_URL", "https://proxy.example/custom/path"),
            ("LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX", "true"),
        ],
    );
    p.show(
        "OPENAI_BASE_URL is not read",
        &c(t),
        &[("OPENAI_BASE_URL", "https://openai.example/v1")],
    );
    compare("p02_anthropic_auth_base", RECORDED_P02, &p.lines);
}

/// The `case()` of p03 and p04.
fn anthropic_case(
    p: &mut Probe,
    name: &str,
    raw: Option<Reply>,
    changes: &[(&str, Option<Value>)],
) {
    let r = raw.unwrap_or_else(|| reply(&changed(&anthropic_answer(), changes), 200, &[]));
    p.reply(r);
    p.show(name, &completion(M).prompt("p"), &[]);
}

const RECORDED_P03: &str = r###"{"case": "text", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "the model name comes from the answer", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-served-by-proxy", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "no model in the answer", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'model'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "two text blocks", "requests": 1, "result": {"choices": 1, "content": "<GROUPED_COMPONENTS>\n{}\n</GROUPED_COMPONENTS>", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "non-ascii text", "requests": 1, "result": {"choices": 1, "content": "Tiếng Việt 日本 😀\n", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "empty text", "requests": 1, "result": {"choices": 1, "content": null, "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "no content blocks", "requests": 1, "result": {"choices": 1, "content": null, "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "content null", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'NoneType' object is not iterable", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "no content key", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'content'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "thinking then text", "requests": 1, "result": {"choices": 1, "content": "answer", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "thinking only, cut at max_tokens", "requests": 1, "result": {"choices": 1, "content": null, "finish_reason": "length", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "a tool_use block (no tools were sent)", "requests": 1, "result": {"choices": 1, "content": null, "finish_reason": "tool_calls", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'end_turn'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'max_tokens'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "length", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'stop_sequence'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'tool_use'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "tool_calls", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'pause_turn'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'refusal'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "content_filter", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'model_context_window_exceeded'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason 'something_new'", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stop_reason None", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "no stop_reason key", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'stop_reason'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
"###;

#[test]
fn p03_anthropic_response() {
    let mut p = Probe::new();
    p.requests = false;
    let c = |v: Value| vec![("content", Some(v))];
    anthropic_case(&mut p, "text", None, &[]);
    anthropic_case(
        &mut p,
        "the model name comes from the answer",
        None,
        &[("model", Some(json!("claude-served-by-proxy")))],
    );
    anthropic_case(&mut p, "no model in the answer", None, &[("model", None)]);
    anthropic_case(
        &mut p,
        "two text blocks",
        None,
        &c(
            json!([{"type": "text", "text": "<GROUPED_COMPONENTS>\n"}, {"type": "text", "text": "{}\n</GROUPED_COMPONENTS>"}]),
        ),
    );
    anthropic_case(
        &mut p,
        "non-ascii text",
        None,
        &c(
            json!([{"type": "text", "text": "Ti\u{1ebf}ng Vi\u{1ec7}t \u{65e5}\u{672c} \u{1F600}\n"}]),
        ),
    );
    anthropic_case(
        &mut p,
        "empty text",
        None,
        &c(json!([{"type": "text", "text": ""}])),
    );
    anthropic_case(&mut p, "no content blocks", None, &c(json!([])));
    anthropic_case(&mut p, "content null", None, &c(Value::Null));
    anthropic_case(&mut p, "no content key", None, &[("content", None)]);
    anthropic_case(
        &mut p,
        "thinking then text",
        None,
        &c(
            json!([{"type": "thinking", "thinking": "let me think", "signature": "sig"}, {"type": "text", "text": "answer"}]),
        ),
    );
    anthropic_case(
        &mut p,
        "thinking only, cut at max_tokens",
        None,
        &[
            (
                "content",
                Some(json!([{"type": "thinking", "thinking": "let me", "signature": "sig"}])),
            ),
            ("stop_reason", Some(json!("max_tokens"))),
        ],
    );
    anthropic_case(
        &mut p,
        "a tool_use block (no tools were sent)",
        None,
        &[
            (
                "content",
                Some(json!([{"type": "tool_use", "id": "tu_1", "name": "f", "input": {"a": 1}}])),
            ),
            ("stop_reason", Some(json!("tool_use"))),
        ],
    );
    for sr in [
        "end_turn",
        "max_tokens",
        "stop_sequence",
        "tool_use",
        "pause_turn",
        "refusal",
        "model_context_window_exceeded",
        "something_new",
    ] {
        anthropic_case(
            &mut p,
            &format!("stop_reason '{sr}'"),
            None,
            &[("stop_reason", Some(json!(sr)))],
        );
    }
    anthropic_case(
        &mut p,
        "stop_reason None",
        None,
        &[("stop_reason", Some(Value::Null))],
    );
    anthropic_case(&mut p, "no stop_reason key", None, &[("stop_reason", None)]);
    compare("p03_anthropic_response", RECORDED_P03, &p.lines);
}

const RECORDED_P04: &str = r###"{"case": "usage with cache read and write", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 5000, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 8100, "total_tokens": 8120}}, "usage_full": {"cache_creation_input_tokens": 3000, "cache_read_input_tokens": 5000, "completion_tokens": 20, "completion_tokens_details": {"accepted_prediction_tokens": null, "audio_tokens": null, "image_tokens": null, "reasoning_tokens": 0, "rejected_prediction_tokens": null, "text_tokens": 20, "video_tokens": null}, "inference_geo": null, "iterations": null, "prompt_tokens": 8100, "prompt_tokens_details": {"audio_tokens": null, "cache_creation_tokens": 3000, "cache_write_tokens": 3000, "cached_tokens": 5000, "image_tokens": null, "text_tokens": 100, "video_tokens": null}, "service_tier": null, "speed": null, "total_tokens": 8120}}}
{"case": "usage with cache_creation detail and server tool use", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 400, "total_tokens": 420}}}}
{"case": "usage empty", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 0, "prompt_tokens": 0, "total_tokens": 0}}}}
{"case": "no usage key", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'usage'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "usage null", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'NoneType' object has no attribute 'get'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "usage with float and string numbers", "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "claude-sonnet-4-20250514", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 0, "prompt_tokens": 11, "total_tokens": 11}}}}
{"case": "an error object with status 200", "requests": 1, "result": {"error": "InternalServerError", "message": "litellm.InternalServerError: AnthropicError - {'type': 'overloaded_error', 'message': 'Overloaded'}", "module": "litellm.exceptions", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "body is not JSON", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: AnthropicException - Unable to get json response - Expecting value: line 1 column 1 (char 0), Original Response: <html>gateway</html>", "module": "litellm.exceptions", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "body is a JSON list", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: list indices must be integers or slices, not str", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "empty body", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: AnthropicException - Unable to get json response - Expecting value: line 1 column 1 (char 0), Original Response: ", "module": "litellm.exceptions", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "an OpenAI-shaped body from a proxy", "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'content'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
"###;

#[test]
fn p04_anthropic_usage_bad_bodies() {
    let mut p = Probe::new();
    p.requests = false;
    let u = |v: Value| vec![("usage", Some(v))];
    anthropic_case(
        &mut p,
        "usage with cache read and write",
        None,
        &u(
            json!({"input_tokens": 100, "output_tokens": 20, "cache_creation_input_tokens": 3000, "cache_read_input_tokens": 5000}),
        ),
    );
    anthropic_case(
        &mut p,
        "usage with cache_creation detail and server tool use",
        None,
        &u(
            json!({"input_tokens": 100, "output_tokens": 20, "cache_creation_input_tokens": 300, "cache_read_input_tokens": 0,
            "cache_creation": {"ephemeral_5m_input_tokens": 300, "ephemeral_1h_input_tokens": 0}, "service_tier": "standard"}),
        ),
    );
    anthropic_case(&mut p, "usage empty", None, &u(json!({})));
    anthropic_case(&mut p, "no usage key", None, &[("usage", None)]);
    anthropic_case(&mut p, "usage null", None, &u(Value::Null));
    anthropic_case(
        &mut p,
        "usage with float and string numbers",
        None,
        &u(json!({"input_tokens": 11.0, "output_tokens": "2"})),
    );
    anthropic_case(
        &mut p,
        "an error object with status 200",
        Some(reply(
            &json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
            200,
            &[],
        )),
        &[],
    );
    anthropic_case(
        &mut p,
        "body is not JSON",
        Some(reply_bytes(
            b"<html>gateway</html>",
            200,
            &[("content-type", "text/html")],
        )),
        &[],
    );
    anthropic_case(
        &mut p,
        "body is a JSON list",
        Some(reply(&json!([]), 200, &[])),
        &[],
    );
    anthropic_case(&mut p, "empty body", Some(reply_bytes(b"", 200, &[])), &[]);
    anthropic_case(
        &mut p,
        "an OpenAI-shaped body from a proxy",
        Some(reply(
            &json!({"id": "x", "object": "chat.completion", "model": "m", "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}),
            200,
            &[],
        )),
        &[],
    );
    compare("p04_anthropic_usage_bad_bodies", RECORDED_P04, &p.lines);
}

const RECORDED_P05: &str = r###"{"case": "400 invalid_request_error", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"message\": \"max_tokens: 32768 > 8192, which is the maximum allowed number of output tokens for claude-3-5-haiku-20241022\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 prompt is too long", "requests": 1, "result": {"bases": ["BadRequestError", "BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "ContextWindowExceededError", "llm_provider": "anthropic", "message": "litellm.ContextWindowExceededError: litellm.BadRequestError: AnthropicError - {\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"message\": \"prompt is too long: 250000 tokens > 200000 maximum\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 credit balance", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"message\": \"Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "401 authentication_error", "requests": 1, "result": {"bases": ["AuthenticationError", "APIStatusError", "APIError", "OpenAIError"], "error": "AuthenticationError", "llm_provider": "anthropic", "message": "litellm.AuthenticationError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"authentication_error\", \"message\": \"invalid x-api-key\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 401}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "403 permission_error", "requests": 1, "result": {"bases": ["PermissionDeniedError", "APIStatusError", "APIError", "OpenAIError"], "error": "PermissionDeniedError", "llm_provider": "anthropic", "message": "litellm.PermissionDeniedError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"permission_error\", \"message\": \"Your API key does not have permission to use the specified resource.\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 403}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "404 not_found_error", "requests": 1, "result": {"bases": ["NotFoundError", "APIStatusError", "APIError", "OpenAIError"], "error": "NotFoundError", "llm_provider": "anthropic", "message": "litellm.NotFoundError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"not_found_error\", \"message\": \"model: claude-nope\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 404}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "408", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "anthropic", "message": "litellm.Timeout: APITimeoutError - Request timed out. Error_str: {\"type\": \"error\", \"error\": {\"type\": \"timeout_error\", \"message\": \"Request timed out\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 408}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "409", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"conflict\", \"message\": \"conflict\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 409}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "413 request_too_large", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"request_too_large\", \"message\": \"Request exceeds the maximum allowed number of bytes.\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "422", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"message\": \"unprocessable\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 422}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "429 rate_limit_error", "requests": 1, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "OpenAIError"], "error": "RateLimitError", "llm_provider": "anthropic", "message": "litellm.RateLimitError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"rate_limit_error\", \"message\": \"This request would exceed your organization's rate limit of 30,000 input tokens per minute.\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 429}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "500 api_error", "requests": 1, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "error": "InternalServerError", "llm_provider": "anthropic", "message": "litellm.InternalServerError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"api_error\", \"message\": \"Internal server error\"}, \"request_id\": \"req_011\"}. Handle with `litellm.InternalServerError`.", "model": "claude-sonnet-4-20250514", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "502 html body", "requests": 1, "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "error": "BadGatewayError", "llm_provider": "anthropic", "message": "litellm.BadGatewayError: AnthropicException BadGatewayError - <html>Bad Gateway</html>", "model": "claude-sonnet-4-20250514", "status_code": 502}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "503", "requests": 1, "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "error": "ServiceUnavailableError", "llm_provider": "anthropic", "message": "litellm.ServiceUnavailableError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"api_error\", \"message\": \"Service unavailable\"}, \"request_id\": \"req_011\"}. Handle with `litellm.ServiceUnavailableError`.", "model": "claude-sonnet-4-20250514", "status_code": 503}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "504", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "anthropic", "message": "litellm.Timeout: AnthropicException Timeout - {\"type\": \"error\", \"error\": {\"type\": \"timeout_error\", \"message\": \"Gateway timeout\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 504}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "529 overloaded_error", "requests": 1, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "error": "InternalServerError", "llm_provider": "anthropic", "message": "litellm.InternalServerError: AnthropicError - {\"type\": \"error\", \"error\": {\"type\": \"overloaded_error\", \"message\": \"Overloaded\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "418 a status with no rule", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"teapot\", \"message\": \"no\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 418}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 empty body", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - ", "model": "claude-sonnet-4-20250514", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 non-ascii message", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "anthropic", "message": "litellm.BadRequestError: AnthropicException - {\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"message\": \"Ti\\u1ebfng Vi\\u1ec7t \\u65e5\\u672c\"}, \"request_id\": \"req_011\"}", "model": "claude-sonnet-4-20250514", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "302 redirect", "requests": 21, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "error": "InternalServerError", "llm_provider": "anthropic", "message": "litellm.InternalServerError: AnthropicException - Exceeded maximum allowed redirects.. Handle with `litellm.InternalServerError`.", "model": "claude-sonnet-4-20250514", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "cannot connect", "requests": 1, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "error": "InternalServerError", "llm_provider": "anthropic", "message": "litellm.InternalServerError: AnthropicException - [Errno 111] Connection refused. Handle with `litellm.InternalServerError`.", "model": "claude-sonnet-4-20250514", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "connect timeout", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "anthropic", "message": "litellm.Timeout: AnthropicException - litellm.Timeout: Connection timed out after 600.0 seconds.", "model": "claude-sonnet-4-20250514", "status_code": 408}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "read timeout", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "anthropic", "message": "litellm.Timeout: AnthropicException - litellm.Timeout: Connection timed out after 600.0 seconds.", "model": "claude-sonnet-4-20250514", "status_code": 408}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "server closed the connection", "requests": 1, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "error": "InternalServerError", "llm_provider": "anthropic", "message": "litellm.InternalServerError: AnthropicException - Server disconnected without sending a response.. Handle with `litellm.InternalServerError`.", "model": "claude-sonnet-4-20250514", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "TLS failure", "requests": 1, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "error": "InternalServerError", "llm_provider": "anthropic", "message": "litellm.InternalServerError: AnthropicException - [SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: unable to get local issuer certificate (_ssl.c:1000). Handle with `litellm.InternalServerError`.", "model": "claude-sonnet-4-20250514", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
"###;

fn anthropic_err(kind: &str, message: &str) -> Value {
    json!({"type": "error", "error": {"type": kind, "message": message}, "request_id": "req_011"})
}

#[test]
fn p05_anthropic_errors() {
    let mut p = Probe::new();
    let call = completion(M).prompt("p");
    let e = |p: &mut Probe,
             name: &str,
             kind: &str,
             msg: &str,
             status: u16,
             headers: &[(&str, &str)]| {
        p.error_case(
            name,
            reply(&anthropic_err(kind, msg), status, headers),
            &completion(M).prompt("p"),
        );
    };
    e(&mut p, "400 invalid_request_error", "invalid_request_error", "max_tokens: 32768 > 8192, which is the maximum allowed number of output tokens for claude-3-5-haiku-20241022", 400, &[]);
    e(
        &mut p,
        "400 prompt is too long",
        "invalid_request_error",
        "prompt is too long: 250000 tokens > 200000 maximum",
        400,
        &[],
    );
    e(&mut p, "400 credit balance", "invalid_request_error", "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.", 400, &[]);
    e(
        &mut p,
        "401 authentication_error",
        "authentication_error",
        "invalid x-api-key",
        401,
        &[],
    );
    e(
        &mut p,
        "403 permission_error",
        "permission_error",
        "Your API key does not have permission to use the specified resource.",
        403,
        &[],
    );
    e(
        &mut p,
        "404 not_found_error",
        "not_found_error",
        "model: claude-nope",
        404,
        &[],
    );
    e(
        &mut p,
        "408",
        "timeout_error",
        "Request timed out",
        408,
        &[],
    );
    e(&mut p, "409", "conflict", "conflict", 409, &[]);
    e(
        &mut p,
        "413 request_too_large",
        "request_too_large",
        "Request exceeds the maximum allowed number of bytes.",
        413,
        &[],
    );
    e(
        &mut p,
        "422",
        "invalid_request_error",
        "unprocessable",
        422,
        &[],
    );
    e(&mut p, "429 rate_limit_error", "rate_limit_error", "This request would exceed your organization's rate limit of 30,000 input tokens per minute.", 429, &[("retry-after", "12")]);
    e(
        &mut p,
        "500 api_error",
        "api_error",
        "Internal server error",
        500,
        &[],
    );
    p.error_case(
        "502 html body",
        reply_bytes(
            b"<html>Bad Gateway</html>",
            502,
            &[("content-type", "text/html")],
        ),
        &call,
    );
    e(&mut p, "503", "api_error", "Service unavailable", 503, &[]);
    e(&mut p, "504", "timeout_error", "Gateway timeout", 504, &[]);
    e(
        &mut p,
        "529 overloaded_error",
        "overloaded_error",
        "Overloaded",
        529,
        &[],
    );
    e(
        &mut p,
        "418 a status with no rule",
        "teapot",
        "no",
        418,
        &[],
    );
    p.error_case("400 empty body", reply_bytes(b"", 400, &[]), &call);
    e(
        &mut p,
        "400 non-ascii message",
        "invalid_request_error",
        "Ti\u{1ebf}ng Vi\u{1ec7}t \u{65e5}\u{672c}",
        400,
        &[],
    );
    p.redirect_case("302 redirect", &call, "ANTHROPIC_API_BASE");
    p.error_case(
        "cannot connect",
        Reply::Fail(SendError::Other("[Errno 111] Connection refused".into())),
        &call,
    );
    p.error_case(
        "connect timeout",
        Reply::Fail(SendError::Timeout("timed out".into())),
        &call,
    );
    p.error_case(
        "read timeout",
        Reply::Fail(SendError::Timeout("The read operation timed out".into())),
        &call,
    );
    p.error_case(
        "server closed the connection",
        Reply::Fail(SendError::Other(
            "Server disconnected without sending a response.".into(),
        )),
        &call,
    );
    p.error_case("TLS failure", Reply::Fail(SendError::Other("[SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: unable to get local issuer certificate (_ssl.c:1000)".into())), &call);
    compare("p05_anthropic_errors", RECORDED_P05, &p.lines);
}

// =====================================================================================================
// Bedrock

const KEYS: [(&str, &str); 2] = [
    ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
    (
        "AWS_SECRET_ACCESS_KEY",
        "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
    ),
];
/// llm_services sets both from config.aws_region when they are not in the environment
const REGION: [(&str, &str); 2] = [
    ("AWS_DEFAULT_REGION", "us-east-1"),
    ("AWS_REGION_NAME", "us-east-1"),
];

fn env_of(parts: &[&[(&'static str, &'static str)]]) -> Vec<(&'static str, &'static str)> {
    parts.iter().flat_map(|p| p.iter().copied()).collect()
}

fn converse_answer() -> Value {
    json!({"metrics": {"latencyMs": 100}, "output": {"message": {"role": "assistant", "content": [{"text": "hello"}]}},
        "stopReason": "end_turn", "usage": {"inputTokens": 11, "outputTokens": 2, "totalTokens": 13}})
}

const RECORDED_P06: &str = r###"{"case": "no system prompt", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Group these components.\"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}}", "client_headers": {"accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "user-agent": "litellm/1.100.4"}, "headers": {"accept": "*/*", "authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=76a8b57ea7546088d651e662674738855fb0c03529daabd5f0d06cfe7b3dc122", "content-length": "123", "content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-date": "20250102T030405Z"}, "method": "POST", "path_bytes": "/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse", "timeout": {"connect": 600.0, "pool": 600.0, "read": 600.0, "write": 600.0}, "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "anthropic.claude-3-5-sonnet-20241022-v2:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}, "usage_full": {"cache_creation_input_tokens": 0, "cache_read_input_tokens": 0, "completion_tokens": 2, "completion_tokens_details": {"accepted_prediction_tokens": null, "audio_tokens": null, "image_tokens": null, "reasoning_tokens": 0, "rejected_prediction_tokens": null, "text_tokens": 2, "video_tokens": null}, "prompt_tokens": 11, "prompt_tokens_details": {"audio_tokens": null, "cache_creation_tokens": 0, "cache_write_tokens": 0, "cached_tokens": 0, "image_tokens": null, "text_tokens": 11, "video_tokens": null}, "total_tokens": 13}}}
{"case": "system prompt", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Group these components.\"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}, \"system\": [{\"text\": \"You are a helpful assistant.\"}]}", "headers": {"accept": "*/*", "authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=356858209718f0c4c1132b0a51194dc4d99dfcc4e14fea9efc291f0042efb222", "content-length": "177", "content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-date": "20250102T030405Z"}, "method": "POST", "path_bytes": "/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "anthropic.claude-3-5-sonnet-20241022-v2:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "non-ascii, quotes, newlines, control chars, trailing spaces", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Ti\\u1ebfng Vi\\u1ec7t \\\"q\\\" 'a' \\\\ /\\n\\ttab \\u0001\\u007f \\u00e9 \\u65e5\\u672c \\ud83d\\ude00 </script>  \"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}, \"system\": [{\"text\": \"sys\\r\\n \"}]}", "headers": {"accept": "*/*", "authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=3d183748277889ae3497182f3f49d0155a01edf3872f77e8873bc1c566954347", "content-length": "234", "content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-date": "20250102T030405Z"}, "method": "POST", "path_bytes": "/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "anthropic.claude-3-5-sonnet-20241022-v2:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "empty prompt", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [], \"inferenceConfig\": {\"maxTokens\": 32768}}", "headers": {"accept": "*/*", "authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=8e064f1bf23927885ffca903a72ae85d65d061b9a4658e408e8cc94bd9fcc43f", "content-length": "57", "content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-date": "20250102T030405Z"}, "method": "POST", "path_bytes": "/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "anthropic.claude-3-5-sonnet-20241022-v2:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "whitespace prompt", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \" \\n\\t\"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}}", "headers": {"accept": "*/*", "authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=c200ac973eea9b3b31beab2f5bb2ce08acf019a891f3807a3501b34b73bc29f1", "content-length": "105", "content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-date": "20250102T030405Z"}, "method": "POST", "path_bytes": "/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "anthropic.claude-3-5-sonnet-20241022-v2:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "max_tokens 1", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Group these components.\"}]}], \"inferenceConfig\": {\"maxTokens\": 1}}", "headers": {"accept": "*/*", "authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=1de1496ae3debec84430b4cf5a4961e261636cc00bc9ab6ec6713fad783236e2", "content-length": "119", "content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-date": "20250102T030405Z"}, "method": "POST", "path_bytes": "/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "anthropic.claude-3-5-sonnet-20241022-v2:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
"###;

#[test]
fn p06_bedrock_converse_request() {
    let mut p = Probe::new();
    p.reply(reply(&converse_answer(), 200, &[]));
    let e = env_of(&[&KEYS, &REGION]);
    let s = "anthropic.claude-3-5-sonnet-20241022-v2:0";
    p.show("no system prompt", &bedrock(s), &e);
    p.show(
        "system prompt",
        &bedrock(s).system(Some("You are a helpful assistant.")),
        &e,
    );
    p.show("non-ascii, quotes, newlines, control chars, trailing spaces",
        &bedrock(s).prompt("Ti\u{1ebf}ng Vi\u{1ec7}t \"q\" 'a' \\ /\n\ttab \x01\x7f \u{e9} \u{65e5}\u{672c} \u{1F600} </script>  ").system(Some("sys\r\n ")), &e);
    p.show("empty prompt", &bedrock(s).prompt(""), &e);
    p.show("whitespace prompt", &bedrock(s).prompt(" \n\t"), &e);
    p.show("max_tokens 1", &bedrock(s).max(1), &e);
    compare("p06_bedrock_converse_request", RECORDED_P06, &p.lines);
}

const RECORDED_P07: &str = r###"{"case": "model id us.anthropic.claude-sonnet-4-20250514-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"client_headers": {"accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "user-agent": "litellm/1.100.4"}, "headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=b55a11d696e37e17db729cf181a5ce381d367440fa1fb8ba4a99ce61bdfc5372", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "timeout": {"connect": 600.0, "pool": 600.0, "read": 600.0, "write": 600.0}, "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-sonnet-4-20250514-v1%3A0/converse"}], "result": {"content": "hello", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0"}}
{"case": "model id eu.anthropic.claude-haiku-4-5-20251001-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=99158aed70cecae6073baa35f7495b50572fcdc815b43525260899636592fb7d", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/eu.anthropic.claude-haiku-4-5-20251001-v1%3A0/converse"}], "result": {"content": "hello", "model": "eu.anthropic.claude-haiku-4-5-20251001-v1:0"}}
{"case": "model id global.anthropic.claude-sonnet-4-5-20250929-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=40b072a1e284e0e068646cd4005f8142dad61971059677f71cb21971bd779e98", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/global.anthropic.claude-sonnet-4-5-20250929-v1%3A0/converse"}], "result": {"content": "hello", "model": "global.anthropic.claude-sonnet-4-5-20250929-v1:0"}}
{"case": "model id anthropic.claude-sonnet-4-6", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=79f94c5fff428400560d52d08da46024dc296d1d83e0edd58bc85915f1fec1d9", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-sonnet-4-6/converse"}], "result": {"content": "hello", "model": "anthropic.claude-sonnet-4-6"}}
{"case": "model id amazon.nova-pro-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=fb5e68f6ab97c553126aa7119b57ff19f245a5befa00814ef945c8d295ab74a6", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.nova-pro-v1%3A0/converse"}], "result": {"content": "hello", "model": "amazon.nova-pro-v1:0"}}
{"case": "model id us.amazon.nova-lite-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=c10f21522a5ed4956b2905ac6d50f75874233dcbca9b2dab5e89167cadd928e4", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.amazon.nova-lite-v1%3A0/converse"}], "result": {"content": "hello", "model": "us.amazon.nova-lite-v1:0"}}
{"case": "model id meta.llama3-1-70b-instruct-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=b64efbec59c246bf834fe95a42bc8a6e1ac55f75765ab486bd0ac374f4e28954", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/meta.llama3-1-70b-instruct-v1%3A0/converse"}], "result": {"content": "hello", "model": "meta.llama3-1-70b-instruct-v1:0"}}
{"case": "model id mistral.mistral-large-2407-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=01a2bc5e8a1b4f5ca5d0b71832db41270d9fd00e0b9166893704bc28b5608dfa", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/mistral.mistral-large-2407-v1%3A0/converse"}], "result": {"content": "hello", "model": "mistral.mistral-large-2407-v1:0"}}
{"case": "model id openai.gpt-oss-120b-1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=e1f99ac2b4eef78b2006d66547c065af8e64c2e82162532d41be1cf50bf125eb", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/openai.gpt-oss-120b-1%3A0/converse"}], "result": {"content": "hello", "model": "openai.gpt-oss-120b-1:0"}}
{"case": "model id us.deepseek.r1-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=dbeae30108305686c9496ea06558fbcd846bd804e1683d810082d1353a47ceb1", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.deepseek.r1-v1%3A0/converse"}], "result": {"content": "hello", "model": "us.deepseek.r1-v1:0"}}
{"case": "model id moonshotai.kimi-k2.5", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=2343811551505fd790145090ecfa7bf102da8f150746c7a45388ee5363ce6ef2", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/moonshotai.kimi-k2.5/converse"}], "result": {"content": "hello", "model": "moonshotai.kimi-k2.5"}}
{"case": "model id converse/anthropic.claude-not-in-the-map-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=26b5b5e08df04f3d7c6af46f68c48a3fe06042d6bff6d4405b39257614e8582b", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-not-in-the-map-v1%3A0/converse"}], "result": {"content": "hello", "model": "anthropic.claude-not-in-the-map-v1:0"}}
{"case": "model id converse/newvendor.model-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d143466596193ef441049b467fe500ab99a5329309d14015342229a3f74284d", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/newvendor.model-v1%3A0/converse"}], "result": {"content": "hello", "model": "newvendor.model-v1:0"}}
{"case": "model id us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-west-2/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=9414704ab70088141f4821a3623e7800c7e93360b5eea4fb81e368850285d654", "host": "bedrock-runtime.us-west-2.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-west-2.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello", "model": "us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0"}}
{"case": "model id eu-central-1/qwen.qwen3-coder-next", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/eu-central-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=e0e1569f42fb67349aa1294792b1a094331bc7654a3432003ef7eb5472722af9", "host": "bedrock-runtime.eu-central-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.eu-central-1.amazonaws.com/model/qwen.qwen3-coder-next/converse"}], "result": {"content": "hello", "model": "eu-central-1/qwen.qwen3-coder-next"}}
{"case": "model id arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=605f46f1cb4ae8d2a6dc57aa6d224659d1c028df2b841390ea65ef9bd384ad1b", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/arn%3Aaws%3Abedrock%3Aus-east-1%3A123456789012%3Aapplication-inference-profile%2Fabc123/converse"}], "result": {"content": "hello", "model": "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123"}}
{"case": "model id arn:aws:bedrock:eu-west-3:123456789012:inference-profile/eu.anthropic.claude-sonnet-4-20250514-v1:0", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/eu-west-3/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=61cce699cc6132c5a46629114cefef2b3af85151098a3989cf66935a5d581bfa", "host": "bedrock-runtime.eu-west-3.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.eu-west-3.amazonaws.com/model/arn%3Aaws%3Abedrock%3Aeu-west-3%3A123456789012%3Ainference-profile%2Feu.anthropic.claude-sonnet-4-20250514-v1%3A0/converse"}], "result": {"content": "hello", "model": "arn:aws:bedrock:eu-west-3:123456789012:inference-profile/eu.anthropic.claude-sonnet-4-20250514-v1:0"}}
{"case": "model id anthropic.claude-3-5-sonnet-20241022-v2:0:200k", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=494786b36a85bb4f01052533b861ff025026218cc27589287b46f37c4776ae9f", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0%3A200k/converse"}], "result": {"content": "hello", "model": "anthropic.claude-3-5-sonnet-20241022-v2:0:200k"}}
{"case": "model id us.anthropic.claude-opus-4-6-v1[1m]", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=e27cec28133dbb11a636d046db53d6fddcbdcca89f36c9c8759793755b8a7269", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-opus-4-6-v1%5B1m%5D/converse"}], "result": {"content": "hello", "model": "us.anthropic.claude-opus-4-6-v1[1m]"}}
"###;

#[test]
fn p07_bedrock_model_ids() {
    let mut p = Probe::new();
    p.reply(reply(&converse_answer(), 200, &[]));
    let e = env_of(&[&KEYS, &REGION]);
    p.body = false;
    p.headers = Some(vec!["authorization", "host"]);
    p.result = Some(vec!["model", "content"]);
    for mid in ["us.anthropic.claude-sonnet-4-20250514-v1:0",
        "eu.anthropic.claude-haiku-4-5-20251001-v1:0",
        "global.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "anthropic.claude-sonnet-4-6",
        "amazon.nova-pro-v1:0",
        "us.amazon.nova-lite-v1:0",
        "meta.llama3-1-70b-instruct-v1:0",
        "mistral.mistral-large-2407-v1:0",
        "openai.gpt-oss-120b-1:0",
        "us.deepseek.r1-v1:0",
        "moonshotai.kimi-k2.5",
        "converse/anthropic.claude-not-in-the-map-v1:0",
        "converse/newvendor.model-v1:0",
        "us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0",
        "eu-central-1/qwen.qwen3-coder-next",
        "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123",
        "arn:aws:bedrock:eu-west-3:123456789012:inference-profile/eu.anthropic.claude-sonnet-4-20250514-v1:0",
        "anthropic.claude-3-5-sonnet-20241022-v2:0:200k",
        "us.anthropic.claude-opus-4-6-v1[1m]"] {
        p.show(&format!("model id {mid}"), &bedrock(mid).prompt("p").max(1), &e);
    }
    compare("p07_bedrock_model_ids", RECORDED_P07, &p.lines);
}

const RECORDED_P08: &str = r###"{"case": "keys and both region names, as CodeWiki sets them", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"client_headers": {"accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "user-agent": "litellm/1.100.4"}, "headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=a9c476a4b95591c3f00790b58a41caaf8ea6e3a6b72dd12043b1e7c3fa075f1d", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "timeout": {"connect": 600.0, "pool": 600.0, "read": 600.0, "write": 600.0}, "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "no region anywhere", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-west-2/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=9414704ab70088141f4821a3623e7800c7e93360b5eea4fb81e368850285d654", "host": "bedrock-runtime.us-west-2.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-west-2.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_REGION only", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_REGION": "eu-west-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/eu-west-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=05aacdc6eec4a95b6116b5f63b01e4d72c00eb582de3b95b5ac64dda7db0a103", "host": "bedrock-runtime.eu-west-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.eu-west-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_DEFAULT_REGION only", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "ap-south-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/ap-south-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=ca4f326871241bf954de0f77766a5535250803aca7a23b267432e83a50b9d04d", "host": "bedrock-runtime.ap-south-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.ap-south-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_REGION_NAME wins over AWS_REGION and AWS_DEFAULT_REGION", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "ap-south-1", "AWS_REGION": "eu-west-1", "AWS_REGION_NAME": "us-west-2", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-west-2/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=9414704ab70088141f4821a3623e7800c7e93360b5eea4fb81e368850285d654", "host": "bedrock-runtime.us-west-2.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-west-2.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_REGION wins over AWS_DEFAULT_REGION", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "ap-south-1", "AWS_REGION": "eu-west-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/eu-west-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=05aacdc6eec4a95b6116b5f63b01e4d72c00eb582de3b95b5ac64dda7db0a103", "host": "bedrock-runtime.eu-west-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.eu-west-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "a region that is not a region name", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1.evil.example/x#", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [], "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: Invalid AWS region format: 'us-east-1.evil.example/x#'. Region names must contain only lowercase letters, digits, and hyphens.", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "GovCloud region", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-gov-west-1", "AWS_REGION_NAME": "us-gov-west-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-gov-west-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=2751cd12f1e324d5b93960abbdb8d5f2cb6b9a59751e74954d4a4d35ed30c480", "host": "bedrock-runtime.us-gov-west-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-gov-west-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "China region", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "cn-north-1", "AWS_REGION_NAME": "cn-north-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/cn-north-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=9d0b76267b999a0c89b982fea88377a2cc5ea9e55b3846bc2ca7dbc2a0dcf9b5", "host": "bedrock-runtime.cn-north-1.amazonaws.com.cn"}, "method": "POST", "url": "https://bedrock-runtime.cn-north-1.amazonaws.com.cn/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_BEDROCK_RUNTIME_ENDPOINT", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_BEDROCK_RUNTIME_ENDPOINT": "https://vpce-1.example.com", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=642cb1083d3fa2a26183e7571399639162a0f28168b58fb29edf396f2ea8608c", "host": "vpce-1.example.com"}, "method": "POST", "url": "https://vpce-1.example.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_BEDROCK_RUNTIME_ENDPOINT with a path and a trailing slash", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_BEDROCK_RUNTIME_ENDPOINT": "http://localhost:4566/bedrock/", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=b2e85459db46759a7ba1e3f38beb19bdefe2e6e62da2bd210ec3fdf3a3cc44aa", "host": "localhost:4566"}, "method": "POST", "url": "http://localhost:4566/bedrock//model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "session token", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", "AWS_SESSION_TOKEN": "FwoGZXIvYXdzEXAMPLETOKEN=="}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, Signature=0fd03f20fe134bf26204e4b4300cf1d05adc249722ac2fe44b372231d21ee7df", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-security-token": "FwoGZXIvYXdzEXAMPLETOKEN=="}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_BEARER_TOKEN_BEDROCK with keys", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_BEARER_TOKEN_BEDROCK": "bedrock-api-key-abc", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "Bearer bedrock-api-key-abc", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_BEARER_TOKEN_BEDROCK alone", "env": {"AWS_BEARER_TOKEN_BEDROCK": "bedrock-api-key-abc", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1"}, "requests": [], "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'NoneType' object has no attribute 'access_key'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "no credentials anywhere", "env": {"AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1"}, "requests": [], "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'NoneType' object has no attribute 'access_key'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "access key id without the secret", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1"}, "requests": [], "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: Partial credentials found in env, missing: AWS_SECRET_ACCESS_KEY", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "ANTHROPIC_API_KEY and OPENAI_API_KEY are not used", "env": {"ANTHROPIC_API_KEY": "sk-a", "AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", "OPENAI_API_KEY": "sk-o"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=a9c476a4b95591c3f00790b58a41caaf8ea6e3a6b72dd12043b1e7c3fa075f1d", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "~/.aws/credentials [default]", "env": {"AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDDEFAULTFILE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=0022218a622601837a1dfc0a89117fe75805d2beeb2033018dcd770932b18c79", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "~/.aws/credentials [default], region from ~/.aws/config", "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDDEFAULTFILE/20250102/eu-central-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=f731cc9f05c58f247c1aaceb2b8cb2b103ef8f2209e75875ed1a0f3ad33656eb", "host": "bedrock-runtime.eu-central-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.eu-central-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "env keys win over the file", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=a9c476a4b95591c3f00790b58a41caaf8ea6e3a6b72dd12043b1e7c3fa075f1d", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_PROFILE=work", "env": {"AWS_DEFAULT_REGION": "us-east-1", "AWS_PROFILE": "work", "AWS_REGION_NAME": "us-east-1"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDWORKFILE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, Signature=ff0bcfe55aa9f3f63b96c228a451ebe3ed70cbab54b14bf1ddc26e5a6a3ccaf6", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-security-token": "worktoken"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_PROFILE=work, region from its profile", "env": {"AWS_PROFILE": "work"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDWORKFILE/20250102/ap-northeast-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, Signature=f049226f06992f354f19e5dcab80690241fb5775d799c1e11de9773e1ac1751a", "host": "bedrock-runtime.ap-northeast-1.amazonaws.com", "x-amz-security-token": "worktoken"}, "method": "POST", "url": "https://bedrock-runtime.ap-northeast-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_PROFILE_NAME=work (litellm's own name)", "env": {"AWS_DEFAULT_REGION": "us-east-1", "AWS_PROFILE_NAME": "work", "AWS_REGION_NAME": "us-east-1"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDWORKFILE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, Signature=ff0bcfe55aa9f3f63b96c228a451ebe3ed70cbab54b14bf1ddc26e5a6a3ccaf6", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-security-token": "worktoken"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "env keys and AWS_PROFILE=work", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_PROFILE": "work", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=a9c476a4b95591c3f00790b58a41caaf8ea6e3a6b72dd12043b1e7c3fa075f1d", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "env keys and AWS_PROFILE_NAME=work", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_PROFILE_NAME": "work", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDWORKFILE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, Signature=ff0bcfe55aa9f3f63b96c228a451ebe3ed70cbab54b14bf1ddc26e5a6a3ccaf6", "host": "bedrock-runtime.us-east-1.amazonaws.com", "x-amz-security-token": "worktoken"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
{"case": "AWS_PROFILE names no profile", "env": {"AWS_DEFAULT_REGION": "us-east-1", "AWS_PROFILE": "nope", "AWS_REGION_NAME": "us-east-1"}, "requests": [], "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: The config profile (nope) could not be found", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "AWS_SHARED_CREDENTIALS_FILE", "env": {"AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SHARED_CREDENTIALS_FILE": "other-credentials"}, "requests": [{"headers": {"authorization": "AWS4-HMAC-SHA256 Credential=AKIDOTHERFILE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=d4712484c627b21a1b8188dd0fa76a58f2080d5cf9adfa8e24e66ff9086f3bf6", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"}], "result": {"content": "hello"}}
"###;

#[test]
fn p08_bedrock_region_auth() {
    let mut p = Probe::new();
    // the probe runs in its HOME: a relative AWS_SHARED_CREDENTIALS_FILE is found there
    let _cwd = codewiki::py::env::isolate();
    codewiki::py::env::chdir(p.home.path()).expect("chdir");
    p.reply(reply(&converse_answer(), 200, &[]));
    p.body = false;
    p.headers = Some(vec!["authorization", "host", "x-amz-security-token"]);
    p.result = Some(vec!["content"]);
    let c = || {
        bedrock("anthropic.claude-3-5-sonnet-20241022-v2:0")
            .prompt("p")
            .max(1)
    };
    let kr = env_of(&[&KEYS, &REGION]);
    p.show(
        "keys and both region names, as CodeWiki sets them",
        &c(),
        &kr,
    );
    p.show("no region anywhere", &c(), &KEYS);
    p.show(
        "AWS_REGION only",
        &c(),
        &env_of(&[&KEYS, &[("AWS_REGION", "eu-west-1")]]),
    );
    p.show(
        "AWS_DEFAULT_REGION only",
        &c(),
        &env_of(&[&KEYS, &[("AWS_DEFAULT_REGION", "ap-south-1")]]),
    );
    p.show(
        "AWS_REGION_NAME wins over AWS_REGION and AWS_DEFAULT_REGION",
        &c(),
        &env_of(&[
            &KEYS,
            &[
                ("AWS_REGION_NAME", "us-west-2"),
                ("AWS_REGION", "eu-west-1"),
                ("AWS_DEFAULT_REGION", "ap-south-1"),
            ],
        ]),
    );
    p.show(
        "AWS_REGION wins over AWS_DEFAULT_REGION",
        &c(),
        &env_of(&[
            &KEYS,
            &[
                ("AWS_REGION", "eu-west-1"),
                ("AWS_DEFAULT_REGION", "ap-south-1"),
            ],
        ]),
    );
    p.show(
        "a region that is not a region name",
        &c(),
        &env_of(&[
            &KEYS,
            &[
                ("AWS_REGION_NAME", "us-east-1.evil.example/x#"),
                ("AWS_DEFAULT_REGION", "us-east-1"),
            ],
        ]),
    );
    p.show(
        "GovCloud region",
        &c(),
        &env_of(&[
            &KEYS,
            &[
                ("AWS_REGION_NAME", "us-gov-west-1"),
                ("AWS_DEFAULT_REGION", "us-gov-west-1"),
            ],
        ]),
    );
    p.show(
        "China region",
        &c(),
        &env_of(&[
            &KEYS,
            &[
                ("AWS_REGION_NAME", "cn-north-1"),
                ("AWS_DEFAULT_REGION", "cn-north-1"),
            ],
        ]),
    );
    p.show(
        "AWS_BEDROCK_RUNTIME_ENDPOINT",
        &c(),
        &env_of(&[
            &KEYS,
            &REGION,
            &[("AWS_BEDROCK_RUNTIME_ENDPOINT", "https://vpce-1.example.com")],
        ]),
    );
    p.show(
        "AWS_BEDROCK_RUNTIME_ENDPOINT with a path and a trailing slash",
        &c(),
        &env_of(&[
            &KEYS,
            &REGION,
            &[(
                "AWS_BEDROCK_RUNTIME_ENDPOINT",
                "http://localhost:4566/bedrock/",
            )],
        ]),
    );
    p.show(
        "session token",
        &c(),
        &env_of(&[
            &KEYS,
            &REGION,
            &[("AWS_SESSION_TOKEN", "FwoGZXIvYXdzEXAMPLETOKEN==")],
        ]),
    );
    p.show(
        "AWS_BEARER_TOKEN_BEDROCK with keys",
        &c(),
        &env_of(&[
            &KEYS,
            &REGION,
            &[("AWS_BEARER_TOKEN_BEDROCK", "bedrock-api-key-abc")],
        ]),
    );
    p.show(
        "AWS_BEARER_TOKEN_BEDROCK alone",
        &c(),
        &env_of(&[
            &REGION,
            &[("AWS_BEARER_TOKEN_BEDROCK", "bedrock-api-key-abc")],
        ]),
    );
    p.show("no credentials anywhere", &c(), &REGION);
    p.show(
        "access key id without the secret",
        &c(),
        &env_of(&[&REGION, &[("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")]]),
    );
    p.show(
        "ANTHROPIC_API_KEY and OPENAI_API_KEY are not used",
        &c(),
        &env_of(&[
            &KEYS,
            &REGION,
            &[("ANTHROPIC_API_KEY", "sk-a"), ("OPENAI_API_KEY", "sk-o")],
        ]),
    );

    let home = p.home.path().to_path_buf();
    std::fs::create_dir_all(home.join(".aws")).expect(".aws");
    std::fs::write(home.join(".aws/credentials"),
        "[default]\naws_access_key_id = AKIDDEFAULTFILE\naws_secret_access_key = secretdefault\n\n\
         [work]\naws_access_key_id = AKIDWORKFILE\naws_secret_access_key = secretwork\naws_session_token = worktoken\n").expect("credentials");
    std::fs::write(
        home.join(".aws/config"),
        "[default]\nregion = eu-central-1\n\n[profile work]\nregion = ap-northeast-1\n",
    )
    .expect("config");
    std::fs::write(
        home.join("other-credentials"),
        "[default]\naws_access_key_id = AKIDOTHERFILE\naws_secret_access_key = secretother\n",
    )
    .expect("other");
    p.show("~/.aws/credentials [default]", &c(), &REGION);
    p.show(
        "~/.aws/credentials [default], region from ~/.aws/config",
        &c(),
        &[],
    );
    p.show("env keys win over the file", &c(), &kr);
    p.show(
        "AWS_PROFILE=work",
        &c(),
        &env_of(&[&REGION, &[("AWS_PROFILE", "work")]]),
    );
    p.show(
        "AWS_PROFILE=work, region from its profile",
        &c(),
        &[("AWS_PROFILE", "work")],
    );
    p.show(
        "AWS_PROFILE_NAME=work (litellm's own name)",
        &c(),
        &env_of(&[&REGION, &[("AWS_PROFILE_NAME", "work")]]),
    );
    p.show(
        "env keys and AWS_PROFILE=work",
        &c(),
        &env_of(&[&KEYS, &REGION, &[("AWS_PROFILE", "work")]]),
    );
    p.show(
        "env keys and AWS_PROFILE_NAME=work",
        &c(),
        &env_of(&[&KEYS, &REGION, &[("AWS_PROFILE_NAME", "work")]]),
    );
    p.show(
        "AWS_PROFILE names no profile",
        &c(),
        &env_of(&[&REGION, &[("AWS_PROFILE", "nope")]]),
    );
    p.show(
        "AWS_SHARED_CREDENTIALS_FILE",
        &c(),
        &env_of(&[
            &REGION,
            &[("AWS_SHARED_CREDENTIALS_FILE", "other-credentials")],
        ]),
    );
    compare("p08_bedrock_region_auth", RECORDED_P08, &p.lines);
}

const RECORDED_P09: &str = r###"{"case": "text", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}, "usage_full": {"cache_creation_input_tokens": 0, "cache_read_input_tokens": 0, "completion_tokens": 2, "completion_tokens_details": {"accepted_prediction_tokens": null, "audio_tokens": null, "image_tokens": null, "reasoning_tokens": 0, "rejected_prediction_tokens": null, "text_tokens": 2, "video_tokens": null}, "prompt_tokens": 11, "prompt_tokens_details": {"audio_tokens": null, "cache_creation_tokens": 0, "cache_write_tokens": 0, "cached_tokens": 0, "image_tokens": null, "text_tokens": 11, "video_tokens": null}, "total_tokens": 13}}}
{"case": "two text blocks", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "<GROUPED_COMPONENTS>\n{}\n</GROUPED_COMPONENTS>", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "non-ascii text", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "Tiếng Việt 日本 😀\n", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "empty text", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "no content blocks", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "reasoning then text", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "answer", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "reasoning only, cut at max_tokens", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "", "finish_reason": "length", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "a toolUse block (no tools were sent)", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "", "finish_reason": "tool_calls", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'end_turn'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'max_tokens'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "length", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'stop_sequence'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'tool_use'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "tool_calls", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'guardrail_intervened'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "content_filter", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'content_filtered'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "content_filter", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'model_context_window_exceeded'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'malformed_model_output'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "stopReason 'something_new'", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "no stopReason key", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'stopReason'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "usage with cache read and write", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"choices": 1, "content": "hello", "finish_reason": "stop", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "type": "ModelResponse", "usage": {"prompt_tokens_details.cached_tokens": 5000, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 8100, "total_tokens": 8120}}, "usage_full": {"cache_creation_input_tokens": 3000, "cache_read_input_tokens": 5000, "completion_tokens": 20, "completion_tokens_details": {"accepted_prediction_tokens": null, "audio_tokens": null, "image_tokens": null, "reasoning_tokens": 0, "rejected_prediction_tokens": null, "text_tokens": 20, "video_tokens": null}, "prompt_tokens": 8100, "prompt_tokens_details": {"audio_tokens": null, "cache_creation_tokens": 3000, "cache_write_tokens": 3000, "cached_tokens": 5000, "image_tokens": null, "text_tokens": 100, "video_tokens": null}, "total_tokens": 8120}}}
{"case": "usage without totalTokens", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'totalTokens'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "usage empty", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'inputTokens'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "no usage key", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'usage'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "no output key", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'output'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "output without message", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'message'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "an error message with status 200", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "APIConnectionError", "message": "litellm.APIConnectionError: 'output'", "module": "litellm.exceptions", "python_traceback_follows": true, "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "body is not JSON", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "BadRequestError", "message": "litellm.BadRequestError: BedrockException - Error converting to valid response block=Expecting value: line 1 column 1 (char 0). File an issue if litellm error - https://github.com/BerriAI/litellm/issues", "module": "litellm.exceptions", "status_code": 422}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "empty body", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": 1, "result": {"error": "BadRequestError", "message": "litellm.BadRequestError: BedrockException - Error converting to valid response block=Expecting value: line 1 column 1 (char 0). File an issue if litellm error - https://github.com/BerriAI/litellm/issues", "module": "litellm.exceptions", "status_code": 422}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
"###;

/// The `case()` of p09: CONVERSE with its content and top-level keys changed, or a raw reply.
fn converse_case(
    p: &mut Probe,
    name: &str,
    raw: Option<Reply>,
    content: Option<Value>,
    changes: &[(&str, Option<Value>)],
) {
    let r = raw.unwrap_or_else(|| {
        let mut body = converse_answer();
        if let Some(c) = content {
            body["output"]["message"]["content"] = c;
        }
        reply(&changed(&body, changes), 200, &[])
    });
    p.reply(r);
    p.show(
        name,
        &bedrock("us.anthropic.claude-sonnet-4-20250514-v1:0").prompt("p"),
        &env_of(&[&KEYS, &REGION]),
    );
}

#[test]
fn p09_bedrock_converse_response() {
    let mut p = Probe::new();
    p.requests = false;
    let sr = |v: &str| vec![("stopReason", Some(json!(v)))];
    converse_case(&mut p, "text", None, None, &[]);
    converse_case(
        &mut p,
        "two text blocks",
        None,
        Some(json!([{"text": "<GROUPED_COMPONENTS>\n"}, {"text": "{}\n</GROUPED_COMPONENTS>"}])),
        &[],
    );
    converse_case(
        &mut p,
        "non-ascii text",
        None,
        Some(json!([{"text": "Ti\u{1ebf}ng Vi\u{1ec7}t \u{65e5}\u{672c} \u{1F600}\n"}])),
        &[],
    );
    converse_case(&mut p, "empty text", None, Some(json!([{"text": ""}])), &[]);
    converse_case(&mut p, "no content blocks", None, Some(json!([])), &[]);
    converse_case(
        &mut p,
        "reasoning then text",
        None,
        Some(
            json!([{"reasoningContent": {"reasoningText": {"text": "let me think", "signature": "sig"}}}, {"text": "answer"}]),
        ),
        &[],
    );
    converse_case(
        &mut p,
        "reasoning only, cut at max_tokens",
        None,
        Some(
            json!([{"reasoningContent": {"reasoningText": {"text": "let me", "signature": "sig"}}}]),
        ),
        &sr("max_tokens"),
    );
    converse_case(
        &mut p,
        "a toolUse block (no tools were sent)",
        None,
        Some(json!([{"toolUse": {"toolUseId": "tu_1", "name": "f", "input": {"a": 1}}}])),
        &sr("tool_use"),
    );
    for s in [
        "end_turn",
        "max_tokens",
        "stop_sequence",
        "tool_use",
        "guardrail_intervened",
        "content_filtered",
        "model_context_window_exceeded",
        "malformed_model_output",
        "something_new",
    ] {
        converse_case(&mut p, &format!("stopReason '{s}'"), None, None, &sr(s));
    }
    converse_case(
        &mut p,
        "no stopReason key",
        None,
        None,
        &[("stopReason", None)],
    );
    converse_case(
        &mut p,
        "usage with cache read and write",
        None,
        None,
        &[(
            "usage",
            Some(
                json!({"inputTokens": 100, "outputTokens": 20, "totalTokens": 8120, "cacheReadInputTokens": 5000, "cacheWriteInputTokens": 3000}),
            ),
        )],
    );
    converse_case(
        &mut p,
        "usage without totalTokens",
        None,
        None,
        &[(
            "usage",
            Some(json!({"inputTokens": 100, "outputTokens": 20})),
        )],
    );
    converse_case(
        &mut p,
        "usage empty",
        None,
        None,
        &[("usage", Some(json!({})))],
    );
    converse_case(&mut p, "no usage key", None, None, &[("usage", None)]);
    converse_case(&mut p, "no output key", None, None, &[("output", None)]);
    converse_case(
        &mut p,
        "output without message",
        None,
        None,
        &[("output", Some(json!({})))],
    );
    converse_case(
        &mut p,
        "an error message with status 200",
        Some(reply(
            &json!({"message": "The model returned an error."}),
            200,
            &[],
        )),
        None,
        &[],
    );
    converse_case(
        &mut p,
        "body is not JSON",
        Some(reply_bytes(
            b"<html>gateway</html>",
            200,
            &[("content-type", "text/html")],
        )),
        None,
        &[],
    );
    converse_case(
        &mut p,
        "empty body",
        Some(reply_bytes(b"", 200, &[])),
        None,
        &[],
    );
    compare("p09_bedrock_converse_response", RECORDED_P09, &p.lines);
}

const RECORDED_P10: &str = r###"{"case": "400 ValidationException", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "bedrock", "message": "litellm.BadRequestError: BedrockException - {\"message\": \"The provided model identifier is invalid.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 max tokens too high", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "bedrock", "message": "litellm.BadRequestError: BedrockException - {\"message\": \"The maximum tokens you requested exceeds the model limit of 8192. Try again with a maximum tokens value that is lower than 8192.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 input is too long", "requests": 1, "result": {"bases": ["BadRequestError", "BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "ContextWindowExceededError", "llm_provider": "bedrock", "message": "litellm.ContextWindowExceededError: litellm.BadRequestError: BedrockException: Context Window Error - {\"message\": \"Input is too long for requested model.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 prompt is too long", "requests": 1, "result": {"bases": ["BadRequestError", "BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "ContextWindowExceededError", "llm_provider": "bedrock", "message": "litellm.ContextWindowExceededError: litellm.BadRequestError: BedrockException: Context Window Error - {\"message\": \"prompt is too long: 250000 tokens > 200000 maximum\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 on-demand throughput not supported", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "bedrock", "message": "litellm.BadRequestError: BedrockException - {\"message\": \"Invocation of model ID anthropic.claude-sonnet-4-20250514-v1:0 with on-demand throughput isn\\u2019t supported. Retry your request with the ID or ARN of an inference profile that contains this model.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "403 AccessDeniedException", "requests": 1, "result": {"bases": ["PermissionDeniedError", "APIStatusError", "APIError", "OpenAIError"], "error": "PermissionDeniedError", "llm_provider": "bedrock", "message": "litellm.PermissionDeniedError: BedrockException - {\"message\": \"You don't have access to the model with the specified model ID.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 403}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "403 expired token", "requests": 1, "result": {"bases": ["PermissionDeniedError", "APIStatusError", "APIError", "OpenAIError"], "error": "PermissionDeniedError", "llm_provider": "bedrock", "message": "litellm.PermissionDeniedError: BedrockException - {\"message\": \"The security token included in the request is expired\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 403}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "403 bad signature", "requests": 1, "result": {"bases": ["PermissionDeniedError", "APIStatusError", "APIError", "OpenAIError"], "error": "PermissionDeniedError", "llm_provider": "bedrock", "message": "litellm.PermissionDeniedError: BedrockException - {\"message\": \"The request signature we calculated does not match the signature you provided. Check your AWS Secret Access Key and signing method.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 403}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "403 unrecognized client", "requests": 1, "result": {"bases": ["AuthenticationError", "APIStatusError", "APIError", "OpenAIError"], "error": "AuthenticationError", "llm_provider": "bedrock", "message": "litellm.AuthenticationError: BedrockException Invalid Authentication - {\"message\": \"The security token included in the request is invalid.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 403}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "404 ResourceNotFoundException", "requests": 1, "result": {"bases": ["NotFoundError", "APIStatusError", "APIError", "OpenAIError"], "error": "NotFoundError", "llm_provider": "bedrock", "message": "litellm.NotFoundError: BedrockException - {\"message\": \"Could not resolve the foundation model from the provided model identifier.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 404}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "408 ModelTimeoutException", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "bedrock", "message": "litellm.Timeout: BedrockException: Timeout Error - {\"message\": \"Model has timed out in processing the request. Try your request again.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 408}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "424 ModelErrorException", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "bedrock", "message": "litellm.BadRequestError: BedrockException - {\"message\": \"The request failed due to an error while processing the model.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 424}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "429 ThrottlingException", "requests": 1, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "OpenAIError"], "error": "RateLimitError", "llm_provider": "bedrock", "message": "litellm.RateLimitError: BedrockException - {\"message\": \"Too many requests, please wait before trying again.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 429}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "429 ModelNotReadyException", "requests": 1, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "OpenAIError"], "error": "RateLimitError", "llm_provider": "bedrock", "message": "litellm.RateLimitError: BedrockException - {\"message\": \"The model is not ready for inference.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 429}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "429 too many tokens", "requests": 1, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "OpenAIError"], "error": "RateLimitError", "llm_provider": "bedrock", "message": "litellm.RateLimitError: BedrockException - {\"message\": \"Too many tokens, please wait before trying again.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 429}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "500 InternalServerException", "requests": 1, "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "error": "ServiceUnavailableError", "llm_provider": "bedrock", "message": "litellm.ServiceUnavailableError: BedrockException - {\"message\": \"An internal server error occurred. Retry your request.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 503}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "503 ServiceUnavailableException", "requests": 1, "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "error": "ServiceUnavailableError", "llm_provider": "bedrock", "message": "litellm.ServiceUnavailableError: BedrockException - {\"message\": \"Bedrock is unable to process your request.\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 503}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "502 html body", "requests": 1, "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "error": "BadGatewayError", "llm_provider": "bedrock", "message": "litellm.BadGatewayError: BedrockException - <html>Bad Gateway</html>", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 502}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "504", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "bedrock", "message": "litellm.Timeout: BedrockException: Timeout Error - {\"message\": \"Endpoint request timed out\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 408}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "418 a status with no rule", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "bedrock", "message": "litellm.BadRequestError: BedrockException - {\"message\": \"no\"}", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 418}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "400 empty body", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "bedrock", "message": "litellm.BadRequestError: BedrockException - ", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "302 redirect", "requests": 21, "result": {"bases": ["APIConnectionError", "APIError", "OpenAIError"], "error": "APIConnectionError", "llm_provider": "bedrock", "message": "litellm.APIConnectionError: BedrockException - Exceeded maximum allowed redirects.", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "cannot connect", "requests": 1, "result": {"bases": ["APIConnectionError", "APIError", "OpenAIError"], "error": "APIConnectionError", "llm_provider": "bedrock", "message": "litellm.APIConnectionError: BedrockException - [Errno -2] Name or service not known", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "connect timeout", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "litellm-httpx-handler", "message": "litellm.Timeout: Connection timed out after None seconds.", "model": "default-model-name", "status_code": 408}, "stdout": ""}
{"case": "read timeout", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "litellm-httpx-handler", "message": "litellm.Timeout: Connection timed out after None seconds.", "model": "default-model-name", "status_code": 408}, "stdout": ""}
{"case": "server closed the connection", "requests": 1, "result": {"bases": ["APIConnectionError", "APIError", "OpenAIError"], "error": "APIConnectionError", "llm_provider": "bedrock", "message": "litellm.APIConnectionError: BedrockException - Server disconnected without sending a response.", "model": "us.anthropic.claude-sonnet-4-20250514-v1:0", "status_code": 500}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "invoke route: 400 ValidationException", "requests": 1, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "error": "BadRequestError", "llm_provider": "bedrock", "message": "litellm.BadRequestError: BedrockException - {\"message\": \"The provided model identifier is invalid.\"}", "model": "anthropic.claude-not-in-the-map-v1:0", "status_code": 400}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "invoke route: 429 ThrottlingException", "requests": 1, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "OpenAIError"], "error": "RateLimitError", "llm_provider": "bedrock", "message": "litellm.RateLimitError: BedrockException - {\"message\": \"Too many requests, please wait before trying again.\"}", "model": "anthropic.claude-not-in-the-map-v1:0", "status_code": 429}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
{"case": "invoke route: read timeout", "requests": 1, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "Timeout", "llm_provider": "bedrock", "message": "litellm.Timeout: BedrockException: Timeout Error - litellm.Timeout: Connection timed out after 600.0 seconds.", "model": "anthropic.claude-not-in-the-map-v1:0", "status_code": 408}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n"}
"###;

#[test]
fn p10_bedrock_errors() {
    let mut p = Probe::new();
    for (k, v) in env_of(&[&KEYS, &REGION]) {
        p.env.insert(k.to_string(), v.to_string());
    }
    let s = "us.anthropic.claude-sonnet-4-20250514-v1:0";
    let invoke = "anthropic.claude-not-in-the-map-v1:0";
    let call = |m: &str| bedrock(m).prompt("p");
    let http = |p: &mut Probe, name: &str, status: u16, kind: &str, message: &str, model: &str| {
        let errortype = format!("{kind}:http://internal.amazon.com/coral/com.amazon.bedrock/");
        p.error_case(
            name,
            reply(
                &json!({"message": message}),
                status,
                &[("x-amzn-errortype", errortype.as_str())],
            ),
            &call(model),
        );
    };
    http(
        &mut p,
        "400 ValidationException",
        400,
        "ValidationException",
        "The provided model identifier is invalid.",
        s,
    );
    http(&mut p, "400 max tokens too high", 400, "ValidationException", "The maximum tokens you requested exceeds the model limit of 8192. Try again with a maximum tokens value that is lower than 8192.", s);
    http(
        &mut p,
        "400 input is too long",
        400,
        "ValidationException",
        "Input is too long for requested model.",
        s,
    );
    http(
        &mut p,
        "400 prompt is too long",
        400,
        "ValidationException",
        "prompt is too long: 250000 tokens > 200000 maximum",
        s,
    );
    http(&mut p, "400 on-demand throughput not supported", 400, "ValidationException", "Invocation of model ID anthropic.claude-sonnet-4-20250514-v1:0 with on-demand throughput isn\u{2019}t supported. Retry your request with the ID or ARN of an inference profile that contains this model.", s);
    http(
        &mut p,
        "403 AccessDeniedException",
        403,
        "AccessDeniedException",
        "You don't have access to the model with the specified model ID.",
        s,
    );
    http(
        &mut p,
        "403 expired token",
        403,
        "ExpiredTokenException",
        "The security token included in the request is expired",
        s,
    );
    http(&mut p, "403 bad signature", 403, "InvalidSignatureException", "The request signature we calculated does not match the signature you provided. Check your AWS Secret Access Key and signing method.", s);
    http(
        &mut p,
        "403 unrecognized client",
        403,
        "UnrecognizedClientException",
        "The security token included in the request is invalid.",
        s,
    );
    http(
        &mut p,
        "404 ResourceNotFoundException",
        404,
        "ResourceNotFoundException",
        "Could not resolve the foundation model from the provided model identifier.",
        s,
    );
    http(
        &mut p,
        "408 ModelTimeoutException",
        408,
        "ModelTimeoutException",
        "Model has timed out in processing the request. Try your request again.",
        s,
    );
    http(
        &mut p,
        "424 ModelErrorException",
        424,
        "ModelErrorException",
        "The request failed due to an error while processing the model.",
        s,
    );
    http(
        &mut p,
        "429 ThrottlingException",
        429,
        "ThrottlingException",
        "Too many requests, please wait before trying again.",
        s,
    );
    http(
        &mut p,
        "429 ModelNotReadyException",
        429,
        "ModelNotReadyException",
        "The model is not ready for inference.",
        s,
    );
    http(
        &mut p,
        "429 too many tokens",
        429,
        "ThrottlingException",
        "Too many tokens, please wait before trying again.",
        s,
    );
    http(
        &mut p,
        "500 InternalServerException",
        500,
        "InternalServerException",
        "An internal server error occurred. Retry your request.",
        s,
    );
    http(
        &mut p,
        "503 ServiceUnavailableException",
        503,
        "ServiceUnavailableException",
        "Bedrock is unable to process your request.",
        s,
    );
    p.error_case(
        "502 html body",
        reply_bytes(
            b"<html>Bad Gateway</html>",
            502,
            &[("content-type", "text/html")],
        ),
        &call(s),
    );
    p.error_case(
        "504",
        reply(&json!({"message": "Endpoint request timed out"}), 504, &[]),
        &call(s),
    );
    p.error_case(
        "418 a status with no rule",
        reply(&json!({"message": "no"}), 418, &[]),
        &call(s),
    );
    p.error_case("400 empty body", reply_bytes(b"", 400, &[]), &call(s));
    p.redirect_case("302 redirect", &call(s), "AWS_BEDROCK_RUNTIME_ENDPOINT");
    p.error_case(
        "cannot connect",
        Reply::Fail(SendError::Other(
            "[Errno -2] Name or service not known".into(),
        )),
        &call(s),
    );
    p.error_case(
        "connect timeout",
        Reply::Fail(SendError::Timeout("timed out".into())),
        &call(s),
    );
    p.error_case(
        "read timeout",
        Reply::Fail(SendError::Timeout("The read operation timed out".into())),
        &call(s),
    );
    p.error_case(
        "server closed the connection",
        Reply::Fail(SendError::Other(
            "Server disconnected without sending a response.".into(),
        )),
        &call(s),
    );
    http(
        &mut p,
        "invoke route: 400 ValidationException",
        400,
        "ValidationException",
        "The provided model identifier is invalid.",
        invoke,
    );
    http(
        &mut p,
        "invoke route: 429 ThrottlingException",
        429,
        "ThrottlingException",
        "Too many requests, please wait before trying again.",
        invoke,
    );
    p.error_case(
        "invoke route: read timeout",
        Reply::Fail(SendError::Timeout("The read operation timed out".into())),
        &call(invoke),
    );
    compare("p10_bedrock_errors", RECORDED_P10, &p.lines);
}

const RECORDED_P11: &str = r###"{"case": "Claude id not in the model map", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768, \"system\": [{\"type\": \"text\", \"text\": \"You are a helpful assistant.\"}], \"anthropic_version\": \"bedrock-2023-05-31\"}", "client_headers": {"accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "user-agent": "litellm/1.100.4"}, "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "timeout": {"connect": 600.0, "pool": 600.0, "read": 600.0, "write": 600.0}, "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-not-in-the-map-v1:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "claude-3-5-sonnet-20241022", "usage": {"prompt_tokens_details.cached_tokens": 5000, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 8100, "total_tokens": 8120}}}}
{"case": "Claude id not in the model map, cross-region", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768, \"system\": [{\"type\": \"text\", \"text\": \"You are a helpful assistant.\"}], \"anthropic_version\": \"bedrock-2023-05-31\"}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-not-in-the-map-v1:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "claude-3-5-sonnet-20241022", "usage": {"prompt_tokens_details.cached_tokens": 5000, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 8100, "total_tokens": 8120}}}}
{"case": "Claude id not in the model map, no system prompt", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768, \"anthropic_version\": \"bedrock-2023-05-31\"}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-not-in-the-map-v1:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "claude-3-5-sonnet-20241022", "usage": {"prompt_tokens_details.cached_tokens": 5000, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 8100, "total_tokens": 8120}}}}
{"case": "Claude id not in the model map, empty prompt", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"[System: Empty message content sanitised to satisfy protocol]\"}]}], \"max_tokens\": 32768, \"anthropic_version\": \"bedrock-2023-05-31\"}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-not-in-the-map-v1:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "claude-3-5-sonnet-20241022", "usage": {"prompt_tokens_details.cached_tokens": 5000, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 8100, "total_tokens": 8120}}}}
{"case": "invoke/ before a known Claude id", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"type\": \"text\", \"text\": \"Group these components.\"}]}], \"max_tokens\": 32768, \"system\": [{\"type\": \"text\", \"text\": \"You are a helpful assistant.\"}], \"anthropic_version\": \"bedrock-2023-05-31\"}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "claude-3-5-sonnet-20241022", "usage": {"prompt_tokens_details.cached_tokens": 5000, "usage_to_dict": {"completion_tokens": 20, "prompt_tokens": 8100, "total_tokens": 8120}}}, "stdout": "\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "invoke/ before a Nova id", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Group these components.\"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}, \"system\": [{\"text\": \"You are a helpful assistant.\"}]}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.nova-pro-v1:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "invoke/amazon.nova-pro-v1:0", "usage": {"prompt_tokens_details.cached_tokens": 0, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "Titan Text", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"inputText\": \"\\n\\nUser: <admin>You are a helpful assistant.</admin>\\n\\nUser: Group these components.\\n\\nBot: \", \"textGenerationConfig\": {\"maxTokenCount\": 32768}}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.titan-text-express-v1/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "amazon.titan-text-express-v1", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "Cohere Command R", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"message\": \"You are a helpful assistant.\\n\\nGroup these components.\", \"max_tokens\": 32768, \"chat_history\": []}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/cohere.command-r-v1:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "cohere.command-r-v1:0", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "Cohere Command (text)", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"prompt\": \"You are a helpful assistant.\\n\\nGroup these components.\", \"max_tokens\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/cohere.command-text-v14/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "cohere.command-text-v14", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "AI21 Jurassic-2", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"prompt\": \"You are a helpful assistant.Group these components.\", \"maxTokens\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/ai21.j2-mid-v1/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "ai21.j2-mid-v1", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "Mistral instruct", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"prompt\": \"<s>[INST] \\nYou are a helpful assistant. [/INST]\\n[INST] Group these components. [/INST]\\n\", \"max_tokens\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/mistral.mistral-7b-instruct-v0:2/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "mistral.mistral-7b-instruct-v0:2", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "Mistral instruct, cut at max_tokens", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"prompt\": \"<s>[INST] \\nYou are a helpful assistant. [/INST]\\n[INST] Group these components. [/INST]\\n\", \"max_tokens\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/mistral.mistral-7b-instruct-v0:2/invoke"}], "result": {"content": "hel", "finish_reason": "length", "model": "mistral.mistral-7b-instruct-v0:2", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "Llama 2 chat", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"prompt\": \"<s>[INST] <<SYS>>\\nYou are a helpful assistant.\\n<</SYS>>\\n [/INST]\\n[INST] Group these components. [/INST]\\n\", \"max_gen_len\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/meta.llama2-13b-chat-v1/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "meta.llama2-13b-chat-v1", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "Llama 2 chat, no system prompt", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"prompt\": \"<s>[INST] Group these components. [/INST]\\n\", \"max_gen_len\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/meta.llama2-13b-chat-v1/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "meta.llama2-13b-chat-v1", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "TwelveLabs Pegasus", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"inputPrompt\": \"system: You are a helpful assistant.\\nuser: Group these components.\", \"maxOutputTokens\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/twelvelabs.pegasus-1-2-v1:0/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "twelvelabs.pegasus-1-2-v1:0", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}}}}
{"case": "a vendor litellm does not know", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [], "result": {"error": "NotFoundError", "message": "litellm.NotFoundError: BedrockException - Bedrock Invoke HTTPX: Unknown provider=None, model=newvendor.model-v1:0. Try calling via converse route - `bedrock/converse/<model>`.", "module": "litellm.exceptions", "status_code": 404}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "an ARN that is not an inference profile", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [], "result": {"error": "NotFoundError", "message": "litellm.NotFoundError: BedrockException - Bedrock Invoke HTTPX: Unknown provider=None, model=arn:aws:bedrock:us-east-1:123456789012:provisioned-model/abc123. Try calling via converse route - `bedrock/converse/<model>`.", "module": "litellm.exceptions", "status_code": 404}, "stdout": "\n\u001b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\u001b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n\n\u001b[1;31mProvider List: https://docs.litellm.ai/docs/providers\u001b[0m\n\n"}
{"case": "Titan Text, no count headers", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"inputText\": \"\\n\\nUser: <admin>You are a helpful assistant.</admin>\\n\\nUser: Group these components.\\n\\nBot: \", \"textGenerationConfig\": {\"maxTokenCount\": 32768}}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.titan-text-express-v1/invoke"}], "result": {"content": "hello", "finish_reason": "stop", "model": "amazon.titan-text-express-v1", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 1, "prompt_tokens": 21, "total_tokens": 22}}}}
{"case": "Mistral instruct, no count headers", "env": {"AWS_ACCESS_KEY_ID": "AKIDEXAMPLE", "AWS_DEFAULT_REGION": "us-east-1", "AWS_REGION_NAME": "us-east-1", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}, "requests": [{"body": "{\"prompt\": \"<s>[INST] \\nYou are a helpful assistant. [/INST]\\n[INST] Group these components. [/INST]\\n\", \"max_tokens\": 32768}", "headers": {"content-type": "application/json", "host": "bedrock-runtime.us-east-1.amazonaws.com"}, "method": "POST", "url": "https://bedrock-runtime.us-east-1.amazonaws.com/model/mistral.mistral-7b-instruct-v0:2/invoke"}], "result": {"content": "Tiếng Việt 日本 hello world", "finish_reason": "stop", "model": "mistral.mistral-7b-instruct-v0:2", "usage": {"prompt_tokens_details.cached_tokens": null, "usage_to_dict": {"completion_tokens": 10, "prompt_tokens": 21, "total_tokens": 31}}}}
"###;

#[test]
fn p11_bedrock_invoke() {
    let mut p = Probe::new();
    p.headers = Some(vec!["content-type", "host"]);
    p.result = Some(vec!["model", "content", "finish_reason", "usage"]);
    let e = env_of(&[&KEYS, &REGION]);
    let counts: [(&str, &str); 2] = [
        ("x-amzn-bedrock-input-token-count", "11"),
        ("x-amzn-bedrock-output-token-count", "2"),
    ];
    let message = json!({"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-3-5-sonnet-20241022",
        "content": [{"type": "text", "text": "hello"}], "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 100, "output_tokens": 20, "cache_creation_input_tokens": 3000, "cache_read_input_tokens": 5000}});
    let sys = Some("You are a helpful assistant.");
    let case = |p: &mut Probe,
                name: &str,
                model_id: &str,
                answer: &Value,
                headers: &[(&str, &str)],
                system: Option<&str>,
                prompt: &str| {
        p.reply(reply(answer, 200, headers));
        p.show(name, &bedrock(model_id).prompt(prompt).system(system), &e);
    };
    let g = "Group these components.";
    case(
        &mut p,
        "Claude id not in the model map",
        "anthropic.claude-not-in-the-map-v1:0",
        &message,
        &[],
        sys,
        g,
    );
    case(
        &mut p,
        "Claude id not in the model map, cross-region",
        "us.anthropic.claude-not-in-the-map-v1:0",
        &message,
        &[],
        sys,
        g,
    );
    case(
        &mut p,
        "Claude id not in the model map, no system prompt",
        "anthropic.claude-not-in-the-map-v1:0",
        &message,
        &[],
        None,
        g,
    );
    case(
        &mut p,
        "Claude id not in the model map, empty prompt",
        "anthropic.claude-not-in-the-map-v1:0",
        &message,
        &[],
        None,
        "",
    );
    case(
        &mut p,
        "invoke/ before a known Claude id",
        "invoke/anthropic.claude-3-5-sonnet-20241022-v2:0",
        &message,
        &[],
        sys,
        g,
    );
    case(
        &mut p,
        "invoke/ before a Nova id",
        "invoke/amazon.nova-pro-v1:0",
        &json!({"output": {"message": {"role": "assistant", "content": [{"text": "hello"}]}}, "stopReason": "end_turn",
            "usage": {"inputTokens": 11, "outputTokens": 2, "totalTokens": 13}}),
        &[],
        sys,
        g,
    );
    let titan = json!({"inputTextTokenCount": 11, "results": [{"tokenCount": 2, "outputText": "hello", "completionReason": "FINISH"}]});
    case(
        &mut p,
        "Titan Text",
        "amazon.titan-text-express-v1",
        &titan,
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "Cohere Command R",
        "cohere.command-r-v1:0",
        &json!({"text": "hello", "finish_reason": "COMPLETE"}),
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "Cohere Command (text)",
        "cohere.command-text-v14",
        &json!({"generations": [{"text": "hello", "finish_reason": "COMPLETE"}]}),
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "AI21 Jurassic-2",
        "ai21.j2-mid-v1",
        &json!({"completions": [{"data": {"text": "hello"}, "finishReason": {"reason": "endoftext"}}]}),
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "Mistral instruct",
        "mistral.mistral-7b-instruct-v0:2",
        &json!({"outputs": [{"text": "hello", "stop_reason": "stop"}]}),
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "Mistral instruct, cut at max_tokens",
        "mistral.mistral-7b-instruct-v0:2",
        &json!({"outputs": [{"text": "hel", "stop_reason": "length"}]}),
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "Llama 2 chat",
        "meta.llama2-13b-chat-v1",
        &json!({"generation": "hello", "prompt_token_count": 11, "generation_token_count": 2, "stop_reason": "stop"}),
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "Llama 2 chat, no system prompt",
        "meta.llama2-13b-chat-v1",
        &json!({"generation": "hello", "prompt_token_count": 11, "generation_token_count": 2, "stop_reason": "length"}),
        &counts,
        None,
        g,
    );
    case(
        &mut p,
        "TwelveLabs Pegasus",
        "twelvelabs.pegasus-1-2-v1:0",
        &json!({"message": "hello", "finishReason": "stop"}),
        &counts,
        sys,
        g,
    );
    case(
        &mut p,
        "a vendor litellm does not know",
        "newvendor.model-v1:0",
        &message,
        &[],
        sys,
        g,
    );
    case(
        &mut p,
        "an ARN that is not an inference profile",
        "arn:aws:bedrock:us-east-1:123456789012:provisioned-model/abc123",
        &message,
        &[],
        sys,
        g,
    );
    case(
        &mut p,
        "Titan Text, no count headers",
        "amazon.titan-text-express-v1",
        &titan,
        &[],
        sys,
        g,
    );
    case(
        &mut p,
        "Mistral instruct, no count headers",
        "mistral.mistral-7b-instruct-v0:2",
        &json!({"outputs": [{"text": "Ti\u{1ebf}ng Vi\u{1ec7}t \u{65e5}\u{672c} hello world", "stop_reason": "stop"}]}),
        &[],
        sys,
        g,
    );
    compare("p11_bedrock_invoke", RECORDED_P11, &p.lines);
}

const RECORDED_P12: &str = r###"{"routes": {"anthropic.claude-3-5-sonnet-20241022-v2:0": "converse", "us.anthropic.claude-3-5-sonnet-20241022-v2:0": "converse", "eu.anthropic.claude-sonnet-4-20250514-v1:0": "converse", "apac.anthropic.claude-sonnet-4-20250514-v1:0": "converse", "global.anthropic.claude-sonnet-4-5-20250929-v1:0": "converse", "us-gov.anthropic.claude-sonnet-4-5-20250929-v1:0": "converse", "au.anthropic.claude-sonnet-4-5-20250929-v1:0": "converse", "jp.anthropic.claude-sonnet-4-5-20250929-v1:0": "converse", "us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0": "converse", "us-east-1/us.anthropic.claude-sonnet-4-20250514-v1:0": "converse", "anthropic.claude-3-5-sonnet-20241022-v2:0:200k": "converse", "us.anthropic.claude-opus-4-6-v1[1m]": "converse", "anthropic.claude-not-in-the-map-v1:0": "invoke", "us.anthropic.claude-not-in-the-map-v1:0": "invoke", "anthropic.claude-v2:1": "converse", "anthropic.claude-instant-v1": "converse", "amazon.nova-pro-v1:0": "converse", "us.amazon.nova-premier-v1:0": "converse", "nova/arn:aws:bedrock:us-east-1:123456789012:custom-model-deployment/abc": "converse", "amazon.titan-text-express-v1": "invoke", "amazon.titan-text-premier-v1:0": "invoke", "meta.llama2-13b-chat-v1": "invoke", "meta.llama3-70b-instruct-v1:0": "converse", "us.meta.llama4-maverick-17b-instruct-v1:0": "converse", "mistral.mistral-7b-instruct-v0:2": "invoke", "mistral.mistral-large-2407-v1:0": "converse", "cohere.command-text-v14": "invoke", "cohere.command-r-plus-v1:0": "invoke", "ai21.j2-ultra-v1": "invoke", "ai21.jamba-1-5-large-v1:0": "converse", "deepseek.v3-v1:0": "converse", "us.deepseek.r1-v1:0": "converse", "openai.gpt-oss-120b-1:0": "converse", "qwen.qwen3-coder-30b-a3b-v1:0": "converse", "moonshotai.kimi-k2.5": "converse", "writer.palmyra-x5-v1:0": "converse", "newvendor.model-v1:0": "invoke", "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123": "converse", "arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude-sonnet-4-20250514-v1:0": "converse", "arn:aws:bedrock:us-east-1:123456789012:provisioned-model/abc123": "invoke", "arn:aws:bedrock:us-east-1:123456789012:imported-model/abc123": "invoke", "llama/arn:aws:bedrock:us-east-1:123456789012:imported-model/abc123": "invoke", "converse/anthropic.claude-not-in-the-map-v1:0": "converse", "invoke/anthropic.claude-3-5-sonnet-20241022-v2:0": "invoke", "converse_like/some-model": "converse_like", "claude_platform/claude-sonnet-4-5": "claude_platform", "openai/gpt-oss-120b": "openai", "mantle/openai.gpt-5.5": "mantle", "agent/AGENTID/ALIASID": "agent", "agentcore/arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc": "agentcore", "async_invoke/amazon.nova-reel-v1:0": "async_invoke"}}
{"converse_models": ["ai21.jamba-1-5-large-v1:0", "ai21.jamba-1-5-mini-v1:0", "ai21.jamba-instruct-v1:0", "amazon.nova-2-lite-v1:0", "amazon.nova-2-pro-preview-20251202-v1:0", "amazon.nova-lite-v1:0", "amazon.nova-micro-v1:0", "amazon.nova-pro-v1:0", "anthropic.claude-3-5-haiku-20241022-v1:0", "anthropic.claude-3-5-sonnet-20240620-v1:0", "anthropic.claude-3-5-sonnet-20241022-v2:0", "anthropic.claude-3-7-sonnet-20250219-v1:0", "anthropic.claude-3-haiku-20240307-v1:0", "anthropic.claude-3-opus-20240229-v1:0", "anthropic.claude-3-sonnet-20240229-v1:0", "anthropic.claude-fable-5", "anthropic.claude-haiku-4-5-20251001-v1:0", "anthropic.claude-haiku-4-5@20251001", "anthropic.claude-instant-v1", "anthropic.claude-opus-4-1-20250805-v1:0", "anthropic.claude-opus-4-20250514-v1:0", "anthropic.claude-opus-4-5-20251101-v1:0", "anthropic.claude-opus-4-6-v1", "anthropic.claude-opus-4-6-v1:0", "anthropic.claude-opus-4-7", "anthropic.claude-opus-4-8", "anthropic.claude-opus-5", "anthropic.claude-sonnet-4-20250514-v1:0", "anthropic.claude-sonnet-4-5-20250929-v1:0", "anthropic.claude-sonnet-4-6", "anthropic.claude-sonnet-5", "anthropic.claude-v1", "anthropic.claude-v2", "anthropic.claude-v2:1", "apac.amazon.nova-2-lite-v1:0", "apac.amazon.nova-2-pro-preview-20251202-v1:0", "apac.amazon.nova-lite-v1:0", "apac.amazon.nova-micro-v1:0", "apac.amazon.nova-pro-v1:0", "apac.anthropic.claude-haiku-4-5-20251001-v1:0", "apac.anthropic.claude-sonnet-4-20250514-v1:0", "au.anthropic.claude-haiku-4-5-20251001-v1:0", "au.anthropic.claude-opus-4-6-v1", "au.anthropic.claude-opus-4-7", "au.anthropic.claude-opus-4-8", "au.anthropic.claude-opus-5", "au.anthropic.claude-sonnet-4-5-20250929-v1:0", "au.anthropic.claude-sonnet-4-6", "au.anthropic.claude-sonnet-5", "deepseek.v3-v1:0", "deepseek.v3.2", "eu.amazon.nova-2-lite-v1:0", "eu.amazon.nova-2-pro-preview-20251202-v1:0", "eu.amazon.nova-lite-v1:0", "eu.amazon.nova-micro-v1:0", "eu.amazon.nova-pro-v1:0", "eu.anthropic.claude-fable-5", "eu.anthropic.claude-haiku-4-5-20251001-v1:0", "eu.anthropic.claude-opus-4-1-20250805-v1:0", "eu.anthropic.claude-opus-4-20250514-v1:0", "eu.anthropic.claude-opus-4-5-20251101-v1:0", "eu.anthropic.claude-opus-4-6-v1", "eu.anthropic.claude-opus-4-7", "eu.anthropic.claude-opus-4-8", "eu.anthropic.claude-opus-5", "eu.anthropic.claude-sonnet-4-20250514-v1:0", "eu.anthropic.claude-sonnet-4-5-20250929-v1:0", "eu.anthropic.claude-sonnet-4-6", "eu.anthropic.claude-sonnet-5", "eu.deepseek.v3.2", "eu.mistral.pixtral-large-2502-v1:0", "global.amazon.nova-2-lite-v1:0", "global.anthropic.claude-fable-5", "global.anthropic.claude-haiku-4-5-20251001-v1:0", "global.anthropic.claude-opus-4-5-20251101-v1:0", "global.anthropic.claude-opus-4-6-v1", "global.anthropic.claude-opus-4-7", "global.anthropic.claude-opus-4-8", "global.anthropic.claude-opus-5", "global.anthropic.claude-sonnet-4-20250514-v1:0", "global.anthropic.claude-sonnet-4-5-20250929-v1:0", "global.anthropic.claude-sonnet-4-6", "global.anthropic.claude-sonnet-5", "global.openai.gpt-5.6-luna", "global.openai.gpt-5.6-sol", "global.openai.gpt-5.6-terra", "global.xai.grok-4.6", "google.gemma-3-12b-it", "google.gemma-3-27b-it", "google.gemma-3-4b-it", "jp.anthropic.claude-haiku-4-5-20251001-v1:0", "jp.anthropic.claude-opus-4-7", "jp.anthropic.claude-opus-4-8", "jp.anthropic.claude-opus-5", "jp.anthropic.claude-sonnet-4-5-20250929-v1:0", "jp.anthropic.claude-sonnet-4-6", "jp.anthropic.claude-sonnet-5", "meta.llama3-1-405b-instruct-v1:0", "meta.llama3-1-70b-instruct-v1:0", "meta.llama3-1-8b-instruct-v1:0", "meta.llama3-2-11b-instruct-v1:0", "meta.llama3-2-1b-instruct-v1:0", "meta.llama3-2-3b-instruct-v1:0", "meta.llama3-2-90b-instruct-v1:0", "meta.llama3-3-70b-instruct-v1:0", "meta.llama3-70b-instruct-v1:0", "meta.llama3-8b-instruct-v1:0", "meta.llama4-maverick-17b-instruct-v1:0", "meta.llama4-scout-17b-instruct-v1:0", "minimax.minimax-m2", "minimax.minimax-m2.1", "minimax.minimax-m2.5", "mistral.devstral-2-123b", "mistral.magistral-small-2509", "mistral.ministral-3-14b-instruct", "mistral.ministral-3-3b-instruct", "mistral.ministral-3-8b-instruct", "mistral.mistral-large-2402-v1:0", "mistral.mistral-large-2407-v1:0", "mistral.mistral-large-3-675b-instruct", "mistral.mistral-small-2402-v1:0", "mistral.voxtral-mini-3b-2507", "mistral.voxtral-small-24b-2507", "moonshot.kimi-k2-thinking", "moonshotai.kimi-k2.5", "nvidia.nemotron-nano-12b-v2", "nvidia.nemotron-nano-3-30b", "nvidia.nemotron-nano-9b-v2", "nvidia.nemotron-super-3-120b", "openai.gpt-oss-120b-1:0", "openai.gpt-oss-20b-1:0", "openai.gpt-oss-safeguard-120b", "openai.gpt-oss-safeguard-20b", "qwen.qwen3-235b-a22b-2507-v1:0", "qwen.qwen3-32b-v1:0", "qwen.qwen3-coder-30b-a3b-v1:0", "qwen.qwen3-coder-480b-a35b-v1:0", "qwen.qwen3-coder-next", "qwen.qwen3-next-80b-a3b", "qwen.qwen3-vl-235b-a22b", "us-gov.anthropic.claude-sonnet-4-5-20250929-v1:0", "us.amazon.nova-2-lite-v1:0", "us.amazon.nova-2-pro-preview-20251202-v1:0", "us.amazon.nova-lite-v1:0", "us.amazon.nova-micro-v1:0", "us.amazon.nova-premier-v1:0", "us.amazon.nova-pro-v1:0", "us.anthropic.claude-3-7-sonnet-20250219-v1:0", "us.anthropic.claude-fable-5", "us.anthropic.claude-haiku-4-5-20251001-v1:0", "us.anthropic.claude-opus-4-1-20250805-v1:0", "us.anthropic.claude-opus-4-20250514-v1:0", "us.anthropic.claude-opus-4-5-20251101-v1:0", "us.anthropic.claude-opus-4-6-v1", "us.anthropic.claude-opus-4-7", "us.anthropic.claude-opus-4-8", "us.anthropic.claude-opus-5", "us.anthropic.claude-sonnet-4-20250514-v1:0", "us.anthropic.claude-sonnet-4-5-20250929-v1:0", "us.anthropic.claude-sonnet-4-6", "us.anthropic.claude-sonnet-5", "us.deepseek.r1-v1:0", "us.deepseek.v3.2", "us.meta.llama3-3-70b-instruct-v1:0", "us.meta.llama4-maverick-17b-instruct-v1:0", "us.meta.llama4-scout-17b-instruct-v1:0", "us.mistral.pixtral-large-2502-v1:0", "us.openai.gpt-5.6-luna", "us.openai.gpt-5.6-sol", "us.openai.gpt-5.6-terra", "us.writer.palmyra-x4-v1:0", "us.writer.palmyra-x5-v1:0", "us.xai.grok-4.6", "writer.palmyra-x4-v1:0", "writer.palmyra-x5-v1:0", "zai.glm-4.7", "zai.glm-4.7-flash", "zai.glm-5"]}
"###;

#[test]
fn p12_bedrock_routes() {
    let ids = "
anthropic.claude-3-5-sonnet-20241022-v2:0
us.anthropic.claude-3-5-sonnet-20241022-v2:0
eu.anthropic.claude-sonnet-4-20250514-v1:0
apac.anthropic.claude-sonnet-4-20250514-v1:0
global.anthropic.claude-sonnet-4-5-20250929-v1:0
us-gov.anthropic.claude-sonnet-4-5-20250929-v1:0
au.anthropic.claude-sonnet-4-5-20250929-v1:0
jp.anthropic.claude-sonnet-4-5-20250929-v1:0
us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0
us-east-1/us.anthropic.claude-sonnet-4-20250514-v1:0
anthropic.claude-3-5-sonnet-20241022-v2:0:200k
us.anthropic.claude-opus-4-6-v1[1m]
anthropic.claude-not-in-the-map-v1:0
us.anthropic.claude-not-in-the-map-v1:0
anthropic.claude-v2:1
anthropic.claude-instant-v1
amazon.nova-pro-v1:0
us.amazon.nova-premier-v1:0
nova/arn:aws:bedrock:us-east-1:123456789012:custom-model-deployment/abc
amazon.titan-text-express-v1
amazon.titan-text-premier-v1:0
meta.llama2-13b-chat-v1
meta.llama3-70b-instruct-v1:0
us.meta.llama4-maverick-17b-instruct-v1:0
mistral.mistral-7b-instruct-v0:2
mistral.mistral-large-2407-v1:0
cohere.command-text-v14
cohere.command-r-plus-v1:0
ai21.j2-ultra-v1
ai21.jamba-1-5-large-v1:0
deepseek.v3-v1:0
us.deepseek.r1-v1:0
openai.gpt-oss-120b-1:0
qwen.qwen3-coder-30b-a3b-v1:0
moonshotai.kimi-k2.5
writer.palmyra-x5-v1:0
newvendor.model-v1:0
arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123
arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude-sonnet-4-20250514-v1:0
arn:aws:bedrock:us-east-1:123456789012:provisioned-model/abc123
arn:aws:bedrock:us-east-1:123456789012:imported-model/abc123
llama/arn:aws:bedrock:us-east-1:123456789012:imported-model/abc123
converse/anthropic.claude-not-in-the-map-v1:0
invoke/anthropic.claude-3-5-sonnet-20241022-v2:0
converse_like/some-model
claude_platform/claude-sonnet-4-5
openai/gpt-oss-120b
mantle/openai.gpt-5.5
agent/AGENTID/ALIASID
agentcore/arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc
async_invoke/amazon.nova-reel-v1:0
";
    let mut routes = Map::new();
    for id in ids.split_whitespace() {
        let name = match ll::bedrock_route(id) {
            BedrockRoute::Converse => "converse",
            BedrockRoute::Invoke => "invoke",
            BedrockRoute::Unsupported(n) => n,
        };
        routes.insert(id.to_string(), json!(name));
    }
    let mut models: Vec<&str> = ll::bedrock_converse_models().to_vec();
    models.sort();
    let mut out = String::new();
    out.push_str(&dumps(&json!({"routes": routes}), &DumpOptions::default()));
    out.push('\n');
    out.push_str(&dumps(
        &json!({"converse_models": models}),
        &DumpOptions::default(),
    ));
    out.push('\n');
    let (want, got): (Vec<&str>, Vec<&str>) =
        (RECORDED_P12.lines().collect(), out.lines().collect());
    assert_eq!(
        want.len(),
        got.len(),
        "p12_bedrock_routes: the number of lines"
    );
    for (w, g) in want.iter().zip(&got) {
        if w != g {
            // name the ids that differ
            let (wv, gv) = (
                loads(w).unwrap_or(Value::Null),
                loads(g).unwrap_or(Value::Null),
            );
            let mut diffs = Vec::new();
            if let (Some(wm), Some(gm)) = (wv["routes"].as_object(), gv["routes"].as_object()) {
                for (k, v) in wm {
                    if gm.get(k) != Some(v) {
                        diffs.push(format!("{k}: expected {v}, actual {:?}", gm.get(k)));
                    }
                }
            }
            if let (Some(wl), Some(gl)) = (
                wv["converse_models"].as_array(),
                gv["converse_models"].as_array(),
            ) {
                for m in wl.iter().filter(|m| !gl.contains(m)) {
                    diffs.push(format!("converse model missing: {m}"));
                }
                for m in gl.iter().filter(|m| !wl.contains(m)) {
                    diffs.push(format!("converse model not recorded: {m}"));
                }
            }
            panic!(
                "p12_bedrock_routes:\n{}\n  expected: {w}\n  actual:   {g}",
                diffs.join("\n")
            );
        }
    }
}
