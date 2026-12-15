//! Facade for the Python library `anthropic` 0.67.0, as CodeWiki uses it: the sync client built with
//! `api_key` only, and `client.models.list(limit=1)` as a connectivity test (`codewiki config validate`).
//!
//! A small blocking HTTP client for one GET, on reqwest (or on a plain socket, `raw`, when an auth value
//! holds a control byte that h11 sends but `http::HeaderValue` refuses). What stays the same as the SDK is the wire (URL,
//! headers, retries, waits) and the error texts (`str(e)`), which `config validate --verbose` prints.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{redirect, StatusCode, Url};
use serde_json::Value;

use crate::py::exceptions::BuiltinError;
use crate::py::json::JSONDecodeError;
use crate::py::logging::Logger;
use crate::py::patch::Patch;

// ---- constants (what probe p01 reads off the Python client)

/// Where requests go when `ANTHROPIC_BASE_URL` is not set.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// The value of the `anthropic-version` header.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// The value of the `User-Agent` header (the SDK's own).
pub const USER_AGENT: &str = "Anthropic/Python 0.67.0";
/// Retries after the first try: 3 requests at most.
pub const DEFAULT_MAX_RETRIES: u32 = 2;
/// The time limit of one request, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
/// The time limit to connect, in seconds.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;
/// The first backoff wait in seconds; it doubles with each retry.
pub const INITIAL_RETRY_DELAY: f64 = 0.5;
/// The longest backoff wait in seconds.
pub const MAX_RETRY_DELAY: f64 = 8.0;
/// How many redirects are followed.
pub const MAX_REDIRECTS: usize = 20;
/// `str(e)` of `APIConnectionError`.
pub const CONNECTION_ERROR_TEXT: &str = "Connection error.";
/// `str(e)` of `APITimeoutError`.
pub const TIMEOUT_ERROR_TEXT: &str = "Request timed out or interrupted. This could be due to a network timeout, dropped connection, or request cancellation. See https://docs.anthropic.com/en/api/errors#long-requests for more details.";
/// `str(e)` of the TypeError raised when there is neither a key nor a token. The double quotes at both
/// ends are part of the text.
pub const MISSING_AUTH_TEXT: &str = "\"Could not resolve authentication method. Expected either api_key or auth_token to be set. Or for one of the `X-Api-Key` or `Authorization` headers to be explicitly omitted\"";

// ---- the client

/// `anthropic.Anthropic`: the sync client. Plain data (`Send + Sync`); it holds no connection.
/// `Debug` is written by hand and hides the key and the token.
#[derive(Clone)]
pub struct Anthropic {
    api_key: Option<String>,
    auth_token: Option<String>,
    base_url: String,
    max_retries: u32,
    timeout: std::time::Duration,
}

impl Anthropic {
    /// `anthropic.Anthropic(api_key=api_key)`. Never fails, sends nothing.
    /// - `api_key`: the argument; `None` -> `py::env::var("ANTHROPIC_API_KEY")`. `Some("")` is kept as it
    ///   is (an empty string is not `None`).
    /// - the token: always `py::env::var("ANTHROPIC_AUTH_TOKEN")`.
    /// - the base URL: `py::env::var("ANTHROPIC_BASE_URL")`, else `DEFAULT_BASE_URL`. CodeWiki's configured
    ///   base URL is not an argument: the source does not pass it.
    /// - 2 retries, 600 s per request, 5 s to connect, redirects followed.
    pub fn new(api_key: Option<&str>) -> Anthropic {
        let api_key = match api_key {
            Some(key) => Some(key.to_string()),
            None => crate::py::env::var("ANTHROPIC_API_KEY"),
        };
        let auth_token = crate::py::env::var("ANTHROPIC_AUTH_TOKEN");
        let base_url = crate::py::env::var("ANTHROPIC_BASE_URL")
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Anthropic {
            api_key,
            auth_token,
            base_url,
            max_retries: DEFAULT_MAX_RETRIES,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        }
    }

