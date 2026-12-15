//! Tests of the `requests` facade: the pure rules (text, encodings, URL checks, error texts), then real
//! GETs against a small listener of each test on 127.0.0.1 (std only, no real host).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use super::*;
use crate::py::exceptions::{downcast, AnyError, PyException};

const PARSE_ERROR: &str = "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'";
const ACCENTS: &str = "Parse error: nœud «é» → 日本語";
const DIAGRAM: &str = "Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==";

fn response(code: Option<u16>, body: Option<&[u8]>, encoding: Option<&str>) -> Response {
    Response {
        status_code: code,
        content: body.map(<[u8]>::to_vec),
        encoding: encoding.map(str::to_string),
    }
}

#[test]
fn fresh_response_is_empty() {
    let fresh = Response::default();
    assert_eq!(fresh.status_code, None);
    assert_eq!(fresh.content, None);
    assert_eq!(fresh.encoding, None);
    assert_eq!(fresh.text(), "");
}

#[test]
fn text_of_hand_built_responses() {
    // The cases of tests/test_mermaid_validation.py (probe 01).
    let long = format!(
        "Parse error on line 2: {}got 'PS'",
        "expected token, ".repeat(50)
    );
    for (code, body) in [
        (400, PARSE_ERROR),
        (503, PARSE_ERROR),
        (429, "Too many requests"),
        (400, "Bad parameters"),
        (200, "<svg></svg>"),
        (400, long.as_str()),
    ] {
        let r = response(Some(code), Some(body.as_bytes()), None);
        assert_eq!(r.status_code, Some(code));
        assert_eq!(r.text(), body);
    }
    let r = response(Some(400), Some(long.as_bytes()), None);
    assert_eq!(r.text().chars().count(), 831);
    assert_eq!(r.text().chars().take(500).count(), 500);
    assert_eq!(
        r.text().chars().rev().take(40).collect::<String>(),
        "expected token, expected token, got 'PS'"
            .chars()
            .rev()
            .collect::<String>()
    );

    // Edge bodies.
    assert_eq!(response(Some(200), Some(b""), None).text(), "");
    let no_encoding = "Parse error: nœud «é» → 日本語 のテキスト";
    let r = response(Some(400), Some(no_encoding.as_bytes()), None);
    assert_eq!(r.text(), no_encoding);
    assert_eq!(r.text().chars().count(), 33);
    assert_eq!(
        response(Some(400), Some(ACCENTS.as_bytes()), Some("utf-8")).text(),
        ACCENTS
    );
    assert_eq!(
        response(
            Some(400),
            Some("Parse error: é".as_bytes()),
            Some("ISO-8859-1")
        )
        .text(),
        "Parse error: \u{c3}\u{a9}"
    );
    assert_eq!(
        response(Some(400), Some(b"Parse error \xff\xfe end"), Some("utf-8")).text(),
        "Parse error \u{fffd}\u{fffd} end"
    );
    assert_eq!(
        response(Some(400), Some(b"Parse error plain"), Some("no-such-codec")).text(),
        "Parse error plain"
    );
    let unset = response(None, Some(b"body"), None);
    assert_eq!(unset.status_code, None);
    assert_eq!(unset.text(), "body");
    // The jpeg of probe 03 `img`: no encoding, UTF-8 with U+FFFD.
    assert_eq!(
        response(Some(200), Some(b"\xff\xd8\xff\xe0\x00\x10JFIF\x00"), None).text(),
        "\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{0}\u{10}JFIF\u{0}"
    );
}

#[test]
fn text_codec_names() {
    let quote = [b'a', 0x93, b'b'];
    for name in [
        "ISO-8859-1",
        "iso-8859-1",
        "Latin-1",
        "latin_1",
        "LATIN1",
        "L1",
        "iso8859-1",
        "CP819",
        "latin",
    ] {
        assert_eq!(
            response(Some(200), Some(&quote), Some(name)).text(),
            "a\u{93}b",
            "{name}"
        );
    }
    for name in ["ascii", "US-ASCII", "us_ascii", "646", "ANSI_X3.4-1968"] {
        assert_eq!(
            response(Some(200), Some(b"a\xc3\xa9b"), Some(name)).text(),
            "a\u{fffd}\u{fffd}b",
            "{name}"
        );
    }
    for name in ["UTF-8", "utf8", "U8", "Utf_8", "utf"] {
        assert_eq!(
            response(Some(200), Some("é".as_bytes()), Some(name)).text(),
            "é",
            "{name}"
        );
        // A BOM stays, as in Python's utf-8 codec.
        assert_eq!(
            response(Some(200), Some(b"\xef\xbb\xbfx"), Some(name)).text(),
            "\u{feff}x",
            "{name}"
        );
    }
    // A label of encoding_rs: windows-1252 reads 0x93 as a quote mark.
    assert_eq!(
        response(Some(200), Some(&quote), Some("windows-1252")).text(),
        "a\u{201c}b"
    );
    assert_eq!(
        response(Some(200), Some(b"\x82\xa0"), Some("shift_jis")).text(),
        "\u{3042}"
    );
    assert_eq!(normalize_encoding("  ISO--8859 1 "), "iso_8859_1");
}

