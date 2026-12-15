//! Facade for the Python package `litellm` 1.100.4 as CodeWiki uses it: one blocking
//! `completion(model, messages, max_tokens, api_key)` for the providers "anthropic" and "bedrock".
//!
//! The wire rules (URLs, body bytes, headers, keys, region, errors, printed lines) are those of the
//! probes p01-p12 recorded against the real library.

mod aws;
mod bedrock;
mod bedrock_invoke;
mod messages_api;
mod model_map;
mod transport;

pub use aws::AwsChain;
pub use bedrock::bedrock_route;
pub use model_map::bedrock_converse_models;
pub use transport::ReqwestTransport;

use std::sync::OnceLock;

// ---- constants

/// litellm's timeout for every phase of a request when REQUEST_TIMEOUT is not set.
pub const DEFAULT_TIMEOUT_SECONDS: f64 = 600.0;
/// The `user-agent` header of every request (a default header of the real transport).
pub const USER_AGENT: &str = "litellm/1.100.4";

// ---- 1. the call

/// One message of the chat: `{"role": .., "content": ..}`. `role` is "system" or "user".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: String,
    pub content: String,
}

impl Message {
    /// `{"role": role, "content": content}`.
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Message {
        Message {
            role: role.into(),
            content: content.into(),
        }
    }
}

/// `litellm.completion(model=model, messages=messages, max_tokens=max_tokens, api_key=api_key)`.
/// `model` is "anthropic/<name>" or "bedrock/<id>". ONE HTTP POST, no retry, blocking. It is
/// `completion_with` on the real `Io`. Never call it on a thread that drives a tokio runtime.
pub fn completion(
    model: &str,
    messages: &[Message],
    max_tokens: u64,
    api_key: Option<&str>,
) -> Result<ModelResponse, LitellmError> {
    let (timeout_seconds, transport) = real_transport();
    let credentials = real_credentials();
    let env = |name: &str| crate::py::env::var(name);
    let now = std::time::SystemTime::now;
    let stdout = |text: &str| {
        // A failed write is dropped (the contract of `Io::stdout`).
        let _ = crate::deps::click::stream_write(crate::deps::click::Stream::Stdout, text);
    };
    let io = Io {
        env: &env,
        now: &now,
        credentials,
        transport,
        stdout: &stdout,
        timeout_seconds,
    };
    completion_with(&io, model, messages, max_tokens, api_key)
}

/// The process's transport and litellm's timeout, built on the first call and kept for the life of the
/// process, as litellm keeps its httpx client (REQUEST_TIMEOUT is read once: Python reads it at import).
fn real_transport() -> (f64, &'static dyn Transport) {
    static TRANSPORT: OnceLock<(f64, RealTransport)> = OnceLock::new();
    let (timeout_seconds, transport) = TRANSPORT.get_or_init(|| {
        let options = TransportOptions::from_env(&|name: &str| crate::py::env::var(name));
        let transport = match ReqwestTransport::new(&options) {
            Ok(client) => RealTransport::Client(client),
            Err(text) => RealTransport::Broken(text),
        };
        (options.timeout_seconds, transport)
    });
    (*timeout_seconds, transport)
}

/// The process's AWS credentials chain, built on first use; it remembers what it found.
fn real_credentials() -> &'static dyn CredentialsSource {
    static CHAIN: OnceLock<AwsChain> = OnceLock::new();
    CHAIN.get_or_init(AwsChain::new)
}

/// The real transport, or the text of why the client could not be built: then every call answers as a
/// failed send does on its route, with that text.
enum RealTransport {
    Client(ReqwestTransport),
    Broken(String),
}

impl Transport for RealTransport {
    fn post(&self, request: &HttpRequest) -> Result<HttpResponse, SendError> {
        match self {
            RealTransport::Client(client) => client.post(request),
            RealTransport::Broken(text) => Err(SendError::Other(text.clone())),
        }
    }
}

// ---- 2. the answer

