//! Probe tests of the facade `codewiki::deps::anthropic` (the Python package `anthropic` 0.67.0).
//!
//! One test per probe recorded on the Python package `anthropic` (p01_client_init, p02_models_list, p03_retries).
//! Each test runs every case of its probe against the facade, prints the case as the probe prints it
//! (`json.dumps(.., sort_keys=True)`), and compares with the line the probe printed with the REAL library
//! (`recorded.json`), byte for byte.
//!
//! No network: the server the probes used is a small listener on 127.0.0.1 here (std only), reached
//! through `ANTHROPIC_BASE_URL` set under `py::env::isolate()`, as the probes did. The sleep and the
//! random number of the retry loop are replaced through the facade's seams `SLEEP` and `RANDOM`, as the
//! probes replaced `anthropic._base_client.time` and `.random`.
//!
//! What the facade cannot show is taken out of BOTH sides before the comparison ("projection"), and only
//! that:
//! - the result of a call that did not raise (`ids`, `type`): `models_list` throws it away (contract);
//! - the headers that describe the Python SDK (`x-stainless-*`, also `x-stainless-retry-count`) and
//!   `accept-encoding`, `connection`, `user-agent` of the request (the facade spec says so);
//! - the class bases of an error: only `isinstance(e, AnthropicError)` is kept (`is_anthropic_error`);
//! - in p01, `accept` and `content_type` of the client's default headers: the facade has no accessor
//!   for them (the `accept` header that goes out is checked by p02's "request" case).
//! In p01, `str(client.base_url)` is printed as httpx prints it (a `/` added after a path that does not
//! end in one), as the contract of `base_url()` says.
//!
//! The recorded output of p02 keeps only its last 20,000 characters: its first ten cases were cut. Their
//! lines (`P02_CUT`) come from a second run of those ten cases on the old library.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codewiki::deps::anthropic::{
    Anthropic, AnthropicError, RandomFn, SleepFn, ANTHROPIC_VERSION, DEFAULT_CONNECT_TIMEOUT_SECS,
    MAX_REDIRECTS, RANDOM, SLEEP, USER_AGENT,
};
use codewiki::py::exceptions::PyException;
use codewiki::py::json::{dumps, loads, DumpOptions};
use serde_json::{json, Map, Value};

// ---------------------------------------------------------------- printing and comparing

/// `json.dumps(x, sort_keys=True, ensure_ascii=False)` (p01, p02).
fn print_unicode(v: &Value) -> String {
    dumps(v, &DumpOptions::default().sorted().unicode())
}

/// `json.dumps(x, sort_keys=True)` (p03).
fn print_ascii(v: &Value) -> String {
    dumps(v, &DumpOptions::default().sorted())
}

fn obj(v: &mut Value) -> &mut Map<String, Value> {
    v.as_object_mut().expect("a JSON object")
}

/// The recorded line of `case` among `lines`.
fn recorded<'a>(lines: &'a [&'a str], case: &str) -> &'a str {
    lines
        .iter()
        .find(|l| {
            loads(l).ok().and_then(|v| v.get("case").cloned())
                == Some(Value::String(case.to_string()))
        })
        .unwrap_or_else(|| panic!("no recorded line for the case {case:?}"))
}

/// Collects the cases whose line differs, so that one test shows every failing case at once.
#[derive(Default)]
struct Report {
    cases: usize,
    failures: Vec<String>,
}

impl Report {
    fn check(&mut self, case: &str, expected: String, actual: String) {
        self.cases += 1;
        if expected != actual {
            self.failures.push(format!(
                "case {case:?}\n  expected: {expected}\n  actual:   {actual}"
            ));
        }
    }

    fn finish(self, probe: &str, total: usize) {
        assert_eq!(self.cases, total, "{probe}: every case of the probe is run");
        assert!(
            self.failures.is_empty(),
            "{probe}: {} of {} cases differ from the recorded output:\n{}",
            self.failures.len(),
            self.cases,
            self.failures.join("\n")
        );
    }
}

// ---------------------------------------------------------------- the environment of one case

/// The probes' environment: every `ANTHROPIC_*` variable removed, then `env` set. Under
/// `py::env::isolate()`, so the real environment is not touched.
fn clean_env(env: &[(&str, &str)]) -> codewiki::py::env::EnvGuard {
    let guard = codewiki::py::env::isolate();
    let names: Vec<String> = codewiki::py::env::vars()
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| k.starts_with("ANTHROPIC_"))
        .collect();
    for name in names {
        codewiki::py::env::remove(&name);
    }
    for (k, v) in env {
        codewiki::py::env::set(k, v);
    }
    guard
}

fn env_json(env: &[(&str, &str)]) -> Value {
    let mut m = Map::new();
    for (k, v) in env {
        m.insert(k.to_string(), json!(v));
    }
    Value::Object(m)
}

// ---------------------------------------------------------------- the local server

/// One request the server saw.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: String,
    /// names in lower case; a later header of the same name wins, as in the probe's dict
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// What the server answers to one request (`n`: its number, from 0).
type Answer = Arc<dyn Fn(usize, &Seen) -> Step + Send + Sync>;

enum Step {
    Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// close the connection with no answer (p03 "close")
    Close,
    /// answer 200 after 1.5 s (p03 "hang")
    Hang(Vec<u8>),
}

struct Server {
    url: String,
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
}

impl Server {
    fn start(answer: Answer) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
        let addr = listener.local_addr().expect("the listener's address");
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen2, stop2) = (seen.clone(), stop.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let (seen, answer) = (seen2.clone(), answer.clone());
                std::thread::spawn(move || handle(conn, &seen, &answer));
            }
        });
        Server {
            url: format!("http://{addr}"),
            addr,
            seen,
            stop,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Request Entity Too Large",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

fn handle(mut conn: TcpStream, seen: &Mutex<Vec<Seen>>, answer: &Answer) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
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
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.splitn(3, ' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| {
            (
                k.to_ascii_lowercase(),
                v.trim_matches([' ', '\t']).to_string(),
            )
        })
        .collect();
    let length: usize = headers
        .iter()
        .rev()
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
    let request = Seen {
        method,
        path,
        query,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let n = {
        let mut seen = seen.lock().unwrap();
        seen.push(request.clone());
        seen.len() - 1
    };
    let (status, headers, body) = match answer(n, &request) {
        Step::Close => {
            let _ = conn.shutdown(Shutdown::Both);
            return;
        }
        Step::Hang(body) => {
            std::thread::sleep(Duration::from_millis(1500));
            (200, vec![], body)
        }
        Step::Reply {
            status,
            headers,
            body,
        } => (status, headers, body),
    };
    let mut out = format!("HTTP/1.1 {status} {}\r\n", reason(status)).into_bytes();
    for (k, v) in &headers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&body);
    let _ = conn.write_all(&out);
    let _ = conn.flush();
}

/// A port nothing listens on.
fn closed_port_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
    let addr = listener.local_addr().expect("the listener's address");
    drop(listener);
    format!("http://{addr}")
}

// ---------------------------------------------------------------- p01_client_init