#[test]
fn encoding_from_content_type_rules() {
    let enc = |h: Option<&str>| encoding_from_content_type(h);
    assert_eq!(
        enc(Some("text/plain; charset=utf-8")).as_deref(),
        Some("utf-8")
    );
    assert_eq!(enc(Some("text/html")).as_deref(), Some("ISO-8859-1"));
    assert_eq!(enc(Some("image/svg+xml")), None);
    assert_eq!(enc(Some("application/json")).as_deref(), Some("utf-8"));
    assert_eq!(enc(Some("image/jpeg")), None);
    assert_eq!(
        enc(Some("text/plain; charset=iso-8859-1")).as_deref(),
        Some("iso-8859-1")
    );
    assert_eq!(
        enc(Some("text/plain; charset=\"UTF-8\"")).as_deref(),
        Some("UTF-8")
    );
    assert_eq!(
        enc(Some("text/plain;  CharSet = ' latin-1 ' ")).as_deref(),
        Some("latin-1")
    );
    assert_eq!(
        enc(Some("text/plain; charset=utf-8; charset=ascii")).as_deref(),
        Some("ascii")
    );
    assert_eq!(
        enc(Some("image/svg+xml; charset=utf-16")).as_deref(),
        Some("utf-16")
    );
    assert_eq!(enc(Some("Text/Plain")), None);
    assert_eq!(
        enc(Some("application/json; charset")).as_deref(),
        Some("utf-8")
    );
    assert_eq!(enc(Some("")), None);
    assert_eq!(enc(None), None);
}

#[test]
fn error_display_and_class_names() {
    let offline = RequestError::Connection("offline".to_string());
    assert_eq!(offline.to_string(), "offline");
    assert_eq!(offline.message(), "offline");
    assert_eq!(RequestError::Connection(String::new()).to_string(), "");
    let cases = [
        (RequestError::Connection("a".into()), "ConnectionError"),
        (RequestError::MissingSchema("b".into()), "MissingSchema"),
        (RequestError::InvalidSchema("c".into()), "InvalidSchema"),
        (RequestError::InvalidUrl("d".into()), "InvalidURL"),
        (
            RequestError::TooManyRedirects("e".into()),
            "TooManyRedirects",
        ),
        (
            RequestError::Other {
                class: "OSError".into(),
                message: "f".into(),
            },
            "OSError",
        ),
    ];
    for (e, class) in &cases {
        assert_eq!(e.class_name(), *class);
        assert_eq!(e.to_string(), e.message());
    }
    let any: AnyError = offline.clone().into();
    assert_eq!(any.class_name(), "ConnectionError");
    assert_eq!(any.to_string(), "offline");
    assert_eq!(downcast::<RequestError>(&any), Some(&offline));
}

#[test]
fn fn_transport_is_a_fake() {
    let canned = response(Some(400), Some(PARSE_ERROR.as_bytes()), None);
    let answer = canned.clone();
    let fake = FnTransport(move |_url: &str| Ok(answer.clone()));
    let as_dyn: &dyn Transport = &fake;
    assert_eq!(as_dyn.get("https://mermaid.ink/svg/x"), Ok(canned.clone()));
    let failing: Arc<dyn Transport> = Arc::new(FnTransport(|_url: &str| {
        Err(RequestError::Connection("offline".to_string()))
    }));
    let moved = Arc::clone(&failing);
    let result = std::thread::spawn(move || moved.get("https://mermaid.ink/img/x"))
        .join()
        .expect("the thread does not panic");
    assert_eq!(result, Err(RequestError::Connection("offline".to_string())));
    let seen = FnTransport(|url: &str| Ok(response(Some(200), Some(url.as_bytes()), None)));
    assert_eq!(
        seen.get("http://h/x").map(|r| r.text()),
        Ok("http://h/x".to_string())
    );
}

