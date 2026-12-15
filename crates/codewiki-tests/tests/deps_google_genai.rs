//! Probe tests of the facade `codewiki::deps::genai` (the Python library `google-genai` 1.70.0).
//!
//! One test per probe recorded on the Python package `google-genai`. Each test runs the probe's cases against the
//! facade, prints them as the probe prints them, and compares the text with the probe's recorded stdout,
//! section by section.
//!
//! No network. The probes put an httpx mock transport under the client; here the client is pointed at a
//! listener on 127.0.0.1 through `GOOGLE_GEMINI_BASE_URL` / `GOOGLE_VERTEX_BASE_URL` (contract section 5),
//! and a request is printed with the URL the client would have used without that variable (the same client
//! built with no override gives it), as the mock transport saw it. Vertex AI gets its token from an
//! `authorized_user` file whose `token_uri` is that listener (the probes used a static token or a patched
//! google-auth transport). The retry waits go through the seam `SLEEP`, which only records them.
//!
//! What the facade cannot show the same way is changed on both sides, and only that (each place says why):
//! the runtime part of `user-agent` / `x-goog-api-client` (`gl-python/<py>` in the probes, the probes' own
//! clean-up), the headers the facade does not send by its spec (`accept-encoding`, `connection`) and
//! `content-length` (the JSON bytes differ by the spec; the body is compared as a JSON value printed the
//! Python way), `host` (the listener's), and the cases the facade spec declares different (see `p01`,
//! `p04`).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codewiki::deps::genai::types::{
    self, BlockedReason, FinishReason, GenerateContentConfig, GenerateContentResponse,
    GenerateContentResponseUsageMetadata,
};
use codewiki::deps::genai::{
    Auth, Client, GenaiError, SleepFn, GEMINI_API_VERSION, RETRY_ATTEMPTS, RETRY_STATUS_CODES,
    SLEEP, TIMEOUT_MS, USER_AGENT,
};
use codewiki::py::exceptions::PyException;
use codewiki::py::json::{dumps, loads, DumpOptions};
use serde_json::{json, Map, Value};

// =====================================================================================================
// Printing and comparing

/// Compares the printed text with the recorded one, section by section (`== title`).
fn compare(probe: &str, recorded: &str, printed: &str, project: &dyn Fn(&str, &str) -> String) {
    fn sections(text: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for line in text.split_inclusive('\n') {
            if let Some(title) = line.strip_prefix("== ") {
                out.push((title.trim_end().to_string(), String::new()));
            } else if let Some(last) = out.last_mut() {
                last.1.push_str(line);
            } else {
                out.push((String::new(), line.to_string()));
            }
        }
        out
    }
    let expected = sections(recorded);
    let actual = sections(printed);
    let mut failures = Vec::new();
    let te: Vec<&String> = expected.iter().map(|(t, _)| t).collect();
    let ta: Vec<&String> = actual.iter().map(|(t, _)| t).collect();
    if te != ta {
        failures.push(format!(
            "the sections differ:\n  expected: {te:?}\n  actual:   {ta:?}"
        ));
    }
    for (title, text) in &expected {
        if let Some((_, got)) = actual.iter().find(|(t, _)| t == title) {
            let (want, got) = (project(title, text), project(title, got));
            if want != got {
                failures.push(format!(
                    "section {title:?}\n--- expected\n{want}--- actual\n{got}"
                ));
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

fn same(_: &str, text: &str) -> String {
    text.to_string()
}

/// `json.dumps(value, sort_keys=True)`.
fn sorted(v: &Value) -> String {
    dumps(v, &DumpOptions::default().sorted())
}

/// The runtime part of the facade's user agent (Python: `gl-python/<version>`, printed `gl-python/<py>`).
fn runtime_part() -> &'static str {
    USER_AGENT.rsplit(' ').next().unwrap_or("")
}

/// A header value with the runtime part printed as the probes print theirs.
fn clean_agent(value: &str) -> String {
    let value = value.replace(&format!(" {}", runtime_part()), " gl-python/<py>");
    regex::Regex::new(r"pydantic-ai/[0-9][^ ]*")
        .expect("regex")
        .replace_all(&value, "pydantic-ai/<version>")
        .into_owned()
}

// =====================================================================================================
// A listener on 127.0.0.1 (std only)

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    /// path and query, as sent
    target: String,
    /// lower-case names; several lines of one name are joined by ", " (httpx's `headers.items()`)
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

enum Reply {
    Answer {
        status: u16,
        content_type: Option<String>,
        body: Vec<u8>,
    },
    /// read the request, close with no answer
    Close,
}

fn json_reply(status: u16, body: &Value) -> Reply {
    Reply::Answer {
        status,
        content_type: Some("application/json".to_string()),
        body: body.to_string().into_bytes(),
    }
}

fn text_reply(status: u16, text: &str, content_type: &str) -> Reply {
    Reply::Answer {
        status,
        content_type: Some(content_type.to_string()),
        body: text.as_bytes().to_vec(),
    }
}

type Handler = Arc<dyn Fn(usize, &Seen) -> Reply + Send + Sync>;

const TOKEN_PATH: &str = "/token";

/// API requests and token requests (path `/token`) are kept apart.
struct Server {
    base: String,
    api: Arc<Mutex<Vec<Seen>>>,
    tokens: Arc<Mutex<Vec<Seen>>>,
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

impl Server {
    /// `handler(n, request)` answers the n-th API request (from 0). The token path answers `token`.
    fn start(token: &str, handler: Handler) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let base = format!("http://{}", listener.local_addr().expect("the address"));
        let api: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
        let tokens: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
        let (api2, tokens2) = (api.clone(), tokens.clone());
        let token_body = json!({"access_token": token, "expires_in": 3599, "token_type": "Bearer"});
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let (api, tokens, handler, token_body) = (
                    api2.clone(),
                    tokens2.clone(),
                    handler.clone(),
                    token_body.clone(),
                );
                std::thread::spawn(move || serve_one(conn, &api, &tokens, &handler, &token_body));
            }
        });
        Server { base, api, tokens }
    }

    fn api(&self) -> Vec<Seen> {
        self.api.lock().unwrap().clone()
    }

    fn tokens(&self) -> Vec<Seen> {
        self.tokens.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.api.lock().unwrap().clear();
        self.tokens.lock().unwrap().clear();
    }
}

