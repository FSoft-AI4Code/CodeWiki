//! Facade for the Python library `google-genai` 1.70.0 (and the part of `google-auth` it calls).
//!
//! A rewrite of the part the source uses on reqwest (HTTP), google-cloud-auth (the tokens of Vertex AI,
//! behind `adc`), serde_json and tokio. The crates stay inside this module.

mod adc;
mod errors;
pub mod types;

pub use errors::GenaiError;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::Method;
use serde_json::Value;

use crate::py::logging::Logger;
use crate::py::patch::Patch;

/// `logging.getLogger("google_genai._api_client")`: the retry lines.
static LOGGER: Logger = Logger::new("google_genai._api_client");

// ---- constants

/// `HttpOptions(timeout=600_000)`: 600 s. Also sent as the header `x-server-timeout: 600`.
pub const TIMEOUT_MS: u64 = 600_000;
/// `HttpRetryOptions(attempts=3)`: three sends in all.
pub const RETRY_ATTEMPTS: u32 = 3;
/// The statuses of an API answer that are sent again (the library's default list).
pub const RETRY_STATUS_CODES: [u16; 6] = [408, 429, 500, 502, 503, 504];
/// API version of the Gemini API (library 1.70.0).
pub const GEMINI_API_VERSION: &str = "v1beta";
/// API version of Vertex AI (library 1.70.0).
pub const VERTEX_API_VERSION: &str = "v1beta1";
/// Default base URL of the Gemini API. Vertex AI's comes from the location (see `Client::base_url`).
pub const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/";
/// Value of the headers `user-agent` and `x-goog-api-client`.
pub const USER_AGENT: &str = "google-genai-sdk/1.70.0 codewiki-rust";

// ---- the client

/// `ValueError` of `genai.Client(api_key="")`.
const NO_API_KEY_TEXT: &str = "No API key was provided. Please pass a valid API key. Learn how to create an API key at https://ai.google.dev/gemini-api/docs/api-key.";

/// `TIMEOUT_MS` as a duration (httpx: each phase; aiohttp: the whole call).
const TIMEOUT: Duration = Duration::from_millis(TIMEOUT_MS);

/// The two ways the source builds `genai.Client`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    /// `Client(vertexai=False, api_key=key, http_options=..)`: the Gemini API.
    ApiKey(String),
    /// `Client(vertexai=True, project=.., location=.., http_options=..)`: Vertex AI with
    /// Application Default Credentials. Never an API key.
    Vertex { project: String, location: String },
}

/// `genai.Client`: one per credential set. `Clone` shares it (an `Arc` inside). `Send + Sync`.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

/// The mode of a client: the stripped key, or the Vertex AI project and location.
enum Mode {
    ApiKey { key: String },
    Vertex { project: String, location: String },
}

struct Inner {
    mode: Mode,
    /// The base URL as read at construction.
    base_url: String,
    /// The base URL came from the environment (`custom_base_url` of the library).
    custom_base_url: bool,
    /// `default_headers()` as header lines; a value that cannot be one is left out and is `bad_header`.
    headers: HeaderMap,
    /// The error the first request gives when a default header value cannot be sent (the key).
    bad_header: Option<GenaiError>,
    /// The sync side: made at the first sync call.
    sync_side: Mutex<Option<Arc<SyncSide>>>,
    /// The async side and the id of the runtime it belongs to.
    aio_side: Mutex<Option<(tokio::runtime::Id, Arc<Side>)>>,
}

/// Which HTTP library of Python a side stands for: httpx (sync) or aiohttp (async).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    Sync,
    Async,
}

impl Flavor {
    /// The name of the retried function in the library (it is in the retry log line).
    fn request_once_name(self) -> &'static str {
        match self {
            Flavor::Sync => "_request_once",
            Flavor::Async => "_async_request_once",
        }
    }
}

/// What belongs to ONE runtime: the HTTP client and the Vertex credentials.
struct Side {
    flavor: Flavor,
    http: reqwest::Client,
    /// Held while the first lookup runs (Python's `_auth_lock`); only a success is kept.
    credentials: tokio::sync::Mutex<Option<adc::Credentials>>,
}

impl Side {
    /// One builder, every choice stated.
    fn new(flavor: Flavor, headers: &HeaderMap) -> Result<Side, GenaiError> {
        let builder = reqwest::Client::builder().default_headers(headers.clone());
        let builder = match flavor {
            // httpx: 600 s for each phase, up to 20 redirects.
            Flavor::Sync => builder
                .connect_timeout(TIMEOUT)
                .read_timeout(TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(20)),
            // aiohttp: 600 s for the whole call, up to 10 redirects.
            Flavor::Async => builder
                .timeout(TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(10)),
        };
        let http = builder
            .gzip(false)
            .deflate(false)
            .brotli(false)
            .zstd(false)
            .tls_certs_merge(mozilla_roots())
            .build()
            .map_err(|e| transport_error(&e, flavor, false))?;
        Ok(Side {
            flavor,
            http,
            credentials: tokio::sync::Mutex::new(None),
        })
    }
}

/// The sync side: a current-thread runtime owned by the client, and its side.
struct SyncSide {
    runtime: Option<tokio::runtime::Runtime>,
    side: Side,
}

impl Drop for SyncSide {
    fn drop(&mut self) {
        // A plain drop of a runtime panics when it happens in async code.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// The trust roots of certifi: the Mozilla list, added to the system store.
fn mozilla_roots() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
        .collect()
}

impl Client {
    /// `genai.Client(..)`. The key is stripped of white space; an empty key is `GenaiError::Config`.
    /// Reads `GOOGLE_GEMINI_BASE_URL` (ApiKey) or `GOOGLE_VERTEX_BASE_URL` (Vertex) with
    /// `crate::py::env::var`, here and only here. Vertex: no credentials are looked up here.
    pub fn new(auth: Auth) -> Result<Client, GenaiError> {
        let (mode, base_url_var) = match auth {
            Auth::ApiKey(key) => {
                let key = crate::py::text::strip(&key).to_string();
                if key.is_empty() {
                    return Err(GenaiError::Config(NO_API_KEY_TEXT.to_string()));
                }
                (Mode::ApiKey { key }, "GOOGLE_GEMINI_BASE_URL")
            }
            Auth::Vertex { project, location } => {
                (Mode::Vertex { project, location }, "GOOGLE_VERTEX_BASE_URL")
            }
        };
        let custom = crate::py::env::var(base_url_var).filter(|value| !value.is_empty());
        let custom_base_url = custom.is_some();
        let base_url = custom.unwrap_or_else(|| default_base_url(&mode));
        let (headers, bad_header) = header_map(&default_header_lines(&mode));
        let inner = Inner {
            mode,
            base_url,
            custom_base_url,
            headers,
            bad_header,
            sync_side: Mutex::new(None),
            aio_side: Mutex::new(None),
        };
        Ok(Client {
            inner: Arc::new(inner),
        })
    }