#[test]
fn url_checks_before_any_connection() {
    let d = DIAGRAM;
    let missing = |u: &str| {
        RequestError::MissingSchema(format!(
            "Invalid URL '{u}': No scheme supplied. Perhaps you meant https://{u}?"
        ))
    };
    let no_adapter = |u: &str| {
        RequestError::InvalidSchema(format!("No connection adapters were found for '{u}'"))
    };
    let no_host =
        |u: &str| RequestError::InvalidUrl(format!("Invalid URL '{u}': No host supplied"));
    let cases: Vec<(String, RequestError)> = vec![
        (format!("mermaid.ink/svg/{d}"), missing(&format!("mermaid.ink/svg/{d}"))),
        (format!("/svg/{d}"), missing(&format!("/svg/{d}"))),
        (String::new(), missing("")),
        (format!("ftp://mermaid.ink/svg/{d}"), no_adapter(&format!("ftp://mermaid.ink/svg/{d}"))),
        (format!("http:///svg/{d}"), no_host(&format!("http:///svg/{d}"))),
        ("https:///svg/x".to_string(), no_host("https:///svg/x")),
        ("http://".to_string(), no_host("http://")),
        (
            "http://127.0.0.1:notaport/svg/x".to_string(),
            RequestError::InvalidUrl("Failed to parse: '127.0.0.1:notaport' is not a valid host or port".into()),
        ),
        ("localhost:3000/svg/x".to_string(), no_adapter("localhost:3000/svg/x")),
        ("127.0.0.1:3000/svg/x".to_string(), no_adapter("127.0.0.1:3000/svg/x")),
        ("httpfoo://127.0.0.1/svg/x".to_string(), no_adapter("httpfoo://127.0.0.1/svg/x")),
        ("http:127.0.0.1/svg/x".to_string(), no_host("http:127.0.0.1/svg/x")),
        (
            "  http://127.0.0.1:3000  /svg/x".to_string(),
            RequestError::InvalidUrl(
                "Failed to parse: Host '127.0.0.1:3000  ' contains invalid character ' '".into(),
            ),
        ),
        (
            "http://127.0.0.1:99999/svg/x".to_string(),
            RequestError::InvalidUrl("Failed to parse: http://127.0.0.1:99999/svg/x".into()),
        ),
        (
            "http://[::1/svg/x".to_string(),
            RequestError::InvalidUrl("Failed to parse: '[::1' is not a valid host or port".into()),
        ),
        (
            "mermaid'ink/svg/x".to_string(),
            RequestError::MissingSchema(
                "Invalid URL \"mermaid'ink/svg/x\": No scheme supplied. Perhaps you meant https://mermaid'ink/svg/x?"
                    .into(),
            ),
        ),
        (
            "ftp://mer'maid/svg/x".to_string(),
            RequestError::InvalidSchema("No connection adapters were found for \"ftp://mer'maid/svg/x\"".into()),
        ),
        (
            "http://foo bar/x".to_string(),
            RequestError::InvalidUrl("Failed to parse: Host 'foo bar' contains invalid character ' '".into()),
        ),
        ("http://*.example.com/x".to_string(), RequestError::InvalidUrl("URL has an invalid label.".into())),
        ("http://.example.com/x".to_string(), RequestError::InvalidUrl("URL has an invalid label.".into())),
    ];
    let transport = ReqwestTransport::without_proxies();
    for (url, expected) in cases {
        let got = transport.get(&url);
        assert_eq!(got.as_ref().err(), Some(&expected), "{url}");
        assert_eq!(
            got.err().map(|e| e.to_string()),
            Some(expected.message().to_string())
        );
    }
    // No client was built, so no socket was opened.
    assert!(transport.state.get().is_none());

    // URLs that pass: what goes on the request line.
    for (url, host, port, path_url) in [
        ("  http://h/svg/x", "h", 80, "/svg/x"),
        ("\t\nhttp://h/svg/x", "h", 80, "/svg/x"),
        ("HTTP://LOCALHOST:1/svg/x", "localhost", 1, "/svg/x"),
        ("http://127.0.0.1:/svg/x", "127.0.0.1", 80, "/svg/x"),
        ("http://127.0.0.1:00080/svg/x", "127.0.0.1", 80, "/svg/x"),
        ("http://h", "h", 80, "/"),
        ("http://h//svg/x==", "h", 80, "/svg/x=="),
        ("http://h///svg/x", "h", 80, "/svg/x"),
        ("http://h/svg/x#frag", "h", 80, "/svg/x"),
        ("https://h/svg/x?q=1", "h", 443, "/svg/x?q=1"),
        ("http://[::1]:8/svg/x", "::1", 8, "/svg/x"),
        ("http://user:pw@h/svg/x", "h", 80, "/svg/x"),
    ] {
        let target = prepare_url(url).unwrap_or_else(|e| panic!("{url}: {e}"));
        assert_eq!(
            (target.host.as_str(), target.port, target.path_url.as_str()),
            (host, port, path_url),
            "{url}"
        );
    }
}

