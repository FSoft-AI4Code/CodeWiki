//! Facade for the Python library `requests` 2.33.0, for the part CodeWiki reaches: one
//! `requests.get(url)` (made by mermaid-py) and `status_code` / `text` of its answer.
//! A shim over reqwest's blocking client, `webpki-root-certs` and `encoding_rs`; no caller names them.

use std::error::Error as StdError;
use std::fmt;
use std::sync::OnceLock;

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, ACCEPT_ENCODING, CONNECTION, CONTENT_TYPE, USER_AGENT,
};

use crate::py::fmt::repr_str;
use crate::py::text::Errors;

/// `requests.models.DEFAULT_REDIRECT_LIMIT`.
pub const DEFAULT_REDIRECT_LIMIT: usize = 30;
/// The `User-Agent` header the real transport sends (requests 2.33.0 is the pinned version).
pub const DEFAULT_USER_AGENT: &str = "python-requests/2.33.0";

/// `requests.get`, as a value a caller holds: the seam of the tests (a fake stands in for Python's
/// `monkeypatch.setattr(requests, "get", fake)`). One call is one `requests.get(url)`: a GET with the
/// library's defaults, nothing else. An answer with an error status (400, 404, 503 ..) is `Ok`.
pub trait Transport: Send + Sync {
    fn get(&self, url: &str) -> Result<Response, RequestError>;
}

/// `requests.Response`, the part the source and the tests use. Plain data: the tests build one by hand
/// (`Response()`, then `status_code = ..` and `_content = ..`).
/// `Response::default()` is Python's fresh `Response()`: all three `None`, `text()` is `""`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Response {
    /// `response.status_code`. `None` on a fresh Response; the real transport always gives `Some`.
    pub status_code: Option<u16>,
    /// `response._content`: the body bytes, after gzip / deflate / br / zstd were unpacked. `None` on a
    /// fresh Response; the real transport always gives `Some` (empty for an empty body).
    pub content: Option<Vec<u8>>,
    /// `response.encoding`: the name of the codec `text()` uses, from the Content-Type header.
    pub encoding: Option<String>,
}

impl Response {
    /// `response.text`. Never fails; bytes that are wrong for the codec become U+FFFD.
    /// With no encoding, or a name no codec knows, the body is read as UTF-8 (Python guesses a codec
    /// with no encoding: the same result for ASCII and valid UTF-8).
    pub fn text(&self) -> String {
        let content = match &self.content {
            Some(c) if !c.is_empty() => c.as_slice(),
            _ => return String::new(),
        };
        let Some(name) = self.encoding.as_deref() else {
            return utf8_replace(content);
        };
        match Codec::from_name(name) {
            Codec::Latin1 => crate::py::text::decode_latin1(content),
            Codec::Ascii => content
                .iter()
                .map(|&b| if b < 0x80 { char::from(b) } else { '\u{fffd}' })
                .collect(),
            Codec::Utf8 => utf8_replace(content),
            Codec::Other => match encoding_rs::Encoding::for_label(name.as_bytes()) {
                Some(enc) => enc.decode_without_bom_handling(content).0.into_owned(),
                None => utf8_replace(content),
            },
        }
    }
}

/// `bytes.decode("utf-8", errors="replace")`.
fn utf8_replace(bytes: &[u8]) -> String {
    crate::py::text::decode_utf8(bytes, Errors::Replace)
        .expect("decoding with errors=replace never fails")
}

/// The codecs `text()` decodes by hand, by Python's names for them (`codecs.lookup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Latin1,
    Ascii,
    Utf8,
    Other,
}