    /// `client.vertexai`.
    pub fn vertexai(&self) -> bool {
        matches!(self.inner.mode, Mode::Vertex { .. })
    }

    /// The stripped key (ApiKey), else None.
    pub fn api_key(&self) -> Option<&str> {
        match &self.inner.mode {
            Mode::ApiKey { key } => Some(key),
            Mode::Vertex { .. } => None,
        }
    }

    /// `project` as given (Vertex), else None.
    pub fn project(&self) -> Option<&str> {
        match &self.inner.mode {
            Mode::Vertex { project, .. } => Some(project),
            Mode::ApiKey { .. } => None,
        }
    }

    /// `location` as given (Vertex), else None.
    pub fn location(&self) -> Option<&str> {
        match &self.inner.mode {
            Mode::Vertex { location, .. } => Some(location),
            Mode::ApiKey { .. } => None,
        }
    }

    /// The base URL as the library keeps it.
    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    /// `GEMINI_API_VERSION` or `VERTEX_API_VERSION`.
    pub fn api_version(&self) -> &'static str {
        match self.inner.mode {
            Mode::ApiKey { .. } => GEMINI_API_VERSION,
            Mode::Vertex { .. } => VERTEX_API_VERSION,
        }
    }

    /// The headers every request has besides the auth of Vertex AI, in the library's order.
    pub fn default_headers(&self) -> Vec<(String, String)> {
        default_header_lines(&self.inner.mode)
    }

    /// URL of `models.get(model)`.
    pub fn get_model_url(&self, model: &str) -> Result<String, GenaiError> {
        let path = self.t_model(model)?;
        Ok(self.url(&Method::GET, &path))
    }

    /// URL of `generate_content(model)`.
    pub fn generate_content_url(&self, model: &str) -> Result<String, GenaiError> {
        let path = format!("{}:generateContent", self.t_model(model)?);
        Ok(self.url(&Method::POST, &path))
    }

    /// `t_model` of the library: the resource name of a model.
    fn t_model(&self, model: &str) -> Result<String, GenaiError> {
        if model.is_empty() {
            return Err(GenaiError::Config("model is required.".to_string()));
        }
        if model.contains("..") || model.contains('?') || model.contains('&') {
            return Err(GenaiError::Config("invalid model parameter.".to_string()));
        }
        let name = match self.inner.mode {
            Mode::Vertex { .. } => {
                if model.starts_with("projects/")
                    || model.starts_with("models/")
                    || model.starts_with("publishers/")
                {
                    model.to_string()
                } else if let Some((publisher, model_id)) = model.split_once('/') {
                    format!("publishers/{publisher}/models/{model_id}")
                } else {
                    format!("publishers/google/models/{model}")
                }
            }
            Mode::ApiKey { .. } => {
                if model.starts_with("models/") || model.starts_with("tunedModels/") {
                    model.to_string()
                } else {
                    format!("models/{model}")
                }
            }
        };
        Ok(name)
    }

    /// `_build_request`: the project and location in front of a Vertex path (not for a GET of a
    /// base model), the API version, and `join_url_path` with the base URL.
    fn url(&self, method: &Method, path: &str) -> String {
        let mut path = path.to_string();
        let mut scoped = true;
        if let Mode::Vertex { project, location } = &self.inner.mode {
            let base_models =
                *method == Method::GET && path.starts_with("publishers/google/models");
            if !path.starts_with("projects/")
                && !base_models
                && (!project.is_empty() || !location.is_empty())
            {
                path = format!("projects/{project}/locations/{location}/{path}");
            }
            scoped = !self.inner.custom_base_url || (!project.is_empty() && !location.is_empty());
        }
        if !scoped {
            return self.inner.base_url.clone();
        }
        join_url_path(
            &self.inner.base_url,
            &format!("{}/{path}", self.api_version()),
        )
    }
}

/// `Client::default_headers` of a mode.
fn default_header_lines(mode: &Mode) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("user-agent".to_string(), USER_AGENT.to_string()),
        ("x-goog-api-client".to_string(), USER_AGENT.to_string()),
    ];
    if let Mode::ApiKey { key } = mode {
        headers.push(("x-goog-api-key".to_string(), key.clone()));
    }
    // `populate_server_timeout_header`: the time-out in whole seconds, rounded up.
    headers.push((
        "x-server-timeout".to_string(),
        TIMEOUT_MS.div_ceil(1000).to_string(),
    ));
    headers
}

/// The base URL of a mode when the environment gives none.
fn default_base_url(mode: &Mode) -> String {
    match mode {
        Mode::ApiKey { .. } => GEMINI_BASE_URL.to_string(),
        Mode::Vertex { location, .. } => match location.as_str() {
            "global" => "https://aiplatform.googleapis.com/".to_string(),
            "us" => "https://aiplatform.us.rep.googleapis.com/".to_string(),
            other => format!("https://{other}-aiplatform.googleapis.com/"),
        },
    }
}

/// `join_url_path`: one trailing `/` of the base's path is dropped, then `/` and the path; the query
/// and the fragment of the base stay after it (`urlunparse` leaves out empty ones).
fn join_url_path(base_url: &str, path: &str) -> String {
    let (prefix, rest) = match base_url.find("://") {
        Some(i) => {
            let start = i + 3;
            let end = base_url[start..]
                .find(['/', '?', '#'])
                .map_or(base_url.len(), |j| start + j);
            base_url.split_at(end)
        }
        None => ("", base_url),
    };
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (base_path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let base_path = base_path.strip_suffix('/').unwrap_or(base_path);
    let path = path.strip_prefix('/').unwrap_or(path);
    let mut url = format!("{prefix}{base_path}/{path}");
    if !query.is_empty() {
        url.push('?');
        url.push_str(query);
    }
    if !fragment.is_empty() {
        url.push('#');
        url.push_str(fragment);
    }
    url
}

/// The default header lines as a header map. A value that cannot be sent is left out, and the error
/// httpx gives for it is kept for the first request (the constructor does not fail on it).
fn header_map(lines: &[(String, String)]) -> (HeaderMap, Option<GenaiError>) {
    let mut headers = HeaderMap::new();
    let mut bad_header = None;
    for (name, value) in lines {
        let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        if !value.is_ascii() {
            bad_header.get_or_insert_with(|| unicode_encode_error(value));
            continue;
        }
        match HeaderValue::from_str(value) {
            Ok(mut header_value) => {
                if header_name.as_str() == "x-goog-api-key" {
                    header_value.set_sensitive(true);
                }
                headers.append(header_name, header_value);
            }
            Err(_) => {
                bad_header.get_or_insert_with(|| GenaiError::Transport {
                    class: "LocalProtocolError".to_string(),
                    message: format!("Illegal header value {}", bytes_repr(value.as_bytes())),
                });
            }
        }
    }
    (headers, bad_header)
}

/// httpx encodes header values as ASCII: `UnicodeEncodeError` for any other character.
fn unicode_encode_error(value: &str) -> GenaiError {
    let chars: Vec<char> = value.chars().collect();
    let start = chars.iter().position(|c| !c.is_ascii()).unwrap_or(0);
    let end = chars[start..]
        .iter()
        .position(char::is_ascii)
        .map_or(chars.len(), |n| start + n);
    let message = if end - start == 1 {
        format!(
            "'ascii' codec can't encode character {} in position {start}: ordinal not in range(128)",
            crate::py::fmt::repr_str(&chars[start].to_string())
        )
    } else {
        format!("'ascii' codec can't encode characters in position {start}-{}: ordinal not in range(128)", end - 1)
    };
    GenaiError::Transport {
        class: "UnicodeEncodeError".to_string(),
        message,
    }
}

/// Python's `repr()` of a `bytes` value.
fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = format!("b{quote}");
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            _ if char::from(b) == quote => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(char::from(b)),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push(quote);
    out
}

