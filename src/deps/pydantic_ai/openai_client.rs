//! `OpenAIProvider` and the HTTP client of the OpenAI wire: what pydantic-ai's provider and the
//! `openai` package's `AsyncOpenAI` client do for one chat-completions request (the base URL and key,
//! the headers, the hidden retries, and how a failed request becomes a `ModelError`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::exceptions::{ModelError, OpenAIClientError};
use crate::py::json::DumpOptions;
use crate::py::logging::Logger;

/// The OpenAI client's `max_retries`: up to 3 sends of one request.
pub const OPENAI_MAX_RETRIES: u32 = 2;
/// Seconds: 5 to connect, 600 per read and per write.
pub const OPENAI_CONNECT_TIMEOUT: u64 = 5;
pub const OPENAI_READ_TIMEOUT: u64 = 600;

/// Seam of the tests: what waits between two sends. Called with the seconds. Not set (the installed
/// program): `tokio::time::sleep`. A test sets one that only records the seconds.
pub type SleepFn = std::sync::Arc<dyn Fn(f64) + Send + Sync>;
pub static SLEEP: crate::py::patch::Patch<SleepFn> =
    crate::py::patch::Patch::new("openai._base_client.AsyncAPIClient._sleep");

/// openai's `INITIAL_RETRY_DELAY` and `MAX_RETRY_DELAY` (seconds).
const INITIAL_RETRY_DELAY: f64 = 0.5;
const MAX_RETRY_DELAY: f64 = 8.0;

/// The message of `openai.OpenAIError` when no key can be found.
const MISSING_KEY: &str = "The api_key client option must be set either by passing api_key to the client or by setting the OPENAI_API_KEY environment variable";

/// The logger of `openai._base_client` (its one INFO line: the wait before a send is made again).
static LOG: Logger = Logger::new("openai._base_client");

/// The HTTP clients of one provider: one per tokio runtime that sent through it (an async client
/// belongs to the runtime it was first used on).
type Clients = Arc<Mutex<Vec<(tokio::runtime::Id, reqwest::Client)>>>;

/// `OpenAIProvider(base_url=, api_key=)`: where the OpenAI wire goes, and the HTTP client the library
/// builds for it. `Clone` shares it. `Send + Sync`. No HTTP client is built before the first request.
#[derive(Clone)]
pub struct OpenAIProvider {
    base_url: String,
    api_key: String,
    organization: Option<String>,
    project: Option<String>,
    clients: Clients,
}

