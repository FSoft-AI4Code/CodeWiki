//! Tests of the facade `deps::anthropic`. Each test points the client at a small scripted listener on
//! 127.0.0.1 (std only) through `ANTHROPIC_BASE_URL`, and replaces the sleep and the random number of
//! the retry loop. The expected values were recorded on the Python library.

use super::*;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::py::exceptions::PyException;
use crate::py::patch::PatchGuard;

const ONE_MODEL: &str =
    r#"{"data": [{"type": "model", "id": "claude-sonnet-4-20250514"}], "has_more": false}"#;
const P03_ERROR: &str = r#"{"type": "error", "error": {"type": "t", "message": "no"}}"#;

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
    /// `GET /v1/models?limit=1`
    line: String,
    /// names in lower case, in the order sent
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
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
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let line = request_line
        .rsplit_once(' ')
        .map_or(request_line, |(l, _)| l)
        .to_string();
    let headers = lines
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| {
            (
                k.to_ascii_lowercase(),
                v.trim_matches([' ', '\t']).to_string(),
            )
        })
        .collect();
    seen.lock().unwrap().push(Seen { line, headers });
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

/// `py::env::isolate()` with the three variables of the SDK removed (then set as the case asks), and the
/// two seams set: the sleep records its waits, the random number is fixed.
struct Case {
    waits: Arc<Mutex<Vec<f64>>>,
    _sleep: PatchGuard,
    _random: PatchGuard,
    _env: crate::py::env::EnvGuard,
}