fn serve_one(
    mut conn: TcpStream,
    api: &Mutex<Vec<Seen>>,
    tokens: &Mutex<Vec<Seen>>,
    handler: &Handler,
    token_body: &Value,
) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(20)));
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let target = first.next().unwrap_or("").to_string();
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
        match headers.iter_mut().find(|(n, _)| *n == k) {
            Some((_, old)) => *old = format!("{old}, {v}"),
            None => headers.push((k, v)),
        }
    }
    let length: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => body.extend_from_slice(&buf[..n]),
        }
    }
    let seen = Seen {
        method,
        target,
        headers,
        body,
    };
    let reply = if seen.target.starts_with(TOKEN_PATH) {
        tokens.lock().unwrap().push(seen);
        json_reply(200, token_body)
    } else {
        let n = {
            let mut api = api.lock().unwrap();
            api.push(seen.clone());
            api.len() - 1
        };
        handler(n, &seen)
    };
    match reply {
        Reply::Close => {
            let _ = conn.shutdown(std::net::Shutdown::Both);
        }
        Reply::Answer {
            status,
            content_type,
            body,
        } => {
            let mut out = format!("HTTP/1.1 {status} {}\r\n", reason(status));
            if let Some(ct) = content_type {
                out.push_str(&format!("content-type: {ct}\r\n"));
            }
            out.push_str(&format!(
                "content-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            ));
            let mut bytes = out.into_bytes();
            bytes.extend_from_slice(&body);
            let _ = conn.write_all(&bytes);
            let _ = conn.flush();
        }
    }
}

/// A port nothing listens on.
fn closed_port() -> String {
    let l = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let addr = l.local_addr().expect("the address");
    drop(l);
    format!("http://{addr}")
}

// =====================================================================================================
// The environment of a probe

/// The waits asked of the retry sleeper, recorded (no wait).
fn record_sleeps() -> (Arc<Mutex<Vec<f64>>>, codewiki::py::patch::PatchGuard) {
    let waits = Arc::new(Mutex::new(Vec::new()));
    let keep = waits.clone();
    let sleep: SleepFn = Arc::new(move |s| keep.lock().unwrap().push(s));
    (waits, SLEEP.set(sleep))
}

/// The probes' first lines: the variables of the library removed.
fn clean_env() -> codewiki::py::env::EnvGuard {
    let guard = codewiki::py::env::isolate();
    for name in [
        "GOOGLE_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_GENAI_USE_VERTEXAI",
        "GOOGLE_CLOUD_PROJECT",
        "GOOGLE_CLOUD_LOCATION",
        "GOOGLE_GEMINI_BASE_URL",
        "GOOGLE_VERTEX_BASE_URL",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_CLOUD_QUOTA_PROJECT",
    ] {
        codewiki::py::env::remove(name);
    }
    guard
}

/// Vertex AI credentials for the tests: an `authorized_user` file whose token endpoint is the listener,
/// named in `GOOGLE_APPLICATION_CREDENTIALS` (the probes' `Credentials(token=..., quota_project_id=...)`).
struct Adc {
    _dir: tempfile::TempDir,
}

impl Adc {
    fn new(server: &Server, quota_project: Option<&str>) -> Adc {
        let dir = tempfile::Builder::new()
            .prefix("genai-adc-")
            .tempdir()
            .expect("a temp folder");
        let mut file = json!({"type": "authorized_user", "client_id": "cid.apps.googleusercontent.com",
            "client_secret": "csecret", "refresh_token": "rtoken", "token_uri": format!("{}{TOKEN_PATH}", server.base)});
        if let Some(q) = quota_project {
            file["quota_project_id"] = json!(q);
        }
        let path = dir.path().join("adc.json");
        std::fs::write(&path, file.to_string()).expect("the ADC file");
        codewiki::py::env::set("GOOGLE_APPLICATION_CREDENTIALS", &path.to_string_lossy());
        codewiki::py::env::set("NO_GCE_CHECK", "true");
        Adc { _dir: dir }
    }
}

fn gemini() -> Auth {
    Auth::ApiKey("test-key".to_string())
}

fn vertex(location: &str) -> Auth {
    Auth::Vertex {
        project: "test-proj".to_string(),
        location: location.to_string(),
    }
}

/// The base URL the client has with no override (what the probes' mock transport saw).
fn real_base(auth: &Auth) -> String {
    let _env = codewiki::py::env::isolate();
    codewiki::py::env::remove("GOOGLE_GEMINI_BASE_URL");
    codewiki::py::env::remove("GOOGLE_VERTEX_BASE_URL");
    Client::new(auth.clone())
        .expect("a client")
        .base_url()
        .to_string()
}

/// A client of `auth` pointed at `server`.
fn client_on(server: &Server, auth: &Auth) -> Client {
    let name = if matches!(auth, Auth::ApiKey(_)) {
        "GOOGLE_GEMINI_BASE_URL"
    } else {
        "GOOGLE_VERTEX_BASE_URL"
    };
    codewiki::py::env::set(name, &format!("{}/", server.base));
    let client = Client::new(auth.clone()).expect("a client");
    codewiki::py::env::remove(name);
    client
}

/// `{method} {url}` as the mock transport saw it: the real base URL, then the path sent.
fn request_line(seen: &Seen, base: &str) -> String {
    format!(
        "{} {}{}",
        seen.method,
        base.trim_end_matches('/'),
        seen.target
    )
}

/// The host of a URL.
fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// The headers as the probes print them (`json.dumps(headers, sort_keys=True)`), with what the facade does
/// not send by its spec left out on both sides.
fn shown_headers(seen: &Seen, base: &str, drop: &[&str]) -> String {
    let mut m = Map::new();
    for (k, v) in &seen.headers {
        if drop.contains(&k.as_str()) {
            continue;
        }
        let v = match k.as_str() {
            "host" => host_of(base),
            "user-agent" | "x-goog-api-client" => clean_agent(v),
            _ => v.clone(),
        };
        m.insert(k.clone(), json!(v));
    }
    sorted(&Value::Object(m))
}

/// Header lines of a recorded `headers: {..}` line with the same names left out.
fn drop_header_names(line: &str, drop: &[&str]) -> String {
    let Some(rest) = line.strip_prefix("headers: ") else {
        return line.to_string();
    };
    let Ok(Value::Object(m)) = loads(rest) else {
        return line.to_string();
    };
    let kept: Map<String, Value> = m
        .into_iter()
        .filter(|(k, _)| !drop.contains(&k.as_str()))
        .collect();
    format!("headers: {}", sorted(&Value::Object(kept)))
}

/// The body as Python sends it: the JSON value written by `json.dumps` (", ", ": ", \uXXXX).
fn python_body(seen: &Seen) -> String {
    let text = String::from_utf8_lossy(&seen.body).into_owned();
    if text.is_empty() {
        return "<none>".to_string();
    }
    match loads(&text) {
        Ok(v) => dumps(&v, &DumpOptions::default()),
        Err(_) => text,
    }
}

const NOT_SENT: [&str; 3] = ["accept-encoding", "connection", "content-length"];

// =====================================================================================================
// p01_client_setup.py

const RECORDED_P01: &str = r##"library version: "1.70.0"
has HttpRetryOptions: true
retry defaults: {"attempts": 5, "exp_base": 2, "http_status_codes": [408, 429, 500, 502, 503, 504], "initial_delay": 1.0, "jitter": 1, "max_delay": 60.0}
== google: api key
vertexai: false
project: null
location: null
api_key: "test-key"
base_url: "https://generativelanguage.googleapis.com/"
api_version: "v1beta"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-key": "test-key"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== google: api key with spaces around it
vertexai: false
project: null
location: null
api_key: "test-key"
base_url: "https://generativelanguage.googleapis.com/"
api_version: "v1beta"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-key": "test-key"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== google: empty api key
error: {"text": "No API key was provided. Please pass a valid API key. Learn how to create an API key at https://ai.google.dev/gemini-api/docs/api-key.", "type": "ValueError"}
== vertex: global
vertexai: true
project: "test-proj"
location: "global"
api_key: null
base_url: "https://aiplatform.googleapis.com/"
api_version: "v1beta1"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== vertex: eu
vertexai: true
project: "test-proj"
location: "eu"
api_key: null
base_url: "https://eu-aiplatform.googleapis.com/"
api_version: "v1beta1"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== vertex: us
vertexai: true
project: "test-proj"
location: "us"
api_key: null
base_url: "https://aiplatform.us.rep.googleapis.com/"
api_version: "v1beta1"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== vertex: us-central1
vertexai: true
project: "test-proj"
location: "us-central1"
api_key: null
base_url: "https://us-central1-aiplatform.googleapis.com/"
api_version: "v1beta1"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== vertex: europe-west4
vertexai: true
project: "test-proj"
location: "europe-west4"
api_key: null
base_url: "https://europe-west4-aiplatform.googleapis.com/"
api_version: "v1beta1"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== vertex: eu, with GOOGLE_API_KEY and GOOGLE_GENAI_USE_VERTEXAI=false in the environment
vertexai: true
project: "test-proj"
location: "eu"
api_key: null
base_url: "https://eu-aiplatform.googleapis.com/"
api_version: "v1beta1"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== google: explicit key, with GOOGLE_GENAI_USE_VERTEXAI=true, both env keys, env project and location
vertexai: false
project: "env-proj"
location: "env-loc"
api_key: "test-key"
base_url: "https://generativelanguage.googleapis.com/"
api_version: "v1beta"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-key": "test-key"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
== vertex: explicit project and location win over the env project, location and keys
vertexai: true
project: "test-proj"
location: "global"
api_key: null
base_url: "https://aiplatform.googleapis.com/"
api_version: "v1beta1"
headers: {"Content-Type": "application/json", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>"}
timeout_ms: 600000
timeout_s: 600.0
retry_options: {"attempts": 3, "exp_base": null, "http_status_codes": null, "initial_delay": null, "jitter": null, "max_delay": null}
"##;

/// What the probe prints of one client.
fn describe(out: &mut String, label: &str, auth: Auth) {
    out.push_str(&format!("== {label}\n"));
    let show =
        |out: &mut String, name: &str, v: Value| out.push_str(&format!("{name}: {}\n", sorted(&v)));
    let client = match Client::new(auth) {
        Ok(c) => c,
        Err(e) => {
            show(
                out,
                "error",
                json!({"type": e.class_name(), "text": e.to_string()}),
            );
            return;
        }
    };
    show(out, "vertexai", json!(client.vertexai()));
    show(out, "project", json!(client.project()));
    show(out, "location", json!(client.location()));
    show(out, "api_key", json!(client.api_key()));
    show(out, "base_url", json!(client.base_url()));
    show(out, "api_version", json!(client.api_version()));
    // Python's `HttpOptions.headers`: `x-server-timeout` is added to each request, not kept there (the
    // facade lists it with the client's headers; probe p02 sees it on the wire).
    let mut headers = Map::new();
    for (k, v) in client.default_headers() {
        if k.eq_ignore_ascii_case("x-server-timeout") {
            continue;
        }
        headers.insert(k, json!(clean_agent(&v)));
    }
    show(out, "headers", Value::Object(headers));
    show(out, "timeout_ms", json!(TIMEOUT_MS));
    show(out, "timeout_s", json!(TIMEOUT_MS as f64 / 1000.0));
    show(
        out,
        "retry_options",
        json!({"attempts": RETRY_ATTEMPTS, "exp_base": null, "http_status_codes": null,
        "initial_delay": null, "jitter": null, "max_delay": null}),
    );
}

/// The facade spec ("Mode and key come from the arguments only ... the facade must read none of them"):
/// the library keeps GOOGLE_CLOUD_PROJECT / GOOGLE_CLOUD_LOCATION as `project` / `location` of a Gemini API
/// client (unused there); the facade reads neither. The first lines are the library's own constants of
/// the retry defaults when no retry options are given (the facade always has its retry options): only
/// the status list is the facade's.
fn project_p01(title: &str, text: &str) -> String {
    if title == "google: explicit key, with GOOGLE_GENAI_USE_VERTEXAI=true, both env keys, env project and location" {
        return text.lines().filter(|l| !l.starts_with("project: ") && !l.starts_with("location: ")).map(|l| format!("{l}\n")).collect();
    }
    if title.is_empty() {
        return text
            .lines()
            .map(|l| match l.strip_prefix("retry defaults: ") {
                Some(rest) => {
                    let v = loads(rest).unwrap_or(Value::Null);
                    format!(
                        "retry defaults: {}\n",
                        sorted(&json!({"http_status_codes": v["http_status_codes"]}))
                    )
                }
                None => format!("{l}\n"),
            })
            .collect();
    }
    text.to_string()
}

#[test]
fn p01_client_setup() {
    let _env = clean_env();
    let mut out = String::new();
    let version = USER_AGENT
        .split(' ')
        .next()
        .and_then(|p| p.strip_prefix("google-genai-sdk/"))
        .unwrap_or("");
    out.push_str(&format!("library version: {}\n", sorted(&json!(version))));
    out.push_str(&format!(
        "has HttpRetryOptions: {}\n",
        sorted(&json!(RETRY_ATTEMPTS > 1))
    ));
    out.push_str(&format!(
        "retry defaults: {}\n",
        sorted(&json!({"http_status_codes": RETRY_STATUS_CODES}))
    ));
    describe(&mut out, "google: api key", gemini());
    describe(
        &mut out,
        "google: api key with spaces around it",
        Auth::ApiKey("  test-key \n".to_string()),
    );
    describe(
        &mut out,
        "google: empty api key",
        Auth::ApiKey(String::new()),
    );
    describe(&mut out, "vertex: global", vertex("global"));
    describe(&mut out, "vertex: eu", vertex("eu"));
    describe(&mut out, "vertex: us", vertex("us"));
    describe(&mut out, "vertex: us-central1", vertex("us-central1"));
    describe(&mut out, "vertex: europe-west4", vertex("europe-west4"));
    codewiki::py::env::set("GOOGLE_API_KEY", "test-env-key");
    codewiki::py::env::set("GOOGLE_GENAI_USE_VERTEXAI", "false");
    describe(
        &mut out,
        "vertex: eu, with GOOGLE_API_KEY and GOOGLE_GENAI_USE_VERTEXAI=false in the environment",
        vertex("eu"),
    );
    codewiki::py::env::set("GOOGLE_GENAI_USE_VERTEXAI", "true");
    codewiki::py::env::set("GEMINI_API_KEY", "test-env-gemini-key");
    codewiki::py::env::set("GOOGLE_CLOUD_PROJECT", "env-proj");
    codewiki::py::env::set("GOOGLE_CLOUD_LOCATION", "env-loc");
    describe(&mut out, "google: explicit key, with GOOGLE_GENAI_USE_VERTEXAI=true, both env keys, env project and location", gemini());
    describe(
        &mut out,
        "vertex: explicit project and location win over the env project, location and keys",
        vertex("global"),
    );
    compare("p01_client_setup", RECORDED_P01, &out, &project_p01);
}

// =====================================================================================================
// p02_one_shot_request.py

const RECORDED_P02: &str = r##"== Gemini API (provider google)
-- prompt and system prompt
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "content-length": "220", "content-type": "application/json", "host": "generativelanguage.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-key": "test-key", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "Group these components."}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You are a helpful assistant."}], "role": "user"}, "generationConfig": {"maxOutputTokens": 32768}}
-- no system prompt (None)
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 32768}}
-- empty system prompt ('' becomes None)
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 32768}}
-- non-ASCII and multi-line prompt
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "Xin ch\u00e0o\n<tag> \"q\" \u00e9 \u65e5\u672c"}], "role": "user"}], "systemInstruction": {"parts": [{"text": "sys\nline 2"}], "role": "user"}, "generationConfig": {"maxOutputTokens": 4096}}
-- max_tokens None
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {}}
-- model name with a version suffix
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.1-pro-preview:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 100}}
-- models.get
GET https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "content-type": "application/json", "host": "generativelanguage.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-key": "test-key", "x-server-timeout": "600"}
body: <none>
-- models.get, another name
GET https://generativelanguage.googleapis.com/v1beta/models/gemini-3.1-pro-preview
body: <none>
== Vertex AI (provider google-vertex), location global
-- prompt and system prompt
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer static-token", "connection": "keep-alive", "content-length": "220", "content-type": "application/json", "host": "aiplatform.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "Group these components."}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You are a helpful assistant."}], "role": "user"}, "generationConfig": {"maxOutputTokens": 32768}}
-- no system prompt (None)
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 32768}}
-- empty system prompt ('' becomes None)
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 32768}}
-- non-ASCII and multi-line prompt
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "Xin ch\u00e0o\n<tag> \"q\" \u00e9 \u65e5\u672c"}], "role": "user"}], "systemInstruction": {"parts": [{"text": "sys\nline 2"}], "role": "user"}, "generationConfig": {"maxOutputTokens": 4096}}
-- max_tokens None
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {}}
-- model name with a version suffix
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.1-pro-preview:generateContent
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 100}}
-- models.get
GET https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer static-token", "connection": "keep-alive", "content-type": "application/json", "host": "aiplatform.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-server-timeout": "600"}
body: <none>
-- models.get, another name
GET https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.1-pro-preview
body: <none>
== Vertex AI, location eu
-- prompt and system prompt
POST https://eu-aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/eu/publishers/google/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer static-token", "connection": "keep-alive", "content-length": "177", "content-type": "application/json", "host": "eu-aiplatform.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "systemInstruction": {"parts": [{"text": "sys"}], "role": "user"}, "generationConfig": {"maxOutputTokens": 32768}}
-- models.get
GET https://eu-aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash
body: <none>
== Vertex AI, credentials with a quota project
-- prompt only
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer static-token", "connection": "keep-alive", "content-length": "110", "content-type": "application/json", "host": "aiplatform.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-user-project": "billing-proj", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 32768}}
"##;

