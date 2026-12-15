//! Facade for the Python library `openai` 2.29.0, as CodeWiki uses it: the two sync clients (`OpenAI`,
//! `AzureOpenAI`), one non-streaming `chat.completions.create`, `models.list()` as a connectivity test,
//! and the status errors (`BadRequestError` ..).
//!
//! A small blocking HTTP client on reqwest. What stays the same as the SDK is the wire (URL, body bytes,
//! headers, retries, waits, environment fallbacks) and the error texts (`str(e)`).

use std::sync::OnceLock;
use std::time::Duration;

use crate::py::exceptions::BuiltinError;
use crate::py::json::JSONDecodeError;
use crate::py::patch::Patch;
use serde_json::{Map, Value};

// ---- constants (what probe p01 reads off the Python clients, and the fixed texts)

/// Where `OpenAI` sends when neither the argument nor `OPENAI_BASE_URL` gives a base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// The `User-Agent` of `OpenAI` (the SDK's own).
pub const USER_AGENT: &str = "OpenAI/Python 2.29.0";
/// The `User-Agent` of `AzureOpenAI`.
pub const AZURE_USER_AGENT: &str = "AzureOpenAI/Python 2.29.0";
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
pub const TIMEOUT_ERROR_TEXT: &str = "Request timed out.";
/// `str(e)` of the `OpenAIError` of `OpenAI(..)` without a key.
pub const MISSING_API_KEY_TEXT: &str = "The api_key client option must be set either by passing api_key to the client or by setting the OPENAI_API_KEY environment variable";
/// `str(e)` of the `OpenAIError` of `AzureOpenAI(..)` without a key and without an AD token.
pub const AZURE_MISSING_CREDENTIALS_TEXT: &str = "Missing credentials. Please pass one of `api_key`, `azure_ad_token`, `azure_ad_token_provider`, or the `AZURE_OPENAI_API_KEY` or `AZURE_OPENAI_AD_TOKEN` environment variables.";
/// `str(e)` of the `ValueError` of `AzureOpenAI(..)` without an API version.
pub const AZURE_MISSING_API_VERSION_TEXT: &str = "Must provide either the `api_version` argument or the `OPENAI_API_VERSION` environment variable";
/// `str(e)` of the `ValueError` of `AzureOpenAI(..)` without an endpoint.
pub const AZURE_MISSING_ENDPOINT_TEXT: &str = "Must provide one of the `base_url` or `azure_endpoint` arguments, or the `AZURE_OPENAI_ENDPOINT` environment variable";
/// What `AzureOpenAI::api_key()` shows when only the AD token is there (the SDK's sentinel). Never sent.
pub const AZURE_MISSING_API_KEY: &str = "<missing API key>";

// ---- the request

/// The keyword arguments of `client.chat.completions.create(model=, messages=, max_tokens= |
/// max_completion_tokens=)`. Never streaming, no temperature.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    /// `model=`: the model name; for `AzureOpenAI` the deployment name (it also goes into the URL).
    pub model: String,
    /// `messages=`: each message as the caller built it (`{"role": .., "content": ..}`), sent with its
    /// keys in their order.
    pub messages: Vec<Map<String, Value>>,
    /// `max_tokens=`; `None`: the key is not sent.
    pub max_tokens: Option<i64>,
    /// `max_completion_tokens=`; `None`: the key is not sent.
    pub max_completion_tokens: Option<i64>,
}
impl ChatRequest {
    /// A request with no token limit yet.
    pub fn new(model: impl Into<String>, messages: Vec<Map<String, Value>>) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            messages,
            max_tokens: None,
            max_completion_tokens: None,
        }
    }
    /// The same request with `max_tokens=n`.
    pub fn max_tokens(self, n: i64) -> ChatRequest {
        ChatRequest {
            max_tokens: Some(n),
            ..self
        }
    }
    /// The same request with `max_completion_tokens=n`.
    pub fn max_completion_tokens(self, n: i64) -> ChatRequest {
        ChatRequest {
            max_completion_tokens: Some(n),
            ..self
        }
    }
    /// The body bytes as they go out: compact JSON, keys `messages`, `model`, then
    /// `max_completion_tokens`, then `max_tokens` (each only when `Some`); non-ASCII text not escaped.
    pub fn to_json_bytes(&self) -> Vec<u8> {
        let mut body = Map::new();
        let messages = self.messages.iter().cloned().map(Value::Object).collect();
        body.insert("messages".to_string(), Value::Array(messages));
        body.insert("model".to_string(), Value::String(self.model.clone()));
        if let Some(n) = self.max_completion_tokens {
            body.insert("max_completion_tokens".to_string(), Value::from(n));
        }
        if let Some(n) = self.max_tokens {
            body.insert("max_tokens".to_string(), Value::from(n));
        }
        let options = crate::py::json::DumpOptions::default().unicode().compact();
        crate::py::json::dumps(&Value::Object(body), &options).into_bytes()
    }
}