impl std::fmt::Debug for OpenAIProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAIProvider")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl OpenAIProvider {
    /// base_url None: `$OPENAI_BASE_URL`, else `https://api.openai.com/v1`. api_key None: with a
    /// base_url given `$OPENAI_API_KEY`, else `api-key-not-set`; with no base_url given
    /// `$OPENAI_API_KEY`, else `Err(OpenAIClientError(..))`.
    pub fn new(
        base_url: Option<&str>,
        api_key: Option<&str>,
    ) -> Result<OpenAIProvider, OpenAIClientError> {
        // pydantic-ai: a base_url given and no key: the env key, else a placeholder (local servers).
        let api_key = match (base_url, api_key) {
            (_, Some(key)) => Some(key.to_string()),
            (Some(_), None) => Some(
                crate::py::env::var("OPENAI_API_KEY")
                    .unwrap_or_else(|| "api-key-not-set".to_string()),
            ),
            (None, None) => None,
        };
        // AsyncOpenAI(..): the key from the env, else an error; the base URL from the env, else the default.
        let api_key = match api_key.or_else(|| crate::py::env::var("OPENAI_API_KEY")) {
            Some(key) => key,
            None => return Err(OpenAIClientError(MISSING_KEY.to_string())),
        };
        let base_url = match base_url {
            Some(url) => url.to_string(),
            None => crate::py::env::var("OPENAI_BASE_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string()),
        };
        Ok(OpenAIProvider {
            base_url: enforce_trailing_slash(&base_url),
            api_key,
            organization: crate::py::env::var("OPENAI_ORG_ID"),
            project: crate::py::env::var("OPENAI_PROJECT_ID"),
            clients: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// The base URL as the client keeps it (a URL with a path gets a final `/`).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    /// `provider.name`: `openai`.
    pub fn name(&self) -> &'static str {
        "openai"
    }

    /// The headers of every request besides `Host` and `Content-Length`.
    pub fn request_headers(&self, retry_count: u32) -> Vec<(String, String)> {
        let mut headers = vec![
            ("Accept".to_string(), "application/json".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("User-Agent".to_string(), super::USER_AGENT.to_string()),
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key),
            ),
        ];
        if let Some(org) = &self.organization {
            headers.push(("OpenAI-Organization".to_string(), org.clone()));
        }
        if let Some(project) = &self.project {
            headers.push(("OpenAI-Project".to_string(), project.clone()));
        }
        headers.push((
            "x-stainless-retry-count".to_string(),
            retry_count.to_string(),
        ));
        headers.push((
            "x-stainless-read-timeout".to_string(),
            OPENAI_READ_TIMEOUT.to_string(),
        ));
        headers
    }

    /// POST `{base_url}chat/completions` with `body`, with the hidden retries of the OpenAI client.
    pub async fn post_chat_completions(
        &self,
        model_name: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, ModelError> {
        let url = if self.base_url.ends_with('/') {
            format!("{}chat/completions", self.base_url)
        } else {
            format!("{}/chat/completions", self.base_url)
        };
        let raw_body = crate::py::json::dumps(body, &DumpOptions::default().compact().unicode());
        let mut retries_taken = 0;
        loop {
            let remaining_retries = OPENAI_MAX_RETRIES - retries_taken;
            match self.send_once(&url, &raw_body, retries_taken).await {
                Err(failure) => {
                    if remaining_retries > 0 {
                        sleep_for_retry(retries_taken, None).await;
                        retries_taken += 1;
                        continue;
                    }
                    let message = match failure {
                        SendFailure::Timeout => "Request timed out.",
                        SendFailure::Connection => "Connection error.",
                    };
                    return Err(ModelError::api(model_name, message));
                }
                Ok(answer) if (200..300).contains(&answer.status) => return success_data(&answer),
                Ok(answer) => {
                    if remaining_retries > 0 && should_retry(&answer) {
                        sleep_for_retry(retries_taken, Some(&answer)).await;
                        retries_taken += 1;
                        continue;
                    }
                    return Err(status_error(&answer, model_name));
                }
            }
        }
    }
}

/// openai's `_sleep_for_retry`: the INFO line, then the wait (through the `SLEEP` seam).
async fn sleep_for_retry(retries_taken: u32, answer: Option<&Answer>) {
    let timeout = retry_timeout(retries_taken, answer);
    LOG.info(&format!(
        "Retrying request to /chat/completions in {timeout:.6} seconds"
    ));
    match SLEEP.get() {
        Some(sleep) => sleep(timeout),
        None => tokio::time::sleep(Duration::from_secs_f64(timeout)).await,
    }
}

/// The data of a 2xx answer as the OpenAI client reads it: a JSON content type is parsed (a body that
/// is not JSON is the `JSONDecodeError` of `response.json()`); any other content type is parsed when
/// it can be, else the text is given as it is.
fn success_data(answer: &Answer) -> Result<serde_json::Value, ModelError> {
    let content_type = answer.content_type.as_deref().unwrap_or("*");
    let content_type = content_type.split(';').next().unwrap_or("");
    if content_type.ends_with("json") {
        return crate::py::json::loads(&answer.text).map_err(ModelError::other);
    }
    Ok(crate::py::json::loads(&answer.text)
        .unwrap_or_else(|_| serde_json::Value::String(answer.text.clone())))
}

/// openai's `_make_status_error_from_response` and pydantic-ai's mapping of it: status >= 400 is a
/// ModelHTTPError with the `error` value of the JSON body (else the whole JSON, else the text); any
/// other status is a ModelAPIError with the client's message.
fn status_error(answer: &Answer, model_name: &str) -> ModelError {
    let err_text = answer.text.trim();
    let (body, err_msg) = match crate::py::json::loads(err_text) {
        Ok(value) => {
            let message = format!(
                "Error code: {} - {}",
                answer.status,
                crate::py::fmt::str_value(&value)
            );
            (value, message)
        }
        Err(_) => {
            let message = if err_text.is_empty() {
                format!("Error code: {}", answer.status)
            } else {
                err_text.to_string()
            };
            (serde_json::Value::String(err_text.to_string()), message)
        }
    };
    if answer.status >= 400 {
        let data = match body {
            serde_json::Value::Object(mut map) => map
                .shift_remove("error")
                .unwrap_or(serde_json::Value::Object(map)),
            other => other,
        };
        let data = match data {
            serde_json::Value::Null => None,
            other => Some(other),
        };
        return ModelError::http(answer.status, model_name, data);
    }
    ModelError::api(model_name, &err_msg)
}

/// httpx's `_enforce_trailing_slash` of the client's base URL: a path that does not end in `/` gets
/// one; a URL with no path (`http://x.example`) and an empty text stay as they are.
fn enforce_trailing_slash(url: &str) -> String {
    let path = match url.find("://") {
        Some(i) => {
            let rest = &url[i + 3..];
            rest.find('/').map(|j| &rest[j..]).unwrap_or("")
        }
        None => url,
    };
    if path.is_empty() || path.ends_with('/') {
        url.to_string()
    } else {
        format!("{url}/")
    }
}

/// The trust roots Python's clients use (certifi's Mozilla list), added to the system's store.
fn mozilla_roots() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
        .collect()
}

/// pydantic-ai's `create_async_http_client()` for the OpenAI wire: httpx speaks HTTP/1.1, does not
/// follow redirects, waits 5 s to connect and 600 s per read, and unpacks gzip.
fn build_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        // Every header is set per request (`request_headers`): the retry count changes between sends.
        .default_headers(reqwest::header::HeaderMap::new())
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(OPENAI_CONNECT_TIMEOUT))
        .read_timeout(Duration::from_secs(OPENAI_READ_TIMEOUT))
        .gzip(true)
        .deflate(false)
        .brotli(false)
        .zstd(false)
        .tls_certs_merge(mozilla_roots())
        .build()
}