const P01_RECORDED: &[&str] = &[
    r##"{"version": "0.67.0"}"##,
    r##"{"args": {"api_key": "sk-ant-test"}, "case": "key given, clean env", "env": {}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-test", "auth_headers": {"X-Api-Key": "sk-ant-test"}, "auth_token": null, "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": "sk-ant-test"}, "case": "key given, env key too (the argument wins)", "env": {"ANTHROPIC_API_KEY": "sk-ant-env"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-test", "auth_headers": {"X-Api-Key": "sk-ant-test"}, "auth_token": null, "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": "sk-ant-test"}, "case": "key given, env auth token (both are kept)", "env": {"ANTHROPIC_AUTH_TOKEN": "tok-env"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-test", "auth_headers": {"Authorization": "Bearer tok-env", "X-Api-Key": "sk-ant-test"}, "auth_token": "tok-env", "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": "sk-ant-test"}, "case": "key given, env base url", "env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:9/proxy"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-test", "auth_headers": {"X-Api-Key": "sk-ant-test"}, "auth_token": null, "base_url": "http://127.0.0.1:9/proxy/", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": "sk-ant-test"}, "case": "key given, env base url with trailing slash", "env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:9/proxy/"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-test", "auth_headers": {"X-Api-Key": "sk-ant-test"}, "auth_token": null, "base_url": "http://127.0.0.1:9/proxy/", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": "sk-ant-test"}, "case": "key given, env base url without path", "env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:9"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-test", "auth_headers": {"X-Api-Key": "sk-ant-test"}, "auth_token": null, "base_url": "http://127.0.0.1:9", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": "sk-ant-test"}, "case": "key given, env base url empty string", "env": {"ANTHROPIC_BASE_URL": ""}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-test", "auth_headers": {"X-Api-Key": "sk-ant-test"}, "auth_token": null, "base_url": "", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": " sk-ant-té st "}, "case": "key with spaces and non-ASCII", "env": {}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": " sk-ant-té st ", "auth_headers": {"X-Api-Key": " sk-ant-té st "}, "auth_token": null, "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": null}, "case": "key None, clean env (no error yet)", "env": {}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": null, "auth_headers": {}, "auth_token": null, "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": null}, "case": "key None, env key", "env": {"ANTHROPIC_API_KEY": "sk-ant-env"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-env", "auth_headers": {"X-Api-Key": "sk-ant-env"}, "auth_token": null, "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": null}, "case": "key None, env key empty string", "env": {"ANTHROPIC_API_KEY": ""}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "", "auth_headers": {"X-Api-Key": ""}, "auth_token": null, "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {"api_key": ""}, "case": "key empty string, env key (empty is not None: kept)", "env": {"ANTHROPIC_API_KEY": "sk-ant-env"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "", "auth_headers": {"X-Api-Key": ""}, "auth_token": null, "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
    r##"{"args": {}, "case": "no argument at all, env key and token", "env": {"ANTHROPIC_API_KEY": "sk-ant-env", "ANTHROPIC_AUTH_TOKEN": "tok-env"}, "result": {"accept": "application/json", "anthropic_version": "2023-06-01", "api_key": "sk-ant-env", "auth_headers": {"Authorization": "Bearer tok-env", "X-Api-Key": "sk-ant-env"}, "auth_token": "tok-env", "base_url": "https://api.anthropic.com", "content_type": "application/json", "follow_redirects": true, "max_retries": 2, "raised": false, "timeout": {"connect": 5.0, "pool": 600, "read": 600, "write": 600}, "user_agent": "Anthropic/Python 0.67.0"}}"##,
];

/// `str(client.base_url)`: httpx adds a `/` after a path that does not end in one.
fn python_base_url(text: &str) -> String {
    let after_scheme = match text.find("://") {
        Some(i) => &text[i + 3..],
        None => return text.to_string(),
    };
    match after_scheme.find('/') {
        Some(_) if !text.ends_with('/') => format!("{text}/"),
        _ => text.to_string(),
    }
}

/// What probe p01 prints for one client, minus `accept` and `content_type` (no accessor).
fn p01_result(c: &Anthropic) -> Value {
    let mut auth = Map::new();
    for (k, v) in c.auth_headers() {
        auth.insert(k.to_string(), json!(v));
    }
    let secs = c.timeout().as_secs();
    json!({
        "raised": false,
        "api_key": c.api_key(),
        "auth_token": c.auth_token(),
        "base_url": python_base_url(c.base_url()),
        "max_retries": c.max_retries(),
        "auth_headers": Value::Object(auth),
        "user_agent": USER_AGENT,
        "timeout": {"connect": DEFAULT_CONNECT_TIMEOUT_SECS as f64, "read": secs, "write": secs, "pool": secs},
        "anthropic_version": ANTHROPIC_VERSION,
        "follow_redirects": MAX_REDIRECTS > 0,
    })
}

fn p01_project(line: &str) -> String {
    let mut v = loads(line).expect("a recorded JSON line");
    let result = obj(obj(&mut v).get_mut("result").expect("result"));
    result.remove("accept");
    result.remove("content_type");
    print_unicode(&v)
}

/// `api_key`: `None` = the argument not given at all (the last case), `Some(None)` = `api_key=None`.
fn p01_show(report: &mut Report, case: &str, env: &[(&str, &str)], api_key: Option<Option<&str>>) {
    let line = {
        let _env = clean_env(env);
        let client = Anthropic::new(api_key.flatten());
        let args = match api_key {
            None => json!({}),
            Some(k) => json!({ "api_key": k }),
        };
        print_unicode(
            &json!({"case": case, "env": env_json(env), "args": args, "result": p01_result(&client)}),
        )
    };
    report.check(case, p01_project(recorded(P01_RECORDED, case)), line);
}

#[test]
fn p01_client_init() {
    let version = USER_AGENT
        .strip_prefix("Anthropic/Python ")
        .unwrap_or(USER_AGENT);
    let mut r = Report::default();
    r.check(
        "version",
        P01_RECORDED[0].to_string(),
        dumps(&json!({ "version": version }), &DumpOptions::default()),
    );
    p01_show(
        &mut r,
        "key given, clean env",
        &[],
        Some(Some("sk-ant-test")),
    );
    p01_show(
        &mut r,
        "key given, env key too (the argument wins)",
        &[("ANTHROPIC_API_KEY", "sk-ant-env")],
        Some(Some("sk-ant-test")),
    );
    p01_show(
        &mut r,
        "key given, env auth token (both are kept)",
        &[("ANTHROPIC_AUTH_TOKEN", "tok-env")],
        Some(Some("sk-ant-test")),
    );
    p01_show(
        &mut r,
        "key given, env base url",
        &[("ANTHROPIC_BASE_URL", "http://127.0.0.1:9/proxy")],
        Some(Some("sk-ant-test")),
    );
    p01_show(
        &mut r,
        "key given, env base url with trailing slash",
        &[("ANTHROPIC_BASE_URL", "http://127.0.0.1:9/proxy/")],
        Some(Some("sk-ant-test")),
    );
    p01_show(
        &mut r,
        "key given, env base url without path",
        &[("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")],
        Some(Some("sk-ant-test")),
    );
    p01_show(
        &mut r,
        "key given, env base url empty string",
        &[("ANTHROPIC_BASE_URL", "")],
        Some(Some("sk-ant-test")),
    );
    p01_show(
        &mut r,
        "key with spaces and non-ASCII",
        &[],
        Some(Some(" sk-ant-té st ")),
    );
    p01_show(
        &mut r,
        "key None, clean env (no error yet)",
        &[],
        Some(None),
    );
    p01_show(
        &mut r,
        "key None, env key",
        &[("ANTHROPIC_API_KEY", "sk-ant-env")],
        Some(None),
    );
    p01_show(
        &mut r,
        "key None, env key empty string",
        &[("ANTHROPIC_API_KEY", "")],
        Some(None),
    );
    p01_show(
        &mut r,
        "key empty string, env key (empty is not None: kept)",
        &[("ANTHROPIC_API_KEY", "sk-ant-env")],
        Some(Some("")),
    );
    p01_show(
        &mut r,
        "no argument at all, env key and token",
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-env"),
            ("ANTHROPIC_AUTH_TOKEN", "tok-env"),
        ],
        None,
    );
    r.finish("p01_client_init", P01_RECORDED.len());
}