impl Case {
    fn new(base: Option<&str>, env: &[(&str, &str)], random: f64) -> Case {
        let guard = crate::py::env::isolate();
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
        ] {
            crate::py::env::remove(name);
        }
        if let Some(base) = base {
            crate::py::env::set("ANTHROPIC_BASE_URL", base);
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

/// `models_list(1)` with `key` against a listener that plays `script`: the result, the request lines, the
/// waits.
fn run(
    key: Option<&str>,
    env: &[(&str, &str)],
    script: Vec<Step>,
    random: f64,
) -> (Result<(), AnthropicError>, Vec<String>, Vec<f64>) {
    let server = Server::start(script);
    let case = Case::new(Some(&server.base), env, random);
    let result = Anthropic::new(key).models_list(1);
    (result, server.lines(), case.waits())
}

/// `(class name, str(e))` of an error.
fn shown(result: &Result<(), AnthropicError>) -> (String, String) {
    match result {
        Ok(()) => ("ok".to_string(), String::new()),
        Err(e) => (e.class_name().to_string(), e.to_string()),
    }
}

const LINE: &str = "GET /v1/models?limit=1";

// ---- the tests

#[test]
fn client_init_reads_env() {
    // (case, argument, env, api_key, auth_token, base_url, auth headers): probe p01
    type Row<'a> = (
        Option<&'a str>,
        Vec<(&'a str, &'a str)>,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
        Vec<(&'static str, &'a str)>,
    );
    let rows: Vec<Row> = vec![
        (
            Some("sk-ant-test"),
            vec![],
            Some("sk-ant-test"),
            None,
            DEFAULT_BASE_URL,
            vec![("X-Api-Key", "sk-ant-test")],
        ),
        (
            Some("sk-ant-test"),
            vec![("ANTHROPIC_API_KEY", "sk-ant-env")],
            Some("sk-ant-test"),
            None,
            DEFAULT_BASE_URL,
            vec![("X-Api-Key", "sk-ant-test")],
        ),
        (
            Some("sk-ant-test"),
            vec![("ANTHROPIC_AUTH_TOKEN", "tok-env")],
            Some("sk-ant-test"),
            Some("tok-env"),
            DEFAULT_BASE_URL,
            vec![
                ("X-Api-Key", "sk-ant-test"),
                ("Authorization", "Bearer tok-env"),
            ],
        ),
        (
            Some("sk-ant-test"),
            vec![("ANTHROPIC_BASE_URL", "http://127.0.0.1:9/proxy")],
            Some("sk-ant-test"),
            None,
            "http://127.0.0.1:9/proxy",
            vec![("X-Api-Key", "sk-ant-test")],
        ),
        (
            Some("sk-ant-test"),
            vec![("ANTHROPIC_BASE_URL", "http://127.0.0.1:9/proxy/")],
            Some("sk-ant-test"),
            None,
            "http://127.0.0.1:9/proxy/",
            vec![("X-Api-Key", "sk-ant-test")],
        ),
        (
            Some("sk-ant-test"),
            vec![("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")],
            Some("sk-ant-test"),
            None,
            "http://127.0.0.1:9",
            vec![("X-Api-Key", "sk-ant-test")],
        ),
        (
            Some("sk-ant-test"),
            vec![("ANTHROPIC_BASE_URL", "")],
            Some("sk-ant-test"),
            None,
            "",
            vec![("X-Api-Key", "sk-ant-test")],
        ),
        (
            Some(" sk-ant-té st "),
            vec![],
            Some(" sk-ant-té st "),
            None,
            DEFAULT_BASE_URL,
            vec![("X-Api-Key", " sk-ant-té st ")],
        ),
        (None, vec![], None, None, DEFAULT_BASE_URL, vec![]),
        (
            None,
            vec![("ANTHROPIC_API_KEY", "sk-ant-env")],
            Some("sk-ant-env"),
            None,
            DEFAULT_BASE_URL,
            vec![("X-Api-Key", "sk-ant-env")],
        ),
        (
            None,
            vec![("ANTHROPIC_API_KEY", "")],
            Some(""),
            None,
            DEFAULT_BASE_URL,
            vec![("X-Api-Key", "")],
        ),
        (
            Some(""),
            vec![("ANTHROPIC_API_KEY", "sk-ant-env")],
            Some(""),
            None,
            DEFAULT_BASE_URL,
            vec![("X-Api-Key", "")],
        ),
        (
            None,
            vec![
                ("ANTHROPIC_API_KEY", "sk-ant-env"),
                ("ANTHROPIC_AUTH_TOKEN", "tok-env"),
            ],
            Some("sk-ant-env"),
            Some("tok-env"),
            DEFAULT_BASE_URL,
            vec![
                ("X-Api-Key", "sk-ant-env"),
                ("Authorization", "Bearer tok-env"),
            ],
        ),
        (
            Some("k"),
            vec![("ANTHROPIC_AUTH_TOKEN", "")],
            Some("k"),
            Some(""),
            DEFAULT_BASE_URL,
            vec![("X-Api-Key", "k"), ("Authorization", "Bearer ")],
        ),
    ];
    for (arg, env, key, token, base, headers) in rows {
        let _case = Case::new(None, &env, 0.0);
        let client = Anthropic::new(arg);
        assert_eq!(client.api_key(), key, "{arg:?} {env:?}");
        assert_eq!(client.auth_token(), token, "{arg:?} {env:?}");
        assert_eq!(client.base_url(), base, "{arg:?} {env:?}");
        let want: Vec<(&'static str, String)> = headers
            .into_iter()
            .map(|(k, v)| (k, v.to_string()))
            .collect();
        assert_eq!(client.auth_headers(), want, "{arg:?} {env:?}");
        assert_eq!(client.max_retries(), 2);
        assert_eq!(client.timeout(), Duration::from_secs(600));
    }
    // construction reads the environment at the call, and the debug text hides the secrets
    let _case = Case::new(None, &[("ANTHROPIC_AUTH_TOKEN", "tok-secret")], 0.0);
    let client = Anthropic::new(Some("sk-secret")).with_timeout(Duration::from_millis(300));
    assert_eq!(client.timeout(), Duration::from_millis(300));
    assert_eq!(client.api_key(), Some("sk-secret"));
    let debug = format!("{client:?}");
    assert!(
        debug.starts_with("Anthropic { base_url: \"https://api.anthropic.com\""),
        "{debug}"
    );
    assert!(!debug.contains("secret"), "{debug}");
    assert_eq!(ANTHROPIC_VERSION, "2023-06-01");
    assert_eq!(USER_AGENT, "Anthropic/Python 0.67.0");
}

#[test]
fn url_joining() {
    let ok = || vec![json(200, ONE_MODEL)];
    for (suffix, want) in [
        ("", LINE),
        ("/", LINE),
        ("/proxy", "GET /proxy/v1/models?limit=1"),
        ("/proxy/", "GET /proxy/v1/models?limit=1"),
        ("/v1", "GET /v1/v1/models?limit=1"),
        ("/proxy//", "GET /proxy//v1/models?limit=1"),
        ("/proxy?tenant=a", "GET /proxy?limit=1"),
        ("/proxy?", "GET /proxy?limit=1"),
        ("/proxy#frag", "GET /proxy/v1/models?limit=1"),
        ("/a b", "GET /a%20b/v1/models?limit=1"),
        ("/a%20b/%7Ex", "GET /a%20b/%7Ex/v1/models?limit=1"),
    ] {
        let server = Server::start(ok());
        let case = Case::new(Some(&format!("{}{suffix}", server.base)), &[], 0.0);
        let result = Anthropic::new(Some("sk-ant-test")).models_list(1);
        assert_eq!(result, Ok(()), "{suffix:?}");
        assert_eq!(server.lines(), vec![want.to_string()], "{suffix:?}");
        assert!(case.waits().is_empty());
    }
    // the scheme in capitals works
    let server = Server::start(ok());
    let upper = server.base.replacen("http://", "HTTP://", 1);
    let _case = Case::new(Some(&upper), &[], 0.0);
    assert_eq!(Anthropic::new(Some("sk-ant-test")).models_list(1), Ok(()));
    assert_eq!(server.lines(), vec![LINE.to_string()]);
    drop(_case);
    // user and password in the base URL: an `Authorization: Basic ..` header, as httpx sends
    let server = Server::start(ok());
    let with_user = server.base.replacen("http://", "http://u:p@", 1);
    let _case = Case::new(Some(&with_user), &[], 0.0);
    assert_eq!(Anthropic::new(Some("sk-ant-test")).models_list(1), Ok(()));
    let seen = server.seen();
    assert_eq!(seen[0].line, LINE);
    assert_eq!(seen[0].header("authorization"), Some("Basic dTpw"));
    drop(_case);
    // another limit
    let url = models_url("http://h:1/proxy", 5).expect("an http URL");
    assert_eq!(url.as_str(), "http://h:1/proxy/v1/models?limit=5");
    // bases that are no http(s) URL: nothing is sent, two waits, then a connection error
    let server = Server::start(ok());
    for base in [
        String::new(),
        "localhost:1".to_string(),
        "ftp://127.0.0.1".to_string(),
        format!(" {}", server.base),
    ] {
        let case = Case::new(Some(&base), &[], 0.0);
        let result = Anthropic::new(Some("sk-ant-test")).models_list(1);
        assert_eq!(
            shown(&result),
            (
                "APIConnectionError".to_string(),
                "Connection error.".to_string()
            ),
            "{base:?}"
        );
        assert_eq!(case.waits(), vec![0.5, 1.0], "{base:?}");
        assert!(models_url(&base, 1).is_none(), "{base:?}");
    }
    assert!(server.lines().is_empty());
}

#[test]
fn request_headers() {
    let server = Server::start(vec![json(200, ONE_MODEL)]);
    let _case = Case::new(Some(&server.base), &[], 0.0);
    assert_eq!(Anthropic::new(Some("sk-ant-test")).models_list(1), Ok(()));
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.line, LINE);
    let mut names: Vec<&str> = request.headers.iter().map(|(k, _)| k.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "accept",
            "anthropic-version",
            "host",
            "user-agent",
            "x-api-key"
        ]
    );
    assert_eq!(request.header("accept"), Some("application/json"));
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        request.header("user-agent"),
        Some("Anthropic/Python 0.67.0")
    );
    assert_eq!(request.header("x-api-key"), Some("sk-ant-test"));
    assert_eq!(
        request.header("host"),
        Some(server.base.trim_start_matches("http://"))
    );
    assert_eq!(request.header("authorization"), None);
    assert_eq!(request.header("accept-encoding"), None);
}