/// How one send ended without an HTTP answer (httpx's TimeoutException or any other exception).
enum SendFailure {
    Timeout,
    Connection,
}

/// What one send got back: the status, the headers the retry logic reads, and the body.
struct Answer {
    status: u16,
    content_type: Option<String>,
    should_retry: Option<String>,
    retry_after_ms: Option<String>,
    retry_after: Option<String>,
    text: String,
}

impl OpenAIProvider {
    /// The HTTP client of the runtime that runs the caller (built on its first request there).
    fn client(&self) -> Result<reqwest::Client, SendFailure> {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return build_client().map_err(|_| SendFailure::Connection);
        };
        let id = handle.id();
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, client)) = clients.iter().find(|(rt, _)| *rt == id) {
            return Ok(client.clone());
        }
        let client = build_client().map_err(|_| SendFailure::Connection)?;
        clients.push((id, client.clone()));
        Ok(client)
    }

    /// One send of the request, the whole answer read (httpx reads it inside `send`).
    async fn send_once(
        &self,
        url: &str,
        raw_body: &str,
        retry_count: u32,
    ) -> Result<Answer, SendFailure> {
        let client = self.client()?;
        let mut request = client.post(url);
        for (name, value) in self.request_headers(retry_count) {
            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| SendFailure::Connection)?;
            let value = reqwest::header::HeaderValue::from_str(&value)
                .map_err(|_| SendFailure::Connection)?;
            request = request.header(name, value);
        }
        let response = request
            .body(raw_body.to_string())
            .send()
            .await
            .map_err(send_failure)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        };
        let status = response.status().as_u16();
        let content_type = header("content-type");
        let should_retry = header("x-should-retry");
        let retry_after_ms = header("retry-after-ms");
        let retry_after = header("retry-after");
        let bytes = response.bytes().await.map_err(send_failure)?;
        Ok(Answer {
            status,
            content_type,
            should_retry,
            retry_after_ms,
            retry_after,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }
}

fn send_failure(error: reqwest::Error) -> SendFailure {
    if error.is_timeout() {
        SendFailure::Timeout
    } else {
        SendFailure::Connection
    }
}

/// openai's `_should_retry` for an answer that is not a 2xx.
fn should_retry(answer: &Answer) -> bool {
    match answer.should_retry.as_deref() {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    matches!(answer.status, 408 | 409 | 429) || answer.status >= 500
}

/// openai's `_calculate_retry_timeout`: the server's wait when it gives one of at most 60 s, else
/// 0.5 s doubled per send made again, at most 8 s, times a random factor in (0.75, 1].
fn retry_timeout(retries_taken: u32, answer: Option<&Answer>) -> f64 {
    if let Some(after) = answer.and_then(parse_retry_after) {
        if after > 0.0 && after <= 60.0 {
            return after;
        }
    }
    let sleep_seconds =
        (INITIAL_RETRY_DELAY * 2f64.powi(retries_taken.min(1000) as i32)).min(MAX_RETRY_DELAY);
    let jitter = 1.0 - 0.25 * random_unit();
    let timeout = sleep_seconds * jitter;
    if timeout >= 0.0 {
        timeout
    } else {
        0.0
    }
}

/// openai's `_parse_retry_after_header`: `retry-after-ms` (milliseconds), else `retry-after` as
/// seconds, else as an HTTP date (seconds from now).
fn parse_retry_after(answer: &Answer) -> Option<f64> {
    if let Some(ms) = answer.retry_after_ms.as_deref().and_then(py_float) {
        return Some(ms / 1000.0);
    }
    let header = answer.retry_after.as_deref()?;
    if let Some(seconds) = py_float(header) {
        return Some(seconds);
    }
    let date = parse_http_date(header)?;
    Some(date - crate::py::datetime::time())
}

/// A random number in [0, 1) (Python's `random.random()`), from std's randomly keyed hasher.
fn random_unit() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// Python's `float(text)`: surrounding white space is allowed, so are `_` between digits, `inf`,
/// `infinity` and `nan` in any case with a sign; anything else is None (a `ValueError`).
fn py_float(text: &str) -> Option<f64> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let mut plain = String::with_capacity(text.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' {
            let digit_before = i > 0 && bytes[i - 1].is_ascii_digit();
            let digit_after = bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit());
            if !(digit_before && digit_after) {
                return None;
            }
            continue;
        }
        plain.push(b as char);
    }
    let unsigned = plain.trim_start_matches(['+', '-']);
    if plain.len() - unsigned.len() > 1 {
        return None;
    }
    let word = unsigned.to_ascii_lowercase();
    if word == "inf" || word == "infinity" || word == "nan" {
        let value = if word == "nan" {
            f64::NAN
        } else {
            f64::INFINITY
        };
        return Some(if plain.starts_with('-') {
            -value
        } else {
            value
        });
    }
    // Rust's parser takes the rest as Python does (digits, one point, an exponent), but not a word.
    if unsigned.is_empty()
        || !unsigned
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return None;
    }
    plain.parse::<f64>().ok()
}

