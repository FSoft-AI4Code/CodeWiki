//! Probe tests of the facade `codewiki::deps::requests` (the Python library `requests` 2.33.0).
//!
//! One test per probe recorded on the Python package `requests`. Each test runs the probe's cases through the
//! facade's public API and prints each as the probe does: `<name> <json.dumps(value, sort_keys=True)>`,
//! one line per case. The lines are compared with the recorded output (`recorded.json`), line by line.
//!
//! No network: probe 03 talks to a server of this file on 127.0.0.1 (the facade's
//! `ReqwestTransport::without_proxies()`); probe 02's URLs fail before any connection, or go to a closed
//! port on 127.0.0.1.
//!
//! What the facade cannot show is left out of the recorded side, and only that (`project_*`). The
//! contract says: "Nothing else of `requests` is here: no `post`, no `Session`, no params or headers
//! arguments, no `Response.ok` / `reason` / `headers` / `url` / `history` / `json()`." So these fields
//! are left out: `ok`, `bool`, `reason`, `url`, `headers`, `content_type` (a header), `history`,
//! `apparent_encoding` (charset_normalizer's guess; the facade has no such item), `_content_consumed`,
//! `repr`, `request`, `response` of an error, and the classes the facade has no value for (HTTPError,
//! Timeout, ConnectTimeout, ReadTimeout, SSLError, ProxyError; a TLS or proxy failure is a `Connection`).
//! A dropped item keeps its line: the value is then the word `NOT_IN_FACADE` on both sides.
//! The class tree of the errors (`class`) is the library's, written here: the facade gives the class name.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use codewiki::deps::requests::{
    FnTransport, RequestError, ReqwestTransport, Response, Transport, DEFAULT_REDIRECT_LIMIT,
    DEFAULT_USER_AGENT,
};
use codewiki::py::exceptions::PyException;
use codewiki::py::json::{dumps, loads, DumpOptions};
use serde_json::{json, Map, Value};

type Dict = Map<String, Value>;

const NOT_IN_FACADE: &str = "NOT_IN_FACADE";

// =====================================================================================================
// Printing and comparing

#[derive(Default)]
struct Printed(Vec<String>);

impl Printed {
    /// `show(name, value)`: `print(name, json.dumps(value, sort_keys=True, ensure_ascii=True))`.
    fn show(&mut self, name: &str, value: &Value) {
        self.0.push(format!(
            "{name} {}",
            dumps(value, &DumpOptions::default().sorted())
        ));
    }
}

/// `<name> <json>`: the name is all before the first space that starts a JSON value.
fn split_line(line: &str) -> (String, Value) {
    for (i, _) in line.match_indices(' ') {
        if let Ok(v) = loads(&line[i + 1..]) {
            return (line[..i].to_string(), v);
        }
    }
    panic!("not `<name> <json>`: {line}");
}

