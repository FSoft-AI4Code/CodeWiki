//! The real HTTP transport of the litellm facade (reqwest, blocking) and `TransportOptions::from_env`.
//! The ONLY file of the facade that names `reqwest` and `webpki_root_certs`.
//!
//! litellm sends through one httpx client: HTTP/1.1, every timeout `REQUEST_TIMEOUT` (600 s when unset),
//! up to 20 redirects, no retry, certifi's roots (or `SSL_VERIFY`'s bundle), `SSL_CERTIFICATE` as client
//! certificate, the proxy variables honoured. The client here is built the same way, once, by the caller.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::{
    HttpRequest, HttpResponse, SendError, SslVerify, Transport, TransportOptions,
    DEFAULT_TIMEOUT_SECONDS, USER_AGENT,
};

impl TransportOptions {
    /// From REQUEST_TIMEOUT, SSL_VERIFY and SSL_CERTIFICATE of `env`; `proxies` true.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> TransportOptions {
        let timeout_seconds = env("REQUEST_TIMEOUT")
            .and_then(|text| python_float(&text))
            .unwrap_or(DEFAULT_TIMEOUT_SECONDS);
        TransportOptions {
            timeout_seconds,
            ssl_verify: ssl_verify_of(env("SSL_VERIFY")),
            client_certificate: env("SSL_CERTIFICATE")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            proxies: true,
        }
    }
}

/// litellm's `get_ssl_verify`: a value that names an existing path is a CA bundle; else "true" / "false"
/// (stripped, any case); anything else verifies as usual.
fn ssl_verify_of(value: Option<String>) -> SslVerify {
    let Some(value) = value else {
        return SslVerify::Default;
    };
    if !value.is_empty() && crate::py::env::absolute(Path::new(&value)).exists() {
        return SslVerify::CaBundle(PathBuf::from(value));
    }
    match crate::py::text::strip(&value).to_lowercase().as_str() {
        "false" => SslVerify::Off,
        _ => SslVerify::Default,
    }
}

/// Python's `float(text)`: white space around it is dropped, `_` may stand between two digits, `inf`,
/// `infinity` and `nan` in any case. None where Python raises ValueError.
fn python_float(text: &str) -> Option<f64> {
    let text = crate::py::text::strip(text);
    let chars: Vec<char> = text.chars().collect();
    let mut plain = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            let digit_before = i > 0 && chars[i - 1].is_ascii_digit();
            let digit_after = chars.get(i + 1).is_some_and(|d| d.is_ascii_digit());
            if !(digit_before && digit_after) {
                return None;
            }
            continue;
        }
        plain.push(c);
    }
    // Rust's grammar is Python's once the space and the `_` are gone (sign, digits, `.`, exponent,
    // inf / infinity / nan in any case).
    plain.parse::<f64>().ok()
}

/// The deadline of a phase: None for an infinite one; Err with Python's words for what `socket.settimeout`
/// refuses.
fn duration_of(seconds: f64) -> Result<Option<Duration>, String> {
    if seconds.is_nan() {
        return Err("Invalid value NaN (not a number)".to_string());
    }
    if seconds < 0.0 {
        return Err("Timeout value must be non-negative".to_string());
    }
    Ok(Duration::try_from_secs_f64(seconds).ok())
}

/// Trust roots: the Mozilla list (what Python's certifi holds), added to the system store.
fn mozilla_roots() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
        .collect()
}

/// A file named by SSL_VERIFY or SSL_CERTIFICATE, read the way open() reads it (relative to the current
/// folder of the program).
fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    crate::py::fs::read_bytes(path).map_err(|e| e.to_string())
}