// ---- the calls

impl Client {
    /// `client.models.get(model=model)`: GET. Ok is the answer's JSON (`{}` for an empty body).
    pub fn get_model(&self, model: &str) -> Result<serde_json::Value, GenaiError> {
        let url = self.get_model_url(model)?;
        self.call_sync(Method::GET, url, None)
    }

    /// `client.models.generate_content(model=model, contents=contents, config=config)`.
    pub fn generate_content(
        &self,
        model: &str,
        contents: &str,
        config: &types::GenerateContentConfig,
    ) -> Result<types::GenerateContentResponse, GenaiError> {
        let url = self.generate_content_url(model)?;
        let body = types::generate_content_body(contents, config);
        let answer = self.call_sync(Method::POST, url, Some(body))?;
        types::GenerateContentResponse::from_value(&answer)
    }

    /// `client.aio.models.generate_content` with a ready wire body.
    pub async fn generate_content_raw(
        &self,
        model: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, GenaiError> {
        self.generate_content_raw_with_headers(model, body, &[])
            .await
    }

    /// The same, with request headers of the caller sent after the client's own.
    pub async fn generate_content_raw_with_headers(
        &self,
        model: &str,
        body: &serde_json::Value,
        headers: &[(String, String)],
    ) -> Result<serde_json::Value, GenaiError> {
        let url = self.generate_content_url(model)?;
        let body = if self.vertexai() {
            vertex_body(body)
        } else {
            body.clone()
        };
        let side = self.aio_side()?;
        self.request(&side, Method::POST, &url, Some(&body), headers)
            .await
    }

    /// A sync call: blocks until the answer is there. On a thread that drives a runtime the call runs
    /// on a scoped thread (with the caller's test state), as `block_on` cannot run there.
    fn call_sync(
        &self,
        method: Method,
        url: String,
        body: Option<Value>,
    ) -> Result<Value, GenaiError> {
        if tokio::runtime::Handle::try_current().is_err() {
            return self.call_sync_here(method, &url, body.as_ref());
        }
        let context = crate::rt::thread_context();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let _entered = context.enter();
                self.call_sync_here(method, &url, body.as_ref())
            });
            worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    fn call_sync_here(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Value, GenaiError> {
        let sync = self.sync_side()?;
        let runtime = sync
            .runtime
            .as_ref()
            .expect("the runtime of the sync client lives as long as the client");
        runtime.block_on(self.request(&sync.side, method, url, body, &[]))
    }

    /// The sync side, made at the first sync call.
    fn sync_side(&self) -> Result<Arc<SyncSide>, GenaiError> {
        let mut slot = self
            .inner
            .sync_side
            .lock()
            .expect("the lock of the sync client is poisoned");
        if let Some(sync) = slot.as_ref() {
            return Ok(sync.clone());
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| GenaiError::Transport {
                class: "RuntimeError".to_string(),
                message: e.to_string(),
            })?;
        let side = {
            let _entered = runtime.enter();
            Side::new(Flavor::Sync, &self.inner.headers)?
        };
        let sync = Arc::new(SyncSide {
            runtime: Some(runtime),
            side,
        });
        *slot = Some(sync.clone());
        Ok(sync)
    }

    /// The async side of the runtime that polls the caller; made again for another runtime.
    fn aio_side(&self) -> Result<Arc<Side>, GenaiError> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| GenaiError::Transport {
            class: "RuntimeError".to_string(),
            message: "no running event loop".to_string(),
        })?;
        let id = runtime.id();
        let mut slot = self
            .inner
            .aio_side
            .lock()
            .expect("the lock of the async client is poisoned");
        if let Some((owner, side)) = slot.as_ref() {
            if *owner == id {
                return Ok(side.clone());
            }
        }
        let side = Arc::new(Side::new(Flavor::Async, &self.inner.headers)?);
        *slot = Some((id, side.clone()));
        Ok(side)
    }

    /// One call with the retries of `HttpRetryOptions(attempts=3)`: an API answer with a status of
    /// `RETRY_STATUS_CODES` is sent again after `min(60, 2^(n-1) + random)` seconds.
    async fn request(
        &self,
        side: &Side,
        method: Method,
        url: &str,
        body: Option<&Value>,
        extra_headers: &[(String, String)],
    ) -> Result<Value, GenaiError> {
        let body = body.map(|value| {
            crate::py::json::dumps(value, &crate::py::json::DumpOptions::default()).into_bytes()
        });
        let mut attempt: u32 = 1;
        loop {
            let result = self
                .request_once(side, &method, url, body.as_deref(), extra_headers)
                .await;
            match result {
                Err(error) if error.is_retryable() && attempt < RETRY_ATTEMPTS => {
                    let wait = (2f64.powi(attempt as i32 - 1) + random_unit()).min(60.0);
                    LOGGER.info(&format!(
                        "Retrying google.genai._api_client.BaseApiClient.{} in {} seconds as it raised {}: {}.",
                        side.flavor.request_once_name(),
                        crate::py::fmt::float_repr(wait),
                        crate::py::exceptions::PyException::class_name(&error),
                        error
                    ));
                    sleep(wait).await;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }
}

impl Client {
    /// One send and its answer (`_request_once` / `_async_request_once`).
    async fn request_once(
        &self,
        side: &Side,
        method: &Method,
        url: &str,
        body: Option<&[u8]>,
        extra_headers: &[(String, String)],
    ) -> Result<Value, GenaiError> {
        let auth = self.auth_headers(side).await?;
        if let Some(error) = &self.inner.bad_header {
            return Err(error.clone());
        }
        let headers = self.request_headers(auth, extra_headers)?;
        let send = || {
            let mut request = side
                .http
                .request(method.clone(), url)
                .headers(headers.clone());
            if let Some(body) = body {
                request = request.body(body.to_vec());
            }
            request.send()
        };
        let response = match send().await {
            Ok(response) => response,
            // aiohttp: a connection that could not be made or broke before an answer is sent once more.
            Err(error) if side.flavor == Flavor::Async && is_connection_failure(&error) => {
                sleep(1.0 + f64::from(random_u32() % 10)).await;
                LOGGER.info(&format!(
                    "Retrying due to aiohttp error: {}",
                    transport_message(&error)
                ));
                send()
                    .await
                    .map_err(|e| transport_error(&e, side.flavor, false))?
            }
            Err(error) => return Err(transport_error(&error, side.flavor, false)),
        };
        let status = response.status();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| transport_error(&e, side.flavor, true))?;
        let text = String::from_utf8_lossy(&bytes);
        let code = status.as_u16();
        if code == 200 {
            if text.is_empty() {
                return Ok(Value::Object(serde_json::Map::new()));
            }
            return crate::py::json::loads(&text).map_err(GenaiError::Decode);
        }
        let reason = status.canonical_reason().unwrap_or("");
        match side.flavor {
            Flavor::Sync => Err(GenaiError::from_response(code, reason, &text)),
            Flavor::Async => {
                // aiohttp's `response.json()`: only for a JSON content type; an empty body is None.
                let details = if is_json_content_type(&content_type) {
                    let stripped =
                        text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
                    if stripped.is_empty() {
                        Value::Null
                    } else {
                        crate::py::json::loads(stripped).map_err(GenaiError::Decode)?
                    }
                } else {
                    let mut map = serde_json::Map::new();
                    map.insert("message".to_string(), Value::String(text.to_string()));
                    map.insert("status".to_string(), Value::String(reason.to_string()));
                    Value::Object(map)
                };
                Err(GenaiError::from_details(code, details))
            }
        }
    }

    /// Vertex AI: the auth headers of the credentials, looked up at the first request and kept.
    async fn auth_headers(&self, side: &Side) -> Result<HeaderMap, GenaiError> {
        if !self.vertexai() {
            return Ok(HeaderMap::new());
        }
        let credentials = {
            let mut slot = side.credentials.lock().await;
            match slot.as_ref() {
                Some(credentials) => credentials.clone(),
                None => {
                    let credentials = adc::default_credentials().await?;
                    *slot = Some(credentials.clone());
                    credentials
                }
            }
        };
        credentials.headers().await
    }

    /// The header lines of one request besides the client's defaults: the auth headers, then the
    /// caller's. `Content-Type` of the caller replaces the client's; any other name is one more line
    /// after the client's own (a request line of a name hides the client's default of that name, so
    /// the default is written here first).
    fn request_headers(
        &self,
        auth: HeaderMap,
        extra_headers: &[(String, String)],
    ) -> Result<HeaderMap, GenaiError> {
        let mut headers = auth;
        for (name, value) in extra_headers {
            let header_name =
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| GenaiError::Transport {
                    class: "LocalProtocolError".to_string(),
                    message: format!("Illegal header name {}", bytes_repr(name.as_bytes())),
                })?;
            let header_value = HeaderValue::from_str(value).map_err(|_| GenaiError::Transport {
                class: "LocalProtocolError".to_string(),
                message: format!("Illegal header value {}", bytes_repr(value.as_bytes())),
            })?;
            if header_name == CONTENT_TYPE {
                headers.insert(header_name, header_value);
                continue;
            }
            if !headers.contains_key(&header_name) {
                for default in self.inner.headers.get_all(&header_name) {
                    headers.append(header_name.clone(), default.clone());
                }
            }
            headers.append(header_name, header_value);
        }
        Ok(headers)
    }
}