    /// `client.models.list(limit=limit)` with the result thrown away: `Ok(())` when Python does not raise.
    /// One `GET {base}/v1/models?limit={limit}` with `X-Api-Key`, `Authorization: Bearer <token>` (when
    /// there is a token), `anthropic-version`, `Accept: application/json`, `User-Agent`; retried inside
    /// (408, 409, 429, >= 500, no answer; the waits go through `SLEEP` and `RANDOM`).
    /// Blocking: never call it on a thread that drives a tokio runtime.
    /// Errors: `AnthropicError`, whose `Display` is the text Python's `str(e)` gives.
    pub fn models_list(&self, limit: u32) -> Result<(), AnthropicError> {
        self.validate_auth()?;
        let headers = self.auth_headers();
        for (_, value) in &headers {
            if let Some(err) = ascii_error(value) {
                return Err(AnthropicError::Builtin(err));
            }
        }
        // What Python finds out only when it sends: a bad URL, a refused value or no client makes every
        // try fail with no answer.
        let plan = match (models_url(&self.base_url, limit), header_values(&headers)) {
            (Some(url), AuthValues::Reqwest(values)) => match self.build_client() {
                Some(client) => Plan::Reqwest(url, values, client),
                None => Plan::Fail,
            },
            (Some(url), AuthValues::Raw) => Plan::Raw(url),
            _ => Plan::Fail,
        };
        let mut retries_taken = 0;
        loop {
            let remaining = self.max_retries.saturating_sub(retries_taken);
            let outcome = match &plan {
                Plan::Reqwest(url, values, client) => try_once(client, url, values),
                Plan::Raw(url) => raw::try_once(url, &headers, self.timeout),
                Plan::Fail => Outcome::NoAnswer { timed_out: false },
            };
            match outcome {
                Outcome::NoAnswer { timed_out } => {
                    if remaining > 0 {
                        sleep_for_retry(retries_taken, None);
                    } else if timed_out {
                        return Err(AnthropicError::Timeout);
                    } else {
                        return Err(AnthropicError::Connection);
                    }
                }
                Outcome::Answer {
                    status,
                    headers,
                    body,
                } => {
                    if status.is_success() {
                        return check_success_body(&headers, &body);
                    }
                    if remaining > 0 && should_retry(status, &headers) {
                        sleep_for_retry(retries_taken, Some(&headers));
                    } else {
                        let text = String::from_utf8_lossy(&body).into_owned();
                        return Err(status_error(status.as_u16(), &text));
                    }
                }
            }
            retries_taken += 1;
        }
    }