/// `email.utils.mktime_tz(email.utils.parsedate_tz(text))`: the Unix time of an HTTP date
/// (`Wed, 21 Oct 2015 07:28:00 GMT`, also with a numeric zone, a two-digit year, no seconds, or in
/// asctime's order `Wed Oct 21 07:28:00 2015`). None when it is not such a date.
fn parse_http_date(text: &str) -> Option<f64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let month_of = |word: &str| {
        let word = word.to_ascii_lowercase();
        MONTHS
            .iter()
            .position(|m| word.starts_with(m))
            .map(|i| i as i64 + 1)
    };
    let mut words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    let first = words.first()?.to_ascii_lowercase();
    if first.ends_with(',') || DAYS.iter().any(|d| first.starts_with(d)) {
        words.remove(0);
    }
    // `21-Oct-2015` style: split the date part on '-'.
    if words.len() == 3 && words[0].matches('-').count() == 2 {
        let parts: Vec<String> = words[0].split('-').map(str::to_string).collect();
        words.splice(0..1, parts);
    }
    if words.len() < 4 {
        return None;
    }
    let (day, month, year, clock, zone) = if words[2].contains(':') {
        // asctime: Mon DD HH:MM:SS YYYY [zone]
        (
            words[1].clone(),
            words[0].clone(),
            words[3].clone(),
            words[2].clone(),
            words.get(4).cloned(),
        )
    } else if month_of(&words[0]).is_some() {
        (
            words[1].clone(),
            words[0].clone(),
            words[2].clone(),
            words[3].clone(),
            words.get(4).cloned(),
        )
    } else {
        (
            words[0].clone(),
            words[1].clone(),
            words[2].clone(),
            words[3].clone(),
            words.get(4).cloned(),
        )
    };
    let month = month_of(&month)?;
    let day: i64 = day.trim_end_matches(',').parse().ok()?;
    let mut year: i64 = year.trim_end_matches(',').parse().ok()?;
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let clock: Vec<i64> = clock
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<Vec<i64>>>()?;
    let (hour, minute, second) = match clock.as_slice() {
        [h, m] => (*h, *m, 0),
        [h, m, s] => (*h, *m, *s),
        _ => return None,
    };
    let offset = zone.as_deref().map(zone_offset).unwrap_or(0);
    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + hour * 3600 + minute * 60 + second - offset) as f64)
}