/// Compares line by line. Each recorded line is first checked to read back to itself; then both sides
/// are `project`ed and written again the probe's way.
fn compare(probe: &str, recorded: &str, printed: &Printed, project: fn(&str, &mut Value)) {
    let expected: Vec<&str> = recorded.lines().collect();
    let mut failures = Vec::new();
    if expected.len() != printed.0.len() {
        failures.push(format!(
            "{} lines recorded, {} printed",
            expected.len(),
            printed.0.len()
        ));
    }
    let opts = DumpOptions::default().sorted();
    for (i, line) in expected.iter().enumerate() {
        let (name, mut want) = split_line(line);
        assert_eq!(
            format!("{name} {}", dumps(&want, &opts)),
            *line,
            "{probe}: line {} does not read back",
            i + 1
        );
        project(&name, &mut want);
        let want = format!("{name} {}", dumps(&want, &opts));
        let got = match printed.0.get(i) {
            None => "(nothing printed)".to_string(),
            Some(got_line) => {
                let (got_name, mut got) = split_line(got_line);
                project(&got_name, &mut got);
                format!("{got_name} {}", dumps(&got, &opts))
            }
        };
        if want != got {
            failures.push(format!(
                "line {}:\n  expected: {want}\n  actual:   {got}",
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

/// Sets the given keys of an object to `NOT_IN_FACADE` (when there).
fn not_in_facade(v: &mut Value, keys: &[&str]) {
    if let Value::Object(m) = v {
        for k in keys {
            if let Some(x) = m.get_mut(*k) {
                *x = json!(NOT_IN_FACADE);
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// `type(e).__mro__` as `module.name`, of the classes of `requests.exceptions` the facade has.
fn chain(class: &str) -> Vec<String> {
    let mut out = vec![format!("requests.exceptions.{class}")];
    let parents: &[&str] = match class {
        "RequestException" => &[],
        "ConnectionError" | "TooManyRedirects" => &["requests.exceptions.RequestException"],
        "MissingSchema" | "InvalidSchema" | "InvalidURL" => {
            &["requests.exceptions.RequestException"]
        }
        other => panic!("no class tree written for {other}"),
    };
    out.extend(parents.iter().map(|s| s.to_string()));
    out.push("builtins.OSError".into());
    if matches!(class, "MissingSchema" | "InvalidSchema" | "InvalidURL") {
        out.push("builtins.ValueError".into());
    }
    out.extend([
        "builtins.Exception".into(),
        "builtins.BaseException".into(),
        "builtins.object".into(),
    ]);
    out
}

// =====================================================================================================
// 01_response_object.py

const RECORDED_01: &str = r###"fresh {"apparent_encoding": null, "content_len": null, "encoding": null, "headers": {}, "history": [], "ok": null, "reason": null, "status_code": null, "status_is_int": false, "text": "", "text_500_len": 0, "text_len": 0, "url": null}
fresh._content null
fresh._content_consumed true
400_parse_error {"apparent_encoding": "ascii", "content_len": 61, "encoding": null, "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text": "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'", "text_500_len": 61, "text_len": 61, "url": null}
503_parse_error {"apparent_encoding": "ascii", "content_len": 61, "encoding": null, "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 503, "status_is_int": true, "text": "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'", "text_500_len": 61, "text_len": 61, "url": null}
429_too_many {"apparent_encoding": "ascii", "content_len": 17, "encoding": null, "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 429, "status_is_int": true, "text": "Too many requests", "text_500_len": 17, "text_len": 17, "url": null}
400_bad_parameters {"apparent_encoding": "ascii", "content_len": 14, "encoding": null, "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text": "Bad parameters", "text_500_len": 14, "text_len": 14, "url": null}
200_svg {"apparent_encoding": "ascii", "content_len": 11, "encoding": null, "headers": {}, "history": [], "ok": true, "reason": null, "status_code": 200, "status_is_int": true, "text": "<svg></svg>", "text_500_len": 11, "text_len": 11, "url": null}
400_long_parse_error {"apparent_encoding": "ascii", "content_len": 831, "encoding": null, "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text_500_len": 500, "text_500_tail": "ted token, expected token, expected toke", "text_head": "Parse error on line 2: expected token, expected token, expec", "text_len": 831, "text_tail": "expected token, expected token, got 'PS'", "url": null}
empty_body {"apparent_encoding": null, "content_hex": "", "content_len": 0, "encoding": null, "headers": {}, "history": [], "ok": true, "reason": null, "status_code": 200, "status_is_int": true, "text": "", "text_500_len": 0, "text_len": 0, "url": null}
utf8_body_no_encoding {"apparent_encoding": "utf-8", "content_hex": "5061727365206572726f723a206ec593756420c2abc3a9c2bb20e2869220e697a5e69cace8aa9e20e381aee38386e382ade382b9e38388", "content_len": 55, "encoding": null, "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text": "Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e \u306e\u30c6\u30ad\u30b9\u30c8", "text_500_len": 33, "text_len": 33, "url": null}
utf8_body_declared_utf8 {"apparent_encoding": "utf-8", "content_hex": "5061727365206572726f723a206ec593756420c2abc3a9c2bb20e2869220e697a5e69cace8aa9e", "content_len": 39, "encoding": "utf-8", "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text": "Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e", "text_500_len": 27, "text_len": 27, "url": null}
utf8_body_declared_latin1 {"apparent_encoding": "utf-8", "content_hex": "5061727365206572726f723a20c3a9", "content_len": 15, "encoding": "ISO-8859-1", "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text": "Parse error: \u00c3\u00a9", "text_500_len": 15, "text_len": 15, "url": null}
bad_utf8_declared_utf8 {"apparent_encoding": "cp1006", "content_hex": "5061727365206572726f7220fffe20656e64", "content_len": 18, "encoding": "utf-8", "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text": "Parse error \ufffd\ufffd end", "text_500_len": 18, "text_len": 18, "url": null}
unknown_encoding_name {"apparent_encoding": "ascii", "content_hex": "5061727365206572726f7220706c61696e", "content_len": 17, "encoding": "no-such-codec", "headers": {}, "history": [], "ok": false, "reason": null, "status_code": 400, "status_is_int": true, "text": "Parse error plain", "text_500_len": 17, "text_len": 17, "url": null}
unset_status {"is_int": false, "status_code": null, "text": "body"}
ok_200 {"bool": true, "ok": true, "reason": null}
ok_204 {"bool": true, "ok": true, "reason": null}
ok_299 {"bool": true, "ok": true, "reason": null}
ok_301 {"bool": true, "ok": true, "reason": null}
ok_399 {"bool": true, "ok": true, "reason": null}
ok_400 {"bool": false, "ok": false, "reason": null}
ok_422 {"bool": false, "ok": false, "reason": null}
ok_429 {"bool": false, "ok": false, "reason": null}
ok_500 {"bool": false, "ok": false, "reason": null}
ok_503 {"bool": false, "ok": false, "reason": null}"###;

const PARSE_ERROR: &str = "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'";

fn project_01(name: &str, v: &mut Value) {
    not_in_facade(
        v,
        &[
            "ok",
            "bool",
            "reason",
            "url",
            "headers",
            "history",
            "apparent_encoding",
        ],
    );
    if name == "fresh._content_consumed" {
        *v = json!(NOT_IN_FACADE);
    }
}

fn describe(r: &Response, hex_body: bool) -> Value {
    let text = r.text();
    let chars: Vec<char> = text.chars().collect();
    let cut = |from: usize, to: usize| -> String {
        chars[from.min(chars.len())..to.min(chars.len())]
            .iter()
            .collect()
    };
    let mut out = Dict::new();
    out.insert("status_code".into(), json!(r.status_code));
    out.insert("status_is_int".into(), json!(r.status_code.is_some()));
    out.insert(
        "content_len".into(),
        json!(r.content.as_ref().map(Vec::len)),
    );
    out.insert("encoding".into(), json!(r.encoding));
    out.insert("text_len".into(), json!(chars.len()));
    out.insert("text_500_len".into(), json!(chars.len().min(500)));
    // ok, apparent_encoding, reason, url, headers, history: not in the facade (`project_01`)
    for k in [
        "ok",
        "apparent_encoding",
        "reason",
        "url",
        "headers",
        "history",
    ] {
        out.insert(k.into(), json!(NOT_IN_FACADE));
    }
    if chars.len() <= 200 {
        out.insert("text".into(), json!(text));
    } else {
        out.insert("text_head".into(), json!(cut(0, 60)));
        out.insert(
            "text_tail".into(),
            json!(cut(chars.len() - 40, chars.len())),
        );
        let first500 = chars.len().min(500);
        out.insert("text_500_tail".into(), json!(cut(first500 - 40, first500)));
    }
    if hex_body {
        out.insert(
            "content_hex".into(),
            json!(hex(r.content.as_deref().unwrap_or_default())),
        );
    }
    Value::Object(out)
}

fn response(code: Option<u16>, body: &[u8], encoding: Option<&str>) -> Response {
    Response {
        status_code: code,
        content: Some(body.to_vec()),
        encoding: encoding.map(str::to_string),
    }
}

#[test]
fn response_object() {
    let mut p = Printed::default();
    let long = format!(
        "Parse error on line 2: {}got 'PS'",
        "expected token, ".repeat(50)
    );
    // 1. A fresh Response: nothing set yet.
    let fresh = Response::default();
    p.show("fresh", &describe(&fresh, false));
    p.show(
        "fresh._content",
        &json!(fresh.content.as_ref().map(|c| hex(c))),
    );
    p.show("fresh._content_consumed", &json!(NOT_IN_FACADE));
    // 2. The cases of test_remote_adapter_classifies_http_responses and its neighbours.
    let cases: Vec<(&str, u16, Vec<u8>)> = vec![
        ("400_parse_error", 400, PARSE_ERROR.as_bytes().to_vec()),
        ("503_parse_error", 503, PARSE_ERROR.as_bytes().to_vec()),
        ("429_too_many", 429, b"Too many requests".to_vec()),
        ("400_bad_parameters", 400, b"Bad parameters".to_vec()),
        ("200_svg", 200, b"<svg></svg>".to_vec()),
        ("400_long_parse_error", 400, long.as_bytes().to_vec()),
    ];
    for (name, code, body) in &cases {
        p.show(name, &describe(&response(Some(*code), body, None), false));
    }
    // 3. Edge bodies: empty, non-ASCII, bytes that are not UTF-8, a declared encoding.
    let edges: Vec<(&str, u16, Vec<u8>, Option<&str>)> = vec![
        ("empty_body", 200, b"".to_vec(), None),
        (
            "utf8_body_no_encoding",
            400,
            "Parse error: nœud «é» → 日本語 のテキスト"
                .as_bytes()
                .to_vec(),
            None,
        ),
        (
            "utf8_body_declared_utf8",
            400,
            "Parse error: nœud «é» → 日本語".as_bytes().to_vec(),
            Some("utf-8"),
        ),
        (
            "utf8_body_declared_latin1",
            400,
            "Parse error: é".as_bytes().to_vec(),
            Some("ISO-8859-1"),
        ),
        (
            "bad_utf8_declared_utf8",
            400,
            b"Parse error \xff\xfe end".to_vec(),
            Some("utf-8"),
        ),
        (
            "unknown_encoding_name",
            400,
            b"Parse error plain".to_vec(),
            Some("no-such-codec"),
        ),
    ];
    for (name, code, body, enc) in &edges {
        p.show(name, &describe(&response(Some(*code), body, *enc), true));
    }
    // 4. status_code left unset.
    let unset = response(None, b"body", None);
    p.show("unset_status", &json!({"status_code": unset.status_code, "is_int": unset.status_code.is_some(), "text": unset.text()}));
    // 5. Which codes count as success: Response.ok and bool(r) are not in the facade.
    for code in [200u16, 204, 299, 301, 399, 400, 422, 429, 500, 503] {
        let _r = response(Some(code), b"", None);
        p.show(
            &format!("ok_{code}"),
            &json!({"ok": NOT_IN_FACADE, "bool": NOT_IN_FACADE, "reason": NOT_IN_FACADE}),
        );
    }
    compare("01_response_object", RECORDED_01, &p, project_01);
}

// =====================================================================================================
// 02_errors.py

const RECORDED_02: &str = r###"raised {"args": ["offline"], "class": ["requests.exceptions.ConnectionError", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"], "is_builtin_connection_error": false, "is_os_error": true, "is_request_exception": true, "repr": "ConnectionError('offline')", "request": null, "response": null, "str": "offline"}
class RequestException ["requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class ConnectionError ["requests.exceptions.ConnectionError", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class HTTPError ["requests.exceptions.HTTPError", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class Timeout ["requests.exceptions.Timeout", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class ConnectTimeout ["requests.exceptions.ConnectTimeout", "requests.exceptions.ConnectionError", "requests.exceptions.Timeout", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class ReadTimeout ["requests.exceptions.ReadTimeout", "requests.exceptions.Timeout", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class SSLError ["requests.exceptions.SSLError", "requests.exceptions.ConnectionError", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class ProxyError ["requests.exceptions.ProxyError", "requests.exceptions.ConnectionError", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class TooManyRedirects ["requests.exceptions.TooManyRedirects", "requests.exceptions.RequestException", "builtins.OSError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class MissingSchema ["requests.exceptions.MissingSchema", "requests.exceptions.RequestException", "builtins.OSError", "builtins.ValueError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class InvalidSchema ["requests.exceptions.InvalidSchema", "requests.exceptions.RequestException", "builtins.OSError", "builtins.ValueError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
class InvalidURL ["requests.exceptions.InvalidURL", "requests.exceptions.RequestException", "builtins.OSError", "builtins.ValueError", "builtins.Exception", "builtins.BaseException", "builtins.object"]
same_object true
no_message {"repr": "ConnectionError()", "str": ""}
two_args "[Errno offline] 7"
get no_scheme {"class": "MissingSchema", "is_connection_error": false, "is_request_exception": true, "str": "Invalid URL 'mermaid.ink/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==': No scheme supplied. Perhaps you meant https://mermaid.ink/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==?"}
get empty_server {"class": "MissingSchema", "is_connection_error": false, "is_request_exception": true, "str": "Invalid URL '/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==': No scheme supplied. Perhaps you meant https:///svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==?"}
get unknown_scheme {"class": "InvalidSchema", "is_connection_error": false, "is_request_exception": true, "str": "No connection adapters were found for 'ftp://mermaid.ink/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=='"}
get no_host {"class": "InvalidURL", "is_connection_error": false, "is_request_exception": true, "str": "Invalid URL 'http:///svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==': No host supplied"}
get bad_port {"class": "InvalidURL", "is_connection_error": false, "is_request_exception": true, "str": "Failed to parse: '127.0.0.1:notaport' is not a valid host or port"}
get refused {"class": ["requests.exceptions.ConnectionError", "requests.exceptions.RequestException", "builtins.OSError"], "is_connection_error": true, "str": "HTTPConnectionPool(host='127.0.0.1', port=<PORT>): Max retries exceeded with url: /svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ== (Caused by NewConnectionError(\"HTTPConnection(host='127.0.0.1', port=<PORT>): Failed to establish a new connection: [Errno 111] Connection refused\"))"}"###;

const DIAGRAM: &str = "Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==";

/// The classes of requests.exceptions with no value in the facade (see the top of the file).
const NO_SUCH_CLASS: [&str; 6] = [
    "HTTPError",
    "Timeout",
    "ConnectTimeout",
    "ReadTimeout",
    "SSLError",
    "ProxyError",
];

fn project_02(name: &str, v: &mut Value) {
    not_in_facade(v, &["repr", "request", "response"]);
    if let Some(class) = name.strip_prefix("class ") {
        if NO_SUCH_CLASS.contains(&class) {
            *v = json!(NOT_IN_FACADE);
        }
    }
    // `requests.ConnectionError is requests.exceptions.ConnectionError`: one Python object under two
    // names; `str(ConnectionError("offline", 7))`: an OSError of two args. The facade's errors hold one
    // message.
    if name == "same_object" || name == "two_args" {
        *v = json!(NOT_IN_FACADE);
    }
}

/// `show("get ..", ..)` of an error.
fn get_view(e: &RequestError) -> Value {
    json!({"class": e.class_name(), "str": e.to_string(), "is_connection_error": matches!(e, RequestError::Connection(_)),
           "is_request_exception": true})
}

#[test]
fn errors() {
    let mut p = Printed::default();
    // 1. The error the test raises: `raise requests.ConnectionError("offline")`.
    let transport = FnTransport(|_url: &str| -> Result<Response, RequestError> {
        Err(RequestError::Connection("offline".into()))
    });
    let e = transport.get("https://mermaid.ink/svg/x").unwrap_err();
    let class = e.class_name().to_string();
    let mro = chain(&class);
    p.show(
        "raised",
        &json!({"str": e.to_string(), "repr": NOT_IN_FACADE, "args": [e.message()], "class": mro,
        "is_request_exception": mro.contains(&"requests.exceptions.RequestException".to_string()),
        "is_os_error": mro.contains(&"builtins.OSError".to_string()),
        "is_builtin_connection_error": mro.contains(&"builtins.ConnectionError".to_string()),
        "request": NOT_IN_FACADE, "response": NOT_IN_FACADE}),
    );
    // 2. Its place among the errors of requests: the class of each value of the facade.
    let values: HashMap<&str, RequestError> = [
        (
            "RequestException",
            RequestError::Other {
                class: "RequestException".into(),
                message: "x".into(),
            },
        ),
        ("ConnectionError", RequestError::Connection("x".into())),
        (
            "TooManyRedirects",
            RequestError::TooManyRedirects("x".into()),
        ),
        ("MissingSchema", RequestError::MissingSchema("x".into())),
        ("InvalidSchema", RequestError::InvalidSchema("x".into())),
        ("InvalidURL", RequestError::InvalidUrl("x".into())),
    ]
    .into_iter()
    .collect();
    for name in [
        "RequestException",
        "ConnectionError",
        "HTTPError",
        "Timeout",
        "ConnectTimeout",
        "ReadTimeout",
        "SSLError",
        "ProxyError",
        "TooManyRedirects",
        "MissingSchema",
        "InvalidSchema",
        "InvalidURL",
    ] {
        match values.get(name) {
            Some(e) => p.show(&format!("class {name}"), &json!(chain(e.class_name()))),
            None => p.show(&format!("class {name}"), &json!(NOT_IN_FACADE)),
        }
    }
    p.show("same_object", &json!(NOT_IN_FACADE));
    let empty = RequestError::Connection(String::new());
    p.show(
        "no_message",
        &json!({"str": empty.to_string(), "repr": NOT_IN_FACADE}),
    );
    p.show("two_args", &json!(NOT_IN_FACADE));
    // 3. URLs that never reach a server.
    for (label, server) in [
        ("no_scheme", "mermaid.ink"),
        ("empty_server", ""),
        ("unknown_scheme", "ftp://mermaid.ink"),
        ("no_host", "http://"),
        ("bad_port", "http://127.0.0.1:notaport"),
    ] {
        let got = ReqwestTransport::without_proxies().get(&format!("{server}/svg/{DIAGRAM}"));
        match got {
            Ok(_) => p.show(&format!("get {label}"), &json!("no error")),
            Err(e) => p.show(&format!("get {label}"), &get_view(&e)),
        }
    }
    // 4. Nothing listens: a real ConnectionError, port masked.
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    match ReqwestTransport::without_proxies().get(&format!("http://127.0.0.1:{port}/svg/{DIAGRAM}"))
    {
        Ok(_) => p.show("get refused", &json!("no error")),
        Err(e) => {
            let text = e
                .to_string()
                .replace(&format!(":{port}"), ":<PORT>")
                .replace(&format!("port={port}"), "port=<PORT>");
            p.show(
                "get refused",
                &json!({"class": chain(e.class_name())[..3], "str": text,
                "is_connection_error": matches!(e, RequestError::Connection(_))}),
            );
        }
    }
    compare("02_errors", RECORDED_02, &p, project_02);
}

// =====================================================================================================
// 03_get_local_server.py

const RECORDED_03: &str = r###"svg {"apparent_encoding": "ascii", "content_hex": "3c7376673e3c2f7376673e", "content_type": "image/svg+xml", "encoding": null, "history": [], "paths_seen": ["/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], "reason": "OK", "status_code": 200, "status_is_int": true, "text": "<svg></svg>", "url": "http://127.0.0.1:<PORT>/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="}
wire {"headers": [["accept", "*/*"], ["accept-encoding", "gzip, deflate, br, zstd"], ["connection", "keep-alive"], ["host", "127.0.0.1:<PORT>"], ["user-agent", "python-requests/2.33.0"]], "method": "GET", "path": "/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==", "version": "HTTP/1.1"}
img {"apparent_encoding": null, "content_hex": "ffd8ffe000104a46494600", "content_type": "image/jpeg", "encoding": null, "history": [], "paths_seen": ["/img/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], "reason": "OK", "status_code": 200, "status_is_int": true, "text": "\ufffd\ufffd\ufffd\ufffd\u0000\u0010JFIF\u0000", "url": "http://127.0.0.1:<PORT>/img/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="}
query {"apparent_encoding": "ascii", "content_hex": "3c7376673e3c2f7376673e", "content_type": "image/svg+xml", "encoding": null, "history": [], "paths_seen": ["/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==?width=300&scale=2.0"], "reason": "OK", "status_code": 200, "status_is_int": true, "text": "<svg></svg>", "url": "http://127.0.0.1:<PORT>/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==?width=300&scale=2.0"}
base64_chars {"apparent_encoding": "ascii", "content_hex": "3c7376673e3c2f7376673e", "content_type": "image/svg+xml", "encoding": null, "history": [], "paths_seen": ["/svg/ab-cd_ef=="], "reason": "OK", "status_code": 200, "status_is_int": true, "text": "<svg></svg>", "url": "http://127.0.0.1:<PORT>/svg/ab-cd_ef=="}
http_400 {"apparent_encoding": "ascii", "content_hex": "4572726f723a205061727365206572726f72206f6e206c696e6520323a206578706563746564204449414d4f4e445f53544f502c20676f742027505327", "content_type": "text/plain; charset=utf-8", "encoding": "utf-8", "history": [], "paths_seen": ["/400/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'", "url": "http://127.0.0.1:<PORT>/400/x"}
http_422 {"apparent_encoding": "ascii", "content_hex": "4572726f723a205061727365206572726f72206f6e206c696e6520323a206578706563746564204449414d4f4e445f53544f502c20676f742027505327", "content_type": "text/plain; charset=utf-8", "encoding": "utf-8", "history": [], "paths_seen": ["/422/x"], "reason": "Unprocessable Entity", "status_code": 422, "status_is_int": true, "text": "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'", "url": "http://127.0.0.1:<PORT>/422/x"}
http_429 {"apparent_encoding": "ascii", "content_hex": "546f6f206d616e79207265717565737473", "content_type": "text/plain; charset=utf-8", "encoding": "utf-8", "history": [], "paths_seen": ["/429/x"], "reason": "Too Many Requests", "status_code": 429, "status_is_int": true, "text": "Too many requests", "url": "http://127.0.0.1:<PORT>/429/x"}
http_503 {"apparent_encoding": "ascii", "content_hex": "3c68746d6c3e5365727669636520556e617661696c61626c653c2f68746d6c3e", "content_type": "text/html", "encoding": "ISO-8859-1", "history": [], "paths_seen": ["/503/x"], "reason": "Service Unavailable", "status_code": 503, "status_is_int": true, "text": "<html>Service Unavailable</html>", "url": "http://127.0.0.1:<PORT>/503/x"}
http_404 {"apparent_encoding": "ascii", "content_hex": "4e6f7420466f756e64", "content_type": "text/plain; charset=utf-8", "encoding": "utf-8", "history": [], "paths_seen": ["/nowhere/x"], "reason": "Not Found", "status_code": 404, "status_is_int": true, "text": "Not Found", "url": "http://127.0.0.1:<PORT>/nowhere/x"}
http_204 {"apparent_encoding": null, "content_hex": "", "content_type": null, "encoding": null, "history": [], "paths_seen": ["/204/x"], "reason": "No Content", "status_code": 204, "status_is_int": true, "text": "", "url": "http://127.0.0.1:<PORT>/204/x"}
text_utf8_declared {"apparent_encoding": "utf-8", "content_hex": "5061727365206572726f723a206ec593756420c2abc3a9c2bb20e2869220e697a5e69cace8aa9e", "content_type": "text/plain; charset=utf-8", "encoding": "utf-8", "history": [], "paths_seen": ["/plain-utf8-declared/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e", "url": "http://127.0.0.1:<PORT>/plain-utf8-declared/x"}
text_plain_no_charset {"apparent_encoding": "utf-8", "content_hex": "5061727365206572726f723a206ec593756420c2abc3a9c2bb20e2869220e697a5e69cace8aa9e", "content_type": "text/plain", "encoding": "ISO-8859-1", "history": [], "paths_seen": ["/plain-no-charset/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Parse error: n\u00c5\u0093ud \u00c2\u00ab\u00c3\u00a9\u00c2\u00bb \u00e2\u0086\u0092 \u00e6\u0097\u00a5\u00e6\u009c\u00ac\u00e8\u00aa\u009e", "url": "http://127.0.0.1:<PORT>/plain-no-charset/x"}
text_svg_no_charset {"apparent_encoding": "utf-8", "content_hex": "5061727365206572726f723a206ec593756420c2abc3a9c2bb20e2869220e697a5e69cace8aa9e", "content_type": "image/svg+xml", "encoding": null, "history": [], "paths_seen": ["/svg-no-charset/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e", "url": "http://127.0.0.1:<PORT>/svg-no-charset/x"}
text_json_no_charset {"apparent_encoding": "utf-8", "content_hex": "7b226572726f72223a20225061727365206572726f723a206ec593756420c2abc3a9c2bb20e2869220e697a5e69cace8aa9e227d", "content_type": "application/json", "encoding": "utf-8", "history": [], "paths_seen": ["/json-no-charset/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "{\"error\": \"Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e\"}", "url": "http://127.0.0.1:<PORT>/json-no-charset/x"}
text_no_content_type {"apparent_encoding": "utf-8", "content_hex": "5061727365206572726f723a206ec593756420c2abc3a9c2bb20e2869220e697a5e69cace8aa9e", "content_type": null, "encoding": null, "history": [], "paths_seen": ["/no-content-type/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e", "url": "http://127.0.0.1:<PORT>/no-content-type/x"}
text_latin1_declared {"apparent_encoding": "utf_16_be", "content_hex": "5061727365206572726f723a20e9", "content_type": "text/plain; charset=iso-8859-1", "encoding": "iso-8859-1", "history": [], "paths_seen": ["/latin1-declared/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Parse error: \u00e9", "url": "http://127.0.0.1:<PORT>/latin1-declared/x"}
gzip {"apparent_encoding": "ascii", "content_hex": "4572726f723a205061727365206572726f72206f6e206c696e6520323a206578706563746564204449414d4f4e445f53544f502c20676f742027505327", "content_type": "text/plain; charset=utf-8", "encoding": "utf-8", "history": [], "paths_seen": ["/gzip/x"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'", "url": "http://127.0.0.1:<PORT>/gzip/x"}
redirect {"apparent_encoding": "ascii", "content_hex": "3c7376673e3c2f7376673e", "content_type": "image/svg+xml", "encoding": null, "history": [302], "paths_seen": ["/redirect/x", "/svg/after-redirect"], "reason": "OK", "status_code": 200, "status_is_int": true, "text": "<svg></svg>", "url": "http://127.0.0.1:<PORT>/svg/after-redirect"}
redirect_to_error {"apparent_encoding": "ascii", "content_hex": "4572726f723a205061727365206572726f72206f6e206c696e6520323a206578706563746564204449414d4f4e445f53544f502c20676f742027505327", "content_type": "text/plain; charset=utf-8", "encoding": "utf-8", "history": [301], "paths_seen": ["/redirect-to-error/x", "/400/after-redirect"], "reason": "Bad Request", "status_code": 400, "status_is_int": true, "text": "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'", "url": "http://127.0.0.1:<PORT>/400/after-redirect"}
redirect_loop {"error": "TooManyRedirects", "is_connection_error": false, "requests_seen": 31, "str": "Exceeded 30 redirects."}
dropped {"error": "ConnectionError", "is_connection_error": true, "requests_seen": 1, "str": "('Connection aborted.', RemoteDisconnected('Remote end closed connection without response'))"}
defaults {"cert": null, "max_retries": 0, "proxies": {}, "stream": false, "timeout": null, "verify": true}
redirect_limit 30
default_headers [["Accept", "*/*"], ["Accept-Encoding", "gzip, deflate, br, zstd"], ["Connection", "keep-alive"], ["User-Agent", "python-requests/2.33.0"]]
version "2.33.0""###;

const ACCENTS: &str = "Parse error: nœud «é» → 日本語";
/// `gzip.compress(PARSE_ERROR.encode(), mtime=0)` (Python).
const PARSE_ERROR_GZIP: &str = "1f8b0800000000000203732d2aca2fb25208482c2a4e5548057114f2f3147232f352158cac14522b0a52934b5253145c3c1d7dfdfd5ce28343fc037414d2f34b14d40382d5010ee52fa43d000000";

fn project_03(name: &str, v: &mut Value) {
    not_in_facade(
        v,
        &[
            "reason",
            "url",
            "content_type",
            "apparent_encoding",
            "history",
        ],
    );
    if name == "defaults" {
        // `verify`, `cert`, `stream`, `timeout`, `proxies`: arguments of HTTPAdapter.send; the facade has
        // no such item (its promises: no time limit, certificates checked, no proxy with
        // `without_proxies()`). `max_retries` is what the server sees: one request for a dropped answer.
        not_in_facade(v, &["verify", "cert", "stream", "timeout", "proxies"]);
    }
    if name == "default_headers" {
        // `requests.utils.default_headers()` has no item in the facade; they are read from the wire,
        // where the letter case is reqwest's (contract: "Header order and letter case on the wire are
        // reqwest's (lower-case names)").
        if let Value::Array(pairs) = v {
            for pair in pairs.iter_mut() {
                if let Some(Value::String(k)) = pair.get_mut(0) {
                    *k = k.to_ascii_lowercase();
                }
            }
        }
    }
}

struct Seen {
    method: String,
    path: String,
    version: String,
    headers: Vec<(String, String)>,
}

struct Route {
    status: u16,
    ctype: Option<&'static str>,
    body: Vec<u8>,
    extra: Vec<(&'static str, &'static str)>,
}

fn routes() -> Vec<(&'static str, Route)> {
    let r = |status, ctype, body: Vec<u8>, extra: Vec<(&'static str, &'static str)>| Route {
        status,
        ctype,
        body,
        extra,
    };
    let accents_json = format!("{{\"error\": \"{ACCENTS}\"}}"); // json.dumps(.., ensure_ascii=False)
    vec![
        (
            "/svg/",
            r(200, Some("image/svg+xml"), b"<svg></svg>".to_vec(), vec![]),
        ),
        (
            "/img/",
            r(
                200,
                Some("image/jpeg"),
                b"\xff\xd8\xff\xe0\x00\x10JFIF\x00".to_vec(),
                vec![],
            ),
        ),
        (
            "/400/",
            r(
                400,
                Some("text/plain; charset=utf-8"),
                PARSE_ERROR.as_bytes().to_vec(),
                vec![],
            ),
        ),
        (
            "/422/",
            r(
                422,
                Some("text/plain; charset=utf-8"),
                PARSE_ERROR.as_bytes().to_vec(),
                vec![],
            ),
        ),
        (
            "/429/",
            r(
                429,
                Some("text/plain; charset=utf-8"),
                b"Too many requests".to_vec(),
                vec![],
            ),
        ),
        (
            "/503/",
            r(
                503,
                Some("text/html"),
                b"<html>Service Unavailable</html>".to_vec(),
                vec![],
            ),
        ),
        ("/204/", r(204, None, b"".to_vec(), vec![])),
        (
            "/plain-utf8-declared/",
            r(
                400,
                Some("text/plain; charset=utf-8"),
                ACCENTS.as_bytes().to_vec(),
                vec![],
            ),
        ),
        (
            "/plain-no-charset/",
            r(400, Some("text/plain"), ACCENTS.as_bytes().to_vec(), vec![]),
        ),
        (
            "/svg-no-charset/",
            r(
                400,
                Some("image/svg+xml"),
                ACCENTS.as_bytes().to_vec(),
                vec![],
            ),
        ),
        (
            "/json-no-charset/",
            r(
                400,
                Some("application/json"),
                accents_json.into_bytes(),
                vec![],
            ),
        ),
        (
            "/no-content-type/",
            r(400, None, ACCENTS.as_bytes().to_vec(), vec![]),
        ),
        (
            "/latin1-declared/",
            r(
                400,
                Some("text/plain; charset=iso-8859-1"),
                b"Parse error: \xe9".to_vec(),
                vec![],
            ),
        ),
        (
            "/gzip/",
            r(
                400,
                Some("text/plain; charset=utf-8"),
                unhex(PARSE_ERROR_GZIP),
                vec![("Content-Encoding", "gzip")],
            ),
        ),
        (
            "/redirect/",
            r(
                302,
                None,
                b"".to_vec(),
                vec![("Location", "/svg/after-redirect")],
            ),
        ),
        (
            "/redirect-to-error/",
            r(
                301,
                None,
                b"".to_vec(),
                vec![("Location", "/400/after-redirect")],
            ),
        ),
        (
            "/loop/",
            r(302, None, b"".to_vec(), vec![("Location", "/loop/again")]),
        ),
    ]
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        404 => "Not Found",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Answer",
    }
}

/// Reads one request head (a GET has no body). None: the client closed the connection.
fn read_head(conn: &mut TcpStream) -> Option<Seen> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(k) => data.extend_from_slice(&buf[..k]),
        }
    }
    let head = String::from_utf8_lossy(&data).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path, version) = (
        first.next()?.to_string(),
        first.next()?.to_string(),
        first.next()?.to_string(),
    );
    let headers = lines
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    Some(Seen {
        method,
        path,
        version,
        headers,
    })
}

/// The probe's server: one thread per connection; each connection may carry several requests.
fn start_server(seen: Arc<Mutex<Vec<Seen>>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let routes = routes();
                while let Some(request) = read_head(&mut conn) {
                    let path = request.path.clone();
                    seen.lock().unwrap().push(request);
                    if path.starts_with("/drop/") {
                        return; // the server hangs up without an answer
                    }
                    let not_found = Route {
                        status: 404,
                        ctype: Some("text/plain; charset=utf-8"),
                        body: b"Not Found".to_vec(),
                        extra: vec![],
                    };
                    let route = routes
                        .iter()
                        .find(|(prefix, _)| path.starts_with(prefix))
                        .map(|(_, r)| r)
                        .unwrap_or(&not_found);
                    let mut head =
                        format!("HTTP/1.1 {} {}\r\n", route.status, reason(route.status));
                    if let Some(ctype) = route.ctype {
                        head.push_str(&format!("Content-Type: {ctype}\r\n"));
                    }
                    for (k, v) in &route.extra {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    head.push_str(&format!("Content-Length: {}\r\n\r\n", route.body.len()));
                    let mut bytes = head.into_bytes();
                    bytes.extend_from_slice(&route.body);
                    if conn.write_all(&bytes).is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

#[test]
fn get_local_server() {
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    let port = start_server(seen.clone());
    let base = format!("http://127.0.0.1:{port}");
    let mask = |s: &str| {
        s.replace(&format!(":{port}"), ":<PORT>")
            .replace(&format!("port={port}"), "port=<PORT>")
    };
    let mut p = Printed::default();

    let get = |p: &mut Printed, label: &str, path: &str| -> Result<Response, RequestError> {
        seen.lock().unwrap().clear();
        let got = ReqwestTransport::without_proxies().get(&format!("{base}{path}"));
        let paths: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.path.clone())
            .collect();
        match &got {
            Err(e) => p.show(label, &json!({"error": e.class_name(), "str": mask(&e.to_string()),
                "is_connection_error": matches!(e, RequestError::Connection(_)), "requests_seen": paths.len()})),
            Ok(r) => p.show(label, &json!({"status_code": r.status_code, "status_is_int": r.status_code.is_some(),
                "reason": NOT_IN_FACADE, "url": NOT_IN_FACADE, "content_hex": hex(r.content.as_deref().unwrap_or_default()),
                "content_type": NOT_IN_FACADE, "encoding": r.encoding, "apparent_encoding": NOT_IN_FACADE, "text": r.text(),
                "history": NOT_IN_FACADE, "paths_seen": paths})),
        }
        got
    };

    // 1. The two calls of mermaid-py, and what the server saw of the first.
    get(&mut p, "svg", &format!("/svg/{DIAGRAM}")).ok();
    {
        let s = seen.lock().unwrap();
        let first = &s[0];
        let mut headers: Vec<(String, String)> = first.headers.clone();
        headers.sort();
        p.show(
            "wire",
            &json!({"method": first.method, "path": first.path, "version": first.version,
            "headers": headers.iter().map(|(k, v)| json!([k, mask(v)])).collect::<Vec<_>>()}),
        );
    }
    get(&mut p, "img", &format!("/img/{DIAGRAM}")).ok();
    // 2. The path goes out as given.
    get(
        &mut p,
        "query",
        &format!("/svg/{DIAGRAM}?width=300&scale=2.0"),
    )
    .ok();
    get(&mut p, "base64_chars", "/svg/ab-cd_ef==").ok();
    // 3. Error answers: no error, the caller reads status_code and text.
    for (label, path) in [
        ("http_400", "/400/x"),
        ("http_422", "/422/x"),
        ("http_429", "/429/x"),
        ("http_503", "/503/x"),
        ("http_404", "/nowhere/x"),
        ("http_204", "/204/x"),
    ] {
        get(&mut p, label, path).ok();
    }
    // 4. How `text` picks its encoding.
    for (label, path) in [
        ("text_utf8_declared", "/plain-utf8-declared/x"),
        ("text_plain_no_charset", "/plain-no-charset/x"),
        ("text_svg_no_charset", "/svg-no-charset/x"),
        ("text_json_no_charset", "/json-no-charset/x"),
        ("text_no_content_type", "/no-content-type/x"),
        ("text_latin1_declared", "/latin1-declared/x"),
    ] {
        get(&mut p, label, path).ok();
    }
    // 5. A gzip body is unpacked; redirects are followed up to 30.
    get(&mut p, "gzip", "/gzip/x").ok();
    get(&mut p, "redirect", "/redirect/x").ok();
    get(&mut p, "redirect_to_error", "/redirect-to-error/x").ok();
    get(&mut p, "redirect_loop", "/loop/x").ok();
    // 6. The server hangs up without an answer: a ConnectionError, after one try.
    get(&mut p, "dropped", "/drop/x").ok();
    let dropped_requests = seen.lock().unwrap().len();
    // 7. The defaults of `requests.get(url)`.
    seen.lock().unwrap().clear();
    ReqwestTransport::without_proxies()
        .get(&format!("{base}/svg/{DIAGRAM}"))
        .unwrap();
    let sent_headers = seen.lock().unwrap()[0].headers.clone();
    p.show("defaults", &json!({"cert": NOT_IN_FACADE, "max_retries": dropped_requests as i64 - 1, "proxies": NOT_IN_FACADE,
        "stream": NOT_IN_FACADE, "timeout": NOT_IN_FACADE, "verify": NOT_IN_FACADE}));
    p.show("redirect_limit", &json!(DEFAULT_REDIRECT_LIMIT));
    let mut defaults: Vec<(String, String)> = sent_headers
        .into_iter()
        .filter(|(k, _)| k != "host")
        .collect();
    defaults.sort();
    p.show(
        "default_headers",
        &json!(defaults
            .iter()
            .map(|(k, v)| json!([k, v]))
            .collect::<Vec<_>>()),
    );
    p.show(
        "version",
        &json!(DEFAULT_USER_AGENT
            .strip_prefix("python-requests/")
            .unwrap_or(DEFAULT_USER_AGENT)),
    );
    compare("03_get_local_server", RECORDED_03, &p, project_03);
}