// ---- the clients

/// The endpoint of `chat.completions.create`.
const CHAT_ENDPOINT: &str = "/chat/completions";
/// The endpoint of `models.list()`.
const MODELS_ENDPOINT: &str = "/models";

/// The time limits of a new client.
fn default_limits() -> (Duration, Duration) {
    (
        Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
    )
}

/// The argument, else the environment variable (an empty string is a value, not `None`).
fn arg_or_env(arg: Option<&str>, name: &str) -> Option<String> {
    match arg {
        Some(value) => Some(value.to_string()),
        None => crate::py::env::var(name),
    }
}

/// `organization` and `project` of both clients, read once at construction.
fn org_and_project() -> (Option<String>, Option<String>) {
    (
        crate::py::env::var("OPENAI_ORG_ID"),
        crate::py::env::var("OPENAI_PROJECT_ID"),
    )
}

/// `OpenAI-Organization` and `OpenAI-Project` when they are set (also when empty).
fn push_org_headers(
    headers: &mut Vec<(&'static str, String)>,
    organization: &Option<String>,
    project: &Option<String>,
) {
    if let Some(org) = organization {
        headers.push(("OpenAI-Organization", org.clone()));
    }
    if let Some(project) = project {
        headers.push(("OpenAI-Project", project.clone()));
    }
}

/// The answer of `chat.completions.create`: any JSON object; another value fails at `.choices`.
fn chat_answer(answer: wire::Success) -> Result<ChatCompletion, OpenAIError> {
    match wire::parse_success(answer.content_type.as_deref(), &answer.body)? {
        Value::Object(object) => Ok(ChatCompletion::construct(&object)),
        other => Err(OpenAIError::WrongBodyType {
            python_type: wire::json_type_name(&other),
            attribute: "choices",
        }),
    }
}

/// The answer of `models.list()`: any JSON object; another value fails in the page's set-up.
fn models_answer(answer: wire::Success) -> Result<(), OpenAIError> {
    match wire::parse_success(answer.content_type.as_deref(), &answer.body)? {
        Value::Object(_) => Ok(()),
        other => Err(OpenAIError::WrongBodyType {
            python_type: wire::json_type_name(&other),
            attribute: "_set_private_attributes",
        }),
    }
}

/// `openai.OpenAI`: the sync client. `Send + Sync`. `Debug` is written by hand and hides the key.
#[derive(Clone)]
pub struct OpenAI {
    api_key: String,
    base_url: String,
    organization: Option<String>,
    project: Option<String>,
    max_retries: u32,
    timeout: std::time::Duration,
    connect_timeout: std::time::Duration,
    /// The reqwest client, built at the first request.
    http: wire::HttpCell,
}

impl OpenAI {
    /// `OpenAI(api_key=api_key, base_url=base_url)`. Asks the seam `OPENAI_CLASS` first; not set: `build`.
    pub fn new(api_key: Option<&str>, base_url: Option<&str>) -> Result<OpenAI, OpenAIError> {
        if let Some(class) = OPENAI_CLASS.get() {
            return class(api_key, base_url);
        }
        OpenAI::build(api_key, base_url)
    }
    /// The real constructor (never asks the seam). Sends nothing.
    /// - `api_key`: `None` -> `py::env::var("OPENAI_API_KEY")`; still `None` ->
    ///   `Err(MissingCredentials(MISSING_API_KEY_TEXT))`. An empty string is kept (no `Authorization`
    ///   header is then sent).
    /// - `base_url`: `None` -> `py::env::var("OPENAI_BASE_URL")` -> `DEFAULT_BASE_URL`. An empty string is
    ///   NOT `None`: it is kept, and every request then fails with `Connection error.`.
    /// - `OPENAI_ORG_ID` and `OPENAI_PROJECT_ID` are read here and sent as `OpenAI-Organization` /
    ///   `OpenAI-Project`.
    /// - 2 retries, 600 s per request, 5 s to connect, redirects followed.
    pub fn build(api_key: Option<&str>, base_url: Option<&str>) -> Result<OpenAI, OpenAIError> {
        let Some(api_key) = arg_or_env(api_key, "OPENAI_API_KEY") else {
            return Err(OpenAIError::MissingCredentials(
                MISSING_API_KEY_TEXT.to_string(),
            ));
        };
        let (organization, project) = org_and_project();
        let base_url =
            arg_or_env(base_url, "OPENAI_BASE_URL").unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let (timeout, connect_timeout) = default_limits();
        Ok(OpenAI {
            api_key,
            base_url,
            organization,
            project,
            max_retries: DEFAULT_MAX_RETRIES,
            timeout,
            connect_timeout,
            http: OnceLock::new(),
        })
    }

    /// What every request of this client shares.
    fn settings(&self) -> wire::Settings {
        wire::Settings {
            user_agent: USER_AGENT,
            max_retries: self.max_retries,
            timeout: self.timeout,
            connect_timeout: self.connect_timeout,
        }
    }

    /// The headers beside `Accept` and `User-Agent`, in the order of the non-ASCII check.
    fn request_headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = self.auth_headers();
        push_org_headers(&mut headers, &self.organization, &self.project);
        headers
    }

    /// `client.chat.completions.create(..)`: `POST {base_url}/chat/completions` with the body of
    /// `req.to_json_bytes()` and the headers `Accept: application/json`, `Content-Type: application/json`,
    /// `User-Agent`, `Authorization: Bearer <key>` (a key that is not empty), `OpenAI-Organization`,
    /// `OpenAI-Project` (when set). The base path gets a trailing slash and the endpoint is glued on, not
    /// resolved (`/v1?tenant=a` gives path `/v1`, query `tenant=a/chat/completions`). Retried inside
    /// (408, 409, 429, >= 500, no answer; the waits go through `SLEEP` and `RANDOM`). A 2xx answer is
    /// not validated: any JSON object is `Ok`.
    /// Blocking: never call it, and never drop the client, on a thread that drives a tokio runtime.
    pub fn chat_completions_create(
        &self,
        req: &ChatRequest,
    ) -> Result<ChatCompletion, OpenAIError> {
        let request = wire::Request {
            body: Some(req.to_json_bytes()),
            url: wire::request_url(&self.base_url, CHAT_ENDPOINT, wire::Query::Keep),
            headers: self.request_headers(),
            endpoint: CHAT_ENDPOINT,
        };
        chat_answer(wire::send(&self.settings(), &self.http, &request)?)
    }
    /// `client.models.list()` with the result thrown away: `GET {base_url}/models`, no query, the same
    /// headers without `Content-Type`, the same retries. `Ok(())` for every 2xx answer whose body is a
    /// JSON object.
    pub fn models_list(&self) -> Result<(), OpenAIError> {
        let request = wire::Request {
            body: None,
            url: wire::request_url(&self.base_url, MODELS_ENDPOINT, wire::Query::Keep),
            headers: self.request_headers(),
            endpoint: MODELS_ENDPOINT,
        };
        models_answer(wire::send(&self.settings(), &self.http, &request)?)
    }

    /// `client.api_key`.
    pub fn api_key(&self) -> &str {
        &self.api_key
    }
    /// `str(client.base_url)`: the base URL with the `/` Python adds after its path (`https://h/v1` ->
    /// `https://h/v1/`; `http://localhost:4000` and the empty text stay as they are).
    pub fn base_url(&self) -> String {
        wire::shown_base_url(&self.base_url)
    }
    /// `client.organization` / `client.project`.
    pub fn organization(&self) -> Option<&str> {
        self.organization.as_deref()
    }
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }
    /// `client.auth_headers`: `[("Authorization", "Bearer <key>")]`, empty for an empty key.
    pub fn auth_headers(&self) -> Vec<(&'static str, String)> {
        if self.api_key.is_empty() {
            Vec::new()
        } else {
            vec![("Authorization", format!("Bearer {}", self.api_key))]
        }
    }
    /// `client.default_query`: empty.
    pub fn default_query(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// `client.max_retries`.
    pub fn max_retries(&self) -> u32 {
        self.max_retries
    }
    /// The time limit of one request.
    pub fn timeout(&self) -> std::time::Duration {
        self.timeout
    }
    /// `client.with_options(timeout=..)`: the request limit and the connect limit both become `timeout`.
    /// For tests; the program does not call it.
    pub fn with_timeout(self, timeout: std::time::Duration) -> OpenAI {
        OpenAI {
            timeout,
            connect_timeout: timeout,
            http: OnceLock::new(),
            ..self
        }
    }
    /// `client.with_options(max_retries=..)`. For tests.
    pub fn with_max_retries(self, max_retries: u32) -> OpenAI {
        OpenAI {
            max_retries,
            ..self
        }
    }
}
/// `OpenAI { base_url: "..", .. }`: no key.
impl std::fmt::Debug for OpenAI {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAI")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// `openai.AzureOpenAI`: the sync client of Azure OpenAI. `Send + Sync`; `Debug` hides key and token.
#[derive(Clone)]
pub struct AzureOpenAI {
    api_key: Option<String>,
    ad_token: Option<String>,
    api_version: String,
    base_url: String,
    organization: Option<String>,
    project: Option<String>,
    max_retries: u32,
    timeout: std::time::Duration,
    connect_timeout: std::time::Duration,
    /// The reqwest client, built at the first request.
    http: wire::HttpCell,
}

impl AzureOpenAI {
    /// `AzureOpenAI(api_key=, api_version=, azure_endpoint=)`. Sends nothing. In this order:
    /// - `api_key`: `None` -> `py::env::var("AZURE_OPENAI_API_KEY")` (never `OPENAI_API_KEY`);
    ///   `AZURE_OPENAI_AD_TOKEN` is always read; neither -> `Err(MissingCredentials(AZURE_MISSING_CREDENTIALS_TEXT))`.
    /// - `api_version`: `None` -> `py::env::var("OPENAI_API_VERSION")`, else
    ///   `Err(Builtin(ValueError(AZURE_MISSING_API_VERSION_TEXT)))`.
    /// - `azure_endpoint`: `None` -> `py::env::var("AZURE_OPENAI_ENDPOINT")` (never `OPENAI_BASE_URL`), else
    ///   `Err(Builtin(ValueError(AZURE_MISSING_ENDPOINT_TEXT)))`.
    /// - base URL = the endpoint without its trailing slashes + `/openai`. `OPENAI_ORG_ID` and
    ///   `OPENAI_PROJECT_ID` are read as in `OpenAI`. The same retries and time limits.
    pub fn new(
        api_key: Option<&str>,
        api_version: Option<&str>,
        azure_endpoint: Option<&str>,
    ) -> Result<AzureOpenAI, OpenAIError> {
        let api_key = arg_or_env(api_key, "AZURE_OPENAI_API_KEY");
        let ad_token = crate::py::env::var("AZURE_OPENAI_AD_TOKEN");
        if api_key.is_none() && ad_token.is_none() {
            return Err(OpenAIError::MissingCredentials(
                AZURE_MISSING_CREDENTIALS_TEXT.to_string(),
            ));
        }
        let Some(api_version) = arg_or_env(api_version, "OPENAI_API_VERSION") else {
            return Err(OpenAIError::Builtin(BuiltinError::ValueError(
                AZURE_MISSING_API_VERSION_TEXT.to_string(),
            )));
        };
        let Some(endpoint) = arg_or_env(azure_endpoint, "AZURE_OPENAI_ENDPOINT") else {
            return Err(OpenAIError::Builtin(BuiltinError::ValueError(
                AZURE_MISSING_ENDPOINT_TEXT.to_string(),
            )));
        };
        let base_url = format!("{}/openai", crate::py::text::rstrip_chars(&endpoint, "/"));
        let (organization, project) = org_and_project();
        let (timeout, connect_timeout) = default_limits();
        Ok(AzureOpenAI {
            api_key,
            ad_token,
            api_version,
            base_url,
            organization,
            project,
            max_retries: DEFAULT_MAX_RETRIES,
            timeout,
            connect_timeout,
            http: OnceLock::new(),
        })
    }

