//! Probe tests of the facade `codewiki::deps::openai` (the Python SDK `openai` 2.29.0).
//!
//! One test per probe recorded on the Python package `openai`. Each test runs the probe's cases through the facade's
//! public API, prints each case as the probe prints it (`json.dumps(.., sort_keys=True, ..)`) and compares
//! the lines with the recorded stdout.
//!
//! No network: where the probe ran a local HTTP server, the test runs one too, on 127.0.0.1 (the facade has
//! no transport seam; it is reached through `base_url` / `azure_endpoint`, as the probes reach the SDK).
//! The environment is the probe's: `py::env::isolate()` with every `OPENAI_*` / `AZURE_OPENAI_*` name
//! removed; the proxy variables are removed from the process once (reqwest reads them there).
//!
//! What the facade cannot show is left out of the recorded lines, and only that (`project_*`):
//! - p02: `sdk_headers` and the headers `accept-encoding` and `connection` (the spec: "Tests compare method,
//!   path, query, body bytes and these headers (the `headers` of probe p02 minus accept-encoding and
//!   connection; `sdk_headers` is what is left out)").
//! - p04: `code`, `param` and `type` of the error (the facade has no such fields; the source reads `body`
//!   and `str(err)` only, spec row `openai.BadRequestError`).
//! - p06: `retry_count_headers` (the `X-Stainless-Retry-Count` header, one of the SDK headers the spec says
//!   are not reproduced); the number of requests `n` stays.
//! - p07: `accept-encoding` and `connection` of the full requests (as p02), and of a call that did not
//!   raise, `type` and `ids` (spec row `models.list`: "the result is thrown away, only 'raised or not' and
//!   str(err) matter"; the facade returns `()`). The chat redirects only look at the requests.
//! The class tree of the errors (`bases` in p05 and p06) is openai's, written here: the facade gives the
//! class name (`PyException::class_name`), not its bases.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use codewiki::deps::openai::{
    AzureOpenAI, ChatCompletion, ChatRequest, OpenAI, OpenAIError, DEFAULT_CONNECT_TIMEOUT_SECS,
    RANDOM, SLEEP,
};
use codewiki::py::env::{self as pyenv, EnvGuard};
use codewiki::py::exceptions::PyException;
use codewiki::py::json::{dumps, loads, DumpOptions};
use serde_json::{json, Map, Value};

// =====================================================================================================
// The probes' world

static PROXIES: Once = Once::new();

/// The probes' first lines: no `OPENAI_*` / `AZURE_OPENAI_*` variable, no proxy.
fn clean_env() -> EnvGuard {
    PROXIES.call_once(|| {
        for (k, _) in std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v))) {
            if ["http_proxy", "https_proxy", "all_proxy", "no_proxy"]
                .contains(&k.to_lowercase().as_str())
            {
                std::env::remove_var(&k);
            }
        }
    });
    let guard = pyenv::isolate();
    for (k, _) in pyenv::vars() {
        let lower = k.to_lowercase();
        if k.starts_with("OPENAI_")
            || k.starts_with("AZURE_OPENAI_")
            || ["http_proxy", "https_proxy", "all_proxy", "no_proxy"].contains(&lower.as_str())
        {
            pyenv::remove(&k);
        }
    }
    guard
}

/// `os.environ.update(env)` .. `del os.environ[k]` around one case.
fn with_env<T>(env: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
    for (k, v) in env {
        pyenv::set(k, v);
    }
    let out = f();
    for (k, _) in env {
        pyenv::remove(k);
    }
    out
}

fn env_json(env: &[(&str, &str)]) -> Value {
    Value::Object(env.iter().map(|(k, v)| (k.to_string(), json!(v))).collect())
}

/// Either client, as the probes' `make()` gives it.
enum Client {
    O(OpenAI),
    A(AzureOpenAI),
}

impl Client {
    fn chat(&self, req: &ChatRequest) -> Result<ChatCompletion, OpenAIError> {
        match self {
            Client::O(c) => c.chat_completions_create(req),
            Client::A(c) => c.chat_completions_create(req),
        }
    }
    fn models_list(&self) -> Result<(), OpenAIError> {
        match self {
            Client::O(c) => c.models_list(),
            Client::A(c) => c.models_list(),
        }
    }
    /// p01's `out`: the attributes the probe reads.
    fn attrs(&self) -> Value {
        let (api_key, base_url, org, project, auth, query) = match self {
            Client::O(c) => (
                c.api_key().to_string(),
                c.base_url(),
                c.organization().map(str::to_string),
                c.project().map(str::to_string),
                c.auth_headers(),
                c.default_query(),
            ),
            Client::A(c) => (
                c.api_key().to_string(),
                c.base_url(),
                c.organization().map(str::to_string),
                c.project().map(str::to_string),
                c.auth_headers(),
                c.default_query(),
            ),
        };
        let auth: Map<String, Value> = auth
            .into_iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        let query: Map<String, Value> = query.into_iter().map(|(k, v)| (k, json!(v))).collect();
        json!({"api_key": api_key, "base_url": base_url, "organization": org, "project": project,
               "auth_headers": auth, "default_query": query})
    }
}

fn oai(base: Option<&str>, key: Option<&str>) -> Result<Client, OpenAIError> {
    OpenAI::new(key, base).map(Client::O)
}

fn azure(
    key: Option<&str>,
    version: Option<&str>,
    endpoint: Option<&str>,
) -> Result<Client, OpenAIError> {
    AzureOpenAI::new(key, version, endpoint).map(Client::A)
}

/// `llm_services._messages`.
fn messages(prompt: &str, system: Option<&str>) -> Vec<Map<String, Value>> {
    let mut out = Vec::new();
    if let Some(s) = system.filter(|s| !s.is_empty()) {
        out.push(
            json!({"role": "system", "content": s})
                .as_object()
                .unwrap()
                .clone(),
        );
    }
    out.push(
        json!({"role": "user", "content": prompt})
            .as_object()
            .unwrap()
            .clone(),
    );
    out
}

/// `[{"role": "user", "content": "p"}]` with `max_tokens=5`, the call of p03 .. p07.
fn plain_request(max_tokens: i64) -> ChatRequest {
    ChatRequest::new("m", messages("p", None)).max_tokens(max_tokens)
}

/// openai's classes above an error class, the class first (`type(e).__mro__` within `openai`).
fn bases(class: &str) -> Vec<&str> {
    let mut out = vec![class];
    match class {
        "APITimeoutError" => out.extend(["APIConnectionError", "APIError", "OpenAIError"]),
        "APIConnectionError" => out.extend(["APIError", "OpenAIError"]),
        "APIStatusError" => out.extend(["APIError", "OpenAIError"]),
        "OpenAIError" => {}
        _ => out.extend(["APIStatusError", "APIError", "OpenAIError"]),
    }
    out
}

// =====================================================================================================
// The local HTTP server (the probes' `ThreadingHTTPServer`)

/// One request as the server read it.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    query: String,
    /// Lower-case names, in the order sent.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// What the server does with a request.
enum Action {
    /// Answer with a status, extra headers (then `Content-Type` when given), a body, `Connection: close`.
    Answer {
        status: u16,
        headers: Vec<(String, String)>,
        ctype: Option<String>,
        body: Vec<u8>,
    },
    /// Shut the connection down without an answer.
    Close,
    /// Wait, then answer (too late for the client).
    Late(Duration, Box<Action>),
}

type Handler = Arc<dyn Fn(&Seen) -> Action + Send + Sync>;

struct Server {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(handler: Handler) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let handler = handler.clone();
                let seen = seen2.clone();
                std::thread::spawn(move || serve(conn, &handler, &seen));
            }
        });
        Server { url, seen }
    }
    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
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
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(k) => body.extend_from_slice(&buf[..k]),
        }
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    Some(Seen {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn serve(mut conn: TcpStream, handler: &Handler, seen: &Mutex<Vec<Seen>>) {
    let Some(request) = read_request(&mut conn) else {
        return;
    };
    seen.lock().unwrap().push(request.clone());
    let mut action = handler(&request);
    while let Action::Late(wait, then) = action {
        std::thread::sleep(wait);
        action = *then;
    }
    match action {
        Action::Close => {
            let _ = conn.shutdown(Shutdown::Both);
        }
        Action::Answer {
            status,
            headers,
            ctype,
            body,
        } => {
            let mut out = format!("HTTP/1.1 {status} Answer\r\n");
            for (k, v) in &headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            if let Some(ctype) = ctype.filter(|c| !c.is_empty()) {
                out.push_str(&format!("Content-Type: {ctype}\r\n"));
            }
            out.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            ));
            let mut bytes = out.into_bytes();
            bytes.extend_from_slice(&body);
            let _ = conn.write_all(&bytes);
            let _ = conn.flush();
        }
        Action::Late(..) => unreachable!(),
    }
}