impl Codec {
    fn from_name(name: &str) -> Codec {
        match normalize_encoding(name).as_str() {
            "latin_1" | "latin1" | "latin" | "l1" | "iso_8859_1" | "iso8859_1" | "8859"
            | "cp819" | "ibm819" | "iso_ir_100" | "csisolatin1" | "iso_8859_1_1987" => {
                Codec::Latin1
            }
            "ascii" | "us_ascii" | "646" | "cp367" | "ibm367" | "iso646_us" | "iso_ir_6" | "us"
            | "csascii" | "ansi_x3.4_1968" | "ansi_x3_4_1968" | "ansi_x3.4_1986"
            | "iso_646.irv_1991" => Codec::Ascii,
            "utf_8" | "utf8" | "u8" | "utf" | "cp65001" | "utf8_ucs2" | "utf8_ucs4" => Codec::Utf8,
            _ => Codec::Other,
        }
    }
}

/// `encodings.normalize_encoding` after `codecs.lookup` lowered the name: every run of characters that
/// are not ASCII letters, digits or `.` is one `_`, none at the start or the end.
fn normalize_encoding(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut punct = false;
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() || c == '.' {
            if punct && !out.is_empty() {
                out.push('_');
            }
            if c.is_ascii() {
                out.push(c);
            }
            punct = false;
        } else {
            punct = true;
        }
    }
    out
}

/// `requests.utils.get_encoding_from_headers` (with `_parse_content_type_header`): the `charset`
/// parameter (the last one wins), else `ISO-8859-1` for a type that holds `text`, else `utf-8` for one
/// that holds `application/json`, else none. The type is tested as written.
fn encoding_from_content_type(header: Option<&str>) -> Option<String> {
    let header = header.filter(|h| !h.is_empty())?;
    let mut pieces = header.split(';');
    let content_type = crate::py::text::strip(pieces.next().unwrap_or(""));
    let strip_items = |s: &str| {
        s.trim_matches(|c| c == '"' || c == '\'' || c == ' ')
            .to_string()
    };
    let mut charset: Option<String> = None;
    for piece in pieces {
        let piece = crate::py::text::strip(piece);
        if piece.is_empty() {
            continue;
        }
        // A parameter with no `=` holds no value (Python stores True there); it is skipped.
        if let Some((key, value)) = piece.split_once('=') {
            if strip_items(key).to_lowercase() == "charset" {
                charset = Some(strip_items(value));
            }
        }
    }
    if let Some(value) = charset {
        return Some(value.trim_matches(|c| c == '\'' || c == '"').to_string());
    }
    if content_type.contains("text") {
        return Some("ISO-8859-1".to_string());
    }
    if content_type.contains("application/json") {
        return Some("utf-8".to_string());
    }
    None
}

/// Every error of `get`: one enum in place of the class tree of `requests.exceptions`.
/// `Display` is Python's `str(e)`: the held message, nothing added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// `requests.ConnectionError`: no connection, a name that does not resolve, a TLS failure, or the
    /// server hung up before it answered.
    Connection(String),
    /// `requests.exceptions.MissingSchema`: the URL has no `http://` or `https://`.
    MissingSchema(String),
    /// `requests.exceptions.InvalidSchema`: a scheme that is not http or https.
    InvalidSchema(String),
    /// `requests.exceptions.InvalidURL`: no host, or a host or port that cannot be read.
    InvalidUrl(String),
    /// `requests.exceptions.TooManyRedirects`: more than 30 redirects.
    TooManyRedirects(String),
    /// Any other failure of a GET; `class` is the Python class it stands for (`OSError`,
    /// `ChunkedEncodingError`, `ContentDecodingError`, `RequestException`).
    Other { class: String, message: String },
}