// ---------------------------------------------------------------- p02_models_list

/// The ten first cases of p02, cut from `recorded.json`: taken from a second run on
/// the old library, in the probe's own printing.
const P02_CUT: &[&str] = &[
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "request", "env": {}, "key": "sk-ant-test", "requests": [{"body": "", "headers": {"accept": "application/json", "accept-encoding": "gzip, deflate, br", "anthropic-version": "2023-06-01", "connection": "keep-alive", "host": "<host>", "user-agent": "Anthropic/Python 0.67.0", "x-api-key": "sk-ant-test"}, "method": "GET", "path": "/v1/models", "query": "limit=1", "sdk_headers": ["x-stainless-arch", "x-stainless-async", "x-stainless-lang", "x-stainless-os", "x-stainless-package-version", "x-stainless-read-timeout", "x-stainless-retry-count", "x-stainless-runtime", "x-stainless-runtime-version", "x-stainless-timeout"]}], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "<server>/proxy", "case": "base url with a path", "env": {}, "key": "sk-ant-test", "requests": ["GET /proxy/v1/models?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "<server>/proxy/", "case": "base url with a path and trailing slash", "env": {}, "key": "sk-ant-test", "requests": ["GET /proxy/v1/models?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "<server>/v1", "case": "base url that already ends in /v1", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/v1/models?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "<server>/proxy?tenant=a", "case": "base url with a query", "env": {}, "key": "sk-ant-test", "requests": ["GET /proxy?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "env auth token too: both headers go out", "env": {"ANTHROPIC_AUTH_TOKEN": "tok-env"}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-test authorization=Bearer tok-env"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "env key is not used when a key is given", "env": {"ANTHROPIC_API_KEY": "sk-ant-env"}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-test authorization=<none>"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key None, env key", "env": {"ANTHROPIC_API_KEY": "sk-ant-env"}, "key": null, "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-env authorization=<none>"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key None, nothing in env: raises before any request", "env": {}, "key": null, "requests": [], "result": {"error": "TypeError", "is_anthropic_error": false, "raised": true, "str": "\"Could not resolve authentication method. Expected either api_key or auth_token to be set. Or for one of the `X-Api-Key` or `Authorization` headers to be explicitly omitted\""}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key empty string: raises before any request", "env": {}, "key": "", "requests": [], "result": {"error": "TypeError", "is_anthropic_error": false, "raised": true, "str": "\"Could not resolve authentication method. Expected either api_key or auth_token to be set. Or for one of the `X-Api-Key` or `Authorization` headers to be explicitly omitted\""}}"##,
];