    /// What every request of this client shares.
    fn settings(&self) -> wire::Settings {
        wire::Settings {
            user_agent: AZURE_USER_AGENT,
            max_retries: self.max_retries,
            timeout: self.timeout,
            connect_timeout: self.connect_timeout,
        }
    }

    /// The headers beside `Accept` and `User-Agent`, in the order of the non-ASCII check:
    /// `Authorization` (the AD token when there is one, else a key that is not empty),
    /// `OpenAI-Organization`, `OpenAI-Project`, then `api-key` when there is no AD token.
    fn request_headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = Vec::new();
        match (&self.ad_token, &self.api_key) {
            (Some(token), _) => headers.push(("Authorization", format!("Bearer {token}"))),
            (None, Some(key)) if !key.is_empty() => {
                headers.push(("Authorization", format!("Bearer {key}")))
            }
            _ => {}
        }
        push_org_headers(&mut headers, &self.organization, &self.project);
        if self.ad_token.is_none() {
            headers.push(("api-key", self.api_key.clone().unwrap_or_default()));
        }
        headers
    }

    /// `api-version=<v>`, as httpx encodes a query parameter; nothing for the empty version.
    fn query(&self) -> wire::Query {
        if self.api_version.is_empty() {
            return wire::Query::Replace(None);
        }
        let value = crate::py::urlparse::quote(&self.api_version, " ").replace(' ', "+");
        wire::Query::Replace(Some(format!("api-version={value}")))
    }