impl RequestError {
    /// The message: the same text as `to_string()`.
    pub fn message(&self) -> &str {
        match self {
            RequestError::Connection(m)
            | RequestError::MissingSchema(m)
            | RequestError::InvalidSchema(m)
            | RequestError::InvalidUrl(m)
            | RequestError::TooManyRedirects(m) => m,
            RequestError::Other { message, .. } => message,
        }
    }
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl StdError for RequestError {}

impl crate::py::exceptions::PyException for RequestError {
    fn class_name(&self) -> &str {
        match self {
            RequestError::Connection(_) => "ConnectionError",
            RequestError::MissingSchema(_) => "MissingSchema",
            RequestError::InvalidSchema(_) => "InvalidSchema",
            RequestError::InvalidUrl(_) => "InvalidURL",
            RequestError::TooManyRedirects(_) => "TooManyRedirects",
            RequestError::Other { class, .. } => class,
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// A fake transport from a closure: the Rust form of
/// `monkeypatch.setattr(requests, "get", lambda *args, **kwargs: response)`.
pub struct FnTransport<F>(pub F);

impl<F> Transport for FnTransport<F>
where
    F: Fn(&str) -> Result<Response, RequestError> + Send + Sync,
{
    fn get(&self, url: &str) -> Result<Response, RequestError> {
        (self.0)(url)
    }
}

/// A URL that passed the checks of requests, ready to be sent.
#[derive(Debug, Clone)]
struct Target {
    url: reqwest::Url,
    https: bool,
    /// The host as urllib3 names it: lower case, an IPv6 address without its brackets.
    host: String,
    port: u16,
    /// The path and query that go on the request line (after the fold of leading slashes).
    path_url: String,
}

/// `[A-Za-z][A-Za-z0-9+-]*:` (urllib3's `_SCHEME_RE` without its `/` arm) or, with `dot`, the scheme
/// of `_URI_RE` (`.` allowed too): the length of the scheme, without its `:`.
fn scheme_len(text: &str, dot: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    if !bytes.first()?.is_ascii_alphabetic() {
        return None;
    }
    let ok = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || (dot && b == b'.');
    let end = bytes.iter().position(|&b| !ok(b))?;
    (bytes[end] == b':').then_some(end)
}

fn invalid_host_char(text: &str) -> Option<char> {
    text.chars().find(|&c| c <= '\u{20}' || c == '\u{7f}')
}

/// urllib3's `_REG_NAME_PAT`: `(?:[^\[\]%:/?#]|%[a-fA-F0-9]{2})*`.
fn is_reg_name(host: &str) -> bool {
    let bytes = host.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'[' | b']' | b':' | b'/' | b'?' | b'#' => return false,
            b'%' => {
                let hex = |j: usize| bytes.get(j).is_some_and(u8::is_ascii_hexdigit);
                if !(hex(i + 1) && hex(i + 2)) {
                    return false;
                }
                i += 3;
            }
            _ => i += 1,
        }
    }
    true
}

/// urllib3's `_IPV6_ADDRZ_PAT`: `[` an IPv6 address, an optional zone id, `]`.
fn is_ipv6_addrz(host: &str) -> bool {
    let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) else {
        return false;
    };
    let (addr, zone) = match inner.find('%') {
        Some(i) => (&inner[..i], Some(&inner[i + 1..])),
        None => (inner, None),
    };
    if addr.parse::<std::net::Ipv6Addr>().is_err() {
        return false;
    }
    match zone {
        None => true,
        // `(?:%25|%)(?:[unreserved]|%[hex]{2})+`
        Some(zone) => {
            let bytes = zone.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                    i += 1;
                } else if b == b'%'
                    && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                    && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
                {
                    i += 3;
                } else {
                    return false;
                }
            }
            !bytes.is_empty()
        }
    }
}

/// The port group of urllib3's `_HOST_PORT_PAT`, `0*?(|0|[1-9][0-9]{0,4})`: the digits without their
/// leading zeros (`"0"` for zeros only), or `None` when the text is not of that form.
fn port_digits(port: &str) -> Option<&str> {
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let significant = port.trim_start_matches('0');
    if significant.is_empty() {
        return Some(if port.is_empty() { "" } else { "0" });
    }
    (significant.len() <= 5).then_some(significant)
}

