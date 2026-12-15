//! Provider "anthropic" of the `litellm` facade: Anthropic's Messages API, request and answer, as
//! litellm 1.100.4 sends and reads them (probes p01-p05). Claude through Bedrock InvokeModel shares
//! `request_body(None, ..)` and `read_answer`.
//!
//! Where litellm fails inside its own code (a key missing in the answer, a value of the wrong type), the
//! error text is the one Python's built-in exception gives (`KeyError: 'content'` is `'content'`,
//! `TypeError: 'NoneType' object is not iterable`, ..), because `exception_type` puts that text into the
//! APIConnectionError it raises.

use super::{
    model_map, print_feedback, print_provider_list, Choice, ChoiceMessage, ErrorClass, HttpRequest,
    Io, LitellmError, Message, ModelResponse, PromptTokensDetails, SendError, Usage,
};
use crate::py::fmt::{float_repr, repr_str, str_value};
use crate::py::json::{dumps, loads, DumpOptions};
use crate::py::text;
use serde_json::{Map, Value};

/// litellm's default endpoint of the Messages API.
const DEFAULT_URL: &str = "https://api.anthropic.com/v1/messages";
/// The suffix litellm adds to a base URL that does not end with it.
const URL_SUFFIX: &str = "/v1/messages";
/// `anthropic-version` of every request.
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// `anthropic_version` of the InvokeModel body.
const BEDROCK_ANTHROPIC_VERSION: &str = "bedrock-2023-05-31";
/// `_EMPTY_TEXT_PLACEHOLDER` of `litellm_core_utils/prompt_templates/factory.py`.
const EMPTY_TEXT_PLACEHOLDER: &str =
    "[System: Empty message content sanitised to satisfy protocol]";
/// A key that starts so is an OAuth token (`ANTHROPIC_OAUTH_TOKEN_PREFIX`).
const OAUTH_TOKEN_PREFIX: &str = "sk-ant-oat";
/// `ANTHROPIC_OAUTH_BETA_HEADER`.
const OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";
/// A system block Bedrock refuses, dropped on the InvokeModel route (`should_strip_billing_metadata`).
const BILLING_HEADER_PREFIX: &str = "x-anthropic-billing-header:";
/// The text of the AuthenticationError raised when no key is found (`validate_environment`).
const MISSING_KEY: &str = "Missing Anthropic API Key - A call is being made to anthropic but no key is set \
either in the environment variables or via params. Please set `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` \
in your environment vars";
/// The text of httpx's TooManyRedirects.
const TOO_MANY_REDIRECTS: &str = "Exceeded maximum allowed redirects.";

/// Provider "anthropic": `model` is the text after the first "anthropic/".
pub(crate) fn complete(
    io: &Io<'_>,
    model: &str,
    messages: &[Message],
    max_tokens: u64,
    api_key: Option<&str>,
) -> Result<ModelResponse, LitellmError> {
    // `validate_environment` runs before anything is printed or sent.
    let auth = auth_headers(io, api_key).ok_or_else(|| {
        LitellmError::new(
            ErrorClass::AuthenticationError,
            401,
            "anthropic",
            model,
            MISSING_KEY,
        )
    })?;
    // litellm looks the bare name up twice (`get_llm_provider` without the provider) and prints each time.
    if !model_map::knows_model(model) {
        print_provider_list(io);
        print_provider_list(io);
    }
    let body = request_body(Some(model), messages, max_tokens);
    let mut headers = vec![
        (
            "anthropic-version".to_string(),
            ANTHROPIC_VERSION.to_string(),
        ),
        ("accept".to_string(), "application/json".to_string()),
        ("content-type".to_string(), "application/json".to_string()),
    ];
    headers.extend(auth);
    let request = HttpRequest {
        url: messages_url(io),
        headers,
        body: dumps(&body, &DumpOptions::default()).into_bytes(),
    };
    let raised = match io.transport.post(&request) {
        Ok(response) if (200..300).contains(&response.status) => {
            return read_answer(io, "anthropic", model, &response.body);
        }
        // `raise_for_status`: the handler raises AnthropicError(status, response.text).
        Ok(response) => Raised::Provider {
            status: response.status,
            text: response.text(),
        },
        // A failed send: AnthropicError(getattr(e, "status_code", 500), str(e)); httpx's timeouts are
        // turned into litellm.Timeout (status 408) by litellm's HTTP client first.
        Err(SendError::Timeout(_)) => Raised::Provider {
            status: 408,
            text: format!(
                "litellm.Timeout: Connection timed out after {} seconds.",
                float_repr(io.timeout_seconds)
            ),
        },
        Err(SendError::TooManyRedirects(_)) => Raised::Provider {
            status: 500,
            text: TOO_MANY_REDIRECTS.to_string(),
        },
        Err(SendError::Other(text)) => Raised::Provider { status: 500, text },
    };
    Err(exception_type(io, Route::Anthropic, model, raised))
}

/// The Messages body. `model` Some: Anthropic's form (`model` first). None: the InvokeModel form (no
/// `model`, `"anthropic_version": "bedrock-2023-05-31"` last). The empty-prompt rule is applied here.
pub(crate) fn request_body(
    model: Option<&str>,
    messages: &[Message],
    max_tokens: u64,
) -> serde_json::Value {
    let bedrock = model.is_none();
    // `translate_system_message`: one block per non-empty system message.
    let system: Vec<Value> = messages
        .iter()
        .filter(|m| m.role == "system" && !m.content.is_empty())
        .filter(|m| !(bedrock && m.content.starts_with(BILLING_HEADER_PREFIX)))
        .map(|m| text_block(&m.content))
        .collect();
    // `anthropic_messages_pt`: consecutive user messages make one user turn, one text block each, an
    // empty or blank text replaced by the placeholder (`_sanitize_empty_text_content`).
    let user: Vec<Value> = messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| {
            if text::strip(&m.content).is_empty() {
                text_block(EMPTY_TEXT_PLACEHOLDER)
            } else {
                text_block(&m.content)
            }
        })
        .collect();
    let mut turns = Vec::new();
    if !user.is_empty() {
        let mut turn = Map::new();
        turn.insert("role".to_string(), Value::from("user"));
        turn.insert("content".to_string(), Value::Array(user));
        turns.push(Value::Object(turn));
    }
    let mut body = Map::new();
    if let Some(model) = model {
        body.insert("model".to_string(), Value::from(model));
    }
    body.insert("messages".to_string(), Value::Array(turns));
    body.insert("max_tokens".to_string(), Value::from(max_tokens));
    if !system.is_empty() {
        body.insert("system".to_string(), Value::Array(system));
    }
    if bedrock {
        body.insert(
            "anthropic_version".to_string(),
            Value::from(BEDROCK_ANTHROPIC_VERSION),
        );
    }
    Value::Object(body)
}

/// Reads a status-200 Messages answer. `llm_provider` and `model` go into the error it may return
/// (which is already printed for: it calls `print_feedback` where Python prints).
pub(crate) fn read_answer(
    io: &Io<'_>,
    llm_provider: &str,
    model: &str,
    body: &[u8],
) -> Result<ModelResponse, LitellmError> {
    let route = if llm_provider == "bedrock" {
        Route::Bedrock
    } else {
        Route::Anthropic
    };
    parse_answer(body).map_err(|raised| exception_type(io, route, model, raised))
}

/// `{"type": "text", "text": text}`.
fn text_block(text: &str) -> Value {
    let mut block = Map::new();
    block.insert("type".to_string(), Value::from("text"));
    block.insert("text".to_string(), Value::from(text));
    Value::Object(block)
}

// ---- key and URL

/// `get_secret_str(name)`: the variable, but None when it reads as a boolean ("true" / "false" in any
/// case, blanks around it), which `get_secret` turns into a bool.
fn secret_str(io: &Io<'_>, name: &str) -> Option<String> {
    (io.env)(name).filter(|value| !reads_as_bool(value))
}

/// `str_to_bool(value) is not None`.
fn reads_as_bool(value: &str) -> bool {
    let lower = text::strip(value).to_lowercase();
    lower == "true" || lower == "false"
}

/// The auth headers of the call, or None when there is no key at all (the AuthenticationError).
///
/// `api_key or os.environ.get("ANTHROPIC_API_KEY")` (main.py), then `validate_environment`: only when
/// that is None, ANTHROPIC_AUTH_TOKEN. An OAuth token goes as a Bearer token with its beta header.
fn auth_headers(io: &Io<'_>, api_key: Option<&str>) -> Option<Vec<(String, String)>> {
    let key = match api_key.filter(|key| !key.is_empty()) {
        Some(key) => Some(key.to_string()),
        None => (io.env)("ANTHROPIC_API_KEY"),
    };
    let token = if key.is_none() {
        secret_str(io, "ANTHROPIC_AUTH_TOKEN")
    } else {
        None
    };
    if key.is_none() && token.is_none() {
        return None;
    }
    let key = key.unwrap_or_default();
    let token = token.unwrap_or_default();
    let mut headers = Vec::new();
    if key.starts_with(OAUTH_TOKEN_PREFIX) {
        headers.push(("authorization".to_string(), format!("Bearer {key}")));
        headers.push((
            "anthropic-dangerous-direct-browser-access".to_string(),
            "true".to_string(),
        ));
        headers.push(("anthropic-beta".to_string(), OAUTH_BETA_HEADER.to_string()));
    } else if !token.is_empty() && key.is_empty() {
        headers.push(("authorization".to_string(), format!("Bearer {token}")));
    } else if !key.is_empty() {
        headers.push(("x-api-key".to_string(), key));
    }
    Some(headers)
}