    /// `_validate_headers`: a key or a token that is not empty, else the TypeError (before any request).
    fn validate_auth(&self) -> Result<(), AnthropicError> {
        let has = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.is_empty());
        if has(&self.api_key) || has(&self.auth_token) {
            Ok(())
        } else {
            Err(AnthropicError::Builtin(BuiltinError::TypeError(
                MISSING_AUTH_TEXT.to_string(),
            )))
        }
    }

    /// The client the SDK builds: 5 s to connect, the time limit per request, redirects followed, no
    /// compression asked for, the Mozilla roots next to the system store. `None` when it cannot be built.
    fn build_client(&self) -> Option<reqwest::blocking::Client> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(
            reqwest::header::USER_AGENT,
            HeaderValue::from_static(USER_AGENT),
        );
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );
        reqwest::blocking::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
            .timeout(self.timeout)
            .redirect(redirect::Policy::limited(MAX_REDIRECTS))
            .gzip(false)
            .deflate(false)
            .brotli(false)
            .zstd(false)
            .tls_certs_merge(mozilla_roots())
            .build()
            .ok()
    }

    /// `client.api_key`: the key the client holds (`None`, `Some("")` and a real key are three cases).
    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }
    /// `client.auth_token`.
    pub fn auth_token(&self) -> Option<&str> {
        self.auth_token.as_deref()
    }
    /// The base URL as the client took it: the text of `ANTHROPIC_BASE_URL` (also when empty), else
    /// `DEFAULT_BASE_URL`. Python's `str(client.base_url)` shows one more `/` after a path
    /// (`http://h/proxy` -> `http://h/proxy/`); this text does not.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    /// `client.max_retries`: `DEFAULT_MAX_RETRIES`.
    pub fn max_retries(&self) -> u32 {
        self.max_retries
    }
    /// The time limit of one request: `DEFAULT_TIMEOUT_SECS` unless `with_timeout` changed it.
    pub fn timeout(&self) -> std::time::Duration {
        self.timeout
    }
    /// `client.auth_headers`, in the order they are sent: `("X-Api-Key", key)` when there is a key (also
    /// an empty one), then `("Authorization", "Bearer <token>")` when there is a token.
    pub fn auth_headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = Vec::new();
        if let Some(key) = &self.api_key {
            headers.push(("X-Api-Key", key.clone()));
        }
        if let Some(token) = &self.auth_token {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
        headers
    }
    /// `client.with_options(timeout=..)`: the same client with another time limit per request. For tests
    /// (probe p03's time-out case); the program does not call it.
    pub fn with_timeout(self, timeout: std::time::Duration) -> Anthropic {
        Anthropic { timeout, ..self }
    }
}

/// `Anthropic { base_url: "..", .. }`: no key, no token.
impl std::fmt::Debug for Anthropic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Anthropic")
            .field("base_url", &self.base_url)
            .field("max_retries", &self.max_retries)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

// ---- errors

/// Everything `Anthropic::models_list` can raise. `Display` is Python's `str(e)`, word for word.
#[derive(Debug, Clone, PartialEq)]
pub enum AnthropicError {
    /// `APIStatusError` and its subclasses: the last answer had a status outside 200..=299.
    /// `message`: `Error code: 401 - {'type': 'error', ..}` (the JSON body as Python's `repr`; a JSON
    /// string bare), or the stripped body alone when it is not JSON (`Forbidden`), or `Error code: 404`
    /// when the body is empty.
    Status { status_code: u16, message: String },
    /// `APIConnectionError`: no answer after the last try (also: a base URL that is no http(s) URL, a key
    /// or token the HTTP layer refuses). Text: `CONNECTION_ERROR_TEXT`.
    Connection,
    /// `APITimeoutError`: the last try ran out of time. Text: `TIMEOUT_ERROR_TEXT`.
    Timeout,
    /// What Python raises that is not an anthropic error:
    /// `TypeError(MISSING_AUTH_TEXT)` (no key and no token), `UnicodeEncodeError` (a key or token that is
    /// not ASCII: `'ascii' codec can't encode character '\xe9' in position 8: ordinal not in range(128)`),
    /// `AttributeError` (a 2xx body that is no JSON object: `'list' object has no attribute
    /// '_set_private_attributes'`), `UnicodeDecodeError` (a 2xx JSON body that is not UTF-8).
    Builtin(BuiltinError),
    /// `json.JSONDecodeError`: a 2xx answer with a JSON content type whose body is not JSON (also an
    /// empty one): `Expecting value: line 1 column 1 (char 0)`.
    Json(JSONDecodeError),
}

impl AnthropicError {
    /// `isinstance(e, anthropic.AnthropicError)`: true for `Status`, `Connection`, `Timeout`.
    pub fn is_anthropic_error(&self) -> bool {
        matches!(
            self,
            AnthropicError::Status { .. } | AnthropicError::Connection | AnthropicError::Timeout
        )
    }
    /// `e.status_code` of a status error; `None` for the other variants.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            AnthropicError::Status { status_code, .. } => Some(*status_code),
            _ => None,
        }
    }
}