#[test]
fn auth_rules() {
    let ok = || vec![json(200, ONE_MODEL)];
    let type_error = ("TypeError".to_string(), MISSING_AUTH_TEXT.to_string());
    // no way to log in: the TypeError, nothing sent, no wait
    for (key, env) in [
        (None, vec![]),
        (Some(""), vec![]),
        (None, vec![("ANTHROPIC_API_KEY", "")]),
        (Some(""), vec![("ANTHROPIC_AUTH_TOKEN", "")]),
    ] {
        let (result, lines, waits) = run(key, &env, ok(), 0.0);
        assert_eq!(shown(&result), type_error, "{key:?} {env:?}");
        assert!(lines.is_empty() && waits.is_empty());
        let err = result.unwrap_err();
        assert!(!err.is_anthropic_error());
        assert_eq!(err.status_code(), None);
    }
    assert!(
        MISSING_AUTH_TEXT.starts_with("\"Could not resolve")
            && MISSING_AUTH_TEXT.ends_with("omitted\"")
    );
    // an empty key next to a token: an empty X-Api-Key goes out
    let server = Server::start(ok());
    let _case = Case::new(
        Some(&server.base),
        &[("ANTHROPIC_AUTH_TOKEN", "tok-env")],
        0.0,
    );
    assert_eq!(Anthropic::new(Some("")).models_list(1), Ok(()));
    let seen = server.seen();
    assert_eq!(seen[0].header("x-api-key"), Some(""));
    assert_eq!(seen[0].header("authorization"), Some("Bearer tok-env"));
    drop(_case);
    // keys and tokens that are not ASCII
    let encode = |text: &str| {
        (
            "UnicodeEncodeError".to_string(),
            format!("'ascii' codec can't encode {text}: ordinal not in range(128)"),
        )
    };
    for (key, env, want) in [
        ("sk-ant-té", vec![], "character '\\xe9' in position 8"),
        ("sk-ant-éé-x", vec![], "characters in position 7-8"),
        ("é-sk-ant-✗", vec![], "character '\\xe9' in position 0"),
        ("a✗", vec![], "character '\\u2717' in position 1"),
        ("sk-ant-😀", vec![], "character '\\U0001f600' in position 7"),
        (
            "sk-ant-test",
            vec![("ANTHROPIC_AUTH_TOKEN", "tök")],
            "character '\\xf6' in position 8",
        ),
        (
            "",
            vec![("ANTHROPIC_AUTH_TOKEN", "tök")],
            "character '\\xf6' in position 8",
        ),
        (
            "ké",
            vec![("ANTHROPIC_AUTH_TOKEN", "tök")],
            "character '\\xe9' in position 1",
        ),
    ] {
        let (result, lines, waits) = run(Some(key), &env, ok(), 0.0);
        assert_eq!(shown(&result), encode(want), "{key:?} {env:?}");
        assert!(lines.is_empty() && waits.is_empty(), "{key:?}");
    }
    // values the HTTP layer refuses: no request, two waits, a connection error
    for (key, env) in [
        (" sk-ant-test ", vec![]),
        ("sk-ant-test\n", vec![]),
        ("sk-ant\nx", vec![]),
        ("sk\x0cx", vec![]),
        ("sk\x0bx", vec![]),
        ("sk\0x", vec![]),
        ("\tsk", vec![]),
        ("sk-ant-test", vec![("ANTHROPIC_AUTH_TOKEN", "tok ")]),
        ("sk-ant-test", vec![("ANTHROPIC_AUTH_TOKEN", "to\nk")]),
        ("sk-ant-test", vec![("ANTHROPIC_AUTH_TOKEN", "")]),
    ] {
        let (result, lines, waits) = run(Some(key), &env, ok(), 0.0);
        assert_eq!(
            shown(&result),
            (
                "APIConnectionError".to_string(),
                CONNECTION_ERROR_TEXT.to_string()
            ),
            "{key:?} {env:?}"
        );
        assert!(lines.is_empty(), "{key:?} {env:?}");
        assert_eq!(waits, vec![0.5, 1.0], "{key:?} {env:?}");
    }
    // spaces and tabs inside go out as they are; a space after `Bearer ` too
    let server = Server::start(ok());
    let _case = Case::new(Some(&server.base), &[("ANTHROPIC_AUTH_TOKEN", " tok")], 0.0);
    assert_eq!(Anthropic::new(Some("sk ant\ttest")).models_list(1), Ok(()));
    let seen = server.seen();
    assert_eq!(seen[0].header("x-api-key"), Some("sk ant\ttest"));
    assert_eq!(seen[0].header("authorization"), Some("Bearer  tok"));
    // other control bytes go out as they are (h11 sends them; `HeaderValue` refuses them, so they take the
    // plain-socket path): the old SDK sends `sk\x7fx`, `sk\x01x`, `\x01sk` and gets the answer
    for (key, token) in [("sk\x7fx", "t\x1bk"), ("\x01sk", "tok"), ("sk\x01x", "tok")] {
        let server = Server::start(ok());
        let _case = Case::new(Some(&server.base), &[("ANTHROPIC_AUTH_TOKEN", token)], 0.0);
        assert_eq!(Anthropic::new(Some(key)).models_list(1), Ok(()), "{key:?}");
        let seen = server.seen();
        assert_eq!(seen.len(), 1, "{key:?}");
        assert_eq!(seen[0].header("x-api-key"), Some(key));
        let bearer = format!("Bearer {token}");
        assert_eq!(seen[0].header("authorization"), Some(bearer.as_str()));
        assert_eq!(seen[0].header("anthropic-version"), Some(ANTHROPIC_VERSION));
    }
}