/// ANTHROPIC_API_BASE, else ANTHROPIC_BASE_URL (empty counts as unset, and so does "false", which
/// `get_secret` reads as a bool), else the default; "/v1/messages" added unless the text ends with it or
/// LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX is "true".
fn messages_url(io: &Io<'_>) -> String {
    let set = |name: &str| {
        (io.env)(name)
            .filter(|value| !value.is_empty() && text::strip(value).to_lowercase() != "false")
    };
    let mut url = set("ANTHROPIC_API_BASE")
        .or_else(|| set("ANTHROPIC_BASE_URL"))
        .unwrap_or_else(|| DEFAULT_URL.to_string());
    let disable_suffix = (io.env)("LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX")
        .is_some_and(|value| text::strip(&value).to_lowercase() == "true");
    if !disable_suffix && !url.ends_with(URL_SUFFIX) {
        url.push_str(URL_SUFFIX);
    }
    url
}

// ---- errors: litellm's `exception_type` for the two providers that read a Messages answer

/// Which mapping of `exception_type` applies (`custom_llm_provider`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Anthropic,
    Bedrock,
}

impl Route {
    /// `llm_provider` of the error.
    fn provider(self) -> &'static str {
        match self {
            Route::Anthropic => "anthropic",
            Route::Bedrock => "bedrock",
        }
    }

    /// `exception_provider`: "AnthropicException", "BedrockException".
    fn exception_provider(self) -> &'static str {
        match self {
            Route::Anthropic => "AnthropicException",
            Route::Bedrock => "BedrockException",
        }
    }
}

/// An exception raised inside litellm, before `exception_type` maps it.
#[derive(Debug, Clone, PartialEq)]
enum Raised {
    /// `AnthropicError(status_code, message)`: it has a request and a response of that status.
    Provider { status: u16, text: String },
    /// A built-in exception of Python (KeyError, TypeError, AttributeError): `str(e)`.
    Builtin(String),
}

impl Raised {
    /// `KeyError(key)`: its text is the key's repr.
    fn key_error(key: &str) -> Raised {
        Raised::Builtin(repr_str(key))
    }

    /// `error_str` of `exception_type`: `e.message`, or `str(e)`.
    fn error_str(&self) -> &str {
        match self {
            Raised::Provider { text, .. } | Raised::Builtin(text) => text,
        }
    }

    /// The status an error class that keeps the original response gets: the response's own, or the
    /// class's default when a built-in exception has none.
    fn response_status(&self, default: u16) -> u16 {
        match self {
            Raised::Provider { status, .. } => *status,
            Raised::Builtin(_) => default,
        }
    }
}

/// `exception_type(model, original_exception, custom_llm_provider)`: prints the feedback block, then
/// maps the exception to litellm's class, status and text.
fn exception_type(io: &Io<'_>, route: Route, model: &str, raised: Raised) -> LitellmError {
    print_feedback(io);
    let e = raised.error_str();
    if [
        "Request Timeout Error",
        "Request timed out",
        "Timed out generating response",
        "The read operation timed out",
    ]
    .iter()
    .any(|words| e.contains(words))
    {
        return error(
            ErrorClass::Timeout,
            408,
            route,
            model,
            &format!("APITimeoutError - Request timed out. Error_str: {e}"),
        );
    }
    let mapped = match route {
        Route::Anthropic => map_anthropic(route, model, &raised),
        Route::Bedrock => map_bedrock(route, model, &raised),
    };
    if let Some(mapped) = mapped {
        return mapped;
    }
    if let Some(mapped) = map_by_status(route, model, &raised) {
        return mapped;
    }
    // The last resort: APIConnectionError. With a request (a provider error) the text is framed; a
    // built-in exception gives `str(e)` followed by a traceback (left out).
    let text = match &raised {
        Raised::Provider { text, .. } => format!("{} - {text}", route.exception_provider()),
        Raised::Builtin(text) => text.clone(),
    };
    error(ErrorClass::APIConnectionError, 500, route, model, &text)
}

/// `LitellmError::new` with the route's provider name.
fn error(class: ErrorClass, status: u16, route: Route, model: &str, text: &str) -> LitellmError {
    LitellmError::new(class, status, route.provider(), model, text)
}

/// An error of a litellm class the facade's `ErrorClass` does not list (ContentPolicyViolationError,
/// APIError): the message keeps Python's class name, `class` is the nearest listed one.
fn unlisted(
    class: ErrorClass,
    python_name: &str,
    status: u16,
    route: Route,
    model: &str,
    text: &str,
) -> LitellmError {
    LitellmError {
        class,
        status_code: Some(status),
        message: format!("litellm.{python_name}: {text}"),
        llm_provider: route.provider().to_string(),
        model: model.to_string(),
    }
}

/// `ContextWindowExceededError(message)`: its text is BadRequestError's, prefixed once more.
fn context_window(route: Route, model: &str, text: &str) -> LitellmError {
    error(
        ErrorClass::ContextWindowExceededError,
        400,
        route,
        model,
        &format!("litellm.BadRequestError: {text}"),
    )
}

/// `ExceptionCheckers.is_error_str_context_window_exceeded`.
fn is_context_window_text(error_str: &str) -> bool {
    let lower = error_str.to_lowercase();
    if lower.contains("string_above_max_length") {
        return false;
    }
    if lower.contains("invalid 'user'") && lower.contains("string too long") {
        return false;
    }
    const KNOWN: [&str; 9] = [
        "exceed context limit",
        "this model's maximum context length is",
        "string too long. expected a string with maximum length",
        "model's maximum context limit",
        "is longer than the model's context length",
        "input tokens exceed the configured limit",
        "`inputs` tokens + `max_new_tokens` must be",
        "exceeds the available context size",
        "exceeds the maximum number of tokens allowed",
    ];
    KNOWN.iter().any(|known| lower.contains(known))
        || (lower.contains("current length is") && lower.contains("while limit is"))
        || (lower.contains("maximum input length is") && lower.contains("tokens"))
}

/// `_map_anthropic_exception`.
fn map_anthropic(route: Route, model: &str, raised: &Raised) -> Option<LitellmError> {
    let e = raised.error_str();
    if e.contains("prompt is too long") || e.contains("prompt: length") || is_context_window_text(e)
    {
        return Some(context_window(
            route,
            model,
            &format!("AnthropicError - {e}"),
        ));
    }
    if e.contains("overloaded_error") || e.contains("Overloaded") {
        return Some(error(
            ErrorClass::InternalServerError,
            500,
            route,
            model,
            &format!("AnthropicError - {e}"),
        ));
    }
    if e.contains("Invalid API Key") {
        return Some(error(
            ErrorClass::AuthenticationError,
            401,
            route,
            model,
            &format!("AnthropicError - {e}"),
        ));
    }
    if e.contains("content filtering policy") {
        return Some(unlisted(
            ErrorClass::BadRequestError,
            "ContentPolicyViolationError",
            400,
            route,
            model,
            &format!("AnthropicError - {e}"),
        ));
    }
    if e.contains("Client error '400 Bad Request'") {
        return Some(error(
            ErrorClass::BadRequestError,
            400,
            route,
            model,
            &format!("AnthropicError - {e}"),
        ));
    }
    let Raised::Provider { status, .. } = raised else {
        return None;
    };
    let framed = format!("AnthropicException - {e}");
    let (class, code, text) = match status {
        401 => (ErrorClass::AuthenticationError, 401, framed),
        403 => (ErrorClass::PermissionDeniedError, 403, framed),
        400 | 413 => (ErrorClass::BadRequestError, 400, framed),
        404 => (ErrorClass::NotFoundError, 404, framed),
        408 => (ErrorClass::Timeout, 408, framed),
        429 => (ErrorClass::RateLimitError, 429, framed),
        500 | 529 => (
            ErrorClass::InternalServerError,
            500,
            format!("{framed}. Handle with `litellm.InternalServerError`."),
        ),
        502 => (
            ErrorClass::BadGatewayError,
            502,
            format!("AnthropicException BadGatewayError - {e}"),
        ),
        503 => (
            ErrorClass::ServiceUnavailableError,
            503,
            format!("{framed}. Handle with `litellm.ServiceUnavailableError`."),
        ),
        504 => (
            ErrorClass::Timeout,
            504,
            format!("AnthropicException Timeout - {e}"),
        ),
        _ => return None,
    };
    Some(error(class, code, route, model, &text))
}