fn answer(status: u16, ctype: &str, body: &[u8]) -> Action {
    Action::Answer {
        status,
        headers: Vec::new(),
        ctype: Some(ctype.to_string()),
        body: body.to_vec(),
    }
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

/// `json.dumps(value)` (Python's defaults) as bytes.
fn py_bytes(value: &Value) -> Vec<u8> {
    dumps(value, &DumpOptions::default()).into_bytes()
}

// =====================================================================================================
// Comparing

/// The probe's `json.dumps(.., sort_keys=True, ensure_ascii=..)`.
fn print(value: &Value, ensure_ascii: bool) -> String {
    let options = DumpOptions::default().sorted();
    dumps(
        value,
        &if ensure_ascii {
            options
        } else {
            options.unicode()
        },
    )
}

/// Compares the printed lines with the recorded ones, both through `project` (the recorded line is first
/// checked to read back to itself, so the re-printing hides nothing).
fn compare(
    probe: &str,
    recorded: &str,
    ensure_ascii: bool,
    lines: &[String],
    project: fn(&mut Value),
) {
    let mut failures = Vec::new();
    let shape = |line: &str, side: &str| -> String {
        let mut v = loads(line)
            .unwrap_or_else(|e| panic!("{probe}: a {side} line that is not JSON: {e:?}\n{line}"));
        if side == "recorded" {
            assert_eq!(
                print(&v, ensure_ascii),
                line,
                "{probe}: a recorded line does not read back to itself"
            );
        }
        project(&mut v);
        print(&v, ensure_ascii)
    };
    let expected: Vec<String> = recorded.lines().map(|l| shape(l, "recorded")).collect();
    let actual: Vec<String> = lines.iter().map(|l| shape(l, "printed")).collect();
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

fn no_projection(_: &mut Value) {}

/// The recorded lines as JSON values (p04 and p05 send the recorded `sent_body`).
fn recorded_values(recorded: &str) -> Vec<Value> {
    recorded.lines().map(|l| loads(l).unwrap()).collect()
}

// =====================================================================================================
// p01_client_init.py

const RECORDED_P01: &str = r###"{"case": "defaults of every client", "max_retries": 2, "timeout_seconds": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}}
{"case": "openai key+url", "env": {}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "https://llm.example.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai url with trailing slash", "env": {}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "https://llm.example.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai url without path", "env": {}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "http://localhost:4000", "default_query": {}, "organization": null, "project": null}}
{"case": "openai base_url None", "env": {}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "https://api.openai.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai base_url None, env url", "env": {"OPENAI_BASE_URL": "http://env.example/v9"}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "http://env.example/v9/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai base_url given, env url", "env": {"OPENAI_BASE_URL": "http://env.example/v9"}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "http://arg.example/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai base_url empty string", "env": {}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "", "default_query": {}, "organization": null, "project": null}}
{"case": "openai base_url empty string, env url", "env": {"OPENAI_BASE_URL": "http://env.example/v9"}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "", "default_query": {}, "organization": null, "project": null}}
{"case": "openai api_key None", "env": {}, "result": {"error": "OpenAIError", "is_OpenAIError": true, "message": "The api_key client option must be set either by passing api_key to the client or by setting the OPENAI_API_KEY environment variable"}}
{"case": "openai api_key None, env key", "env": {"OPENAI_API_KEY": "sk-env"}, "result": {"api_key": "sk-env", "auth_headers": {"Authorization": "Bearer sk-env"}, "base_url": "https://llm.example.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai api_key given, env key", "env": {"OPENAI_API_KEY": "sk-env"}, "result": {"api_key": "sk-arg", "auth_headers": {"Authorization": "Bearer sk-arg"}, "base_url": "https://llm.example.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai api_key empty string", "env": {}, "result": {"api_key": "", "auth_headers": {}, "base_url": "https://llm.example.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai api_key empty string, env key", "env": {"OPENAI_API_KEY": "sk-env"}, "result": {"api_key": "", "auth_headers": {}, "base_url": "https://llm.example.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "openai org+project env", "env": {"OPENAI_ORG_ID": "org-1", "OPENAI_PROJECT_ID": "proj-1"}, "result": {"api_key": "sk-test", "auth_headers": {"Authorization": "Bearer sk-test"}, "base_url": "https://llm.example.com/v1/", "default_query": {}, "organization": "org-1", "project": "proj-1"}}
{"case": "openai litellm defaults", "env": {}, "result": {"api_key": "not-needed-for-bedrock", "auth_headers": {"Authorization": "Bearer not-needed-for-bedrock"}, "base_url": "https://api.openai.com/v1/", "default_query": {}, "organization": null, "project": null}}
{"case": "azure key+version+endpoint", "env": {}, "result": {"api_key": "az-key", "auth_headers": {"Authorization": "Bearer az-key"}, "base_url": "https://res.openai.azure.com/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}
{"case": "azure endpoint with trailing slash", "env": {}, "result": {"api_key": "az-key", "auth_headers": {"Authorization": "Bearer az-key"}, "base_url": "https://res.openai.azure.com/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}
{"case": "azure endpoint with path", "env": {}, "result": {"api_key": "az-key", "auth_headers": {"Authorization": "Bearer az-key"}, "base_url": "https://res.openai.azure.com/openai/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}
{"case": "azure api_key None", "env": {}, "result": {"error": "OpenAIError", "is_OpenAIError": true, "message": "Missing credentials. Please pass one of `api_key`, `azure_ad_token`, `azure_ad_token_provider`, or the `AZURE_OPENAI_API_KEY` or `AZURE_OPENAI_AD_TOKEN` environment variables."}}
{"case": "azure api_key None, env key", "env": {"AZURE_OPENAI_API_KEY": "az-env"}, "result": {"api_key": "az-env", "auth_headers": {"Authorization": "Bearer az-env"}, "base_url": "https://res.openai.azure.com/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}
{"case": "azure api_key None, env OPENAI_API_KEY only", "env": {"OPENAI_API_KEY": "sk-env"}, "result": {"error": "OpenAIError", "is_OpenAIError": true, "message": "Missing credentials. Please pass one of `api_key`, `azure_ad_token`, `azure_ad_token_provider`, or the `AZURE_OPENAI_API_KEY` or `AZURE_OPENAI_AD_TOKEN` environment variables."}}
{"case": "azure api_key None, env ad token", "env": {"AZURE_OPENAI_AD_TOKEN": "ad-env"}, "result": {"api_key": "<missing API key>", "auth_headers": {"Authorization": "Bearer <missing API key>"}, "base_url": "https://res.openai.azure.com/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}
{"case": "azure api_key empty string", "env": {}, "result": {"api_key": "", "auth_headers": {}, "base_url": "https://res.openai.azure.com/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}
{"case": "azure api_version None", "env": {}, "result": {"error": "ValueError", "is_OpenAIError": false, "message": "Must provide either the `api_version` argument or the `OPENAI_API_VERSION` environment variable"}}
{"case": "azure api_version None, env version", "env": {"OPENAI_API_VERSION": "2023-05-15"}, "result": {"api_key": "az-key", "auth_headers": {"Authorization": "Bearer az-key"}, "base_url": "https://res.openai.azure.com/openai/", "default_query": {"api-version": "2023-05-15"}, "organization": null, "project": null}}
{"case": "azure api_version empty string", "env": {}, "result": {"api_key": "az-key", "auth_headers": {"Authorization": "Bearer az-key"}, "base_url": "https://res.openai.azure.com/openai/", "default_query": {"api-version": ""}, "organization": null, "project": null}}
{"case": "azure endpoint None", "env": {}, "result": {"error": "ValueError", "is_OpenAIError": false, "message": "Must provide one of the `base_url` or `azure_endpoint` arguments, or the `AZURE_OPENAI_ENDPOINT` environment variable"}}
{"case": "azure endpoint None, env endpoint", "env": {"AZURE_OPENAI_ENDPOINT": "https://env.openai.azure.com/"}, "result": {"api_key": "az-key", "auth_headers": {"Authorization": "Bearer az-key"}, "base_url": "https://env.openai.azure.com/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}
{"case": "azure endpoint None, env OPENAI_BASE_URL only", "env": {"OPENAI_BASE_URL": "http://env.example/v9"}, "result": {"error": "ValueError", "is_OpenAIError": false, "message": "Must provide one of the `base_url` or `azure_endpoint` arguments, or the `AZURE_OPENAI_ENDPOINT` environment variable"}}
{"case": "azure endpoint empty string", "env": {}, "result": {"api_key": "az-key", "auth_headers": {"Authorization": "Bearer az-key"}, "base_url": "/openai/", "default_query": {"api-version": "2024-12-01-preview"}, "organization": null, "project": null}}"###;

#[test]
fn p01_client_init() {
    let _env = clean_env();
    let mut lines = Vec::new();
    let c = OpenAI::new(Some("sk-test"), Some("https://llm.example.com/v1")).unwrap();
    // httpx.Timeout(600, connect=5.0): `connect` is the float the SDK writes, the other three its int.
    let secs = c.timeout().as_secs();
    lines.push(print(
        &json!({"case": "defaults of every client", "max_retries": c.max_retries(), "timeout_seconds": {
            "connect": DEFAULT_CONNECT_TIMEOUT_SECS as f64, "read": secs, "write": secs, "pool": secs}}),
        true,
    ));
    let mut show = |case: &str,
                    make: &dyn Fn() -> Result<Client, OpenAIError>,
                    env: &[(&str, &str)]| {
        let out = with_env(env, || match make() {
            Ok(c) => c.attrs(),
            Err(e) => {
                json!({"error": e.class_name(), "is_OpenAIError": e.is_openai_error(), "message": e.to_string()})
            }
        });
        lines.push(print(
            &json!({"case": case, "env": env_json(env), "result": out}),
            true,
        ));
    };
    let l = "https://llm.example.com/v1";
    let e_url = [("OPENAI_BASE_URL", "http://env.example/v9")];
    let e_key = [("OPENAI_API_KEY", "sk-env")];
    show("openai key+url", &|| oai(Some(l), Some("sk-test")), &[]);
    show(
        "openai url with trailing slash",
        &|| oai(Some("https://llm.example.com/v1/"), Some("sk-test")),
        &[],
    );
    show(
        "openai url without path",
        &|| oai(Some("http://localhost:4000"), Some("sk-test")),
        &[],
    );
    show("openai base_url None", &|| oai(None, Some("sk-test")), &[]);
    show(
        "openai base_url None, env url",
        &|| oai(None, Some("sk-test")),
        &e_url,
    );
    show(
        "openai base_url given, env url",
        &|| oai(Some("http://arg.example/v1"), Some("sk-test")),
        &e_url,
    );
    show(
        "openai base_url empty string",
        &|| oai(Some(""), Some("sk-test")),
        &[],
    );
    show(
        "openai base_url empty string, env url",
        &|| oai(Some(""), Some("sk-test")),
        &e_url,
    );
    show("openai api_key None", &|| oai(Some(l), None), &[]);
    show(
        "openai api_key None, env key",
        &|| oai(Some(l), None),
        &e_key,
    );
    show(
        "openai api_key given, env key",
        &|| oai(Some(l), Some("sk-arg")),
        &e_key,
    );
    show(
        "openai api_key empty string",
        &|| oai(Some(l), Some("")),
        &[],
    );
    show(
        "openai api_key empty string, env key",
        &|| oai(Some(l), Some("")),
        &e_key,
    );
    show(
        "openai org+project env",
        &|| oai(Some(l), Some("sk-test")),
        &[("OPENAI_ORG_ID", "org-1"), ("OPENAI_PROJECT_ID", "proj-1")],
    );
    show(
        "openai litellm defaults",
        &|| {
            oai(
                Some("https://api.openai.com/v1"),
                Some("not-needed-for-bedrock"),
            )
        },
        &[],
    );

    let az = "https://res.openai.azure.com";
    let v = "2024-12-01-preview";
    show(
        "azure key+version+endpoint",
        &|| azure(Some("az-key"), Some(v), Some(az)),
        &[],
    );
    show(
        "azure endpoint with trailing slash",
        &|| {
            azure(
                Some("az-key"),
                Some(v),
                Some("https://res.openai.azure.com/"),
            )
        },
        &[],
    );
    show(
        "azure endpoint with path",
        &|| {
            azure(
                Some("az-key"),
                Some(v),
                Some("https://res.openai.azure.com/openai"),
            )
        },
        &[],
    );
    show(
        "azure api_key None",
        &|| azure(None, Some(v), Some(az)),
        &[],
    );
    show(
        "azure api_key None, env key",
        &|| azure(None, Some(v), Some(az)),
        &[("AZURE_OPENAI_API_KEY", "az-env")],
    );
    show(
        "azure api_key None, env OPENAI_API_KEY only",
        &|| azure(None, Some(v), Some(az)),
        &e_key,
    );
    show(
        "azure api_key None, env ad token",
        &|| azure(None, Some(v), Some(az)),
        &[("AZURE_OPENAI_AD_TOKEN", "ad-env")],
    );
    show(
        "azure api_key empty string",
        &|| azure(Some(""), Some(v), Some(az)),
        &[],
    );
    show(
        "azure api_version None",
        &|| azure(Some("az-key"), None, Some(az)),
        &[],
    );
    show(
        "azure api_version None, env version",
        &|| azure(Some("az-key"), None, Some(az)),
        &[("OPENAI_API_VERSION", "2023-05-15")],
    );
    show(
        "azure api_version empty string",
        &|| azure(Some("az-key"), Some(""), Some(az)),
        &[],
    );
    show(
        "azure endpoint None",
        &|| azure(Some("az-key"), Some(v), None),
        &[],
    );
    show(
        "azure endpoint None, env endpoint",
        &|| azure(Some("az-key"), Some(v), None),
        &[("AZURE_OPENAI_ENDPOINT", "https://env.openai.azure.com/")],
    );
    show(
        "azure endpoint None, env OPENAI_BASE_URL only",
        &|| azure(Some("az-key"), Some(v), None),
        &e_url,
    );
    show(
        "azure endpoint empty string",
        &|| azure(Some("az-key"), Some(v), Some("")),
        &[],
    );
    compare("p01_client_init", RECORDED_P01, true, &lines, no_projection);
}

// =====================================================================================================
// p02_chat_request.py

const RECORDED_P02: &str = r###"{"case": "max_tokens, no system prompt", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"Group these components.\"}],\"model\":\"claude-sonnet-4\",\"max_tokens\":32768}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "111", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/v1/chat/completions", "query": "", "sdk_headers": {"user-agent": "OpenAI/Python 2.29.0", "x-stainless-arch": "x64", "x-stainless-async": "false", "x-stainless-lang": "python", "x-stainless-os": "Linux", "x-stainless-package-version": "2.29.0", "x-stainless-read-timeout": "600", "x-stainless-retry-count": "0", "x-stainless-runtime": "CPython", "x-stainless-runtime-version": "3.12.13"}}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "max_completion_tokens, system prompt", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"system\",\"content\":\"You are a helpful assistant.\"},{\"role\":\"user\",\"content\":\"Group these components.\"}],\"model\":\"gpt-4o\",\"max_completion_tokens\":32768}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "172", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/v1/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "non-ascii, quotes, newlines and control chars in the prompt", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"system\",\"content\":\"sys\\r\\n\"},{\"role\":\"user\",\"content\":\"Tiếng Việt   \\\"q\\\" 'a' \\\\ /\\n\\ttab \\u0001 é 日本 😀 </script>\"}],\"model\":\"m\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "181", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/v1/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "base url with trailing slash", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"m\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "71", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/v1/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "base url without path", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"m\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "71", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "base url with a longer path", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"m\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "71", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/api/openai/v1/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "base url with a query", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"m\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "71", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/v1", "query": "tenant=a/chat/completions"}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "empty api key", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"m\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "content-length": "71", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/v1/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "org and project from env", "env": {"OPENAI_ORG_ID": "org-1", "OPENAI_PROJECT_ID": "proj-1"}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"m\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "71", "content-type": "application/json", "host": "<host>", "openai-organization": "org-1", "openai-project": "proj-1"}, "method": "POST", "path": "/v1/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "model name with slash and colon", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"anthropic/claude-3.5:beta\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "content-length": "95", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/v1/chat/completions", "query": ""}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "azure deployment", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"system\",\"content\":\"sys\"},{\"role\":\"user\",\"content\":\"Group these.\"}],\"model\":\"my-deploy\",\"max_tokens\":4096}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "api-key": "az-key", "authorization": "Bearer az-key", "connection": "keep-alive", "content-length": "127", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/openai/deployments/my-deploy/chat/completions", "query": "api-version=2024-12-01-preview"}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "azure endpoint with trailing slash", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"my-deploy\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "api-key": "az-key", "authorization": "Bearer az-key", "connection": "keep-alive", "content-length": "79", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/openai/deployments/my-deploy/chat/completions", "query": "api-version=2024-12-01-preview"}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "azure deployment name needing escapes", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"my deploy/v1?x\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "api-key": "az-key", "authorization": "Bearer az-key", "connection": "keep-alive", "content-length": "84", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/openai/deployments/my%20deploy/v1", "query": "api-version=2024-12-01-preview"}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "azure empty api key", "env": {}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"my-deploy\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "api-key": "", "connection": "keep-alive", "content-length": "79", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/openai/deployments/my-deploy/chat/completions", "query": "api-version=2024-12-01-preview"}], "result": {"content": "hello", "type": "ChatCompletion"}}
{"case": "azure AD token in env beside the key", "env": {"AZURE_OPENAI_AD_TOKEN": "ad-env"}, "requests": [{"body": "{\"messages\":[{\"role\":\"user\",\"content\":\"p\"}],\"model\":\"my-deploy\",\"max_tokens\":1}", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer ad-env", "connection": "keep-alive", "content-length": "79", "content-type": "application/json", "host": "<host>"}, "method": "POST", "path": "/openai/deployments/my-deploy/chat/completions", "query": "api-version=2024-12-01-preview"}], "result": {"content": "hello", "type": "ChatCompletion"}}"###;

/// The `headers` of p02 minus `accept-encoding` and `connection`, and no `sdk_headers` (see the top).
fn project_p02(v: &mut Value) {
    if let Some(Value::Array(reqs)) = v.get_mut("requests") {
        for r in reqs.iter_mut() {
            let r = r.as_object_mut().unwrap();
            r.remove("sdk_headers");
            if let Some(Value::Object(h)) = r.get_mut("headers") {
                h.remove("accept-encoding");
                h.remove("connection");
            }
        }
    }
}

/// p02's and p07's record of a request: the headers without the SDK's own ones, `host` hidden.
fn request_json(r: &Seen, sdk_too: bool) -> Value {
    let mut headers = Map::new();
    for (k, v) in &r.headers {
        if k.starts_with("x-stainless-") || (!sdk_too && k == "user-agent") {
            continue;
        }
        headers.insert(k.clone(), json!(v));
    }
    headers.insert("host".to_string(), json!("<host>"));
    json!({"method": r.method, "path": r.path, "query": r.query, "headers": headers,
           "body": String::from_utf8(r.body.clone()).unwrap()})
}

#[test]
fn p02_chat_request() {
    let _env = clean_env();
    let ok = json!({"id": "chatcmpl-1", "object": "chat.completion", "created": 1700000000, "model": "served-model",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 11, "completion_tokens": 2, "total_tokens": 13}});
    let ok = py_bytes(&ok);
    let srv = Server::start(Arc::new(move |_| answer(200, "application/json", &ok)));
    let url = srv.url.clone();
    let mut lines = Vec::new();
    let mut show = |case: &str,
                    make: &dyn Fn() -> Result<Client, OpenAIError>,
                    req: ChatRequest,
                    env: &[(&str, &str)]| {
        srv.take();
        let res = with_env(env, || match make().and_then(|c| c.chat(&req)) {
            Ok(r) => {
                let content = r.choices.as_ref().unwrap()[0]
                    .message
                    .as_ref()
                    .unwrap()
                    .content
                    .clone();
                json!({"type": "ChatCompletion", "content": content})
            }
            Err(e) => json!({"error": e.class_name(), "message": e.to_string()}),
        });
        let reqs: Vec<Value> = srv.take().iter().map(|r| request_json(r, false)).collect();
        lines.push(print(
            &json!({"case": case, "env": env_json(env), "requests": reqs, "result": res}),
            false,
        ));
    };
    let v1 = format!("{url}/v1");
    let o = |base: &str, key: &str| {
        let (base, key) = (base.to_string(), key.to_string());
        move || oai(Some(&base), Some(&key))
    };
    let group = "Group these components.";
    show(
        "max_tokens, no system prompt",
        &o(&v1, "sk-test"),
        ChatRequest::new("claude-sonnet-4", messages(group, None)).max_tokens(32768),
        &[],
    );
    show(
        "max_completion_tokens, system prompt",
        &o(&v1, "sk-test"),
        ChatRequest::new(
            "gpt-4o",
            messages(group, Some("You are a helpful assistant.")),
        )
        .max_completion_tokens(32768),
        &[],
    );
    show("non-ascii, quotes, newlines and control chars in the prompt", &o(&v1, "sk-test"),
        ChatRequest::new("m", messages("Ti\u{1ebf}ng Vi\u{1ec7}t \u{2028} \"q\" 'a' \\ /\n\ttab \x01\x7f \u{e9} \u{65e5}\u{672c} \u{1F600} </script>", Some("sys\r\n"))).max_tokens(1), &[]);
    let p1 = || ChatRequest::new("m", messages("p", None)).max_tokens(1);
    show(
        "base url with trailing slash",
        &o(&format!("{url}/v1/"), "sk-test"),
        p1(),
        &[],
    );
    show("base url without path", &o(&url, "sk-test"), p1(), &[]);
    show(
        "base url with a longer path",
        &o(&format!("{url}/api/openai/v1"), "sk-test"),
        p1(),
        &[],
    );
    show(
        "base url with a query",
        &o(&format!("{url}/v1?tenant=a"), "sk-test"),
        p1(),
        &[],
    );
    show("empty api key", &o(&v1, ""), p1(), &[]);
    show(
        "org and project from env",
        &o(&v1, "sk-test"),
        p1(),
        &[("OPENAI_ORG_ID", "org-1"), ("OPENAI_PROJECT_ID", "proj-1")],
    );
    show(
        "model name with slash and colon",
        &o(&v1, "sk-test"),
        ChatRequest::new("anthropic/claude-3.5:beta", messages("p", None)).max_tokens(1),
        &[],
    );

    let a = |endpoint: &str, key: &str| {
        let (endpoint, key) = (endpoint.to_string(), key.to_string());
        move || azure(Some(&key), Some("2024-12-01-preview"), Some(&endpoint))
    };
    let d1 = || ChatRequest::new("my-deploy", messages("p", None)).max_tokens(1);
    show(
        "azure deployment",
        &a(&url, "az-key"),
        ChatRequest::new("my-deploy", messages("Group these.", Some("sys"))).max_tokens(4096),
        &[],
    );
    show(
        "azure endpoint with trailing slash",
        &a(&format!("{url}/"), "az-key"),
        d1(),
        &[],
    );
    show(
        "azure deployment name needing escapes",
        &a(&url, "az-key"),
        ChatRequest::new("my deploy/v1?x", messages("p", None)).max_tokens(1),
        &[],
    );
    show("azure empty api key", &a(&url, ""), d1(), &[]);
    show(
        "azure AD token in env beside the key",
        &a(&url, "az-key"),
        d1(),
        &[("AZURE_OPENAI_AD_TOKEN", "ad-env")],
    );
    compare("p02_chat_request", RECORDED_P02, false, &lines, project_p02);
}

// =====================================================================================================
// p03_chat_response.py

const RECORDED_P03: &str = r###"{"case": "plain", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "content null, finish_reason length", "result": {"cached_tokens": 0, "choices_type": "list", "content": null, "finish_reason": "length", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "content key absent", "result": {"cached_tokens": 0, "choices_type": "list", "content": null, "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "content empty string", "result": {"cached_tokens": 0, "choices_type": "list", "content": "", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "content non-ascii", "result": {"cached_tokens": 0, "choices_type": "list", "content": "Tiếng Việt 日本 😀\n```mermaid\n```", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "content is a list of parts", "result": {"cached_tokens": 0, "choices_type": "list", "content": [{"text": "x", "type": "text"}], "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "finish_reason absent", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": null, "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "finish_reason null", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": null, "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "finish_reason unknown word", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "end_turn", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "index null on two choices", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [null, null], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "index absent", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [null], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "message absent", "result": {"cached_tokens": 0, "choices_type": "list", "error": "AttributeError", "indexes": [0], "message": "'NoneType' object has no attribute 'content'", "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "message null", "result": {"cached_tokens": 0, "choices_type": "list", "error": "AttributeError", "indexes": [0], "message": "'NoneType' object has no attribute 'content'", "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "choices empty", "result": {"cached_tokens": 0, "choices_type": "list", "error": "IndexError", "indexes": [], "message": "list index out of range", "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "choices null", "result": {"cached_tokens": 0, "choices_type": "NoneType", "error": "TypeError", "message": "'NoneType' object is not subscriptable", "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "choices absent", "result": {"cached_tokens": 0, "choices_type": "NoneType", "error": "TypeError", "message": "'NoneType' object is not subscriptable", "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "model absent", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": null, "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "usage absent", "result": {"choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage_type": "NoneType"}}
{"case": "usage null", "result": {"choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage_type": "NoneType"}}
{"case": "usage with cached tokens", "result": {"cached_tokens": 64, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 7, "prompt_tokens": 100, "total_tokens": 107}, "usage_model_dump": {"completion_tokens": 7, "completion_tokens_details": {"accepted_prediction_tokens": null, "audio_tokens": null, "reasoning_tokens": 3, "rejected_prediction_tokens": null}, "prompt_tokens": 100, "prompt_tokens_details": {"audio_tokens": 0, "cached_tokens": 64}, "total_tokens": 107}, "usage_type": "CompletionUsage"}}
{"case": "usage with proxy extras", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"cache_read_tokens": 50, "cache_write_tokens": 9, "completion_tokens": 7, "cost_usd": 0.0012, "input_tokens": 100, "output_tokens": 7, "prompt_tokens": 100, "total_tokens": 107}, "usage_model_dump": {"cache_creation_input_tokens": 9, "cache_read_input_tokens": 50, "cache_read_tokens": 50, "cache_write_tokens": 9, "completion_tokens": 7, "completion_tokens_details": null, "cost": 0.0012, "cost_usd": 0.0012, "input_tokens": 100, "output_tokens": 7, "prompt_tokens": 100, "prompt_tokens_details": null, "total_tokens": 107}, "usage_type": "CompletionUsage"}}
{"case": "usage with float and string counts", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": "2", "prompt_tokens": 11.0}, "usage_model_dump": {"completion_tokens": "2", "completion_tokens_details": null, "prompt_tokens": 11.0, "prompt_tokens_details": null, "total_tokens": null}, "usage_type": "CompletionUsage"}}
{"case": "usage prompt_tokens_details null", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 1, "total_tokens": 3}, "usage_model_dump": {"completion_tokens": 2, "completion_tokens_details": null, "prompt_tokens": 1, "prompt_tokens_details": null, "total_tokens": 3}, "usage_type": "CompletionUsage"}}
{"case": "usage is an empty object", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {}, "usage_model_dump": {"completion_tokens": null, "completion_tokens_details": null, "prompt_tokens": null, "prompt_tokens_details": null, "total_tokens": null}, "usage_type": "CompletionUsage"}}
{"case": "error object in a 200 body", "result": {"choices_type": "NoneType", "error": "TypeError", "message": "'NoneType' object is not subscriptable", "model": null, "type": "ChatCompletion", "usage_type": "NoneType"}}
{"case": "body is a JSON list", "result": {"error": "AttributeError", "message": "'list' object has no attribute 'choices'", "model": null, "type": "list", "usage_type": "NoneType"}}
{"case": "body is a JSON string", "result": {"error": "AttributeError", "message": "'str' object has no attribute 'choices'", "model": null, "type": "str", "usage_type": "NoneType"}}
{"case": "body is JSON null", "result": {"error": "AttributeError", "message": "'NoneType' object has no attribute 'choices'", "model": null, "type": "NoneType", "usage_type": "NoneType"}}
{"case": "body is not JSON, json content type", "result": {"error": "JSONDecodeError", "message": "Expecting value: line 1 column 1 (char 0)"}}
{"case": "body is JSON, text/plain content type", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "body is JSON, no content type", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "body is JSON, application/json; charset=utf-8", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "body is not JSON, text/html content type", "result": {"error": "AttributeError", "message": "'str' object has no attribute 'choices'", "model": null, "type": "str", "usage_type": "NoneType"}}
{"case": "empty body", "result": {"error": "JSONDecodeError", "message": "Expecting value: line 1 column 1 (char 0)"}}
{"case": "status 201", "result": {"cached_tokens": 0, "choices_type": "list", "content": "hello", "finish_reason": "stop", "indexes": [0], "model": "served-model", "type": "ChatCompletion", "usage": {"completion_tokens": 2, "prompt_tokens": 11, "total_tokens": 13}, "usage_type": "CompletionUsage"}}
{"case": "status 204 with empty body", "result": {"error": "JSONDecodeError", "message": "Expecting value: line 1 column 1 (char 0)"}}"###;

const USAGE_KEYS: [&str; 9] = [
    "input_tokens",
    "output_tokens",
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "requests",
    "cost_usd",
];

/// The probe's `read(r, res, dump)` on a facade answer, in the same order; an `Err` is the error at the
/// read that fails.
fn read_completion(
    r: &ChatCompletion,
    res: &mut Map<String, Value>,
    dump: bool,
) -> Result<(), (String, String)> {
    res.insert("type".into(), json!("ChatCompletion"));
    res.insert(
        "usage_type".into(),
        json!(if r.usage.is_some() {
            "CompletionUsage"
        } else {
            "NoneType"
        }),
    );
    if let Some(usage) = &r.usage {
        let mut kept = Map::new();
        for k in USAGE_KEYS {
            if let Some(v) = usage.attr(k).filter(|v| !v.is_null()) {
                kept.insert(k.to_string(), v.clone());
            }
        }
        res.insert("usage".into(), Value::Object(kept));
        // getattr(getattr(usage, "prompt_tokens_details", None), "cached_tokens", 0)
        let cached = match usage.attr("prompt_tokens_details") {
            Some(Value::Object(det)) => det.get("cached_tokens").cloned().unwrap_or(json!(0)),
            _ => json!(0),
        };
        res.insert("cached_tokens".into(), cached);
        if dump {
            res.insert("usage_model_dump".into(), Value::Object(usage.model_dump()));
        }
    }
    res.insert("model".into(), r.model.clone().unwrap_or(Value::Null));
    res.insert(
        "choices_type".into(),
        json!(if r.choices.is_some() {
            "list"
        } else {
            "NoneType"
        }),
    );
    let Some(choices) = &r.choices else {
        return Err((
            "TypeError".into(),
            "'NoneType' object is not subscriptable".into(),
        ));
    };
    res.insert(
        "indexes".into(),
        Value::Array(
            choices
                .iter()
                .map(|c| c.index.clone().unwrap_or(Value::Null))
                .collect(),
        ),
    );
    let Some(choice) = choices.first() else {
        return Err(("IndexError".into(), "list index out of range".into()));
    };
    let Some(message) = &choice.message else {
        return Err((
            "AttributeError".into(),
            "'NoneType' object has no attribute 'content'".into(),
        ));
    };
    res.insert(
        "content".into(),
        message.content.clone().unwrap_or(Value::Null),
    );
    res.insert(
        "finish_reason".into(),
        choice.finish_reason.clone().unwrap_or(Value::Null),
    );
    Ok(())
}

/// A test server whose next answer is set per case.
fn settable_server() -> (Server, Arc<Mutex<(u16, String, Vec<u8>)>>) {
    let next = Arc::new(Mutex::new((
        200u16,
        "application/json".to_string(),
        Vec::new(),
    )));
    let n2 = next.clone();
    let srv = Server::start(Arc::new(move |_| {
        let (status, ctype, body) = n2.lock().unwrap().clone();
        answer(status, &ctype, &body)
    }));
    (srv, next)
}

#[test]
fn p03_chat_response() {
    let _env = clean_env();
    let (srv, next) = settable_server();
    let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", srv.url)))
        .unwrap()
        .with_max_retries(0);
    let mut lines = Vec::new();
    let mut show = |case: &str, body: &[u8], ctype: &str, status: u16| {
        *next.lock().unwrap() = (status, ctype.to_string(), body.to_vec());
        let mut res = Map::new();
        match client.chat_completions_create(&plain_request(5)) {
            Ok(r) => {
                if let Err((error, message)) =
                    read_completion(&r, &mut res, case.starts_with("usage"))
                {
                    res.insert("error".into(), json!(error));
                    res.insert("message".into(), json!(message));
                }
            }
            Err(OpenAIError::WrongBodyType {
                python_type,
                attribute,
            }) => {
                // Python returns the value; `read` gets as far as `r.choices`.
                res.insert("type".into(), json!(python_type));
                res.insert("usage_type".into(), json!("NoneType"));
                res.insert("model".into(), Value::Null);
                res.insert("error".into(), json!("AttributeError"));
                res.insert(
                    "message".into(),
                    json!(format!(
                        "'{python_type}' object has no attribute '{attribute}'"
                    )),
                );
            }
            Err(e) => {
                res.insert("error".into(), json!(e.class_name()));
                res.insert("message".into(), json!(e.to_string()));
            }
        }
        srv.take();
        lines.push(print(&json!({"case": case, "result": res}), false));
    };
    let j = "application/json";
    let base = json!({"id": "chatcmpl-1", "object": "chat.completion", "created": 1700000000, "model": "served-model",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 11, "completion_tokens": 2, "total_tokens": 13}});
    // body(**over) / choice(**over): `None` as the value removes the key ("<absent>").
    let over = |b: &Value, changes: Vec<(&str, Option<Value>)>| -> Value {
        let mut m = b.as_object().unwrap().clone();
        for (k, v) in changes {
            match v {
                Some(v) => {
                    m.insert(k.to_string(), v);
                }
                None => {
                    m.shift_remove(k);
                }
            }
        }
        Value::Object(m)
    };
    let choice0 = json!({"index": 0, "message": {"role": "assistant", "content": "hello"}, "finish_reason": "stop"});
    let body = |changes: Vec<(&str, Option<Value>)>| py_bytes(&over(&base, changes));
    let choice = |changes: Vec<(&str, Option<Value>)>| over(&choice0, changes);
    let with_choices = |cs: Vec<Value>| body(vec![("choices", Some(Value::Array(cs)))]);
    let msg = |content: Option<Value>| {
        let mut m = json!({"role": "assistant"});
        if let Some(c) = content {
            m["content"] = c;
        }
        m
    };

    show("plain", &body(vec![]), j, 200);
    show(
        "content null, finish_reason length",
        &with_choices(vec![choice(vec![
            ("message", Some(msg(Some(Value::Null)))),
            ("finish_reason", Some(json!("length"))),
        ])]),
        j,
        200,
    );
    show(
        "content key absent",
        &with_choices(vec![choice(vec![("message", Some(msg(None)))])]),
        j,
        200,
    );
    show(
        "content empty string",
        &with_choices(vec![choice(vec![("message", Some(msg(Some(json!("")))))])]),
        j,
        200,
    );
    show(
        "content non-ascii",
        &with_choices(vec![choice(vec![(
            "message",
            Some(msg(Some(json!(
                "Ti\u{1ebf}ng Vi\u{1ec7}t \u{65e5}\u{672c} \u{1f600}\n```mermaid\n```"
            )))),
        )])]),
        j,
        200,
    );
    show(
        "content is a list of parts",
        &with_choices(vec![choice(vec![(
            "message",
            Some(msg(Some(json!([{"type": "text", "text": "x"}])))),
        )])]),
        j,
        200,
    );
    show(
        "finish_reason absent",
        &with_choices(vec![choice(vec![("finish_reason", None)])]),
        j,
        200,
    );
    show(
        "finish_reason null",
        &with_choices(vec![choice(vec![("finish_reason", Some(Value::Null))])]),
        j,
        200,
    );
    show(
        "finish_reason unknown word",
        &with_choices(vec![choice(vec![(
            "finish_reason",
            Some(json!("end_turn")),
        )])]),
        j,
        200,
    );
    show(
        "index null on two choices",
        &with_choices(vec![
            choice(vec![("index", Some(Value::Null))]),
            choice(vec![
                ("index", Some(Value::Null)),
                ("message", Some(msg(Some(json!("second"))))),
            ]),
        ]),
        j,
        200,
    );
    show(
        "index absent",
        &with_choices(vec![choice(vec![("index", None)])]),
        j,
        200,
    );
    show(
        "message absent",
        &with_choices(vec![choice(vec![("message", None)])]),
        j,
        200,
    );
    show(
        "message null",
        &with_choices(vec![choice(vec![("message", Some(Value::Null))])]),
        j,
        200,
    );
    show("choices empty", &with_choices(vec![]), j, 200);
    show(
        "choices null",
        &body(vec![("choices", Some(Value::Null))]),
        j,
        200,
    );
    show("choices absent", &body(vec![("choices", None)]), j, 200);
    show("model absent", &body(vec![("model", None)]), j, 200);
    show("usage absent", &body(vec![("usage", None)]), j, 200);
    show(
        "usage null",
        &body(vec![("usage", Some(Value::Null))]),
        j,
        200,
    );
    show(
        "usage with cached tokens",
        &body(vec![(
            "usage",
            Some(
                json!({"prompt_tokens": 100, "completion_tokens": 7, "total_tokens": 107,
        "prompt_tokens_details": {"cached_tokens": 64, "audio_tokens": 0}, "completion_tokens_details": {"reasoning_tokens": 3}}),
            ),
        )]),
        j,
        200,
    );
    show(
        "usage with proxy extras",
        &body(vec![(
            "usage",
            Some(
                json!({"prompt_tokens": 100, "completion_tokens": 7, "total_tokens": 107,
        "cache_read_input_tokens": 50, "cache_creation_input_tokens": 9, "cache_read_tokens": 50, "cache_write_tokens": 9,
        "cost": 0.0012, "cost_usd": 0.0012, "input_tokens": 100, "output_tokens": 7}),
            ),
        )]),
        j,
        200,
    );
    show(
        "usage with float and string counts",
        &body(vec![(
            "usage",
            Some(json!({"prompt_tokens": 11.0, "completion_tokens": "2", "total_tokens": null})),
        )]),
        j,
        200,
    );
    show(
        "usage prompt_tokens_details null",
        &body(vec![(
            "usage",
            Some(
                json!({"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3, "prompt_tokens_details": null}),
            ),
        )]),
        j,
        200,
    );
    show(
        "usage is an empty object",
        &body(vec![("usage", Some(json!({})))]),
        j,
        200,
    );
    show(
        "error object in a 200 body",
        &py_bytes(&json!({"error": {"message": "upstream failed", "code": 502}})),
        j,
        200,
    );
    show("body is a JSON list", &py_bytes(&json!([1, 2])), j, 200);
    show(
        "body is a JSON string",
        &py_bytes(&json!("just text")),
        j,
        200,
    );
    show("body is JSON null", &py_bytes(&Value::Null), j, 200);
    show(
        "body is not JSON, json content type",
        b"<html>bad gateway</html>",
        j,
        200,
    );
    show(
        "body is JSON, text/plain content type",
        &body(vec![]),
        "text/plain",
        200,
    );
    show("body is JSON, no content type", &body(vec![]), "", 200);
    show(
        "body is JSON, application/json; charset=utf-8",
        &body(vec![]),
        "application/json; charset=utf-8",
        200,
    );
    show(
        "body is not JSON, text/html content type",
        b"<html>login</html>",
        "text/html",
        200,
    );
    show("empty body", b"", j, 200);
    show("status 201", &body(vec![]), j, 201);
    show("status 204 with empty body", b"", j, 204);
    compare(
        "p03_chat_response",
        RECORDED_P03,
        false,
        &lines,
        no_projection,
    );
}

// =====================================================================================================
// p04_errors.py

const RECORDED_P04: &str = r###"{"case": "openai unsupported max_tokens", "result": {"body": {"code": "unsupported_parameter", "message": "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.", "param": "max_tokens", "type": "invalid_request_error"}, "code": "unsupported_parameter", "error": "BadRequestError", "is_BadRequestError": true, "param": "max_tokens", "status_code": 400, "str": "Error code: 400 - {'error': {'message': \"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.\", 'type': 'invalid_request_error', 'param': 'max_tokens', 'code': 'unsupported_parameter'}}", "type": "invalid_request_error", "unsupported(max_completion_tokens)": true, "unsupported(max_tokens)": true}, "sent_body": "{\"error\": {\"message\": \"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.\", \"type\": \"invalid_request_error\", \"param\": \"max_tokens\", \"code\": \"unsupported_parameter\"}}", "status": 400}
{"case": "structured only, message says nothing", "result": {"body": {"code": "unsupported_parameter", "message": "bad param", "param": "max_tokens", "type": "invalid_request_error"}, "code": "unsupported_parameter", "error": "BadRequestError", "is_BadRequestError": true, "param": "max_tokens", "status_code": 400, "str": "Error code: 400 - {'error': {'message': 'bad param', 'type': 'invalid_request_error', 'param': 'max_tokens', 'code': 'unsupported_parameter'}}", "type": "invalid_request_error", "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": {\"message\": \"bad param\", \"type\": \"invalid_request_error\", \"param\": \"max_tokens\", \"code\": \"unsupported_parameter\"}}", "status": 400}
{"case": "error wrapped twice", "result": {"body": {"error": {"code": "unsupported_parameter", "message": "bad param", "param": "max_completion_tokens"}}, "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - {'error': {'error': {'message': 'bad param', 'param': 'max_completion_tokens', 'code': 'unsupported_parameter'}}}", "type": null, "unsupported(max_completion_tokens)": true, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": {\"error\": {\"message\": \"bad param\", \"param\": \"max_completion_tokens\", \"code\": \"unsupported_parameter\"}}}", "status": 400}
{"case": "flat body, no error key", "result": {"body": {"code": "unsupported_parameter", "message": "bad param", "param": "max_tokens"}, "code": "unsupported_parameter", "error": "BadRequestError", "is_BadRequestError": true, "param": "max_tokens", "status_code": 400, "str": "Error code: 400 - {'message': 'bad param', 'param': 'max_tokens', 'code': 'unsupported_parameter'}", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"message\": \"bad param\", \"param\": \"max_tokens\", \"code\": \"unsupported_parameter\"}", "status": 400}
{"case": "proxy message only", "result": {"body": {"code": 400, "message": "litellm.BadRequestError: Unsupported parameter: max_completion_tokens"}, "code": 400, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - {'error': {'message': 'litellm.BadRequestError: Unsupported parameter: max_completion_tokens', 'code': 400}}", "type": null, "unsupported(max_completion_tokens)": true, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": {\"message\": \"litellm.BadRequestError: Unsupported parameter: max_completion_tokens\", \"code\": 400}}", "status": 400}
{"case": "error is a string", "result": {"body": "Unsupported parameter max_tokens", "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - {'error': 'Unsupported parameter max_tokens'}", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": true}, "sent_body": "{\"error\": \"Unsupported parameter max_tokens\"}", "status": 400}
{"case": "error is null", "result": {"body": null, "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - {'error': None, 'detail': 'x'}", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": null, \"detail\": \"x\"}", "status": 400}
{"case": "plain text body", "result": {"body": "Unsupported Parameter: max_tokens", "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Unsupported Parameter: max_tokens", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": true}, "sent_body": "Unsupported Parameter: max_tokens\n", "status": 400}
{"case": "empty body", "result": {"body": "", "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "", "status": 400}
{"case": "whitespace body", "result": {"body": "", "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "  \n", "status": 400}
{"case": "body is a JSON list", "result": {"body": [{"error": "x"}], "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - [{'error': 'x'}]", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "[{\"error\": \"x\"}]", "status": 400}
{"case": "body is a JSON string", "result": {"body": "nope", "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - nope", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "\"nope\"", "status": 400}
{"case": "body is a JSON number", "result": {"body": 12, "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - 12", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "12", "status": 400}
{"case": "html body", "result": {"body": "<html><body>Bad Request</body></html>", "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "<html><body>Bad Request</body></html>", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "<html><body>Bad Request</body></html>", "status": 400}
{"case": "repr: quotes and escapes", "result": {"body": {"a": "it's", "b": "say \"hi\"", "c": "line\nbreak\ttab\\slash", "d": "Tiếng Việt 日本 😀", "e": "ctl \u0001       ﻿", "f": "", "message": "it's \"quoted\""}, "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - {'error': {'message': 'it\\'s \"quoted\"', 'a': \"it's\", 'b': 'say \"hi\"', 'c': 'line\\nbreak\\ttab\\\\slash', 'd': 'Tiếng Việt 日本 😀', 'e': 'ctl \\x01 \\x7f \\x80 \\xa0 \\u2028 \\ufeff', 'f': ''}}", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": {\"message\": \"it's \\\"quoted\\\"\", \"a\": \"it's\", \"b\": \"say \\\"hi\\\"\", \"c\": \"line\\nbreak\\ttab\\\\slash\", \"d\": \"Tiếng Việt 日本 😀\", \"e\": \"ctl \\u0001       ﻿\", \"f\": \"\"}}", "status": 400}
{"case": "repr: numbers, bools, null, nesting", "result": {"body": {"code": 400, "f": 1.0, "g": 0.1, "h": 1e+22, "i": 1e-07, "j": 12345678901234567890, "k": -0.0, "l": [], "m": {}, "message": null, "n": [1, "a", null, {"x": [true]}], "ok": false, "yes": true}, "code": 400, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - {'error': {'message': None, 'code': 400, 'ok': False, 'yes': True, 'f': 1.0, 'g': 0.1, 'h': 1e+22, 'i': 1e-07, 'j': 12345678901234567890, 'k': -0.0, 'l': [], 'm': {}, 'n': [1, 'a', None, {'x': [True]}]}}", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": {\"message\": null, \"code\": 400, \"ok\": false, \"yes\": true, \"f\": 1.0, \"g\": 0.1, \"h\": 1e+22, \"i\": 1e-07, \"j\": 12345678901234567890, \"k\": -0.0, \"l\": [], \"m\": {}, \"n\": [1, \"a\", null, {\"x\": [true]}]}}", "status": 400}
{"case": "repr: key order kept as sent", "result": {"body": {"code": "c", "message": "m", "param": "p", "type": "t"}, "code": "c", "error": "BadRequestError", "is_BadRequestError": true, "param": "p", "status_code": 400, "str": "Error code: 400 - {'z': 1, 'a': 2, 'error': {'param': 'p', 'message': 'm', 'code': 'c', 'type': 't'}}", "type": "t", "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"z\": 1, \"a\": 2, \"error\": {\"param\": \"p\", \"message\": \"m\", \"code\": \"c\", \"type\": \"t\"}}", "status": 400}
{"case": "repr: duplicate keys", "result": {"body": {"message": "second"}, "code": null, "error": "BadRequestError", "is_BadRequestError": true, "param": null, "status_code": 400, "str": "Error code: 400 - {'error': {'message': 'second'}}", "type": null, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": {\"message\": \"first\"}, \"error\": {\"message\": \"second\"}}", "status": 400}
{"case": "code is a number, param is a list", "result": {"body": {"code": 1234, "message": "m", "param": ["a"], "type": {"t": 1}}, "code": 1234, "error": "BadRequestError", "is_BadRequestError": true, "param": ["a"], "status_code": 400, "str": "Error code: 400 - {'error': {'message': 'm', 'code': 1234, 'param': ['a'], 'type': {'t': 1}}}", "type": {"t": 1}, "unsupported(max_completion_tokens)": false, "unsupported(max_tokens)": false}, "sent_body": "{\"error\": {\"message\": \"m\", \"code\": 1234, \"param\": [\"a\"], \"type\": {\"t\": 1}}}", "status": 400}"###;

/// No `code`, `param`, `type` (see the top).
fn project_p04(v: &mut Value) {
    if let Some(Value::Object(r)) = v.get_mut("result") {
        r.remove("code");
        r.remove("param");
        r.remove("type");
    }
}

/// Python's truth of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `llm_services._is_unsupported_token_param_error`, copied.
fn is_unsupported(err: &OpenAIError, param: &str) -> bool {
    let empty = Value::Object(Map::new());
    let body = err.body().filter(|b| truthy(b)).unwrap_or(&empty);
    if let Value::Object(body) = body {
        let error = body.get("error").filter(|e| truthy(e)).unwrap_or(&empty);
        if let Value::Object(error) = error {
            if error.get("param") == Some(&json!(param))
                && error.get("code") == Some(&json!("unsupported_parameter"))
            {
                return true;
            }
        }
    }
    let msg = err.to_string().to_lowercase();
    msg.contains("unsupported parameter") && msg.contains(param)
}

/// The cases of p04 and p05 send the recorded `sent_body` (the bytes the probe's `json.dumps` wrote).
fn error_lines(
    recorded: &str,
    cases: &[(&str, u16, &str)],
    result: fn(&OpenAIError) -> Value,
) -> Vec<String> {
    let recorded = recorded_values(recorded);
    let (srv, next) = settable_server();
    let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", srv.url)))
        .unwrap()
        .with_max_retries(0);
    let mut lines = Vec::new();
    for (i, (case, status, ctype)) in cases.iter().enumerate() {
        let sent = recorded
            .get(i)
            .and_then(|r| r["sent_body"].as_str())
            .unwrap_or("")
            .to_string();
        *next.lock().unwrap() = (*status, ctype.to_string(), sent.clone().into_bytes());
        let res = match client.chat_completions_create(&plain_request(5)) {
            Ok(_) => json!({"error": null}),
            Err(e) => result(&e),
        };
        srv.take();
        lines.push(print(
            &json!({"case": case, "status": status, "sent_body": sent, "result": res}),
            false,
        ));
    }
    lines
}

#[test]
fn p04_errors() {
    let _env = clean_env();
    let j = "application/json";
    let cases = [
        ("openai unsupported max_tokens", 400, j),
        ("structured only, message says nothing", 400, j),
        ("error wrapped twice", 400, j),
        ("flat body, no error key", 400, j),
        ("proxy message only", 400, j),
        ("error is a string", 400, j),
        ("error is null", 400, j),
        ("plain text body", 400, "text/plain"),
        ("empty body", 400, j),
        ("whitespace body", 400, j),
        ("body is a JSON list", 400, j),
        ("body is a JSON string", 400, j),
        ("body is a JSON number", 400, j),
        ("html body", 400, "text/html"),
        ("repr: quotes and escapes", 400, j),
        ("repr: numbers, bools, null, nesting", 400, j),
        ("repr: key order kept as sent", 400, j),
        ("repr: duplicate keys", 400, j),
        ("code is a number, param is a list", 400, j),
    ];
    let lines = error_lines(RECORDED_P04, &cases, |e| match e.status_code() {
        Some(status) => {
            json!({"error": e.class_name(), "is_BadRequestError": e.is_bad_request(), "str": e.to_string(),
            "status_code": status, "body": e.body().cloned(),
            "unsupported(max_tokens)": is_unsupported(e, "max_tokens"),
            "unsupported(max_completion_tokens)": is_unsupported(e, "max_completion_tokens")})
        }
        None => json!({"error": e.class_name(), "str": e.to_string()}),
    });
    compare("p04_errors", RECORDED_P04, false, &lines, project_p04);
}

// =====================================================================================================
// p05_error_status.py

const RECORDED_P05: &str = r###"{"case": "status 400", "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 400", "type": "t"}, "error": "BadRequestError", "is_BadRequestError": true, "status_code": 400, "str": "Error code: 400 - {'error': {'message': 'msg 400', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 400\", \"type\": \"t\", \"code\": \"c\"}}", "status": 400}
{"case": "status 401", "result": {"bases": ["AuthenticationError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 401", "type": "t"}, "error": "AuthenticationError", "is_BadRequestError": false, "status_code": 401, "str": "Error code: 401 - {'error': {'message': 'msg 401', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 401\", \"type\": \"t\", \"code\": \"c\"}}", "status": 401}
{"case": "status 403", "result": {"bases": ["PermissionDeniedError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 403", "type": "t"}, "error": "PermissionDeniedError", "is_BadRequestError": false, "status_code": 403, "str": "Error code: 403 - {'error': {'message': 'msg 403', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 403\", \"type\": \"t\", \"code\": \"c\"}}", "status": 403}
{"case": "status 404", "result": {"bases": ["NotFoundError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 404", "type": "t"}, "error": "NotFoundError", "is_BadRequestError": false, "status_code": 404, "str": "Error code: 404 - {'error': {'message': 'msg 404', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 404\", \"type\": \"t\", \"code\": \"c\"}}", "status": 404}
{"case": "status 405", "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 405", "type": "t"}, "error": "APIStatusError", "is_BadRequestError": false, "status_code": 405, "str": "Error code: 405 - {'error': {'message': 'msg 405', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 405\", \"type\": \"t\", \"code\": \"c\"}}", "status": 405}
{"case": "status 408", "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 408", "type": "t"}, "error": "APIStatusError", "is_BadRequestError": false, "status_code": 408, "str": "Error code: 408 - {'error': {'message': 'msg 408', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 408\", \"type\": \"t\", \"code\": \"c\"}}", "status": 408}
{"case": "status 409", "result": {"bases": ["ConflictError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 409", "type": "t"}, "error": "ConflictError", "is_BadRequestError": false, "status_code": 409, "str": "Error code: 409 - {'error': {'message': 'msg 409', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 409\", \"type\": \"t\", \"code\": \"c\"}}", "status": 409}
{"case": "status 413", "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 413", "type": "t"}, "error": "APIStatusError", "is_BadRequestError": false, "status_code": 413, "str": "Error code: 413 - {'error': {'message': 'msg 413', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 413\", \"type\": \"t\", \"code\": \"c\"}}", "status": 413}
{"case": "status 418", "result": {"bases": ["APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 418", "type": "t"}, "error": "APIStatusError", "is_BadRequestError": false, "status_code": 418, "str": "Error code: 418 - {'error': {'message': 'msg 418', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 418\", \"type\": \"t\", \"code\": \"c\"}}", "status": 418}
{"case": "status 422", "result": {"bases": ["UnprocessableEntityError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 422", "type": "t"}, "error": "UnprocessableEntityError", "is_BadRequestError": false, "status_code": 422, "str": "Error code: 422 - {'error': {'message': 'msg 422', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 422\", \"type\": \"t\", \"code\": \"c\"}}", "status": 422}
{"case": "status 429", "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 429", "type": "t"}, "error": "RateLimitError", "is_BadRequestError": false, "status_code": 429, "str": "Error code: 429 - {'error': {'message': 'msg 429', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 429\", \"type\": \"t\", \"code\": \"c\"}}", "status": 429}
{"case": "status 500", "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 500", "type": "t"}, "error": "InternalServerError", "is_BadRequestError": false, "status_code": 500, "str": "Error code: 500 - {'error': {'message': 'msg 500', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 500\", \"type\": \"t\", \"code\": \"c\"}}", "status": 500}
{"case": "status 502", "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 502", "type": "t"}, "error": "InternalServerError", "is_BadRequestError": false, "status_code": 502, "str": "Error code: 502 - {'error': {'message': 'msg 502', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 502\", \"type\": \"t\", \"code\": \"c\"}}", "status": 502}
{"case": "status 503", "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 503", "type": "t"}, "error": "InternalServerError", "is_BadRequestError": false, "status_code": 503, "str": "Error code: 503 - {'error': {'message': 'msg 503', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 503\", \"type\": \"t\", \"code\": \"c\"}}", "status": 503}
{"case": "status 529", "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "c", "message": "msg 529", "type": "t"}, "error": "InternalServerError", "is_BadRequestError": false, "status_code": 529, "str": "Error code: 529 - {'error': {'message': 'msg 529', 'type': 't', 'code': 'c'}}"}, "sent_body": "{\"error\": {\"message\": \"msg 529\", \"type\": \"t\", \"code\": \"c\"}}", "status": 529}
{"case": "status 401 openai shape", "result": {"bases": ["AuthenticationError", "APIStatusError", "APIError", "OpenAIError"], "body": {"code": "invalid_api_key", "message": "Incorrect API key provided: sk-test. You can find your API key at https://platform.openai.com/account/api-keys.", "param": null, "type": "invalid_request_error"}, "error": "AuthenticationError", "is_BadRequestError": false, "status_code": 401, "str": "Error code: 401 - {'error': {'message': 'Incorrect API key provided: sk-test. You can find your API key at https://platform.openai.com/account/api-keys.', 'type': 'invalid_request_error', 'param': None, 'code': 'invalid_api_key'}}"}, "sent_body": "{\"error\": {\"message\": \"Incorrect API key provided: sk-test. You can find your API key at https://platform.openai.com/account/api-keys.\", \"type\": \"invalid_request_error\", \"param\": null, \"code\": \"invalid_api_key\"}}", "status": 401}
{"case": "status 404 html", "result": {"bases": ["NotFoundError", "APIStatusError", "APIError", "OpenAIError"], "body": "<html>404 page not found</html>", "error": "NotFoundError", "is_BadRequestError": false, "status_code": 404, "str": "<html>404 page not found</html>"}, "sent_body": "<html>404 page not found</html>", "status": 404}
{"case": "status 502 empty", "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "OpenAIError"], "body": "", "error": "InternalServerError", "is_BadRequestError": false, "status_code": 502, "str": "Error code: 502"}, "sent_body": "", "status": 502}"###;

#[test]
fn p05_error_status() {
    let _env = clean_env();
    let j = "application/json";
    let names: Vec<String> = [
        400, 401, 403, 404, 405, 408, 409, 413, 418, 422, 429, 500, 502, 503, 529,
    ]
    .iter()
    .map(|s| format!("status {s}"))
    .collect();
    let mut cases: Vec<(&str, u16, &str)> = names
        .iter()
        .map(|n| (n.as_str(), n[7..].parse().unwrap(), j))
        .collect();
    cases.push(("status 401 openai shape", 401, j));
    cases.push(("status 404 html", 404, "text/html"));
    cases.push(("status 502 empty", 502, j));
    let lines = error_lines(RECORDED_P05, &cases, |e| match e.status_code() {
        Some(status) => json!({"error": e.class_name(), "bases": bases(e.class_name()),
            "is_BadRequestError": e.is_bad_request(), "str": e.to_string(), "status_code": status, "body": e.body().cloned()}),
        None => {
            json!({"error": e.class_name(), "bases": bases(e.class_name()), "str": e.to_string()})
        }
    });
    compare(
        "p05_error_status",
        RECORDED_P05,
        false,
        &lines,
        no_projection,
    );
}

// =====================================================================================================
// p06_retries.py

const RECORDED_P06: &str = r###"{"case": "always 400", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"error": "BadRequestError", "str": "Error code: 400 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 400}], "sleeps": [], "sleeps_min": []}
{"case": "always 401", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"error": "AuthenticationError", "str": "Error code: 401 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 401}], "sleeps": [], "sleeps_min": []}
{"case": "always 403", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"error": "PermissionDeniedError", "str": "Error code: 403 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 403}], "sleeps": [], "sleeps_min": []}
{"case": "always 404", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"error": "NotFoundError", "str": "Error code: 404 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 404}], "sleeps": [], "sleeps_min": []}
{"case": "always 408", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "APIStatusError", "str": "Error code: 408 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 408}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "always 409", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "ConflictError", "str": "Error code: 409 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 409}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "always 422", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"error": "UnprocessableEntityError", "str": "Error code: 422 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 422}], "sleeps": [], "sleeps_min": []}
{"case": "always 429", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "always 500", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "InternalServerError", "str": "Error code: 500 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 500}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "always 502", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "InternalServerError", "str": "Error code: 502 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 502}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "always 503", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "InternalServerError", "str": "Error code: 503 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 503}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "always 504", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "InternalServerError", "str": "Error code: 504 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 504}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "429 then 200", "requests": {"n": 2, "retry_count_headers": ["0", "1"], "same_request_each_time": true}, "result": {"content": "hello"}, "script": [{"headers": {}, "status": 429}, {"headers": {}, "status": 200}], "sleeps": [0.5], "sleeps_min": [0.375]}
{"case": "500, 500, then 200", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"content": "hello"}, "script": [{"headers": {}, "status": 500}, {"headers": {}, "status": 500}, {"headers": {}, "status": 200}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "500, 500, 500, then 200 (one too many)", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "InternalServerError", "str": "Error code: 500 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {}, "status": 500}, {"headers": {}, "status": 500}, {"headers": {}, "status": 500}, {"headers": {}, "status": 200}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "429 with x-should-retry: false", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"x-should-retry": "false"}, "status": 429}], "sleeps": [], "sleeps_min": []}
{"case": "400 with x-should-retry: true", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "BadRequestError", "str": "Error code: 400 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"x-should-retry": "true"}, "status": 400}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "429 with retry-after: 2", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "2"}, "status": 429}], "sleeps": [2.0, 2.0], "sleeps_min": [2.0, 2.0]}
{"case": "429 with retry-after: 1.5", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "1.5"}, "status": 429}], "sleeps": [1.5, 1.5], "sleeps_min": [1.5, 1.5]}
{"case": "429 with retry-after: 60", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "60"}, "status": 429}], "sleeps": [60.0, 60.0], "sleeps_min": [60.0, 60.0]}
{"case": "429 with retry-after: 61", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "61"}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "429 with retry-after: 0", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "0"}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "429 with retry-after: soon", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "soon"}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "429 with retry-after-ms: 250", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after-ms": "250"}, "status": 429}], "sleeps": [0.25, 0.25], "sleeps_min": [0.25, 0.25]}
{"case": "429 with retry-after-ms: 250 and retry-after: 9", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "9", "retry-after-ms": "250"}, "status": 429}], "sleeps": [0.25, 0.25], "sleeps_min": [0.25, 0.25]}
{"case": "429 with retry-after-ms: x and retry-after: 3", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "RateLimitError", "str": "Error code: 429 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "3", "retry-after-ms": "x"}, "status": 429}], "sleeps": [3.0, 3.0], "sleeps_min": [3.0, 3.0]}
{"case": "503 with retry-after: 4", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"error": "InternalServerError", "str": "Error code: 503 - {'error': {'message': 'no', 'type': 't', 'code': 'c'}}"}, "script": [{"headers": {"retry-after": "4"}, "status": 503}], "sleeps": [4.0, 4.0], "sleeps_min": [4.0, 4.0]}
{"case": "connection dropped with no answer", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["APIConnectionError", "APIError", "OpenAIError"], "error": "APIConnectionError", "str": "Connection error."}, "script": ["close"], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "dropped once, then 200", "requests": {"n": 2, "retry_count_headers": ["0", "1"], "same_request_each_time": true}, "result": {"content": "hello"}, "script": ["close", {"headers": {}, "status": 200}], "sleeps": [0.5], "sleeps_min": [0.375]}
{"case": "nothing listens on the port", "requests": {"n": 0, "retry_count_headers": [], "same_request_each_time": true}, "result": {"bases": ["APIConnectionError", "APIError", "OpenAIError"], "error": "APIConnectionError", "str": "Connection error."}, "script": [{"headers": {}, "status": 200}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}
{"case": "answer comes after the read timeout", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "OpenAIError"], "error": "APITimeoutError", "str": "Request timed out."}, "script": ["hang"], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"###;

/// No `retry_count_headers` (see the top).
fn project_p06(v: &mut Value) {
    if let Some(Value::Object(r)) = v.get_mut("requests") {
        r.remove("retry_count_headers");
    }
}

/// One step of the server's script.
#[derive(Clone)]
enum Step {
    St(u16, Vec<(&'static str, &'static str)>),
    Close,
    Hang,
}

fn st(status: u16, headers: &[(&'static str, &'static str)]) -> Step {
    Step::St(status, headers.to_vec())
}

#[test]
fn p06_retries() {
    let _env = clean_env();
    let ok = py_bytes(
        &json!({"id": "c", "object": "chat.completion", "created": 1, "model": "m", "choices": [
        {"index": 0, "message": {"role": "assistant", "content": "hello"}, "finish_reason": "stop"}]}),
    );
    let err = py_bytes(&json!({"error": {"message": "no", "type": "t", "code": "c"}}));
    let script: Arc<Mutex<VecDeque<Step>>> = Arc::new(Mutex::new(VecDeque::new()));
    let s2 = script.clone();
    let srv = Server::start(Arc::new(move |_| {
        let mut s = s2.lock().unwrap();
        // SCRIPT.pop(0) if len(SCRIPT) > 1 else SCRIPT[0]
        let step = if s.len() > 1 {
            s.pop_front().unwrap()
        } else {
            s[0].clone()
        };
        let reply = |status: u16, headers: &[(&str, &str)]| Action::Answer {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ctype: Some("application/json".into()),
            body: if status < 300 {
                ok.clone()
            } else {
                err.clone()
            },
        };
        match step {
            Step::Close => Action::Close,
            Step::Hang => Action::Late(Duration::from_millis(1500), Box::new(reply(200, &[]))),
            Step::St(status, headers) => reply(status, &headers),
        }
    }));
    let sleeps: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    let sl2 = sleeps.clone();
    let _sleep = SLEEP.set(Arc::new(move |s: f64| {
        sl2.lock().unwrap().push((s * 1e6).round() / 1e6)
    }));
    let random = Arc::new(Mutex::new(0.0f64));
    let r2 = random.clone();
    let _random = RANDOM.set(Arc::new(move || *r2.lock().unwrap()));

    let run = |steps: &[Step], base: &str, timeout: Option<f64>| -> (Value, Vec<Seen>, Vec<f64>) {
        srv.take();
        sleeps.lock().unwrap().clear();
        *script.lock().unwrap() = steps.iter().cloned().collect();
        let mut client = OpenAI::new(Some("sk-test"), Some(base)).unwrap();
        if let Some(t) = timeout {
            client = client.with_timeout(Duration::from_secs_f64(t));
        }
        let res = match client.chat_completions_create(&plain_request(5)) {
            Ok(r) => {
                json!({"content": r.choices.as_ref().unwrap()[0].message.as_ref().unwrap().content.clone()})
            }
            Err(e) => {
                let mut m = json!({"error": e.class_name(), "str": e.to_string()});
                if e.status_code().is_none() {
                    m["bases"] = json!(bases(e.class_name()));
                }
                m
            }
        };
        (res, srv.take(), sleeps.lock().unwrap().clone())
    };
    let v1 = format!("{}/v1", srv.url);
    let mut lines = Vec::new();
    let mut show = |case: &str, steps: &[Step], base: &str, timeout: Option<f64>| {
        *random.lock().unwrap() = 0.0;
        let (res, seen, slept) = run(steps, base, timeout);
        *random.lock().unwrap() = 1.0;
        let (_, _, slept_min) = run(steps, base, timeout);
        let shown: Vec<Value> = steps
            .iter()
            .map(|s| match s {
                Step::Close => json!("close"),
                Step::Hang => json!("hang"),
                Step::St(status, headers) => {
                    let h: Map<String, Value> = headers
                        .iter()
                        .map(|(k, v)| (k.to_string(), json!(v)))
                        .collect();
                    json!({"status": status, "headers": h})
                }
            })
            .collect();
        // len({(method, path, body_bytes) for r in seen}) <= 1
        let mut kinds: Vec<(String, String, usize)> = seen
            .iter()
            .map(|r| (r.method.clone(), r.path.clone(), r.body.len()))
            .collect();
        kinds.sort();
        kinds.dedup();
        let same = kinds.len() <= 1;
        let retry_counts: Vec<Option<&str>> = seen
            .iter()
            .map(|r| r.header("x-stainless-retry-count"))
            .collect();
        let reqs = json!({"n": seen.len(), "retry_count_headers": retry_counts, "same_request_each_time": same});
        lines.push(print(
            &json!({"case": case, "script": shown, "requests": reqs, "sleeps": slept,
            "sleeps_min": slept_min, "result": res}),
            true,
        ));
    };
    for status in [400, 401, 403, 404, 408, 409, 422, 429, 500, 502, 503, 504] {
        show(&format!("always {status}"), &[st(status, &[])], &v1, None);
    }
    show("429 then 200", &[st(429, &[]), st(200, &[])], &v1, None);
    show(
        "500, 500, then 200",
        &[st(500, &[]), st(500, &[]), st(200, &[])],
        &v1,
        None,
    );
    show(
        "500, 500, 500, then 200 (one too many)",
        &[st(500, &[]), st(500, &[]), st(500, &[]), st(200, &[])],
        &v1,
        None,
    );
    show(
        "429 with x-should-retry: false",
        &[st(429, &[("x-should-retry", "false")])],
        &v1,
        None,
    );
    show(
        "400 with x-should-retry: true",
        &[st(400, &[("x-should-retry", "true")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after: 2",
        &[st(429, &[("retry-after", "2")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after: 1.5",
        &[st(429, &[("retry-after", "1.5")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after: 60",
        &[st(429, &[("retry-after", "60")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after: 61",
        &[st(429, &[("retry-after", "61")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after: 0",
        &[st(429, &[("retry-after", "0")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after: soon",
        &[st(429, &[("retry-after", "soon")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after-ms: 250",
        &[st(429, &[("retry-after-ms", "250")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after-ms: 250 and retry-after: 9",
        &[st(429, &[("retry-after-ms", "250"), ("retry-after", "9")])],
        &v1,
        None,
    );
    show(
        "429 with retry-after-ms: x and retry-after: 3",
        &[st(429, &[("retry-after-ms", "x"), ("retry-after", "3")])],
        &v1,
        None,
    );
    show(
        "503 with retry-after: 4",
        &[st(503, &[("retry-after", "4")])],
        &v1,
        None,
    );
    show(
        "connection dropped with no answer",
        &[Step::Close],
        &v1,
        None,
    );
    show(
        "dropped once, then 200",
        &[Step::Close, st(200, &[])],
        &v1,
        None,
    );
    show(
        "nothing listens on the port",
        &[st(200, &[])],
        &format!("http://127.0.0.1:{}/v1", closed_port()),
        None,
    );
    show(
        "answer comes after the read timeout",
        &[Step::Hang],
        &v1,
        Some(0.3),
    );
    compare("p06_retries", RECORDED_P06, true, &lines, project_p06);
}

// =====================================================================================================
// p07_models_list.py

const RECORDED_P07: &str = r###"{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "openai: request", "requests": [{"body": "", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer sk-test", "connection": "keep-alive", "host": "<host>", "user-agent": "OpenAI/Python 2.29.0"}, "method": "GET", "path": "/v1/models", "query": ""}], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "openai: base url without path", "requests": ["GET /models"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "openai: base url with trailing slash", "requests": ["GET /v1/models"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "azure: request", "requests": [{"body": "", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "api-key": "az-key", "authorization": "Bearer az-key", "connection": "keep-alive", "host": "<host>", "user-agent": "AzureOpenAI/Python 2.29.0"}, "method": "GET", "path": "/openai/models", "query": "api-version=2024-12-01-preview"}], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "azure: endpoint with trailing slash", "requests": ["GET /openai/models?api-version=2024-12-01-preview"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "azure: endpoint that already ends in /openai", "requests": ["GET /openai/openai/models?api-version=2024-12-01-preview"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "azure: api version needing escapes", "requests": ["GET /openai/models?api-version=2024+12%26x%3D1"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "azure: empty api version", "requests": ["GET /openai/models"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "{\"object\": \"list\", \"data\": []}", "ctype": "application/json", "location": null, "status": 200}, "case": "200 empty list", "requests": ["GET /v1/models"], "result": {"ids": [], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "{\"object\": \"list\", \"data\": null}", "ctype": "application/json", "location": null, "status": 200}, "case": "200 data null", "requests": ["GET /v1/models"], "result": {"ids": null, "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "{\"models\": []}", "ctype": "application/json", "location": null, "status": 200}, "case": "200 object without data", "requests": ["GET /v1/models"], "result": {"ids": null, "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "[{\"id\": \"m\"}]", "ctype": "application/json", "location": null, "status": 200}, "case": "200 JSON list", "requests": ["GET /v1/models"], "result": {"error": "AttributeError", "raised": true, "str": "'list' object has no attribute '_set_private_attributes'"}}
{"answer": {"body": "<html>welcome</html>", "ctype": "text/html", "location": null, "status": 200}, "case": "200 html", "requests": ["GET /v1/models"], "result": {"error": "AttributeError", "raised": true, "str": "'str' object has no attribute '_set_private_attributes'"}}
{"answer": {"body": "<html>welcome</html>", "ctype": "application/json", "location": null, "status": 200}, "case": "200 not JSON, json content type", "requests": ["GET /v1/models"], "result": {"error": "JSONDecodeError", "raised": true, "str": "Expecting value: line 1 column 1 (char 0)"}}
{"answer": {"body": "", "ctype": "application/json", "location": null, "status": 200}, "case": "200 empty body", "requests": ["GET /v1/models"], "result": {"error": "JSONDecodeError", "raised": true, "str": "Expecting value: line 1 column 1 (char 0)"}}
{"answer": {"body": "<the two models>", "ctype": "", "location": null, "status": 200}, "case": "200 JSON, no content type", "requests": ["GET /v1/models"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "{\"error\": {\"message\": \"Incorrect API key provided\", \"type\": \"invalid_request_error\", \"param\": null, \"code\": \"invalid_api_key\"}}", "ctype": "application/json", "location": null, "status": 401}, "case": "401", "requests": ["GET /v1/models"], "result": {"error": "AuthenticationError", "raised": true, "str": "Error code: 401 - {'error': {'message': 'Incorrect API key provided', 'type': 'invalid_request_error', 'param': None, 'code': 'invalid_api_key'}}"}}
{"answer": {"body": "Forbidden", "ctype": "text/plain", "location": null, "status": 403}, "case": "403 text", "requests": ["GET /v1/models"], "result": {"error": "PermissionDeniedError", "raised": true, "str": "Forbidden"}}
{"answer": {"body": "{\"detail\": \"Not Found\"}", "ctype": "application/json", "location": null, "status": 404}, "case": "404 json", "requests": ["GET /v1/models"], "result": {"error": "NotFoundError", "raised": true, "str": "Error code: 404 - {'detail': 'Not Found'}"}}
{"answer": {"body": "", "ctype": "application/json", "location": null, "status": 404}, "case": "404 empty", "requests": ["GET /v1/models"], "result": {"error": "NotFoundError", "raised": true, "str": "Error code: 404"}}
{"answer": {"body": "{\"error\": \"method not allowed\"}", "ctype": "application/json", "location": null, "status": 405}, "case": "405", "requests": ["GET /v1/models"], "result": {"error": "APIStatusError", "raised": true, "str": "Error code: 405 - {'error': 'method not allowed'}"}}
{"answer": {"body": "{\"error\": {\"message\": \"slow down\"}}", "ctype": "application/json", "location": null, "status": 429}, "case": "429 (retried)", "requests": ["GET /v1/models", "GET /v1/models", "GET /v1/models"], "result": {"error": "RateLimitError", "raised": true, "str": "Error code: 429 - {'error': {'message': 'slow down'}}"}}
{"answer": {"body": "Internal Server Error", "ctype": "text/plain", "location": null, "status": 500}, "case": "500 (retried)", "requests": ["GET /v1/models", "GET /v1/models", "GET /v1/models"], "result": {"error": "InternalServerError", "raised": true, "str": "Internal Server Error"}}
{"answer": {"body": "{\"error\": {\"code\": \"401\", \"message\": \"Access denied due to invalid subscription key or wrong API endpoint.\"}}", "ctype": "application/json", "location": null, "status": 401}, "case": "azure 401", "requests": ["GET /openai/models?api-version=2024-12-01-preview"], "result": {"error": "AuthenticationError", "raised": true, "str": "Error code: 401 - {'error': {'code': '401', 'message': 'Access denied due to invalid subscription key or wrong API endpoint.'}}"}}
{"answer": {"body": "{\"error\": {\"code\": \"404\", \"message\": \"Resource not found\"}}", "ctype": "application/json", "location": null, "status": 404}, "case": "azure 404", "requests": ["GET /openai/models?api-version=2024-12-01-preview"], "result": {"error": "NotFoundError", "raised": true, "str": "Error code: 404 - {'error': {'code': '404', 'message': 'Resource not found'}}"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/models", "status": 301}, "case": "redirect 301 to another path", "requests": ["GET /v1/models auth=Bearer sk-test", "GET /moved/models auth=Bearer sk-test"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/models", "status": 302}, "case": "redirect 302 to another path", "requests": ["GET /v1/models auth=Bearer sk-test", "GET /moved/models auth=Bearer sk-test"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/models", "status": 303}, "case": "redirect 303 to another path", "requests": ["GET /v1/models auth=Bearer sk-test", "GET /moved/models auth=Bearer sk-test"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/models", "status": 307}, "case": "redirect 307 to another path", "requests": ["GET /v1/models auth=Bearer sk-test", "GET /moved/models auth=Bearer sk-test"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/models", "status": 308}, "case": "redirect 308 to another path", "requests": ["GET /v1/models auth=Bearer sk-test", "GET /moved/models auth=Bearer sk-test"], "result": {"ids": ["gpt-4o", "claude-sonnet-4"], "raised": false, "type": "SyncPage[Model]"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/chat", "status": 301}, "case": "chat: redirect 301 to another path", "requests": ["POST /v1/chat/completions body=71b auth=Bearer sk-test", "GET /moved/chat body=0b auth=Bearer sk-test"], "result": {"ids": [null, null], "raised": false, "type": "ChatCompletion"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/chat", "status": 302}, "case": "chat: redirect 302 to another path", "requests": ["POST /v1/chat/completions body=71b auth=Bearer sk-test", "GET /moved/chat body=0b auth=Bearer sk-test"], "result": {"ids": [null, null], "raised": false, "type": "ChatCompletion"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/chat", "status": 303}, "case": "chat: redirect 303 to another path", "requests": ["POST /v1/chat/completions body=71b auth=Bearer sk-test", "GET /moved/chat body=0b auth=Bearer sk-test"], "result": {"ids": [null, null], "raised": false, "type": "ChatCompletion"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/chat", "status": 307}, "case": "chat: redirect 307 to another path", "requests": ["POST /v1/chat/completions body=71b auth=Bearer sk-test", "POST /moved/chat body=71b auth=Bearer sk-test"], "result": {"ids": [null, null], "raised": false, "type": "ChatCompletion"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": "/moved/chat", "status": 308}, "case": "chat: redirect 308 to another path", "requests": ["POST /v1/chat/completions body=71b auth=Bearer sk-test", "POST /moved/chat body=71b auth=Bearer sk-test"], "result": {"ids": [null, null], "raised": false, "type": "ChatCompletion"}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "nothing listens on the port", "requests": [], "result": {"error": "APIConnectionError", "raised": true, "str": "Connection error."}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "base url without scheme", "requests": [], "result": {"error": "APIConnectionError", "raised": true, "str": "Connection error."}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "base url empty string", "requests": [], "result": {"error": "APIConnectionError", "raised": true, "str": "Connection error."}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "base url with an unknown scheme", "requests": [], "result": {"error": "APIConnectionError", "raised": true, "str": "Connection error."}}
{"answer": {"body": "<the two models>", "ctype": "application/json", "location": null, "status": 200}, "case": "azure: endpoint empty string", "requests": [], "result": {"error": "APIConnectionError", "raised": true, "str": "Connection error."}}"###;

/// The full requests without `accept-encoding` and `connection`; of a call that did not raise, only
/// `raised` (see the top).
fn project_p07(v: &mut Value) {
    if let Some(Value::Array(reqs)) = v.get_mut("requests") {
        for r in reqs.iter_mut() {
            if let Some(Value::Object(h)) = r.get_mut("headers") {
                h.remove("accept-encoding");
                h.remove("connection");
            }
        }
    }
    if let Some(Value::Object(r)) = v.get_mut("result") {
        if r.get("raised") == Some(&Value::Bool(false)) {
            r.remove("type");
            r.remove("ids");
        }
    }
}

/// What the server answers next (the probe's `NEXT`).
#[derive(Clone)]
struct Next {
    status: u16,
    ctype: String,
    body: Vec<u8>,
    location: Option<String>,
}

#[test]
fn p07_models_list() {
    let _env = clean_env();
    let _sleep = SLEEP.set(Arc::new(|_: f64| {}));
    let models = json!({"object": "list", "data": [{"id": "gpt-4o", "object": "model", "created": 1, "owned_by": "openai"},
        {"id": "claude-sonnet-4", "object": "model", "created": 2, "owned_by": "x"}]});
    let next = Arc::new(Mutex::new(Next {
        status: 200,
        ctype: String::new(),
        body: Vec::new(),
        location: None,
    }));
    let n2 = next.clone();
    let srv = Server::start(Arc::new(move |r| {
        let n = n2.lock().unwrap().clone();
        match &n.location {
            Some(loc) if &r.path != loc => Action::Answer {
                status: n.status,
                headers: vec![("Location".into(), loc.clone())],
                ctype: None,
                body: Vec::new(),
            },
            Some(_) => answer(200, &n.ctype, &n.body),
            None => answer(n.status, &n.ctype, &n.body),
        }
    }));
    let url = srv.url.clone();

    #[derive(Clone, Copy, PartialEq)]
    enum Reqs {
        Count,
        Full,
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Call {
        Models,
        Chat,
    }
    struct Case<'a> {
        status: u16,
        body: Option<Value>,
        raw: Option<&'a [u8]>,
        ctype: &'a str,
        location: Option<&'a str>,
        requests: Reqs,
        call: Call,
    }
    let case = || Case {
        status: 200,
        body: None,
        raw: None,
        ctype: "application/json",
        location: None,
        requests: Reqs::Count,
        call: Call::Models,
    };
    let mut lines = Vec::new();
    let mut show = |name: &str, make: &dyn Fn() -> Result<Client, OpenAIError>, c: Case| {
        let raw = match (c.raw, &c.body) {
            (Some(raw), _) => raw.to_vec(),
            (None, Some(body)) => py_bytes(body),
            (None, None) => py_bytes(&models),
        };
        *next.lock().unwrap() = Next {
            status: c.status,
            ctype: c.ctype.to_string(),
            body: raw.clone(),
            location: c.location.map(str::to_string),
        };
        srv.take();
        let outcome = make().and_then(|client| match c.call {
            Call::Models => client.models_list(),
            Call::Chat => client.chat(&plain_request(5)).map(|_| ()),
        });
        let res = match outcome {
            Ok(()) => json!({"raised": false}),
            Err(e) => json!({"raised": true, "error": e.class_name(), "str": e.to_string()}),
        };
        let seen = srv.take();
        let reqs: Vec<Value> = if c.requests == Reqs::Full {
            seen.iter().map(|r| request_json(r, true)).collect()
        } else {
            seen.iter()
                .map(|r| {
                    let mut s = format!("{} {}", r.method, r.path);
                    if !r.query.is_empty() {
                        s.push_str(&format!("?{}", r.query));
                    }
                    if c.call == Call::Chat {
                        s.push_str(&format!(" body={}b", r.body.len()));
                    }
                    if c.location.is_some() {
                        s.push_str(&format!(
                            " auth={}",
                            r.header("authorization").unwrap_or("<none>")
                        ));
                    }
                    json!(s)
                })
                .collect()
        };
        let shown = if c.raw.is_none() && c.body.is_none() {
            "<the two models>".to_string()
        } else {
            String::from_utf8(raw).unwrap()
        };
        lines.push(print(
            &json!({"case": name, "answer": {"status": c.status, "ctype": c.ctype, "body": shown,
            "location": c.location}, "requests": reqs, "result": res}),
            false,
        ));
    };
    let o = |base: Option<String>| {
        let base = base.unwrap_or(format!("{url}/v1"));
        move || oai(Some(&base), Some("sk-test"))
    };
    let a = |endpoint: Option<String>, version: &str| {
        let endpoint = endpoint.unwrap_or(url.clone());
        let version = version.to_string();
        move || azure(Some("az-key"), Some(&version), Some(&endpoint))
    };
    let v = "2024-12-01-preview";
    show(
        "openai: request",
        &o(None),
        Case {
            requests: Reqs::Full,
            ..case()
        },
    );
    show(
        "openai: base url without path",
        &o(Some(url.clone())),
        case(),
    );
    show(
        "openai: base url with trailing slash",
        &o(Some(format!("{url}/v1/"))),
        case(),
    );
    show(
        "azure: request",
        &a(None, v),
        Case {
            requests: Reqs::Full,
            ..case()
        },
    );
    show(
        "azure: endpoint with trailing slash",
        &a(Some(format!("{url}/")), v),
        case(),
    );
    show(
        "azure: endpoint that already ends in /openai",
        &a(Some(format!("{url}/openai")), v),
        case(),
    );
    show(
        "azure: api version needing escapes",
        &a(None, "2024 12&x=1"),
        case(),
    );
    show("azure: empty api version", &a(None, ""), case());

    let b = |body: Value| Case {
        body: Some(body),
        ..case()
    };
    show(
        "200 empty list",
        &o(None),
        b(json!({"object": "list", "data": []})),
    );
    show(
        "200 data null",
        &o(None),
        b(json!({"object": "list", "data": null})),
    );
    show(
        "200 object without data",
        &o(None),
        b(json!({"models": []})),
    );
    show("200 JSON list", &o(None), b(json!([{"id": "m"}])));
    show(
        "200 html",
        &o(None),
        Case {
            raw: Some(&b"<html>welcome</html>"[..]),
            ctype: "text/html",
            ..case()
        },
    );
    show(
        "200 not JSON, json content type",
        &o(None),
        Case {
            raw: Some(&b"<html>welcome</html>"[..]),
            ..case()
        },
    );
    show(
        "200 empty body",
        &o(None),
        Case {
            raw: Some(&b""[..]),
            ..case()
        },
    );
    show(
        "200 JSON, no content type",
        &o(None),
        Case {
            ctype: "",
            ..case()
        },
    );
    let err = json!({"error": {"message": "Incorrect API key provided", "type": "invalid_request_error", "param": null, "code": "invalid_api_key"}});
    show(
        "401",
        &o(None),
        Case {
            status: 401,
            ..b(err)
        },
    );
    show(
        "403 text",
        &o(None),
        Case {
            status: 403,
            raw: Some(&b"Forbidden"[..]),
            ctype: "text/plain",
            ..case()
        },
    );
    show(
        "404 json",
        &o(None),
        Case {
            status: 404,
            ..b(json!({"detail": "Not Found"}))
        },
    );
    show(
        "404 empty",
        &o(None),
        Case {
            status: 404,
            raw: Some(&b""[..]),
            ..case()
        },
    );
    show(
        "405",
        &o(None),
        Case {
            status: 405,
            ..b(json!({"error": "method not allowed"}))
        },
    );
    show(
        "429 (retried)",
        &o(None),
        Case {
            status: 429,
            ..b(json!({"error": {"message": "slow down"}}))
        },
    );
    show(
        "500 (retried)",
        &o(None),
        Case {
            status: 500,
            raw: Some(&b"Internal Server Error"[..]),
            ctype: "text/plain",
            ..case()
        },
    );
    show(
        "azure 401",
        &a(None, v),
        Case {
            status: 401,
            ..b(
                json!({"error": {"code": "401", "message": "Access denied due to invalid subscription key or wrong API endpoint."}}),
            )
        },
    );
    show(
        "azure 404",
        &a(None, v),
        Case {
            status: 404,
            ..b(json!({"error": {"code": "404", "message": "Resource not found"}}))
        },
    );
    for code in [301, 302, 303, 307, 308] {
        show(
            &format!("redirect {code} to another path"),
            &o(None),
            Case {
                status: code,
                location: Some("/moved/models"),
                ..case()
            },
        );
    }
    for code in [301, 302, 303, 307, 308] {
        show(
            &format!("chat: redirect {code} to another path"),
            &o(None),
            Case {
                status: code,
                location: Some("/moved/chat"),
                call: Call::Chat,
                ..case()
            },
        );
    }
    show(
        "nothing listens on the port",
        &o(Some(format!("http://127.0.0.1:{}/v1", closed_port()))),
        case(),
    );
    show(
        "base url without scheme",
        &o(Some("localhost:1/v1".into())),
        case(),
    );
    show("base url empty string", &o(Some(String::new())), case());
    show(
        "base url with an unknown scheme",
        &o(Some("ftp://127.0.0.1/v1".into())),
        case(),
    );
    show(
        "azure: endpoint empty string",
        &|| azure(Some("k"), Some("v"), Some("")),
        case(),
    );
    compare("p07_models_list", RECORDED_P07, false, &lines, project_p07);
}