/// `_HOST_PORT_RE.fullmatch(host_port)`: the host and the port text (empty when none).
fn split_host_port(host_port: &str) -> Option<(&str, &str)> {
    let (host, rest) = if host_port.starts_with('[') {
        let end = host_port.find(']')? + 1;
        let host = &host_port[..end];
        if !is_ipv6_addrz(host) {
            return None;
        }
        (host, &host_port[end..])
    } else {
        let end = host_port.find(':').unwrap_or(host_port.len());
        let host = &host_port[..end];
        if !is_reg_name(host) {
            return None;
        }
        (host, &host_port[end..])
    };
    let port = match rest.strip_prefix(':') {
        Some(port) => port_digits(port)?,
        None if rest.is_empty() => "",
        None => return None,
    };
    Some((host, port))
}

/// The checks `PreparedRequest.prepare_url` (and urllib3's `parse_url`) makes before any connection,
/// in its order and with its words; then the URL as reqwest sends it.
fn prepare_url(given: &str) -> Result<Target, RequestError> {
    let url = crate::py::text::lstrip(given);
    let no_adapter = || {
        RequestError::InvalidSchema(format!(
            "No connection adapters were found for {}",
            repr_str(url)
        ))
    };
    if url.contains(':') && !url.to_ascii_lowercase().starts_with("http") {
        return Err(no_adapter());
    }

    // urllib3's parse_url.
    let text = if url.is_empty() || url.starts_with('/') || scheme_len(url, false).is_some() {
        url.to_string()
    } else {
        format!("//{url}")
    };
    let (scheme, rest) = match scheme_len(&text, true) {
        Some(n) => (Some(text[..n].to_ascii_lowercase()), &text[n + 1..]),
        None => (None, text.as_str()),
    };
    let authority = rest
        .strip_prefix("//")
        .map(|r| &r[..r.find(['\\', '/', '?', '#']).unwrap_or(r.len())]);
    let mut host: Option<&str> = None;
    if let Some(authority) = authority.filter(|a| !a.is_empty()) {
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        let Some((h, port)) = split_host_port(host_port) else {
            if let Some(c) = invalid_host_char(host_port) {
                return Err(RequestError::InvalidUrl(format!(
                    "Failed to parse: Host {} contains invalid character {}",
                    repr_str(host_port),
                    repr_str(&c.to_string())
                )));
            }
            return Err(RequestError::InvalidUrl(format!(
                "Failed to parse: {} is not a valid host or port",
                repr_str(host_port)
            )));
        };
        if !port.is_empty() && port.parse::<u32>().map_or(true, |p| p > 65535) {
            return Err(RequestError::InvalidUrl(format!("Failed to parse: {text}")));
        }
        if let Some(c) = invalid_host_char(h) {
            return Err(RequestError::InvalidUrl(format!(
                "Failed to parse: Host {} contains invalid character {}",
                repr_str(h),
                repr_str(&c.to_string())
            )));
        }
        host = Some(h);
    }

    // requests' own checks.
    let Some(scheme) = scheme.filter(|s| !s.is_empty()) else {
        return Err(RequestError::MissingSchema(format!(
            "Invalid URL {}: No scheme supplied. Perhaps you meant https://{url}?",
            repr_str(url)
        )));
    };
    let Some(host) = host.filter(|h| !h.is_empty()) else {
        return Err(RequestError::InvalidUrl(format!(
            "Invalid URL {}: No host supplied",
            repr_str(url)
        )));
    };
    if host.starts_with(['*', '.']) {
        return Err(RequestError::InvalidUrl(
            "URL has an invalid label.".to_string(),
        ));
    }
    if scheme != "http" && scheme != "https" {
        return Err(no_adapter());
    }

    let mut parsed = reqwest::Url::parse(url).map_err(|_| {
        if host.is_ascii() {
            RequestError::InvalidUrl(format!("Failed to parse: {url}"))
        } else {
            RequestError::InvalidUrl("URL has an invalid label.".to_string())
        }
    })?;
    // `HTTPAdapter.request_url`: slashes at the start of the path are folded into one.
    if parsed.path().starts_with("//") {
        let folded = format!("/{}", parsed.path().trim_start_matches('/'));
        parsed.set_path(&folded);
    }
    let https = parsed.scheme() == "https";
    let host = parsed.host_str().unwrap_or_default();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .to_string();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if https { 443 } else { 80 });
    let mut path_url = parsed.path().to_string();
    if let Some(query) = parsed.query() {
        path_url.push('?');
        path_url.push_str(query);
    }
    Ok(Target {
        url: parsed,
        https,
        host,
        port,
        path_url,
    })
}