/// The lines kept in `recorded.json` (its first, cut line left out).
const P02_RECORDED: &[&str] = &[
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key empty string, env auth token", "env": {"ANTHROPIC_AUTH_TOKEN": "tok-env"}, "key": "", "requests": ["GET /v1/models?limit=1 x-api-key= authorization=Bearer tok-env"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with non-ASCII", "env": {}, "key": "sk-ant-té", "requests": [], "result": {"error": "UnicodeEncodeError", "is_anthropic_error": false, "raised": true, "str": "'ascii' codec can't encode character '\\xe9' in position 8: ordinal not in range(128)"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with a newline", "env": {}, "key": "sk-ant\nx", "requests": [], "result": {"error": "APIConnectionError", "is_anthropic_error": true, "raised": true, "str": "Connection error."}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with spaces around", "env": {}, "key": " sk-ant-test ", "requests": [], "result": {"error": "APIConnectionError", "is_anthropic_error": true, "raised": true, "str": "Connection error."}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with a trailing newline", "env": {}, "key": "sk-ant-test\n", "requests": [], "result": {"error": "APIConnectionError", "is_anthropic_error": true, "raised": true, "str": "Connection error."}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with a space and a tab inside", "env": {}, "key": "sk ant\ttest", "requests": ["GET /v1/models?limit=1 x-api-key=sk ant\ttest authorization=<none>"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with a control character inside", "env": {}, "key": "sk-ant\u0001test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with two non-ASCII characters in a row", "env": {}, "key": "sk-ant-éé-x", "requests": [], "result": {"error": "UnicodeEncodeError", "is_anthropic_error": false, "raised": true, "str": "'ascii' codec can't encode characters in position 7-8: ordinal not in range(128)"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with non-ASCII characters apart", "env": {}, "key": "é-sk-ant-✗", "requests": [], "result": {"error": "UnicodeEncodeError", "is_anthropic_error": false, "raised": true, "str": "'ascii' codec can't encode character '\\xe9' in position 0: ordinal not in range(128)"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "key with a character outside the BMP", "env": {}, "key": "sk-ant-😀", "requests": [], "result": {"error": "UnicodeEncodeError", "is_anthropic_error": false, "raised": true, "str": "'ascii' codec can't encode character '\\U0001f600' in position 7: ordinal not in range(128)"}}"##,
    r##"{"answer": {"body": "{\"data\": [], \"has_more\": false, \"first_id\": null, \"last_id\": null}", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 empty page", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": [], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "{\"data\": null}", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 data null", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": null, "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "{\"models\": []}", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 object without data", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": null, "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "{\"object\": \"list\", \"data\": [{\"id\": \"gpt-4o\", \"object\": \"model\"}]}", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 OpenAI-style list", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": ["gpt-4o"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "[{\"id\": \"m\"}]", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 JSON list", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "AttributeError", "is_anthropic_error": false, "raised": true, "str": "'list' object has no attribute '_set_private_attributes'"}}"##,
    r##"{"answer": {"body": "\"ok\"", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 JSON string", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "AttributeError", "is_anthropic_error": false, "raised": true, "str": "'str' object has no attribute '_set_private_attributes'"}}"##,
    r##"{"answer": {"body": "null", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 JSON null", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "AttributeError", "is_anthropic_error": false, "raised": true, "str": "'NoneType' object has no attribute '_set_private_attributes'"}}"##,
    r##"{"answer": {"body": "<html>welcome</html>", "ctype": "text/html", "location": null, "status": 200}, "base_url": null, "case": "200 html", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "AttributeError", "is_anthropic_error": false, "raised": true, "str": "'str' object has no attribute '_set_private_attributes'"}}"##,
    r##"{"answer": {"body": "<html>welcome</html>", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 not JSON, json content type", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "JSONDecodeError", "is_anthropic_error": false, "raised": true, "str": "Expecting value: line 1 column 1 (char 0)"}}"##,
    r##"{"answer": {"body": "", "ctype": "application/json", "location": null, "status": 200}, "base_url": null, "case": "200 empty body", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "JSONDecodeError", "is_anthropic_error": false, "raised": true, "str": "Expecting value: line 1 column 1 (char 0)"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "", "location": null, "status": 200}, "base_url": null, "case": "200 JSON, no content type", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "text/plain", "location": null, "status": 200}, "base_url": null, "case": "200 JSON, text/plain", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 201}, "base_url": null, "case": "201", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "", "ctype": "application/json", "location": null, "status": 204}, "base_url": null, "case": "204 empty", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "JSONDecodeError", "is_anthropic_error": false, "raised": true, "str": "Expecting value: line 1 column 1 (char 0)"}}"##,
    r##"{"answer": {"body": "{\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"message\": \"limit: it's \\\"bad\\\"\"}}", "ctype": "application/json", "location": null, "status": 400}, "base_url": null, "case": "400", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "BadRequestError", "is_anthropic_error": true, "raised": true, "str": "Error code: 400 - {'type': 'error', 'error': {'type': 'invalid_request_error', 'message': 'limit: it\\'s \"bad\"'}}"}}"##,
    r##"{"answer": {"body": "{\"type\": \"error\", \"error\": {\"type\": \"authentication_error\", \"message\": \"invalid x-api-key\"}, \"request_id\": \"req_011CSHoEeqs5C35K2UUqR7Fy\"}", "ctype": "application/json", "location": null, "status": 401}, "base_url": null, "case": "401", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "AuthenticationError", "is_anthropic_error": true, "raised": true, "str": "Error code: 401 - {'type': 'error', 'error': {'type': 'authentication_error', 'message': 'invalid x-api-key'}, 'request_id': 'req_011CSHoEeqs5C35K2UUqR7Fy'}"}}"##,
    r##"{"answer": {"body": "Forbidden", "ctype": "text/plain", "location": null, "status": 403}, "base_url": null, "case": "403 text", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "PermissionDeniedError", "is_anthropic_error": true, "raised": true, "str": "Forbidden"}}"##,
    r##"{"answer": {"body": "{\"type\": \"error\", \"error\": {\"type\": \"permission_error\", \"message\": \"no\"}}", "ctype": "application/json", "location": null, "status": 403}, "base_url": null, "case": "403 json", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "PermissionDeniedError", "is_anthropic_error": true, "raised": true, "str": "Error code: 403 - {'type': 'error', 'error': {'type': 'permission_error', 'message': 'no'}}"}}"##,
    r##"{"answer": {"body": "{\"type\": \"error\", \"error\": {\"type\": \"not_found_error\", \"message\": \"Not Found\"}}", "ctype": "application/json", "location": null, "status": 404}, "base_url": null, "case": "404 json", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "NotFoundError", "is_anthropic_error": true, "raised": true, "str": "Error code: 404 - {'type': 'error', 'error': {'type': 'not_found_error', 'message': 'Not Found'}}"}}"##,
    r##"{"answer": {"body": "", "ctype": "application/json", "location": null, "status": 404}, "base_url": null, "case": "404 empty", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "NotFoundError", "is_anthropic_error": true, "raised": true, "str": "Error code: 404"}}"##,
    r##"{"answer": {"body": "  <html>404</html>\n", "ctype": "text/html", "location": null, "status": 404}, "base_url": null, "case": "404 html", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "NotFoundError", "is_anthropic_error": true, "raised": true, "str": "<html>404</html>"}}"##,
    r##"{"answer": {"body": "{\"error\": \"method not allowed\"}", "ctype": "application/json", "location": null, "status": 405}, "base_url": null, "case": "405", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "APIStatusError", "is_anthropic_error": true, "raised": true, "str": "Error code: 405 - {'error': 'method not allowed'}"}}"##,
    r##"{"answer": {"body": "{\"error\": null}", "ctype": "application/json", "location": null, "status": 409}, "base_url": null, "case": "409 (retried)", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1", "GET /v1/models?limit=1", "GET /v1/models?limit=1"], "result": {"error": "ConflictError", "is_anthropic_error": true, "raised": true, "str": "Error code: 409 - {'error': None}"}}"##,
    r##"{"answer": {"body": "{\"type\": \"error\", \"error\": {\"type\": \"request_too_large\", \"message\": \"big\"}}", "ctype": "application/json", "location": null, "status": 413}, "base_url": null, "case": "413", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "RequestTooLargeError", "is_anthropic_error": true, "raised": true, "str": "Error code: 413 - {'type': 'error', 'error': {'type': 'request_too_large', 'message': 'big'}}"}}"##,
    r##"{"answer": {"body": "{\"detail\": [{\"loc\": [\"query\", \"limit\"], \"ok\": false, \"n\": 1.5, \"none\": null}]}", "ctype": "application/json", "location": null, "status": 422}, "base_url": null, "case": "422", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "UnprocessableEntityError", "is_anthropic_error": true, "raised": true, "str": "Error code: 422 - {'detail': [{'loc': ['query', 'limit'], 'ok': False, 'n': 1.5, 'none': None}]}"}}"##,
    r##"{"answer": {"body": "{\"type\": \"error\", \"error\": {\"type\": \"rate_limit_error\", \"message\": \"slow down\"}}", "ctype": "application/json", "location": null, "status": 429}, "base_url": null, "case": "429 (retried)", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1", "GET /v1/models?limit=1", "GET /v1/models?limit=1"], "result": {"error": "RateLimitError", "is_anthropic_error": true, "raised": true, "str": "Error code: 429 - {'type': 'error', 'error': {'type': 'rate_limit_error', 'message': 'slow down'}}"}}"##,
    r##"{"answer": {"body": "Internal Server Error", "ctype": "text/plain", "location": null, "status": 500}, "base_url": null, "case": "500 (retried)", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1", "GET /v1/models?limit=1", "GET /v1/models?limit=1"], "result": {"error": "InternalServerError", "is_anthropic_error": true, "raised": true, "str": "Internal Server Error"}}"##,
    r##"{"answer": {"body": "{\"type\": \"error\", \"error\": {\"type\": \"overloaded_error\", \"message\": \"Overloaded\"}}", "ctype": "application/json", "location": null, "status": 529}, "base_url": null, "case": "529 (retried)", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1", "GET /v1/models?limit=1", "GET /v1/models?limit=1"], "result": {"error": "OverloadedError", "is_anthropic_error": true, "raised": true, "str": "Error code: 529 - {'type': 'error', 'error': {'type': 'overloaded_error', 'message': 'Overloaded'}}"}}"##,
    r##"{"answer": {"body": "[1, \"a\", true, null]", "ctype": "application/json", "location": null, "status": 400}, "base_url": null, "case": "error body: JSON list", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "BadRequestError", "is_anthropic_error": true, "raised": true, "str": "Error code: 400 - [1, 'a', True, None]"}}"##,
    r##"{"answer": {"body": "\"plain\"", "ctype": "application/json", "location": null, "status": 400}, "base_url": null, "case": "error body: JSON string", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "BadRequestError", "is_anthropic_error": true, "raised": true, "str": "Error code: 400 - plain"}}"##,
    r##"{"answer": {"body": "12", "ctype": "application/json", "location": null, "status": 400}, "base_url": null, "case": "error body: JSON number", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "BadRequestError", "is_anthropic_error": true, "raised": true, "str": "Error code: 400 - 12"}}"##,
    r##"{"answer": {"body": "{\"error\": {\"message\": \"clé invalide ✗\"}}", "ctype": "application/json", "location": null, "status": 400}, "base_url": null, "case": "error body: non-ASCII", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "BadRequestError", "is_anthropic_error": true, "raised": true, "str": "Error code: 400 - {'error': {'message': 'clé invalide ✗'}}"}}"##,
    r##"{"answer": {"body": "{\"x\": 1}", "ctype": "application/json", "location": null, "status": 300}, "base_url": null, "case": "300 (not followed: no Location)", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "APIStatusError", "is_anthropic_error": true, "raised": true, "str": "Error code: 300 - {'x': 1}"}}"##,
    r##"{"answer": {"body": "", "ctype": "application/json", "location": null, "status": 304}, "base_url": null, "case": "304", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1"], "result": {"error": "APIStatusError", "is_anthropic_error": true, "raised": true, "str": "Error code: 304"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": "/moved/models", "status": 301}, "base_url": null, "case": "redirect 301 to another path", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-test", "GET /moved/models x-api-key=sk-ant-test"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": "/moved/models", "status": 302}, "base_url": null, "case": "redirect 302 to another path", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-test", "GET /moved/models x-api-key=sk-ant-test"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": "/moved/models", "status": 303}, "base_url": null, "case": "redirect 303 to another path", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-test", "GET /moved/models x-api-key=sk-ant-test"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": "/moved/models", "status": 307}, "base_url": null, "case": "redirect 307 to another path", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-test", "GET /moved/models x-api-key=sk-ant-test"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": "/moved/models", "status": 308}, "base_url": null, "case": "redirect 308 to another path", "env": {}, "key": "sk-ant-test", "requests": ["GET /v1/models?limit=1 x-api-key=sk-ant-test", "GET /moved/models x-api-key=sk-ant-test"], "result": {"ids": ["claude-sonnet-4-20250514"], "raised": false, "type": "SyncPage[ModelInfo]"}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "<closed port>", "case": "nothing listens on the port", "env": {}, "key": "sk-ant-test", "requests": [], "result": {"error": "APIConnectionError", "is_anthropic_error": true, "raised": true, "str": "Connection error."}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "localhost:1", "case": "base url without scheme", "env": {}, "key": "sk-ant-test", "requests": [], "result": {"error": "APIConnectionError", "is_anthropic_error": true, "raised": true, "str": "Connection error."}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "", "case": "base url empty string", "env": {}, "key": "sk-ant-test", "requests": [], "result": {"error": "APIConnectionError", "is_anthropic_error": true, "raised": true, "str": "Connection error."}}"##,
    r##"{"answer": {"body": "<one model>", "ctype": "application/json", "location": null, "status": 200}, "base_url": "ftp://127.0.0.1", "case": "base url with an unknown scheme", "env": {}, "key": "sk-ant-test", "requests": [], "result": {"error": "APIConnectionError", "is_anthropic_error": true, "raised": true, "str": "Connection error."}}"##,
];

/// `json.dumps(PAGE)`: the default answer, shown as `<one model>`.
const PAGE: &str = r#"{"data": [{"type": "model", "id": "claude-sonnet-4-20250514", "display_name": "Claude Sonnet 4", "created_at": "2025-05-22T00:00:00Z"}], "has_more": true, "first_id": "claude-sonnet-4-20250514", "last_id": "claude-sonnet-4-20250514"}"#;

/// How probe p02 prints the requests the server saw.
#[derive(Clone, Copy, PartialEq)]
enum Requests {
    Count,
    Auth,
    Full,
}

/// Where `ANTHROPIC_BASE_URL` points.
#[derive(Clone, Copy)]
enum Base {
    /// the server (shown as `null`)
    Server,
    /// the server's URL followed by this text (shown `<server>...`)
    ServerWith(&'static str),
    /// a port nothing listens on (shown `<closed port>`)
    Closed,
    /// this text as it is
    Text(&'static str),
}

#[derive(Clone, Copy)]
struct P02 {
    status: u16,
    /// `None`: PAGE
    body: Option<&'static str>,
    ctype: &'static str,
    location: Option<&'static str>,
    requests: Requests,
    base: Base,
    key: Option<&'static str>,
    env: &'static [(&'static str, &'static str)],
}

impl Default for P02 {
    fn default() -> P02 {
        P02 {
            status: 200,
            body: None,
            ctype: "application/json",
            location: None,
            requests: Requests::Count,
            base: Base::Server,
            key: Some("sk-ant-test"),
            env: &[],
        }
    }
}

fn result_json(result: &Result<(), AnthropicError>) -> Value {
    match result {
        Ok(()) => json!({ "raised": false }),
        Err(e) => json!({
            "raised": true,
            "error": e.class_name(),
            "str": e.to_string(),
            "is_anthropic_error": e.is_anthropic_error(),
        }),
    }
}

const NOT_COMPARED_HEADERS: [&str; 3] = ["accept-encoding", "connection", "user-agent"];

fn p02_project(line: &str) -> String {
    let mut v = loads(line).expect("a recorded JSON line");
    let top = obj(&mut v);
    let result = obj(top.get_mut("result").expect("result"));
    if result.get("raised") == Some(&Value::Bool(false)) {
        result.remove("ids");
        result.remove("type");
    }
    if let Some(Value::Array(reqs)) = top.get_mut("requests") {
        for r in reqs.iter_mut() {
            if let Value::Object(r) = r {
                r.remove("sdk_headers");
                if let Some(Value::Object(h)) = r.get_mut("headers") {
                    for name in NOT_COMPARED_HEADERS {
                        h.remove(name);
                    }
                }
            }
        }
    }
    print_unicode(&v)
}

fn p02_show(report: &mut Report, case: &str, o: P02) {
    let raw: Vec<u8> = o.body.unwrap_or(PAGE).as_bytes().to_vec();
    let (status, ctype, location) = (o.status, o.ctype, o.location);
    let answer: Answer = Arc::new(move |_, seen: &Seen| {
        let mut headers = vec![];
        if let Some(loc) = location {
            if seen.path != loc {
                headers.push(("Location".to_string(), loc.to_string()));
                return Step::Reply {
                    status,
                    headers,
                    body: vec![],
                };
            }
        }
        if !ctype.is_empty() {
            headers.push(("Content-Type".to_string(), ctype.to_string()));
        }
        Step::Reply {
            status: if location.is_some() { 200 } else { status },
            headers,
            body: raw.clone(),
        }
    });
    let server = Server::start(answer);
    let closed = closed_port_url();
    let (base, shown_base) = match o.base {
        Base::Server => (server.url.clone(), Value::Null),
        Base::ServerWith(rest) => (
            format!("{}{rest}", server.url),
            json!(format!("<server>{rest}")),
        ),
        Base::Closed => (closed.clone(), json!("<closed port>")),
        Base::Text(t) => (t.to_string(), json!(t)),
    };
    let sleeps: SleepFn = Arc::new(|_| {});
    let _sleep = SLEEP.set(sleeps);
    let result = {
        let _env = clean_env(&[("ANTHROPIC_BASE_URL", base.as_str())]);
        for (k, v) in o.env {
            codewiki::py::env::set(k, v);
        }
        Anthropic::new(o.key).models_list(1)
    };
    let reqs: Vec<Value> = server
        .seen()
        .iter()
        .map(|r| match o.requests {
            Requests::Full => {
                let mut h = Map::new();
                for (k, v) in &r.headers {
                    if !k.starts_with("x-stainless-") && !NOT_COMPARED_HEADERS.contains(&k.as_str()) {
                        h.insert(k.clone(), json!(v));
                    }
                }
                h.insert("host".to_string(), json!("<host>"));
                json!({"method": r.method, "path": r.path, "query": r.query, "headers": h, "body": r.body})
            }
            mode => {
                let mut s = format!("{} {}", r.method, r.path);
                if !r.query.is_empty() {
                    s += &format!("?{}", r.query);
                }
                if location.is_some() || mode == Requests::Auth {
                    s += &format!(" x-api-key={}", r.header("x-api-key").unwrap_or("<none>"));
                }
                if mode == Requests::Auth {
                    s += &format!(" authorization={}", r.header("authorization").unwrap_or("<none>"));
                }
                json!(s)
            }
        })
        .collect();
    let shown_body = o.body.unwrap_or("<one model>");
    let line = print_unicode(&json!({
        "case": case,
        "base_url": shown_base,
        "env": env_json(o.env),
        "key": o.key,
        "answer": {"status": status, "ctype": ctype, "body": shown_body, "location": location},
        "requests": reqs,
        "result": result_json(&result),
    }));
    let expected = P02_CUT
        .iter()
        .chain(P02_RECORDED)
        .copied()
        .collect::<Vec<_>>();
    report.check(case, p02_project(recorded(&expected, case)), line);
}

#[test]
fn p02_models_list() {
    let mut r = Report::default();
    let d = P02::default();
    let auth = Requests::Auth;

    // the request
    p02_show(
        &mut r,
        "request",
        P02 {
            requests: Requests::Full,
            ..d
        },
    );
    p02_show(
        &mut r,
        "base url with a path",
        P02 {
            base: Base::ServerWith("/proxy"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "base url with a path and trailing slash",
        P02 {
            base: Base::ServerWith("/proxy/"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "base url that already ends in /v1",
        P02 {
            base: Base::ServerWith("/v1"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "base url with a query",
        P02 {
            base: Base::ServerWith("/proxy?tenant=a"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "env auth token too: both headers go out",
        P02 {
            env: &[("ANTHROPIC_AUTH_TOKEN", "tok-env")],
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "env key is not used when a key is given",
        P02 {
            env: &[("ANTHROPIC_API_KEY", "sk-ant-env")],
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "key None, env key",
        P02 {
            key: None,
            env: &[("ANTHROPIC_API_KEY", "sk-ant-env")],
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "key None, nothing in env: raises before any request",
        P02 {
            key: None,
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "key empty string: raises before any request",
        P02 {
            key: Some(""),
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "key empty string, env auth token",
        P02 {
            key: Some(""),
            env: &[("ANTHROPIC_AUTH_TOKEN", "tok-env")],
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with non-ASCII",
        P02 {
            key: Some("sk-ant-té"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with a newline",
        P02 {
            key: Some("sk-ant\nx"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with spaces around",
        P02 {
            key: Some(" sk-ant-test "),
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with a trailing newline",
        P02 {
            key: Some("sk-ant-test\n"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with a space and a tab inside",
        P02 {
            key: Some("sk ant\ttest"),
            requests: auth,
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with a control character inside",
        P02 {
            key: Some("sk-ant\x01test"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with two non-ASCII characters in a row",
        P02 {
            key: Some("sk-ant-éé-x"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with non-ASCII characters apart",
        P02 {
            key: Some("é-sk-ant-✗"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "key with a character outside the BMP",
        P02 {
            key: Some("sk-ant-😀"),
            ..d
        },
    );

    // 2xx answers: nothing is validated
    p02_show(
        &mut r,
        "200 empty page",
        P02 {
            body: Some(r#"{"data": [], "has_more": false, "first_id": null, "last_id": null}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 data null",
        P02 {
            body: Some(r#"{"data": null}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 object without data",
        P02 {
            body: Some(r#"{"models": []}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 OpenAI-style list",
        P02 {
            body: Some(r#"{"object": "list", "data": [{"id": "gpt-4o", "object": "model"}]}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 JSON list",
        P02 {
            body: Some(r#"[{"id": "m"}]"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 JSON string",
        P02 {
            body: Some(r#""ok""#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 JSON null",
        P02 {
            body: Some("null"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 html",
        P02 {
            body: Some("<html>welcome</html>"),
            ctype: "text/html",
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 not JSON, json content type",
        P02 {
            body: Some("<html>welcome</html>"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "200 empty body",
        P02 {
            body: Some(""),
            ..d
        },
    );
    p02_show(&mut r, "200 JSON, no content type", P02 { ctype: "", ..d });
    p02_show(
        &mut r,
        "200 JSON, text/plain",
        P02 {
            ctype: "text/plain",
            ..d
        },
    );
    p02_show(&mut r, "201", P02 { status: 201, ..d });
    p02_show(
        &mut r,
        "204 empty",
        P02 {
            status: 204,
            body: Some(""),
            ..d
        },
    );

    // errors
    p02_show(
        &mut r,
        "400",
        P02 {
            status: 400,
            body: Some(
                r#"{"type": "error", "error": {"type": "invalid_request_error", "message": "limit: it's \"bad\""}}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "401",
        P02 {
            status: 401,
            body: Some(
                r#"{"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}, "request_id": "req_011CSHoEeqs5C35K2UUqR7Fy"}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "403 text",
        P02 {
            status: 403,
            body: Some("Forbidden"),
            ctype: "text/plain",
            ..d
        },
    );
    p02_show(
        &mut r,
        "403 json",
        P02 {
            status: 403,
            body: Some(
                r#"{"type": "error", "error": {"type": "permission_error", "message": "no"}}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "404 json",
        P02 {
            status: 404,
            body: Some(
                r#"{"type": "error", "error": {"type": "not_found_error", "message": "Not Found"}}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "404 empty",
        P02 {
            status: 404,
            body: Some(""),
            ..d
        },
    );
    p02_show(
        &mut r,
        "404 html",
        P02 {
            status: 404,
            body: Some("  <html>404</html>\n"),
            ctype: "text/html",
            ..d
        },
    );
    p02_show(
        &mut r,
        "405",
        P02 {
            status: 405,
            body: Some(r#"{"error": "method not allowed"}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "409 (retried)",
        P02 {
            status: 409,
            body: Some(r#"{"error": null}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "413",
        P02 {
            status: 413,
            body: Some(
                r#"{"type": "error", "error": {"type": "request_too_large", "message": "big"}}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "422",
        P02 {
            status: 422,
            body: Some(
                r#"{"detail": [{"loc": ["query", "limit"], "ok": false, "n": 1.5, "none": null}]}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "429 (retried)",
        P02 {
            status: 429,
            body: Some(
                r#"{"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "500 (retried)",
        P02 {
            status: 500,
            body: Some("Internal Server Error"),
            ctype: "text/plain",
            ..d
        },
    );
    p02_show(
        &mut r,
        "529 (retried)",
        P02 {
            status: 529,
            body: Some(
                r#"{"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}"#,
            ),
            ..d
        },
    );
    p02_show(
        &mut r,
        "error body: JSON list",
        P02 {
            status: 400,
            body: Some(r#"[1, "a", true, null]"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "error body: JSON string",
        P02 {
            status: 400,
            body: Some(r#""plain""#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "error body: JSON number",
        P02 {
            status: 400,
            body: Some("12"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "error body: non-ASCII",
        P02 {
            status: 400,
            body: Some(r#"{"error": {"message": "clé invalide ✗"}}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "300 (not followed: no Location)",
        P02 {
            status: 300,
            body: Some(r#"{"x": 1}"#),
            ..d
        },
    );
    p02_show(
        &mut r,
        "304",
        P02 {
            status: 304,
            body: Some(""),
            ..d
        },
    );
    for (code, case) in [
        (301, "redirect 301 to another path"),
        (302, "redirect 302 to another path"),
        (303, "redirect 303 to another path"),
        (307, "redirect 307 to another path"),
        (308, "redirect 308 to another path"),
    ] {
        p02_show(
            &mut r,
            case,
            P02 {
                status: code,
                location: Some("/moved/models"),
                ..d
            },
        );
    }

    // no answer
    p02_show(
        &mut r,
        "nothing listens on the port",
        P02 {
            base: Base::Closed,
            ..d
        },
    );
    p02_show(
        &mut r,
        "base url without scheme",
        P02 {
            base: Base::Text("localhost:1"),
            ..d
        },
    );
    p02_show(
        &mut r,
        "base url empty string",
        P02 {
            base: Base::Text(""),
            ..d
        },
    );
    p02_show(
        &mut r,
        "base url with an unknown scheme",
        P02 {
            base: Base::Text("ftp://127.0.0.1"),
            ..d
        },
    );

    r.finish("p02_models_list", P02_CUT.len() + P02_RECORDED.len());
}

// ---------------------------------------------------------------- p03_retries

const P03_RECORDED: &[&str] = &[
    r##"{"case": "always 400", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "AnthropicError"], "error": "BadRequestError", "str": "Error code: 400 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 400}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "always 401", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["AuthenticationError", "APIStatusError", "APIError", "AnthropicError"], "error": "AuthenticationError", "str": "Error code: 401 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 401}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "always 403", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["PermissionDeniedError", "APIStatusError", "APIError", "AnthropicError"], "error": "PermissionDeniedError", "str": "Error code: 403 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 403}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "always 404", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["NotFoundError", "APIStatusError", "APIError", "AnthropicError"], "error": "NotFoundError", "str": "Error code: 404 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 404}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "always 408", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["APIStatusError", "APIError", "AnthropicError"], "error": "APIStatusError", "str": "Error code: 408 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 408}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "always 409", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["ConflictError", "APIStatusError", "APIError", "AnthropicError"], "error": "ConflictError", "str": "Error code: 409 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 409}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "always 413", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["RequestTooLargeError", "APIStatusError", "APIError", "AnthropicError"], "error": "RequestTooLargeError", "str": "Error code: 413 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 413}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "always 422", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["UnprocessableEntityError", "APIStatusError", "APIError", "AnthropicError"], "error": "UnprocessableEntityError", "str": "Error code: 422 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 422}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "always 429", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "always 500", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "AnthropicError"], "error": "InternalServerError", "str": "Error code: 500 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 500}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "always 502", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "AnthropicError"], "error": "InternalServerError", "str": "Error code: 502 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 502}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "always 503", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "AnthropicError"], "error": "InternalServerError", "str": "Error code: 503 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 503}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "always 504", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "AnthropicError"], "error": "InternalServerError", "str": "Error code: 504 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 504}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "always 529", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["OverloadedError", "APIStatusError", "APIError", "AnthropicError"], "error": "OverloadedError", "str": "Error code: 529 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 529}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "429 then 200", "requests": {"n": 2, "retry_count_headers": ["0", "1"], "same_request_each_time": true}, "result": {"ids": ["claude-sonnet-4-20250514"]}, "script": [{"headers": {}, "status": 429}, {"headers": {}, "status": 200}], "sleeps": [0.5], "sleeps_min": [0.375]}"##,
    r##"{"case": "529, 529, then 200", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"ids": ["claude-sonnet-4-20250514"]}, "script": [{"headers": {}, "status": 529}, {"headers": {}, "status": 529}, {"headers": {}, "status": 200}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "500, 500, 500, then 200 (one too many)", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["InternalServerError", "APIStatusError", "APIError", "AnthropicError"], "error": "InternalServerError", "str": "Error code: 500 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {}, "status": 500}, {"headers": {}, "status": 500}, {"headers": {}, "status": 500}, {"headers": {}, "status": 200}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "429 with x-should-retry: false", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"x-should-retry": "false"}, "status": 429}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "401 with x-should-retry: true", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["AuthenticationError", "APIStatusError", "APIError", "AnthropicError"], "error": "AuthenticationError", "str": "Error code: 401 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"x-should-retry": "true"}, "status": 401}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "400 with x-should-retry: TRUE (not the exact word: not retried)", "requests": {"n": 1, "retry_count_headers": ["0"], "same_request_each_time": true}, "result": {"bases": ["BadRequestError", "APIStatusError", "APIError", "AnthropicError"], "error": "BadRequestError", "str": "Error code: 400 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"x-should-retry": "TRUE"}, "status": 400}], "sleeps": [], "sleeps_min": []}"##,
    r##"{"case": "429 with retry-after: 2", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "2"}, "status": 429}], "sleeps": [2.0, 2.0], "sleeps_min": [2.0, 2.0]}"##,
    r##"{"case": "429 with retry-after: 1.5", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "1.5"}, "status": 429}], "sleeps": [1.5, 1.5], "sleeps_min": [1.5, 1.5]}"##,
    r##"{"case": "429 with retry-after: 60", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "60"}, "status": 429}], "sleeps": [60.0, 60.0], "sleeps_min": [60.0, 60.0]}"##,
    r##"{"case": "429 with retry-after: 61", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "61"}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "429 with retry-after: 0", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "0"}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "429 with retry-after: soon", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "soon"}, "status": 429}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "429 with retry-after-ms: 250", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after-ms": "250"}, "status": 429}], "sleeps": [0.25, 0.25], "sleeps_min": [0.25, 0.25]}"##,
    r##"{"case": "429 with retry-after-ms: 250 and retry-after: 9", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "9", "retry-after-ms": "250"}, "status": 429}], "sleeps": [0.25, 0.25], "sleeps_min": [0.25, 0.25]}"##,
    r##"{"case": "429 with retry-after-ms: x and retry-after: 3", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["RateLimitError", "APIStatusError", "APIError", "AnthropicError"], "error": "RateLimitError", "str": "Error code: 429 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "3", "retry-after-ms": "x"}, "status": 429}], "sleeps": [3.0, 3.0], "sleeps_min": [3.0, 3.0]}"##,
    r##"{"case": "529 with retry-after: 4", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["OverloadedError", "APIStatusError", "APIError", "AnthropicError"], "error": "OverloadedError", "str": "Error code: 529 - {'type': 'error', 'error': {'type': 't', 'message': 'no'}}"}, "script": [{"headers": {"retry-after": "4"}, "status": 529}], "sleeps": [4.0, 4.0], "sleeps_min": [4.0, 4.0]}"##,
    r##"{"case": "connection dropped with no answer", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["APIConnectionError", "APIError", "AnthropicError"], "error": "APIConnectionError", "str": "Connection error."}, "script": ["close"], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "dropped once, then 200", "requests": {"n": 2, "retry_count_headers": ["0", "1"], "same_request_each_time": true}, "result": {"ids": ["claude-sonnet-4-20250514"]}, "script": ["close", {"headers": {}, "status": 200}], "sleeps": [0.5], "sleeps_min": [0.375]}"##,
    r##"{"case": "nothing listens on the port", "requests": {"n": 0, "retry_count_headers": [], "same_request_each_time": true}, "result": {"bases": ["APIConnectionError", "APIError", "AnthropicError"], "error": "APIConnectionError", "str": "Connection error."}, "script": [{"headers": {}, "status": 200}], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
    r##"{"case": "answer comes after the read timeout", "requests": {"n": 3, "retry_count_headers": ["0", "1", "2"], "same_request_each_time": true}, "result": {"bases": ["APITimeoutError", "APIConnectionError", "APIError", "AnthropicError"], "error": "APITimeoutError", "str": "Request timed out or interrupted. This could be due to a network timeout, dropped connection, or request cancellation. See https://docs.anthropic.com/en/api/errors#long-requests for more details."}, "script": ["hang"], "sleeps": [0.5, 1.0], "sleeps_min": [0.375, 0.75]}"##,
];

const OK_BODY: &str = r#"{"data": [{"type": "model", "id": "claude-sonnet-4-20250514", "display_name": "Claude Sonnet 4", "created_at": "2025-05-22T00:00:00Z"}], "has_more": false, "first_id": "claude-sonnet-4-20250514", "last_id": "claude-sonnet-4-20250514"}"#;
const ERR_BODY: &str = r#"{"type": "error", "error": {"type": "t", "message": "no"}}"#;

/// One step of the server's script.
#[derive(Clone)]
enum S {
    /// status and headers; the body is OK_BODY below 300, else ERR_BODY
    St(u16, Vec<(&'static str, &'static str)>),
    Close,
    Hang,
}

fn st(status: u16) -> S {
    S::St(status, vec![])
}

fn st_h(status: u16, headers: &[(&'static str, &'static str)]) -> S {
    S::St(status, headers.to_vec())
}

/// One run of a case: the result, the requests seen, the waits (rounded to 6 digits, as the probe).
fn p03_run(
    script: &[S],
    base: Option<&str>,
    timeout: Option<Duration>,
    random: f64,
) -> (Value, Vec<Seen>, Vec<f64>) {
    let script: Vec<S> = script.to_vec();
    let answer: Answer = Arc::new(move |n, _| match &script[n.min(script.len() - 1)] {
        S::Close => Step::Close,
        S::Hang => Step::Hang(OK_BODY.as_bytes().to_vec()),
        S::St(status, headers) => {
            let mut h: Vec<(String, String)> = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            h.push(("Content-Type".to_string(), "application/json".to_string()));
            let body = if *status < 300 { OK_BODY } else { ERR_BODY };
            Step::Reply {
                status: *status,
                headers: h,
                body: body.as_bytes().to_vec(),
            }
        }
    });
    let server = Server::start(answer);
    let waits: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_waits = waits.clone();
    let sleep: SleepFn = Arc::new(move |s| {
        recorded_waits
            .lock()
            .unwrap()
            .push(codewiki::py::fmt::round_half_even(s, 6))
    });
    let random_fn: RandomFn = Arc::new(move || random);
    let _sleep = SLEEP.set(sleep);
    let _random = RANDOM.set(random_fn);
    let result = {
        let base = base
            .map(str::to_string)
            .unwrap_or_else(|| server.url.clone());
        let _env = clean_env(&[("ANTHROPIC_BASE_URL", base.as_str())]);
        let mut client = Anthropic::new(Some("sk-ant-test"));
        if let Some(t) = timeout {
            client = client.with_timeout(t);
        }
        client.models_list(1)
    };
    let res = match &result {
        Ok(()) => json!({}),
        Err(e) => {
            json!({"error": e.class_name(), "str": e.to_string(), "is_anthropic_error": e.is_anthropic_error()})
        }
    };
    let waits = waits.lock().unwrap().clone();
    (res, server.seen(), waits)
}

fn p03_project(line: &str) -> String {
    let mut v = loads(line).expect("a recorded JSON line");
    let top = obj(&mut v);
    obj(top.get_mut("requests").expect("requests")).remove("retry_count_headers");
    let result = obj(top.get_mut("result").expect("result"));
    result.remove("ids");
    if let Some(Value::Array(bases)) = result.remove("bases") {
        result.insert(
            "is_anthropic_error".to_string(),
            json!(bases.contains(&json!("AnthropicError"))),
        );
    }
    print_ascii(&v)
}

fn p03_show(
    report: &mut Report,
    case: &str,
    script: Vec<S>,
    base: Option<&str>,
    timeout: Option<Duration>,
) {
    let (res, seen, sleeps) = p03_run(&script, base, timeout, 0.0);
    let (_, _, sleeps_min) = p03_run(&script, base, timeout, 1.0);
    let shown: Vec<Value> = script
        .iter()
        .map(|s| match s {
            S::Close => json!("close"),
            S::Hang => json!("hang"),
            S::St(status, headers) => {
                let mut h = Map::new();
                for (k, v) in headers {
                    h.insert(k.to_string(), json!(v));
                }
                json!({"status": status, "headers": h})
            }
        })
        .collect();
    let distinct: BTreeSet<(String, String)> = seen
        .iter()
        .map(|r| {
            let target = if r.query.is_empty() {
                r.path.clone()
            } else {
                format!("{}?{}", r.path, r.query)
            };
            (r.method.clone(), target)
        })
        .collect();
    let line = print_ascii(&json!({
        "case": case,
        "script": shown,
        "requests": {"n": seen.len(), "same_request_each_time": distinct.len() <= 1},
        "sleeps": sleeps,
        "sleeps_min": sleeps_min,
        "result": res,
    }));
    report.check(case, p03_project(recorded(P03_RECORDED, case)), line);
}

#[test]
fn p03_retries() {
    let mut r = Report::default();
    for status in [
        400, 401, 403, 404, 408, 409, 413, 422, 429, 500, 502, 503, 504, 529,
    ] {
        p03_show(
            &mut r,
            &format!("always {status}"),
            vec![st(status)],
            None,
            None,
        );
    }
    p03_show(&mut r, "429 then 200", vec![st(429), st(200)], None, None);
    p03_show(
        &mut r,
        "529, 529, then 200",
        vec![st(529), st(529), st(200)],
        None,
        None,
    );
    p03_show(
        &mut r,
        "500, 500, 500, then 200 (one too many)",
        vec![st(500), st(500), st(500), st(200)],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with x-should-retry: false",
        vec![st_h(429, &[("x-should-retry", "false")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "401 with x-should-retry: true",
        vec![st_h(401, &[("x-should-retry", "true")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "400 with x-should-retry: TRUE (not the exact word: not retried)",
        vec![st_h(400, &[("x-should-retry", "TRUE")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after: 2",
        vec![st_h(429, &[("retry-after", "2")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after: 1.5",
        vec![st_h(429, &[("retry-after", "1.5")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after: 60",
        vec![st_h(429, &[("retry-after", "60")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after: 61",
        vec![st_h(429, &[("retry-after", "61")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after: 0",
        vec![st_h(429, &[("retry-after", "0")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after: soon",
        vec![st_h(429, &[("retry-after", "soon")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after-ms: 250",
        vec![st_h(429, &[("retry-after-ms", "250")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after-ms: 250 and retry-after: 9",
        vec![st_h(
            429,
            &[("retry-after-ms", "250"), ("retry-after", "9")],
        )],
        None,
        None,
    );
    p03_show(
        &mut r,
        "429 with retry-after-ms: x and retry-after: 3",
        vec![st_h(429, &[("retry-after-ms", "x"), ("retry-after", "3")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "529 with retry-after: 4",
        vec![st_h(529, &[("retry-after", "4")])],
        None,
        None,
    );
    p03_show(
        &mut r,
        "connection dropped with no answer",
        vec![S::Close],
        None,
        None,
    );
    p03_show(
        &mut r,
        "dropped once, then 200",
        vec![S::Close, st(200)],
        None,
        None,
    );
    let closed = closed_port_url();
    p03_show(
        &mut r,
        "nothing listens on the port",
        vec![st(200)],
        Some(&closed),
        None,
    );
    p03_show(
        &mut r,
        "answer comes after the read timeout",
        vec![S::Hang],
        None,
        Some(Duration::from_millis(300)),
    );
    r.finish("p03_retries", P03_RECORDED.len());
}