/// `str(e)`.
impl std::fmt::Display for AnthropicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AnthropicError::Status { message, .. } => f.write_str(message),
            AnthropicError::Connection => f.write_str(CONNECTION_ERROR_TEXT),
            AnthropicError::Timeout => f.write_str(TIMEOUT_ERROR_TEXT),
            AnthropicError::Builtin(e) => e.fmt(f),
            AnthropicError::Json(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for AnthropicError {}
/// `class_name()` is `type(e).__name__`:
/// `Status`: 400 BadRequestError, 401 AuthenticationError, 403 PermissionDeniedError, 404 NotFoundError,
/// 409 ConflictError, 413 RequestTooLargeError, 422 UnprocessableEntityError, 429 RateLimitError,
/// 529 OverloadedError, any other status >= 500 InternalServerError, the rest APIStatusError;
/// `Connection`: APIConnectionError; `Timeout`: APITimeoutError; `Builtin` and `Json`: the class of the
/// error inside (TypeError, UnicodeEncodeError, AttributeError, UnicodeDecodeError, JSONDecodeError).
impl crate::py::exceptions::PyException for AnthropicError {
    fn class_name(&self) -> &str {
        match self {
            AnthropicError::Status { status_code, .. } => status_class(*status_code),
            AnthropicError::Connection => "APIConnectionError",
            AnthropicError::Timeout => "APITimeoutError",
            AnthropicError::Builtin(e) => e.class_name(),
            AnthropicError::Json(e) => e.class_name(),
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

// ---- seams for tests (the two names the probes replace in `anthropic._base_client`)

/// `time.sleep(seconds)` as the retry loop calls it.
pub type SleepFn = std::sync::Arc<dyn Fn(f64) + Send + Sync>;
/// `random()` as the retry loop calls it for the jitter: a number in `[0, 1)`.
pub type RandomFn = std::sync::Arc<dyn Fn() -> f64 + Send + Sync>;
/// The wait between two tries. Not set (the program): `std::thread::sleep`. A test sets a function that
/// records the seconds and returns at once.
pub static SLEEP: Patch<SleepFn> = Patch::new("anthropic._base_client.time.sleep");
/// The random number of the jitter: the wait is `min(0.5 * 2^n, 8) * (1 - 0.25 * random())`. Not set (the
/// program): a real random number. A test sets `|| 0.0` (the longest waits: 0.5, 1.0) or `|| 1.0` (the
/// shortest: 0.375, 0.75).
pub static RANDOM: Patch<RandomFn> = Patch::new("anthropic._base_client.random");

// ---- private: the client's pieces

/// The logger of the SDK's retry lines.
static BASE_CLIENT_LOG: Logger = Logger::new("anthropic._base_client");
/// The logger of httpx's request lines.
static HTTPX_LOG: Logger = Logger::new("httpx");

/// Trust roots: the Mozilla list, as Python's certifi, added to the system store.
fn mozilla_roots() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
        .collect()
}

/// `type(e).__name__` of a status error.
fn status_class(status_code: u16) -> &'static str {
    match status_code {
        400 => "BadRequestError",
        401 => "AuthenticationError",
        403 => "PermissionDeniedError",
        404 => "NotFoundError",
        409 => "ConflictError",
        413 => "RequestTooLargeError",
        422 => "UnprocessableEntityError",
        429 => "RateLimitError",
        529 => "OverloadedError",
        code if code >= 500 => "InternalServerError",
        _ => "APIStatusError",
    }
}

/// The SDK's `_prepare_url` plus httpx's `params=`: the base path gets a trailing slash and `v1/models`
/// (bytes glued, no RFC 3986 resolution), then the query is replaced by `limit=..`. A base URL that has a
/// query (also an empty one) keeps its path and loses the endpoint. `None`: no http(s) URL (Python finds
/// that out when it sends).
fn models_url(base: &str, limit: u32) -> Option<Url> {
    let scheme_ok = |prefix: &str| {
        base.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if !scheme_ok("http://") && !scheme_ok("https://") {
        return None;
    }
    let mut url = Url::parse(base).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if url.query().is_none() {
        let mut path = url.path().to_string();
        if !path.ends_with('/') {
            path.push('/');
        }
        path.push_str("v1/models");
        url.set_path(&path);
    }
    url.set_query(Some(&format!("limit={limit}")));
    url.set_fragment(None);
    Some(url)
}

/// Python's escape of one character in a codec error: `\xNN`, `\uNNNN` or `\UNNNNNNNN`.
fn char_escape(c: char) -> String {
    let n = c as u32;
    if n < 0x100 {
        format!("\\x{n:02x}")
    } else if n < 0x10000 {
        format!("\\u{n:04x}")
    } else {
        format!("\\U{n:08x}")
    }
}

/// `value.encode("ascii")` as httpx does it for a header value: the UnicodeEncodeError of the first run of
/// characters that are not ASCII (positions in code points), or `None` when the value is ASCII.
fn ascii_error(value: &str) -> Option<BuiltinError> {
    let chars: Vec<char> = value.chars().collect();
    let start = chars.iter().position(|c| !c.is_ascii())?;
    let end = chars[start..]
        .iter()
        .position(|c| c.is_ascii())
        .map_or(chars.len(), |n| start + n);
    let what = if end - start == 1 {
        format!(
            "character '{}' in position {start}",
            char_escape(chars[start])
        )
    } else {
        format!("characters in position {start}-{}", end - 1)
    };
    Some(BuiltinError::UnicodeEncodeError(format!(
        "'ascii' codec can't encode {what}: ordinal not in range(128)"
    )))
}

/// What h11 lets through as a header value: empty, or no NUL / CR / LF / FF / VT anywhere and no space or
/// tab at either end.
fn h11_value_ok(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if value
        .chars()
        .any(|c| matches!(c, '\0' | '\n' | '\r' | '\x0c' | '\x0b'))
    {
        return false;
    }
    let edge_ok = |c: Option<char>| !matches!(c, Some(' ' | '\t'));
    edge_ok(value.chars().next()) && edge_ok(value.chars().last())
}

/// How the auth headers can go out.
enum AuthValues {
    /// As reqwest values, marked sensitive.
    Reqwest(Vec<(HeaderName, HeaderValue)>),
    /// h11 sends them, but `HeaderValue` refuses a byte in one (a control byte such as `\x01` or `\x7f`):
    /// they go out on the plain-socket path (`raw`).
    Raw,
    /// One cannot go out (h11's rule): every try fails with no answer, as in Python.
    Refused,
}

/// The auth headers checked by h11's rule, then made into reqwest values when `HeaderValue` takes them.
fn header_values(headers: &[(&'static str, String)]) -> AuthValues {
    if !headers.iter().all(|(_, value)| h11_value_ok(value)) {
        return AuthValues::Refused;
    }
    let mut values = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let name = if *name == "Authorization" {
            AUTHORIZATION
        } else {
            HeaderName::from_static("x-api-key")
        };
        let Ok(mut value) = HeaderValue::from_str(value) else {
            return AuthValues::Raw;
        };
        value.set_sensitive(true);
        values.push((name, value));
    }
    AuthValues::Reqwest(values)
}

/// How `models_list` sends its tries.
enum Plan {
    /// On reqwest.
    Reqwest(
        Url,
        Vec<(HeaderName, HeaderValue)>,
        reqwest::blocking::Client,
    ),
    /// On the plain-socket path (`raw`): an auth value `HeaderValue` refuses.
    Raw(Url),
    /// Nothing can be sent: every try fails with no answer.
    Fail,
}

/// What one try gave.
enum Outcome {
    /// No answer (send or body read failed, or nothing could be sent); `timed_out` when it ran out of time.
    NoAnswer { timed_out: bool },
    /// The last answer after the redirects, with its whole body.
    Answer {
        status: StatusCode,
        headers: HeaderMap,
        body: Vec<u8>,
    },
}

/// One GET with the auth headers; the body is read inside the try (httpx reads it inside `send`).
fn try_once(
    client: &reqwest::blocking::Client,
    url: &Url,
    values: &[(HeaderName, HeaderValue)],
) -> Outcome {
    let mut request = client.get(url.clone());
    for (name, value) in values {
        request = request.header(name.clone(), value.clone());
    }
    let response = match request.send() {
        Ok(response) => response,
        Err(e) => {
            return Outcome::NoAnswer {
                timed_out: e.is_timeout(),
            }
        }
    };
    let status = response.status();
    HTTPX_LOG.info(&format!(
        "HTTP Request: GET {} \"{:?} {} {}\"",
        response.url(),
        response.version(),
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    ));
    let headers = response.headers().clone();
    let body = if status.is_success() {
        response.bytes().map(|b| b.to_vec())
    } else {
        // httpx's `.text`: the charset of the content type, UTF-8 when none, bad bytes replaced.
        match python_charset(&headers) {
            Some(charset) => response.bytes().map(|b| charset.decode(&b).into_bytes()),
            None => response.text().map(String::into_bytes),
        }
    };
    match body {
        Ok(body) => Outcome::Answer {
            status,
            headers,
            body,
        },
        Err(e) => Outcome::NoAnswer {
            timed_out: e.is_timeout(),
        },
    }
}

/// A charset whose Python codec and WHATWG label (what reqwest's `text()` follows) disagree, or no charset.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Charset {
    Utf8,
    Latin1,
    Ascii,
}

impl Charset {
    /// `bytes.decode(codec, errors="replace")`.
    fn decode(self, bytes: &[u8]) -> String {
        match self {
            Charset::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
            Charset::Latin1 => crate::py::text::decode_latin1(bytes),
            Charset::Ascii => bytes
                .iter()
                .map(|&b| {
                    if b.is_ascii() {
                        char::from(b)
                    } else {
                        char::REPLACEMENT_CHARACTER
                    }
                })
                .collect(),
        }
    }
}

/// The charset of the content type when the facade decodes the error body itself: none given (UTF-8),
/// or one of Python's names for UTF-8, latin-1 and ASCII (WHATWG reads latin-1 and ASCII as
/// windows-1252, and does not know `latin-1` or `utf_8`). `None`: reqwest's `text()` decodes it.
fn python_charset(headers: &HeaderMap) -> Option<Charset> {
    let content_type = header_text(headers, CONTENT_TYPE.as_str()).unwrap_or_default();
    let charset = content_type.split(';').skip(1).find_map(|param| {
        let (name, value) = param.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches('"').to_string())
    });
    let Some(charset) = charset else {
        return Some(Charset::Utf8);
    };
    // encodings.normalize_encoding: lower case, runs of other characters than letters, digits and `.`
    // become one `_`.
    let mut name = String::new();
    for c in charset.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '.' {
            name.push(c);
        } else if !name.is_empty() && !name.ends_with('_') {
            name.push('_');
        }
    }
    let name = name.trim_end_matches('_');
    match name {
        "utf_8" | "utf8" | "u8" | "utf" | "utf8_ucs2" | "utf8_ucs4" | "cp65001" => {
            Some(Charset::Utf8)
        }
        "latin_1" | "latin1" | "latin" | "l1" | "iso8859_1" | "iso_8859_1" | "iso_8859_1_1987"
        | "iso8859" | "8859" | "cp819" | "ibm819" | "csisolatin1" | "iso_ir_100" => {
            Some(Charset::Latin1)
        }
        "ascii" | "us_ascii" | "us" | "646" | "cp367" | "ibm367" | "csascii" | "iso646_us"
        | "iso_ir_6" | "ansi_x3.4_1968" | "ansi_x3_4_1968" | "ansi_x3.4_1986"
        | "iso_646.irv_1991" => Some(Charset::Ascii),
        _ => None,
    }
}

/// `response.headers.get(name)` of httpx: the values of every header of that name joined by `, `, each
/// decoded as UTF-8, else latin-1.
fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let values: Vec<String> = headers
        .get_all(name)
        .iter()
        .map(|v| match std::str::from_utf8(v.as_bytes()) {
            Ok(text) => text.to_string(),
            Err(_) => crate::py::text::decode_latin1(v.as_bytes()),
        })
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values.join(", "))
    }
}