/// The real transport: reqwest's blocking client, set up as `requests.get(url)` behaves by default.
/// The client is built at the first `get` (on the calling thread) and kept for the life of the value.
pub struct ReqwestTransport {
    /// `new()`: the proxy variables of the environment are used; `without_proxies()`: never a proxy.
    env_proxies: bool,
    state: OnceLock<ClientState>,
}

/// What the first `get` built.
struct ClientState {
    client: Result<reqwest::blocking::Client, RequestError>,
    /// The error every https request gets when the CA bundle the environment names is not usable.
    https_error: Option<RequestError>,
}

impl ReqwestTransport {
    /// A transport that has not connected to anything yet. Never fails, reads nothing, starts no
    /// thread: safe to call anywhere, also inside an `async fn`.
    pub fn new() -> ReqwestTransport {
        ReqwestTransport {
            env_proxies: true,
            state: OnceLock::new(),
        }
    }
    /// The same, but no proxy is ever used, whatever the machine's `HTTP_PROXY` .. variables say
    /// (for tests that talk to a listener on 127.0.0.1).
    pub fn without_proxies() -> ReqwestTransport {
        ReqwestTransport {
            env_proxies: false,
            state: OnceLock::new(),
        }
    }
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        ReqwestTransport::new()
    }
}

impl fmt::Debug for ReqwestTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReqwestTransport")
            .field("env_proxies", &self.env_proxies)
            .field("client_built", &self.state.get().is_some())
            .finish()
    }
}

impl Transport for ReqwestTransport {
    fn get(&self, url: &str) -> Result<Response, RequestError> {
        let target = prepare_url(url)?;
        let state = self.state.get_or_init(|| build_client(self.env_proxies));
        if target.https {
            if let Some(e) = &state.https_error {
                return Err(e.clone());
            }
        }
        let client = state.client.as_ref().map_err(Clone::clone)?;
        let answer = client
            .get(target.url.clone())
            .send()
            .map_err(|e| send_error(&target, state, &e))?;
        let status_code = Some(answer.status().as_u16());
        let content_types: Vec<String> = answer
            .headers()
            .get_all(CONTENT_TYPE)
            .iter()
            .map(|v| crate::py::text::decode_latin1(v.as_bytes()))
            .collect();
        let header = (!content_types.is_empty()).then(|| content_types.join(", "));
        let encoding = encoding_from_content_type(header.as_deref());
        let body = answer.bytes().map_err(|e| body_error(&e))?;
        Ok(Response {
            status_code,
            content: Some(body.to_vec()),
            encoding,
        })
    }
}

/// certifi's bundle: the Mozilla root list of the crate `webpki-root-certs`.
fn mozilla_roots() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
        .collect()
}