#[test]
fn connection_error_texts() {
    let target = |url: &str| prepare_url(url).unwrap_or_else(|e| panic!("{url}: {e}"));
    let refused = Cause::Os {
        errno: 111,
        strerror: "Connection refused".to_string(),
    };
    assert_eq!(
        connection_text(&target("http://127.0.0.1:3000/svg/x"), &refused),
        "HTTPConnectionPool(host='127.0.0.1', port=3000): Max retries exceeded with url: /svg/x (Caused by NewConnectionError(\"HTTPConnection(host='127.0.0.1', port=3000): Failed to establish a new connection: [Errno 111] Connection refused\"))"
    );
    assert_eq!(
        connection_text(&target("https://127.0.0.1:1/svg/x?q=1"), &refused),
        "HTTPSConnectionPool(host='127.0.0.1', port=1): Max retries exceeded with url: /svg/x?q=1 (Caused by NewConnectionError(\"HTTPSConnection(host='127.0.0.1', port=1): Failed to establish a new connection: [Errno 111] Connection refused\"))"
    );
    assert_eq!(
        connection_text(&target("http://[::1]:1/svg/x"), &refused),
        "HTTPConnectionPool(host='::1', port=1): Max retries exceeded with url: /svg/x (Caused by NewConnectionError(\"HTTPConnection(host='::1', port=1): Failed to establish a new connection: [Errno 111] Connection refused\"))"
    );
    assert_eq!(
        connection_text(&target("http://127.0.0.1/svg/x"), &refused),
        "HTTPConnectionPool(host='127.0.0.1', port=80): Max retries exceeded with url: /svg/x (Caused by NewConnectionError(\"HTTPConnection(host='127.0.0.1', port=80): Failed to establish a new connection: [Errno 111] Connection refused\"))"
    );
    let dns = Cause::Dns {
        words: "Name or service not known".to_string(),
    };
    assert_eq!(
        connection_text(&target("https://no-such-host.invalid/svg/x"), &dns),
        "HTTPSConnectionPool(host='no-such-host.invalid', port=443): Max retries exceeded with url: /svg/x (Caused by NameResolutionError(\"HTTPSConnection(host='no-such-host.invalid', port=443): Failed to resolve 'no-such-host.invalid' ([Errno -2] Name or service not known)\"))"
    );
    let odd_dns = Cause::Dns {
        words: "something else".to_string(),
    };
    assert!(connection_text(&target("http://h/x"), &odd_dns)
        .ends_with("(Caused by NameResolutionError(\"HTTPConnection(host='h', port=80): Failed to resolve 'h' (something else)\"))"));
    let tls = Cause::Tls {
        words: "invalid peer certificate: UnknownIssuer".to_string(),
    };
    assert_eq!(
        connection_text(&target("https://h/x"), &tls),
        "HTTPSConnectionPool(host='h', port=443): Max retries exceeded with url: /x (Caused by SSLError('invalid peer certificate: UnknownIssuer'))"
    );
    let unknown = Cause::Unknown {
        words: "it broke".to_string(),
    };
    assert_eq!(
        connection_text(&target("http://h:8/x"), &unknown),
        "HTTPConnectionPool(host='h', port=8): Max retries exceeded with url: /x (Caused by NewConnectionError(\"HTTPConnection(host='h', port=8): Failed to establish a new connection: it broke\"))"
    );
}

// ---- a listener on 127.0.0.1 with the routes of probe 03