/// `_should_retry`: `x-should-retry: true|false` (these exact words) decides; else 408, 409, 429, >= 500.
fn should_retry(status: StatusCode, headers: &HeaderMap) -> bool {
    match header_text(headers, "x-should-retry").as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => matches!(status.as_u16(), 408 | 409 | 429) || status.as_u16() >= 500,
    }
}

/// Python's `float(text)`: surrounding white space stripped, `_` allowed between two digits.
fn py_float(text: &str) -> Option<f64> {
    let text = crate::py::text::strip(text);
    let chars: Vec<char> = text.chars().collect();
    let mut cleaned = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            let digit_before = i > 0 && chars[i - 1].is_ascii_digit();
            let digit_after = chars.get(i + 1).is_some_and(|d| d.is_ascii_digit());
            if !(digit_before && digit_after) {
                return None;
            }
        } else {
            cleaned.push(c);
        }
    }
    cleaned.parse::<f64>().ok()
}

/// Days from 1970-01-01 to a civil date (proleptic Gregorian).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `email.utils.mktime_tz(parsedate_tz(text))` for the forms an HTTP date takes:
/// `[Day, ]DD Mon YYYY HH:MM[:SS] <zone>`, zone `GMT`, `UT`, `UTC`, `Z` or `+HHMM` / `-HHMM`.
fn parse_http_date(text: &str) -> Option<f64> {
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let mut tokens: Vec<&str> = text.split_whitespace().collect();
    if let Some(first) = tokens.first() {
        let name = first.trim_end_matches(',').to_ascii_lowercase();
        if first.ends_with(',') || DAYS.iter().any(|d| name.starts_with(d)) {
            tokens.remove(0);
        }
    }
    let [day, month, year, clock, zone] = tokens.as_slice() else {
        return None;
    };
    let day: i64 = day.parse().ok()?;
    let month_name = month.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| month_name.starts_with(m))? as i64 + 1;
    let mut year: i64 = year.parse().ok()?;
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let parts: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let hour: i64 = parts[0].parse().ok()?;
    let minute: i64 = parts[1].parse().ok()?;
    let second: i64 = match parts.get(2) {
        Some(s) => s.parse().ok()?,
        None => 0,
    };
    let offset: i64 = match zone.to_ascii_uppercase().as_str() {
        "GMT" | "UT" | "UTC" | "Z" => 0,
        z if z.len() == 5
            && (z.starts_with('+') || z.starts_with('-'))
            && z[1..].bytes().all(|b| b.is_ascii_digit()) =>
        {
            let hh: i64 = z[1..3].parse().ok()?;
            let mm: i64 = z[3..5].parse().ok()?;
            let sign = if z.starts_with('-') { -1 } else { 1 };
            sign * (hh * 3600 + mm * 60)
        }
        _ => return None,
    };
    if !(1..=31).contains(&day) {
        return None;
    }
    let epoch =
        days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset;
    Some(epoch as f64)
}