/// What `completion()` returns, as CodeWiki reads it (`litellm.ModelResponse`).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelResponse {
    /// `response.model`.
    pub model: Option<String>,
    /// Always exactly one choice.
    pub choices: Vec<Choice>,
    /// `response.usage`: always `Some` from this facade.
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// "stop", "length", "tool_calls" or "content_filter".
    pub finish_reason: Option<String>,
    pub message: ChoiceMessage,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceMessage {
    /// The text. `None` when the Anthropic route found no text; `Some("")` on the Converse route.
    pub content: Option<String>,
}

/// The numeric attributes `backend.usage_to_dict` keeps, and `prompt_tokens_details`.
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    /// `usage.prompt_tokens_details`: always `Some` from this facade.
    pub prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PromptTokensDetails {
    /// The cache-read count. `None` for the prompt-string families of InvokeModel.
    pub cached_tokens: Option<u64>,
}

// ---- 3. errors

/// The classes of `litellm.exceptions` this call can raise. The variant name is `type(exc).__name__`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorClass {
    AuthenticationError,
    BadRequestError,
    ContextWindowExceededError,
    PermissionDeniedError,
    NotFoundError,
    RateLimitError,
    Timeout,
    InternalServerError,
    ServiceUnavailableError,
    BadGatewayError,
    APIConnectionError,
}

impl ErrorClass {
    /// The Python class name: "AuthenticationError", .., "Timeout", .., "APIConnectionError".
    pub fn name(self) -> &'static str {
        match self {
            ErrorClass::AuthenticationError => "AuthenticationError",
            ErrorClass::BadRequestError => "BadRequestError",
            ErrorClass::ContextWindowExceededError => "ContextWindowExceededError",
            ErrorClass::PermissionDeniedError => "PermissionDeniedError",
            ErrorClass::NotFoundError => "NotFoundError",
            ErrorClass::RateLimitError => "RateLimitError",
            ErrorClass::Timeout => "Timeout",
            ErrorClass::InternalServerError => "InternalServerError",
            ErrorClass::ServiceUnavailableError => "ServiceUnavailableError",
            ErrorClass::BadGatewayError => "BadGatewayError",
            ErrorClass::APIConnectionError => "APIConnectionError",
        }
    }
}

/// One exception of litellm. `message` is `str(exc)`, whole (first line only where Python adds a
/// traceback).
#[derive(Debug, Clone, PartialEq)]
pub struct LitellmError {
    pub class: ErrorClass,
    /// `exc.status_code`: litellm's number, which is not always the HTTP status.
    pub status_code: Option<u16>,
    pub message: String,
    /// `exc.llm_provider`: "anthropic" or "bedrock".
    pub llm_provider: String,
    /// `exc.model`.
    pub model: String,
}

impl LitellmError {
    /// `message` = "litellm.<Class>: " + `text`.
    pub(crate) fn new(
        class: ErrorClass,
        status_code: u16,
        llm_provider: &str,
        model: &str,
        text: &str,
    ) -> LitellmError {
        LitellmError {
            class,
            status_code: Some(status_code),
            message: format!("litellm.{}: {}", class.name(), text),
            llm_provider: llm_provider.to_string(),
            model: model.to_string(),
        }
    }

    /// `type(exc).__name__`: `self.class.name()`.
    pub fn class_name(&self) -> &'static str {
        self.class.name()
    }
}

