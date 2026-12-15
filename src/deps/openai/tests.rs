//! Tests of the facade `deps::openai`. Each test points a client at a small scripted listener on
//! 127.0.0.1 (std only), and replaces the sleep and the random number of the retry loop. The expected
//! values were recorded on the Python library.

use super::*;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::StatusCode;

use crate::py::exceptions::{BuiltinError, PyException};
use crate::py::patch::PatchGuard;

/// The answer of probe p03's "plain" case.
const HELLO: &str = r#"{"id": "c1", "object": "chat.completion", "created": 1, "model": "served-model", "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 11, "completion_tokens": 2, "total_tokens": 13}}"#;
/// The two models of probe p07.
const TWO_MODELS: &str = r#"{"object": "list", "data": [{"id": "gpt-4o", "object": "model", "created": 1, "owned_by": "o"}, {"id": "claude-sonnet-4", "object": "model", "created": 1, "owned_by": "o"}]}"#;
/// The error body of probe p06.
const P06_ERROR: &str = r#"{"error": {"message": "no", "type": "t", "code": "c"}}"#;
const P06_TEXT: &str = "{'error': {'message': 'no', 'type': 't', 'code': 'c'}}";
const AZ_VERSION: &str = "2024-12-01-preview";

// ---- the scripted listener

/// What the listener does with one connection.
#[derive(Clone)]
enum Step {
    /// An answer: status, headers, body (then the connection is closed).
    Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Read the request, then close the connection with no answer.
    Close,
    /// Read the request, then say nothing for two seconds.
    Hang,
}

fn answer(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Step {
    Step::Answer {
        status,
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        body: body.to_vec(),
    }
}

/// An answer with `Content-Type: application/json`.
fn json(status: u16, body: &str) -> Step {
    answer(
        status,
        &[("Content-Type", "application/json")],
        body.as_bytes(),
    )
}

/// One request the listener saw.
#[derive(Debug, Clone)]
struct Seen {
    /// `POST /v1/chat/completions` (the target as sent, query included)
    line: String,
    /// names in lower case, in the order sent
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
    fn body_text(&self) -> String {
        String::from_utf8(self.body.clone()).expect("the facade sends UTF-8")
    }
    /// The headers a test compares (Host, Content-Length and Connection are the HTTP layer's).
    fn compared_headers(&self) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = self
            .headers
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "host" | "content-length" | "connection"))
            .cloned()
            .collect();
        headers.sort();
        headers
    }
}

struct Server {
    base: String,
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
}