/// The real transport: one blocking HTTP/1.1 client, no compression, up to 20 redirects, no retry,
/// `user-agent: litellm/1.100.4`.
pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestTransport {
    /// Err: the client library's text (a certificate file that cannot be read, ..).
    pub fn new(options: &TransportOptions) -> Result<ReqwestTransport, String> {
        let timeout = duration_of(options.timeout_seconds)?;
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            HeaderValue::from_static(USER_AGENT),
        );
        let mut builder = reqwest::blocking::Client::builder()
            .default_headers(headers)
            .connect_timeout(timeout)
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::limited(20))
            .retry(reqwest::retry::never())
            // httpx sends no Referer when it follows a redirect.
            .referer(false)
            .gzip(false)
            .deflate(false)
            .brotli(false)
            .zstd(false)
            .tls_certs_merge(mozilla_roots());
        match &options.ssl_verify {
            SslVerify::Default => {}
            SslVerify::Off => {
                builder = builder
                    .tls_danger_accept_invalid_certs(true)
                    .tls_danger_accept_invalid_hostnames(true);
            }
            SslVerify::CaBundle(path) => {
                let pem = read_file(path)?;
                let certs =
                    reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| error_text(&e))?;
                builder = builder.tls_certs_merge(certs);
            }
        }
        if let Some(path) = &options.client_certificate {
            let pem = read_file(path)?;
            let identity = reqwest::Identity::from_pem(&pem).map_err(|e| error_text(&e))?;
            builder = builder.identity(identity);
        }
        if !options.proxies {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|e| error_text(&e))?;
        Ok(ReqwestTransport { client })
    }
}

impl Transport for ReqwestTransport {
    fn post(&self, request: &HttpRequest) -> Result<HttpResponse, SendError> {
        let mut headers = HeaderMap::new();
        for (name, value) in &request.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| SendError::Other(error_text(&e)))?;
            let value =
                HeaderValue::from_str(value).map_err(|e| SendError::Other(error_text(&e)))?;
            headers.append(name, value);
        }
        let response = self
            .client
            .post(request.url.as_str())
            .headers(headers)
            .body(request.body.clone())
            .send()
            .map_err(classify)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_ascii_lowercase(), header_text(value)))
            .collect();
        let body = response.bytes().map_err(classify)?.to_vec();
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

/// A header value as httpx decodes it: UTF-8 when it is, else Latin-1.
fn header_text(value: &HeaderValue) -> String {
    let bytes = value.as_bytes();
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    }
}

/// The kind of a failed send, as litellm's error classes tell them apart.
fn classify(e: reqwest::Error) -> SendError {
    let text = error_text(&e);
    if e.is_timeout() {
        SendError::Timeout(text)
    } else if e.is_redirect() {
        SendError::TooManyRedirects(text)
    } else {
        SendError::Other(text)
    }
}