#[test]
fn success_bodies() {
    let ok = ("ok".to_string(), String::new());
    let attr = |t: &str| {
        (
            "AttributeError".to_string(),
            format!("'{t}' object has no attribute '_set_private_attributes'"),
        )
    };
    let decode = |text: &str| ("JSONDecodeError".to_string(), text.to_string());
    let expecting = decode("Expecting value: line 1 column 1 (char 0)");
    let json_ct: &[(&str, &str)] = &[("Content-Type", "application/json")];
    let cases: Vec<(u16, Vec<(&str, &str)>, Vec<u8>, (String, String))> = vec![
        (200, json_ct.to_vec(), ONE_MODEL.into(), ok.clone()),
        (
            200,
            json_ct.to_vec(),
            br#"{"data": [], "has_more": false, "first_id": null, "last_id": null}"#.to_vec(),
            ok.clone(),
        ),
        (
            200,
            json_ct.to_vec(),
            br#"{"data": null}"#.to_vec(),
            ok.clone(),
        ),
        (
            200,
            json_ct.to_vec(),
            br#"{"models": []}"#.to_vec(),
            ok.clone(),
        ),
        (
            200,
            json_ct.to_vec(),
            br#"{"object": "list", "data": [{"id": "gpt-4o", "object": "model"}]}"#.to_vec(),
            ok.clone(),
        ),
        (
            200,
            json_ct.to_vec(),
            br#"[{"id": "m"}]"#.to_vec(),
            attr("list"),
        ),
        (200, json_ct.to_vec(), br#""ok""#.to_vec(), attr("str")),
        (200, json_ct.to_vec(), b"null".to_vec(), attr("NoneType")),
        (200, json_ct.to_vec(), b"12".to_vec(), attr("int")),
        (
            200,
            vec![("Content-Type", "text/plain")],
            b"1.5".to_vec(),
            attr("float"),
        ),
        (200, json_ct.to_vec(), b"true".to_vec(), attr("bool")),
        (
            200,
            vec![("Content-Type", "text/html")],
            b"<html>welcome</html>".to_vec(),
            attr("str"),
        ),
        (
            200,
            json_ct.to_vec(),
            b"<html>welcome</html>".to_vec(),
            expecting.clone(),
        ),
        (200, json_ct.to_vec(), b"".to_vec(), expecting.clone()),
        (200, vec![], ONE_MODEL.into(), ok.clone()),
        (
            200,
            vec![("Content-Type", "text/plain")],
            ONE_MODEL.into(),
            ok.clone(),
        ),
        (201, json_ct.to_vec(), ONE_MODEL.into(), ok.clone()),
        (204, json_ct.to_vec(), b"".to_vec(), expecting.clone()),
        (
            200,
            json_ct.to_vec(),
            b"{".to_vec(),
            decode("Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"),
        ),
        (
            200,
            json_ct.to_vec(),
            br#"{"a":1} x"#.to_vec(),
            decode("Extra data: line 1 column 9 (char 8)"),
        ),
        (
            200,
            json_ct.to_vec(),
            b"  \n".to_vec(),
            decode("Expecting value: line 2 column 1 (char 3)"),
        ),
        (
            200,
            json_ct.to_vec(),
            b"  {\"a\": 1}\n".to_vec(),
            ok.clone(),
        ),
        (
            200,
            json_ct.to_vec(),
            b"\xef\xbb\xbf{\"a\": 1}".to_vec(),
            ok.clone(),
        ),
        (
            200,
            json_ct.to_vec(),
            b"\xff{\"a\":1}".to_vec(),
            (
                "UnicodeDecodeError".to_string(),
                "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
                    .to_string(),
            ),
        ),
        (
            200,
            vec![("Content-Type", "text/plain")],
            b"\xff{\"a\":1}".to_vec(),
            attr("str"),
        ),
        (
            200,
            vec![("Content-Type", "Application/JSON")],
            b"<x>".to_vec(),
            attr("str"),
        ),
        (
            200,
            vec![("Content-Type", "application/json ;x")],
            b"<x>".to_vec(),
            attr("str"),
        ),
        (200, vec![], b"<x>".to_vec(), attr("str")),
        (
            200,
            vec![("Content-Type", "application/json; charset=utf-8")],
            b"<x>".to_vec(),
            expecting.clone(),
        ),
        (
            200,
            vec![("Content-Type", "application/problem+json")],
            b"<x>".to_vec(),
            expecting.clone(),
        ),
    ];
    for (status, headers, body, want) in cases {
        let (result, lines, waits) = run(
            Some("sk-ant-test"),
            &[],
            vec![answer(status, &headers, &body)],
            0.0,
        );
        let label = String::from_utf8_lossy(&body).into_owned();
        assert_eq!(shown(&result), want, "{status} {headers:?} {label:?}");
        assert_eq!(lines, vec![LINE.to_string()], "{label:?}");
        assert!(waits.is_empty());
        if let Err(e) = result {
            assert!(!e.is_anthropic_error());
        }
    }
}

#[test]
fn status_error_texts() {
    let text_ct: &[(&str, &str)] = &[("Content-Type", "text/plain")];
    let cases: Vec<(u16, Vec<(&str, &str)>, Vec<u8>, &str, String, usize)> = vec![
        (
            400,
            vec![("Content-Type", "application/json")],
            br#"{"type": "error", "error": {"type": "invalid_request_error", "message": "limit: it's \"bad\""}}"#.to_vec(),
            "BadRequestError",
            r#"Error code: 400 - {'type': 'error', 'error': {'type': 'invalid_request_error', 'message': 'limit: it\'s "bad"'}}"#.to_string(),
            1,
        ),
        (
            401,
            vec![("Content-Type", "application/json")],
            br#"{"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}, "request_id": "req_011CSHoEeqs5C35K2UUqR7Fy"}"#.to_vec(),
            "AuthenticationError",
            "Error code: 401 - {'type': 'error', 'error': {'type': 'authentication_error', 'message': 'invalid x-api-key'}, 'request_id': 'req_011CSHoEeqs5C35K2UUqR7Fy'}".to_string(),
            1,
        ),
        (403, text_ct.to_vec(), b"Forbidden".to_vec(), "PermissionDeniedError", "Forbidden".to_string(), 1),
        (
            403,
            vec![("Content-Type", "application/json")],
            br#"{"type": "error", "error": {"type": "permission_error", "message": "no"}}"#.to_vec(),
            "PermissionDeniedError",
            "Error code: 403 - {'type': 'error', 'error': {'type': 'permission_error', 'message': 'no'}}".to_string(),
            1,
        ),
        (
            404,
            vec![("Content-Type", "application/json")],
            br#"{"type": "error", "error": {"type": "not_found_error", "message": "Not Found"}}"#.to_vec(),
            "NotFoundError",
            "Error code: 404 - {'type': 'error', 'error': {'type': 'not_found_error', 'message': 'Not Found'}}".to_string(),
            1,
        ),
        (404, vec![("Content-Type", "application/json")], b"".to_vec(), "NotFoundError", "Error code: 404".to_string(), 1),
        (404, vec![("Content-Type", "text/html")], b"  <html>404</html>\n".to_vec(), "NotFoundError", "<html>404</html>".to_string(), 1),
        (405, vec![("Content-Type", "application/json")], br#"{"error": "method not allowed"}"#.to_vec(), "APIStatusError", "Error code: 405 - {'error': 'method not allowed'}".to_string(), 1),
        (409, vec![("Content-Type", "application/json")], br#"{"error": null}"#.to_vec(), "ConflictError", "Error code: 409 - {'error': None}".to_string(), 3),
        (
            413,
            vec![("Content-Type", "application/json")],
            br#"{"type": "error", "error": {"type": "request_too_large", "message": "big"}}"#.to_vec(),
            "RequestTooLargeError",
            "Error code: 413 - {'type': 'error', 'error': {'type': 'request_too_large', 'message': 'big'}}".to_string(),
            1,
        ),
        (
            422,
            vec![("Content-Type", "application/json")],
            br#"{"detail": [{"loc": ["query", "limit"], "ok": false, "n": 1.5, "none": null}]}"#.to_vec(),
            "UnprocessableEntityError",
            "Error code: 422 - {'detail': [{'loc': ['query', 'limit'], 'ok': False, 'n': 1.5, 'none': None}]}".to_string(),
            1,
        ),
        (
            429,
            vec![("Content-Type", "application/json")],
            br#"{"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}}"#.to_vec(),
            "RateLimitError",
            "Error code: 429 - {'type': 'error', 'error': {'type': 'rate_limit_error', 'message': 'slow down'}}".to_string(),
            3,
        ),
        (500, text_ct.to_vec(), b"Internal Server Error".to_vec(), "InternalServerError", "Internal Server Error".to_string(), 3),
        (
            529,
            vec![("Content-Type", "application/json")],
            br#"{"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}"#.to_vec(),
            "OverloadedError",
            "Error code: 529 - {'type': 'error', 'error': {'type': 'overloaded_error', 'message': 'Overloaded'}}".to_string(),
            3,
        ),
        (400, vec![("Content-Type", "application/json")], br#"[1, "a", true, null]"#.to_vec(), "BadRequestError", "Error code: 400 - [1, 'a', True, None]".to_string(), 1),
        (400, vec![("Content-Type", "application/json")], br#""plain""#.to_vec(), "BadRequestError", "Error code: 400 - plain".to_string(), 1),
        (400, vec![("Content-Type", "application/json")], b"12".to_vec(), "BadRequestError", "Error code: 400 - 12".to_string(), 1),
        (
            400,
            vec![("Content-Type", "application/json")],
            "{\"error\": {\"message\": \"clé invalide ✗\"}}".as_bytes().to_vec(),
            "BadRequestError",
            "Error code: 400 - {'error': {'message': 'clé invalide ✗'}}".to_string(),
            1,
        ),
        (300, vec![("Content-Type", "application/json")], br#"{"x": 1}"#.to_vec(), "APIStatusError", "Error code: 300 - {'x': 1}".to_string(), 1),
        (304, vec![("Content-Type", "application/json")], b"".to_vec(), "APIStatusError", "Error code: 304".to_string(), 1),
        (400, text_ct.to_vec(), b"\x1c {\"a\": 1} \x1f".to_vec(), "BadRequestError", "Error code: 400 - {'a': 1}".to_string(), 1),
        (400, vec![("Content-Type", "text/plain; charset=latin-1")], b"cl\xe9".to_vec(), "BadRequestError", "clé".to_string(), 1),
        (400, text_ct.to_vec(), b"cl\xe9".to_vec(), "BadRequestError", "cl\u{fffd}".to_string(), 1),
        (400, vec![("Content-Type", "text/plain; charset=\"ISO-8859-1\"")], b"a\x80b".to_vec(), "BadRequestError", "a\u{80}b".to_string(), 1),
        (400, vec![("Content-Type", "text/plain; charset=ascii")], b"a\xe9b".to_vec(), "BadRequestError", "a\u{fffd}b".to_string(), 1),
        (400, vec![("Content-Type", "text/plain; charset=utf_8")], "clé".as_bytes().to_vec(), "BadRequestError", "clé".to_string(), 1),
        (400, vec![("Content-Type", "text/plain; charset=windows-1252")], b"a\x80b".to_vec(), "BadRequestError", "a\u{20ac}b".to_string(), 1),
        (400, vec![("Content-Type", "text/plain; charset=no-such-codec")], "clé".as_bytes().to_vec(), "BadRequestError", "clé".to_string(), 1),
        (
            400,
            vec![("Content-Type", "application/json")],
            "{\"a\": 1e22, \"b\": 1e-7, \"c\": 1.0, \"e\": -0.0, \"f\": \"x\\nyé\\u0001\"}".as_bytes().to_vec(),
            "BadRequestError",
            "Error code: 400 - {'a': 1e+22, 'b': 1e-07, 'c': 1.0, 'e': -0.0, 'f': 'x\\nyé\\x01'}".to_string(),
            1,
        ),
        (400, vec![("Content-Type", "application/json")], br#"{"a": 1, "b": 2, "a": 3}"#.to_vec(), "BadRequestError", "Error code: 400 - {'a': 3, 'b': 2}".to_string(), 1),
        (418, text_ct.to_vec(), b"".to_vec(), "APIStatusError", "Error code: 418".to_string(), 1),
        (502, text_ct.to_vec(), b"".to_vec(), "InternalServerError", "Error code: 502".to_string(), 3),
    ];
    for (status, headers, body, class, text, requests) in cases {
        let (result, lines, _) = run(
            Some("sk-ant-test"),
            &[],
            vec![answer(status, &headers, &body)],
            0.0,
        );
        assert_eq!(
            shown(&result),
            (class.to_string(), text.clone()),
            "{status} {headers:?}"
        );
        assert_eq!(lines.len(), requests, "{status}");
        let err = result.unwrap_err();
        assert!(err.is_anthropic_error());
        assert_eq!(err.status_code(), Some(status));
        assert_eq!(
            err,
            AnthropicError::Status {
                status_code: status,
                message: text
            }
        );
    }
}

#[test]
fn retry_rules() {
    let err = |n: u16| json(n, P03_ERROR);
    let with = |n: u16, h: &[(&str, &str)]| {
        let mut headers = vec![("Content-Type", "application/json")];
        headers.extend_from_slice(h);
        answer(n, &headers, P03_ERROR.as_bytes())
    };
    let backoff = (vec![0.5, 1.0], vec![0.375, 0.75]);
    let none: (Vec<f64>, Vec<f64>) = (vec![], vec![]);
    let fixed = |w: f64| (vec![w, w], vec![w, w]);
    // (script, Ok or the status of the error, requests, waits with random 0, waits with random 1): probe p03
    let mut cases: Vec<(Vec<Step>, Option<u16>, usize, (Vec<f64>, Vec<f64>))> = Vec::new();
    for n in [400, 401, 403, 404, 413, 422] {
        cases.push((vec![err(n)], Some(n), 1, none.clone()));
    }
    for n in [408, 409, 429, 500, 502, 503, 504, 529] {
        cases.push((vec![err(n)], Some(n), 3, backoff.clone()));
    }
    cases.push((
        vec![err(429), json(200, ONE_MODEL)],
        None,
        2,
        (vec![0.5], vec![0.375]),
    ));
    cases.push((
        vec![err(529), err(529), json(200, ONE_MODEL)],
        None,
        3,
        backoff.clone(),
    ));
    cases.push((
        vec![err(500), err(500), err(500), json(200, ONE_MODEL)],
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
        vec![with(401, &[("x-should-retry", "true")])],
        Some(401),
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
        ("1e1", fixed(10.0)),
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
        vec![with(
            429,
            &[("retry-after-ms", "70000"), ("retry-after", "9")],
        )],
        Some(429),
        3,
        backoff.clone(),
    ));
    cases.push((
        vec![with(529, &[("retry-after", "4")])],
        Some(529),
        3,
        fixed(4.0),
    ));
    for (script, status, requests, (most, least)) in cases {
        for (random, want) in [(0.0, &most), (1.0, &least)] {
            let (result, lines, waits) = run(Some("sk-ant-test"), &[], script.clone(), random);
            match status {
                None => assert_eq!(result, Ok(())),
                Some(n) => {
                    let e = result.expect_err("a status error");
                    assert_eq!(e.status_code(), Some(n));
                    assert_eq!(e.to_string(), format!("Error code: {n} - {{'type': 'error', 'error': {{'type': 't', 'message': 'no'}}}}"));
                }
            }
            assert_eq!(
                lines,
                vec![LINE.to_string(); requests],
                "{status:?} random {random}"
            );
            assert_eq!(&waits, want, "{status:?} random {random}");
        }
    }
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
        retry_after_at(&date("Wed, 21 Oct 2015 07:28:00 GMT"), now),
        Some(30.0)
    );
    assert_eq!(
        retry_after_at(&date("21 Oct 2015 07:28:00 GMT"), now),
        Some(30.0)
    );
    assert_eq!(
        retry_after_at(&date("Wed, 21 Oct 2015 07:28 UTC"), now),
        Some(30.0)
    );
    assert_eq!(
        retry_after_at(&date("Wed, 21 Oct 2015 09:28:00 +0200"), now),
        Some(30.0)
    );
    assert_eq!(
        retry_after_at(&date("Wed, 21 Oct 2015 02:28:00 -0500"), now),
        Some(30.0)
    );
    assert_eq!(
        retry_after_at(&date("Wed, 21 Oct 15 07:28:00 Z"), now),
        Some(30.0)
    );
    assert_eq!(
        retry_after_at(&date("Wed, 21 Oct 2015 07:28:00 CEST"), now),
        None
    );
    assert_eq!(retry_after_at(&date("soon"), now), None);
    assert_eq!(retry_after_at(&HeaderMap::new(), now), None);
    assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0.0));
    // a date 30 s ahead on the real clock: about 29.0 s
    let ahead = crate::py::datetime::time() + 30.0;
    let secs = ahead.floor() as i64;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let rem = secs.rem_euclid(86_400);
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
    let wait = retry_after_at(&date(&text), crate::py::datetime::time()).expect("a date");
    assert!((28.0..=30.0).contains(&wait), "{text} {wait}");
    let (_, _, waits) = run(
        Some("sk-ant-test"),
        &[],
        vec![with(429, &[("retry-after", &text)])],
        0.0,
    );
    assert_eq!(waits.len(), 2);
    assert!(waits.iter().all(|w| (27.0..=30.0).contains(w)), "{waits:?}");
    // Python's float()
    assert_eq!(py_float(" 2 "), Some(2.0));
    assert_eq!(py_float("1_000.5"), Some(1000.5));
    assert_eq!(py_float("_1"), None);
    assert_eq!(py_float("1_"), None);
    assert_eq!(py_float(""), None);
    assert!(py_float("inf").is_some_and(f64::is_infinite));
    // the real random number is in [0, 1)
    for _ in 0..100 {
        let r = random();
        assert!((0.0..1.0).contains(&r), "{r}");
    }
    // a long backoff stops at 8 s
    let case = Case::new(None, &[], 0.0);
    assert_eq!(retry_timeout(10, None), 8.0);
    assert_eq!(retry_timeout(2, None), 2.0);
    drop(case);
    let _case = Case::new(None, &[], 1.0);
    assert_eq!(retry_timeout(10, None), 6.0);
}

/// The civil date of a day count from 1970-01-01 (the inverse of `days_from_civil`, for the test).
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
    let connection = (
        "APIConnectionError".to_string(),
        CONNECTION_ERROR_TEXT.to_string(),
    );
    // dropped with no answer, three times
    let (result, lines, waits) = run(Some("sk-ant-test"), &[], vec![Step::Close], 0.0);
    assert_eq!(shown(&result), connection);
    assert_eq!(lines.len(), 3);
    assert_eq!(waits, vec![0.5, 1.0]);
    let e = result.unwrap_err();
    assert!(e.is_anthropic_error());
    assert_eq!(e.status_code(), None);
    // dropped once, then an answer
    let (result, lines, waits) = run(
        Some("sk-ant-test"),
        &[],
        vec![Step::Close, json(200, ONE_MODEL)],
        1.0,
    );
    assert_eq!(result, Ok(()));
    assert_eq!(lines.len(), 2);
    assert_eq!(waits, vec![0.375]);
    // nothing listens on the port
    let case = Case::new(Some(&closed_port_base()), &[], 0.0);
    let result = Anthropic::new(Some("sk-ant-test")).models_list(1);
    assert_eq!(shown(&result), connection);
    assert_eq!(case.waits(), vec![0.5, 1.0]);
    drop(case);
    // the answer comes after the time limit
    let server = Server::start(vec![Step::Hang]);
    let case = Case::new(Some(&server.base), &[], 0.0);
    let client = Anthropic::new(Some("sk-ant-test")).with_timeout(Duration::from_millis(300));
    let result = client.models_list(1);
    assert_eq!(
        shown(&result),
        (
            "APITimeoutError".to_string(),
            TIMEOUT_ERROR_TEXT.to_string()
        )
    );
    assert_eq!(result, Err(AnthropicError::Timeout));
    assert!(AnthropicError::Timeout.is_anthropic_error());
    assert_eq!(case.waits(), vec![0.5, 1.0]);
    assert_eq!(server.lines().len(), 3);
    // an error travels as AnyError with its class and text
    let any: crate::py::exceptions::AnyError = AnthropicError::Connection.into();
    assert_eq!(
        crate::py::exceptions::format_exc(any.as_ref()),
        "APIConnectionError: Connection error."
    );
    assert!(crate::py::exceptions::downcast::<AnthropicError>(&any).is_some());
}

#[test]
fn redirects_are_followed() {
    for status in [301, 302, 303, 307, 308] {
        let server = Server::start(vec![
            answer(
                status,
                &[
                    ("Content-Type", "application/json"),
                    ("Location", "/moved/models"),
                ],
                b"",
            ),
            json(200, ONE_MODEL),
        ]);
        let case = Case::new(Some(&server.base), &[], 0.0);
        assert_eq!(
            Anthropic::new(Some("sk-ant-test")).models_list(1),
            Ok(()),
            "{status}"
        );
        let seen = server.seen();
        let lines: Vec<&str> = seen.iter().map(|s| s.line.as_str()).collect();
        assert_eq!(lines, vec![LINE, "GET /moved/models"], "{status}");
        assert!(
            seen.iter()
                .all(|s| s.header("x-api-key") == Some("sk-ant-test")),
            "{status}"
        );
        assert!(case.waits().is_empty());
    }
    // a 3xx with no Location, and 304, are status errors
    let (result, lines, _) = run(
        Some("sk-ant-test"),
        &[],
        vec![json(300, r#"{"x": 1}"#)],
        0.0,
    );
    assert_eq!(
        shown(&result),
        (
            "APIStatusError".to_string(),
            "Error code: 300 - {'x': 1}".to_string()
        )
    );
    assert_eq!(lines.len(), 1);
    let (result, lines, _) = run(Some("sk-ant-test"), &[], vec![json(304, "")], 0.0);
    assert_eq!(
        shown(&result),
        ("APIStatusError".to_string(), "Error code: 304".to_string())
    );
    assert_eq!(lines.len(), 1);
}

#[test]
fn retry_log_lines() {
    use crate::py::logging::{capture, INFO};
    let server = Server::start(vec![json(429, P03_ERROR)]);
    let _case = Case::new(Some(&server.base), &[], 0.0);
    let log = capture();
    log.set_level(INFO, "");
    let _ = Anthropic::new(Some("sk-ant-test")).models_list(1);
    let request = format!(
        "HTTP Request: GET {}/v1/models?limit=1 \"HTTP/1.1 429 Too Many Requests\"",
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
            "anthropic._base_client".to_string(),
            format!("Retrying request to /v1/models in {w} seconds"),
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
    drop(log);
    // nothing listens: only the two retry lines
    let _case = Case::new(Some(&closed_port_base()), &[], 1.0);
    let log = capture();
    log.set_level(INFO, "");
    let _ = Anthropic::new(Some("sk-ant-test")).models_list(1);
    assert_eq!(
        log.messages(),
        vec![
            "Retrying request to /v1/models in 0.375000 seconds",
            "Retrying request to /v1/models in 0.750000 seconds"
        ]
    );
}