/// The trust roots: `REQUESTS_CA_BUNDLE or CURL_CA_BUNDLE` when one is set, else certifi's. A bundle
/// that cannot be used gives the error every https request gets, and the Mozilla list for the rest.
fn trust_roots() -> (Vec<reqwest::Certificate>, Option<RequestError>) {
    let bundle = ["REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE"]
        .iter()
        .find_map(|name| crate::py::env::var(name).filter(|v| !v.is_empty()));
    let Some(path_text) = bundle else {
        return (mozilla_roots(), None);
    };
    let path = crate::py::path::from_text(&path_text);
    if !crate::py::env::absolute(&path).exists() {
        let error = RequestError::Other {
            class: "OSError".to_string(),
            message: format!(
                "Could not find a suitable TLS CA certificate bundle, invalid path: {path_text}"
            ),
        };
        return (mozilla_roots(), Some(error));
    }
    let unusable = |reason: String| {
        RequestError::Connection(format!(
            "Could not load the TLS CA certificate bundle {path_text}: {reason}"
        ))
    };
    let loaded = crate::py::fs::read_bytes(&path)
        .map_err(|e| unusable(e.to_string()))
        .and_then(|pem| {
            reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| unusable(e.to_string()))
        })
        .and_then(|certs| {
            if certs.is_empty() {
                Err(unusable("no certificate found".to_string()))
            } else {
                Ok(certs)
            }
        });
    match loaded {
        Ok(certs) => (certs, None),
        Err(error) => (mozilla_roots(), Some(error)),
    }
}

/// The client of `requests.get(url)` with its defaults: no time limit, 30 redirects, the four headers,
/// the four codings, no kept connection, the trust roots of requests.
fn build_client(env_proxies: bool) -> ClientState {
    let (roots, https_error) = trust_roots();
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    headers.insert(
        ACCEPT_ENCODING,
        HeaderValue::from_static("gzip, deflate, br, zstd"),
    );
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(CONNECTION, HeaderValue::from_static("keep-alive"));
    let blocked_https = https_error.as_ref().map(|e| e.message().to_string());
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if let Some(message) = &blocked_https {
            if attempt.url().scheme() == "https" {
                return attempt.error(message.clone());
            }
        }
        if attempt.previous().len() > DEFAULT_REDIRECT_LIMIT {
            attempt.error(format!("Exceeded {DEFAULT_REDIRECT_LIMIT} redirects."))
        } else {
            attempt.follow()
        }
    });
    let mut builder = reqwest::blocking::Client::builder()
        .default_headers(headers)
        .timeout(None)
        .redirect(policy)
        .gzip(true)
        .deflate(true)
        .brotli(true)
        .zstd(true)
        .pool_max_idle_per_host(0)
        .tls_certs_only(roots);
    if !env_proxies {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|e| RequestError::Other {
        class: "RequestException".to_string(),
        message: e.to_string(),
    });
    ClientState {
        client,
        https_error,
    }
}

/// What stopped a connection, as urllib3 tells it apart.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cause {
    /// An OS error with its number (`[Errno 111] Connection refused`).
    Os { errno: i32, strerror: String },
    /// The host name did not resolve (`words`: the resolver's text, `Name or service not known`).
    Dns { words: String },
    /// The TLS handshake failed.
    Tls { words: String },
    /// Anything else.
    Unknown { words: String },
}

/// urllib3's sentence for a connection that could not be made (`str(e)` of the ConnectionError).
fn connection_text(target: &Target, cause: &Cause) -> String {
    let s = if target.https { "S" } else { "" };
    let host = &target.host;
    let port = target.port;
    let conn = format!("HTTP{s}Connection(host='{host}', port={port})");
    let inner = match cause {
        Cause::Os { errno, strerror } => format!(
            "NewConnectionError({})",
            repr_str(&format!(
                "{conn}: Failed to establish a new connection: [Errno {errno}] {strerror}"
            ))
        ),
        Cause::Dns { words } => {
            let errno = match words.as_str() {
                "Name or service not known" => Some(-2),
                "Temporary failure in name resolution" => Some(-3),
                "No address associated with hostname" => Some(-5),
                _ => None,
            };
            let reason = match errno {
                Some(n) => format!("[Errno {n}] {words}"),
                None => words.clone(),
            };
            format!(
                "NameResolutionError({})",
                repr_str(&format!("{conn}: Failed to resolve '{host}' ({reason})"))
            )
        }
        Cause::Tls { words } => format!("SSLError({})", repr_str(words)),
        Cause::Unknown { words } => format!(
            "NewConnectionError({})",
            repr_str(&format!(
                "{conn}: Failed to establish a new connection: {words}"
            ))
        ),
    };
    format!(
        "HTTP{s}ConnectionPool(host='{host}', port={port}): Max retries exceeded with url: {} (Caused by {inner})",
        target.path_url
    )
}