/// gzip of PARSE_ERROR (Python: `gzip.compress(PARSE_ERROR.encode(), mtime=0)`).
const GZIP_PARSE_ERROR: [u8; 78] = [
    31, 139, 8, 0, 0, 0, 0, 0, 2, 3, 115, 45, 42, 202, 47, 178, 82, 8, 72, 44, 42, 78, 85, 72, 5,
    113, 20, 242, 243, 20, 114, 50, 243, 82, 21, 140, 172, 20, 82, 43, 10, 82, 147, 75, 82, 83, 20,
    92, 60, 29, 125, 253, 253, 92, 226, 131, 67, 252, 3, 116, 20, 210, 243, 75, 20, 212, 3, 130,
    213, 1, 14, 229, 47, 164, 61, 0, 0, 0,
];

/// One canned answer per path prefix: (status line, header lines, body).
fn route(path: &str) -> (&'static str, String, Vec<u8>) {
    let plain = "Content-Type: text/plain; charset=utf-8\r\n".to_string();
    let with_type = |t: &str| format!("Content-Type: {t}\r\n");
    if path.starts_with("/svg/") {
        (
            "200 OK",
            with_type("image/svg+xml"),
            b"<svg></svg>".to_vec(),
        )
    } else if path.starts_with("/400/") {
        ("400 Bad Request", plain, PARSE_ERROR.as_bytes().to_vec())
    } else if path.starts_with("/204/") {
        ("204 No Content", String::new(), Vec::new())
    } else if path.starts_with("/plain-no-charset/") {
        (
            "400 Bad Request",
            with_type("text/plain"),
            ACCENTS.as_bytes().to_vec(),
        )
    } else if path.starts_with("/svg-no-charset/") {
        (
            "400 Bad Request",
            with_type("image/svg+xml"),
            ACCENTS.as_bytes().to_vec(),
        )
    } else if path.starts_with("/json-no-charset/") {
        let body = format!("{{\"error\": \"{ACCENTS}\"}}");
        (
            "400 Bad Request",
            with_type("application/json"),
            body.into_bytes(),
        )
    } else if path.starts_with("/latin1-declared/") {
        (
            "400 Bad Request",
            with_type("text/plain; charset=iso-8859-1"),
            b"Parse error: \xe9".to_vec(),
        )
    } else if path.starts_with("/gzip/") {
        (
            "400 Bad Request",
            plain + "Content-Encoding: gzip\r\n",
            GZIP_PARSE_ERROR.to_vec(),
        )
    } else if path.starts_with("/redirect/") {
        (
            "302 Found",
            "Location: /svg/after-redirect\r\n".to_string(),
            Vec::new(),
        )
    } else if path.starts_with("/loop/") {
        (
            "302 Found",
            "Location: /loop/again\r\n".to_string(),
            Vec::new(),
        )
    } else if path.starts_with("/to-https/") {
        (
            "302 Found",
            "Location: https://127.0.0.1:1/x\r\n".to_string(),
            Vec::new(),
        )
    } else {
        ("404 Not Found", plain, b"Not Found".to_vec())
    }
}

/// A listener of one test: it keeps the head (request line and headers) of each request it gets.
struct Server {
    base: String,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
        let base = format!(
            "http://{}",
            listener
                .local_addr()
                .expect("a bound listener has an address")
        );
        let heads = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&heads);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                answer(stream, &seen);
            }
        });
        Server { base, heads }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// The paths of the requests seen since the last call.
    fn take_paths(&self) -> Vec<String> {
        let heads = std::mem::take(&mut *self.heads.lock().expect("the listener does not panic"));
        heads
            .iter()
            .map(|h| h.split_whitespace().nth(1).unwrap_or_default().to_string())
            .collect()
    }
}

fn answer(mut stream: TcpStream, seen: &Mutex<Vec<String>>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    seen.lock().expect("the listener does not panic").push(head);
    if path.starts_with("/drop/") {
        return; // hang up without an answer
    }
    let (status, headers, body) = route(&path);
    let length = if status.starts_with("204") {
        String::new()
    } else {
        format!("Content-Length: {}\r\n", body.len())
    };
    let reply = format!("HTTP/1.1 {status}\r\n{headers}{length}Connection: close\r\n\r\n");
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.write_all(&body);
}