/// `_map_bedrock_exception`, for what a Messages answer of status 200 can raise: the checks on the
/// text (its branches by status match no 2xx status).
fn map_bedrock(route: Route, model: &str, raised: &Raised) -> Option<LitellmError> {
    let e = raised.error_str();
    let framed = format!("BedrockException - {e}");
    if [
        "too many tokens",
        "expected maxLength:",
        "Input is too long",
        "prompt is too long",
        "prompt: length: 1..",
        "Too many input tokens",
    ]
    .iter()
    .any(|words| e.contains(words))
    {
        return Some(context_window(
            route,
            model,
            &format!("BedrockException: Context Window Error - {e}"),
        ));
    }
    let bad_request = |text: String| {
        error(
            ErrorClass::BadRequestError,
            raised.response_status(400),
            route,
            model,
            &text,
        )
    };
    if e.contains("Conversation blocks and tool result blocks cannot be provided in the same turn.")
    {
        return Some(bad_request(format!(
            "{framed}\n. Enable 'litellm.modify_params=True' (for PROXY do: `litellm_settings::modify_params: True`) \
             to insert a dummy assistant message and fix this error."
        )));
    }
    if e.contains("Malformed input request") {
        return Some(bad_request(framed));
    }
    if e.contains("A conversation must start with a user message.") {
        return Some(bad_request(format!(
            "{framed}\n. Pass in default user message via `completion(..,user_continue_message=)` or enable \
             `litellm.modify_params=True`.\nFor Proxy: do via `litellm_settings::modify_params: True` or \
             user_continue_message under `litellm_params`"
        )));
    }
    if e.contains("Unable to locate credentials")
        || e.contains("The security token included in the request is invalid")
    {
        return Some(error(
            ErrorClass::AuthenticationError,
            raised.response_status(401),
            route,
            model,
            &format!("BedrockException Invalid Authentication - {e}"),
        ));
    }
    if e.contains("AccessDeniedException") {
        return Some(error(
            ErrorClass::PermissionDeniedError,
            raised.response_status(403),
            route,
            model,
            &format!("BedrockException PermissionDeniedError - {e}"),
        ));
    }
    if e.contains("throttlingException") || e.contains("ThrottlingException") {
        return Some(error(
            ErrorClass::RateLimitError,
            429,
            route,
            model,
            &format!("BedrockException: Rate Limit Error - {e}"),
        ));
    }
    if e.contains("Connect timeout on endpoint URL") || e.contains("timed out") {
        return Some(error(
            ErrorClass::Timeout,
            408,
            route,
            model,
            &format!("BedrockException: Timeout Error - {e}"),
        ));
    }
    if e.contains("Could not process image") {
        return Some(error(
            ErrorClass::InternalServerError,
            500,
            route,
            model,
            &framed,
        ));
    }
    None
}

/// `_map_exception_by_status`, for the statuses of 400 and above the provider's mapping left: another
/// 4xx is a BadRequestError that keeps the status, another 5xx an APIError.
fn map_by_status(route: Route, model: &str, raised: &Raised) -> Option<LitellmError> {
    let Raised::Provider { status, text } = raised else {
        return None;
    };
    let status = *status;
    if status < 400 {
        return None;
    }
    let message = format!("{} - {text}", route.exception_provider());
    let (class, code) = match status {
        401 => (ErrorClass::AuthenticationError, 401),
        403 => (ErrorClass::PermissionDeniedError, 403),
        404 => (ErrorClass::NotFoundError, 404),
        408 => (ErrorClass::Timeout, 408),
        429 => (ErrorClass::RateLimitError, 429),
        500 => (ErrorClass::InternalServerError, 500),
        502 => (ErrorClass::BadGatewayError, 502),
        503 => (ErrorClass::ServiceUnavailableError, 503),
        504 => (ErrorClass::Timeout, 504),
        s if s < 500 => (ErrorClass::BadRequestError, s),
        s => {
            return Some(unlisted(
                ErrorClass::InternalServerError,
                "APIError",
                s,
                route,
                model,
                &message,
            ))
        }
    };
    Some(error(class, code, route, model, &message))
}

// ---- the answer: `AnthropicConfig.transform_response`

/// `type(v).__name__` of a JSON value as Python reads it.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `bool(v)`.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `int(v)` of a number (a bool is an int in Python; a float is cut toward zero); None for other types.
fn py_int(v: &Value) -> Option<i128> {
    match v {
        Value::Bool(b) => Some(i128::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
            // `as` saturates a float that is out of range, as no count of tokens is.
            .or_else(|| n.as_f64().map(|x| x.trunc() as i128)),
        _ => None,
    }
}

/// A count as the facade's `Usage` holds it (a negative count of Python is 0 here).
fn count(n: i128) -> u64 {
    u64::try_from(n.max(0)).unwrap_or(u64::MAX)
}

/// `TypeError: <type> indices must be ..` of `v["key"]` on a value that is no dict.
fn subscript_error(v: &Value) -> Raised {
    Raised::Builtin(match v {
        Value::String(_) => "string indices must be integers, not 'str'".to_string(),
        Value::Array(_) => "list indices must be integers or slices, not str".to_string(),
        other => format!("'{}' object is not subscriptable", type_name(other)),
    })
}

/// `key in v`: dict keys, list items, a substring of a str; a TypeError for anything else.
fn py_in(key: &str, v: &Value) -> Result<bool, Raised> {
    match v {
        Value::Object(map) => Ok(map.contains_key(key)),
        Value::Array(items) => Ok(items.iter().any(|item| item.as_str() == Some(key))),
        Value::String(s) => Ok(s.contains(key)),
        other => Err(Raised::Builtin(format!(
            "argument of type '{}' is not iterable",
            type_name(other)
        ))),
    }
}

/// The items `for x in v` walks, when they are all dicts; the error Python meets otherwise. A str
/// gives its characters and a dict its keys (strs both): `on_str` is the error such an item causes.
fn iterate<'a>(v: &'a Value, on_str: &dyn Fn() -> Raised) -> Result<Vec<&'a Value>, Raised> {
    match v {
        Value::Array(items) => Ok(items.iter().collect()),
        Value::String(s) if s.is_empty() => Ok(Vec::new()),
        Value::Object(map) if map.is_empty() => Ok(Vec::new()),
        Value::String(_) | Value::Object(_) => Err(on_str()),
        other => Err(Raised::Builtin(format!(
            "'{}' object is not iterable",
            type_name(other)
        ))),
    }
}

/// `text += value` with `text` a str.
fn concat_str(text: &mut String, value: &Value) -> Result<(), Raised> {
    match value {
        Value::String(s) => {
            text.push_str(s);
            Ok(())
        }
        other => Err(Raised::Builtin(format!(
            "can only concatenate str (not \"{}\") to str",
            type_name(other)
        ))),
    }
}

/// `_FINISH_REASON_MAP.get(stop_reason)`, "stop" when unmapped (`map_finish_reason`).
fn map_finish_reason(stop_reason: &Value) -> Result<&'static str, Raised> {
    let reason = match stop_reason {
        Value::Array(_) | Value::Object(_) => {
            return Err(Raised::Builtin(format!(
                "unhashable type: '{}'",
                type_name(stop_reason)
            )));
        }
        Value::String(s) => s.as_str(),
        _ => return Ok("stop"),
    };
    Ok(match reason {
        "max_tokens" | "compaction" | "MAX_TOKENS" | "length" => "length",
        "tool_use" | "tool_calls" => "tool_calls",
        "refusal"
        | "ERROR_TOXIC"
        | "SAFETY"
        | "RECITATION"
        | "LANGUAGE"
        | "OTHER"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "sensitive"
        | "guardrail_intervened"
        | "content_filter"
        | "content_filtered" => "content_filter",
        "function_call" => "function_call",
        _ => "stop",
    })
}

/// The body as `httpx.Response.json()` reads it: a UTF-8 BOM dropped, bytes that are not UTF-8 refused
/// with the codec's text, then `json.loads`.
fn parse_json(body: &[u8]) -> Result<Value, String> {
    let bytes = body
        .strip_prefix(b"\xef\xbb\xbf".as_slice())
        .unwrap_or(body);
    let text = text::decode_utf8(bytes, text::Errors::Strict).map_err(|e| e.to_string())?;
    loads(&text).map_err(|e| e.to_string())
}

/// Reads a 2xx answer as `AnthropicConfig.transform_response` does, in its order: JSON, an `error`
/// key, the content blocks, `stop_reason`, `usage`, `model`.
fn parse_answer(body: &[u8]) -> Result<ModelResponse, Raised> {
    let answer = parse_json(body).map_err(|e| Raised::Provider {
        status: 200,
        text: format!(
            "Unable to get json response - {e}, Original Response: {}",
            String::from_utf8_lossy(body)
        ),
    })?;
    // `"error" in completion_response`; a list or a str then fails at its first `["..."]`.
    let m = match &answer {
        Value::Object(m) => m,
        Value::Array(_) | Value::String(_) => return Err(subscript_error(&answer)),
        other => {
            return Err(py_in("error", other)
                .err()
                .unwrap_or_else(|| subscript_error(other)))
        }
    };
    if let Some(error) = m.get("error") {
        return Err(Raised::Provider {
            status: 200,
            text: str_value(error),
        });
    }
    let content = read_content(m)?;
    let stop_reason = m
        .get("stop_reason")
        .ok_or_else(|| Raised::key_error("stop_reason"))?;
    let finish_reason = map_finish_reason(stop_reason)?;
    let usage = read_usage(m)?;
    let model = match m.get("model").ok_or_else(|| Raised::key_error("model"))? {
        Value::Null => None,
        other => Some(str_value(other)),
    };
    Ok(ModelResponse {
        model,
        choices: vec![Choice {
            finish_reason: Some(finish_reason.to_string()),
            message: ChoiceMessage { content },
        }],
        usage: Some(usage),
    })
}