/// aiohttp's JSON content types: `application/json` and `application/<x>+json` (its regular
/// expression `^application/(?:[\w.+-]+?\+)?json`, matched at the start only).
fn is_json_content_type(content_type: &str) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let Some(rest) = mime.strip_prefix("application/") else {
        return false;
    };
    if rest.starts_with("json") {
        return true;
    }
    let in_class = |c: char| c.is_alphanumeric() || c == '_' || c == '.' || c == '+' || c == '-';
    rest.char_indices().any(|(i, c)| {
        c == '+' && i > 0 && rest[..i].chars().all(in_class) && rest[i + 1..].starts_with("json")
    })
}

/// aiohttp's `ClientConnectorError`, `ClientOSError`, `ServerDisconnectedError`: the connection could
/// not be made or broke before an answer.
fn is_connection_failure(error: &reqwest::Error) -> bool {
    error.is_connect() || (error.is_request() && !error.is_timeout())
}

/// `GenaiError::Transport` of a send that got no answer, with the class of the Python HTTP library.
fn transport_error(error: &reqwest::Error, flavor: Flavor, reading_body: bool) -> GenaiError {
    let class = match flavor {
        Flavor::Sync => {
            if error.is_connect() && error.is_timeout() {
                "ConnectTimeout"
            } else if error.is_connect() {
                "ConnectError"
            } else if error.is_timeout() {
                "ReadTimeout"
            } else if error.is_redirect() {
                "TooManyRedirects"
            } else if reading_body || error.is_body() || error.is_decode() {
                "ReadError"
            } else {
                "TransportError"
            }
        }
        Flavor::Async => {
            if error.is_timeout() {
                "TimeoutError"
            } else if error.is_connect() {
                "ClientConnectorError"
            } else if error.is_redirect() {
                "TooManyRedirects"
            } else if reading_body || error.is_body() || error.is_request() {
                "ServerDisconnectedError"
            } else {
                "ClientError"
            }
        }
    };
    GenaiError::Transport {
        class: class.to_string(),
        message: transport_message(error),
    }
}