impl Server {
    /// Connection n gets step n of the script; the last step repeats.
    fn start(script: Vec<Step>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
        let addr = listener.local_addr().expect("the listener has an address");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen2, stop2) = (seen.clone(), stop.clone());
        std::thread::spawn(move || {
            for (i, conn) in listener.incoming().enumerate() {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let step = script[i.min(script.len() - 1)].clone();
                let seen = seen2.clone();
                std::thread::spawn(move || handle(conn, step, seen));
            }
        });
        Server {
            base: format!("http://{addr}"),
            addr,
            seen,
            stop,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn lines(&self) -> Vec<String> {
        self.seen().into_iter().map(|s| s.line).collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn handle(mut conn: TcpStream, step: Step, seen: Arc<Mutex<Vec<Seen>>>) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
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
    let text = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let line = request_line
        .rsplit_once(' ')
        .map_or(request_line, |(l, _)| l)
        .to_string();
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
    seen.lock().unwrap().push(Seen {
        line,
        headers,
        body,
    });
    match step {
        Step::Answer {
            status,
            headers,
            body,
        } => {
            let reason = StatusCode::from_u16(status)
                .ok()
                .and_then(|s| s.canonical_reason())
                .unwrap_or("X");
            let mut out = format!("HTTP/1.1 {status} {reason}\r\n").into_bytes();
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
        Step::Close => {}
        Step::Hang => std::thread::sleep(Duration::from_secs(2)),
    }
}

/// A port nobody listens on.
fn closed_port_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
    let addr = listener.local_addr().expect("the listener has an address");
    drop(listener);
    format!("http://{addr}")
}

// ---- the environment of one case

/// The variables the SDK reads, removed from the overlay of each case.
const SDK_VARS: [&str; 8] = [
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORG_ID",
    "OPENAI_PROJECT_ID",
    "AZURE_OPENAI_API_KEY",
    "AZURE_OPENAI_AD_TOKEN",
    "OPENAI_API_VERSION",
    "AZURE_OPENAI_ENDPOINT",
];

/// `py::env::isolate()` with the variables of the SDK removed (then set as the case asks), and the two
/// seams set: the sleep records its waits, the random number is fixed.
struct Case {
    waits: Arc<Mutex<Vec<f64>>>,
    _sleep: PatchGuard,
    _random: PatchGuard,
    _env: crate::py::env::EnvGuard,
}

impl Case {
    fn new(env: &[(&str, &str)], random: f64) -> Case {
        let guard = crate::py::env::isolate();
        for name in SDK_VARS {
            crate::py::env::remove(name);
        }
        for (k, v) in env {
            crate::py::env::set(k, v);
        }
        let waits = Arc::new(Mutex::new(Vec::new()));
        let recorded = waits.clone();
        let sleep: SleepFn = Arc::new(move |s| recorded.lock().unwrap().push(s));
        let random_fn: RandomFn = Arc::new(move || random);
        Case {
            waits,
            _sleep: SLEEP.set(sleep),
            _random: RANDOM.set(random_fn),
            _env: guard,
        }
    }

    fn waits(&self) -> Vec<f64> {
        self.waits.lock().unwrap().clone()
    }
}

/// A chat message `{"role": .., "content": ..}`.
fn msg(role: &str, content: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("role".to_string(), Value::String(role.to_string()));
    m.insert("content".to_string(), Value::String(content.to_string()));
    m
}

/// The request of most probe cases: one user message `p`, model `model`, `max_tokens=1`.
fn small(model: &str) -> ChatRequest {
    ChatRequest::new(model, vec![msg("user", "p")]).max_tokens(1)
}

/// `(class name, str(e))` of a result.
fn shown<T>(result: &Result<T, OpenAIError>) -> (String, String) {
    match result {
        Ok(_) => ("ok".to_string(), String::new()),
        Err(e) => (e.class_name().to_string(), e.to_string()),
    }
}

fn pair(class: &str, text: &str) -> (String, String) {
    (class.to_string(), text.to_string())
}

/// The headers a test expects, sorted as `Seen::compared_headers` gives them.
fn want_headers(headers: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut want: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    want.sort();
    want
}

/// `models_list()` of an `OpenAI` client at `base` + `path` against a listener that plays `script`: the
/// result, the request lines, the waits.
fn run_models(
    path: &str,
    script: Vec<Step>,
    random: f64,
) -> (Result<(), OpenAIError>, Vec<String>, Vec<f64>) {
    let server = Server::start(script);
    let case = Case::new(&[], random);
    let client =
        OpenAI::new(Some("sk-test"), Some(&format!("{}{path}", server.base))).expect("a client");
    let result = client.models_list();
    (result, server.lines(), case.waits())
}

/// `chat_completions_create(small("m"))` of an `OpenAI` client at `<s>/v1` against `script`.
fn run_chat(
    script: Vec<Step>,
    random: f64,
) -> (Result<ChatCompletion, OpenAIError>, Vec<String>, Vec<f64>) {
    let server = Server::start(script);
    let case = Case::new(&[], random);
    let client =
        OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", server.base))).expect("a client");
    let result = client.chat_completions_create(&small("m"));
    (result, server.lines(), case.waits())
}

// ---- the tests

/// What probe p01 reads off a client: api_key, auth headers, base_url, default query, organization, project.
type View = (
    String,
    Vec<(&'static str, String)>,
    String,
    Vec<(String, String)>,
    Option<String>,
    Option<String>,
);

fn view_openai(c: &OpenAI) -> View {
    let owned = |o: Option<&str>| o.map(str::to_string);
    (
        c.api_key().to_string(),
        c.auth_headers(),
        c.base_url(),
        c.default_query(),
        owned(c.organization()),
        owned(c.project()),
    )
}

fn view_azure(c: &AzureOpenAI) -> View {
    let owned = |o: Option<&str>| o.map(str::to_string);
    (
        c.api_key().to_string(),
        c.auth_headers(),
        c.base_url(),
        c.default_query(),
        owned(c.organization()),
        owned(c.project()),
    )
}

/// The view of a client with key `key`, no organization and no project.
fn plain(key: &str, base_url: &str, query: &[(&str, &str)]) -> View {
    let auth = if key.is_empty() {
        vec![]
    } else {
        vec![("Authorization", format!("Bearer {key}"))]
    };
    let query = query
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    (
        key.to_string(),
        auth,
        base_url.to_string(),
        query,
        None,
        None,
    )
}

#[test]
fn client_init_reads_env() {
    const URL: &str = "https://llm.example.com/v1";
    const SHOWN: &str = "https://llm.example.com/v1/";
    let ok = |key: &str, base: &str| Ok::<View, (String, String)>(plain(key, base, &[]));
    let missing = Err(pair("OpenAIError", MISSING_API_KEY_TEXT));
    // (api_key, base_url, env, view or (class, text)): probe p01
    type Row<'a> = (
        Option<&'a str>,
        Option<&'a str>,
        Vec<(&'a str, &'a str)>,
        Result<View, (String, String)>,
    );
    let rows: Vec<Row> = vec![
        (Some("sk-test"), Some(URL), vec![], ok("sk-test", SHOWN)),
        (
            Some("sk-test"),
            Some("https://llm.example.com/v1/"),
            vec![],
            ok("sk-test", SHOWN),
        ),
        (
            Some("sk-test"),
            Some("http://localhost:4000"),
            vec![],
            ok("sk-test", "http://localhost:4000"),
        ),
        (
            Some("sk-test"),
            None,
            vec![],
            ok("sk-test", "https://api.openai.com/v1/"),
        ),
        (
            Some("sk-test"),
            None,
            vec![("OPENAI_BASE_URL", "http://env.example/v9")],
            ok("sk-test", "http://env.example/v9/"),
        ),
        (
            Some("sk-test"),
            Some("http://arg.example/v1"),
            vec![("OPENAI_BASE_URL", "http://env.example/v9")],
            ok("sk-test", "http://arg.example/v1/"),
        ),
        (Some("sk-test"), Some(""), vec![], ok("sk-test", "")),
        (
            Some("sk-test"),
            Some(""),
            vec![("OPENAI_BASE_URL", "http://env.example/v9")],
            ok("sk-test", ""),
        ),
        (None, Some(URL), vec![], missing.clone()),
        (
            None,
            Some(URL),
            vec![("OPENAI_API_KEY", "sk-env")],
            ok("sk-env", SHOWN),
        ),
        (
            Some("sk-arg"),
            Some(URL),
            vec![("OPENAI_API_KEY", "sk-env")],
            ok("sk-arg", SHOWN),
        ),
        (Some(""), Some(URL), vec![], ok("", SHOWN)),
        (
            Some(""),
            Some(URL),
            vec![("OPENAI_API_KEY", "sk-env")],
            ok("", SHOWN),
        ),
        (None, Some(URL), vec![("OPENAI_API_KEY", "")], ok("", SHOWN)),
        (
            Some("not-needed-for-bedrock"),
            None,
            vec![],
            ok("not-needed-for-bedrock", "https://api.openai.com/v1/"),
        ),
        (
            Some("sk-test"),
            Some(URL),
            vec![("OPENAI_ORG_ID", "org-1"), ("OPENAI_PROJECT_ID", "proj-1")],
            Ok((
                "sk-test".to_string(),
                vec![("Authorization", "Bearer sk-test".to_string())],
                SHOWN.to_string(),
                vec![],
                Some("org-1".to_string()),
                Some("proj-1".to_string()),
            )),
        ),
        (
            Some("sk-test"),
            Some(URL),
            vec![("OPENAI_ORG_ID", ""), ("OPENAI_PROJECT_ID", "")],
            Ok((
                "sk-test".to_string(),
                vec![("Authorization", "Bearer sk-test".to_string())],
                SHOWN.to_string(),
                vec![],
                Some(String::new()),
                Some(String::new()),
            )),
        ),
    ];
    for (key, base, env, want) in rows {
        let _case = Case::new(&env, 0.0);
        let got = OpenAI::new(key, base)
            .map(|c| view_openai(&c))
            .map_err(|e| shown::<()>(&Err(e)));
        assert_eq!(got, want, "{key:?} {base:?} {env:?}");
    }
    // the defaults of every client
    let _case = Case::new(&[], 0.0);
    let client = OpenAI::new(Some("k"), None).unwrap();
    assert_eq!(client.max_retries(), 2);
    assert_eq!(client.timeout(), Duration::from_secs(600));
    assert_eq!(client.connect_timeout, Duration::from_secs(5));
    let client = client
        .with_max_retries(5)
        .with_timeout(Duration::from_millis(250));
    assert_eq!(client.max_retries(), 5);
    assert_eq!(
        (client.timeout(), client.connect_timeout),
        (Duration::from_millis(250), Duration::from_millis(250))
    );
    // Debug hides the key
    let text = format!("{:?}", OpenAI::new(Some("sk-secret"), Some(URL)).unwrap());
    assert!(
        text.contains("llm.example.com") && !text.contains("sk-secret"),
        "{text}"
    );
    // str(base_url) for other shapes
    for (base, want) in [
        ("http://h/v1?t=a", "http://h/v1?t=a/"),
        ("/openai", "/openai/"),
        ("https://h/v1#frag", "https://h/v1/#frag"),
        ("https://h/", "https://h/"),
    ] {
        assert_eq!(wire::shown_base_url(base), want, "{base}");
    }
    // the error is an openai error and travels as AnyError
    let e = OpenAI::new(None, None).unwrap_err();
    assert!(e.is_openai_error() && !e.is_bad_request());
    assert_eq!((e.body(), e.status_code()), (None, None));
    let any: crate::py::exceptions::AnyError = e.into();
    assert_eq!(
        crate::py::exceptions::format_exc(any.as_ref()),
        format!("OpenAIError: {MISSING_API_KEY_TEXT}")
    );
}

#[test]
fn azure_client_init() {
    const EP: &str = "https://res.openai.azure.com";
    const SHOWN: &str = "https://res.openai.azure.com/openai/";
    let ok = |key: &str, base: &str, version: &str| {
        Ok::<View, (String, String)>(plain(key, base, &[("api-version", version)]))
    };
    let missing = Err(pair("OpenAIError", AZURE_MISSING_CREDENTIALS_TEXT));
    let no_version = Err(pair("ValueError", AZURE_MISSING_API_VERSION_TEXT));
    let no_endpoint = Err(pair("ValueError", AZURE_MISSING_ENDPOINT_TEXT));
    // (api_key, api_version, endpoint, env, view or (class, text)): probe p01
    type Row<'a> = (
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        Vec<(&'a str, &'a str)>,
        Result<View, (String, String)>,
    );
    let v = Some(AZ_VERSION);
    let rows: Vec<Row> = vec![
        (
            Some("az-key"),
            v,
            Some(EP),
            vec![],
            ok("az-key", SHOWN, AZ_VERSION),
        ),
        (
            Some("az-key"),
            v,
            Some("https://res.openai.azure.com/"),
            vec![],
            ok("az-key", SHOWN, AZ_VERSION),
        ),
        (
            Some("az-key"),
            v,
            Some("https://res.openai.azure.com///"),
            vec![],
            ok("az-key", SHOWN, AZ_VERSION),
        ),
        (
            Some("az-key"),
            v,
            Some("https://res.openai.azure.com/openai"),
            vec![],
            ok(
                "az-key",
                "https://res.openai.azure.com/openai/openai/",
                AZ_VERSION,
            ),
        ),
        (None, v, Some(EP), vec![], missing.clone()),
        (
            None,
            v,
            Some(EP),
            vec![("AZURE_OPENAI_API_KEY", "az-env")],
            ok("az-env", SHOWN, AZ_VERSION),
        ),
        (
            None,
            v,
            Some(EP),
            vec![("OPENAI_API_KEY", "sk-env")],
            missing.clone(),
        ),
        (
            None,
            v,
            Some(EP),
            vec![("AZURE_OPENAI_AD_TOKEN", "ad-env")],
            ok(AZURE_MISSING_API_KEY, SHOWN, AZ_VERSION),
        ),
        (Some(""), v, Some(EP), vec![], ok("", SHOWN, AZ_VERSION)),
        (Some("az-key"), None, Some(EP), vec![], no_version.clone()),
        (
            Some("az-key"),
            None,
            Some(EP),
            vec![("OPENAI_API_VERSION", "2023-05-15")],
            ok("az-key", SHOWN, "2023-05-15"),
        ),
        (
            Some("az-key"),
            Some(""),
            Some(EP),
            vec![],
            ok("az-key", SHOWN, ""),
        ),
        (Some("az-key"), v, None, vec![], no_endpoint.clone()),
        (
            Some("az-key"),
            v,
            None,
            vec![("AZURE_OPENAI_ENDPOINT", "https://env.openai.azure.com/")],
            ok("az-key", "https://env.openai.azure.com/openai/", AZ_VERSION),
        ),
        (
            Some("az-key"),
            v,
            None,
            vec![("OPENAI_BASE_URL", "http://env.example/v9")],
            no_endpoint.clone(),
        ),
        (
            Some("az-key"),
            v,
            Some(""),
            vec![],
            ok("az-key", "/openai/", AZ_VERSION),
        ),
        // the order of the checks: credentials, then version, then endpoint
        (None, None, None, vec![], missing.clone()),
        (Some("k"), None, None, vec![], no_version.clone()),
    ];
    for (key, version, endpoint, env, want) in rows {
        let _case = Case::new(&env, 0.0);
        let got = AzureOpenAI::new(key, version, endpoint)
            .map(|c| view_azure(&c))
            .map_err(|e| shown::<()>(&Err(e)));
        assert_eq!(got, want, "{key:?} {version:?} {endpoint:?} {env:?}");
    }
    let _case = Case::new(
        &[("OPENAI_ORG_ID", "org-1"), ("OPENAI_PROJECT_ID", "proj-1")],
        0.0,
    );
    let client = AzureOpenAI::new(Some("az-key"), v, Some(EP)).unwrap();
    assert_eq!(
        (client.organization(), client.project()),
        (Some("org-1"), Some("proj-1"))
    );
    assert_eq!(
        (client.max_retries(), client.timeout()),
        (2, Duration::from_secs(600))
    );
    let text = format!(
        "{:?}",
        AzureOpenAI::new(Some("az-secret"), v, Some(EP)).unwrap()
    );
    assert!(
        text.contains("res.openai.azure.com") && !text.contains("az-secret"),
        "{text}"
    );
    let e = AzureOpenAI::new(Some("k"), None, Some(EP)).unwrap_err();
    assert!(!e.is_openai_error());
}

/// One chat call of an `OpenAI` client at `<s><path>` with `env`: the one request the listener saw and
/// the content of the answer.
fn one_chat(
    key: &str,
    path: &str,
    env: &[(&str, &str)],
    req: &ChatRequest,
) -> (Seen, Option<Value>) {
    let server = Server::start(vec![json(200, HELLO)]);
    let _case = Case::new(env, 0.0);
    let client = OpenAI::new(Some(key), Some(&format!("{}{path}", server.base))).expect("a client");
    let answer = client.chat_completions_create(req).expect("an answer");
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    let content = answer.choices.unwrap()[0].message.clone().unwrap().content;
    (seen[0].clone(), content)
}

#[test]
fn chat_request_wire() {
    let hello = Some(Value::String("hello".to_string()));
    fn common(auth: Option<&str>) -> Vec<(&str, &str)> {
        let mut h = vec![
            ("accept", "application/json"),
            ("content-type", "application/json"),
            ("user-agent", USER_AGENT),
        ];
        if let Some(a) = auth {
            h.push(("authorization", a));
        }
        h
    }
    let p_body = r#"{"messages":[{"role":"user","content":"p"}],"model":"m","max_tokens":1}"#;
    // max_tokens, no system prompt
    let req = ChatRequest::new(
        "claude-sonnet-4",
        vec![msg("user", "Group these components.")],
    )
    .max_tokens(32768);
    let (seen, content) = one_chat("sk-test", "/v1", &[], &req);
    assert_eq!(seen.line, "POST /v1/chat/completions");
    assert_eq!(
        seen.body_text(),
        r#"{"messages":[{"role":"user","content":"Group these components."}],"model":"claude-sonnet-4","max_tokens":32768}"#
    );
    assert_eq!(seen.header("content-length"), Some("111"));
    assert_eq!(
        seen.compared_headers(),
        want_headers(&common(Some("Bearer sk-test")))
    );
    assert_eq!(content, hello);
    // max_completion_tokens, system prompt
    let req = ChatRequest::new(
        "gpt-4o",
        vec![
            msg("system", "You are a helpful assistant."),
            msg("user", "Group these components."),
        ],
    )
    .max_completion_tokens(32768);
    let (seen, _) = one_chat("sk-test", "/v1", &[], &req);
    assert_eq!(
        seen.body_text(),
        r#"{"messages":[{"role":"system","content":"You are a helpful assistant."},{"role":"user","content":"Group these components."}],"model":"gpt-4o","max_completion_tokens":32768}"#
    );
    assert_eq!(seen.header("content-length"), Some("172"));
    // non-ASCII, quotes, new lines and control characters
    let user = "Tiếng Việt \u{2028} \"q\" 'a' \\ /\n\ttab \u{1} é 日本 😀 </script>";
    let req =
        ChatRequest::new("m", vec![msg("system", "sys\r\n"), msg("user", user)]).max_tokens(1);
    let (seen, _) = one_chat("sk-test", "/v1", &[], &req);
    assert_eq!(
        seen.body_text(),
        "{\"messages\":[{\"role\":\"system\",\"content\":\"sys\\r\\n\"},{\"role\":\"user\",\"content\":\"Tiếng Việt \u{2028} \\\"q\\\" 'a' \\\\ /\\n\\ttab \\u0001 é 日本 😀 </script>\"}],\"model\":\"m\",\"max_tokens\":1}"
    );
    // the base URL forms
    for (path, line) in [
        ("/v1/", "POST /v1/chat/completions"),
        ("", "POST /chat/completions"),
        ("/api/openai/v1", "POST /api/openai/v1/chat/completions"),
        ("/v1?tenant=a", "POST /v1?tenant=a/chat/completions"),
    ] {
        let (seen, content) = one_chat("sk-test", path, &[], &small("m"));
        assert_eq!(seen.line, line, "{path}");
        assert_eq!(seen.body_text(), p_body);
        assert_eq!(content, hello);
    }
    // an empty key: no Authorization
    let (seen, _) = one_chat("", "/v1", &[], &small("m"));
    assert_eq!(seen.compared_headers(), want_headers(&common(None)));
    // organization and project from the environment
    let (seen, _) = one_chat(
        "sk-test",
        "/v1",
        &[("OPENAI_ORG_ID", "org-1"), ("OPENAI_PROJECT_ID", "proj-1")],
        &small("m"),
    );
    let mut want = common(Some("Bearer sk-test"));
    want.extend([
        ("openai-organization", "org-1"),
        ("openai-project", "proj-1"),
    ]);
    assert_eq!(seen.compared_headers(), want_headers(&want));
    // the model name goes into the body only
    let (seen, _) = one_chat("sk-test", "/v1", &[], &small("anthropic/claude-3.5:beta"));
    assert_eq!(seen.line, "POST /v1/chat/completions");
    assert_eq!(
        seen.body_text(),
        r#"{"messages":[{"role":"user","content":"p"}],"model":"anthropic/claude-3.5:beta","max_tokens":1}"#
    );
    // the body writer itself: key order, both token keys, no token key
    let both = ChatRequest::new("m", vec![])
        .max_tokens(2)
        .max_completion_tokens(3);
    assert_eq!(
        String::from_utf8(both.to_json_bytes()).unwrap(),
        r#"{"messages":[],"model":"m","max_completion_tokens":3,"max_tokens":2}"#
    );
    let none = ChatRequest::new("m", vec![msg("user", "x")]);
    assert_eq!(
        String::from_utf8(none.to_json_bytes()).unwrap(),
        r#"{"messages":[{"role":"user","content":"x"}],"model":"m"}"#
    );
    // the same bytes go out on each retry
    let server = Server::start(vec![json(500, P06_ERROR), json(200, HELLO)]);
    let _case = Case::new(&[], 0.0);
    let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", server.base))).unwrap();
    client.chat_completions_create(&small("m")).unwrap();
    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        (seen[0].body_text(), seen[1].body_text()),
        (p_body.to_string(), p_body.to_string())
    );
    assert_eq!(seen[0].compared_headers(), seen[1].compared_headers());
}