impl std::fmt::Display for LitellmError {
    /// `str(exc)`: `message`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LitellmError {}

impl crate::py::exceptions::PyException for LitellmError {
    fn class_name(&self) -> &str {
        self.class.name()
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

// ---- 4. the seams

/// Everything the call reads or writes besides its arguments.
pub struct Io<'a> {
    /// `os.environ.get(name)`. The real one: `crate::py::env::var`.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The clock the SigV4 signature uses. The real one: `std::time::SystemTime::now`.
    pub now: &'a dyn Fn() -> std::time::SystemTime,
    /// Where AWS credentials come from when the variables of the call do not hold static keys.
    pub credentials: &'a dyn CredentialsSource,
    /// The HTTP POST.
    pub transport: &'a dyn Transport,
    /// One call per write Python's `print` makes on `sys.stdout` (the text, then the line end).
    pub stdout: &'a dyn Fn(&str),
    /// litellm's timeout in seconds (600.0, or REQUEST_TIMEOUT): only its text is used here.
    pub timeout_seconds: f64,
}

/// `completion` with the outside world given: the ONE function under the public one.
pub fn completion_with(
    io: &Io<'_>,
    model: &str,
    messages: &[Message],
    max_tokens: u64,
    api_key: Option<&str>,
) -> Result<ModelResponse, LitellmError> {
    // `api_key=None` and `api_key=""` are the same for litellm: no key given.
    let api_key = api_key.filter(|key| !key.is_empty());
    if let Some(name) = model.strip_prefix("anthropic/") {
        // Only the FIRST "anthropic/" goes (probe p01, "model already prefixed twice").
        return messages_api::complete(io, name, messages, max_tokens, api_key);
    }
    if let Some(model_id) = model.strip_prefix("bedrock/") {
        return bedrock::complete(io, model_id, messages, max_tokens);
    }
    // `get_llm_provider` finds no provider: the "Provider List" block, then its BadRequestError
    // (returned as it is by `exception_type`, so no feedback block).
    print_provider_list(io);
    Err(LitellmError::new(
        ErrorClass::BadRequestError,
        400,
        "",
        model,
        &format!(
            "LLM Provider NOT provided. Pass in the LLM provider you are trying to call. You passed \
             model={model}\n Pass model as E.g. For 'Huggingface' inference endpoints pass in \
             `completion(model='huggingface/starcoder',..)` Learn more: https://docs.litellm.ai/docs/providers"
        ),
    ))
}

// ---- 4.1 HTTP

/// One POST as the facade hands it to the socket layer. `headers`: lower case names; `host`,
/// `content-length` and `user-agent` are added by the transport. `url` is sent as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The answer after redirects: status, headers (lower case names), raw body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header of that name (the name compared without case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The body as text: UTF-8, a bad byte sequence becomes U+FFFD.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Why a send failed. The String is the client library's own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// A connect, read or write timeout.
    Timeout(String),
    /// More than 20 redirects.
    TooManyRedirects(String),
    /// Refused, DNS, TLS, the server closed the connection, anything else.
    Other(String),
}

/// The socket layer: what the probes replace (`httpx.HTTPTransport.handle_request`).
pub trait Transport: Send + Sync {
    fn post(&self, request: &HttpRequest) -> Result<HttpResponse, SendError>;
}

/// SSL_VERIFY: unset (verify with the system store and the Mozilla list), "false" (no check), or a path
/// (a CA bundle to add).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SslVerify {
    Default,
    Off,
    CaBundle(std::path::PathBuf),
}

/// What the real transport is built from. `from_env` is in `transport.rs`.
#[derive(Debug, Clone, PartialEq)]
pub struct TransportOptions {
    /// Connect timeout and deadline of the whole call, in seconds.
    pub timeout_seconds: f64,
    pub ssl_verify: SslVerify,
    /// SSL_CERTIFICATE: a client certificate (PEM).
    pub client_certificate: Option<std::path::PathBuf>,
    /// true: the proxy variables and the system settings, as reqwest reads them. false: no proxy.
    pub proxies: bool,
}

// ---- 4.2 AWS credentials

/// Access keys of AWS. Its `Debug` does not print the secret or the token.
#[derive(Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"** redacted **")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "** redacted **"),
            )
            .finish()
    }
}

/// The two shared files as boto3 finds them: AWS_SHARED_CREDENTIALS_FILE or `~/.aws/credentials`,
/// AWS_CONFIG_FILE or `~/.aws/config` (`~` from the `env` of the call).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AwsFiles {
    pub credentials: std::path::PathBuf,
    pub config: std::path::PathBuf,
}

/// Which of litellm's ways is asked for. Static keys of the environment never come here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CredentialsKind {
    /// AWS_ROLE_NAME + AWS_SESSION_NAME: STS AssumeRole, with the credentials of the default chain.
    AssumeRole {
        role_arn: String,
        session_name: String,
        external_id: Option<String>,
        sts_endpoint: Option<String>,
    },
    /// AWS_PROFILE_NAME (litellm's own variable): that profile of the files.
    Profile { name: String },
    /// boto3's chain after the environment keys.
    DefaultChain,
}

