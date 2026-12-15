//! The transport of the facade: the URL, the header rules, the reqwest client, one try, the retry loop,
//! `retry-after`, the check of a 2xx answer. Private to the facade.

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT,
};
use reqwest::{redirect, StatusCode, Url};
use serde_json::Value;

use super::{OpenAIError, INITIAL_RETRY_DELAY, MAX_REDIRECTS, MAX_RETRY_DELAY, RANDOM, SLEEP};
use crate::py::exceptions::BuiltinError;
use crate::py::logging::Logger;
use crate::py::text::Errors;

/// The logger of the SDK's retry lines.
static BASE_CLIENT_LOG: Logger = Logger::new("openai._base_client");
/// The logger of httpx's request lines.
static HTTPX_LOG: Logger = Logger::new("httpx");

// ---- the URL

/// What the request URL does with the query of the base URL.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Query {
    /// `OpenAI`: the query of the base URL is kept.
    Keep,
    /// `AzureOpenAI`: the query is replaced by this one (also by nothing).
    Replace(Option<String>),
}

/// The base URL parsed as httpx sends it: `None` unless it starts with `http://` or `https://` (letters in
/// any case) and parses.
fn parse_base(base: &str) -> Option<Url> {
    let scheme_ok = |prefix: &str| {
        base.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if !scheme_ok("http://") && !scheme_ok("https://") {
        return None;
    }
    let url = Url::parse(base).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// The URL of one request: the base glued with the endpoint, not resolved. `None`: no http(s) URL.
pub(super) fn request_url(base: &str, endpoint: &str, query: Query) -> Option<reqwest::Url> {
    let mut url = parse_base(base)?;
    let mut raw = url.path().to_string();
    if let Some(q) = url.query() {
        raw.push('?');
        raw.push_str(q);
    }
    if !raw.ends_with('/') {
        raw.push('/');
    }
    raw.push_str(endpoint.trim_start_matches('/'));
    let raw = raw.split('#').next().unwrap_or("");
    let (path, q) = match raw.split_once('?') {
        Some((path, q)) => (path, Some(q)),
        None => (raw, None),
    };
    url.set_path(path);
    url.set_query(q);
    url.set_fragment(None);
    if let Query::Replace(q) = query {
        url.set_query(q.as_deref());
    }
    Some(url)
}

/// `"/deployments" in str(self.base_url.path)` of `AzureOpenAI`: the decoded path of the base URL holds
/// the text (case matters). A base URL that is no http(s) URL holds nothing.
pub(super) fn base_path_has_deployments(base: &str) -> bool {
    parse_base(base)
        .is_some_and(|url| crate::py::urlparse::unquote(url.path()).contains("/deployments"))
}

/// `str(client.base_url)`: the text with the `/` httpx adds after its path (and query), the fragment put
/// back. A text with nothing after `scheme://host[:port]`, and the empty text, stay as they are.
pub(super) fn shown_base_url(text: &str) -> String {
    let (main, fragment) = match text.find('#') {
        Some(i) => (&text[..i], &text[i..]),
        None => (text, ""),
    };
    let rest = match main.find("://") {
        Some(i) => main[i + 3..].find(['/', '?']).map(|j| i + 3 + j),
        None if main.is_empty() => None,
        None => Some(0),
    };
    let mut out = main.to_string();
    if let Some(start) = rest {
        if out[start..].starts_with('?') {
            out.insert(start, '/');
        }
        if !out.ends_with('/') {
            out.push('/');
        }
    }
    out.push_str(fragment);
    out
}

// ---- the headers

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
pub(super) fn ascii_error(value: &str) -> Option<BuiltinError> {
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

/// The headers of a request as reqwest values; `Authorization` and `api-key` marked sensitive. `None` when
/// one cannot go out (h11's rule, then `HeaderValue`'s own): every try then fails with no answer.
fn header_values(headers: &[(&'static str, String)]) -> Option<Vec<(HeaderName, HeaderValue)>> {
    let mut values = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        if !h11_value_ok(value) {
            return None;
        }
        let name = match *name {
            "Authorization" => AUTHORIZATION,
            other => HeaderName::from_bytes(other.to_ascii_lowercase().as_bytes()).ok()?,
        };
        let mut value = HeaderValue::from_str(value).ok()?;
        if name == AUTHORIZATION || name.as_str() == "api-key" {
            value.set_sensitive(true);
        }
        values.push((name, value));
    }
    Some(values)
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

// ---- the reqwest client

/// What a client value fixes for every request it sends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Settings {
    pub(super) user_agent: &'static str,
    pub(super) max_retries: u32,
    pub(super) timeout: Duration,
    pub(super) connect_timeout: Duration,
}

/// The reqwest client of one client value: built at its first request and kept (`None`: it could not be
/// built, every try fails with no answer).
pub(super) type HttpCell = OnceLock<Option<reqwest::blocking::Client>>;

/// Trust roots: the Mozilla list, as Python's certifi, added to the system store.
fn mozilla_roots() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
        .collect()
}

/// The client the SDK builds: `Accept` and its `User-Agent` on every request, the two time limits,
/// redirects followed, no compression asked for, the Mozilla roots next to the system store.
fn build_client(settings: &Settings) -> Option<reqwest::blocking::Client> {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(USER_AGENT, HeaderValue::from_static(settings.user_agent));
    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .connect_timeout(settings.connect_timeout)
        .timeout(settings.timeout)
        .redirect(redirect::Policy::limited(MAX_REDIRECTS))
        .gzip(false)
        .deflate(false)
        .brotli(false)
        .zstd(false)
        .tls_certs_merge(mozilla_roots())
        .build()
        .ok()
}

// ---- one request, with its retries

/// One call of the SDK: what is sent and where.
pub(super) struct Request {
    /// The body of a POST (`Content-Type: application/json`), or `None` for a GET.
    pub(super) body: Option<Vec<u8>>,
    /// The URL (`None`: no http(s) URL, every try fails with no answer).
    pub(super) url: Option<Url>,
    /// The headers of the client beside `Accept` and `User-Agent`, in the order of the non-ASCII check.
    pub(super) headers: Vec<(&'static str, String)>,
    /// The endpoint the retry line names (`/chat/completions`, `/models`).
    pub(super) endpoint: &'static str,
}

/// The 2xx answer of a call.
pub(super) struct Success {
    pub(super) content_type: Option<String>,
    pub(super) body: Vec<u8>,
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

/// One try: send, then read the whole body (httpx reads it inside `send`), and log the answer.
fn try_once(
    client: &reqwest::blocking::Client,
    url: &Url,
    values: &[(HeaderName, HeaderValue)],
    body: Option<&Vec<u8>>,
) -> Outcome {
    let (method, mut request) = match body {
        Some(bytes) => (
            "POST",
            client
                .post(url.clone())
                .header(CONTENT_TYPE, "application/json")
                .body(bytes.clone()),
        ),
        None => ("GET", client.get(url.clone())),
    };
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
        "HTTP Request: {method} {} \"{:?} {} {}\"",
        response.url(),
        response.version(),
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    ));
    let headers = response.headers().clone();
    match response.bytes() {
        Ok(bytes) => Outcome::Answer {
            status,
            headers,
            body: bytes.to_vec(),
        },
        Err(e) => Outcome::NoAnswer {
            timed_out: e.is_timeout(),
        },
    }
}

/// The SDK's `request` loop: the non-ASCII check of the headers first (no retry), then up to
/// `1 + max_retries` tries. No answer and the statuses `should_retry` names are tried again after a
/// wait; the last failure is the error. A 2xx answer is returned as it came.
pub(super) fn send(
    settings: &Settings,
    http: &HttpCell,
    request: &Request,
) -> Result<Success, OpenAIError> {
    for (_, value) in &request.headers {
        if let Some(err) = ascii_error(value) {
            return Err(OpenAIError::Builtin(err));
        }
    }
    // What Python finds out only when it sends: each of these makes every try fail with no answer.
    let client = http.get_or_init(|| build_client(settings)).as_ref();
    let prepared = match (&request.url, header_values(&request.headers), client) {
        (Some(url), Some(values), Some(client)) => Some((url, values, client)),
        _ => None,
    };
    let mut retries_taken: u32 = 0;
    loop {
        let remaining = settings.max_retries.saturating_sub(retries_taken);
        let outcome = match &prepared {
            Some((url, values, client)) => try_once(client, url, values, request.body.as_ref()),
            None => Outcome::NoAnswer { timed_out: false },
        };
        match outcome {
            Outcome::NoAnswer { timed_out } => {
                if remaining > 0 {
                    sleep_for_retry(request.endpoint, retries_taken, None);
                } else if timed_out {
                    return Err(OpenAIError::Timeout);
                } else {
                    return Err(OpenAIError::Connection);
                }
            }
            Outcome::Answer {
                status,
                headers,
                body,
            } => {
                if status.is_success() {
                    let content_type = header_text(&headers, CONTENT_TYPE.as_str());
                    return Ok(Success { content_type, body });
                }
                if remaining > 0 && should_retry(status, &headers) {
                    sleep_for_retry(request.endpoint, retries_taken, Some(&headers));
                } else {
                    return Err(OpenAIError::from_response(status.as_u16(), &body));
                }
            }
        }
        retries_taken += 1;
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

// ---- the waits

/// Python's `float(text)`: surrounding white space stripped, `_` allowed between two digits.
pub(super) fn py_float(text: &str) -> Option<f64> {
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
pub(super) fn parse_http_date(text: &str) -> Option<f64> {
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
pub(super) fn retry_after_at(headers: &HeaderMap, now: f64) -> Option<f64> {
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
pub(super) fn random() -> f64 {
    if let Some(random) = RANDOM.get() {
        return random();
    }
    let hex = crate::py::random::uuid4_hex();
    let bits = u64::from_str_radix(&hex[..12], 16).unwrap_or(0);
    bits as f64 / (1u64 << 48) as f64
}

/// `_calculate_retry_timeout`: a `retry-after` in (0, 60] s, else `min(0.5 * 2^n, 8) * (1 - 0.25 * random())`.
pub(super) fn retry_timeout(retries_taken: u32, headers: Option<&HeaderMap>) -> f64 {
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
fn sleep_for_retry(endpoint: &str, retries_taken: u32, headers: Option<&HeaderMap>) {
    let wait = retry_timeout(retries_taken, headers);
    BASE_CLIENT_LOG.info(&format!(
        "Retrying request to {endpoint} in {wait:.6} seconds"
    ));
    match SLEEP.get() {
        Some(sleep) => sleep(wait),
        None => std::thread::sleep(Duration::from_secs_f64(wait)),
    }
}

// ---- the answer

/// `type(value).__name__` of a parsed JSON value.
pub(super) fn json_type_name(value: &Value) -> &'static str {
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

/// The check of a 2xx answer: its body as JSON, or as text when the content type is not JSON.
pub(super) fn parse_success(
    content_type: Option<&str>,
    bytes: &[u8],
) -> Result<Value, OpenAIError> {
    let ct = content_type.map_or("*", |ct| ct.split(';').next().unwrap_or(""));
    let unmarked = bytes
        .strip_prefix(b"\xef\xbb\xbf".as_slice())
        .unwrap_or(bytes);
    let as_json = crate::py::text::decode_utf8(unmarked, Errors::Strict)
        .map_err(OpenAIError::Builtin)
        .and_then(|text| crate::py::json::loads(&text).map_err(OpenAIError::Json));
    if ct.ends_with("json") {
        return as_json;
    }
    match as_json {
        Ok(value) => Ok(value),
        Err(_) => Ok(Value::String(decode_replace(bytes))),
    }
}

/// `bytes.decode("utf-8", errors="replace")`.
pub(super) fn decode_replace(bytes: &[u8]) -> String {
    crate::py::text::decode_utf8(bytes, Errors::Replace)
        .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
}