/// One chat call of an `AzureOpenAI` client: the request the listener saw.
fn one_azure_chat(
    key: Option<&str>,
    version: &str,
    endpoint_path: &str,
    env: &[(&str, &str)],
    req: &ChatRequest,
) -> Seen {
    let server = Server::start(vec![json(200, HELLO)]);
    let _case = Case::new(env, 0.0);
    let endpoint = format!("{}{endpoint_path}", server.base);
    let client = AzureOpenAI::new(key, Some(version), Some(&endpoint)).expect("a client");
    let answer = client.chat_completions_create(req).expect("an answer");
    assert_eq!(
        answer.choices.unwrap()[0].message.clone().unwrap().content,
        Some(Value::String("hello".to_string()))
    );
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    seen[0].clone()
}

#[test]
fn azure_chat_request_wire() {
    let common = |extra: &[(&'static str, &'static str)]| {
        let mut h = vec![
            ("accept", "application/json"),
            ("content-type", "application/json"),
            ("user-agent", AZURE_USER_AGENT),
        ];
        h.extend_from_slice(extra);
        want_headers(&h)
    };
    let line =
        format!("POST /openai/deployments/my-deploy/chat/completions?api-version={AZ_VERSION}");
    // the deployment
    let req = ChatRequest::new(
        "my-deploy",
        vec![msg("system", "sys"), msg("user", "Group these.")],
    )
    .max_tokens(4096);
    let seen = one_azure_chat(Some("az-key"), AZ_VERSION, "", &[], &req);
    assert_eq!(seen.line, line);
    assert_eq!(
        seen.body_text(),
        r#"{"messages":[{"role":"system","content":"sys"},{"role":"user","content":"Group these."}],"model":"my-deploy","max_tokens":4096}"#
    );
    assert_eq!(seen.header("content-length"), Some("127"));
    assert_eq!(
        seen.compared_headers(),
        common(&[("api-key", "az-key"), ("authorization", "Bearer az-key")])
    );
    // an endpoint with a trailing slash
    let seen = one_azure_chat(Some("az-key"), AZ_VERSION, "/", &[], &small("my-deploy"));
    assert_eq!(seen.line, line);
    assert_eq!(
        seen.body_text(),
        r#"{"messages":[{"role":"user","content":"p"}],"model":"my-deploy","max_tokens":1}"#
    );
    // a deployment name that needs escapes
    let seen = one_azure_chat(
        Some("az-key"),
        AZ_VERSION,
        "",
        &[],
        &small("my deploy/v1?x"),
    );
    assert_eq!(
        seen.line,
        format!("POST /openai/deployments/my%20deploy/v1?api-version={AZ_VERSION}")
    );
    assert_eq!(
        seen.body_text(),
        r#"{"messages":[{"role":"user","content":"p"}],"model":"my deploy/v1?x","max_tokens":1}"#
    );
    // an empty key: an empty api-key, no Authorization
    let seen = one_azure_chat(Some(""), AZ_VERSION, "", &[], &small("my-deploy"));
    assert_eq!(seen.compared_headers(), common(&[("api-key", "")]));
    // the AD token beside the key: Authorization with the token, no api-key
    let seen = one_azure_chat(
        Some("az-key"),
        AZ_VERSION,
        "",
        &[("AZURE_OPENAI_AD_TOKEN", "ad-env")],
        &small("my-deploy"),
    );
    assert_eq!(
        seen.compared_headers(),
        common(&[("authorization", "Bearer ad-env")])
    );
    // the AD token alone: the sentinel key is never sent
    let seen = one_azure_chat(
        None,
        AZ_VERSION,
        "",
        &[("AZURE_OPENAI_AD_TOKEN", "ad-env")],
        &small("my-deploy"),
    );
    assert_eq!(
        seen.compared_headers(),
        common(&[("authorization", "Bearer ad-env")])
    );
    // organization and project go out too
    let seen = one_azure_chat(
        Some("az-key"),
        AZ_VERSION,
        "",
        &[("OPENAI_ORG_ID", "o"), ("OPENAI_PROJECT_ID", "p")],
        &small("d"),
    );
    assert_eq!(
        seen.compared_headers(),
        common(&[
            ("api-key", "az-key"),
            ("authorization", "Bearer az-key"),
            ("openai-organization", "o"),
            ("openai-project", "p")
        ])
    );
    // an empty version: no query at all
    let seen = one_azure_chat(Some("az-key"), "", "", &[], &small("d"));
    assert_eq!(seen.line, "POST /openai/deployments/d/chat/completions");
    // models.list of Azure: the same headers without Content-Type
    let server = Server::start(vec![json(200, TWO_MODELS)]);
    let _case = Case::new(&[], 0.0);
    let client = AzureOpenAI::new(Some("az-key"), Some(AZ_VERSION), Some(&server.base)).unwrap();
    assert_eq!(client.models_list(), Ok(()));
    let seen = server.seen();
    assert_eq!(
        seen[0].line,
        format!("GET /openai/models?api-version={AZ_VERSION}")
    );
    assert!(seen[0].body.is_empty());
    assert_eq!(
        seen[0].compared_headers(),
        want_headers(&[
            ("accept", "application/json"),
            ("user-agent", AZURE_USER_AGENT),
            ("api-key", "az-key"),
            ("authorization", "Bearer az-key")
        ])
    );
}

/// `METHOD path?query` of a URL as reqwest sends it.
fn target(url: &reqwest::Url) -> String {
    match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    }
}

/// The target of the Azure chat call: the same steps as `AzureOpenAI::chat_completions_create`.
fn azure_chat_target(endpoint: &str, model: &str, version: &str) -> Option<String> {
    let _case = Case::new(&[], 0.0);
    let client = AzureOpenAI::new(Some("k"), Some(version), Some(endpoint)).unwrap();
    let path = if wire::base_path_has_deployments(&client.base_url) {
        CHAT_ENDPOINT.to_string()
    } else {
        format!("/deployments/{model}{CHAT_ENDPOINT}")
    };
    wire::request_url(&client.base_url, &path, client.query()).map(|u| target(&u))
}