/// `_parse_retry_after_header` with the clock given: `retry-after-ms` / 1000 when it reads as a float (and
/// then nothing else), else `retry-after` as a float, else `retry-after` as an HTTP date minus `now`.
fn retry_after_at(headers: &HeaderMap, now: f64) -> Option<f64> {
    if let Some(ms) = header_text(headers, "retry-after-ms")
        .as_deref()
        .and_then(py_float)
    {
        return Some(ms / 1000.0);
    }
    let text = header_text(headers, "retry-after")?;
    if let Some(seconds) = py_float(&text) {
        return Some(seconds);
    }
    parse_http_date(&text).map(|date| date - now)
}

/// `random.random()` for the jitter: a test's value, else a number in `[0, 1)` from 48 random bits.
fn random() -> f64 {
    if let Some(random) = RANDOM.get() {
        return random();
    }
    let hex = crate::py::random::uuid4_hex();
    let bits = u64::from_str_radix(&hex[..12], 16).unwrap_or(0);
    bits as f64 / (1u64 << 48) as f64
}

/// `_calculate_retry_timeout`: a `retry-after` in (0, 60] s, else `min(0.5 * 2^n, 8) * (1 - 0.25 * random())`.
fn retry_timeout(retries_taken: u32, headers: Option<&HeaderMap>) -> f64 {
    if let Some(wait) = headers.and_then(|h| retry_after_at(h, crate::py::datetime::time())) {
        if wait > 0.0 && wait <= 60.0 {
            return wait;
        }
    }
    let nb_retries = retries_taken.min(1000) as i32;
    let sleep_seconds = (INITIAL_RETRY_DELAY * 2f64.powi(nb_retries)).min(MAX_RETRY_DELAY);
    let timeout = sleep_seconds * (1.0 - 0.25 * random());
    timeout.max(0.0)
}