    /// `POST {endpoint}/openai/deployments/{req.model}/chat/completions?api-version=<v>`; `model` stays in
    /// the body. The deployment name goes into the path raw (a space becomes `%20`, a `?` or `#` in it
    /// cuts the path); the query is `api-version=<v>` alone, and no query at all when the version is the
    /// empty text. Headers as `OpenAI`, with `User-Agent: AZURE_USER_AGENT` and: `api-key: <key>` plus
    /// `Authorization: Bearer <key>` (an empty key: an empty `api-key`, no `Authorization`); with an AD
    /// token: `Authorization: Bearer <ad token>` and no `api-key`. Retries, answer and errors as `OpenAI`.
    /// Blocking, as `OpenAI`.
    pub fn chat_completions_create(
        &self,
        req: &ChatRequest,
    ) -> Result<ChatCompletion, OpenAIError> {
        let endpoint = if wire::base_path_has_deployments(&self.base_url) {
            CHAT_ENDPOINT.to_string()
        } else {
            format!("/deployments/{}{CHAT_ENDPOINT}", req.model)
        };
        let request = wire::Request {
            body: Some(req.to_json_bytes()),
            url: wire::request_url(&self.base_url, &endpoint, self.query()),
            headers: self.request_headers(),
            endpoint: CHAT_ENDPOINT,
        };
        chat_answer(wire::send(&self.settings(), &self.http, &request)?)
    }
    /// `GET {endpoint}/openai/models?api-version=<v>`, the same headers without `Content-Type`.
    pub fn models_list(&self) -> Result<(), OpenAIError> {
        let request = wire::Request {
            body: None,
            url: wire::request_url(&self.base_url, MODELS_ENDPOINT, self.query()),
            headers: self.request_headers(),
            endpoint: MODELS_ENDPOINT,
        };
        models_answer(wire::send(&self.settings(), &self.http, &request)?)
    }