/// The text of the innermost cause: `[Errno 111] Connection refused` for an OS error, else its text.
fn transport_message(error: &(dyn std::error::Error + 'static)) -> String {
    let mut inner = error;
    while let Some(next) = inner.source() {
        inner = next;
    }
    if let Some(io) = inner.downcast_ref::<std::io::Error>() {
        if let Some(errno) = io.raw_os_error() {
            let os = crate::py::exceptions::OsError::from_io(io, None);
            return format!("[Errno {errno}] {}", os.strerror);
        }
    }
    inner.to_string()
}

/// The wait between two sends: `SLEEP` when a test set one, else `asyncio.sleep`.
async fn sleep(seconds: f64) {
    match SLEEP.get() {
        Some(record) => record(seconds),
        None => tokio::time::sleep(Duration::from_secs_f64(seconds.max(0.0))).await,
    }
}

/// 32 random bits (`py::random`: no random crate is open to this module).
fn random_u32() -> u32 {
    let hex = crate::py::random::uuid4_hex();
    u32::from_str_radix(&hex[..8], 16).unwrap_or(0)
}

/// `random.uniform(0, 1)`.
fn random_unit() -> f64 {
    f64::from(random_u32()) / 4_294_967_296.0
}

/// The body as the library sends it to Vertex AI: in each `tools[*].functionDeclarations[*]` the key
/// `parameters_json_schema` is `parametersJsonSchema`, at the same place.
fn vertex_body(body: &Value) -> Value {
    let mut body = body.clone();
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return body;
    };
    for tool in tools {
        let Some(declarations) = tool
            .get_mut("functionDeclarations")
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for declaration in declarations {
            if let Value::Object(map) = declaration {
                if map.contains_key("parameters_json_schema") {
                    *map = std::mem::take(map)
                        .into_iter()
                        .map(|(key, value)| {
                            let key = if key == "parameters_json_schema" {
                                "parametersJsonSchema".to_string()
                            } else {
                                key
                            };
                            (key, value)
                        })
                        .collect();
                }
            }
        }
    }
    body
}