/// `extract_response_content`: the text of all text blocks joined, None when there is none. Checks the
/// keys and types each kind of block is read with.
fn read_content(m: &Map<String, Value>) -> Result<Option<String>, Raised> {
    let content = m
        .get("content")
        .ok_or_else(|| Raised::key_error("content"))?;
    let string_indices =
        || Raised::Builtin("string indices must be integers, not 'str'".to_string());
    let mut text = String::new();
    let mut thinking_blocks = Vec::new();
    for block in iterate(content, &string_indices)? {
        let Value::Object(b) = block else {
            return Err(subscript_error(block));
        };
        let kind = b.get("type").ok_or_else(|| Raised::key_error("type"))?;
        match kind.as_str() {
            Some("text") => {
                concat_str(
                    &mut text,
                    b.get("text").ok_or_else(|| Raised::key_error("text"))?,
                )?;
            }
            // `convert_tool_use_to_openai_format`: no tool was sent, the call is only read.
            Some("tool_use" | "server_tool_use") => {
                for key in ["id", "name", "input"] {
                    b.get(key).ok_or_else(|| Raised::key_error(key))?;
                }
            }
            Some(kind) if kind.ends_with("_tool_result") => {}
            Some("thinking" | "redacted_thinking") => thinking_blocks.push(b),
            Some(_) => {}
            None => {
                return Err(Raised::Builtin(format!(
                    "'{}' object has no attribute 'endswith'",
                    type_name(kind)
                )));
            }
        }
        // Citations: `{**citation, ..} for citation in content["citations"]`.
        if let Some(citations) = b.get("citations").filter(|c| !c.is_null()) {
            let not_a_mapping = || Raised::Builtin("'str' object is not a mapping".to_string());
            for citation in iterate(citations, &not_a_mapping)? {
                if !citation.is_object() {
                    return Err(Raised::Builtin(format!(
                        "'{}' object is not a mapping",
                        type_name(citation)
                    )));
                }
            }
        }
    }
    // `reasoning_content += block.get("thinking")` for each thinking block whose value is not None.
    let mut reasoning = String::new();
    for block in thinking_blocks {
        if let Some(thinking) = block.get("thinking").filter(|t| !t.is_null()) {
            concat_str(&mut reasoning, thinking)?;
        }
    }
    Ok(if text.is_empty() { None } else { Some(text) })
}

/// `sum(it.get(key, 0) or 0 for it in iterations)`.
fn sum_iterations(iterations: &Value, key: &str) -> Result<i128, Raised> {
    let no_get = || Raised::Builtin("'str' object has no attribute 'get'".to_string());
    let mut total: i128 = 0;
    for item in iterate(iterations, &no_get)? {
        let Value::Object(it) = item else {
            return Err(Raised::Builtin(format!(
                "'{}' object has no attribute 'get'",
                type_name(item)
            )));
        };
        match it.get(key).filter(|v| truthy(v)) {
            None => {}
            Some(v) => match py_int(v) {
                Some(n) => total += n,
                None => {
                    return Err(Raised::Builtin(format!(
                        "unsupported operand type(s) for +: 'int' and '{}'",
                        type_name(v)
                    )));
                }
            },
        }
    }
    Ok(total)
}

/// `prompt_tokens += usage[key]` when the key is there and not None; the value added.
fn add_cache_count(
    usage: &Map<String, Value>,
    key: &str,
    prompt_tokens: &mut i128,
) -> Result<i128, Raised> {
    match usage.get(key).filter(|v| !v.is_null()) {
        None => Ok(0),
        Some(v) => {
            let n = py_int(v).ok_or_else(|| {
                Raised::Builtin(format!(
                    "unsupported operand type(s) for +=: 'int' and '{}'",
                    type_name(v)
                ))
            })?;
            *prompt_tokens += n;
            Ok(n)
        }
    }
}

/// `calculate_usage(completion_response["usage"])`: prompt = input + cache write + cache read,
/// completion = output, cached = cache read. A count that is no number counts 0.
fn read_usage(m: &Map<String, Value>) -> Result<Usage, Raised> {
    let usage = match m.get("usage").ok_or_else(|| Raised::key_error("usage"))? {
        Value::Object(usage) => usage,
        other => {
            return Err(Raised::Builtin(format!(
                "'{}' object has no attribute 'get'",
                type_name(other)
            )));
        }
    };
    // `usage.get(key, 0) or 0`, then `int(x)` of an int or a float, else 0.
    let loose = |key: &str| usage.get(key).and_then(py_int).unwrap_or(0);
    let mut prompt_tokens = loose("input_tokens");
    let mut completion_tokens = loose("output_tokens");
    let cache_read;
    match usage.get("iterations").filter(|v| truthy(v)) {
        Some(iterations) => {
            prompt_tokens = sum_iterations(iterations, "input_tokens")?;
            completion_tokens = sum_iterations(iterations, "output_tokens")?;
            let cache_write = sum_iterations(iterations, "cache_creation_input_tokens")?;
            cache_read = sum_iterations(iterations, "cache_read_input_tokens")?;
            prompt_tokens += cache_write + cache_read;
        }
        None => {
            add_cache_count(usage, "cache_creation_input_tokens", &mut prompt_tokens)?;
            cache_read = add_cache_count(usage, "cache_read_input_tokens", &mut prompt_tokens)?;
        }
    }
    // `"web_search_requests" in usage["server_tool_use"]`, then the value read.
    let mut tool_search_requests = None;
    if let Some(server_tool_use) = usage.get("server_tool_use").filter(|v| !v.is_null()) {
        for key in ["web_search_requests", "tool_search_requests"] {
            if py_in(key, server_tool_use)? {
                let Value::Object(fields) = server_tool_use else {
                    return Err(subscript_error(server_tool_use));
                };
                if key == "tool_search_requests" {
                    tool_search_requests = fields.get(key).filter(|v| !v.is_null());
                }
            }
        }
    }
    // Without a count of tool searches, the server_tool_use blocks are looked at by name.
    if tool_search_requests.is_none() {
        if let Some(Value::Array(blocks)) = m.get("content") {
            for block in blocks.iter().filter_map(Value::as_object) {
                if block.get("type").and_then(Value::as_str) == Some("server_tool_use") {
                    let name = block
                        .get("name")
                        .cloned()
                        .unwrap_or_else(|| Value::from(""));
                    py_in("tool_search", &name)?;
                }
            }
        }
    }
    Ok(Usage {
        prompt_tokens: count(prompt_tokens),
        completion_tokens: count(completion_tokens),
        total_tokens: count(prompt_tokens + completion_tokens),
        prompt_tokens_details: Some(PromptTokensDetails {
            cached_tokens: Some(count(cache_read)),
        }),
    })
}

#[cfg(test)]
mod tests {
    //! Cases of probes p01-p05 (recorded on litellm), the recorded values copied in.
    use super::*;
    use crate::deps::litellm::{
        completion_with, HttpResponse, StaticCredentials, Transport, DEFAULT_TIMEOUT_SECONDS,
    };
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Mutex;

    const M: &str = "anthropic/claude-sonnet-4-20250514";
    const FEEDBACK: &str = "\n\x1b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\x1b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n";
    const PROVIDER_LIST: &str =
        "\n\x1b[1;31mProvider List: https://docs.litellm.ai/docs/providers\x1b[0m\n\n";

    /// What the fake transport answers.
    #[derive(Clone)]
    enum Reply {
        Answer(u16, Vec<u8>),
        Fail(SendError),
    }

    /// Records each request and answers the same reply to all.
    struct Fake {
        reply: Reply,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl Transport for Fake {
        fn post(&self, request: &HttpRequest) -> Result<HttpResponse, SendError> {
            if let Ok(mut seen) = self.seen.lock() {
                seen.push(request.clone());
            }
            match &self.reply {
                Reply::Answer(status, body) => Ok(HttpResponse {
                    status: *status,
                    headers: vec![("content-type".to_string(), "application/json".to_string())],
                    body: body.clone(),
                }),
                Reply::Fail(e) => Err(e.clone()),
            }
        }
    }

    /// One call as the probes make it.
    struct Call<'a> {
        model: &'a str,
        prompt: &'a str,
        system: Option<&'a str>,
        api_key: Option<&'a str>,
        max_tokens: u64,
        env: Vec<(&'a str, &'a str)>,
        reply: Reply,
    }