fn ok(result: Result<Response, RequestError>) -> Response {
    result.unwrap_or_else(|e| panic!("{}: {e}", e.class_name()))
}

#[test]
fn get_reads_status_and_body() {
    let server = Server::start();
    let http = ReqwestTransport::without_proxies();
    let r = ok(http.get(&server.url(&format!("/svg/{DIAGRAM}"))));
    assert_eq!(
        (r.status_code, r.encoding.as_deref(), r.text().as_str()),
        (Some(200), None, "<svg></svg>")
    );
    assert_eq!(r.content.as_deref(), Some(&b"<svg></svg>"[..]));
    let r = ok(http.get(&server.url("/400/x")));
    assert_eq!(
        (r.status_code, r.encoding.as_deref(), r.text().as_str()),
        (Some(400), Some("utf-8"), PARSE_ERROR)
    );
    let r = ok(http.get(&server.url("/nowhere/x")));
    assert_eq!((r.status_code, r.text().as_str()), (Some(404), "Not Found"));
    let r = ok(http.get(&server.url("/204/x")));
    assert_eq!(
        (r.status_code, r.content.clone(), r.encoding.clone()),
        (Some(204), Some(Vec::new()), None)
    );
    assert_eq!(r.text(), "");
    server.take_paths();
    let query = format!("/svg/{DIAGRAM}?width=300&scale=2.0");
    ok(http.get(&server.url(&query)));
    ok(http.get(&server.url("/svg/ab-cd_ef==")));
    assert_eq!(
        server.take_paths(),
        vec![query, "/svg/ab-cd_ef==".to_string()]
    );
}