    /// `client.api_key`: the key, or `AZURE_MISSING_API_KEY` when only the AD token is there.
    pub fn api_key(&self) -> &str {
        self.api_key.as_deref().unwrap_or(AZURE_MISSING_API_KEY)
    }
    /// `str(client.base_url)`: `https://r.openai.azure.com/openai/` (an empty endpoint: `/openai/`).
    pub fn base_url(&self) -> String {
        wire::shown_base_url(&self.base_url)
    }
    pub fn organization(&self) -> Option<&str> {
        self.organization.as_deref()
    }
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }
    /// `client.auth_headers`, Python's property: `[("Authorization", "Bearer <api_key()>")]`, empty for an
    /// empty key. It is NOT what goes out with an AD token (see `chat_completions_create`).
    pub fn auth_headers(&self) -> Vec<(&'static str, String)> {
        let key = self.api_key();
        if key.is_empty() {
            Vec::new()
        } else {
            vec![("Authorization", format!("Bearer {key}"))]
        }
    }
    /// `client.default_query`: `[("api-version", <v>)]`, also for an empty version.
    pub fn default_query(&self) -> Vec<(String, String)> {
        vec![("api-version".to_string(), self.api_version.clone())]
    }
    pub fn max_retries(&self) -> u32 {
        self.max_retries
    }
    pub fn timeout(&self) -> std::time::Duration {
        self.timeout
    }
    pub fn with_timeout(self, timeout: std::time::Duration) -> AzureOpenAI {
        AzureOpenAI {
            timeout,
            connect_timeout: timeout,
            http: OnceLock::new(),
            ..self
        }
    }
    pub fn with_max_retries(self, max_retries: u32) -> AzureOpenAI {
        AzureOpenAI {
            max_retries,
            ..self
        }
    }
}
/// `AzureOpenAI { base_url: "..", api_version: "..", .. }`: no key, no token.
impl std::fmt::Debug for AzureOpenAI {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AzureOpenAI")
            .field("base_url", &self.base_url)
            .field("api_version", &self.api_version)
            .finish_non_exhaustive()
    }
}
// ---- errors