/// An error's Display followed by the Display of each of its sources, joined with ": " (a source whose
/// text the one above already holds is left out).
fn error_text(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(inner) = source {
        let part = inner.to_string();
        if !part.is_empty() && !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = inner.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A listener on 127.0.0.1 that answers the next requests, one canned reply each, and gives back
    /// what it read.
    fn serve(replies: Vec<String>) -> (String, std::thread::JoinHandle<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("the port"));
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().expect("a connection");
                seen.push(read_request(&mut stream));
                stream.write_all(reply.as_bytes()).expect("the reply");
            }
            seen
        });
        (base, handle)
    }

    fn read_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).expect("the request");
            request.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&request).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if request.len() >= end + 4 + length {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        request
    }

    fn http(status: &str, extra_headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn local_options(timeout_seconds: f64) -> TransportOptions {
        TransportOptions {
            timeout_seconds,
            ssl_verify: SslVerify::Default,
            client_certificate: None,
            proxies: false,
        }
    }

    #[test]
    fn post_sends_the_bytes_and_reads_the_answer() {
        let answer = r#"{"ok": "hé"}"#;
        let (base, server) = serve(vec![http(
            "429 Too Many Requests",
            "Retry-After: 12\r\nX-Amzn-Bedrock-Input-Token-Count: 11\r\n",
            answer,
        )]);
        let transport = ReqwestTransport::new(&local_options(30.0)).expect("the client");
        let body = "{\"messages\": [{\"role\": \"user\", \"content\": \"Ti\\u1ebfng\"}], \"max_tokens\": 1}";
        let request = HttpRequest {
            url: format!("{base}/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"),
            headers: vec![
                ("content-type".to_string(), "application/json".to_string()),
                ("x-api-key".to_string(), "sk-ant-test".to_string()),
            ],
            body: body.as_bytes().to_vec(),
        };
        let response = transport.post(&request).expect("an answer");
        assert_eq!(response.status, 429);
        assert_eq!(response.body, answer.as_bytes());
        assert!(response
            .headers
            .iter()
            .any(|(n, v)| n == "retry-after" && v == "12"));
        assert!(response
            .headers
            .iter()
            .any(|(n, v)| n == "x-amzn-bedrock-input-token-count" && v == "11"));
        assert!(response
            .headers
            .iter()
            .all(|(n, _)| *n == n.to_ascii_lowercase()));

        let seen = server.join().expect("the server");
        let sent = String::from_utf8(seen[0].clone()).expect("ASCII request");
        // the path is sent as written: %3A stays %3A
        assert!(sent.starts_with(
            "POST /model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse HTTP/1.1\r\n"
        ));
        let lower = sent.to_ascii_lowercase();
        assert!(lower.contains("\r\nuser-agent: litellm/1.100.4\r\n"));
        assert!(lower.contains("\r\nx-api-key: sk-ant-test\r\n"));
        assert!(lower.contains("\r\ncontent-type: application/json\r\n"));
        assert!(lower.contains(&format!("\r\ncontent-length: {}\r\n", body.len())));
        assert!(!lower.contains("accept-encoding"));
        assert!(sent.ends_with(&format!("\r\n\r\n{body}")));
    }

    #[test]
    fn redirect_is_followed_and_too_many_is_told() {
        let transport = ReqwestTransport::new(&local_options(30.0)).expect("the client");

        // one redirect: followed, the answer is the last one
        let (base, server) = serve(vec![
            http("307 Temporary Redirect", "location: /moved\r\n", ""),
            http("200 OK", "", "{}"),
        ]);
        let request = HttpRequest {
            url: format!("{base}/v1/messages"),
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: b"{\"a\": 1}".to_vec(),
        };
        let response = transport.post(&request).expect("an answer");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{}");
        let seen = server.join().expect("the server");
        let second = String::from_utf8_lossy(&seen[1]).to_string();
        assert!(second.starts_with("POST /moved HTTP/1.1\r\n"));
        assert!(second.ends_with("\r\n\r\n{\"a\": 1}"));
        assert!(!second.to_ascii_lowercase().contains("referer"));

        // 20 redirects are followed, the 21st is an error
        let replies = (0..21)
            .map(|i| http("302 Found", &format!("location: /r{i}\r\n"), ""))
            .collect();
        let (base, server) = serve(replies);
        let request = HttpRequest {
            url: format!("{base}/v1/messages"),
            headers: Vec::new(),
            body: Vec::new(),
        };
        match transport.post(&request) {
            Err(SendError::TooManyRedirects(text)) => assert!(!text.is_empty()),
            other => panic!("not a redirect error: {other:?}"),
        }
        assert_eq!(server.join().expect("the server").len(), 21);
    }

    #[test]
    fn refused_connection_is_other_and_timeout_is_timeout() {
        // a port nobody listens on: the listener is dropped before the call
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
            listener.local_addr().expect("the port").port()
        };
        let transport = ReqwestTransport::new(&local_options(30.0)).expect("the client");
        let request = HttpRequest {
            url: format!("http://127.0.0.1:{port}/v1/messages"),
            headers: Vec::new(),
            body: b"{}".to_vec(),
        };
        match transport.post(&request) {
            Err(SendError::Other(text)) => assert!(!text.is_empty()),
            other => panic!("not a connection error: {other:?}"),
        }

        // a server that reads the request and never answers
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("the port"));
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a connection");
            let _ = read_request(&mut stream);
            let _ = done_rx.recv();
        });
        let transport = ReqwestTransport::new(&local_options(0.5)).expect("the client");
        let request = HttpRequest {
            url: format!("{base}/v1/messages"),
            headers: Vec::new(),
            body: b"{}".to_vec(),
        };
        let result = transport.post(&request);
        let _ = done_tx.send(());
        server.join().expect("the server");
        match result {
            Err(SendError::Timeout(text)) => assert!(!text.is_empty()),
            other => panic!("not a timeout: {other:?}"),
        }
    }

    #[test]
    fn options_from_env() {
        let env_of = |pairs: &[(&str, &str)]| {
            let map: HashMap<String, String> = pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            move |name: &str| map.get(name).cloned()
        };

        let options = TransportOptions::from_env(&env_of(&[]));
        assert_eq!(
            options,
            TransportOptions {
                timeout_seconds: 600.0,
                ssl_verify: SslVerify::Default,
                client_certificate: None,
                proxies: true,
            }
        );

        let options = TransportOptions::from_env(&env_of(&[
            ("REQUEST_TIMEOUT", " 1_200.5 "),
            ("SSL_VERIFY", "False"),
            ("SSL_CERTIFICATE", "/etc/client.pem"),
        ]));
        assert_eq!(options.timeout_seconds, 1200.5);
        assert_eq!(options.ssl_verify, SslVerify::Off);
        assert_eq!(
            options.client_certificate,
            Some(PathBuf::from("/etc/client.pem"))
        );
        assert!(options.proxies);

        // not a number: litellm's default stays; "true" and an unknown word verify as usual
        let options = TransportOptions::from_env(&env_of(&[
            ("REQUEST_TIMEOUT", "soon"),
            ("SSL_VERIFY", "true"),
        ]));
        assert_eq!(options.timeout_seconds, 600.0);
        assert_eq!(options.ssl_verify, SslVerify::Default);
        let options = TransportOptions::from_env(&env_of(&[
            ("REQUEST_TIMEOUT", "1__0"),
            ("SSL_VERIFY", "/no/such/bundle.pem"),
        ]));
        assert_eq!(options.timeout_seconds, 600.0);
        assert_eq!(options.ssl_verify, SslVerify::Default);
        let options = TransportOptions::from_env(&env_of(&[("REQUEST_TIMEOUT", "1e1")]));
        assert_eq!(options.timeout_seconds, 10.0);

        // a path that exists is a CA bundle, kept as written
        let folder = crate::py::fs::mkdtemp("litellm-net-").expect("a temp folder");
        let bundle = folder.join("ca.pem");
        crate::py::fs::write_text(&bundle, "").expect("the bundle");
        let bundle_text = bundle.to_string_lossy().to_string();
        let options = TransportOptions::from_env(&env_of(&[("SSL_VERIFY", &bundle_text)]));
        let _ = crate::py::fs::rmtree(&folder, true);
        assert_eq!(options.ssl_verify, SslVerify::CaBundle(bundle));
    }

    #[test]
    fn bad_timeout_and_missing_files_fail_the_build() {
        assert!(ReqwestTransport::new(&local_options(-1.0)).is_err());
        assert!(ReqwestTransport::new(&local_options(f64::NAN)).is_err());
        assert!(ReqwestTransport::new(&local_options(f64::INFINITY)).is_ok());
        let mut options = local_options(1.0);
        options.ssl_verify = SslVerify::CaBundle(PathBuf::from("/no/such/bundle.pem"));
        assert!(ReqwestTransport::new(&options).is_err());
        let mut options = local_options(1.0);
        options.client_certificate = Some(PathBuf::from("/no/such/client.pem"));
        assert!(ReqwestTransport::new(&options).is_err());
    }
}