#[test]
fn wire_request_line_and_headers() {
    let server = Server::start();
    ok(ReqwestTransport::without_proxies().get(&server.url(&format!("/svg/{DIAGRAM}"))));
    let heads = server
        .heads
        .lock()
        .expect("the listener does not panic")
        .clone();
    assert_eq!(heads.len(), 1);
    let mut lines = heads[0].split("\r\n").filter(|l| !l.is_empty());
    assert_eq!(
        lines.next(),
        Some(format!("GET /svg/{DIAGRAM} HTTP/1.1").as_str())
    );
    let mut headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    headers.sort();
    let host = server.base.trim_start_matches("http://").to_string();
    let expected: Vec<(String, String)> = [
        ("accept", "*/*"),
        ("accept-encoding", "gzip, deflate, br, zstd"),
        ("connection", "keep-alive"),
        ("host", host.as_str()),
        ("user-agent", "python-requests/2.33.0"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(headers, expected);
}

#[test]
fn leading_slashes_are_folded() {
    let server = Server::start();
    let http = ReqwestTransport::without_proxies();
    for path in [
        "//svg/x==",
        "///svg/x==",
        "//svg/x?a=//b",
        "/mermaid//svg/x",
    ] {
        let _ = ok(http.get(&format!("{}{path}", server.base)));
    }
    assert_eq!(
        server.take_paths(),
        vec!["/svg/x==", "/svg/x==", "/svg/x?a=//b", "/mermaid//svg/x"]
    );
}

#[test]
fn text_encoding_over_the_wire() {
    let server = Server::start();
    let http = ReqwestTransport::without_proxies();
    let r = ok(http.get(&server.url("/plain-no-charset/x")));
    assert_eq!(r.encoding.as_deref(), Some("ISO-8859-1"));
    assert_eq!(r.text(), crate::py::text::decode_latin1(ACCENTS.as_bytes()));
    assert_eq!(
        r.text(),
        "Parse error: n\u{c5}\u{93}ud \u{c2}\u{ab}\u{c3}\u{a9}\u{c2}\u{bb} \u{e2}\u{86}\u{92} \u{e6}\u{97}\u{a5}\u{e6}\u{9c}\u{ac}\u{e8}\u{aa}\u{9e}"
    );
    let r = ok(http.get(&server.url("/svg-no-charset/x")));
    assert_eq!((r.encoding.as_deref(), r.text().as_str()), (None, ACCENTS));
    let r = ok(http.get(&server.url("/json-no-charset/x")));
    assert_eq!(r.encoding.as_deref(), Some("utf-8"));
    assert_eq!(r.text(), format!("{{\"error\": \"{ACCENTS}\"}}"));
    let r = ok(http.get(&server.url("/latin1-declared/x")));
    assert_eq!(
        (r.encoding.as_deref(), r.text().as_str()),
        (Some("iso-8859-1"), "Parse error: é")
    );
}

#[test]
fn gzip_body_is_unpacked() {
    let server = Server::start();
    let r = ok(ReqwestTransport::without_proxies().get(&server.url("/gzip/x")));
    assert_eq!(r.status_code, Some(400));
    assert_eq!(r.content.as_deref(), Some(PARSE_ERROR.as_bytes()));
    assert_eq!(r.text(), PARSE_ERROR);
}

#[test]
fn redirects_are_followed_up_to_30() {
    let server = Server::start();
    let http = ReqwestTransport::without_proxies();
    let r = ok(http.get(&server.url("/redirect/x")));
    assert_eq!(
        (r.status_code, r.text().as_str()),
        (Some(200), "<svg></svg>")
    );
    assert_eq!(
        server.take_paths(),
        vec!["/redirect/x", "/svg/after-redirect"]
    );
    let e = http.get(&server.url("/loop/x"));
    assert_eq!(
        e,
        Err(RequestError::TooManyRedirects(
            "Exceeded 30 redirects.".to_string()
        ))
    );
    assert_eq!(server.take_paths().len(), 31);
}

#[test]
fn dropped_connection_is_one_request() {
    let server = Server::start();
    let e = ReqwestTransport::without_proxies().get(&server.url("/drop/x"));
    assert_eq!(
        e,
        Err(RequestError::Connection(
            "('Connection aborted.', RemoteDisconnected('Remote end closed connection without response'))".to_string()
        ))
    );
    assert_eq!(server.take_paths(), vec!["/drop/x"]);
}

#[test]
fn refused_connection_text() {
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("a free port on 127.0.0.1")
        .port();
    let e =
        ReqwestTransport::without_proxies().get(&format!("http://127.0.0.1:{port}/svg/{DIAGRAM}"));
    let expected = format!(
        "HTTPConnectionPool(host='127.0.0.1', port={port}): Max retries exceeded with url: /svg/{DIAGRAM} (Caused by NewConnectionError(\"HTTPConnection(host='127.0.0.1', port={port}): Failed to establish a new connection: [Errno 111] Connection refused\"))"
    );
    assert_eq!(e, Err(RequestError::Connection(expected)));
}

#[test]
fn ca_bundle_from_environment() {
    let _env = crate::py::env::isolate();
    let missing = "/nonexistent-codewiki-test/ca-bundle.pem";
    crate::py::env::set("REQUESTS_CA_BUNDLE", missing);
    crate::py::env::remove("CURL_CA_BUNDLE");
    let invalid = |path: &str| {
        Err(RequestError::Other {
            class: "OSError".to_string(),
            message: format!(
                "Could not find a suitable TLS CA certificate bundle, invalid path: {path}"
            ),
        })
    };
    let server = Server::start();
    let http = ReqwestTransport::without_proxies();
    assert_eq!(http.get("https://127.0.0.1:1/svg/x"), invalid(missing));
    assert_eq!(ok(http.get(&server.url("/svg/x"))).status_code, Some(200));
    assert_eq!(http.get(&server.url("/to-https/x")), invalid(missing));
    let e = http
        .get("https://127.0.0.1:1/svg/x")
        .err()
        .expect("an error");
    assert_eq!(e.class_name(), "OSError");

    // An empty REQUESTS_CA_BUNDLE falls through to CURL_CA_BUNDLE (`a or b`).
    crate::py::env::set("REQUESTS_CA_BUNDLE", "");
    let other = "/nonexistent-codewiki-test/curl-bundle.pem";
    crate::py::env::set("CURL_CA_BUNDLE", other);
    assert_eq!(
        ReqwestTransport::without_proxies().get("https://127.0.0.1:1/svg/x"),
        invalid(other)
    );
}

#[test]
fn new_is_safe_inside_async_code() {
    let server = Server::start();
    let url = server.url("/svg/x");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime");
    let status = runtime.block_on(async {
        let transport = ReqwestTransport::without_proxies();
        let status = std::thread::scope(|s| {
            s.spawn(|| transport.get(&url).map(|r| r.status_code))
                .join()
                .expect("the get does not panic")
        });
        drop(transport);
        status
    });
    assert_eq!(status, Ok(Some(200)));
    let _ = ReqwestTransport::new();
    let _ = format!("{:?}", ReqwestTransport::default());
}