/// `e` and every error of its source chain.
fn chain<'a>(e: &'a (dyn StdError + 'static)) -> Vec<&'a (dyn StdError + 'static)> {
    let mut out = vec![e];
    let mut next = e.source();
    while let Some(inner) = next {
        out.push(inner);
        next = inner.source();
    }
    out
}

/// The texts of `e` and of its source chain, joined with `": "`.
fn chain_text(e: &(dyn StdError + 'static)) -> String {
    chain(e)
        .iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(": ")
}

/// The last `std::io::Error` of the chain of `e`.
fn last_io_error<'a>(e: &'a (dyn StdError + 'static)) -> Option<&'a std::io::Error> {
    chain(e)
        .into_iter()
        .filter_map(|x| x.downcast_ref::<std::io::Error>())
        .last()
}

/// The `RequestError` of a request that got no answer.
fn send_error(target: &Target, state: &ClientState, e: &reqwest::Error) -> RequestError {
    let texts: Vec<String> = chain(e).iter().map(|x| x.to_string()).collect();
    if e.is_redirect() {
        if let Some(blocked) = &state.https_error {
            if texts.iter().any(|t| t.contains(blocked.message())) {
                return blocked.clone();
            }
        }
        return RequestError::TooManyRedirects(format!(
            "Exceeded {DEFAULT_REDIRECT_LIMIT} redirects."
        ));
    }
    let io = last_io_error(e);
    if e.is_connect() {
        let cause = match io {
            Some(io) if io.raw_os_error().is_some() => {
                let os = crate::py::exceptions::OsError::from_io(io, None);
                Cause::Os {
                    errno: os.errno.unwrap_or_default(),
                    strerror: os.strerror,
                }
            }
            Some(io) => {
                let words = io.to_string();
                match words.strip_prefix("failed to lookup address information: ") {
                    Some(rest) => Cause::Dns {
                        words: rest.to_string(),
                    },
                    None if target.https => Cause::Tls { words },
                    None => Cause::Unknown { words },
                }
            }
            None => Cause::Unknown {
                words: e.to_string(),
            },
        };
        return RequestError::Connection(connection_text(target, &cause));
    }
    if texts
        .iter()
        .any(|t| t.contains("connection closed before message completed"))
    {
        return RequestError::Connection(
            "('Connection aborted.', RemoteDisconnected('Remote end closed connection without response'))"
                .to_string(),
        );
    }
    if let Some(io) = io.filter(|io| io.raw_os_error().is_some()) {
        let os = crate::py::exceptions::OsError::from_io(io, None);
        let class = match io.kind() {
            std::io::ErrorKind::ConnectionReset => "ConnectionResetError",
            std::io::ErrorKind::ConnectionAborted => "ConnectionAbortedError",
            std::io::ErrorKind::BrokenPipe => "BrokenPipeError",
            std::io::ErrorKind::TimedOut => "TimeoutError",
            _ => "OSError",
        };
        return RequestError::Connection(format!(
            "('Connection aborted.', {class}({}, {}))",
            os.errno.unwrap_or_default(),
            repr_str(&os.strerror)
        ));
    }
    RequestError::Connection(texts.join(": "))
}

/// The `RequestError` of an answer whose body could not be read.
fn body_error(e: &reqwest::Error) -> RequestError {
    let class = match last_io_error(e) {
        Some(io) if io.kind() == std::io::ErrorKind::InvalidData => "ContentDecodingError",
        _ => "ChunkedEncodingError",
    };
    RequestError::Other {
        class: class.to_string(),
        message: chain_text(e),
    }
}

#[cfg(test)]
mod tests;