/// The offset in seconds of a zone of an e-mail date (`GMT`, `EST`, `+0200`, ..); unknown: 0.
fn zone_offset(zone: &str) -> i64 {
    let hours = match zone.to_ascii_uppercase().as_str() {
        "UT" | "UTC" | "GMT" | "Z" => 0,
        "AST" => -4,
        "ADT" => -3,
        "EST" => -5,
        "EDT" => -4,
        "CST" => -6,
        "CDT" => -5,
        "MST" => -7,
        "MDT" => -6,
        "PST" => -8,
        "PDT" => -7,
        _ => {
            let Ok(number) = zone.parse::<i64>() else {
                return 0;
            };
            let sign = if number < 0 { -1 } else { 1 };
            let number = number.abs();
            return sign * ((number / 100) * 3600 + (number % 100) * 60);
        }
    };
    hours * 3600
}

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};

    /// One request the local server got.
    #[derive(Debug, Clone)]
    struct Seen {
        request_line: String,
        /// Header names in lower case, in the order sent.
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        }
    }

    /// One scripted answer: status, extra headers, body.
    type Reply = (u16, Vec<(&'static str, &'static str)>, String);

    /// A few lines of HTTP/1.1 on 127.0.0.1: it answers each request with the next reply of the
    /// script (none left: a 500), keeps every request, and serves keep-alive connections.
    struct Server {
        port: u16,
        seen: Arc<Mutex<Vec<Seen>>>,
        script: Arc<Mutex<Vec<Reply>>>,
    }

    impl Server {
        fn start(script: Vec<Reply>) -> Server {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
            let port = listener
                .local_addr()
                .expect("a bound listener has an address")
                .port();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let script = Arc::new(Mutex::new(script));
            let (seen2, script2) = (seen.clone(), script.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (seen, script) = (seen2.clone(), script2.clone());
                    std::thread::spawn(move || serve(stream, seen, script));
                }
            });
            Server { port, seen, script }
        }

        fn base(&self) -> String {
            format!("http://127.0.0.1:{}/v1", self.port)
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }

        fn left(&self) -> usize {
            self.script.lock().unwrap().len()
        }
    }

    fn serve(stream: TcpStream, seen: Arc<Mutex<Vec<Seen>>>, script: Arc<Mutex<Vec<Reply>>>) {
        let mut writer = stream.try_clone().expect("a TCP stream can be cloned");
        let mut reader = BufReader::new(stream);
        loop {
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                return;
            }
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
                }
            }
            let length: usize = headers
                .iter()
                .find(|(n, _)| n == "content-length")
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; length];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            seen.lock().unwrap().push(Seen {
                request_line: request_line.trim_end().to_string(),
                headers,
                body,
            });
            let (status, extra, text) = {
                let mut script = script.lock().unwrap();
                if script.is_empty() {
                    (
                        500,
                        vec![],
                        r#"{"error": {"message": "no script"}}"#.to_string(),
                    )
                } else {
                    script.remove(0)
                }
            };
            let mut head = format!("HTTP/1.1 {status} Status\r\n");
            if !extra.iter().any(|(n, _)| *n == "content-type") {
                head.push_str("content-type: application/json\r\n");
            }
            for (name, value) in &extra {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str(&format!("content-length: {}\r\n\r\n", text.len()));
            if writer.write_all(head.as_bytes()).is_err()
                || writer.write_all(text.as_bytes()).is_err()
            {
                return;
            }
        }
    }

    fn ok_reply(body: serde_json::Value) -> Reply {
        (200, vec![], body.to_string())
    }

    /// Sets `SLEEP` to a function that keeps the seconds; the guard and the list.
    fn record_sleeps() -> (crate::py::patch::PatchGuard, Arc<Mutex<Vec<f64>>>) {
        let waits = Arc::new(Mutex::new(Vec::new()));
        let kept = waits.clone();
        let guard = SLEEP.set(Arc::new(move |seconds| kept.lock().unwrap().push(seconds)));
        (guard, waits)
    }

    fn provider(server: &Server) -> OpenAIProvider {
        OpenAIProvider::new(Some(&server.base()), Some("test-key")).expect("a key is given")
    }

    #[test]
    fn test_provider_base_url_and_key() {
        let _env = crate::py::env::isolate();
        for name in [
            "OPENAI_BASE_URL",
            "OPENAI_API_KEY",
            "OPENAI_ORG_ID",
            "OPENAI_PROJECT_ID",
        ] {
            crate::py::env::remove(name);
        }
        let seen = |base: Option<&str>, key: Option<&str>| {
            let p = OpenAIProvider::new(base, key).expect("a key can be found");
            (p.base_url().to_string(), p.api_key().to_string())
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            seen(None, Some("k")),
            pair("https://api.openai.com/v1/", "k")
        );
        assert_eq!(seen(Some(""), Some("k")), pair("", "k"));
        assert_eq!(
            seen(Some("http://x.example/v1"), None),
            pair("http://x.example/v1/", "api-key-not-set")
        );
        assert_eq!(
            seen(Some("http://x.example/v1"), Some("")),
            pair("http://x.example/v1/", "")
        );
        assert_eq!(
            seen(Some("http://x.example"), Some("k")),
            pair("http://x.example", "k")
        );
        assert_eq!(
            seen(Some("http://x.example/v1/"), Some("k")),
            pair("http://x.example/v1/", "k")
        );
        let error = OpenAIProvider::new(None, None).expect_err("no key anywhere");
        assert_eq!(error.class_name(), "OpenAIError");
        assert_eq!(
            error.to_string(),
            "The api_key client option must be set either by passing api_key to the client or by setting the OPENAI_API_KEY environment variable"
        );

        crate::py::env::set("OPENAI_BASE_URL", "http://env.example/v1");
        assert_eq!(seen(None, Some("k")), pair("http://env.example/v1/", "k"));
        crate::py::env::remove("OPENAI_BASE_URL");
        crate::py::env::set("OPENAI_API_KEY", "env-key");
        assert_eq!(
            seen(Some("http://x.example/v1"), None),
            pair("http://x.example/v1/", "env-key")
        );
        assert_eq!(
            seen(None, None),
            pair("https://api.openai.com/v1/", "env-key")
        );

        let p = OpenAIProvider::new(Some("http://x.example/v1"), Some("k")).unwrap();
        assert_eq!(p.name(), "openai");
    }

    #[tokio::test]
    async fn test_request_headers_and_raw_body() {
        let _env = crate::py::env::isolate();
        crate::py::env::remove("OPENAI_ORG_ID");
        crate::py::env::remove("OPENAI_PROJECT_ID");
        let answer = json!({"id": "chatcmpl-1", "object": "chat.completion", "choices": []});
        let server = Server::start(vec![
            ok_reply(answer.clone()),
            (
                200,
                vec![("content-type", "text/plain")],
                "upstream says hello".to_string(),
            ),
            (
                200,
                vec![("content-type", "text/plain")],
                r#"{"a": 1}"#.to_string(),
            ),
            (
                200,
                vec![("content-type", "application/json; charset=utf-8")],
                "not json".to_string(),
            ),
        ]);
        let p = provider(&server);
        let header_names = |h: Vec<(String, String)>| {
            h.into_iter()
                .map(|(n, v)| format!("{n}: {v}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            header_names(p.request_headers(0)),
            [
                "Accept: application/json",
                "Content-Type: application/json",
                "User-Agent: pydantic-ai/1.107.7",
                "Authorization: Bearer test-key",
                "x-stainless-retry-count: 0",
                "x-stainless-read-timeout: 600",
            ]
        );

        let body = json!({"messages": [{"role": "user", "content": "hé \"x\""}], "model": "m", "stream": false});
        assert_eq!(p.post_chat_completions("m", &body).await.unwrap(), answer);
        let seen = server.seen();
        assert_eq!(seen.len(), 1);
        let sent = &seen[0];
        assert_eq!(sent.request_line, "POST /v1/chat/completions HTTP/1.1");
        assert_eq!(
            String::from_utf8(sent.body.clone()).unwrap(),
            r#"{"messages":[{"role":"user","content":"hé \"x\""}],"model":"m","stream":false}"#
        );
        assert_eq!(sent.header("accept"), Some("application/json"));
        assert_eq!(sent.header("content-type"), Some("application/json"));
        assert_eq!(sent.header("user-agent"), Some("pydantic-ai/1.107.7"));
        assert_eq!(sent.header("authorization"), Some("Bearer test-key"));
        assert_eq!(sent.header("x-stainless-retry-count"), Some("0"));
        assert_eq!(sent.header("x-stainless-read-timeout"), Some("600"));
        assert_eq!(sent.header("accept-encoding"), Some("gzip"));
        assert_eq!(
            sent.header("content-length"),
            Some(sent.body.len().to_string().as_str())
        );
        assert_eq!(sent.header("openai-organization"), None);

        // A 2xx answer that is not JSON: the text; JSON under another content type: the JSON.
        assert_eq!(
            p.post_chat_completions("m", &body).await.unwrap(),
            json!("upstream says hello")
        );
        assert_eq!(
            p.post_chat_completions("m", &body).await.unwrap(),
            json!({"a": 1})
        );
        // A JSON content type with a body that is not JSON: response.json()'s JSONDecodeError.
        let error = p.post_chat_completions("m", &body).await.unwrap_err();
        assert_eq!(error.class_name(), "JSONDecodeError");
        assert_eq!(
            error.to_string(),
            "Expecting value: line 1 column 1 (char 0)"
        );

        // The organisation and project of the environment.
        crate::py::env::set("OPENAI_ORG_ID", "org-1");
        crate::py::env::set("OPENAI_PROJECT_ID", "proj-1");
        let p = OpenAIProvider::new(Some("http://x.example"), Some("k")).unwrap();
        assert_eq!(
            header_names(p.request_headers(2)),
            [
                "Accept: application/json",
                "Content-Type: application/json",
                "User-Agent: pydantic-ai/1.107.7",
                "Authorization: Bearer k",
                "OpenAI-Organization: org-1",
                "OpenAI-Project: proj-1",
                "x-stainless-retry-count: 2",
                "x-stainless-read-timeout: 600",
            ]
        );
    }

    #[tokio::test]
    async fn test_retries_and_waits() {
        let body = json!({"model": "m"});
        let boom = || {
            (
                500,
                vec![("retry-after-ms", "1")],
                r#"{"error": {"message": "boom"}}"#.to_string(),
            )
        };

        // 429, then an answer: the client waits as the server says and sends again.
        let (_sleep, waits) = record_sleeps();
        let server = Server::start(vec![
            (
                429,
                vec![("retry-after-ms", "1")],
                r#"{"error": {"message": "slow down"}}"#.to_string(),
            ),
            ok_reply(json!({"ok": true})),
        ]);
        let p = provider(&server);
        assert_eq!(
            p.post_chat_completions("main-model", &body).await.unwrap(),
            json!({"ok": true})
        );
        let counts: Vec<String> = server
            .seen()
            .iter()
            .map(|s| s.header("x-stainless-retry-count").unwrap().to_string())
            .collect();
        assert_eq!(counts, ["0", "1"]);
        assert_eq!(*waits.lock().unwrap(), [0.001]);

        // 500 every time: three sends, then the status error; the fourth answer is left.
        waits.lock().unwrap().clear();
        let server = Server::start(vec![boom(), boom(), boom(), boom()]);
        let error = provider(&server)
            .post_chat_completions("main-model", &body)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "status_code: 500, model_name: main-model, body: {'message': 'boom'}"
        );
        assert_eq!(server.seen().len(), 3);
        assert_eq!(server.left(), 1);
        assert_eq!(*waits.lock().unwrap(), [0.001, 0.001]);

        // No wait from the server: 0.5 s, then 1 s, each times a factor in (0.75, 1].
        waits.lock().unwrap().clear();
        let server = Server::start(vec![(503, vec![], "{}".to_string()); 3]);
        let error = provider(&server)
            .post_chat_completions("m", &body)
            .await
            .unwrap_err();
        assert_eq!(error.status_code(), Some(503));
        let w = waits.lock().unwrap().clone();
        assert_eq!(w.len(), 2);
        assert!(w[0] > 0.375 && w[0] <= 0.5, "{w:?}");
        assert!(w[1] > 0.75 && w[1] <= 1.0, "{w:?}");

        // retry-after in seconds (408) is used up to 60 s; more (409) falls back to the backoff.
        waits.lock().unwrap().clear();
        let server = Server::start(vec![
            (408, vec![("retry-after", "2")], "{}".to_string()),
            (409, vec![("retry-after", "120")], "{}".to_string()),
            ok_reply(json!({})),
        ]);
        provider(&server)
            .post_chat_completions("m", &body)
            .await
            .unwrap();
        let w = waits.lock().unwrap().clone();
        assert_eq!(w[0], 2.0);
        assert!(w[1] > 0.75 && w[1] <= 1.0, "{w:?}");

        // x-should-retry decides over the status.
        waits.lock().unwrap().clear();
        let server = Server::start(vec![
            (
                500,
                vec![("x-should-retry", "false")],
                r#"{"error": "no"}"#.to_string(),
            ),
            ok_reply(json!({})),
        ]);
        let error = provider(&server)
            .post_chat_completions("m", &body)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "status_code: 500, model_name: m, body: no"
        );
        assert_eq!(server.seen().len(), 1);
        let server = Server::start(vec![
            (
                400,
                vec![("x-should-retry", "true"), ("retry-after-ms", "5")],
                "{}".to_string(),
            ),
            ok_reply(json!({"x": 1})),
        ]);
        assert_eq!(
            provider(&server)
                .post_chat_completions("m", &body)
                .await
                .unwrap(),
            json!({"x": 1})
        );
        assert_eq!(*waits.lock().unwrap(), [0.005]);
    }

    #[test]
    fn retry_after_values_are_read_as_python_reads_them() {
        assert_eq!(py_float("1"), Some(1.0));
        assert_eq!(py_float(" 2 "), Some(2.0));
        assert_eq!(py_float("1_0"), Some(10.0));
        assert_eq!(py_float("1e1"), Some(10.0));
        assert_eq!(py_float("inf"), Some(f64::INFINITY));
        assert_eq!(py_float("abc"), None);
        assert_eq!(py_float(""), None);
        assert_eq!(py_float("1__0"), None);
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1445412480.0)
        );
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2015 07:28:00 +0200"),
            Some(1445405280.0)
        );
        assert_eq!(
            parse_http_date("Wed Oct 21 07:28:00 2015 GMT"),
            Some(1445412480.0)
        );
        assert_eq!(parse_http_date("21 Oct 15 07:28 EST"), Some(1445430480.0));
        assert_eq!(parse_http_date("soon"), None);
        let answer = |after: &str| Answer {
            status: 429,
            content_type: None,
            should_retry: None,
            retry_after_ms: None,
            retry_after: Some(after.to_string()),
            text: String::new(),
        };
        let in_30s = crate::py::datetime::time() + 30.0;
        let days = (in_30s / 86_400.0).floor() as i64;
        let secs = in_30s as i64 - days * 86_400;
        let (y, m, d) = civil_from_days(days);
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let date = format!(
            "{d:02} {} {y} {:02}:{:02}:{:02} GMT",
            MONTHS[m as usize - 1],
            secs / 3600,
            secs / 60 % 60,
            secs % 60
        );
        let wait = retry_timeout(0, Some(&answer(&date)));
        assert!(wait > 25.0 && wait <= 31.0, "{date}: {wait}");
    }

    /// The date of a day count from 1970-01-01 (for the test of an HTTP date).
    fn civil_from_days(z: i64) -> (i64, i64, i64) {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (yoe + era * 400 + i64::from(m <= 2), m, d)
    }

    #[tokio::test]
    async fn test_status_errors() {
        let body = json!({"model": "main-model"});
        let server = Server::start(vec![
            (400, vec![], r#"{"error": {"message": "cache_control not allowed", "type": "invalid_request_error", "code": "bad"}}"#.to_string()),
            (422, vec![("content-type", "text/plain")], "nope".to_string()),
            (401, vec![], r#"{"error": {"message": "bad key", "param": null, "ok": true, "n": 1.0}}"#.to_string()),
            (404, vec![], r#"{"detail": "no such model"}"#.to_string()),
            (400, vec![], r#"{"error": null}"#.to_string()),
            (403, vec![], "  ".to_string()),
        ]);
        let p = provider(&server);
        let mut errors = Vec::new();
        for _ in 0..6 {
            errors.push(
                p.post_chat_completions("main-model", &body)
                    .await
                    .unwrap_err(),
            );
        }
        let texts: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            texts,
            [
                "status_code: 400, model_name: main-model, body: {'message': 'cache_control not allowed', 'type': 'invalid_request_error', 'code': 'bad'}",
                "status_code: 422, model_name: main-model, body: nope",
                "status_code: 401, model_name: main-model, body: {'message': 'bad key', 'param': None, 'ok': True, 'n': 1.0}",
                "status_code: 404, model_name: main-model, body: {'detail': 'no such model'}",
                "status_code: 400, model_name: main-model, body: None",
                "status_code: 403, model_name: main-model, body: ",
            ]
        );
        for error in &errors {
            assert_eq!(error.class_name(), "ModelHTTPError");
            assert!(error.is_model_api_error());
        }
        let statuses: Vec<Option<u16>> = errors.iter().map(|e| e.status_code()).collect();
        assert_eq!(
            statuses,
            [
                Some(400),
                Some(422),
                Some(401),
                Some(404),
                Some(400),
                Some(403)
            ]
        );
        match &errors[0] {
            ModelError::ModelHTTPError {
                model_name, body, ..
            } => {
                assert_eq!(model_name, "main-model");
                assert_eq!(
                    body,
                    &Some(
                        json!({"message": "cache_control not allowed", "type": "invalid_request_error", "code": "bad"})
                    )
                );
            }
            other => panic!("not a ModelHTTPError: {other:?}"),
        }
        match &errors[4] {
            ModelError::ModelHTTPError { body, .. } => assert_eq!(body, &None),
            other => panic!("not a ModelHTTPError: {other:?}"),
        }
        assert_eq!(server.seen().len(), 6);
    }

    #[tokio::test]
    async fn test_redirect_is_not_followed() {
        let (_sleep, waits) = record_sleeps();
        let server = Server::start(vec![
            (
                307,
                vec![("location", "/v2/chat/completions")],
                String::new(),
            ),
            ok_reply(json!({"never": "asked for"})),
        ]);
        let p = provider(&server);
        let error = p
            .post_chat_completions("main-model", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.class_name(), "ModelAPIError");
        assert_eq!(error.to_string(), "Error code: 307");
        assert_eq!(error.status_code(), None);
        assert!(error.is_model_api_error());
        assert_eq!(server.seen().len(), 1);
        assert_eq!(server.left(), 1);
        assert!(waits.lock().unwrap().is_empty());

        // The client's message holds the body when there is one.
        let server = Server::start(vec![
            (
                302,
                vec![("location", "/x")],
                r#"{"a": [1, null]}"#.to_string(),
            ),
            (301, vec![("location", "/x")], " moved ".to_string()),
        ]);
        let p = provider(&server);
        let error = p.post_chat_completions("m", &json!({})).await.unwrap_err();
        assert_eq!(error.to_string(), "Error code: 302 - {'a': [1, None]}");
        let error = p.post_chat_completions("m", &json!({})).await.unwrap_err();
        assert_eq!(error.to_string(), "moved");
        assert_eq!(server.seen().len(), 2);
    }

    #[tokio::test]
    async fn test_connection_error() {
        let (_sleep, waits) = record_sleeps();
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
            listener
                .local_addr()
                .expect("a bound listener has an address")
                .port()
        };
        let p =
            OpenAIProvider::new(Some(&format!("http://127.0.0.1:{port}/v1")), Some("k")).unwrap();
        let error = p
            .post_chat_completions("main-model", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.class_name(), "ModelAPIError");
        assert_eq!(error.to_string(), "Connection error.");
        assert!(error.is_model_api_error());
        let w = waits.lock().unwrap().clone();
        assert_eq!(w.len(), 2);
        assert!(w[0] > 0.375 && w[0] <= 0.5, "{w:?}");
        assert!(w[1] > 0.75 && w[1] <= 1.0, "{w:?}");

        // An empty base URL: every send fails, as with httpx.
        waits.lock().unwrap().clear();
        let p = OpenAIProvider::new(Some(""), Some("k")).unwrap();
        let error = p.post_chat_completions("m", &json!({})).await.unwrap_err();
        assert_eq!(error.to_string(), "Connection error.");
        assert_eq!(waits.lock().unwrap().len(), 2);
    }
}