/// Which class of `APIStatusError` a status gives; `class_name()` is the Python class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    BadRequest,          // 400  BadRequestError
    Authentication,      // 401  AuthenticationError
    PermissionDenied,    // 403  PermissionDeniedError
    NotFound,            // 404  NotFoundError
    Conflict,            // 409  ConflictError
    UnprocessableEntity, // 422  UnprocessableEntityError
    RateLimit,           // 429  RateLimitError
    InternalServer,      // >= 500  InternalServerError
    Other,               // the rest (405, 408, 413, 418, 3xx)  APIStatusError
}
impl StatusKind {
    pub fn from_status(status_code: u16) -> StatusKind {
        match status_code {
            400 => StatusKind::BadRequest,
            401 => StatusKind::Authentication,
            403 => StatusKind::PermissionDenied,
            404 => StatusKind::NotFound,
            409 => StatusKind::Conflict,
            422 => StatusKind::UnprocessableEntity,
            429 => StatusKind::RateLimit,
            code if code >= 500 => StatusKind::InternalServer,
            _ => StatusKind::Other,
        }
    }
    pub fn class_name(&self) -> &'static str {
        match self {
            StatusKind::BadRequest => "BadRequestError",
            StatusKind::Authentication => "AuthenticationError",
            StatusKind::PermissionDenied => "PermissionDeniedError",
            StatusKind::NotFound => "NotFoundError",
            StatusKind::Conflict => "ConflictError",
            StatusKind::UnprocessableEntity => "UnprocessableEntityError",
            StatusKind::RateLimit => "RateLimitError",
            StatusKind::InternalServer => "InternalServerError",
            StatusKind::Other => "APIStatusError",
        }
    }
}