#[test]
fn url_joining() {
    let s = "http://127.0.0.1:9";
    // OpenAI: (base path, endpoint, target)
    for (path, endpoint, want) in [
        ("/v1", CHAT_ENDPOINT, "/v1/chat/completions"),
        ("/v1/", CHAT_ENDPOINT, "/v1/chat/completions"),
        ("/v1", MODELS_ENDPOINT, "/v1/models"),
        ("", CHAT_ENDPOINT, "/chat/completions"),
        ("", MODELS_ENDPOINT, "/models"),
        ("/", MODELS_ENDPOINT, "/models"),
        (
            "/api/openai/v1",
            CHAT_ENDPOINT,
            "/api/openai/v1/chat/completions",
        ),
        (
            "/v1?tenant=a",
            CHAT_ENDPOINT,
            "/v1?tenant=a/chat/completions",
        ),
        ("/v1?tenant=a", MODELS_ENDPOINT, "/v1?tenant=a/models"),
        ("/v1?", MODELS_ENDPOINT, "/v1?/models"),
        ("/v1//", MODELS_ENDPOINT, "/v1//models"),
        ("/v1#frag", CHAT_ENDPOINT, "/v1/chat/completions"),
        ("/my v1", CHAT_ENDPOINT, "/my%20v1/chat/completions"),
    ] {
        let url = wire::request_url(&format!("{s}{path}"), endpoint, wire::Query::Keep)
            .expect("an http URL");
        assert_eq!(target(&url), want, "{path} {endpoint}");
        assert_eq!(url.fragment(), None);
    }
    let upper =
        wire::request_url("HTTP://127.0.0.1:9/v1", CHAT_ENDPOINT, wire::Query::Keep).unwrap();
    assert_eq!(upper.as_str(), "http://127.0.0.1:9/v1/chat/completions");
    let https = wire::request_url(
        "https://api.openai.com/v1",
        CHAT_ENDPOINT,
        wire::Query::Keep,
    )
    .unwrap();
    assert_eq!(https.as_str(), "https://api.openai.com/v1/chat/completions");
    for base in [
        "",
        "localhost:4000/v1",
        " http://127.0.0.1:9/v1",
        "ftp://h/v1",
        "/openai",
        "ws://h/v1",
    ] {
        assert_eq!(
            wire::request_url(base, CHAT_ENDPOINT, wire::Query::Keep),
            None,
            "{base:?}"
        );
    }
    // Azure: (endpoint path, model, version, target)
    let v = AZ_VERSION;
    for (path, model, version, want) in [
        (
            "",
            "my-deploy",
            v,
            format!("/openai/deployments/my-deploy/chat/completions?api-version={v}"),
        ),
        (
            "/",
            "my-deploy",
            v,
            format!("/openai/deployments/my-deploy/chat/completions?api-version={v}"),
        ),
        (
            "",
            "my deploy/v1?x",
            v,
            format!("/openai/deployments/my%20deploy/v1?api-version={v}"),
        ),
        ("", "d?x=1", "", "/openai/deployments/d".to_string()),
        (
            "",
            "a#b",
            "v1",
            "/openai/deployments/a?api-version=v1".to_string(),
        ),
        (
            "",
            "a%2Fbé",
            "v1",
            "/openai/deployments/a%2Fb%C3%A9/chat/completions?api-version=v1".to_string(),
        ),
        (
            "",
            "",
            "v1",
            "/openai/deployments//chat/completions?api-version=v1".to_string(),
        ),
        (
            "/x/deployments/d",
            "dep",
            "v1",
            "/x/deployments/d/openai/chat/completions?api-version=v1".to_string(),
        ),
        (
            "/Deployments/x",
            "d",
            "v1",
            "/Deployments/x/openai/deployments/d/chat/completions?api-version=v1".to_string(),
        ),
        ("/r?a=b", "d", "v1", "/r?api-version=v1".to_string()),
    ] {
        assert_eq!(
            azure_chat_target(&format!("{s}{path}"), model, version),
            Some(want.clone()),
            "{path} {model} {version}"
        );
    }
    assert_eq!(azure_chat_target("", "d", "v1"), None);
    // Azure models: (endpoint path, version, target)
    for (path, version, want) in [
        ("", v, format!("/openai/models?api-version={v}")),
        ("/", v, format!("/openai/models?api-version={v}")),
        (
            "/openai",
            v,
            format!("/openai/openai/models?api-version={v}"),
        ),
        (
            "",
            "2024 12&x=1",
            "/openai/models?api-version=2024+12%26x%3D1".to_string(),
        ),
        ("", "", "/openai/models".to_string()),
    ] {
        let _case = Case::new(&[], 0.0);
        let client =
            AzureOpenAI::new(Some("k"), Some(version), Some(&format!("{s}{path}"))).unwrap();
        let url = wire::request_url(&client.base_url, MODELS_ENDPOINT, client.query()).unwrap();
        assert_eq!(target(&url), want, "{path} {version}");
    }
    // the same through a listener
    let (result, lines, _) = run_models("/v1?tenant=a", vec![json(200, TWO_MODELS)], 0.0);
    assert_eq!(
        (result, lines),
        (Ok(()), vec!["GET /v1?tenant=a/models".to_string()])
    );
    let (result, lines, _) = run_models("/my v1", vec![json(200, TWO_MODELS)], 0.0);
    assert_eq!(
        (result, lines),
        (Ok(()), vec!["GET /my%20v1/models".to_string()])
    );
    let seen = one_azure_chat(Some("k"), "v1", "", &[], &small("a%2Fbé"));
    assert_eq!(
        seen.line,
        "POST /openai/deployments/a%2Fb%C3%A9/chat/completions?api-version=v1"
    );
}

#[test]
fn header_rules() {
    let encode = |what: &str| {
        pair(
            "UnicodeEncodeError",
            &format!("'ascii' codec can't encode {what}: ordinal not in range(128)"),
        )
    };
    // a value that is not ASCII fails at once: no request, no wait
    let cases: Vec<(&str, Vec<(&str, &str)>, (String, String))> = vec![
        ("ké", vec![], encode("character '\\xe9' in position 8")),
        ("k日本", vec![], encode("characters in position 8-9")),
        (
            "k😀",
            vec![],
            encode("character '\\U0001f600' in position 8"),
        ),
        (
            "k\u{2028}",
            vec![],
            encode("character '\\u2028' in position 8"),
        ),
        (
            "ké",
            vec![("OPENAI_ORG_ID", "é")],
            encode("character '\\xe9' in position 8"),
        ),
        (
            "k",
            vec![("OPENAI_ORG_ID", "oé")],
            encode("character '\\xe9' in position 1"),
        ),
        (
            "k",
            vec![("OPENAI_PROJECT_ID", "éé")],
            encode("characters in position 0-1"),
        ),
    ];
    for (key, env, want) in cases {
        let server = Server::start(vec![json(200, HELLO)]);
        let case = Case::new(&env, 0.0);
        let client = OpenAI::new(Some(key), Some(&format!("{}/v1", server.base))).unwrap();
        let result = client.chat_completions_create(&small("m"));
        assert_eq!(shown(&result), want, "{key} {env:?}");
        assert!(server.lines().is_empty());
        assert!(case.waits().is_empty());
        let result = client.models_list();
        assert_eq!(shown(&result), want, "{key} {env:?}");
    }
    // Azure: the AD token, then the key of api-key
    let server = Server::start(vec![json(200, TWO_MODELS)]);
    {
        let _case = Case::new(&[("AZURE_OPENAI_AD_TOKEN", "tö")], 0.0);
        let client = AzureOpenAI::new(Some("k"), Some("v1"), Some(&server.base)).unwrap();
        assert_eq!(
            shown(&client.models_list()),
            encode("character '\\xf6' in position 8")
        );
    }
    {
        let _case = Case::new(&[], 0.0);
        let client = AzureOpenAI::new(Some("ké"), Some("v1"), Some(&server.base)).unwrap();
        assert_eq!(
            shown(&client.models_list()),
            encode("character '\\xe9' in position 8")
        );
        let client = AzureOpenAI::new(Some(""), Some("v1"), Some(&server.base)).unwrap();
        assert_eq!(client.models_list(), Ok(()));
    }
    assert!(server
        .seen()
        .iter()
        .all(|s| s.header("authorization").is_none()));
    // values the HTTP layer refuses: no request, two waits, then Connection error.
    let connection = pair("APIConnectionError", CONNECTION_ERROR_TEXT);
    for (key, env) in [
        ("k ", vec![]),
        ("k\ny", vec![]),
        ("k\ty ", vec![]),
        ("k", vec![("OPENAI_ORG_ID", "o1 ")]),
        ("k", vec![("OPENAI_PROJECT_ID", "\tp")]),
        ("k\u{1}", vec![]),
    ] {
        let server = Server::start(vec![json(200, HELLO)]);
        let case = Case::new(&env, 0.0);
        let client = OpenAI::new(Some(key), Some(&format!("{}/v1", server.base))).unwrap();
        assert_eq!(
            shown(&client.chat_completions_create(&small("m"))),
            connection,
            "{key:?} {env:?}"
        );
        assert_eq!(case.waits(), vec![0.5, 1.0]);
        assert!(server.lines().is_empty());
    }
    let server = Server::start(vec![json(200, TWO_MODELS)]);
    let case = Case::new(&[("AZURE_OPENAI_AD_TOKEN", "")], 0.0);
    let client = AzureOpenAI::new(Some("k"), Some("v1"), Some(&server.base)).unwrap();
    assert_eq!(shown(&client.models_list()), connection);
    assert_eq!(case.waits(), vec![0.5, 1.0]);
    assert!(server.lines().is_empty());
    drop(case);
    // spaces inside a value, and a space at the start of a key (inside `Bearer  k`), go out
    let server = Server::start(vec![json(200, TWO_MODELS)]);
    let _case = Case::new(&[("OPENAI_ORG_ID", "o 1"), ("OPENAI_PROJECT_ID", "")], 0.0);
    let client = OpenAI::new(Some(" k"), Some(&format!("{}/v1", server.base))).unwrap();
    assert_eq!(client.models_list(), Ok(()));
    let seen = server.seen();
    assert_eq!(seen[0].header("authorization"), Some("Bearer  k"));
    assert_eq!(seen[0].header("openai-organization"), Some("o 1"));
    assert_eq!(seen[0].header("openai-project"), Some(""));
    // no compression is asked for, and none of the SDK's own headers
    assert_eq!(seen[0].header("accept-encoding"), None);
    assert!(seen[0]
        .headers
        .iter()
        .all(|(k, _)| !k.starts_with("x-stainless")));
    assert_eq!(seen[0].header("user-agent"), Some(USER_AGENT));
    assert_eq!(seen[0].header("accept"), Some("application/json"));
    assert_eq!(seen[0].header("content-type"), None);
}

/// The answer of a chat call whose 200 answer has `body` (JSON content type).
fn chat_answer_of(body: &str) -> Result<ChatCompletion, OpenAIError> {
    run_chat(vec![json(200, body)], 0.0).0
}

/// A chat answer built from the plain case with one part replaced: `choice` is the one choice object.
fn with_choice(choice: &str) -> String {
    format!(
        r#"{{"model": "served-model", "choices": [{choice}], "usage": {{"prompt_tokens": 11, "completion_tokens": 2, "total_tokens": 13}}}}"#
    )
}

fn s(text: &str) -> Option<Value> {
    Some(Value::String(text.to_string()))
}