/// `_sleep_for_retry`: the wait, its log line, then the sleep (through the test seam).
fn sleep_for_retry(retries_taken: u32, headers: Option<&HeaderMap>) {
    let wait = retry_timeout(retries_taken, headers);
    BASE_CLIENT_LOG.info(&format!(
        "Retrying request to /v1/models in {wait:.6} seconds"
    ));
    match SLEEP.get() {
        Some(sleep) => sleep(wait),
        None => std::thread::sleep(Duration::from_secs_f64(wait)),
    }
}

/// `_make_status_error_from_response`: `Error code: <status> - <str(json body)>`, else the stripped body
/// alone, else `Error code: <status>`.
fn status_error(status_code: u16, text: &str) -> AnthropicError {
    let body = crate::py::text::strip(text);
    let message = match crate::py::json::loads(body) {
        Ok(value) => format!(
            "Error code: {status_code} - {}",
            crate::py::fmt::str_value(&value)
        ),
        Err(_) if body.is_empty() => format!("Error code: {status_code}"),
        Err(_) => body.to_string(),
    };
    AnthropicError::Status {
        status_code,
        message,
    }
}

/// `type(value).__name__` of a parsed JSON value.
fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `response.json()`: a UTF-8 BOM dropped, strict UTF-8, then `json.loads`.
fn parse_json_body(body: &[u8]) -> Result<Value, AnthropicError> {
    let bytes = body
        .strip_prefix(b"\xef\xbb\xbf".as_slice())
        .unwrap_or(body);
    let text = crate::py::text::decode_utf8(bytes, crate::py::text::Errors::Strict)
        .map_err(AnthropicError::Builtin)?;
    crate::py::json::loads(&text).map_err(AnthropicError::Json)
}

/// The page of a 2xx answer: any JSON object passes; another JSON value, or a body that is no JSON under
/// a content type that is not JSON, fails as `_set_private_attributes` on it; a JSON content type with a
/// body that is no JSON gives the decode error.
fn check_success_body(headers: &HeaderMap, body: &[u8]) -> Result<(), AnthropicError> {
    let content_type =
        header_text(headers, CONTENT_TYPE.as_str()).unwrap_or_else(|| "*".to_string());
    let json_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .ends_with("json");
    let type_name = match parse_json_body(body) {
        Ok(Value::Object(_)) => return Ok(()),
        Ok(value) => json_type_name(&value),
        Err(e) if json_type => return Err(e),
        Err(_) => "str",
    };
    Err(AnthropicError::Builtin(BuiltinError::AttributeError(
        format!("'{type_name}' object has no attribute '_set_private_attributes'"),
    )))
}

mod raw;

#[cfg(test)]
mod tests;