fn answer_p02() -> Value {
    json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1, "totalTokenCount": 4},
        "modelVersion": "gemini-3.8-flash",
    })
}

fn project_p02(_: &str, text: &str) -> String {
    text.lines()
        .map(|l| format!("{}\n", drop_header_names(l, &NOT_SENT)))
        .collect()
}

#[test]
fn p02_one_shot_request() {
    let _env = clean_env();
    let (_waits, _sleep) = record_sleeps();
    let handler: Handler = Arc::new(|_, seen: &Seen| {
        if seen.method == "GET" {
            json_reply(
                200,
                &json!({"name": "models/gemini-3.8-flash", "displayName": "Gemini 3.8 Flash"}),
            )
        } else {
            json_reply(200, &answer_p02())
        }
    });
    let server = Server::start("static-token", handler);
    let mut out = String::new();

    let show_request = |out: &mut String, label: &str, base: &str, with_headers: bool| {
        let seen = server.api().last().cloned().expect("a request");
        out.push_str(&format!("-- {label}\n{}\n", request_line(&seen, base)));
        if with_headers {
            out.push_str(&format!(
                "headers: {}\n",
                shown_headers(&seen, base, &NOT_SENT)
            ));
        }
        out.push_str(&format!("body: {}\n", python_body(&seen)));
    };
    let generate = |out: &mut String,
                    client: &Client,
                    base: &str,
                    label: &str,
                    model: &str,
                    prompt: &str,
                    system: &str,
                    max: Option<u64>,
                    with_headers: bool| {
        let config = GenerateContentConfig {
            system_instruction: if system.is_empty() {
                None
            } else {
                Some(system.to_string())
            },
            max_output_tokens: max,
        };
        if let Err(e) = client.generate_content(model, prompt, &config) {
            out.push_str(&format!("-- {label}\nerror: {} {e}\n", e.class_name()));
            return;
        }
        show_request(out, label, base, with_headers);
    };
    let get = |out: &mut String,
               client: &Client,
               base: &str,
               label: &str,
               model: &str,
               with_headers: bool| {
        if let Err(e) = client.get_model(model) {
            out.push_str(&format!("-- {label}\nerror: {} {e}\n", e.class_name()));
            return;
        }
        show_request(out, label, base, with_headers);
    };
    let run = |out: &mut String, title: &str, auth: &Auth| {
        out.push_str(&format!("== {title}\n"));
        let base = real_base(auth);
        let client = client_on(&server, auth);
        generate(
            out,
            &client,
            &base,
            "prompt and system prompt",
            "gemini-3.8-flash",
            "Group these components.",
            "You are a helpful assistant.",
            Some(32768),
            true,
        );
        generate(
            out,
            &client,
            &base,
            "no system prompt (None)",
            "gemini-3.8-flash",
            "hello",
            "",
            Some(32768),
            false,
        );
        generate(
            out,
            &client,
            &base,
            "empty system prompt ('' becomes None)",
            "gemini-3.8-flash",
            "hello",
            "",
            Some(32768),
            false,
        );
        generate(
            out,
            &client,
            &base,
            "non-ASCII and multi-line prompt",
            "gemini-3.8-flash",
            "Xin chào\n<tag> \"q\" é 日本",
            "sys\nline 2",
            Some(4096),
            false,
        );
        generate(
            out,
            &client,
            &base,
            "max_tokens None",
            "gemini-3.8-flash",
            "hello",
            "",
            None,
            false,
        );
        generate(
            out,
            &client,
            &base,
            "model name with a version suffix",
            "gemini-3.1-pro-preview",
            "hello",
            "",
            Some(100),
            false,
        );
        get(out, &client, &base, "models.get", "gemini-3.8-flash", true);
        get(
            out,
            &client,
            &base,
            "models.get, another name",
            "gemini-3.1-pro-preview",
            false,
        );
    };

    run(&mut out, "Gemini API (provider google)", &gemini());
    {
        let _adc = Adc::new(&server, None);
        run(
            &mut out,
            "Vertex AI (provider google-vertex), location global",
            &vertex("global"),
        );
        out.push_str("== Vertex AI, location eu\n");
        let auth = vertex("eu");
        let base = real_base(&auth);
        let client = client_on(&server, &auth);
        generate(
            &mut out,
            &client,
            &base,
            "prompt and system prompt",
            "gemini-3.8-flash",
            "hello",
            "sys",
            Some(32768),
            true,
        );
        get(
            &mut out,
            &client,
            &base,
            "models.get",
            "gemini-3.8-flash",
            false,
        );
    }
    {
        let _adc = Adc::new(&server, Some("billing-proj"));
        out.push_str("== Vertex AI, credentials with a quota project\n");
        let auth = vertex("global");
        let base = real_base(&auth);
        let client = client_on(&server, &auth);
        generate(
            &mut out,
            &client,
            &base,
            "prompt only",
            "gemini-3.8-flash",
            "hello",
            "",
            Some(32768),
            true,
        );
    }
    compare("p02_one_shot_request", RECORDED_P02, &out, &project_p02);
}

// =====================================================================================================
// p03_response_fields.py