/// Everything the two constructors and the two calls can raise. `Display` is Python's `str(e)`, word
/// for word.
#[derive(Debug, Clone, PartialEq)]
pub enum OpenAIError {
    /// `openai.OpenAIError` of a constructor: no key (and, for Azure, no AD token). Holds the text.
    MissingCredentials(String),
    /// `APIStatusError` and its subclasses: the last answer had a status outside 200..=299.
    /// `message` is `str(e)`: `Error code: 400 - {'error': {..}}` (the JSON body as Python's `repr`; a
    /// JSON string bare), or the stripped body alone when it is not JSON, or `Error code: 404` when the
    /// body is empty. `body` is `e.body`: the value of the key `error` when the JSON body is an object
    /// that has it (also when that value is null or a string), else the whole JSON body, else the
    /// stripped text as a string.
    Status {
        kind: StatusKind,
        status_code: u16,
        message: String,
        body: Value,
    },
    /// `APIConnectionError`: no answer after the last try (also: a base URL that is no http(s) URL, a
    /// header value the HTTP layer refuses). Text: `CONNECTION_ERROR_TEXT`.
    Connection,
    /// `APITimeoutError`: the last try ran out of time. Text: `TIMEOUT_ERROR_TEXT`.
    Timeout,
    /// `AttributeError: '<python_type>' object has no attribute '<attribute>'`: a 2xx answer whose body
    /// is JSON but no object, or plain text under a content type that is not JSON. `python_type` is
    /// `str`, `list`, `int`, `float`, `bool` or `NoneType`; `attribute` is `choices` (the chat call) or
    /// `_set_private_attributes` (`models_list`). For the chat call Python RETURNS that value and the
    /// caller fails at its first `response.choices`, after it stored usage `None` and recorded the
    /// response with usage `None`; `models_list` raises it itself.
    WrongBodyType {
        python_type: &'static str,
        attribute: &'static str,
    },
    /// What Python raises that is not an openai error: `ValueError` (Azure: no API version, no endpoint),
    /// `UnicodeEncodeError` (a key, token, organization or project that is not ASCII: `'ascii' codec
    /// can't encode character '\xe9' in position 8: ordinal not in range(128)`), `UnicodeDecodeError` (a
    /// 2xx JSON body that is not UTF-8), and what a test's `OPENAI_CLASS` function returns.
    Builtin(BuiltinError),
    /// `json.JSONDecodeError`: a 2xx answer with a content type that ends in `json` whose body is not
    /// JSON (also an empty one, also on 204): `Expecting value: line 1 column 1 (char 0)`.
    Json(JSONDecodeError),
}

impl OpenAIError {
    /// The status error of an answer: `status_code` and the raw body bytes, by the rules of `Status`.
    /// What the clients use, and how a test's fake makes a `BadRequestError`.
    pub fn from_response(status_code: u16, body: &[u8]) -> OpenAIError {
        let decoded = wire::decode_replace(body);
        let text = crate::py::text::strip(&decoded);
        let (message, body) = match crate::py::json::loads(text) {
            Ok(parsed) => {
                let message = format!(
                    "Error code: {status_code} - {}",
                    crate::py::fmt::str_value(&parsed)
                );
                let body = match parsed {
                    Value::Object(mut object) if object.contains_key("error") => {
                        object.remove("error").unwrap_or(Value::Null)
                    }
                    other => other,
                };
                (message, body)
            }
            Err(_) if text.is_empty() => (
                format!("Error code: {status_code}"),
                Value::String(String::new()),
            ),
            Err(_) => (text.to_string(), Value::String(text.to_string())),
        };
        OpenAIError::Status {
            kind: StatusKind::from_status(status_code),
            status_code,
            message,
            body,
        }
    }
    /// `isinstance(e, openai.BadRequestError)`: a `Status` with status 400.
    pub fn is_bad_request(&self) -> bool {
        matches!(
            self,
            OpenAIError::Status {
                kind: StatusKind::BadRequest,
                ..
            }
        )
    }
    /// `isinstance(e, openai.OpenAIError)`: true for `MissingCredentials`, `Status`, `Connection`, `Timeout`.
    pub fn is_openai_error(&self) -> bool {
        matches!(
            self,
            OpenAIError::MissingCredentials(_)
                | OpenAIError::Status { .. }
                | OpenAIError::Connection
                | OpenAIError::Timeout
        )
    }
    /// `getattr(e, "body", None)`: `Some` for a `Status` (the JSON null is `Some(&Value::Null)`: Python's
    /// `None`), `None` for every other variant.
    pub fn body(&self) -> Option<&Value> {
        match self {
            OpenAIError::Status { body, .. } => Some(body),
            _ => None,
        }
    }
    /// `e.status_code` of a status error; `None` for the other variants.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            OpenAIError::Status { status_code, .. } => Some(*status_code),
            _ => None,
        }
    }
}