#[test]
fn chat_response_kept_as_sent() {
    // the plain answer
    let answer = chat_answer_of(HELLO).unwrap();
    assert_eq!(answer.model, s("served-model"));
    let choices = answer.choices.clone().unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].index, Some(Value::from(0)));
    assert_eq!(
        choices[0].message,
        Some(Message {
            content: s("hello")
        })
    );
    assert_eq!(choices[0].finish_reason, s("stop"));
    let usage = answer.usage.clone().unwrap();
    assert_eq!(usage.attr("prompt_tokens"), Some(&Value::from(11)));
    assert_eq!(usage.attr("completion_tokens"), Some(&Value::from(2)));
    assert_eq!(usage.attr("total_tokens"), Some(&Value::from(13)));
    assert_eq!(usage.attr("prompt_tokens_details"), Some(&Value::Null));
    assert_eq!(usage.attr("cost"), None);
    // (choice object, content, finish_reason, index): probe p03
    let message = |content: &str| {
        format!(
            r#"{{"index": 0, "message": {{"role": "assistant", {content}}}, "finish_reason": "stop"}}"#
        )
    };
    let parts: Value = serde_json::from_str(r#"[{"type": "text", "text": "x"}]"#).unwrap();
    let cases: Vec<(String, Option<Message>, Option<Value>, Option<Value>)> = vec![
        (
            r#"{"index": 0, "message": {"role": "assistant", "content": null}, "finish_reason": "length"}"#.to_string(),
            Some(Message { content: None }),
            s("length"),
            Some(Value::from(0)),
        ),
        (r#"{"index": 0, "message": {"role": "assistant"}, "finish_reason": "stop"}"#.to_string(), Some(Message { content: None }), s("stop"), Some(Value::from(0))),
        (message(r#""content": """#), Some(Message { content: s("") }), s("stop"), Some(Value::from(0))),
        (
            message(r#""content": "Tiếng Việt 日本 😀\n```mermaid\n```""#),
            Some(Message { content: s("Tiếng Việt 日本 😀\n```mermaid\n```") }),
            s("stop"),
            Some(Value::from(0)),
        ),
        (message(r#""content": [{"type": "text", "text": "x"}]"#), Some(Message { content: Some(parts) }), s("stop"), Some(Value::from(0))),
        (r#"{"index": 0, "message": {"content": "hello"}}"#.to_string(), Some(Message { content: s("hello") }), None, Some(Value::from(0))),
        (r#"{"index": 0, "message": {"content": "hello"}, "finish_reason": null}"#.to_string(), Some(Message { content: s("hello") }), None, Some(Value::from(0))),
        (r#"{"index": 0, "message": {"content": "hello"}, "finish_reason": "end_turn"}"#.to_string(), Some(Message { content: s("hello") }), s("end_turn"), Some(Value::from(0))),
        (r#"{"message": {"content": "hello"}, "finish_reason": "stop"}"#.to_string(), Some(Message { content: s("hello") }), s("stop"), None),
        (r#"{"index": null, "message": {"content": "hello"}, "finish_reason": "stop"}"#.to_string(), Some(Message { content: s("hello") }), s("stop"), None),
        (r#"{"index": 0, "finish_reason": "stop"}"#.to_string(), None, s("stop"), Some(Value::from(0))),
        (r#"{"index": 0, "message": null, "finish_reason": "stop"}"#.to_string(), None, s("stop"), Some(Value::from(0))),
    ];
    for (choice, message, finish_reason, index) in cases {
        let answer = chat_answer_of(&with_choice(&choice)).unwrap();
        let got = answer.choices.unwrap();
        assert_eq!(
            got,
            vec![Choice {
                index,
                message,
                finish_reason
            }],
            "{choice}"
        );
        assert_eq!(answer.model, s("served-model"));
    }
    // index null on two choices
    let two = format!(
        r#"{{"model": "m", "choices": [{0}, {0}]}}"#,
        r#"{"index": null, "message": {"content": "hello"}, "finish_reason": "stop"}"#
    );
    let answer = chat_answer_of(&two).unwrap();
    assert_eq!(
        answer
            .choices
            .unwrap()
            .iter()
            .map(|c| c.index.clone())
            .collect::<Vec<_>>(),
        vec![None, None]
    );
    assert_eq!(answer.usage, None);
    // choices empty, null, absent; model absent; usage absent or null
    let answer = chat_answer_of(r#"{"model": "served-model", "choices": []}"#).unwrap();
    assert_eq!(answer.choices, Some(vec![]));
    let answer =
        chat_answer_of(r#"{"model": "served-model", "choices": null, "usage": null}"#).unwrap();
    assert_eq!((answer.choices, answer.usage), (None, None));
    let answer = chat_answer_of(r#"{"model": "served-model"}"#).unwrap();
    assert_eq!(answer.choices, None);
    let answer = chat_answer_of(r#"{"choices": [], "model": null}"#).unwrap();
    assert_eq!(answer.model, None);
    // an error object in a 200 body is an answer with nothing in it
    let answer = chat_answer_of(r#"{"error": {"message": "upstream failed"}}"#).unwrap();
    assert_eq!(answer, ChatCompletion::default());
    // wrong JSON types this shape cannot keep (stated limits)
    let answer = chat_answer_of(r#"{"model": 5, "choices": "x", "usage": [1]}"#).unwrap();
    assert_eq!(
        (answer.model, answer.choices, answer.usage),
        (Some(Value::from(5)), None, None)
    );
    let answer = chat_answer_of(r#"{"choices": [1, {"message": "m"}]}"#).unwrap();
    assert_eq!(
        answer.choices,
        Some(vec![Choice::default(), Choice::default()])
    );
}

#[test]
fn usage_model_dump_order() {
    let dump = |sent: &str| {
        let Value::Object(sent) = serde_json::from_str::<Value>(sent).unwrap() else {
            panic!("an object")
        };
        crate::py::json::dumps(
            &Value::Object(Usage::construct(&sent).model_dump()),
            &crate::py::json::DumpOptions::default(),
        )
    };
    // an example
    assert_eq!(
        dump(
            r#"{"zz": 1, "total_tokens": 3, "prompt_tokens_details": {"x": 1, "cached_tokens": 4}, "aa": 2.5, "prompt_tokens": 1}"#
        ),
        r#"{"completion_tokens": null, "prompt_tokens": 1, "total_tokens": 3, "completion_tokens_details": null, "prompt_tokens_details": {"audio_tokens": null, "cached_tokens": 4, "x": 1}, "zz": 1, "aa": 2.5}"#
    );
    // usage with cached tokens: probe p03
    assert_eq!(
        dump(
            r#"{"prompt_tokens": 100, "completion_tokens": 7, "total_tokens": 107, "prompt_tokens_details": {"cached_tokens": 64, "audio_tokens": 0}, "completion_tokens_details": {"reasoning_tokens": 3}}"#
        ),
        r#"{"completion_tokens": 7, "prompt_tokens": 100, "total_tokens": 107, "completion_tokens_details": {"accepted_prediction_tokens": null, "audio_tokens": null, "reasoning_tokens": 3, "rejected_prediction_tokens": null}, "prompt_tokens_details": {"audio_tokens": 0, "cached_tokens": 64}}"#
    );
    // proxy extras keep their order and their types
    assert_eq!(
        dump(
            r#"{"prompt_tokens": 100, "completion_tokens": 7, "total_tokens": 107, "input_tokens": 100, "output_tokens": 7, "cache_read_tokens": 50, "cache_write_tokens": 9, "cost": 0.0012, "cost_usd": 0.0012}"#
        ),
        r#"{"completion_tokens": 7, "prompt_tokens": 100, "total_tokens": 107, "completion_tokens_details": null, "prompt_tokens_details": null, "input_tokens": 100, "output_tokens": 7, "cache_read_tokens": 50, "cache_write_tokens": 9, "cost": 0.0012, "cost_usd": 0.0012}"#
    );
    // float and string counts are not converted
    assert_eq!(
        dump(r#"{"prompt_tokens": 11.0, "completion_tokens": "2"}"#),
        r#"{"completion_tokens": "2", "prompt_tokens": 11.0, "total_tokens": null, "completion_tokens_details": null, "prompt_tokens_details": null}"#
    );
    // an empty object, and details of another JSON type
    assert_eq!(
        dump("{}"),
        r#"{"completion_tokens": null, "prompt_tokens": null, "total_tokens": null, "completion_tokens_details": null, "prompt_tokens_details": null}"#
    );
    assert_eq!(
        dump(r#"{"prompt_tokens_details": [1], "completion_tokens_details": 5}"#),
        r#"{"completion_tokens": null, "prompt_tokens": null, "total_tokens": null, "completion_tokens_details": 5, "prompt_tokens_details": [1]}"#
    );
    // getattr(usage, name, None)
    let Value::Object(sent) = serde_json::from_str::<Value>(
        r#"{"prompt_tokens": 1, "prompt_tokens_details": {"cached_tokens": 4}, "x": null}"#,
    )
    .unwrap() else {
        panic!("an object")
    };
    let usage = Usage::construct(&sent);
    assert_eq!(usage.attr("prompt_tokens"), Some(&Value::from(1)));
    assert_eq!(usage.attr("total_tokens"), Some(&Value::Null));
    assert_eq!(usage.attr("x"), Some(&Value::Null));
    assert_eq!(usage.attr("nope"), None);
    let details = usage.attr("prompt_tokens_details").unwrap();
    assert_eq!(details.get("cached_tokens"), Some(&Value::from(4)));
    assert_eq!(details.get("audio_tokens"), Some(&Value::Null));
    // through a client: the answer's usage keeps the same order
    let answer =
        chat_answer_of(r#"{"choices": [], "usage": {"zz": 1, "prompt_tokens": 2}}"#).unwrap();
    let keys: Vec<String> = answer.usage.unwrap().model_dump().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "completion_tokens",
            "prompt_tokens",
            "total_tokens",
            "completion_tokens_details",
            "prompt_tokens_details",
            "zz"
        ]
    );
}

#[test]
fn success_body_checks() {
    let decode = pair(
        "JSONDecodeError",
        "Expecting value: line 1 column 1 (char 0)",
    );
    let attr = |t: &str| {
        pair(
            "AttributeError",
            &format!("'{t}' object has no attribute 'choices'"),
        )
    };
    let hello = |r: &Result<ChatCompletion, OpenAIError>| {
        r.as_ref()
            .ok()
            .and_then(|a| a.choices.clone())
            .and_then(|c| c[0].message.clone())
            .and_then(|m| m.content)
    };
    // (status, content type, body, class and text, or the content "hello"): probe p03
    let cases: Vec<(u16, Option<&str>, &[u8], Option<(String, String)>)> = vec![
        (200, Some("application/json"), b"[1, 2]", Some(attr("list"))),
        (
            200,
            Some("application/json"),
            b"\"text\"",
            Some(attr("str")),
        ),
        (
            200,
            Some("application/json"),
            b"null",
            Some(attr("NoneType")),
        ),
        (200, Some("application/json"), b"12", Some(attr("int"))),
        (200, Some("application/json"), b"1.5", Some(attr("float"))),
        (200, Some("application/json"), b"true", Some(attr("bool"))),
        (
            200,
            Some("application/json"),
            b"<html>hi</html>",
            Some(decode.clone()),
        ),
        (200, Some("application/json"), b"", Some(decode.clone())),
        (200, Some("text/plain"), HELLO.as_bytes(), None),
        (200, None, HELLO.as_bytes(), None),
        (
            200,
            Some("application/json; charset=utf-8"),
            HELLO.as_bytes(),
            None,
        ),
        (
            200,
            Some("application/vnd.api+json"),
            HELLO.as_bytes(),
            None,
        ),
        (
            200,
            Some("text/html"),
            b"<html>hi</html>",
            Some(attr("str")),
        ),
        (200, Some("text/html"), b"", Some(attr("str"))),
        (201, Some("application/json"), HELLO.as_bytes(), None),
        (299, Some("application/json"), HELLO.as_bytes(), None),
        (204, Some("application/json"), b"", Some(decode.clone())),
        (
            200,
            Some("application/json"),
            b"{\"model\": \"m\", \"x\": \"\xff\"}",
            Some(pair(
                "UnicodeDecodeError",
                "'utf-8' codec can't decode byte 0xff in position 21: invalid start byte",
            )),
        ),
        (
            200,
            Some("text/plain"),
            b"{\"x\": \"\xff\"}",
            Some(attr("str")),
        ),
    ];
    for (status, ct, body, want) in cases {
        let headers: Vec<(&str, &str)> = ct.map(|c| vec![("Content-Type", c)]).unwrap_or_default();
        let (result, lines, waits) = run_chat(vec![answer(status, &headers, body)], 0.0);
        match &want {
            Some(want) => assert_eq!(
                &shown(&result),
                want,
                "{status} {ct:?} {:?}",
                String::from_utf8_lossy(body)
            ),
            None => assert_eq!(hello(&result), s("hello"), "{status} {ct:?}"),
        }
        assert_eq!(lines.len(), 1);
        assert!(waits.is_empty());
    }
    // a byte order mark in front of JSON
    let with_bom = [b"\xef\xbb\xbf".as_slice(), HELLO.as_bytes()].concat();
    let (result, _, _) = run_chat(
        vec![answer(
            200,
            &[("Content-Type", "application/json")],
            &with_bom,
        )],
        0.0,
    );
    assert_eq!(hello(&result), s("hello"));
    // the checker itself
    assert_eq!(
        wire::parse_success(None, b"{}"),
        Ok(Value::Object(Map::new()))
    );
    assert_eq!(
        wire::parse_success(Some("text/html"), b"a\xffb"),
        Ok(Value::String("a\u{fffd}b".to_string()))
    );
    assert_eq!(
        wire::parse_success(Some("text/plain"), b" [1] "),
        Ok(serde_json::json!([1]))
    );
    assert!(matches!(
        wire::parse_success(Some("application/json"), b"x"),
        Err(OpenAIError::Json(_))
    ));
    // the WrongBodyType variant
    let e = OpenAIError::WrongBodyType {
        python_type: "str",
        attribute: "choices",
    };
    assert_eq!(shown::<()>(&Err(e.clone())), attr("str"));
    assert!(!e.is_openai_error());
}

#[test]
fn status_error_texts() {
    // (body sent, str(e), e.body): probe p04
    let v = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    let cases: Vec<(&[u8], &str, Value)> = vec![
        (
            br#"{"error": {"message": "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.", "type": "invalid_request_error", "param": "max_tokens", "code": "unsupported_parameter"}}"#,
            r#"Error code: 400 - {'error': {'message': "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.", 'type': 'invalid_request_error', 'param': 'max_tokens', 'code': 'unsupported_parameter'}}"#,
            v(r#"{"message": "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.", "type": "invalid_request_error", "param": "max_tokens", "code": "unsupported_parameter"}"#),
        ),
        (
            br#"{"error": {"error": {"message": "bad param", "param": "max_completion_tokens", "code": "unsupported_parameter"}}}"#,
            "Error code: 400 - {'error': {'error': {'message': 'bad param', 'param': 'max_completion_tokens', 'code': 'unsupported_parameter'}}}",
            v(r#"{"error": {"message": "bad param", "param": "max_completion_tokens", "code": "unsupported_parameter"}}"#),
        ),
        (
            br#"{"message": "bad param", "param": "max_tokens"}"#,
            "Error code: 400 - {'message': 'bad param', 'param': 'max_tokens'}",
            v(r#"{"message": "bad param", "param": "max_tokens"}"#),
        ),
        (br#"{"error": "Unsupported parameter max_tokens"}"#, "Error code: 400 - {'error': 'Unsupported parameter max_tokens'}", v(r#""Unsupported parameter max_tokens""#)),
        (br#"{"error": null, "detail": "x"}"#, "Error code: 400 - {'error': None, 'detail': 'x'}", Value::Null),
        (br#"[{"error": "x"}]"#, "Error code: 400 - [{'error': 'x'}]", v(r#"[{"error": "x"}]"#)),
        (br#""nope""#, "Error code: 400 - nope", v(r#""nope""#)),
        (b"12", "Error code: 400 - 12", v("12")),
        (b"Unsupported Parameter: max_tokens\n", "Unsupported Parameter: max_tokens", v(r#""Unsupported Parameter: max_tokens""#)),
        (b"<html><body>Bad Request</body></html>", "<html><body>Bad Request</body></html>", v(r#""<html><body>Bad Request</body></html>""#)),
        (b"", "Error code: 400", v(r#""""#)),
        (b"  \n", "Error code: 400", v(r#""""#)),
        (br#"{"error": {"message": "first"}, "error": {"message": "second"}}"#, "Error code: 400 - {'error': {'message': 'second'}}", v(r#"{"message": "second"}"#)),
        (
            br#"{"z": 1, "a": 2, "error": {"param": "p", "message": "m", "code": "c", "type": "t"}}"#,
            "Error code: 400 - {'z': 1, 'a': 2, 'error': {'param': 'p', 'message': 'm', 'code': 'c', 'type': 't'}}",
            v(r#"{"param": "p", "message": "m", "code": "c", "type": "t"}"#),
        ),
        (
            "{\"error\": {\"message\": \"it's \\\"quoted\\\"\", \"a\": \"it's\", \"b\": \"say \\\"hi\\\"\", \"c\": \"line\\nbreak\\ttab\\\\slash\", \"d\": \"Tiếng Việt 日本 😀\", \"e\": \"ctl \\u0001 \u{7f} \u{80} \u{a0} \u{2028} \u{feff}\", \"f\": \"\"}}".as_bytes(),
            "Error code: 400 - {'error': {'message': 'it\\'s \"quoted\"', 'a': \"it's\", 'b': 'say \"hi\"', 'c': 'line\\nbreak\\ttab\\\\slash', 'd': 'Tiếng Việt 日本 😀', 'e': 'ctl \\x01 \\x7f \\x80 \\xa0 \\u2028 \\ufeff', 'f': ''}}",
            v("{\"message\": \"it's \\\"quoted\\\"\", \"a\": \"it's\", \"b\": \"say \\\"hi\\\"\", \"c\": \"line\\nbreak\\ttab\\\\slash\", \"d\": \"Tiếng Việt 日本 😀\", \"e\": \"ctl \\u0001 \u{7f} \u{80} \u{a0} \u{2028} \u{feff}\", \"f\": \"\"}"),
        ),
        (
            br#"{"error": {"message": null, "code": 400, "ok": false, "yes": true, "f": 1.0, "g": 0.1, "h": 1e+22, "i": 1e-07, "j": 12345678901234567890, "k": -0.0, "l": [], "m": {}, "n": [1, "a", null, {"x": [true]}]}}"#,
            "Error code: 400 - {'error': {'message': None, 'code': 400, 'ok': False, 'yes': True, 'f': 1.0, 'g': 0.1, 'h': 1e+22, 'i': 1e-07, 'j': 12345678901234567890, 'k': -0.0, 'l': [], 'm': {}, 'n': [1, 'a', None, {'x': [True]}]}}",
            v(r#"{"message": null, "code": 400, "ok": false, "yes": true, "f": 1.0, "g": 0.1, "h": 1e+22, "i": 1e-07, "j": 12345678901234567890, "k": -0.0, "l": [], "m": {}, "n": [1, "a", null, {"x": [true]}]}"#),
        ),
        (b"a\xffb", "a\u{fffd}b", v("\"a\u{fffd}b\"")),
    ];
    for (sent, text, body) in cases {
        let e = OpenAIError::from_response(400, sent);
        assert_eq!(e.to_string(), text, "{:?}", String::from_utf8_lossy(sent));
        assert_eq!(e.body(), Some(&body), "{:?}", String::from_utf8_lossy(sent));
        assert!(e.is_bad_request() && e.is_openai_error());
        assert_eq!(e.status_code(), Some(400));
        assert_eq!(e.class_name(), "BadRequestError");
    }
    // the class of each status: probe p05
    for (status, class) in [
        (400, "BadRequestError"),
        (401, "AuthenticationError"),
        (403, "PermissionDeniedError"),
        (404, "NotFoundError"),
        (405, "APIStatusError"),
        (408, "APIStatusError"),
        (409, "ConflictError"),
        (413, "APIStatusError"),
        (418, "APIStatusError"),
        (422, "UnprocessableEntityError"),
        (429, "RateLimitError"),
        (500, "InternalServerError"),
        (502, "InternalServerError"),
        (503, "InternalServerError"),
        (529, "InternalServerError"),
        (304, "APIStatusError"),
    ] {
        assert_eq!(StatusKind::from_status(status).class_name(), class);
        let e = OpenAIError::from_response(
            status,
            format!(r#"{{"error": {{"message": "msg {status}", "type": "t", "code": "c"}}}}"#)
                .as_bytes(),
        );
        assert_eq!(e.class_name(), class);
        assert_eq!(e.to_string(), format!("Error code: {status} - {{'error': {{'message': 'msg {status}', 'type': 't', 'code': 'c'}}}}"));
        assert_eq!(e.is_bad_request(), status == 400);
    }
    // through a client: the last answer gives the error (no retry for these)
    let (result, lines, _) = run_chat(
        vec![json(
            400,
            r#"{"error": {"message": "m", "type": "t", "code": "c"}}"#,
        )],
        0.0,
    );
    let e = result.unwrap_err();
    assert_eq!(
        e.to_string(),
        "Error code: 400 - {'error': {'message': 'm', 'type': 't', 'code': 'c'}}"
    );
    assert_eq!(
        e.body(),
        Some(&v(r#"{"message": "m", "type": "t", "code": "c"}"#))
    );
    assert_eq!(lines.len(), 1);
    let (result, _, _) = run_chat(
        vec![answer(
            404,
            &[("Content-Type", "text/html")],
            b"<html>404 page not found</html>",
        )],
        0.0,
    );
    assert_eq!(
        shown(&result),
        pair("NotFoundError", "<html>404 page not found</html>")
    );
    let (result, lines, _) = run_chat(vec![json(502, "")], 0.0);
    assert_eq!(
        shown(&result),
        pair("InternalServerError", "Error code: 502")
    );
    assert_eq!(lines.len(), 3);
    // AnyError keeps the class and the text
    let any: crate::py::exceptions::AnyError = OpenAIError::from_response(401, b"").into();
    assert_eq!(
        crate::py::exceptions::format_exc(any.as_ref()),
        "AuthenticationError: Error code: 401"
    );
    assert!(crate::py::exceptions::downcast::<OpenAIError>(&any).is_some());
}

#[test]
fn retry_rules() {
    let err = |n: u16| json(n, P06_ERROR);
    let with = |n: u16, h: &[(&str, &str)]| {
        let mut headers = vec![("Content-Type", "application/json")];
        headers.extend_from_slice(h);
        answer(n, &headers, P06_ERROR.as_bytes())
    };
    let backoff = (vec![0.5, 1.0], vec![0.375, 0.75]);
    let none: (Vec<f64>, Vec<f64>) = (vec![], vec![]);
    let fixed = |w: f64| (vec![w, w], vec![w, w]);
    // (script, Ok or the status of the error, requests, waits with random 0, waits with random 1): probe p06
    let mut cases: Vec<(Vec<Step>, Option<u16>, usize, (Vec<f64>, Vec<f64>))> = Vec::new();
    for n in [400, 401, 403, 404, 422] {
        cases.push((vec![err(n)], Some(n), 1, none.clone()));
    }
    for n in [408, 409, 429, 500, 502, 503, 504] {
        cases.push((vec![err(n)], Some(n), 3, backoff.clone()));
    }
    cases.push((
        vec![err(429), json(200, HELLO)],
        None,
        2,
        (vec![0.5], vec![0.375]),
    ));
    cases.push((
        vec![err(500), err(500), json(200, HELLO)],
        None,
        3,
        backoff.clone(),
    ));
    cases.push((
        vec![err(500), err(500), err(500), json(200, HELLO)],
        Some(500),
        3,
        backoff.clone(),
    ));
    cases.push((
        vec![with(429, &[("x-should-retry", "false")])],
        Some(429),
        1,
        none.clone(),
    ));
    cases.push((
        vec![with(400, &[("x-should-retry", "true")])],
        Some(400),
        3,
        backoff.clone(),
    ));
    cases.push((
        vec![with(400, &[("x-should-retry", "TRUE")])],
        Some(400),
        1,
        none.clone(),
    ));
    for (value, waits) in [
        ("2", fixed(2.0)),
        ("1.5", fixed(1.5)),
        ("60", fixed(60.0)),
        ("61", backoff.clone()),
        ("0", backoff.clone()),
        ("soon", backoff.clone()),
        ("inf", backoff.clone()),
        ("nan", backoff.clone()),
        ("-1", backoff.clone()),
        (" 2 ", fixed(2.0)),
        ("1_0", fixed(10.0)),
        ("1__0", backoff.clone()),
        ("Wed, 21 Oct 2015 07:28:00 GMT", backoff.clone()),
    ] {
        cases.push((
            vec![with(429, &[("retry-after", value)])],
            Some(429),
            3,
            waits,
        ));
    }
    cases.push((
        vec![with(429, &[("retry-after-ms", "250")])],
        Some(429),
        3,
        fixed(0.25),
    ));
    cases.push((
        vec![with(
            429,
            &[("retry-after-ms", "250"), ("retry-after", "9")],
        )],
        Some(429),
        3,
        fixed(0.25),
    ));
    cases.push((
        vec![with(429, &[("retry-after-ms", "x"), ("retry-after", "3")])],
        Some(429),
        3,
        fixed(3.0),
    ));
    cases.push((
        vec![with(429, &[("retry-after-ms", "0"), ("retry-after", "9")])],
        Some(429),
        3,
        backoff.clone(),
    ));
    cases.push((
        vec![with(503, &[("retry-after", "4")])],
        Some(503),
        3,
        fixed(4.0),
    ));
    for (script, status, requests, (most, least)) in cases {
        for (random, want) in [(0.0, &most), (1.0, &least)] {
            let (result, lines, waits) = run_chat(script.clone(), random);
            match status {
                None => assert_eq!(
                    result.unwrap().choices.unwrap()[0]
                        .message
                        .clone()
                        .unwrap()
                        .content,
                    s("hello")
                ),
                Some(n) => {
                    let e = result.expect_err("a status error");
                    assert_eq!(e.status_code(), Some(n));
                    assert_eq!(e.class_name(), StatusKind::from_status(n).class_name());
                    assert_eq!(e.to_string(), format!("Error code: {n} - {P06_TEXT}"));
                }
            }
            assert_eq!(
                lines,
                vec!["POST /v1/chat/completions".to_string(); requests],
                "{status:?} random {random}"
            );
            assert_eq!(&waits, want, "{status:?} random {random}");
        }
    }
    // models.list retries the same way
    let (result, lines, waits) = run_models(
        "/v1",
        vec![json(429, r#"{"error": {"message": "slow down"}}"#)],
        0.0,
    );
    assert_eq!(
        shown(&result),
        pair(
            "RateLimitError",
            "Error code: 429 - {'error': {'message': 'slow down'}}"
        )
    );
    assert_eq!((lines.len(), waits), (3, vec![0.5, 1.0]));
    // with_max_retries
    let server = Server::start(vec![err(500)]);
    let case = Case::new(&[], 0.0);
    let client = OpenAI::new(Some("sk-test"), Some(&server.base))
        .unwrap()
        .with_max_retries(0);
    assert_eq!(client.models_list().unwrap_err().status_code(), Some(500));
    assert_eq!((server.lines().len(), case.waits()), (1, vec![]));
    let client = OpenAI::new(Some("sk-test"), Some(&server.base))
        .unwrap()
        .with_max_retries(4);
    let _ = client.models_list();
    assert_eq!(case.waits(), vec![0.5, 1.0, 2.0, 4.0]);
    drop(case);
    // the date form, with a fixed clock
    let date = |text: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            "retry-after",
            HeaderValue::from_str(text).expect("an ASCII header"),
        );
        headers
    };
    let now = 1_445_412_450.0; // 2015-10-21 07:27:30 UTC
    assert_eq!(
        wire::retry_after_at(&date("Wed, 21 Oct 2015 07:28:00 GMT"), now),
        Some(30.0)
    );
    assert_eq!(
        wire::retry_after_at(&date("21 Oct 2015 07:28:00 GMT"), now),
        Some(30.0)
    );
    assert_eq!(
        wire::retry_after_at(&date("Wed, 21 Oct 2015 07:28 UTC"), now),
        Some(30.0)
    );
    assert_eq!(
        wire::retry_after_at(&date("Wed, 21 Oct 2015 09:28:00 +0200"), now),
        Some(30.0)
    );
    assert_eq!(
        wire::retry_after_at(&date("Wed, 21 Oct 2015 02:28:00 -0500"), now),
        Some(30.0)
    );
    assert_eq!(
        wire::retry_after_at(&date("Wed, 21 Oct 15 07:28:00 Z"), now),
        Some(30.0)
    );
    assert_eq!(
        wire::retry_after_at(&date("Wed, 21 Oct 2015 07:28:00 CEST"), now),
        None
    );
    assert_eq!(wire::retry_after_at(&date("soon"), now), None);
    assert_eq!(wire::retry_after_at(&HeaderMap::new(), now), None);
    assert_eq!(
        wire::parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"),
        Some(0.0)
    );
    // a date 30 s ahead on the real clock: about 29 s
    let ahead = (crate::py::datetime::time() + 30.0).floor() as i64;
    let (y, m, d) = civil_from_days(ahead.div_euclid(86_400));
    let rem = ahead.rem_euclid(86_400);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let text = format!(
        "{d:02} {} {y} {:02}:{:02}:{:02} GMT",
        MONTHS[(m - 1) as usize],
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    let (_, _, waits) = run_chat(vec![with(429, &[("retry-after", &text)])], 0.0);
    assert_eq!(waits.len(), 2);
    assert!(waits.iter().all(|w| (27.0..=30.0).contains(w)), "{waits:?}");
    // Python's float()
    assert_eq!(wire::py_float(" 2 "), Some(2.0));
    assert_eq!(wire::py_float("1_000.5"), Some(1000.5));
    assert_eq!(wire::py_float("_1"), None);
    assert_eq!(wire::py_float("1_"), None);
    assert_eq!(wire::py_float(""), None);
    // the real random number is in [0, 1)
    for _ in 0..100 {
        let r = wire::random();
        assert!((0.0..1.0).contains(&r), "{r}");
    }
    // a long backoff stops at 8 s
    {
        let _case = Case::new(&[], 0.0);
        assert_eq!(wire::retry_timeout(10, None), 8.0);
        assert_eq!(wire::retry_timeout(2, None), 2.0);
    }
    let _case = Case::new(&[], 1.0);
    assert_eq!(wire::retry_timeout(10, None), 6.0);
}

/// The civil date of a day count from 1970-01-01 (for the test of the date form).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[test]
fn connection_and_timeout_errors() {
    let connection = pair("APIConnectionError", CONNECTION_ERROR_TEXT);
    // dropped with no answer, three times
    let (result, lines, waits) = run_chat(vec![Step::Close], 0.0);
    assert_eq!(shown(&result), connection);
    assert_eq!((lines.len(), waits), (3, vec![0.5, 1.0]));
    let e = result.unwrap_err();
    assert!(e.is_openai_error() && !e.is_bad_request());
    assert_eq!((e.status_code(), e.body()), (None, None));
    // dropped once, then an answer
    let (result, lines, waits) = run_chat(vec![Step::Close, json(200, HELLO)], 1.0);
    assert!(result.is_ok());
    assert_eq!((lines.len(), waits), (2, vec![0.375]));
    // nothing listens on the port
    {
        let case = Case::new(&[], 0.0);
        let client =
            OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", closed_port_base()))).unwrap();
        assert_eq!(
            shown(&client.chat_completions_create(&small("m"))),
            connection
        );
        assert_eq!(shown(&client.models_list()), connection);
        assert_eq!(case.waits(), vec![0.5, 1.0, 0.5, 1.0]);
    }
    // base URLs that are no http(s) URL: no request, two waits
    for base in ["", "localhost:4000/v1", "ftp://127.0.0.1/v1"] {
        let case = Case::new(&[], 0.0);
        let client = OpenAI::new(Some("sk-test"), Some(base)).unwrap();
        assert_eq!(shown(&client.models_list()), connection, "{base:?}");
        assert_eq!(case.waits(), vec![0.5, 1.0]);
    }
    {
        let case = Case::new(&[], 0.0);
        let client = AzureOpenAI::new(Some("k"), Some("v1"), Some("")).unwrap();
        assert_eq!(
            shown(&client.chat_completions_create(&small("d"))),
            connection
        );
        assert_eq!(case.waits(), vec![0.5, 1.0]);
    }
    // the answer comes after the time limit
    let server = Server::start(vec![Step::Hang]);
    let case = Case::new(&[], 0.0);
    let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", server.base)))
        .unwrap()
        .with_timeout(Duration::from_millis(300));
    let result = client.chat_completions_create(&small("m"));
    assert_eq!(shown(&result), pair("APITimeoutError", TIMEOUT_ERROR_TEXT));
    assert_eq!(result, Err(OpenAIError::Timeout));
    assert!(OpenAIError::Timeout.is_openai_error());
    assert_eq!(case.waits(), vec![0.5, 1.0]);
    assert_eq!(server.lines().len(), 3);
    // a time-out on an earlier try, then no answer: the last try decides
    let server = Server::start(vec![Step::Hang, Step::Hang, Step::Close]);
    let client = OpenAI::new(Some("sk-test"), Some(&server.base))
        .unwrap()
        .with_timeout(Duration::from_millis(300));
    assert_eq!(shown(&client.models_list()), connection);
    drop(case);
    // an error travels as AnyError with its class and text
    let any: crate::py::exceptions::AnyError = OpenAIError::Connection.into();
    assert_eq!(
        crate::py::exceptions::format_exc(any.as_ref()),
        "APIConnectionError: Connection error."
    );
}

#[test]
fn models_list_cases() {
    let attr = |t: &str| {
        pair(
            "AttributeError",
            &format!("'{t}' object has no attribute '_set_private_attributes'"),
        )
    };
    let decode = pair(
        "JSONDecodeError",
        "Expecting value: line 1 column 1 (char 0)",
    );
    let ok = pair("ok", "");
    // the request
    let server = Server::start(vec![json(200, TWO_MODELS)]);
    {
        let _case = Case::new(&[], 0.0);
        let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", server.base))).unwrap();
        assert_eq!(client.models_list(), Ok(()));
    }
    let seen = server.seen();
    assert_eq!(seen[0].line, "GET /v1/models");
    assert!(seen[0].body.is_empty());
    assert_eq!(
        seen[0].compared_headers(),
        want_headers(&[
            ("accept", "application/json"),
            ("authorization", "Bearer sk-test"),
            ("user-agent", USER_AGENT)
        ])
    );
    // the base URL forms
    for (path, line) in [("", "GET /models"), ("/v1/", "GET /v1/models")] {
        let (result, lines, _) = run_models(path, vec![json(200, TWO_MODELS)], 0.0);
        assert_eq!((result, lines), (Ok(()), vec![line.to_string()]));
    }
    // (status, content type, body, result, requests): probe p07
    let cases: Vec<(u16, &str, &str, (String, String), usize)> = vec![
        (200, "application/json", r#"{"object": "list", "data": []}"#, ok.clone(), 1),
        (200, "application/json", r#"{"object": "list", "data": null}"#, ok.clone(), 1),
        (200, "application/json", r#"{"models": []}"#, ok.clone(), 1),
        (200, "application/json", r#"[{"id": "m"}]"#, attr("list"), 1),
        (200, "application/json", "12", attr("int"), 1),
        (200, "text/html", "<html>welcome</html>", attr("str"), 1),
        (200, "application/json", "<html>welcome</html>", decode.clone(), 1),
        (200, "application/json", "", decode.clone(), 1),
        (200, "", TWO_MODELS, ok.clone(), 1),
        (
            401,
            "application/json",
            r#"{"error": {"message": "Incorrect API key provided", "type": "invalid_request_error", "param": null, "code": "invalid_api_key"}}"#,
            pair("AuthenticationError", "Error code: 401 - {'error': {'message': 'Incorrect API key provided', 'type': 'invalid_request_error', 'param': None, 'code': 'invalid_api_key'}}"),
            1,
        ),
        (403, "text/plain", "Forbidden", pair("PermissionDeniedError", "Forbidden"), 1),
        (404, "application/json", r#"{"detail": "Not Found"}"#, pair("NotFoundError", "Error code: 404 - {'detail': 'Not Found'}"), 1),
        (404, "application/json", "", pair("NotFoundError", "Error code: 404"), 1),
        (405, "application/json", r#"{"error": "method not allowed"}"#, pair("APIStatusError", "Error code: 405 - {'error': 'method not allowed'}"), 1),
        (500, "text/plain", "Internal Server Error", pair("InternalServerError", "Internal Server Error"), 3),
    ];
    for (status, ct, body, want, requests) in cases {
        let headers: Vec<(&str, &str)> = if ct.is_empty() {
            vec![]
        } else {
            vec![("Content-Type", ct)]
        };
        let (result, lines, _) =
            run_models("/v1", vec![answer(status, &headers, body.as_bytes())], 0.0);
        assert_eq!(shown(&result), want, "{status} {ct} {body}");
        assert_eq!(lines, vec!["GET /v1/models".to_string(); requests]);
    }
    // Azure
    let azure = |body: &str, status: u16| {
        let server = Server::start(vec![json(status, body)]);
        let _case = Case::new(&[], 0.0);
        let client =
            AzureOpenAI::new(Some("az-key"), Some(AZ_VERSION), Some(&server.base)).unwrap();
        (shown(&client.models_list()), server.lines())
    };
    let line = vec![format!("GET /openai/models?api-version={AZ_VERSION}")];
    assert_eq!(azure(TWO_MODELS, 200), (ok.clone(), line.clone()));
    assert_eq!(
        azure(r#"{"error": {"code": "401", "message": "Access denied due to invalid subscription key or wrong API endpoint."}}"#, 401),
        (pair("AuthenticationError", "Error code: 401 - {'error': {'code': '401', 'message': 'Access denied due to invalid subscription key or wrong API endpoint.'}}"), line.clone())
    );
    assert_eq!(
        azure(
            r#"{"error": {"code": "404", "message": "Resource not found"}}"#,
            404
        ),
        (
            pair(
                "NotFoundError",
                "Error code: 404 - {'error': {'code': '404', 'message': 'Resource not found'}}"
            ),
            line.clone()
        )
    );
}

#[test]
fn redirects_are_followed() {
    for status in [301, 302, 303, 307, 308] {
        // models.list
        let server = Server::start(vec![
            answer(
                status,
                &[
                    ("Content-Type", "application/json"),
                    ("Location", "/moved/models"),
                ],
                b"",
            ),
            json(200, TWO_MODELS),
        ]);
        let case = Case::new(&[], 0.0);
        let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", server.base))).unwrap();
        assert_eq!(client.models_list(), Ok(()), "{status}");
        let seen = server.seen();
        let lines: Vec<&str> = seen.iter().map(|s| s.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["GET /v1/models", "GET /moved/models"],
            "{status}"
        );
        assert!(
            seen.iter()
                .all(|s| s.header("authorization") == Some("Bearer sk-test")),
            "{status}"
        );
        assert!(case.waits().is_empty());
        drop(case);
        // the chat call: 301, 302, 303 turn the POST into a GET without body; 307, 308 repeat it
        let server = Server::start(vec![
            answer(
                status,
                &[
                    ("Content-Type", "application/json"),
                    ("Location", "/moved/chat"),
                ],
                b"",
            ),
            json(200, TWO_MODELS),
        ]);
        let case = Case::new(&[], 0.0);
        let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", server.base))).unwrap();
        let answer = client
            .chat_completions_create(&small("m"))
            .expect("an answer");
        assert_eq!(answer.choices, None);
        let seen = server.seen();
        let got: Vec<(String, usize)> = seen
            .iter()
            .map(|s| (s.line.clone(), s.body.len()))
            .collect();
        let second = if status >= 307 {
            ("POST /moved/chat".to_string(), 71)
        } else {
            ("GET /moved/chat".to_string(), 0)
        };
        assert_eq!(
            got,
            vec![("POST /v1/chat/completions".to_string(), 71), second],
            "{status}"
        );
        assert!(
            seen.iter()
                .all(|s| s.header("authorization") == Some("Bearer sk-test")),
            "{status}"
        );
        drop(case);
    }
    // a 3xx with no Location, and 304, are status errors
    let (result, lines, _) = run_models("/v1", vec![json(300, r#"{"x": 1}"#)], 0.0);
    assert_eq!(
        shown(&result),
        pair("APIStatusError", "Error code: 300 - {'x': 1}")
    );
    assert_eq!(lines.len(), 1);
    let (result, lines, _) = run_models("/v1", vec![json(304, "")], 0.0);
    assert_eq!(shown(&result), pair("APIStatusError", "Error code: 304"));
    assert_eq!(lines.len(), 1);
}

#[test]
fn retry_log_lines() {
    use crate::py::logging::{capture, INFO};
    let server = Server::start(vec![json(429, P06_ERROR)]);
    {
        let _case = Case::new(&[], 0.0);
        let log = capture();
        log.set_level(INFO, "");
        let client = OpenAI::new(Some("sk-test"), Some(&format!("{}/v1", server.base))).unwrap();
        let _ = client.chat_completions_create(&small("m"));
        let request = format!(
            "HTTP Request: POST {}/v1/chat/completions \"HTTP/1.1 429 Too Many Requests\"",
            server.base
        );
        let got: Vec<(String, String)> = log
            .records()
            .into_iter()
            .map(|r| (r.name, r.message))
            .collect();
        let httpx = || ("httpx".to_string(), request.clone());
        let retry = |w: &str| {
            (
                "openai._base_client".to_string(),
                format!("Retrying request to /chat/completions in {w} seconds"),
            )
        };
        assert_eq!(
            got,
            vec![
                httpx(),
                retry("0.500000"),
                httpx(),
                retry("1.000000"),
                httpx()
            ]
        );
        assert!(log.records().iter().all(|r| r.levelno == INFO));
    }
    // Azure: the retry line names the endpoint without the deployment; httpx shows the whole URL
    {
        let _case = Case::new(&[], 1.0);
        let log = capture();
        log.set_level(INFO, "");
        let client = AzureOpenAI::new(Some("k"), Some("v1"), Some(&server.base))
            .unwrap()
            .with_max_retries(1);
        let _ = client.chat_completions_create(&small("dep"));
        let request = format!("HTTP Request: POST {}/openai/deployments/dep/chat/completions?api-version=v1 \"HTTP/1.1 429 Too Many Requests\"", server.base);
        assert_eq!(
            log.messages(),
            vec![
                request.clone(),
                "Retrying request to /chat/completions in 0.375000 seconds".to_string(),
                request
            ]
        );
    }
    // nothing listens: only the two retry lines, here of models.list
    let _case = Case::new(&[], 1.0);
    let log = capture();
    log.set_level(INFO, "");
    let _ = OpenAI::new(Some("sk-test"), Some(&closed_port_base()))
        .unwrap()
        .models_list();
    assert_eq!(
        log.messages(),
        vec![
            "Retrying request to /models in 0.375000 seconds",
            "Retrying request to /models in 0.750000 seconds"
        ]
    );
    drop(log);
    // the default level of these loggers (WARNING) lets none of them through
    let log = capture();
    let _ = OpenAI::new(Some("sk-test"), Some(&closed_port_base()))
        .unwrap()
        .models_list();
    assert!(log.records().is_empty());
}

#[test]
fn openai_class_seam() {
    let _case = Case::new(&[], 0.0);
    // not set: the real constructor
    assert_eq!(
        OpenAI::new(Some("k"), Some("http://h/v1"))
            .unwrap()
            .base_url(),
        "http://h/v1/"
    );
    {
        let forbidden: OpenAIClass = Arc::new(|_, _| {
            Err(OpenAIError::Builtin(BuiltinError::AssertionError(
                "OpenAI must not be built".to_string(),
            )))
        });
        let _guard = OPENAI_CLASS.set(forbidden);
        let e = OpenAI::new(Some("k"), Some("http://h/v1")).unwrap_err();
        assert_eq!(
            shown::<()>(&Err(e.clone())),
            pair("AssertionError", "OpenAI must not be built")
        );
        assert!(!e.is_openai_error());
        // `build` never asks the seam
        assert!(OpenAI::build(Some("k"), None).is_ok());
        // the seam is the test's own: another thread of the program does not see it
        let other = std::thread::spawn(|| OPENAI_CLASS.get().is_none())
            .join()
            .unwrap();
        assert!(other);
    }
    // a fake that records its arguments and builds a real client
    let calls: Arc<Mutex<Vec<(Option<String>, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let fake: OpenAIClass = Arc::new(move |key, base| {
        recorded
            .lock()
            .unwrap()
            .push((key.map(str::to_string), base.map(str::to_string)));
        OpenAI::build(key, base)
    });
    let guard = OPENAI_CLASS.set(fake);
    let client = OpenAI::new(Some("sk"), None).unwrap();
    assert_eq!(client.base_url(), "https://api.openai.com/v1/");
    assert_eq!(
        calls.lock().unwrap().clone(),
        vec![(Some("sk".to_string()), None)]
    );
    drop(guard);
    assert_eq!(OPENAI_CLASS.get().map(|_| ()), None);
}