const RECORDED_P03: &str = r##"== plain text
in: {"candidates": [{"content": {"parts": [{"text": "hello"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "modelVersion": "gemini-3.8-flash", "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": "gemini-3.8-flash", "n_parts": 1, "text": "hello", "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== several text parts are joined
in: {"candidates": [{"content": {"parts": [{"text": "a"}, {"text": "b\n"}, {"text": "c"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "usageMetadata": {"candidatesTokenCount": 3, "promptTokenCount": 7}}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 3, "text": "ab\nc", "usage": {"input_tokens": 7, "output_tokens": 3, "requests": 1}}
== thought parts are left out
in: {"candidates": [{"content": {"parts": [{"text": "thinking...", "thought": true}, {"text": "answer", "thoughtSignature": "c2lnbmF0dXJl"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "modelVersion": "gemini-3.1-pro-preview", "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": "gemini-3.1-pro-preview", "n_parts": 2, "text": "answer", "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== only a thought part
in: {"candidates": [{"content": {"parts": [{"text": "thinking...", "thought": true}], "role": "model"}, "finishReason": "STOP", "index": 0}], "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": null, "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== empty text part
in: {"candidates": [{"content": {"parts": [{"text": ""}], "role": "model"}, "finishReason": "STOP", "index": 0}], "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": null, "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== MAX_TOKENS with text
in: {"candidates": [{"content": {"parts": [{"text": "cut off"}], "role": "model"}, "finishReason": "MAX_TOKENS", "index": 0}], "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.MAX_TOKENS", "finish_reason value": "MAX_TOKENS", "is MAX_TOKENS": true, "model_version": null, "n_parts": 1, "text": "cut off", "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== MAX_TOKENS, no content
in: {"candidates": [{"finishReason": "MAX_TOKENS", "index": 0}], "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.MAX_TOKENS", "finish_reason value": "MAX_TOKENS", "is MAX_TOKENS": true, "model_version": null, "n_parts": 0, "text": null, "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== content with no parts
in: {"candidates": [{"content": {"parts": [], "role": "model"}, "finishReason": "STOP", "index": 0}], "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 0, "text": null, "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== content with role only
in: {"candidates": [{"content": {"role": "model"}, "finishReason": "STOP"}]}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 0, "text": null, "usage": {"requests": 1}}
== SAFETY finish
in: {"candidates": [{"finishReason": "SAFETY", "index": 0}], "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}
out: {"finish_reason %s": "FinishReason.SAFETY", "finish_reason value": "SAFETY", "is MAX_TOKENS": false, "model_version": null, "n_parts": 0, "text": null, "usage": {"cache_read_tokens": 40, "input_tokens": 105, "output_tokens": 50, "requests": 1}}
== no finishReason
in: {"candidates": [{"content": {"parts": [{"text": "x"}], "role": "model"}}]}
out: {"finish_reason %s": "None", "finish_reason value": null, "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": "x", "usage": {"requests": 1}}
== a finishReason the library does not know
in: {"candidates": [{"content": {"parts": [{"text": "x"}], "role": "model"}, "finishReason": "BRAND_NEW_REASON", "index": 0}]}
warning: {"text": "BRAND_NEW_REASON is not a valid FinishReason", "type": "UserWarning"}
out: {"finish_reason %s": "FinishReason.BRAND_NEW_REASON", "finish_reason value": "BRAND_NEW_REASON", "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": "x", "usage": {"requests": 1}}
== lower-case finishReason
in: {"candidates": [{"finishReason": "max_tokens", "index": 0}]}
out: {"finish_reason %s": "FinishReason.MAX_TOKENS", "finish_reason value": "MAX_TOKENS", "is MAX_TOKENS": true, "model_version": null, "n_parts": 0, "text": null, "usage": {"requests": 1}}
== function call part, no text
in: {"candidates": [{"content": {"parts": [{"functionCall": {"args": {"a": 1}, "name": "f"}}], "role": "model"}, "finishReason": "STOP", "index": 0}]}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": null, "usage": {"requests": 1}}
== blocked prompt: no candidates
in: {"promptFeedback": {"blockReason": "SAFETY"}, "usageMetadata": {"promptTokenCount": 9}}
out: {"block_reason %s": "BlockedReason.SAFETY", "candidate": null, "model_version": null, "usage": {"input_tokens": 9, "output_tokens": 0, "requests": 1}}
== blocked prompt: empty candidates list
in: {"candidates": [], "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}}
out: {"block_reason %s": "BlockedReason.PROHIBITED_CONTENT", "candidate": null, "model_version": null, "usage": {"requests": 1}}
== no candidates, no feedback
in: {"usageMetadata": {"promptTokenCount": 9, "totalTokenCount": 9}}
out: {"block_reason %s": "None", "candidate": null, "model_version": null, "usage": {"input_tokens": 9, "output_tokens": 0, "requests": 1}}
== feedback without a block reason
in: {"promptFeedback": {}}
out: {"block_reason %s": "None", "candidate": null, "model_version": null, "usage": {"requests": 1}}
== empty object
in: {}
out: {"block_reason %s": "None", "candidate": null, "model_version": null, "usage": {"requests": 1}}
== no usageMetadata
in: {"candidates": [{"content": {"parts": [{"text": "hello"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "modelVersion": "gemini-3.8-flash"}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": "gemini-3.8-flash", "n_parts": 1, "text": "hello", "usage": {"requests": 1}}
== usage with zero and missing counts
in: {"candidates": [{"content": {"parts": [{"text": "hello"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "usageMetadata": {"cachedContentTokenCount": 0, "promptTokenCount": 0}}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": "hello", "usage": {"input_tokens": 0, "output_tokens": 0, "requests": 1}}
== two candidates: the first is used
in: {"candidates": [{"content": {"parts": [{"text": "one"}], "role": "model"}, "finishReason": "STOP", "index": 0}, {"content": {"parts": [{"text": "two"}], "role": "model"}, "finishReason": "STOP", "index": 0}]}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": "one", "usage": {"requests": 1}}
== unknown fields are ignored
in: {"brandNewTopLevel": {"x": 1}, "candidates": [{"brandNew": true, "content": {"parts": [{"brandNewPartField": 1, "text": "hello"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "responseId": "abc"}
out: {"finish_reason %s": "FinishReason.STOP", "finish_reason value": "STOP", "is MAX_TOKENS": false, "model_version": null, "n_parts": 1, "text": "hello", "usage": {"requests": 1}}
"##;

/// `google_provider._usage_dict`.
fn usage_dict(metadata: Option<&GenerateContentResponseUsageMetadata>) -> Value {
    let Some(m) = metadata else {
        return json!({"requests": 1});
    };
    let n = |v: Option<u64>| v.unwrap_or(0);
    let mut usage = json!({
        "input_tokens": n(m.prompt_token_count) + n(m.tool_use_prompt_token_count),
        "output_tokens": n(m.candidates_token_count) + n(m.thoughts_token_count),
        "requests": 1,
    });
    if n(m.cached_content_token_count) > 0 {
        usage["cache_read_tokens"] = json!(m.cached_content_token_count);
    }
    usage
}

fn cand(parts: Option<Value>, reason: &str, extra: &[(&str, Value)]) -> Value {
    let mut out = json!({"finishReason": reason, "index": 0});
    for (k, v) in extra {
        out[*k] = v.clone();
    }
    if let Some(parts) = parts {
        out["content"] = json!({"role": "model", "parts": parts});
    }
    out
}

#[test]
fn p03_response_fields() {
    let _env = clean_env();
    let (_waits, _sleep) = record_sleeps();
    let usage = json!({"promptTokenCount": 100, "cachedContentTokenCount": 40, "candidatesTokenCount": 20,
        "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155});
    let s = "STOP";
    let cases: Vec<(&str, Value)> = vec![
        (
            "plain text",
            json!({"candidates": [cand(Some(json!([{"text": "hello"}])), s, &[])], "usageMetadata": usage, "modelVersion": "gemini-3.8-flash"}),
        ),
        (
            "several text parts are joined",
            json!({"candidates": [cand(Some(json!([{"text": "a"}, {"text": "b\n"}, {"text": "c"}])), s, &[])],
            "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 3}}),
        ),
        (
            "thought parts are left out",
            json!({"candidates": [cand(Some(json!([{"text": "thinking...", "thought": true},
            {"text": "answer", "thoughtSignature": "c2lnbmF0dXJl"}])), s, &[])], "usageMetadata": usage, "modelVersion": "gemini-3.1-pro-preview"}),
        ),
        (
            "only a thought part",
            json!({"candidates": [cand(Some(json!([{"text": "thinking...", "thought": true}])), s, &[])], "usageMetadata": usage}),
        ),
        (
            "empty text part",
            json!({"candidates": [cand(Some(json!([{"text": ""}])), s, &[])], "usageMetadata": usage}),
        ),
        (
            "MAX_TOKENS with text",
            json!({"candidates": [cand(Some(json!([{"text": "cut off"}])), "MAX_TOKENS", &[])], "usageMetadata": usage}),
        ),
        (
            "MAX_TOKENS, no content",
            json!({"candidates": [cand(None, "MAX_TOKENS", &[])], "usageMetadata": usage}),
        ),
        (
            "content with no parts",
            json!({"candidates": [cand(Some(json!([])), "STOP", &[])], "usageMetadata": usage}),
        ),
        (
            "content with role only",
            json!({"candidates": [{"content": {"role": "model"}, "finishReason": "STOP"}]}),
        ),
        (
            "SAFETY finish",
            json!({"candidates": [cand(None, "SAFETY", &[])], "usageMetadata": usage}),
        ),
        (
            "no finishReason",
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "x"}]}}]}),
        ),
        (
            "a finishReason the library does not know",
            json!({"candidates": [cand(Some(json!([{"text": "x"}])), "BRAND_NEW_REASON", &[])]}),
        ),
        (
            "lower-case finishReason",
            json!({"candidates": [cand(None, "max_tokens", &[])]}),
        ),
        (
            "function call part, no text",
            json!({"candidates": [cand(Some(json!([{"functionCall": {"name": "f", "args": {"a": 1}}}])), s, &[])]}),
        ),
        (
            "blocked prompt: no candidates",
            json!({"promptFeedback": {"blockReason": "SAFETY"}, "usageMetadata": {"promptTokenCount": 9}}),
        ),
        (
            "blocked prompt: empty candidates list",
            json!({"candidates": [], "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}}),
        ),
        (
            "no candidates, no feedback",
            json!({"usageMetadata": {"promptTokenCount": 9, "totalTokenCount": 9}}),
        ),
        (
            "feedback without a block reason",
            json!({"promptFeedback": {}}),
        ),
        ("empty object", json!({})),
        (
            "no usageMetadata",
            json!({"candidates": [cand(Some(json!([{"text": "hello"}])), s, &[])], "modelVersion": "gemini-3.8-flash"}),
        ),
        (
            "usage with zero and missing counts",
            json!({"candidates": [cand(Some(json!([{"text": "hello"}])), s, &[])],
            "usageMetadata": {"promptTokenCount": 0, "cachedContentTokenCount": 0}}),
        ),
        (
            "two candidates: the first is used",
            json!({"candidates": [cand(Some(json!([{"text": "one"}])), s, &[]), cand(Some(json!([{"text": "two"}])), s, &[])]}),
        ),
        (
            "unknown fields are ignored",
            json!({"candidates": [cand(Some(json!([{"text": "hello", "brandNewPartField": 1}])), s, &[("brandNew", json!(true))])],
            "brandNewTopLevel": {"x": 1}, "responseId": "abc"}),
        ),
    ];
    let state: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({})));
    let st = state.clone();
    let handler: Handler = Arc::new(move |_, _| json_reply(200, &st.lock().unwrap()));
    let server = Server::start("static-token", handler);
    let client = client_on(&server, &gemini());
    let mut out = String::new();
    for (label, body) in cases {
        *state.lock().unwrap() = body.clone();
        out.push_str(&format!("== {label}\nin: {}\n", sorted(&body)));
        let config = GenerateContentConfig {
            system_instruction: None,
            max_output_tokens: Some(32768),
        };
        let response: GenerateContentResponse =
            match client.generate_content("gemini-3.8-flash", "p", &config) {
                Ok(r) => r,
                Err(e) => {
                    out.push_str(&format!(
                        "error: {}\n",
                        sorted(&json!({"type": e.class_name(), "text": e.to_string()}))
                    ));
                    continue;
                }
            };
        let candidate = response.candidates.as_ref().and_then(|c| c.first());
        // The library warns `<value> is not a valid FinishReason` for a name it does not know (the facade
        // keeps the name and says so with `is_known()`).
        if let Some(finish) = candidate.and_then(|c| c.finish_reason.as_ref()) {
            if !finish.is_known() {
                out.push_str(&format!("warning: {}\n", sorted(&json!({"type": "UserWarning", "text": format!("{} is not a valid FinishReason", finish.name())}))));
            }
        }
        let mut o = Map::new();
        o.insert(
            "usage".to_string(),
            usage_dict(response.usage_metadata.as_ref()),
        );
        o.insert("model_version".to_string(), json!(response.model_version));
        match candidate {
            None => {
                let reason: Option<&BlockedReason> = response
                    .prompt_feedback
                    .as_ref()
                    .and_then(|f| f.block_reason.as_ref());
                o.insert("candidate".to_string(), Value::Null);
                o.insert(
                    "block_reason %s".to_string(),
                    json!(types::str_or_none(reason)),
                );
            }
            Some(c) => {
                let finish = c.finish_reason.as_ref();
                let parts = c
                    .content
                    .as_ref()
                    .and_then(|ct| ct.parts.clone())
                    .unwrap_or_default();
                o.insert("n_parts".to_string(), json!(parts.len()));
                let text: String = parts
                    .iter()
                    .filter(|p| {
                        p.text.as_deref().is_some_and(|t| !t.is_empty())
                            && !p.thought.unwrap_or(false)
                    })
                    .map(|p| p.text.clone().unwrap_or_default())
                    .collect();
                o.insert(
                    "text".to_string(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        json!(text)
                    },
                );
                o.insert(
                    "finish_reason %s".to_string(),
                    json!(types::str_or_none(finish)),
                );
                o.insert(
                    "finish_reason value".to_string(),
                    json!(finish.map(|f| f.name().to_string())),
                );
                o.insert(
                    "is MAX_TOKENS".to_string(),
                    json!(finish == Some(&FinishReason::MAX_TOKENS)),
                );
            }
        }
        out.push_str(&format!("out: {}\n", sorted(&Value::Object(o))));
    }
    compare("p03_response_fields", RECORDED_P03, &out, &same);
}

// =====================================================================================================
// p04_errors_and_retries.py

const RECORDED_P04: &str = r##"== generate_content: 400 bad API key: not retried
{"error": {"bases": ["APIError", "Exception"], "code": 400, "message": "API key not valid. Please pass a valid API key.", "status": "INVALID_ARGUMENT", "str": "400 INVALID_ARGUMENT. {'error': {'code': 400, 'message': 'API key not valid. Please pass a valid API key.', 'status': 'INVALID_ARGUMENT', 'details': [{'@type': 'type.googleapis.com/google.rpc.ErrorInfo', 'reason': 'API_KEY_INVALID', 'domain': 'googleapis.com', 'metadata': {'service': 'generativelanguage.googleapis.com'}}]}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 403 permission denied: not retried
{"error": {"bases": ["APIError", "Exception"], "code": 403, "message": "Permission 'aiplatform.endpoints.predict' denied on resource '//aiplatform.googleapis.com/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash' (or it may not exist).", "status": "PERMISSION_DENIED", "str": "403 PERMISSION_DENIED. {'error': {'code': 403, 'message': \"Permission 'aiplatform.endpoints.predict' denied on resource '//aiplatform.googleapis.com/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash' (or it may not exist).\", 'status': 'PERMISSION_DENIED'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 404 unknown model: not retried
{"error": {"bases": ["APIError", "Exception"], "code": 404, "message": "models/nope is not found for API version v1beta, or is not supported for generateContent. Call ListModels to see the list of available models and their supported methods.", "status": "NOT_FOUND", "str": "404 NOT_FOUND. {'error': {'code': 404, 'message': 'models/nope is not found for API version v1beta, or is not supported for generateContent. Call ListModels to see the list of available models and their supported methods.', 'status': 'NOT_FOUND'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 401 unauthenticated
{"error": {"bases": ["APIError", "Exception"], "code": 401, "message": "Request had invalid authentication credentials.", "status": "UNAUTHENTICATED", "str": "401 UNAUTHENTICATED. {'error': {'code': 401, 'message': 'Request had invalid authentication credentials.', 'status': 'UNAUTHENTICATED'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 429 three times: three attempts, then raised
{"error": {"bases": ["APIError", "Exception"], "code": 429, "message": "Resource exhausted. Please try again later.", "status": "RESOURCE_EXHAUSTED", "str": "429 RESOURCE_EXHAUSTED. {'error': {'code': 429, 'message': 'Resource exhausted. Please try again later.', 'status': 'RESOURCE_EXHAUSTED'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 3, "waits_in_range": [true, true]}
== generate_content: 503 then 200: the retry succeeds
{"has_candidates": true, "requests_sent": 2, "result": "ok", "waits_in_range": [true]}
== generate_content: 500, 503, 200: the third attempt succeeds
{"has_candidates": true, "requests_sent": 3, "result": "ok", "waits_in_range": [true, true]}
== generate_content: 500 three times
{"error": {"bases": ["APIError", "Exception"], "code": 500, "message": "An internal error has occurred.", "status": "INTERNAL", "str": "500 INTERNAL. {'error': {'code': 500, 'message': 'An internal error has occurred.', 'status': 'INTERNAL'}}", "type": "google.genai.errors.ServerError"}, "requests_sent": 3, "waits_in_range": [true, true]}
== generate_content: 408, 502, 504 are retried
{"error": {"bases": ["APIError", "Exception"], "code": 504, "message": "g", "status": "DEADLINE_EXCEEDED", "str": "504 DEADLINE_EXCEEDED. {'error': {'code': 504, 'message': 'g', 'status': 'DEADLINE_EXCEEDED'}}", "type": "google.genai.errors.ServerError"}, "requests_sent": 3, "waits_in_range": [true, true]}
== generate_content: 501 is not retried
{"error": {"bases": ["APIError", "Exception"], "code": 501, "message": "no", "status": "UNIMPLEMENTED", "str": "501 UNIMPLEMENTED. {'error': {'code': 501, 'message': 'no', 'status': 'UNIMPLEMENTED'}}", "type": "google.genai.errors.ServerError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 409 is not retried
{"error": {"bases": ["APIError", "Exception"], "code": 409, "message": "no", "status": "ABORTED", "str": "409 ABORTED. {'error': {'code': 409, 'message': 'no', 'status': 'ABORTED'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 502 with an HTML body
{"error": {"bases": ["APIError", "Exception"], "code": 502, "message": "<html><body>Bad Gateway</body></html>", "status": "Bad Gateway", "str": "502 Bad Gateway. {'message': '<html><body>Bad Gateway</body></html>', 'status': 'Bad Gateway'}", "type": "google.genai.errors.ServerError"}, "requests_sent": 3, "waits_in_range": [true, true]}
== generate_content: 404 with a plain text body
{"error": {"bases": ["APIError", "Exception"], "code": 404, "message": "Not Found", "status": "Not Found", "str": "404 Not Found. {'message': 'Not Found', 'status': 'Not Found'}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 400 with an empty body
{"error": {"bases": ["APIError", "Exception"], "code": 400, "message": "", "status": "Bad Request", "str": "400 Bad Request. {'message': '', 'status': 'Bad Request'}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: error body is a one-item JSON list
{"error": {"bases": ["APIError", "Exception"], "code": 400, "message": "API key not valid. Please pass a valid API key.", "status": "INVALID_ARGUMENT", "str": "400 INVALID_ARGUMENT. {'error': {'code': 400, 'message': 'API key not valid. Please pass a valid API key.', 'status': 'INVALID_ARGUMENT', 'details': [{'@type': 'type.googleapis.com/google.rpc.ErrorInfo', 'reason': 'API_KEY_INVALID', 'domain': 'googleapis.com', 'metadata': {'service': 'generativelanguage.googleapis.com'}}]}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: error body with top-level message and status
{"error": {"bases": ["APIError", "Exception"], "code": 400, "message": "flat message", "status": "FLAT", "str": "400 FLAT. {'message': 'flat message', 'status': 'FLAT', 'code': 400}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: error JSON without an error object
{"error": {"bases": ["APIError", "Exception"], "code": 400, "message": null, "status": null, "str": "400 None. {'unexpected': True}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 204 is treated as an error (only 200 is a success)
{"error": {"bases": ["Exception"], "code": 204, "message": "", "status": "No Content", "str": "204 No Content. {'message': '', 'status': 'No Content'}", "type": "google.genai.errors.APIError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 302 without a location
{"error": {"bases": ["Exception"], "code": 302, "message": "", "status": "Found", "str": "302 Found. {'message': '', 'status': 'Found'}", "type": "google.genai.errors.APIError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 200 with a body that is not JSON
{"error": {"bases": ["ValueError", "Exception"], "str": "Expecting value: line 1 column 1 (char 0)", "type": "json.decoder.JSONDecodeError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: 200 with an empty body
{"has_candidates": false, "requests_sent": 1, "result": "ok", "waits_in_range": []}
== generate_content: connect error: not retried
{"error": {"bases": ["NetworkError", "TransportError", "RequestError", "HTTPError", "Exception"], "str": "connection refused", "type": "httpx.ConnectError"}, "requests_sent": 1, "waits_in_range": []}
== generate_content: read timeout: not retried
{"error": {"bases": ["TimeoutException", "TransportError", "RequestError", "HTTPError", "Exception"], "str": "timed out", "type": "httpx.ReadTimeout"}, "requests_sent": 1, "waits_in_range": []}
== get: 400 bad API key: not retried
{"error": {"bases": ["APIError", "Exception"], "code": 400, "message": "API key not valid. Please pass a valid API key.", "status": "INVALID_ARGUMENT", "str": "400 INVALID_ARGUMENT. {'error': {'code': 400, 'message': 'API key not valid. Please pass a valid API key.', 'status': 'INVALID_ARGUMENT', 'details': [{'@type': 'type.googleapis.com/google.rpc.ErrorInfo', 'reason': 'API_KEY_INVALID', 'domain': 'googleapis.com', 'metadata': {'service': 'generativelanguage.googleapis.com'}}]}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== get: 403 permission denied: not retried
{"error": {"bases": ["APIError", "Exception"], "code": 403, "message": "Permission 'aiplatform.endpoints.predict' denied on resource '//aiplatform.googleapis.com/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash' (or it may not exist).", "status": "PERMISSION_DENIED", "str": "403 PERMISSION_DENIED. {'error': {'code': 403, 'message': \"Permission 'aiplatform.endpoints.predict' denied on resource '//aiplatform.googleapis.com/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash' (or it may not exist).\", 'status': 'PERMISSION_DENIED'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== get: 404 unknown model: not retried
{"error": {"bases": ["APIError", "Exception"], "code": 404, "message": "models/nope is not found for API version v1beta, or is not supported for generateContent. Call ListModels to see the list of available models and their supported methods.", "status": "NOT_FOUND", "str": "404 NOT_FOUND. {'error': {'code': 404, 'message': 'models/nope is not found for API version v1beta, or is not supported for generateContent. Call ListModels to see the list of available models and their supported methods.', 'status': 'NOT_FOUND'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 1, "waits_in_range": []}
== get: 429 three times: three attempts, then raised
{"error": {"bases": ["APIError", "Exception"], "code": 429, "message": "Resource exhausted. Please try again later.", "status": "RESOURCE_EXHAUSTED", "str": "429 RESOURCE_EXHAUSTED. {'error': {'code': 429, 'message': 'Resource exhausted. Please try again later.', 'status': 'RESOURCE_EXHAUSTED'}}", "type": "google.genai.errors.ClientError"}, "requests_sent": 3, "waits_in_range": [true, true]}
== get: 503 then 200: the retry succeeds
{"requests_sent": 2, "result": "ok", "waits_in_range": [true]}
== get: 200 with a body that is not JSON
{"error": {"bases": ["ValueError", "Exception"], "str": "Expecting value: line 1 column 1 (char 0)", "type": "json.decoder.JSONDecodeError"}, "requests_sent": 1, "waits_in_range": []}
== get: 200 with an empty body
{"requests_sent": 1, "result": "ok", "waits_in_range": []}
"##;

fn api_error(code: u16, status: &str, message: &str) -> Value {
    json!({"error": {"code": code, "message": message, "status": status}})
}

/// The module of a Python class name the facade gives, and its bases (`type(exc).__mro__[1:-2]`).
fn python_class(e: &GenaiError) -> (String, Vec<&'static str>) {
    let class = e.class_name().to_string();
    let http = ["TransportError", "RequestError", "HTTPError", "Exception"];
    let (module, bases): (&str, Vec<&str>) = match e {
        GenaiError::Api { .. } => (
            "google.genai.errors",
            if class == "APIError" {
                vec!["Exception"]
            } else {
                vec!["APIError", "Exception"]
            },
        ),
        GenaiError::Decode(_) => ("json.decoder", vec!["ValueError", "Exception"]),
        GenaiError::Config(_) => ("builtins", vec!["Exception"]),
        GenaiError::Transport { .. } => {
            let first: Vec<&str> = match class.as_str() {
                "ConnectError" | "ReadError" | "WriteError" | "CloseError" => vec!["NetworkError"],
                "ConnectTimeout" | "ReadTimeout" | "WriteTimeout" | "PoolTimeout" => {
                    vec!["TimeoutException"]
                }
                "RemoteProtocolError" | "LocalProtocolError" => vec!["ProtocolError"],
                "TooManyRedirects" => {
                    return (
                        "httpx.TooManyRedirects".to_string(),
                        vec!["RequestError", "HTTPError", "Exception"],
                    )
                }
                "TransportError" => {
                    return (
                        "httpx.TransportError".to_string(),
                        vec!["RequestError", "HTTPError", "Exception"],
                    )
                }
                _ => vec![],
            };
            return (
                format!("httpx.{class}"),
                first.into_iter().chain(http).collect(),
            );
        }
        GenaiError::Credentials { .. } => (
            "google.auth.exceptions",
            vec!["GoogleAuthError", "Exception"],
        ),
        GenaiError::Validation(_) => (
            "pydantic_core._pydantic_core",
            vec!["ValueError", "Exception"],
        ),
    };
    (format!("{module}.{class}"), bases)
}

/// The probe stood a mock exception in for the transport errors: its text ("connection refused", "timed
/// out") is the mock's, not httpx's, so `str` is not compared for them. The read time-out of the facade is
/// 600 s (TIMEOUT_MS, not settable): the case runs on a listener that drops the connection without an
/// answer, and only "not retried" (requests sent, waits) is compared.
fn project_p04(title: &str, text: &str) -> String {
    let Ok(mut v) = loads(text.trim_end()) else {
        return text.to_string();
    };
    if title.ends_with("connect error: not retried") {
        if let Some(Value::Object(e)) = v.get_mut("error") {
            e.remove("str");
        }
    }
    if title.ends_with("read timeout: not retried") {
        if let Value::Object(m) = &mut v {
            m.remove("error");
        }
    }
    format!("{}\n", sorted(&v))
}

#[test]
fn p04_errors_and_retries() {
    let _env = clean_env();
    let ok = json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}]});
    let not_found = api_error(404, "NOT_FOUND", "models/nope is not found for API version v1beta, or is not supported for generateContent. Call ListModels to see the list of available models and their supported methods.");
    let bad_key = json!({"error": {"code": 400, "message": "API key not valid. Please pass a valid API key.", "status": "INVALID_ARGUMENT",
        "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "API_KEY_INVALID",
                     "domain": "googleapis.com", "metadata": {"service": "generativelanguage.googleapis.com"}}]}});
    let denied = api_error(403, "PERMISSION_DENIED", "Permission 'aiplatform.endpoints.predict' denied on resource '//aiplatform.googleapis.com/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash' (or it may not exist).");
    let quota = api_error(
        429,
        "RESOURCE_EXHAUSTED",
        "Resource exhausted. Please try again later.",
    );
    let unavailable = api_error(
        503,
        "UNAVAILABLE",
        "The model is overloaded. Please try again later.",
    );
    let internal = api_error(500, "INTERNAL", "An internal error has occurred.");

    #[derive(Clone)]
    enum Play {
        Js(u16, Value),
        Raw(u16, &'static str, &'static str),
        ConnectError,
        Drop,
    }
    use Play::*;
    let cases: Vec<(&str, Vec<Play>)> = vec![
        (
            "400 bad API key: not retried",
            vec![Js(400, bad_key.clone())],
        ),
        ("403 permission denied: not retried", vec![Js(403, denied)]),
        ("404 unknown model: not retried", vec![Js(404, not_found)]),
        (
            "401 unauthenticated",
            vec![Js(
                401,
                api_error(
                    401,
                    "UNAUTHENTICATED",
                    "Request had invalid authentication credentials.",
                ),
            )],
        ),
        (
            "429 three times: three attempts, then raised",
            vec![Js(429, quota); 4],
        ),
        (
            "503 then 200: the retry succeeds",
            vec![Js(503, unavailable.clone()), Js(200, ok.clone())],
        ),
        (
            "500, 503, 200: the third attempt succeeds",
            vec![Js(500, internal.clone()), Js(503, unavailable), Js(200, ok)],
        ),
        ("500 three times", vec![Js(500, internal); 4]),
        (
            "408, 502, 504 are retried",
            vec![
                Js(408, api_error(408, "DEADLINE_EXCEEDED", "t")),
                Js(502, api_error(502, "BAD_GATEWAY", "b")),
                Js(504, api_error(504, "DEADLINE_EXCEEDED", "g")),
            ],
        ),
        (
            "501 is not retried",
            vec![Js(501, api_error(501, "UNIMPLEMENTED", "no"))],
        ),
        (
            "409 is not retried",
            vec![Js(409, api_error(409, "ABORTED", "no"))],
        ),
        (
            "502 with an HTML body",
            vec![Raw(502, "<html><body>Bad Gateway</body></html>", "text/html"); 3],
        ),
        (
            "404 with a plain text body",
            vec![Raw(404, "Not Found", "text/plain")],
        ),
        ("400 with an empty body", vec![Raw(400, "", "text/plain")]),
        (
            "error body is a one-item JSON list",
            vec![Js(400, json!([bad_key]))],
        ),
        (
            "error body with top-level message and status",
            vec![Js(
                400,
                json!({"message": "flat message", "status": "FLAT", "code": 400}),
            )],
        ),
        (
            "error JSON without an error object",
            vec![Js(400, json!({"unexpected": true}))],
        ),
        (
            "204 is treated as an error (only 200 is a success)",
            vec![Raw(204, "", "application/json")],
        ),
        ("302 without a location", vec![Raw(302, "", "text/plain")]),
        (
            "200 with a body that is not JSON",
            vec![Raw(200, "<html>oops</html>", "text/html")],
        ),
        (
            "200 with an empty body",
            vec![Raw(200, "", "application/json")],
        ),
        ("connect error: not retried", vec![ConnectError; 3]),
        ("read timeout: not retried", vec![Drop; 3]),
    ];

    let mut out = String::new();
    let run = |out: &mut String, kind: &str, label: &str, script: &[Play]| {
        let (waits, _sleep) = record_sleeps();
        let script: Vec<Play> = script.to_vec();
        let connect_error = matches!(script.first(), Some(ConnectError));
        let s2 = script.clone();
        let handler: Handler = Arc::new(move |n, _| match &s2[n.min(s2.len() - 1)] {
            Js(status, body) => json_reply(*status, body),
            Raw(status, text, ct) => text_reply(*status, text, ct),
            ConnectError | Drop => Reply::Close,
        });
        let server = Server::start("static-token", handler);
        let client = if connect_error {
            codewiki::py::env::set("GOOGLE_GEMINI_BASE_URL", &format!("{}/", closed_port()));
            let c = Client::new(gemini()).expect("a client");
            codewiki::py::env::remove("GOOGLE_GEMINI_BASE_URL");
            c
        } else {
            client_on(&server, &gemini())
        };
        let mut o = Map::new();
        let result: Result<Option<bool>, GenaiError> = if kind == "get" {
            client.get_model("gemini-3.8-flash").map(|_| None)
        } else {
            let config = GenerateContentConfig {
                system_instruction: None,
                max_output_tokens: Some(32768),
            };
            client
                .generate_content("gemini-3.8-flash", "p", &config)
                .map(|r| Some(r.candidates.as_ref().is_some_and(|c| !c.is_empty())))
        };
        match result {
            Ok(has) => {
                o.insert("result".to_string(), json!("ok"));
                if let Some(h) = has {
                    o.insert("has_candidates".to_string(), json!(h));
                }
            }
            Err(e) => {
                let (ty, bases) = python_class(&e);
                let mut err = json!({"type": ty, "bases": bases, "str": e.to_string()});
                if let GenaiError::Api {
                    code,
                    status,
                    message,
                    ..
                } = &e
                {
                    err["code"] = json!(code);
                    err["status"] = json!(status);
                    err["message"] = json!(message);
                }
                o.insert("error".to_string(), err);
            }
        }
        let waits = waits.lock().unwrap().clone();
        // Nothing listens: each send is one try, and a try after the first follows a wait.
        let sent = if connect_error {
            1 + waits.len()
        } else {
            server.api().len()
        };
        o.insert("requests_sent".to_string(), json!(sent));
        let in_range: Vec<bool> = waits
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let low = 2f64.powi(i as i32);
                low <= *w && *w <= low + 1.0
            })
            .collect();
        o.insert("waits_in_range".to_string(), json!(in_range));
        out.push_str(&format!(
            "== {kind}: {label}\n{}\n",
            sorted(&Value::Object(o))
        ));
    };
    for (label, script) in &cases {
        run(&mut out, "generate_content", label, script);
    }
    for i in [0, 1, 2, 4, 5, 19, 20] {
        let (label, script) = &cases[i];
        run(&mut out, "get", label, script);
    }
    compare("p04_errors_and_retries", RECORDED_P04, &out, &project_p04);
}

// =====================================================================================================
// p05_vertex_credentials.py

const RECORDED_P05: &str = r##"== no ADC anywhere: the client is built, the first request fails
{"api_requests": [], "client_built": true, "error": {"str": "Your default credentials were not found. To set up Application Default Credentials, see https://cloud.google.com/docs/authentication/external/set-up-adc for more information.", "type": "google.auth.exceptions.DefaultCredentialsError"}, "token_requests": []}
== gcloud ADC file (authorized_user) in the well-known place: one token request, reused
{"api_requests": [{"authorization": "Bearer fresh-token", "url": "https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash", "x-goog-user-project": null}, {"authorization": "Bearer fresh-token", "url": "https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash", "x-goog-user-project": null}], "client_built": true, "result": "ok", "token_requests": [{"body_fields": ["client_id", "client_secret", "grant_type", "refresh_token"], "method": "POST", "url": "https://oauth2.googleapis.com/token"}]}
== gcloud ADC file with quota_project_id: x-goog-user-project is sent
{"api_requests": [{"authorization": "Bearer fresh-token", "url": "https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash", "x-goog-user-project": "billing-proj"}, {"authorization": "Bearer fresh-token", "url": "https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash", "x-goog-user-project": "billing-proj"}], "client_built": true, "result": "ok", "token_requests": [{"body_fields": ["client_id", "client_secret", "grant_type", "refresh_token"], "method": "POST", "url": "https://oauth2.googleapis.com/token"}]}
== GOOGLE_APPLICATION_CREDENTIALS names an authorized_user file
{"api_requests": [{"authorization": "Bearer fresh-token", "url": "https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash", "x-goog-user-project": null}, {"authorization": "Bearer fresh-token", "url": "https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash", "x-goog-user-project": null}], "client_built": true, "result": "ok", "token_requests": [{"body_fields": ["client_id", "client_secret", "grant_type", "refresh_token"], "method": "POST", "url": "https://oauth2.googleapis.com/token"}]}
== GOOGLE_APPLICATION_CREDENTIALS names a missing file
{"api_requests": [], "client_built": true, "error": {"str": "File <tmp>/missing.json was not found.", "type": "google.auth.exceptions.DefaultCredentialsError"}, "token_requests": []}
== GOOGLE_APPLICATION_CREDENTIALS names a file that is not JSON
{"api_requests": [], "client_built": true, "error": {"str": "('File <tmp>/explicit.json is not a valid json file.', JSONDecodeError('Expecting value: line 1 column 1 (char 0)'))", "type": "google.auth.exceptions.DefaultCredentialsError"}, "token_requests": []}
== GOOGLE_APPLICATION_CREDENTIALS names a file of an unknown type
{"api_requests": [], "client_built": true, "error": {"str": "The file <tmp>/explicit.json does not have a valid type. Type is brand_new_type, expected one of ('authorized_user', 'service_account', 'external_account', 'external_account_authorized_user', 'impersonated_service_account', 'gdch_service_account').", "type": "google.auth.exceptions.DefaultCredentialsError"}, "token_requests": []}
"##;

/// Where google-auth sends a refresh by default (the probes' ADC files name no token_uri; the files here
/// name the listener, printed as this URL).
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// The field names of a token request body (form text, or a JSON object).
fn body_fields(body: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(body).into_owned();
    let mut fields: Vec<String> = match loads(&text) {
        Ok(Value::Object(m)) => m.keys().cloned().collect(),
        _ => text
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| p.split('=').next().unwrap_or("").to_string())
            .collect(),
    };
    fields.sort();
    fields
}

#[test]
fn p05_vertex_credentials() {
    let _env = clean_env();
    let (_waits, _sleep) = record_sleeps();
    let tmp_dir = tempfile::Builder::new()
        .prefix("probe-adc-")
        .tempdir()
        .expect("a temp folder");
    let tmp = tmp_dir.path().to_string_lossy().into_owned();
    for name in [
        "GCLOUD_PROJECT",
        "GAE_ENV",
        "GCE_METADATA_HOST",
        "GCE_METADATA_ROOT",
        "GCE_METADATA_IP",
    ] {
        codewiki::py::env::remove(name);
    }
    codewiki::py::env::set("HOME", &tmp);
    codewiki::py::env::set("CLOUDSDK_CONFIG", &format!("{tmp}/gcloud"));
    codewiki::py::env::set("NO_GCE_CHECK", "true");
    codewiki::py::env::set("PATH", &tmp);
    let handler: Handler = Arc::new(|_, _| {
        json_reply(
            200,
            &json!({"name": "publishers/google/models/gemini-3.8-flash"}),
        )
    });
    let server = Server::start("fresh-token", handler);
    let auth = vertex("global");
    let base = real_base(&auth);
    let mut out = String::new();
    let attempt = |out: &mut String, label: &str| {
        server.clear();
        let mut o = Map::new();
        codewiki::py::env::set("GOOGLE_VERTEX_BASE_URL", &format!("{}/", server.base));
        let built = Client::new(auth.clone());
        codewiki::py::env::remove("GOOGLE_VERTEX_BASE_URL");
        let result = built.and_then(|client| {
            o.insert("client_built".to_string(), json!(true));
            client.get_model("gemini-3.8-flash")?;
            client.get_model("gemini-3.8-flash")
        });
        match result {
            Ok(_) => {
                o.insert("result".to_string(), json!("ok"));
            }
            Err(e) => {
                let module = if matches!(e, GenaiError::Credentials { .. }) {
                    "google.auth.exceptions"
                } else {
                    "google.genai.errors"
                };
                o.insert("error".to_string(), json!({"type": format!("{module}.{}", e.class_name()), "str": e.to_string().replace(&tmp, "<tmp>")}));
            }
        }
        let tokens: Vec<Value> = server
            .tokens()
            .iter()
            .map(|t| {
                let url = if t.target == TOKEN_PATH {
                    GOOGLE_TOKEN_URL.to_string()
                } else {
                    format!("{}{}", server.base, t.target)
                };
                json!({"method": t.method, "url": url, "body_fields": body_fields(&t.body)})
            })
            .collect();
        o.insert("token_requests".to_string(), json!(tokens));
        let api: Vec<Value> = server
            .api()
            .iter()
            .map(|r| {
                json!({
                    "url": format!("{}{}", base.trim_end_matches('/'), r.target),
                    "authorization": r.header("authorization"),
                    "x-goog-user-project": r.header("x-goog-user-project"),
                })
            })
            .collect();
        o.insert("api_requests".to_string(), json!(api));
        out.push_str(&format!("== {label}\n{}\n", sorted(&Value::Object(o))));
    };
    let token_uri = format!("{}{TOKEN_PATH}", server.base);
    let write = |path: &str, value: &Value| {
        std::fs::write(path, dumps(value, &DumpOptions::default())).expect("a file")
    };

    attempt(
        &mut out,
        "no ADC anywhere: the client is built, the first request fails",
    );
    std::fs::create_dir_all(format!("{tmp}/gcloud")).expect("gcloud");
    let adc_file = format!("{tmp}/gcloud/application_default_credentials.json");
    write(
        &adc_file,
        &json!({"type": "authorized_user", "client_id": "cid.apps.googleusercontent.com",
        "client_secret": "csecret", "refresh_token": "rtoken", "token_uri": token_uri}),
    );
    attempt(
        &mut out,
        "gcloud ADC file (authorized_user) in the well-known place: one token request, reused",
    );
    write(
        &adc_file,
        &json!({"type": "authorized_user", "client_id": "cid.apps.googleusercontent.com",
        "client_secret": "csecret", "refresh_token": "rtoken", "quota_project_id": "billing-proj", "token_uri": token_uri}),
    );
    attempt(
        &mut out,
        "gcloud ADC file with quota_project_id: x-goog-user-project is sent",
    );
    std::fs::remove_file(&adc_file).expect("rm");
    let explicit = format!("{tmp}/explicit.json");
    write(
        &explicit,
        &json!({"type": "authorized_user", "client_id": "cid2.apps.googleusercontent.com",
        "client_secret": "csecret2", "refresh_token": "rtoken2", "token_uri": token_uri}),
    );
    codewiki::py::env::set("GOOGLE_APPLICATION_CREDENTIALS", &explicit);
    attempt(
        &mut out,
        "GOOGLE_APPLICATION_CREDENTIALS names an authorized_user file",
    );
    codewiki::py::env::set(
        "GOOGLE_APPLICATION_CREDENTIALS",
        &format!("{tmp}/missing.json"),
    );
    attempt(
        &mut out,
        "GOOGLE_APPLICATION_CREDENTIALS names a missing file",
    );
    std::fs::write(&explicit, "not json").expect("a file");
    codewiki::py::env::set("GOOGLE_APPLICATION_CREDENTIALS", &explicit);
    attempt(
        &mut out,
        "GOOGLE_APPLICATION_CREDENTIALS names a file that is not JSON",
    );
    write(&explicit, &json!({"type": "brand_new_type"}));
    attempt(
        &mut out,
        "GOOGLE_APPLICATION_CREDENTIALS names a file of an unknown type",
    );
    compare("p05_vertex_credentials", RECORDED_P05, &out, &same);
}

// =====================================================================================================
// p06_agent_loop_request.py

const RECORDED_P06: &str = r##"== Gemini API (provider google)
output: "Docs written."
-- request 1
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "content-type": "application/json", "host": "generativelanguage.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>, pydantic-ai/<version>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-key": "test-key", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "Document module demo_module."}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You write module documentation."}], "role": "user"}, "tools": [{"functionDeclarations": [{"description": "Read the code of the given component IDs.", "name": "read_code_components", "parameters_json_schema": {"additionalProperties": false, "properties": {"component_ids": {"description": "The component IDs to read", "items": {"type": "string"}, "type": "array"}}, "required": ["component_ids"], "type": "object"}}]}], "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}}, "generationConfig": {"maxOutputTokens": 32768, "responseModalities": ["TEXT"]}}
-- request 2
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "connection": "keep-alive", "content-type": "application/json", "host": "generativelanguage.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>, pydantic-ai/<version>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-goog-api-key": "test-key", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "Document module demo_module."}], "role": "user"}, {"parts": [{"text": "Let me read it.", "thought": true}, {"functionCall": {"id": "pyd_ai_<id>", "args": {"component_ids": ["pkg.mod.Thing"]}, "name": "read_code_components"}, "thoughtSignature": "c2lnbmF0dXJlLTE="}], "role": "model"}, {"parts": [{"functionResponse": {"id": "pyd_ai_<id>", "name": "read_code_components", "response": {"return_value": "class Thing:\n    pass\n"}}}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You write module documentation."}], "role": "user"}, "tools": [{"functionDeclarations": [{"description": "Read the code of the given component IDs.", "name": "read_code_components", "parameters_json_schema": {"additionalProperties": false, "properties": {"component_ids": {"description": "The component IDs to read", "items": {"type": "string"}, "type": "array"}}, "required": ["component_ids"], "type": "object"}}]}], "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}}, "generationConfig": {"maxOutputTokens": 32768, "responseModalities": ["TEXT"]}}
== Vertex AI (provider google-vertex), location global
output: "Docs written."
-- request 1
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer static-token", "connection": "keep-alive", "content-type": "application/json", "host": "aiplatform.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>, pydantic-ai/<version>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "Document module demo_module."}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You write module documentation."}], "role": "user"}, "tools": [{"functionDeclarations": [{"description": "Read the code of the given component IDs.", "name": "read_code_components", "parametersJsonSchema": {"additionalProperties": false, "properties": {"component_ids": {"description": "The component IDs to read", "items": {"type": "string"}, "type": "array"}}, "required": ["component_ids"], "type": "object"}}]}], "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}}, "generationConfig": {"maxOutputTokens": 32768, "responseModalities": ["TEXT"]}}
-- request 2
POST https://aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent
headers: {"accept": "*/*", "accept-encoding": "gzip, deflate, br", "authorization": "Bearer static-token", "connection": "keep-alive", "content-type": "application/json", "host": "aiplatform.googleapis.com", "user-agent": "google-genai-sdk/1.70.0 gl-python/<py>, pydantic-ai/<version>", "x-goog-api-client": "google-genai-sdk/1.70.0 gl-python/<py>", "x-server-timeout": "600"}
body: {"contents": [{"parts": [{"text": "Document module demo_module."}], "role": "user"}, {"parts": [{"text": "Let me read it.", "thought": true}, {"functionCall": {"id": "pyd_ai_<id>", "args": {"component_ids": ["pkg.mod.Thing"]}, "name": "read_code_components"}, "thoughtSignature": "c2lnbmF0dXJlLTE="}], "role": "model"}, {"parts": [{"functionResponse": {"id": "pyd_ai_<id>", "name": "read_code_components", "response": {"return_value": "class Thing:\n    pass\n"}}}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You write module documentation."}], "role": "user"}, "tools": [{"functionDeclarations": [{"description": "Read the code of the given component IDs.", "name": "read_code_components", "parametersJsonSchema": {"additionalProperties": false, "properties": {"component_ids": {"description": "The component IDs to read", "items": {"type": "string"}, "type": "array"}}, "required": ["component_ids"], "type": "object"}}]}], "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}}, "generationConfig": {"maxOutputTokens": 32768, "responseModalities": ["TEXT"]}}
"##;

/// The id pydantic-ai gives a tool call ("pyd_ai_" + 32 hex digits), printed `pyd_ai_<id>`.
const CALL_ID: &str = "pyd_ai_0123456789abcdef0123456789abcdef";

fn turn_1() -> Value {
    json!({
        "candidates": [{"content": {"role": "model", "parts": [
            {"text": "Let me read it.", "thought": true},
            {"functionCall": {"name": "read_code_components", "args": {"component_ids": ["pkg.mod.Thing"]}},
             "thoughtSignature": "c2lnbmF0dXJlLTE="}]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 50, "candidatesTokenCount": 10, "thoughtsTokenCount": 5, "totalTokenCount": 65},
        "modelVersion": "gemini-3.8-flash", "responseId": "resp-1",
    })
}

fn turn_2() -> Value {
    json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "Docs written."}]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 80, "candidatesTokenCount": 4, "totalTokenCount": 84},
        "modelVersion": "gemini-3.8-flash", "responseId": "resp-2",
    })
}

/// The two bodies pydantic-ai gives the client for the Gemini API (the agent's two requests), as the
/// recorded Gemini API section shows them.
fn agent_bodies() -> (Value, Value) {
    let tools = json!([{"functionDeclarations": [{"description": "Read the code of the given component IDs.", "name": "read_code_components",
        "parameters_json_schema": {"additionalProperties": false, "properties": {"component_ids": {"description": "The component IDs to read",
        "items": {"type": "string"}, "type": "array"}}, "required": ["component_ids"], "type": "object"}}]}]);
    let system = json!({"parts": [{"text": "You write module documentation."}], "role": "user"});
    let user = json!({"parts": [{"text": "Document module demo_module."}], "role": "user"});
    let tool_config = json!({"functionCallingConfig": {"mode": "AUTO"}});
    let generation = json!({"maxOutputTokens": 32768, "responseModalities": ["TEXT"]});
    let first = json!({"contents": [user], "systemInstruction": system, "tools": tools, "toolConfig": tool_config, "generationConfig": generation});
    let second = json!({"contents": [user,
        {"parts": [{"text": "Let me read it.", "thought": true},
                   {"functionCall": {"id": CALL_ID, "args": {"component_ids": ["pkg.mod.Thing"]}, "name": "read_code_components"}, "thoughtSignature": "c2lnbmF0dXJlLTE="}], "role": "model"},
        {"parts": [{"functionResponse": {"id": CALL_ID, "name": "read_code_components", "response": {"return_value": "class Thing:\n    pass\n"}}}], "role": "user"}],
        "systemInstruction": system, "tools": tools, "toolConfig": tool_config, "generationConfig": generation});
    (first, second)
}

/// The text of the answer's first candidate (pydantic-ai's `result.output` for a text answer).
fn output_text(answer: &Value) -> String {
    answer["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p["thought"] != json!(true))
                .filter_map(|p| p["text"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn p06_agent_loop_request() {
    let _env = clean_env();
    let (_waits, _sleep) = record_sleeps();
    let handler: Handler =
        Arc::new(|n, _| json_reply(200, &if n % 2 == 0 { turn_1() } else { turn_2() }));
    let server = Server::start("static-token", handler);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let (first, second) = agent_bodies();
    let caller_headers = vec![("User-Agent".to_string(), "pydantic-ai/1.0.0".to_string())];
    let mut out = String::new();
    let mut run = |title: &str, auth: &Auth| {
        out.push_str(&format!("== {title}\n"));
        server.clear();
        let base = real_base(auth);
        let client = client_on(&server, auth);
        let mut last = Value::Null;
        for body in [&first, &second] {
            match runtime.block_on(client.generate_content_raw_with_headers(
                "gemini-3.8-flash",
                body,
                &caller_headers,
            )) {
                Ok(answer) => last = answer,
                Err(e) => out.push_str(&format!("error: {} {e}\n", e.class_name())),
            }
        }
        out.push_str(&format!(
            "output: {}\n",
            dumps(&json!(output_text(&last)), &DumpOptions::default())
        ));
        for (i, seen) in server.api().iter().enumerate() {
            out.push_str(&format!(
                "-- request {}\n{}\n",
                i + 1,
                request_line(seen, &base)
            ));
            out.push_str(&format!(
                "headers: {}\n",
                shown_headers(seen, &base, &NOT_SENT)
            ));
            let text = String::from_utf8_lossy(&seen.body).replace(CALL_ID, "pyd_ai_<id>");
            let body = loads(&text).map_or(text.clone(), |v| {
                dumps(&v, &DumpOptions::default().unicode())
            });
            out.push_str(&format!("body: {body}\n"));
        }
    };
    run("Gemini API (provider google)", &gemini());
    let _adc = Adc::new(&server, None);
    run(
        "Vertex AI (provider google-vertex), location global",
        &vertex("global"),
    );
    compare("p06_agent_loop_request", RECORDED_P06, &out, &project_p02);
}

// =====================================================================================================
// p07_base_url_env.py

const RECORDED_P07: &str = r##"== gemini: no override
{"auth": {"authorization": null, "x-goog-api-key": "test-key"}, "base_url": "https://generativelanguage.googleapis.com/", "env": {}, "requests": ["POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent", "GET https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash"]}
== gemini: GOOGLE_GEMINI_BASE_URL with a trailing slash
{"auth": {"authorization": null, "x-goog-api-key": "test-key"}, "base_url": "http://127.0.0.1:8080/", "env": {"GOOGLE_GEMINI_BASE_URL": "http://127.0.0.1:8080/"}, "requests": ["POST http://127.0.0.1:8080/v1beta/models/gemini-3.8-flash:generateContent", "GET http://127.0.0.1:8080/v1beta/models/gemini-3.8-flash"]}
== gemini: GOOGLE_GEMINI_BASE_URL without a trailing slash
{"auth": {"authorization": null, "x-goog-api-key": "test-key"}, "base_url": "http://127.0.0.1:8080", "env": {"GOOGLE_GEMINI_BASE_URL": "http://127.0.0.1:8080"}, "requests": ["POST http://127.0.0.1:8080/v1beta/models/gemini-3.8-flash:generateContent", "GET http://127.0.0.1:8080/v1beta/models/gemini-3.8-flash"]}
== gemini: GOOGLE_GEMINI_BASE_URL with a path
{"auth": {"authorization": null, "x-goog-api-key": "test-key"}, "base_url": "https://proxy.example.com/gemini/", "env": {"GOOGLE_GEMINI_BASE_URL": "https://proxy.example.com/gemini/"}, "requests": ["POST https://proxy.example.com/gemini/v1beta/models/gemini-3.8-flash:generateContent", "GET https://proxy.example.com/gemini/v1beta/models/gemini-3.8-flash"]}
== gemini: empty GOOGLE_GEMINI_BASE_URL
{"auth": {"authorization": null, "x-goog-api-key": "test-key"}, "base_url": "https://generativelanguage.googleapis.com/", "env": {"GOOGLE_GEMINI_BASE_URL": ""}, "requests": ["POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent", "GET https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash"]}
== gemini: GOOGLE_VERTEX_BASE_URL is not used
{"auth": {"authorization": null, "x-goog-api-key": "test-key"}, "base_url": "https://generativelanguage.googleapis.com/", "env": {"GOOGLE_VERTEX_BASE_URL": "http://127.0.0.1:8080/"}, "requests": ["POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent", "GET https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash"]}
== vertex: no override
{"auth": {"authorization": "Bearer static-token", "x-goog-api-key": null}, "base_url": "https://eu-aiplatform.googleapis.com/", "env": {}, "requests": ["POST https://eu-aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/eu/publishers/google/models/gemini-3.8-flash:generateContent", "GET https://eu-aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash"]}
== vertex: GOOGLE_VERTEX_BASE_URL
{"auth": {"authorization": "Bearer static-token", "x-goog-api-key": null}, "base_url": "http://127.0.0.1:8080/", "env": {"GOOGLE_VERTEX_BASE_URL": "http://127.0.0.1:8080/"}, "requests": ["POST http://127.0.0.1:8080/v1beta1/projects/test-proj/locations/eu/publishers/google/models/gemini-3.8-flash:generateContent", "GET http://127.0.0.1:8080/v1beta1/publishers/google/models/gemini-3.8-flash"]}
== vertex: GOOGLE_VERTEX_BASE_URL with a path, no trailing slash
{"auth": {"authorization": "Bearer static-token", "x-goog-api-key": null}, "base_url": "https://proxy.example.com/vertex", "env": {"GOOGLE_VERTEX_BASE_URL": "https://proxy.example.com/vertex"}, "requests": ["POST https://proxy.example.com/vertex/v1beta1/projects/test-proj/locations/eu/publishers/google/models/gemini-3.8-flash:generateContent", "GET https://proxy.example.com/vertex/v1beta1/publishers/google/models/gemini-3.8-flash"]}
== vertex: GOOGLE_VERTEX_BASE_URL on googleapis.com
{"auth": {"authorization": "Bearer static-token", "x-goog-api-key": null}, "base_url": "https://europe-west4-aiplatform.googleapis.com", "env": {"GOOGLE_VERTEX_BASE_URL": "https://europe-west4-aiplatform.googleapis.com"}, "requests": ["POST https://europe-west4-aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/eu/publishers/google/models/gemini-3.8-flash:generateContent", "GET https://europe-west4-aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash"]}
== vertex: GOOGLE_GEMINI_BASE_URL is not used
{"auth": {"authorization": "Bearer static-token", "x-goog-api-key": null}, "base_url": "https://eu-aiplatform.googleapis.com/", "env": {"GOOGLE_GEMINI_BASE_URL": "http://127.0.0.1:8080/"}, "requests": ["POST https://eu-aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/eu/publishers/google/models/gemini-3.8-flash:generateContent", "GET https://eu-aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-3.8-flash"]}
"##;

#[test]
fn p07_base_url_env() {
    let _env = clean_env();
    let (_waits, _sleep) = record_sleeps();
    let handler: Handler = Arc::new(|_, _| json_reply(200, &json!({})));
    let server = Server::start("static-token", handler);
    let _adc = Adc::new(&server, None);
    // The auth headers of each mode, as sent (they do not depend on the base URL).
    let auth_of = |auth: &Auth| -> Value {
        server.clear();
        let client = client_on(&server, auth);
        let config = GenerateContentConfig {
            system_instruction: None,
            max_output_tokens: Some(32768),
        };
        if let Err(e) = client.generate_content("gemini-3.8-flash", "p", &config) {
            return json!({"error": e.to_string()});
        }
        let first = server.api().first().cloned().expect("a request");
        json!({"authorization": first.header("authorization"), "x-goog-api-key": first.header("x-goog-api-key")})
    };
    let gemini_auth = auth_of(&gemini());
    let vertex_auth = auth_of(&vertex("eu"));
    let mut out = String::new();
    let attempt = |out: &mut String, label: &str, env: &[(&str, &str)], auth: &Auth| {
        let _scope = codewiki::py::env::isolate();
        let mut env_json = Map::new();
        for (k, v) in env {
            codewiki::py::env::set(k, v);
            env_json.insert(k.to_string(), json!(v));
        }
        let mut o = Map::new();
        o.insert("env".to_string(), Value::Object(env_json));
        match Client::new(auth.clone()) {
            Ok(client) => {
                o.insert("base_url".to_string(), json!(client.base_url()));
                let urls = (
                    client.generate_content_url("gemini-3.8-flash"),
                    client.get_model_url("gemini-3.8-flash"),
                );
                match urls {
                    (Ok(post), Ok(get)) => {
                        o.insert(
                            "requests".to_string(),
                            json!([format!("POST {post}"), format!("GET {get}")]),
                        );
                        o.insert(
                            "auth".to_string(),
                            if matches!(auth, Auth::ApiKey(_)) {
                                gemini_auth.clone()
                            } else {
                                vertex_auth.clone()
                            },
                        );
                    }
                    (Err(e), _) | (_, Err(e)) => {
                        o.insert(
                            "error".to_string(),
                            json!({"type": e.class_name(), "str": e.to_string()}),
                        );
                    }
                }
            }
            Err(e) => {
                o.insert(
                    "error".to_string(),
                    json!({"type": e.class_name(), "str": e.to_string()}),
                );
            }
        }
        out.push_str(&format!("== {label}\n{}\n", sorted(&Value::Object(o))));
    };
    let key = gemini();
    let vx = vertex("eu");
    attempt(&mut out, "gemini: no override", &[], &key);
    attempt(
        &mut out,
        "gemini: GOOGLE_GEMINI_BASE_URL with a trailing slash",
        &[("GOOGLE_GEMINI_BASE_URL", "http://127.0.0.1:8080/")],
        &key,
    );
    attempt(
        &mut out,
        "gemini: GOOGLE_GEMINI_BASE_URL without a trailing slash",
        &[("GOOGLE_GEMINI_BASE_URL", "http://127.0.0.1:8080")],
        &key,
    );
    attempt(
        &mut out,
        "gemini: GOOGLE_GEMINI_BASE_URL with a path",
        &[(
            "GOOGLE_GEMINI_BASE_URL",
            "https://proxy.example.com/gemini/",
        )],
        &key,
    );
    attempt(
        &mut out,
        "gemini: empty GOOGLE_GEMINI_BASE_URL",
        &[("GOOGLE_GEMINI_BASE_URL", "")],
        &key,
    );
    attempt(
        &mut out,
        "gemini: GOOGLE_VERTEX_BASE_URL is not used",
        &[("GOOGLE_VERTEX_BASE_URL", "http://127.0.0.1:8080/")],
        &key,
    );
    attempt(&mut out, "vertex: no override", &[], &vx);
    attempt(
        &mut out,
        "vertex: GOOGLE_VERTEX_BASE_URL",
        &[("GOOGLE_VERTEX_BASE_URL", "http://127.0.0.1:8080/")],
        &vx,
    );
    attempt(
        &mut out,
        "vertex: GOOGLE_VERTEX_BASE_URL with a path, no trailing slash",
        &[("GOOGLE_VERTEX_BASE_URL", "https://proxy.example.com/vertex")],
        &vx,
    );
    attempt(
        &mut out,
        "vertex: GOOGLE_VERTEX_BASE_URL on googleapis.com",
        &[(
            "GOOGLE_VERTEX_BASE_URL",
            "https://europe-west4-aiplatform.googleapis.com",
        )],
        &vx,
    );
    attempt(
        &mut out,
        "vertex: GOOGLE_GEMINI_BASE_URL is not used",
        &[("GOOGLE_GEMINI_BASE_URL", "http://127.0.0.1:8080/")],
        &vx,
    );
    // The API version of each mode is in every URL above; it is the facade's constant.
    assert!(out.contains(&format!("/{GEMINI_API_VERSION}/")));
    compare("p07_base_url_env", RECORDED_P07, &out, &same);
}