    impl<'a> Call<'a> {
        /// `completion(M, prompt)` of the probes: key "sk-ant-test", max_tokens 32768, the BASE answer.
        fn new(model: &'a str, prompt: &'a str) -> Call<'a> {
            Call {
                model,
                prompt,
                system: None,
                api_key: Some("sk-ant-test"),
                max_tokens: 32768,
                env: Vec::new(),
                reply: Reply::Answer(200, answer(|_| {})),
            }
        }
    }

    struct Outcome {
        requests: Vec<HttpRequest>,
        result: Result<ModelResponse, LitellmError>,
        stdout: String,
    }

    fn run(call: Call<'_>) -> Outcome {
        let env: HashMap<String, String> = call
            .env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let env_fn = move |name: &str| env.get(name).cloned();
        let now = std::time::SystemTime::now;
        let credentials = StaticCredentials(None);
        let transport = Fake {
            reply: call.reply,
            seen: Mutex::new(Vec::new()),
        };
        let writes = RefCell::new(String::new());
        let stdout = |text: &str| writes.borrow_mut().push_str(text);
        let io = Io {
            env: &env_fn,
            now: &now,
            credentials: &credentials,
            transport: &transport,
            stdout: &stdout,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
        };
        let mut messages = Vec::new();
        if let Some(system) = call.system {
            messages.push(Message::new("system", system));
        }
        messages.push(Message::new("user", call.prompt));
        let result = completion_with(&io, call.model, &messages, call.max_tokens, call.api_key);
        let requests = transport
            .seen
            .lock()
            .map(|seen| seen.clone())
            .unwrap_or_default();
        Outcome {
            requests,
            result,
            stdout: writes.into_inner(),
        }
    }

    /// The probes' BASE answer, changed by `change`, as Python's json.dumps writes it.
    fn answer(change: impl FnOnce(&mut Map<String, Value>)) -> Vec<u8> {
        let mut base = json!({"id": "msg_01", "type": "message", "role": "assistant",
            "model": "claude-sonnet-4-20250514", "content": [{"type": "text", "text": "hello"}],
            "stop_reason": "end_turn", "stop_sequence": null, "usage": {"input_tokens": 11, "output_tokens": 2}});
        if let Value::Object(map) = &mut base {
            change(map);
        }
        dumps(&base, &DumpOptions::default()).into_bytes()
    }

    /// The answer CodeWiki reads: content, finish_reason, model, (prompt, completion, total, cached).
    fn view(
        r: &ModelResponse,
    ) -> (
        Option<&str>,
        Option<&str>,
        Option<&str>,
        (u64, u64, u64, Option<u64>),
    ) {
        let choice = &r.choices[0];
        let usage = r.usage.as_ref().map_or((0, 0, 0, None), |u| {
            (
                u.prompt_tokens,
                u.completion_tokens,
                u.total_tokens,
                u.prompt_tokens_details
                    .as_ref()
                    .and_then(|d| d.cached_tokens),
            )
        });
        (
            choice.message.content.as_deref(),
            choice.finish_reason.as_deref(),
            r.model.as_deref(),
            usage,
        )
    }

    const HELLO: (
        Option<&str>,
        Option<&str>,
        Option<&str>,
        (u64, u64, u64, Option<u64>),
    ) = (
        Some("hello"),
        Some("stop"),
        Some("claude-sonnet-4-20250514"),
        (11, 2, 13, Some(0)),
    );

    /// The request headers, sorted by name.
    fn headers(request: &HttpRequest) -> Vec<(String, String)> {
        let mut out = request.headers.clone();
        out.sort();
        out
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn body(request: &HttpRequest) -> String {
        String::from_utf8_lossy(&request.body).into_owned()
    }

    /// The error of an outcome: (class name, status, message, provider, model).
    fn failure(outcome: &Outcome) -> (&'static str, Option<u16>, String, String, String) {
        match &outcome.result {
            Err(e) => (
                e.class_name(),
                e.status_code,
                e.message.clone(),
                e.llm_provider.clone(),
                e.model.clone(),
            ),
            Ok(r) => panic!("expected an error, got {r:?}"),
        }
    }

    #[test]
    fn p01_request_body_and_headers() {
        let standard = pairs(&[
            ("accept", "application/json"),
            ("anthropic-version", "2023-06-01"),
            ("content-type", "application/json"),
            ("x-api-key", "sk-ant-test"),
        ]);
        // "no system prompt"
        let out = run(Call::new(M, "Group these components."));
        assert_eq!(out.requests.len(), 1);
        let q = &out.requests[0];
        assert_eq!(q.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(headers(q), standard);
        assert_eq!(
            body(q),
            r#"{"model": "claude-sonnet-4-20250514", "messages": [{"role": "user", "content": [{"type": "text", "text": "Group these components."}]}], "max_tokens": 32768}"#
        );
        assert_eq!(q.body.len(), 156);
        assert_eq!(view(out.result.as_ref().unwrap()), HELLO);
        assert_eq!(out.stdout, "");
        // "system prompt"
        let out = run(Call {
            system: Some("You are a helpful assistant."),
            ..Call::new(M, "Group these components.")
        });
        assert_eq!(
            body(&out.requests[0]),
            r#"{"model": "claude-sonnet-4-20250514", "messages": [{"role": "user", "content": [{"type": "text", "text": "Group these components."}]}], "max_tokens": 32768, "system": [{"type": "text", "text": "You are a helpful assistant."}]}"#
        );
        assert_eq!(out.requests[0].body.len(), 226);
        // "non-ascii, quotes, newlines, control chars, trailing spaces"
        let out = run(Call {
            system: Some("sys\r\n "),
            ..Call::new(
                M,
                "Tiếng Việt \"q\" 'a' \\ /\n\ttab \x01\x7f é 日本 \u{1F600} </script>  ",
            )
        });
        assert_eq!(
            body(&out.requests[0]),
            r#"{"model": "claude-sonnet-4-20250514", "messages": [{"role": "user", "content": [{"type": "text", "text": "Ti\u1ebfng Vi\u1ec7t \"q\" 'a' \\ /\n\ttab \u0001\u007f \u00e9 \u65e5\u672c \ud83d\ude00 </script>  "}]}], "max_tokens": 32768, "system": [{"type": "text", "text": "sys\r\n "}]}"#
        );
        assert_eq!(out.requests[0].body.len(), 283);
        // "max_tokens 1"
        let out = run(Call {
            max_tokens: 1,
            ..Call::new(M, "Group these components.")
        });
        assert_eq!(out.requests[0].body.len(), 152);
        assert!(body(&out.requests[0]).ends_with(r#""max_tokens": 1}"#));
    }

    #[test]
    fn p01_empty_prompt_and_double_prefix() {
        let placeholder = r#"{"model": "claude-sonnet-4-20250514", "messages": [{"role": "user", "content": [{"type": "text", "text": "[System: Empty message content sanitised to satisfy protocol]"}]}], "max_tokens": 32768}"#;
        for prompt in ["", " \n\t"] {
            let out = run(Call::new(M, prompt));
            assert_eq!(body(&out.requests[0]), placeholder, "prompt {prompt:?}");
            assert_eq!(out.requests[0].body.len(), 194);
        }
        // "model already prefixed twice": only the first prefix goes; "anthropic" is a provider name.
        let out = run(Call::new(
            "anthropic/anthropic/claude-sonnet-4-20250514",
            "Group these components.",
        ));
        assert_eq!(
            body(&out.requests[0]),
            r#"{"model": "anthropic/claude-sonnet-4-20250514", "messages": [{"role": "user", "content": [{"type": "text", "text": "Group these components."}]}], "max_tokens": 32768}"#
        );
        assert_eq!(out.requests[0].body.len(), 166);
        assert_eq!(out.stdout, "");
        // "model name with dots and a colon"
        let out = run(Call::new(
            "anthropic/claude-3.5:beta",
            "Group these components.",
        ));
        assert_eq!(out.requests[0].body.len(), 147);
        assert_eq!(out.stdout, format!("{PROVIDER_LIST}{PROVIDER_LIST}"));
        assert_eq!(view(out.result.as_ref().unwrap()), HELLO);
        // The InvokeModel form: no model, `anthropic_version` last (p11).
        let messages = [
            Message::new("system", "You are a helpful assistant."),
            Message::new("user", ""),
        ];
        assert_eq!(
            dumps(
                &request_body(None, &messages, 32768),
                &DumpOptions::default()
            ),
            r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "[System: Empty message content sanitised to satisfy protocol]"}]}], "max_tokens": 32768, "system": [{"type": "text", "text": "You are a helpful assistant."}], "anthropic_version": "bedrock-2023-05-31"}"#
        );
    }

    #[test]
    fn p01_provider_block_for_unknown_names() {
        let cases = [
            ("my-own-model", true),
            ("claude-3-5-haiku-20241022", true),
            ("gpt-4o", false),
            ("claude-opus-4-5", false),
            ("claude-sonnet-4-5-20250929", false),
            ("claude-haiku-4-5", false),
            ("claude-3-opus-20240229", false),
            ("claude-3-5-sonnet-20241022", true),
            ("claude-3-5-sonnet-latest", true),
            ("claude-3-7-sonnet-latest", true),
            ("claude-sonnet-9", false),
            ("claude-opus-9-20270101", false),
            ("CLAUDE-SONNET-4-5", false),
            ("glm-4.7", true),
            ("kimi-k2", true),
            ("deepseek-chat", false),
            ("openrouter/x", false),
            ("foo/bar", true),
        ];
        for (name, prints) in cases {
            let model = format!("anthropic/{name}");
            let out = run(Call {
                max_tokens: 1,
                ..Call::new(&model, "p")
            });
            let expected = if prints {
                format!("{PROVIDER_LIST}{PROVIDER_LIST}")
            } else {
                String::new()
            };
            assert_eq!(out.stdout, expected, "model name {name}");
            assert_eq!(out.requests.len(), 1, "model name {name}");
            assert_eq!(
                out.result
                    .as_ref()
                    .ok()
                    .and_then(|r| r.choices[0].message.content.as_deref()),
                Some("hello")
            );
        }
    }

    #[test]
    fn p02_key_rules() {
        let missing = "litellm.AuthenticationError: Missing Anthropic API Key - A call is being made to anthropic but no key is set either in the environment variables or via params. Please set `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` in your environment vars";
        let base = [
            ("accept", "application/json"),
            ("anthropic-version", "2023-06-01"),
            ("content-type", "application/json"),
        ];
        let with = |extra: &[(&str, &str)]| {
            let mut all = pairs(&base);
            all.extend(pairs(extra));
            all.sort();
            all
        };
        // (case, api_key, env, Some(auth headers) or None for the missing-key error)
        let cases: Vec<(
            &str,
            Option<&str>,
            Vec<(&str, &str)>,
            Option<Vec<(&str, &str)>>,
        )> = vec![
            (
                "key from the call",
                Some("sk-ant-test"),
                vec![],
                Some(vec![("x-api-key", "sk-ant-test")]),
            ),
            ("key None, nothing in env", None, vec![], None),
            ("key empty, nothing in env", Some(""), vec![], None),
            (
                "key None, ANTHROPIC_API_KEY",
                None,
                vec![("ANTHROPIC_API_KEY", "sk-env")],
                Some(vec![("x-api-key", "sk-env")]),
            ),
            (
                "key empty, ANTHROPIC_API_KEY",
                Some(""),
                vec![("ANTHROPIC_API_KEY", "sk-env")],
                Some(vec![("x-api-key", "sk-env")]),
            ),
            (
                "key from the call wins",
                Some("sk-param"),
                vec![("ANTHROPIC_API_KEY", "sk-env")],
                Some(vec![("x-api-key", "sk-param")]),
            ),
            (
                "key None, ANTHROPIC_AUTH_TOKEN",
                None,
                vec![("ANTHROPIC_AUTH_TOKEN", "tok-env")],
                Some(vec![("authorization", "Bearer tok-env")]),
            ),
            (
                "key None, ANTHROPIC_API_KEY and ANTHROPIC_AUTH_TOKEN",
                None,
                vec![
                    ("ANTHROPIC_API_KEY", "sk-env"),
                    ("ANTHROPIC_AUTH_TOKEN", "tok-env"),
                ],
                Some(vec![("x-api-key", "sk-env")]),
            ),
            (
                "key from the call and ANTHROPIC_AUTH_TOKEN",
                Some("sk-param"),
                vec![("ANTHROPIC_AUTH_TOKEN", "tok-env")],
                Some(vec![("x-api-key", "sk-param")]),
            ),
            (
                "key None, OPENAI_API_KEY only",
                None,
                vec![("OPENAI_API_KEY", "sk-openai")],
                None,
            ),
            (
                "OAuth token as key",
                Some("sk-ant-oat01-abc"),
                vec![],
                Some(vec![
                    ("anthropic-beta", "oauth-2025-04-20"),
                    ("anthropic-dangerous-direct-browser-access", "true"),
                    ("authorization", "Bearer sk-ant-oat01-abc"),
                ]),
            ),
        ];
        for (case, api_key, env, auth) in cases {
            let out = run(Call {
                api_key,
                env,
                max_tokens: 1,
                ..Call::new(M, "p")
            });
            match auth {
                Some(auth) => {
                    assert_eq!(out.requests.len(), 1, "{case}");
                    assert_eq!(headers(&out.requests[0]), with(&auth), "{case}");
                    assert_eq!(view(out.result.as_ref().unwrap()), HELLO, "{case}");
                }
                None => {
                    assert!(out.requests.is_empty(), "{case}");
                    assert_eq!(out.stdout, "", "{case}");
                    assert_eq!(
                        failure(&out),
                        (
                            "AuthenticationError",
                            Some(401),
                            missing.to_string(),
                            "anthropic".to_string(),
                            "claude-sonnet-4-20250514".to_string()
                        ),
                        "{case}"
                    );
                }
            }
        }
    }

    #[test]
    fn p02_base_url_rules() {
        let cases: Vec<(&str, Vec<(&str, &str)>, &str)> = vec![
            (
                "ANTHROPIC_API_BASE",
                vec![("ANTHROPIC_API_BASE", "https://proxy.example/anthropic")],
                "https://proxy.example/anthropic/v1/messages",
            ),
            (
                "trailing slash",
                vec![("ANTHROPIC_API_BASE", "https://proxy.example/anthropic/")],
                "https://proxy.example/anthropic//v1/messages",
            ),
            (
                "ending in /v1",
                vec![("ANTHROPIC_API_BASE", "https://proxy.example/v1")],
                "https://proxy.example/v1/v1/messages",
            ),
            (
                "ending in /v1/messages",
                vec![("ANTHROPIC_API_BASE", "https://proxy.example/v1/messages")],
                "https://proxy.example/v1/messages",
            ),
            (
                "with a query",
                vec![("ANTHROPIC_API_BASE", "https://proxy.example/a?tenant=x")],
                "https://proxy.example/a?tenant=x/v1/messages",
            ),
            (
                "ANTHROPIC_BASE_URL",
                vec![("ANTHROPIC_BASE_URL", "http://localhost:4000")],
                "http://localhost:4000/v1/messages",
            ),
            (
                "ANTHROPIC_API_BASE wins",
                vec![
                    ("ANTHROPIC_API_BASE", "https://first.example"),
                    ("ANTHROPIC_BASE_URL", "https://second.example"),
                ],
                "https://first.example/v1/messages",
            ),
            (
                "empty ANTHROPIC_API_BASE falls to ANTHROPIC_BASE_URL",
                vec![
                    ("ANTHROPIC_API_BASE", ""),
                    ("ANTHROPIC_BASE_URL", "https://second.example"),
                ],
                "https://second.example/v1/messages",
            ),
            (
                "LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX=true",
                vec![
                    ("ANTHROPIC_BASE_URL", "https://proxy.example/custom/path"),
                    ("LITELLM_ANTHROPIC_DISABLE_URL_SUFFIX", "true"),
                ],
                "https://proxy.example/custom/path",
            ),
            (
                "OPENAI_BASE_URL is not read",
                vec![("OPENAI_BASE_URL", "https://openai.example/v1")],
                "https://api.anthropic.com/v1/messages",
            ),
        ];
        for (case, env, url) in cases {
            let out = run(Call {
                env,
                max_tokens: 1,
                ..Call::new(M, "p")
            });
            assert_eq!(out.requests.len(), 1, "{case}");
            assert_eq!(out.requests[0].url, url, "{case}");
            assert_eq!(view(out.result.as_ref().unwrap()), HELLO, "{case}");
        }
    }

    /// The BASE answer with `key` set to `value` (`Value::Null` with `remove`: the key taken out).
    fn changed(key: &str, value: Option<Value>) -> Reply {
        let key = key.to_string();
        Reply::Answer(
            200,
            answer(move |map| match value {
                Some(value) => {
                    map.insert(key, value);
                }
                None => {
                    map.shift_remove(&key);
                }
            }),
        )
    }

    fn api_connection(text: &str) -> (&'static str, Option<u16>, String, String, String) {
        (
            "APIConnectionError",
            Some(500),
            format!("litellm.APIConnectionError: {text}"),
            "anthropic".to_string(),
            "claude-sonnet-4-20250514".to_string(),
        )
    }

    #[test]
    fn p03_answer_text_and_finish_reason() {
        let ok = |reply: Reply| {
            let out = run(Call {
                reply,
                ..Call::new(M, "p")
            });
            assert_eq!(out.stdout, "");
            out.result.expect("an answer")
        };
        let r = ok(changed("model", Some(json!("claude-served-by-proxy"))));
        assert_eq!(r.model.as_deref(), Some("claude-served-by-proxy"));
        let content = |blocks: Value| {
            ok(changed("content", Some(blocks))).choices[0]
                .message
                .content
                .clone()
        };
        assert_eq!(
            content(
                json!([{"type": "text", "text": "<GROUPED_COMPONENTS>\n"}, {"type": "text", "text": "{}\n</GROUPED_COMPONENTS>"}])
            ),
            Some("<GROUPED_COMPONENTS>\n{}\n</GROUPED_COMPONENTS>".to_string())
        );
        assert_eq!(
            content(json!([{"type": "text", "text": "Tiếng Việt 日本 \u{1F600}\n"}])),
            Some("Tiếng Việt 日本 \u{1F600}\n".to_string())
        );
        assert_eq!(content(json!([{"type": "text", "text": ""}])), None);
        assert_eq!(content(json!([])), None);
        assert_eq!(
            content(
                json!([{"type": "thinking", "thinking": "let me think", "signature": "sig"}, {"type": "text", "text": "answer"}])
            ),
            Some("answer".to_string())
        );
        let r = ok(Reply::Answer(
            200,
            answer(|m| {
                m.insert(
                    "content".into(),
                    json!([{"type": "thinking", "thinking": "let me", "signature": "sig"}]),
                );
                m.insert("stop_reason".into(), json!("max_tokens"));
            }),
        ));
        assert_eq!(
            (
                r.choices[0].message.content.as_deref(),
                r.choices[0].finish_reason.as_deref()
            ),
            (None, Some("length"))
        );
        let r = ok(Reply::Answer(
            200,
            answer(|m| {
                m.insert(
                    "content".into(),
                    json!([{"type": "tool_use", "id": "tu_1", "name": "f", "input": {"a": 1}}]),
                );
                m.insert("stop_reason".into(), json!("tool_use"));
            }),
        ));
        assert_eq!(
            (
                r.choices[0].message.content.as_deref(),
                r.choices[0].finish_reason.as_deref()
            ),
            (None, Some("tool_calls"))
        );
        let reasons = [
            (json!("end_turn"), "stop"),
            (json!("max_tokens"), "length"),
            (json!("stop_sequence"), "stop"),
            (json!("tool_use"), "tool_calls"),
            (json!("pause_turn"), "stop"),
            (json!("refusal"), "content_filter"),
            (json!("model_context_window_exceeded"), "stop"),
            (json!("something_new"), "stop"),
            (Value::Null, "stop"),
        ];
        for (reason, finish) in reasons {
            let r = ok(changed("stop_reason", Some(reason.clone())));
            assert_eq!(
                view(&r),
                (
                    Some("hello"),
                    Some(finish),
                    Some("claude-sonnet-4-20250514"),
                    (11, 2, 13, Some(0))
                ),
                "{reason}"
            );
        }
        // The failures: APIConnectionError with Python's text, after the feedback block.
        let cases = [
            ("no model in the answer", changed("model", None), "'model'"),
            (
                "content null",
                changed("content", Some(Value::Null)),
                "'NoneType' object is not iterable",
            ),
            ("no content key", changed("content", None), "'content'"),
            (
                "no stop_reason key",
                changed("stop_reason", None),
                "'stop_reason'",
            ),
        ];
        for (case, reply, text) in cases {
            let out = run(Call {
                reply,
                ..Call::new(M, "p")
            });
            assert_eq!(out.requests.len(), 1, "{case}");
            assert_eq!(out.stdout, FEEDBACK, "{case}");
            assert_eq!(failure(&out), api_connection(text), "{case}");
        }
    }

    #[test]
    fn p04_usage_sums_and_loose_counts() {
        let usage = |value: Value| {
            let out = run(Call {
                reply: changed("usage", Some(value)),
                ..Call::new(M, "p")
            });
            assert_eq!(out.stdout, "");
            view(&out.result.expect("an answer")).3
        };
        assert_eq!(
            usage(
                json!({"input_tokens": 100, "output_tokens": 20, "cache_creation_input_tokens": 3000, "cache_read_input_tokens": 5000})
            ),
            (8100, 20, 8120, Some(5000))
        );
        assert_eq!(
            usage(
                json!({"input_tokens": 100, "output_tokens": 20, "cache_creation_input_tokens": 300, "cache_read_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 300, "ephemeral_1h_input_tokens": 0}, "service_tier": "standard"})
            ),
            (400, 20, 420, Some(0))
        );
        assert_eq!(usage(json!({})), (0, 0, 0, Some(0)));
        assert_eq!(
            usage(json!({"input_tokens": 11.0, "output_tokens": "2"})),
            (11, 0, 11, Some(0))
        );
        // `iterations` replace the top-level counts.
        assert_eq!(
            usage(
                json!({"input_tokens": 1, "output_tokens": 1, "iterations": [
                {"input_tokens": 10, "output_tokens": 3, "cache_read_input_tokens": 4},
                {"input_tokens": 5, "output_tokens": 2, "cache_creation_input_tokens": 1}]})
            ),
            (20, 5, 25, Some(4))
        );
    }

    #[test]
    fn p04_bad_bodies_with_status_200() {
        let raw = |body: &[u8]| Reply::Answer(200, body.to_vec());
        let cases = [
            ("no usage key", changed("usage", None), api_connection("'usage'")),
            ("usage null", changed("usage", Some(Value::Null)), api_connection("'NoneType' object has no attribute 'get'")),
            (
                "an error object with status 200",
                Reply::Answer(200, br#"{"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}"#.to_vec()),
                (
                    "InternalServerError",
                    Some(500),
                    "litellm.InternalServerError: AnthropicError - {'type': 'overloaded_error', 'message': 'Overloaded'}".to_string(),
                    "anthropic".to_string(),
                    "claude-sonnet-4-20250514".to_string(),
                ),
            ),
            (
                "body is not JSON",
                raw(b"<html>gateway</html>"),
                api_connection("AnthropicException - Unable to get json response - Expecting value: line 1 column 1 (char 0), Original Response: <html>gateway</html>"),
            ),
            ("body is a JSON list", raw(b"[]"), api_connection("list indices must be integers or slices, not str")),
            (
                "empty body",
                raw(b""),
                api_connection("AnthropicException - Unable to get json response - Expecting value: line 1 column 1 (char 0), Original Response: "),
            ),
            (
                "an OpenAI-shaped body from a proxy",
                Reply::Answer(
                    200,
                    dumps(
                        &json!({"id": "x", "object": "chat.completion", "model": "m", "choices": [{"index": 0,
                            "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}),
                        &DumpOptions::default(),
                    )
                    .into_bytes(),
                ),
                api_connection("'content'"),
            ),
        ];
        for (case, reply, expected) in cases {
            let out = run(Call {
                reply,
                ..Call::new(M, "p")
            });
            assert_eq!(out.requests.len(), 1, "{case}");
            assert_eq!(out.stdout, FEEDBACK, "{case}");
            assert_eq!(failure(&out), expected, "{case}");
        }
    }

    /// `err(kind, message)` of p05, as json.dumps writes it.
    fn err_body(kind: &str, message: &str) -> String {
        dumps(
            &json!({"type": "error", "error": {"type": kind, "message": message}, "request_id": "req_011"}),
            &DumpOptions::default(),
        )
    }

    #[test]
    fn p05_errors_by_status() {
        let max = "max_tokens: 32768 > 8192, which is the maximum allowed number of output tokens for claude-3-5-haiku-20241022";
        let credit = "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.";
        let rate = "This request would exceed your organization's rate limit of 30,000 input tokens per minute.";
        // (case, status, body, class, status_code, message after "litellm.")
        let cases: Vec<(&str, u16, String, &str, u16, String)> = {
            let e = err_body;
            vec![
                ("400", 400, e("invalid_request_error", max), "BadRequestError", 400, format!("BadRequestError: AnthropicException - {}", e("invalid_request_error", max))),
                (
                    "400 prompt is too long",
                    400,
                    e("invalid_request_error", "prompt is too long: 250000 tokens > 200000 maximum"),
                    "ContextWindowExceededError",
                    400,
                    format!(
                        "ContextWindowExceededError: litellm.BadRequestError: AnthropicError - {}",
                        e("invalid_request_error", "prompt is too long: 250000 tokens > 200000 maximum")
                    ),
                ),
                ("400 credit balance", 400, e("invalid_request_error", credit), "BadRequestError", 400, format!("BadRequestError: AnthropicException - {}", e("invalid_request_error", credit))),
                ("401", 401, e("authentication_error", "invalid x-api-key"), "AuthenticationError", 401, format!("AuthenticationError: AnthropicException - {}", e("authentication_error", "invalid x-api-key"))),
                ("403", 403, e("permission_error", "no"), "PermissionDeniedError", 403, format!("PermissionDeniedError: AnthropicException - {}", e("permission_error", "no"))),
                ("404", 404, e("not_found_error", "model: claude-nope"), "NotFoundError", 404, format!("NotFoundError: AnthropicException - {}", e("not_found_error", "model: claude-nope"))),
                (
                    "408",
                    408,
                    e("timeout_error", "Request timed out"),
                    "Timeout",
                    408,
                    format!("Timeout: APITimeoutError - Request timed out. Error_str: {}", e("timeout_error", "Request timed out")),
                ),
                ("409", 409, e("conflict", "conflict"), "BadRequestError", 409, format!("BadRequestError: AnthropicException - {}", e("conflict", "conflict"))),
                (
                    "413",
                    413,
                    e("request_too_large", "Request exceeds the maximum allowed number of bytes."),
                    "BadRequestError",
                    400,
                    format!("BadRequestError: AnthropicException - {}", e("request_too_large", "Request exceeds the maximum allowed number of bytes.")),
                ),
                ("422", 422, e("invalid_request_error", "unprocessable"), "BadRequestError", 422, format!("BadRequestError: AnthropicException - {}", e("invalid_request_error", "unprocessable"))),
                ("429", 429, e("rate_limit_error", rate), "RateLimitError", 429, format!("RateLimitError: AnthropicException - {}", e("rate_limit_error", rate))),
                (
                    "500",
                    500,
                    e("api_error", "Internal server error"),
                    "InternalServerError",
                    500,
                    format!(
                        "InternalServerError: AnthropicException - {}. Handle with `litellm.InternalServerError`.",
                        e("api_error", "Internal server error")
                    ),
                ),
                (
                    "502 html body",
                    502,
                    "<html>Bad Gateway</html>".to_string(),
                    "BadGatewayError",
                    502,
                    "BadGatewayError: AnthropicException BadGatewayError - <html>Bad Gateway</html>".to_string(),
                ),
                (
                    "503",
                    503,
                    e("api_error", "Service unavailable"),
                    "ServiceUnavailableError",
                    503,
                    format!(
                        "ServiceUnavailableError: AnthropicException - {}. Handle with `litellm.ServiceUnavailableError`.",
                        e("api_error", "Service unavailable")
                    ),
                ),
                ("504", 504, e("timeout_error", "Gateway timeout"), "Timeout", 504, format!("Timeout: AnthropicException Timeout - {}", e("timeout_error", "Gateway timeout"))),
                ("529", 529, e("overloaded_error", "Overloaded"), "InternalServerError", 500, format!("InternalServerError: AnthropicError - {}", e("overloaded_error", "Overloaded"))),
                ("418", 418, e("teapot", "no"), "BadRequestError", 418, format!("BadRequestError: AnthropicException - {}", e("teapot", "no"))),
                ("400 empty body", 400, String::new(), "BadRequestError", 400, "BadRequestError: AnthropicException - ".to_string()),
                (
                    "400 non-ascii message",
                    400,
                    e("invalid_request_error", "Tiếng Việt 日本"),
                    "BadRequestError",
                    400,
                    r#"BadRequestError: AnthropicException - {"type": "error", "error": {"type": "invalid_request_error", "message": "Ti\u1ebfng Vi\u1ec7t \u65e5\u672c"}, "request_id": "req_011"}"#.to_string(),
                ),
            ]
        };
        for (case, status, body, class, code, message) in cases {
            let out = run(Call {
                reply: Reply::Answer(status, body.into_bytes()),
                ..Call::new(M, "p")
            });
            assert_eq!(out.requests.len(), 1, "{case}");
            assert_eq!(out.stdout, FEEDBACK, "{case}");
            assert_eq!(
                failure(&out),
                (
                    class_static(class),
                    Some(code),
                    format!("litellm.{message}"),
                    "anthropic".to_string(),
                    "claude-sonnet-4-20250514".to_string()
                ),
                "{case}"
            );
        }
    }

    /// The `&'static str` class name equal to `name` (the names `failure` gives).
    fn class_static(name: &str) -> &'static str {
        [
            ErrorClass::AuthenticationError,
            ErrorClass::BadRequestError,
            ErrorClass::ContextWindowExceededError,
            ErrorClass::PermissionDeniedError,
            ErrorClass::NotFoundError,
            ErrorClass::RateLimitError,
            ErrorClass::Timeout,
            ErrorClass::InternalServerError,
            ErrorClass::ServiceUnavailableError,
            ErrorClass::BadGatewayError,
            ErrorClass::APIConnectionError,
        ]
        .iter()
        .map(|c| c.name())
        .find(|n| *n == name)
        .unwrap_or("?")
    }

    #[test]
    fn p05_failed_sends() {
        let cases = [
            (
                "302 redirect",
                SendError::TooManyRedirects("too many redirects".to_string()),
                ("InternalServerError", 500, "litellm.InternalServerError: AnthropicException - Exceeded maximum allowed redirects.. Handle with `litellm.InternalServerError`.".to_string()),
            ),
            (
                "cannot connect",
                SendError::Other("[Errno 111] Connection refused".to_string()),
                ("InternalServerError", 500, "litellm.InternalServerError: AnthropicException - [Errno 111] Connection refused. Handle with `litellm.InternalServerError`.".to_string()),
            ),
            (
                "connect timeout",
                SendError::Timeout("timed out".to_string()),
                ("Timeout", 408, "litellm.Timeout: AnthropicException - litellm.Timeout: Connection timed out after 600.0 seconds.".to_string()),
            ),
            (
                "read timeout",
                SendError::Timeout("The read operation timed out".to_string()),
                ("Timeout", 408, "litellm.Timeout: AnthropicException - litellm.Timeout: Connection timed out after 600.0 seconds.".to_string()),
            ),
            (
                "server closed the connection",
                SendError::Other("Server disconnected without sending a response.".to_string()),
                ("InternalServerError", 500, "litellm.InternalServerError: AnthropicException - Server disconnected without sending a response.. Handle with `litellm.InternalServerError`.".to_string()),
            ),
            (
                "TLS failure",
                SendError::Other("[SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: unable to get local issuer certificate (_ssl.c:1000)".to_string()),
                ("InternalServerError", 500, "litellm.InternalServerError: AnthropicException - [SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: unable to get local issuer certificate (_ssl.c:1000). Handle with `litellm.InternalServerError`.".to_string()),
            ),
        ];
        for (case, fail, (class, code, message)) in cases {
            let out = run(Call {
                reply: Reply::Fail(fail),
                ..Call::new(M, "p")
            });
            assert_eq!(out.requests.len(), 1, "{case}");
            assert_eq!(out.stdout, FEEDBACK, "{case}");
            assert_eq!(
                failure(&out),
                (
                    class,
                    Some(code),
                    message,
                    "anthropic".to_string(),
                    "claude-sonnet-4-20250514".to_string()
                ),
                "{case}"
            );
        }
    }

    #[test]
    fn read_answer_type_errors_and_bedrock_route() {
        let writes = RefCell::new(String::new());
        let env = |_: &str| None;
        let now = std::time::SystemTime::now;
        let credentials = StaticCredentials(None);
        let transport = Fake {
            reply: Reply::Fail(SendError::Other(String::new())),
            seen: Mutex::new(Vec::new()),
        };
        let stdout = |text: &str| writes.borrow_mut().push_str(text);
        let io = Io {
            env: &env,
            now: &now,
            credentials: &credentials,
            transport: &transport,
            stdout: &stdout,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
        };
        let read = |provider: &str, body: &[u8]| {
            read_answer(&io, provider, "m", body)
                .map_err(|e| (e.class_name(), e.status_code, e.message, e.llm_provider))
        };
        // Python's own texts for values of the wrong type.
        let cases: [(&[u8], &str); 8] = [
            (b"5", "argument of type 'int' is not iterable"),
            (b"\"text\"", "string indices must be integers, not 'str'"),
            (br#"{"content": [5]}"#, "'int' object is not subscriptable"),
            (br#"{"content": [{"text": "a"}]}"#, "'type'"),
            (br#"{"content": [{"type": "text", "text": null}]}"#, "can only concatenate str (not \"NoneType\") to str"),
            (br#"{"content": [{"type": 7}]}"#, "'int' object has no attribute 'endswith'"),
            (br#"{"content": [], "stop_reason": ["x"]}"#, "unhashable type: 'list'"),
            (br#"{"content": [], "stop_reason": null, "usage": {"cache_read_input_tokens": "9"}}"#, "unsupported operand type(s) for +=: 'int' and 'str'"),
        ];
        for (body, text) in cases {
            assert_eq!(
                read("anthropic", body),
                Err((
                    "APIConnectionError",
                    Some(500),
                    format!("litellm.APIConnectionError: {text}"),
                    "anthropic".to_string()
                )),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        // An error object that is not about overload: the provider error with status 200.
        assert_eq!(
            read("anthropic", br#"{"error": "nope"}"#),
            Err((
                "APIConnectionError",
                Some(500),
                "litellm.APIConnectionError: AnthropicException - nope".to_string(),
                "anthropic".to_string()
            ))
        );
        // Claude through InvokeModel: litellm maps with the Bedrock rules.
        assert_eq!(
            read("bedrock", b"{}"),
            Err((
                "APIConnectionError",
                Some(500),
                "litellm.APIConnectionError: 'content'".to_string(),
                "bedrock".to_string()
            ))
        );
        assert_eq!(
            read("bedrock", b"oops"),
            Err((
                "APIConnectionError",
                Some(500),
                "litellm.APIConnectionError: BedrockException - Unable to get json response - Expecting value: line 1 column 1 (char 0), Original Response: oops".to_string(),
                "bedrock".to_string()
            ))
        );
        assert_eq!(
            read("bedrock", br#"{"error": "ThrottlingException: slow down"}"#),
            Err((
                "RateLimitError",
                Some(429),
                "litellm.RateLimitError: BedrockException: Rate Limit Error - ThrottlingException: slow down".to_string(),
                "bedrock".to_string()
            ))
        );
        let ok = read("bedrock", &answer(|_| {})).expect("an answer");
        assert_eq!(view(&ok), HELLO);
        assert_eq!(writes.borrow().matches("Give Feedback").count(), 12);
    }
}