/// `str(e)`.
impl std::fmt::Display for OpenAIError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenAIError::MissingCredentials(text) => f.write_str(text),
            OpenAIError::Status { message, .. } => f.write_str(message),
            OpenAIError::Connection => f.write_str(CONNECTION_ERROR_TEXT),
            OpenAIError::Timeout => f.write_str(TIMEOUT_ERROR_TEXT),
            OpenAIError::WrongBodyType {
                python_type,
                attribute,
            } => {
                write!(f, "'{python_type}' object has no attribute '{attribute}'")
            }
            OpenAIError::Builtin(e) => e.fmt(f),
            OpenAIError::Json(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for OpenAIError {}
/// `class_name()` is `type(e).__name__`: `MissingCredentials`: OpenAIError; `Status`: the class of its
/// kind; `Connection`: APIConnectionError; `Timeout`: APITimeoutError; `WrongBodyType`: AttributeError;
/// `Builtin` and `Json`: the class of the error inside (ValueError, UnicodeEncodeError,
/// UnicodeDecodeError, AssertionError, JSONDecodeError).
impl crate::py::exceptions::PyException for OpenAIError {
    fn class_name(&self) -> &str {
        match self {
            OpenAIError::MissingCredentials(_) => "OpenAIError",
            OpenAIError::Status { kind, .. } => kind.class_name(),
            OpenAIError::Connection => "APIConnectionError",
            OpenAIError::Timeout => "APITimeoutError",
            OpenAIError::WrongBodyType { .. } => "AttributeError",
            OpenAIError::Builtin(e) => e.class_name(),
            OpenAIError::Json(e) => e.class_name(),
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

// ---- the answer: `src/deps/openai/chat.rs`

pub mod chat;
mod wire;

/// The same four types at the facade's top level (`openai::ChatCompletion`), as the spec names them.
pub use chat::{ChatCompletion, Choice, Message, Usage};

// ---- seams for tests

/// `time.sleep(seconds)` as the retry loop calls it.
pub type SleepFn = std::sync::Arc<dyn Fn(f64) + Send + Sync>;
/// `random()` as the retry loop calls it for the jitter: a number in `[0, 1)`.
pub type RandomFn = std::sync::Arc<dyn Fn() -> f64 + Send + Sync>;
/// The wait between two tries. Not set (the program): `std::thread::sleep`. A test sets a function that
/// records the seconds and returns at once.
pub static SLEEP: Patch<SleepFn> = Patch::new("openai._base_client.time.sleep");
/// The random number of the jitter: the wait is `min(0.5 * 2^n, 8) * (1 - 0.25 * random())`. Not set (the
/// program): a real random number. A test sets `|| 0.0` (the longest waits: 0.5, 1.0) or `|| 1.0` (the
/// shortest: 0.375, 0.75).
pub static RANDOM: Patch<RandomFn> = Patch::new("openai._base_client.random");
/// The name `openai.OpenAI` as a test replaces it (`monkeypatch.setattr(openai, "OpenAI", fake)`).
pub type OpenAIClass =
    std::sync::Arc<dyn Fn(Option<&str>, Option<&str>) -> Result<OpenAI, OpenAIError> + Send + Sync>;
/// `OpenAI::new` asks it first, at every call. Not set (the program): `OpenAI::build`. A fake that must
/// refuse returns `Err(OpenAIError::Builtin(BuiltinError::AssertionError(..)))`; one that wants a real
/// client calls `OpenAI::build`.
pub static OPENAI_CLASS: Patch<OpenAIClass> = Patch::new("openai.OpenAI");

#[cfg(test)]
mod tests;