/// One question to the credentials source, built by the facade from the `env` of the call.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CredentialsQuery {
    pub kind: CredentialsKind,
    /// AWS_PROFILE.
    pub profile: Option<String>,
    pub files: AwsFiles,
    /// The region of the call.
    pub region: String,
    /// AWS_EC2_METADATA_DISABLED is "true": do not ask the instance metadata service.
    pub imds_disabled: bool,
}

/// Why no credentials came, with what botocore says in that case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialsFailure {
    /// botocore's ProfileNotFound: "The config profile (<name>) could not be found".
    ProfileNotFound(String),
    /// Anything else: the text goes into the error as it is.
    Other(String),
}

pub trait CredentialsSource: Send + Sync {
    /// `Ok(None)`: nothing found anywhere (Python: `get_credentials()` is None).
    fn credentials(
        &self,
        query: &CredentialsQuery,
    ) -> Result<Option<AwsCredentials>, CredentialsFailure>;
    /// The `region` of the profile (`profile`, else "default") in the config file. None: no such line.
    fn profile_region(&self, profile: Option<&str>, files: &AwsFiles) -> Option<String>;
}

/// A source for tests: the same answer to every question, no profile region.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StaticCredentials(pub Option<AwsCredentials>);

impl CredentialsSource for StaticCredentials {
    fn credentials(
        &self,
        _query: &CredentialsQuery,
    ) -> Result<Option<AwsCredentials>, CredentialsFailure> {
        Ok(self.0.clone())
    }

    fn profile_region(&self, _profile: Option<&str>, _files: &AwsFiles) -> Option<String> {
        None
    }
}

// ---- 5. Bedrock routes

/// Where litellm sends a Bedrock model id. `bedrock_route` is in `bedrock.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BedrockRoute {
    /// `POST <endpoint>/model/<id>/converse`.
    Converse,
    /// `POST <endpoint>/model/<id>/invoke`.
    Invoke,
    /// A route the facade leaves out; the name is litellm's. The call answers `BadRequestError`.
    Unsupported(&'static str),
}

// ---- helpers shared by the facade's files

/// Python's `print(text)` on `sys.stdout`: two writes, the text, then the line end.
fn print_line(io: &Io<'_>, text: &str) {
    (io.stdout)(text);
    (io.stdout)("\n");
}

/// Python's bare `print()`: one write, the line end.
fn print_empty(io: &Io<'_>) {
    (io.stdout)("\n");
}

/// The four prints of litellm's "Give Feedback / Get Help" block (`exception_type` in
/// `litellm_core_utils/exception_mapping_utils.py`): `print()`, two texts, `print()`; six writes.
pub(crate) fn print_feedback(io: &Io<'_>) {
    print_empty(io);
    print_line(
        io,
        "\x1b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\x1b[0m",
    );
    print_line(
        io,
        "LiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.",
    );
    print_empty(io);
}

/// The "Provider List" block, once (`get_llm_provider` in
/// `litellm_core_utils/get_llm_provider_logic.py`): `print()`, the text, `print()`; four writes.
pub(crate) fn print_provider_list(io: &Io<'_>) {
    print_empty(io);
    print_line(
        io,
        "\x1b[1;31mProvider List: https://docs.litellm.ai/docs/providers\x1b[0m",
    );
    print_empty(io);
}