/// Seam of the tests: what waits between two sends. Called with the seconds.
pub type SleepFn = std::sync::Arc<dyn Fn(f64) + Send + Sync>;
pub static SLEEP: Patch<SleepFn> = Patch::new("google.genai._api_client.sleep");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    /// One request as the local server read it.
    pub(super) struct Seen {
        pub request_line: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl Seen {
        pub fn header_values(&self, name: &str) -> Vec<&str> {
            self.headers
                .iter()
                .filter(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
                .collect()
        }
    }

    /// A server on 127.0.0.1 that answers each connection with the next scripted answer
    /// (status, content type, body) and closes it. Its thread gives back what it read.
    pub(super) fn serve(
        answers: Vec<(u16, &'static str, String)>,
    ) -> (String, std::thread::JoinHandle<Vec<Seen>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let base = format!(
            "http://{}/",
            listener.local_addr().expect("the local address")
        );
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (code, content_type, body) in answers {
                let (mut stream, _) = listener.accept().expect("a connection");
                seen.push(read_request(&mut stream));
                let reason = reqwest::StatusCode::from_u16(code)
                    .ok()
                    .and_then(|s| s.canonical_reason())
                    .unwrap_or("");
                let answer = format!(
                    "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(answer.as_bytes())
                    .expect("the answer is written");
            }
            seen
        });
        (base, handle)
    }

    fn read_request(stream: &mut TcpStream) -> Seen {
        let mut data = Vec::new();
        let mut buf = [0u8; 8192];
        let head_end = loop {
            if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            let n = stream.read(&mut buf).expect("the request is read");
            assert!(n > 0, "the connection closed before the request head");
            data.extend_from_slice(&buf[..n]);
        };
        let head = String::from_utf8_lossy(&data[..head_end]).to_string();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or("").to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let length: usize = headers
            .iter()
            .find(|(n, _)| n == "content-length")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        let mut body = data[head_end + 4..].to_vec();
        while body.len() < length {
            let n = stream.read(&mut buf).expect("the body is read");
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
        }
        Seen {
            request_line,
            headers,
            body,
        }
    }

    /// SLEEP set to a recorder: the seconds asked for.
    pub(super) fn record_sleeps() -> (Arc<Mutex<Vec<f64>>>, crate::py::patch::PatchGuard) {
        let waits = Arc::new(Mutex::new(Vec::new()));
        let recorder = waits.clone();
        let guard = SLEEP.set(Arc::new(move |seconds| {
            recorder.lock().expect("recorder").push(seconds)
        }));
        (waits, guard)
    }

    fn vertex(location: &str) -> Client {
        Client::new(Auth::Vertex {
            project: "test-proj".to_string(),
            location: location.to_string(),
        })
        .expect("a client")
    }

    #[test]
    fn test_urls_match_probes_p01_p07() {
        let _env = crate::py::env::isolate();
        crate::py::env::remove("GOOGLE_GEMINI_BASE_URL");
        crate::py::env::remove("GOOGLE_VERTEX_BASE_URL");
        // The library's env variables change nothing (p01).
        crate::py::env::set("GOOGLE_API_KEY", "env-key");
        crate::py::env::set("GOOGLE_GENAI_USE_VERTEXAI", "true");
        crate::py::env::set("GOOGLE_CLOUD_PROJECT", "env-proj");

        let gemini = Client::new(Auth::ApiKey("test-key".to_string())).expect("a client");
        assert!(!gemini.vertexai());
        assert_eq!(
            (gemini.api_key(), gemini.project(), gemini.location()),
            (Some("test-key"), None, None)
        );
        assert_eq!(
            gemini.base_url(),
            "https://generativelanguage.googleapis.com/"
        );
        assert_eq!(gemini.api_version(), "v1beta");
        let pairs = |c: &Client| c.default_headers();
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            pairs(&gemini),
            vec![
                s("Content-Type", "application/json"),
                s("user-agent", USER_AGENT),
                s("x-goog-api-client", USER_AGENT),
                s("x-goog-api-key", "test-key"),
                s("x-server-timeout", "600"),
            ]
        );
        assert_eq!(
            gemini.generate_content_url("gemini-3.8-flash").unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:generateContent"
        );
        assert_eq!(
            gemini.get_model_url("gemini-3.8-flash").unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash"
        );
        assert_eq!(
            gemini.get_model_url("models/x").unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/x"
        );
        assert_eq!(
            gemini.get_model_url("tunedModels/t").unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/tunedModels/t"
        );

        for (location, base) in [
            ("global", "https://aiplatform.googleapis.com/"),
            ("us", "https://aiplatform.us.rep.googleapis.com/"),
            ("eu", "https://eu-aiplatform.googleapis.com/"),
            (
                "us-central1",
                "https://us-central1-aiplatform.googleapis.com/",
            ),
            (
                "europe-west4",
                "https://europe-west4-aiplatform.googleapis.com/",
            ),
        ] {
            let client = vertex(location);
            assert!(client.vertexai());
            assert_eq!(
                (client.api_key(), client.project(), client.location()),
                (None, Some("test-proj"), Some(location))
            );
            assert_eq!(client.base_url(), base);
            assert_eq!(client.api_version(), "v1beta1");
            assert_eq!(
                client.generate_content_url("gemini-3.8-flash").unwrap(),
                format!("{base}v1beta1/projects/test-proj/locations/{location}/publishers/google/models/gemini-3.8-flash:generateContent")
            );
            assert_eq!(
                client.get_model_url("gemini-3.8-flash").unwrap(),
                format!("{base}v1beta1/publishers/google/models/gemini-3.8-flash")
            );
        }
        let eu = vertex("eu");
        assert_eq!(
            pairs(&eu),
            vec![
                s("Content-Type", "application/json"),
                s("user-agent", USER_AGENT),
                s("x-goog-api-client", USER_AGENT),
                s("x-server-timeout", "600"),
            ]
        );
        assert_eq!(
            eu.get_model_url("anthropic/claude").unwrap(),
            "https://eu-aiplatform.googleapis.com/v1beta1/projects/test-proj/locations/eu/publishers/anthropic/models/claude"
        );

        // Bad model names.
        for client in [&gemini, &eu] {
            let e = client.get_model_url("").unwrap_err();
            assert_eq!(
                (e.class_name(), e.to_string().as_str()),
                ("ValueError", "model is required.")
            );
            for bad in ["a..b", "a?b", "a&b"] {
                let e = client.generate_content_url(bad).unwrap_err();
                assert_eq!(
                    (e.class_name(), e.to_string().as_str()),
                    ("ValueError", "invalid model parameter.")
                );
            }
        }

        // p07: the env base URLs, each for its own mode only.
        let gemini_with = |value: &str| {
            crate::py::env::set("GOOGLE_GEMINI_BASE_URL", value);
            let c = Client::new(Auth::ApiKey("test-key".to_string())).unwrap();
            crate::py::env::remove("GOOGLE_GEMINI_BASE_URL");
            c
        };
        let c = gemini_with("http://127.0.0.1:8080/");
        assert_eq!(c.base_url(), "http://127.0.0.1:8080/");
        assert_eq!(
            c.generate_content_url("gemini-3.8-flash").unwrap(),
            "http://127.0.0.1:8080/v1beta/models/gemini-3.8-flash:generateContent"
        );
        let c = gemini_with("http://127.0.0.1:8080");
        assert_eq!(c.base_url(), "http://127.0.0.1:8080");
        assert_eq!(
            c.get_model_url("gemini-3.8-flash").unwrap(),
            "http://127.0.0.1:8080/v1beta/models/gemini-3.8-flash"
        );
        let c = gemini_with("https://proxy.example.com/gemini/");
        assert_eq!(
            c.get_model_url("gemini-3.8-flash").unwrap(),
            "https://proxy.example.com/gemini/v1beta/models/gemini-3.8-flash"
        );
        let c = gemini_with("");
        assert_eq!(c.base_url(), "https://generativelanguage.googleapis.com/");
        crate::py::env::set("GOOGLE_VERTEX_BASE_URL", "http://127.0.0.1:8080/");
        let c = Client::new(Auth::ApiKey("test-key".to_string())).unwrap();
        assert_eq!(c.base_url(), "https://generativelanguage.googleapis.com/");

        let c = vertex("eu");
        assert_eq!(c.base_url(), "http://127.0.0.1:8080/");
        assert_eq!(
            c.generate_content_url("gemini-3.8-flash").unwrap(),
            "http://127.0.0.1:8080/v1beta1/projects/test-proj/locations/eu/publishers/google/models/gemini-3.8-flash:generateContent"
        );
        assert_eq!(
            c.get_model_url("gemini-3.8-flash").unwrap(),
            "http://127.0.0.1:8080/v1beta1/publishers/google/models/gemini-3.8-flash"
        );
        crate::py::env::set("GOOGLE_VERTEX_BASE_URL", "https://proxy.example.com/vertex");
        assert_eq!(
            vertex("eu").get_model_url("gemini-3.8-flash").unwrap(),
            "https://proxy.example.com/vertex/v1beta1/publishers/google/models/gemini-3.8-flash"
        );
        crate::py::env::remove("GOOGLE_VERTEX_BASE_URL");
        crate::py::env::set("GOOGLE_GEMINI_BASE_URL", "http://127.0.0.1:8080/");
        assert_eq!(
            vertex("eu").base_url(),
            "https://eu-aiplatform.googleapis.com/"
        );

        // join_url_path keeps a query of the base.
        assert_eq!(
            join_url_path("http://h/p/?k=v", "v1/x"),
            "http://h/p/v1/x?k=v"
        );
    }

    #[test]
    fn test_empty_api_key_is_value_error() {
        let _env = crate::py::env::isolate();
        crate::py::env::set("GOOGLE_API_KEY", "env-key");
        for key in ["", "   ", "\n\t"] {
            let e = match Client::new(Auth::ApiKey(key.to_string())) {
                Ok(_) => panic!("an empty key gave a client"),
                Err(e) => e,
            };
            assert_eq!(e.class_name(), "ValueError");
            assert_eq!(
                e.to_string(),
                "No API key was provided. Please pass a valid API key. Learn how to create an API key at https://ai.google.dev/gemini-api/docs/api-key."
            );
        }
        let client = Client::new(Auth::ApiKey("  test-key \n".to_string())).expect("a client");
        assert_eq!(client.api_key(), Some("test-key"));
        assert!(client
            .default_headers()
            .contains(&("x-goog-api-key".to_string(), "test-key".to_string())));
        // A Vertex client needs no key and no credentials to be built.
        assert_eq!(vertex("global").api_key(), None);
    }

    const P02_BODY: &str = r#"{"contents": [{"parts": [{"text": "Group these components."}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You are a helpful assistant."}], "role": "user"}, "generationConfig": {"maxOutputTokens": 32768}}"#;
    const UNAVAILABLE: &str = r#"{"error": {"code": 503, "message": "The model is overloaded.", "status": "UNAVAILABLE"}}"#;
    const ANSWER: &str = r#"{"candidates": [{"content": {"parts": [{"text": "Hi"}], "role": "model"}, "finishReason": "STOP"}], "modelVersion": "gemini-3.8-flash"}"#;

    #[test]
    fn test_sync_request_and_retries_on_local_server() {
        let _env = crate::py::env::isolate();
        let (waits, _sleep) = record_sleeps();
        let capture = crate::py::logging::capture();
        capture.set_level(crate::py::logging::INFO, "google_genai._api_client");

        // 503, 503, 200: three sends, two waits, two log lines.
        let json = "application/json";
        let (base, server) = serve(vec![
            (503, json, UNAVAILABLE.to_string()),
            (503, json, UNAVAILABLE.to_string()),
            (200, json, ANSWER.to_string()),
        ]);
        crate::py::env::set("GOOGLE_GEMINI_BASE_URL", &base);
        let client = Client::new(Auth::ApiKey("test-key".to_string())).expect("a client");
        let config = types::GenerateContentConfig {
            system_instruction: Some("You are a helpful assistant.".to_string()),
            max_output_tokens: Some(32768),
        };
        let answer = client
            .generate_content("gemini-3.8-flash", "Group these components.", &config)
            .expect("an answer");
        assert_eq!(answer.model_version.as_deref(), Some("gemini-3.8-flash"));
        let candidate = &answer.candidates.as_ref().expect("candidates")[0];
        assert_eq!(candidate.finish_reason, Some(types::FinishReason::STOP));

        let seen = server.join().expect("the server thread");
        assert_eq!(seen.len(), 3);
        for request in &seen {
            assert_eq!(
                request.request_line,
                "POST /v1beta/models/gemini-3.8-flash:generateContent HTTP/1.1"
            );
            assert_eq!(String::from_utf8_lossy(&request.body), P02_BODY);
            assert_eq!(request.body.len(), 220);
            assert_eq!(request.header_values("content-length"), vec!["220"]);
            assert_eq!(
                request.header_values("content-type"),
                vec!["application/json"]
            );
            assert_eq!(request.header_values("user-agent"), vec![USER_AGENT]);
            assert_eq!(request.header_values("x-goog-api-client"), vec![USER_AGENT]);
            assert_eq!(request.header_values("x-goog-api-key"), vec!["test-key"]);
            assert_eq!(request.header_values("x-server-timeout"), vec!["600"]);
            assert!(request.header_values("accept-encoding").is_empty());
            assert!(request.header_values("authorization").is_empty());
        }
        let recorded = waits.lock().expect("recorder").clone();
        assert_eq!(recorded.len(), 2);
        assert!((1.0..=2.0).contains(&recorded[0]), "{recorded:?}");
        assert!((2.0..=3.0).contains(&recorded[1]), "{recorded:?}");
        let records = capture.records();
        let retries: Vec<_> = records
            .iter()
            .filter(|r| r.name == "google_genai._api_client")
            .collect();
        assert_eq!(retries.len(), 2);
        for (record, wait) in retries.iter().zip(&recorded) {
            assert_eq!(record.levelname, "INFO");
            assert_eq!(
                record.message,
                format!(
                    "Retrying google.genai._api_client.BaseApiClient._request_once in {} seconds as it raised ServerError: 503 UNAVAILABLE. {{'error': {{'code': 503, 'message': 'The model is overloaded.', 'status': 'UNAVAILABLE'}}}}.",
                    crate::py::fmt::float_repr(*wait)
                )
            );
        }

        // 400 is sent once; three 503s give the last error as it is.
        let bad = r#"{"error": {"code": 400, "message": "API key not valid.", "status": "INVALID_ARGUMENT"}}"#;
        let (base, server) = serve(vec![(400, json, bad.to_string())]);
        crate::py::env::set("GOOGLE_GEMINI_BASE_URL", &base);
        let client = Client::new(Auth::ApiKey("test-key".to_string())).expect("a client");
        let e = client.get_model("gemini-3.8-flash").unwrap_err();
        assert_eq!(e.class_name(), "ClientError");
        assert_eq!(e.status_code(), Some(400));
        let seen = server.join().expect("the server thread");
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].request_line,
            "GET /v1beta/models/gemini-3.8-flash HTTP/1.1"
        );
        assert!(seen[0].body.is_empty());
        assert_eq!(waits.lock().expect("recorder").len(), 2);

        let (base, server) = serve(vec![
            (503, json, UNAVAILABLE.to_string()),
            (503, json, UNAVAILABLE.to_string()),
            (503, "text/html", "<html>busy</html>".to_string()),
        ]);
        crate::py::env::set("GOOGLE_GEMINI_BASE_URL", &base);
        let client = Client::new(Auth::ApiKey("test-key".to_string())).expect("a client");
        let e = client.get_model("gemini-3.8-flash").unwrap_err();
        assert_eq!(e.to_string(), "503 Service Unavailable. {'message': '<html>busy</html>', 'status': 'Service Unavailable'}");
        assert_eq!(server.join().expect("the server thread").len(), 3);
        assert_eq!(waits.lock().expect("recorder").len(), 4);

        // 200 with an empty body is `{}`; 200 that is not JSON is JSONDecodeError. A sync call made
        // on a thread that drives a runtime works (it runs on a scoped thread).
        let (base, server) = serve(vec![
            (200, json, String::new()),
            (200, "text/html", "<html>oops</html>".to_string()),
        ]);
        crate::py::env::set("GOOGLE_GEMINI_BASE_URL", &base);
        let client = Client::new(Auth::ApiKey("test-key".to_string())).expect("a client");
        let inside = crate::rt::block_on(async { client.get_model("gemini-3.8-flash") });
        assert_eq!(
            inside.expect("an empty answer"),
            Value::Object(serde_json::Map::new())
        );
        let e = client.get_model("gemini-3.8-flash").unwrap_err();
        assert_eq!(
            (e.class_name(), e.to_string().as_str()),
            (
                "JSONDecodeError",
                "Expecting value: line 1 column 1 (char 0)"
            )
        );
        assert_eq!(server.join().expect("the server thread").len(), 2);

        // No answer at all: a transport error, not sent again on the sync path.
        let port = TcpListener::bind("127.0.0.1:0")
            .expect("a port")
            .local_addr()
            .expect("address")
            .port();
        crate::py::env::set(
            "GOOGLE_GEMINI_BASE_URL",
            &format!("http://127.0.0.1:{port}/"),
        );
        let client = Client::new(Auth::ApiKey("test-key".to_string())).expect("a client");
        let e = client.get_model("gemini-3.8-flash").unwrap_err();
        assert_eq!(e.class_name(), "ConnectError");
        assert!(e.to_string().starts_with("[Errno "), "{e}");
        assert_eq!(waits.lock().expect("recorder").len(), 4);
    }

    #[test]
    fn test_async_request_headers_on_local_server() {
        let _env = crate::py::env::isolate();
        let (waits, _sleep) = record_sleeps();
        let json = "application/json";
        let (base, server) = serve(vec![
            (429, json, String::new()),
            (200, json, ANSWER.to_string()),
            (503, "text/plain", "busy".to_string()),
            (503, json, UNAVAILABLE.to_string()),
            (503, json, UNAVAILABLE.to_string()),
        ]);
        crate::py::env::set("GOOGLE_GEMINI_BASE_URL", &base);
        let client = Client::new(Auth::ApiKey("test-key".to_string())).expect("a client");
        let body = serde_json::json!({"contents": [{"parts": [{"text": "hi"}], "role": "user"}], "generationConfig": {}});
        let headers = vec![("User-Agent".to_string(), "pydantic-ai/1.0".to_string())];
        let call = client.generate_content_raw_with_headers("gemini-3.8-flash", &body, &headers);
        fn assert_send<T: Send>(_: &T) {}
        assert_send(&call);
        let answer = crate::rt::block_on(call).expect("an answer");
        assert_eq!(answer["modelVersion"], "gemini-3.8-flash");
        // aiohttp's rule: three sends, the last error as it is.
        let e = crate::rt::block_on(client.generate_content_raw("gemini-3.8-flash", &body))
            .unwrap_err();
        assert_eq!(e.class_name(), "ServerError");
        assert_eq!(e.to_string(), "503 UNAVAILABLE. {'error': {'code': 503, 'message': 'The model is overloaded.', 'status': 'UNAVAILABLE'}}");
        let seen = server.join().expect("the server thread");
        assert_eq!(seen.len(), 5);
        assert_eq!(
            seen[0].header_values("user-agent"),
            vec![USER_AGENT, "pydantic-ai/1.0"]
        );
        assert_eq!(
            seen[0].header_values("content-type"),
            vec!["application/json"]
        );
        assert_eq!(seen[0].header_values("x-goog-api-key"), vec!["test-key"]);
        assert_eq!(
            String::from_utf8_lossy(&seen[0].body),
            crate::py::json::dumps(&body, &Default::default())
        );
        assert_eq!(seen[2].header_values("user-agent"), vec![USER_AGENT]);
        assert_eq!(waits.lock().expect("recorder").len(), 3);

        // The empty JSON body of the 429 gave details None.
        assert_eq!(
            GenaiError::from_details(429, Value::Null).to_string(),
            "429 None. None"
        );
        assert!(is_json_content_type("application/json; charset=utf-8"));
        assert!(is_json_content_type("application/problem+json"));
        assert!(!is_json_content_type("text/plain"));
        assert!(!is_json_content_type("application/+json"));
    }

    #[test]
    fn test_raw_body_renames_schema_key_on_vertex() {
        let gemini_body = r#"{"contents": [{"parts": [{"text": "Document module demo_module."}], "role": "user"}, {"parts": [{"text": "Let me read it.", "thought": true}, {"functionCall": {"id": "pyd_ai_1", "args": {"component_ids": ["pkg.mod.Thing"]}, "name": "read_code_components"}, "thoughtSignature": "c2lnbmF0dXJlLTE="}], "role": "model"}, {"parts": [{"functionResponse": {"id": "pyd_ai_1", "name": "read_code_components", "response": {"return_value": "class Thing:\n    pass\n"}}}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You write module documentation."}], "role": "user"}, "tools": [{"functionDeclarations": [{"description": "Read the code of the given component IDs.", "name": "read_code_components", "parameters_json_schema": {"additionalProperties": false, "properties": {"component_ids": {"description": "The component IDs to read", "items": {"type": "string"}, "type": "array"}}, "required": ["component_ids"], "type": "object"}}]}], "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}}, "generationConfig": {"maxOutputTokens": 32768, "responseModalities": ["TEXT"]}}"#;
        let vertex_text =
            gemini_body.replace("\"parameters_json_schema\"", "\"parametersJsonSchema\"");
        let body = crate::py::json::loads(gemini_body).expect("JSON");
        let options = crate::py::json::DumpOptions::default();
        assert_eq!(crate::py::json::dumps(&body, &options), gemini_body);
        let renamed = vertex_body(&body);
        assert_eq!(crate::py::json::dumps(&renamed, &options), vertex_text);
        // The given body is not changed; a body with no tools goes as it is.
        assert_eq!(crate::py::json::dumps(&body, &options), gemini_body);
        let plain = serde_json::json!({"contents": [], "tools": [{"googleSearch": {}}]});
        assert_eq!(vertex_body(&plain), plain);
    }

    #[test]
    fn test_vertex_auth_on_local_server() {
        let _env = crate::py::env::isolate();
        let (_waits, _sleep) = record_sleeps();
        let json = "application/json";
        let token =
            r#"{"access_token": "fresh-token", "expires_in": 3600, "token_type": "Bearer"}"#;
        let (token_base, token_server) = serve(vec![(200, json, token.to_string())]);
        let (api_base, api_server) = serve(vec![
            (200, json, "{}".to_string()),
            (200, json, ANSWER.to_string()),
        ]);
        let dir = crate::py::fs::mkdtemp("genai-vertex-").expect("a temp folder");
        let tmp = crate::py::path::to_text(&dir);
        let file = format!("{tmp}/adc.json");
        let adc = format!(
            r#"{{"type": "authorized_user", "client_id": "id", "client_secret": "secret", "refresh_token": "refresh", "quota_project_id": "billing-proj", "token_uri": "{token_base}token"}}"#
        );
        crate::py::fs::write_text(std::path::Path::new(&file), &adc).expect("the file is written");
        crate::py::env::set("GOOGLE_APPLICATION_CREDENTIALS", &file);
        crate::py::env::remove("GOOGLE_CLOUD_QUOTA_PROJECT");
        crate::py::env::set("NO_GCE_CHECK", "true");
        crate::py::env::set("GOOGLE_VERTEX_BASE_URL", &api_base);

        let client = vertex("global");
        client.get_model("gemini-3.8-flash").expect("the model");
        let config = types::GenerateContentConfig {
            system_instruction: None,
            max_output_tokens: None,
        };
        client
            .generate_content("gemini-3.8-flash", "hello", &config)
            .expect("an answer");

        let tokens = token_server.join().expect("the token server");
        assert_eq!(tokens.len(), 1);
        assert!(
            tokens[0].request_line.starts_with("POST /token "),
            "{}",
            tokens[0].request_line
        );
        let seen = api_server.join().expect("the API server");
        assert_eq!(
            seen[0].request_line,
            "GET /v1beta1/publishers/google/models/gemini-3.8-flash HTTP/1.1"
        );
        assert_eq!(
            seen[1].request_line,
            "POST /v1beta1/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash:generateContent HTTP/1.1"
        );
        for request in &seen {
            assert_eq!(
                request.header_values("authorization"),
                vec!["Bearer fresh-token"]
            );
            assert_eq!(
                request.header_values("x-goog-user-project"),
                vec!["billing-proj"]
            );
            assert!(request.header_values("x-goog-api-key").is_empty());
        }
        assert_eq!(
            String::from_utf8_lossy(&seen[1].body),
            r#"{"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {}}"#
        );

        // No credentials anywhere: the first request fails with Python's text, nothing is sent.
        crate::py::env::remove("GOOGLE_APPLICATION_CREDENTIALS");
        crate::py::env::set("CLOUDSDK_CONFIG", &format!("{tmp}/none"));
        let e = vertex("global").get_model("gemini-3.8-flash").unwrap_err();
        assert_eq!(e.class_name(), "DefaultCredentialsError");
        assert!(e
            .to_string()
            .starts_with("Your default credentials were not found."));
        let _ = crate::py::fs::rmtree(&dir, true);
    }
}