/// `[system?, user]` as CodeWiki sends it: the content of the first "system" message (None when there
/// is none) and the content of the last "user" message ("" when there is none).
pub(crate) fn split_messages(messages: &[Message]) -> (Option<&str>, &str) {
    let system = messages
        .iter()
        .find(|m| m.role == "system")
        .map(|m| m.content.as_str());
    let user = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map_or("", |m| m.content.as_str());
    (system, user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A transport that must not be called.
    struct NoTransport;
    impl Transport for NoTransport {
        fn post(&self, request: &HttpRequest) -> Result<HttpResponse, SendError> {
            panic!("no request expected, got one to {}", request.url);
        }
    }

    const FEEDBACK: &str = "\n\x1b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\x1b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n";
    const PROVIDER_LIST: &str =
        "\n\x1b[1;31mProvider List: https://docs.litellm.ai/docs/providers\x1b[0m\n\n";

    /// Runs `f` with an `Io` whose stdout collects each write; gives the writes.
    fn with_io(f: impl FnOnce(&Io<'_>)) -> Vec<String> {
        let writes = RefCell::new(Vec::new());
        let env = |_: &str| None;
        let now = std::time::SystemTime::now;
        let stdout = |text: &str| writes.borrow_mut().push(text.to_string());
        let credentials = StaticCredentials(None);
        let io = Io {
            env: &env,
            now: &now,
            credentials: &credentials,
            transport: &NoTransport,
            stdout: &stdout,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
        };
        f(&io);
        writes.into_inner()
    }

    #[test]
    fn error_text_and_class_name() {
        // p05: a 401 of Anthropic.
        let e = LitellmError::new(
            ErrorClass::AuthenticationError,
            401,
            "anthropic",
            "claude-sonnet-4-5",
            "AnthropicException - {\"type\":\"error\"}",
        );
        assert_eq!(
            e.to_string(),
            "litellm.AuthenticationError: AnthropicException - {\"type\":\"error\"}"
        );
        assert_eq!(e.class_name(), "AuthenticationError");
        assert_eq!(e.status_code, Some(401));
        assert_eq!(e.llm_provider, "anthropic");
        assert_eq!(e.model, "claude-sonnet-4-5");
        let any: crate::py::exceptions::AnyError = Box::new(e.clone());
        assert_eq!(any.class_name(), "AuthenticationError");
        assert_eq!(any.to_string(), e.message);
        assert_eq!(any.as_any().downcast_ref::<LitellmError>(), Some(&e));
        let names = [
            (ErrorClass::AuthenticationError, "AuthenticationError"),
            (ErrorClass::BadRequestError, "BadRequestError"),
            (
                ErrorClass::ContextWindowExceededError,
                "ContextWindowExceededError",
            ),
            (ErrorClass::PermissionDeniedError, "PermissionDeniedError"),
            (ErrorClass::NotFoundError, "NotFoundError"),
            (ErrorClass::RateLimitError, "RateLimitError"),
            (ErrorClass::Timeout, "Timeout"),
            (ErrorClass::InternalServerError, "InternalServerError"),
            (
                ErrorClass::ServiceUnavailableError,
                "ServiceUnavailableError",
            ),
            (ErrorClass::BadGatewayError, "BadGatewayError"),
            (ErrorClass::APIConnectionError, "APIConnectionError"),
        ];
        for (class, name) in names {
            assert_eq!(class.name(), name);
        }
        // p10: the Converse-route timeout.
        let t = LitellmError::new(
            ErrorClass::Timeout,
            408,
            "bedrock",
            "default-model-name",
            "Connection timed out after None seconds.",
        );
        assert_eq!(
            t.to_string(),
            "litellm.Timeout: Connection timed out after None seconds."
        );
    }

    #[test]
    fn feedback_block_is_four_writes() {
        // Four prints of Python: print(), print(text), print(text), print(): six writes on stdout.
        let writes = with_io(print_feedback);
        assert_eq!(
            writes,
            vec![
                "\n",
                "\x1b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\x1b[0m",
                "\n",
                "LiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.",
                "\n",
                "\n",
            ]
        );
        assert_eq!(writes.concat(), FEEDBACK);
    }

    #[test]
    fn provider_block_is_four_writes() {
        let writes = with_io(print_provider_list);
        assert_eq!(
            writes,
            vec![
                "\n",
                "\x1b[1;31mProvider List: https://docs.litellm.ai/docs/providers\x1b[0m",
                "\n",
                "\n"
            ]
        );
        assert_eq!(writes.concat(), PROVIDER_LIST);
    }

    #[test]
    fn unknown_prefix_is_bad_request() {
        let messages = [Message::new("user", "p")];
        let mut result = None;
        let writes =
            with_io(|io| result = Some(completion_with(io, "gpt-4o", &messages, 1, Some("k"))));
        let e = match result {
            Some(Err(e)) => e,
            other => panic!("expected an error, got {other:?}"),
        };
        assert_eq!(e.class, ErrorClass::BadRequestError);
        assert_eq!(e.status_code, Some(400));
        assert_eq!(e.llm_provider, "");
        assert_eq!(e.model, "gpt-4o");
        assert_eq!(
            e.message,
            "litellm.BadRequestError: LLM Provider NOT provided. Pass in the LLM provider you are trying to \
             call. You passed model=gpt-4o\n Pass model as E.g. For 'Huggingface' inference endpoints pass in \
             `completion(model='huggingface/starcoder',..)` Learn more: https://docs.litellm.ai/docs/providers"
        );
        assert_eq!(writes.concat(), PROVIDER_LIST);
    }

    #[test]
    fn split_messages_system_and_user() {
        let both = [
            Message::new("system", "be brief"),
            Message::new("user", "hello"),
        ];
        assert_eq!(split_messages(&both), (Some("be brief"), "hello"));
        let user_only = [Message::new("user", "hello")];
        assert_eq!(split_messages(&user_only), (None, "hello"));
        assert_eq!(split_messages(&[]), (None, ""));
        let system_only = [Message::new("system", "")];
        assert_eq!(split_messages(&system_only), (Some(""), ""));
        let many = [
            Message::new("system", "first"),
            Message::new("user", "u1"),
            Message::new("system", "second"),
            Message::new("user", "u2"),
        ];
        assert_eq!(split_messages(&many), (Some("first"), "u2"));
    }

    #[test]
    fn static_credentials_answer_every_query() {
        let files = AwsFiles {
            credentials: std::path::PathBuf::from("/nowhere/credentials"),
            config: std::path::PathBuf::from("/nowhere/config"),
        };
        let queries = [
            CredentialsKind::DefaultChain,
            CredentialsKind::Profile {
                name: "dev".to_string(),
            },
            CredentialsKind::AssumeRole {
                role_arn: "arn:aws:iam::123456789012:role/r".to_string(),
                session_name: "s".to_string(),
                external_id: None,
                sts_endpoint: None,
            },
        ]
        .map(|kind| CredentialsQuery {
            kind,
            profile: Some("default".to_string()),
            files: files.clone(),
            region: "us-west-2".to_string(),
            imds_disabled: true,
        });
        let keys = AwsCredentials {
            access_key_id: "AKIDEXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: Some("token".to_string()),
        };
        let some = StaticCredentials(Some(keys.clone()));
        let none = StaticCredentials::default();
        for query in &queries {
            assert_eq!(some.credentials(query), Ok(Some(keys.clone())));
            assert_eq!(none.credentials(query), Ok(None));
        }
        assert_eq!(some.profile_region(Some("default"), &files), None);
        assert_eq!(none.profile_region(None, &files), None);
        // Debug hides the secret and the token.
        let shown = format!("{keys:?}");
        assert!(shown.contains("AKIDEXAMPLE"));
        assert!(!shown.contains("wJalrXUtnFEMI"));
        assert!(!shown.contains("\"token\""));
    }

    #[test]
    fn http_response_header_and_text() {
        let response = HttpResponse {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "application/json".to_string()),
                (
                    "X-Amzn-Bedrock-Input-Token-Count".to_string(),
                    "21".to_string(),
                ),
                (
                    "x-amzn-bedrock-input-token-count".to_string(),
                    "99".to_string(),
                ),
            ],
            body: b"ok \xff!".to_vec(),
        };
        assert_eq!(
            response.header("x-amzn-bedrock-input-token-count"),
            Some("21")
        );
        assert_eq!(response.header("Content-Type"), Some("application/json"));
        assert_eq!(response.header("missing"), None);
        assert_eq!(response.text(), "ok \u{fffd}!");
    }
}
