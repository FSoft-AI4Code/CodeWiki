//! Provider "bedrock" of the facade `deps::litellm`: the route table, region, endpoint, credentials
//! order, URL, auth headers, the send, the errors, and the Converse body and answer.
//!
//! What litellm 1.100.4 does for `completion(model="bedrock/<id>", ..)`, read from
//! `llms/bedrock/common_utils.py` (the route), `llms/bedrock/chat/converse_handler.py` and
//! `converse_transformation.py` (the Converse call), `llms/bedrock/base_aws_llm.py` (region,
//! credentials, endpoint, headers), `llms/custom_httpx/llm_http_handler.py` (the InvokeModel call) and
//! `litellm_core_utils/exception_mapping_utils.py` (the errors). Probes p06-p10 and p12 record it.

use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use serde_json::{json, Value};

use super::{
    aws, bedrock_invoke, model_map, print_feedback, split_messages, AwsCredentials, AwsFiles,
    BedrockRoute, Choice, ChoiceMessage, CredentialsFailure, CredentialsKind, CredentialsQuery,
    ErrorClass, HttpRequest, HttpResponse, Io, LitellmError, Message, ModelResponse,
    PromptTokensDetails, SendError, Usage,
};
use crate::py::json::{dumps, loads, DumpOptions};
use crate::py::{fmt, re, urlparse};

// ---- the route (BedrockModelInfo.get_bedrock_route)

/// The explicit route prefixes, in the order litellm checks them, with the route each names.
const ROUTE_PREFIXES: [(&str, &str); 9] = [
    ("invoke/", "invoke"),
    ("claude_platform/", "claude_platform"),
    ("converse_like/", "converse_like"),
    ("converse/", "converse"),
    ("agent/", "agent"),
    ("agentcore/", "agentcore"),
    ("async_invoke/", "async_invoke"),
    ("openai/", "openai"),
    ("mantle/", "mantle"),
];

/// `strip_bedrock_routing_prefix`: each removed in turn when the text starts with it.
const ROUTING_PREFIXES: [&str; 6] = [
    "bedrock/",
    "converse/",
    "invoke/",
    "openai/",
    "nova-2/",
    "nova/",
];

/// `get_bedrock_cross_region_inference_regions()`.
const CROSS_REGION_PREFIXES: [&str; 7] = ["global", "us", "eu", "apac", "jp", "au", "us-gov"];

/// `AmazonBedrockGlobalConfig().get_all_regions()`: us, eu, ap, ca, sa.
const BEDROCK_REGIONS: [&str; 23] = [
    "us-east-1",
    "us-east-2",
    "us-west-1",
    "us-west-2",
    "us-gov-east-1",
    "us-gov-west-1",
    "eu-west-1",
    "eu-west-2",
    "eu-west-3",
    "eu-central-1",
    "eu-central-2",
    "eu-south-1",
    "eu-south-2",
    "eu-north-1",
    "ap-northeast-1",
    "ap-northeast-2",
    "ap-northeast-3",
    "ap-south-1",
    "ap-south-2",
    "ap-southeast-1",
    "ap-southeast-2",
    "ca-central-1",
    "sa-east-1",
];

/// The families litellm takes from a `<family>/` before an imported-model ARN on the InvokeModel route
/// (`get_bedrock_model_id`): left out by the facade (litellm fetches a chat template for them).
const IMPORTED_MODEL_FAMILIES: [&str; 7] = [
    "llama",
    "deepseek_r1",
    "openai",
    "qwen2",
    "qwen3",
    "stability",
    "moonshot",
];

/// `strip_bedrock_throughput_suffix`: `model:version:throughput` keeps `model:version`.
static THROUGHPUT_SUFFIX: LazyLock<re::Pattern> =
    LazyLock::new(|| re::pattern(r"(:\d+):\d+k$", re::NONE));
/// `strip_bedrock_throughput_suffix`: a context window suffix such as `[1m]`.
static CONTEXT_SUFFIX: LazyLock<re::Pattern> = LazyLock::new(|| re::pattern(r"\[\w+\]$", re::NONE));
/// `_parse_content_for_reasoning`: a reasoning block at the start of a text block.
static REASONING_TEXT: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r"<(?:think|thinking|budget:thinking)>(.*?)</(?:think|thinking|budget:thinking)>(.*)",
        re::DOTALL,
    )
});
/// `contains_bedrock_arn`.
static BEDROCK_ARN: LazyLock<re::Pattern> =
    LazyLock::new(|| re::pattern(r"arn:aws(?:-[a-z0-9-]+)?:bedrock", re::NONE));

/// `_model_has_route_prefix`: the prefix at the start, or as a path segment after a "/".
fn has_route_prefix(model: &str, prefix: &str) -> bool {
    model.starts_with(prefix) || model.contains(&format!("/{prefix}"))
}

/// `strip_bedrock_routing_prefix`.
fn strip_routing_prefix(model: &str) -> &str {
    let mut model = model;
    for prefix in ROUTING_PREFIXES {
        if model.starts_with(prefix) {
            model = model.split_once('/').map_or(model, |(_, rest)| rest);
        }
    }
    model
}

/// `get_bedrock_base_model`: the id without routing prefixes, ARN, throughput / context suffix and
/// cross-region or region prefix.
fn base_model(model: &str) -> String {
    let mut stripped = model;
    for prefix in ["bedrock/converse/", "bedrock/", "converse/"] {
        if let Some(rest) = stripped.strip_prefix(prefix) {
            stripped = rest;
            break;
        }
    }
    if stripped.starts_with("nova-2/") {
        return "amazon.nova-2-custom".to_string();
    }
    if stripped.starts_with("nova/") {
        return "amazon.nova-custom".to_string();
    }
    let mut model = strip_routing_prefix(model);
    // extract_model_name_from_bedrock_arn: after the last "/" when "arn" is in the text
    if model.to_lowercase().contains("arn") {
        model = model.rsplit('/').next().unwrap_or(model);
    }
    let model = THROUGHPUT_SUFFIX.sub(r"\1", model, 0);
    let model = CONTEXT_SUFFIX.sub("", &model, 0);
    let (potential_region, after_dot) = match model.split_once('.') {
        Some((first, rest)) => (first, Some(rest)),
        None => (model.as_str(), None),
    };
    if CROSS_REGION_PREFIXES.contains(&potential_region) {
        // Python's `model.split(".", 1)[1]`; with no "." it fails there, the id stays as it is here
        return after_dot.unwrap_or(&model).to_string();
    }
    if let Some((first, rest)) = model.split_once('/') {
        if BEDROCK_REGIONS.contains(&first) {
            return rest.to_string();
        }
    }
    model
}

/// The route of `model_id` (the text after "bedrock/"), by the model map bundled with litellm 1.100.4.
pub fn bedrock_route(model_id: &str) -> BedrockRoute {
    let model = format!("bedrock/{model_id}");
    for (prefix, route) in ROUTE_PREFIXES {
        if has_route_prefix(&model, prefix) {
            return match route {
                "invoke" => BedrockRoute::Invoke,
                "converse" => BedrockRoute::Converse,
                other => BedrockRoute::Unsupported(other),
            };
        }
    }
    if model_id.starts_with("nova-2/") || model_id.starts_with("nova/") {
        return BedrockRoute::Converse;
    }
    // is_bedrock_application_inference_profile_arn
    if model.contains(":application-inference-profile/") {
        return BedrockRoute::Converse;
    }
    let base = base_model(&model);
    let alt = strip_routing_prefix(&model);
    if model_map::is_bedrock_converse_model(&base) || model_map::is_bedrock_converse_model(alt) {
        BedrockRoute::Converse
    } else {
        BedrockRoute::Invoke
    }
}

/// The family name of `<family>/arn:..:imported-model/..` on the InvokeModel route (after `invoke/`).
fn family_before_imported_arn(model_id: &str) -> Option<&'static str> {
    let id = model_id.strip_prefix("invoke/").unwrap_or(model_id);
    let (family, rest) = id.split_once('/')?;
    if !(rest.starts_with("arn:") && rest.contains(":imported-model/")) {
        return None;
    }
    IMPORTED_MODEL_FAMILIES
        .iter()
        .copied()
        .find(|known| *known == family)
}

// ---- the call

/// Provider "bedrock": `model_id` is the text after "bedrock/".
pub(crate) fn complete(
    io: &Io<'_>,
    model_id: &str,
    messages: &[Message],
    max_tokens: u64,
) -> Result<ModelResponse, LitellmError> {
    match bedrock_route(model_id) {
        BedrockRoute::Unsupported(route) => Err(left_out(io, model_id, route)),
        BedrockRoute::Converse => converse(io, model_id, messages, max_tokens),
        BedrockRoute::Invoke => match family_before_imported_arn(model_id) {
            Some(family) => Err(left_out(io, model_id, family)),
            None => invoke(io, model_id, messages, max_tokens),
        },
    }
}

/// A route the facade leaves out (another AWS endpoint, or a chat template fetched from Hugging Face):
/// BadRequestError naming it, no request.
fn left_out(io: &Io<'_>, model_id: &str, route: &str) -> LitellmError {
    print_feedback(io);
    LitellmError::new(
        ErrorClass::BadRequestError,
        400,
        "bedrock",
        model_id,
        &format!(
            "BedrockException - The Bedrock route `{route}/` is not supported (model={model_id}). \
             Call the model by its Bedrock id, or with `bedrock/converse/<model>`."
        ),
    )
}

/// `POST <endpoint>/model/<id>/converse` (`BedrockConverseLLM.completion`).
fn converse(
    io: &Io<'_>,
    model_id: &str,
    messages: &[Message],
    max_tokens: u64,
) -> Result<ModelResponse, LitellmError> {
    let fail = |raised: Raised| exception_type(io, model_id, raised);
    // `_complete_bedrock`: every "converse/" goes; this is also the answer's `model`
    let model = model_id.replace("converse/", "");
    let (id_for_path, region_from_model) = converse_model_for_id(&model);
    let path_id = urlparse::quote(&id_for_path, "");
    let region = aws_region(io, &model, region_from_model).map_err(fail)?;
    let credentials = credentials(io, &region).map_err(fail)?;
    // litellm reads `credentials.access_key` before anything else is done with them
    let Some(credentials) = credentials else {
        return Err(fail(Raised::internal(
            "'NoneType' object has no attribute 'access_key'",
        )));
    };
    let url = format!("{}/model/{path_id}/converse", endpoint(io, &region));
    let body = dumps(
        &converse_body(messages, max_tokens),
        &DumpOptions::default(),
    )
    .into_bytes();
    // the bearer token is looked at only once credentials were found (`get_request_headers`)
    let headers = match bearer_token(io) {
        Some(token) => bearer_headers(&token),
        None => signed_headers(io, &credentials, &region, &url, &body).map_err(fail)?,
    };
    let response = match io.transport.post(&HttpRequest { url, headers, body }) {
        Ok(response) => response,
        // HTTPHandler.post raises litellm.Timeout itself; it passes `exception_type` unchanged
        Err(SendError::Timeout(_)) => {
            return Err(LitellmError::new(
                ErrorClass::Timeout,
                408,
                "litellm-httpx-handler",
                "default-model-name",
                "Connection timed out after None seconds.",
            ))
        }
        Err(SendError::TooManyRedirects(_)) => {
            return Err(fail(Raised::send_failure(
                "Exceeded maximum allowed redirects.",
            )))
        }
        Err(SendError::Other(text)) => return Err(fail(Raised::send_failure(&text))),
    };
    if !is_success(&response) {
        return Err(fail(Raised::status(response.status, response.text())));
    }
    read_converse(io, &model, model_id, &response.body)
}

/// `POST <endpoint>/model/<id>/invoke` (`BaseLLMHTTPHandler.completion` with the invoke config).
fn invoke(
    io: &Io<'_>,
    model_id: &str,
    messages: &[Message],
    max_tokens: u64,
) -> Result<ModelResponse, LitellmError> {
    let fail = |raised: Raised| exception_type(io, model_id, raised);
    // get_complete_url: the region, then transform_request: the body, then sign_request
    let region = aws_region(io, model_id, None).map_err(fail)?;
    let call = bedrock_invoke::prepare(io, model_id, messages, max_tokens)?;
    let url = format!("{}/model/{}/invoke", endpoint(io, &region), call.path_id);
    let body = dumps(&call.body, &DumpOptions::default()).into_bytes();
    // `_sign_request`: the bearer token first, no credentials needed with it
    let headers = match bearer_token(io) {
        Some(token) => bearer_headers(&token),
        None => {
            let credentials = credentials(io, &region).map_err(fail)?;
            // botocore's SigV4Auth.add_auth with no credentials: NoCredentialsError
            let Some(credentials) = credentials else {
                return Err(fail(Raised::internal("Unable to locate credentials")));
            };
            signed_headers(io, &credentials, &region, &url, &body).map_err(fail)?
        }
    };
    // `_handle_error`: every failure becomes a BedrockError, 500 when it has no status
    let response = match io.transport.post(&HttpRequest { url, headers, body }) {
        Ok(response) => response,
        Err(SendError::Timeout(_)) => {
            return Err(fail(Raised::status(
                408,
                format!(
                    "litellm.Timeout: Connection timed out after {} seconds.",
                    fmt::float_repr(io.timeout_seconds)
                ),
            )))
        }
        Err(SendError::TooManyRedirects(_)) => {
            return Err(fail(Raised::status(
                500,
                "Exceeded maximum allowed redirects.".to_string(),
            )))
        }
        Err(SendError::Other(text)) => return Err(fail(Raised::status(500, text))),
    };
    if !is_success(&response) {
        return Err(fail(Raised::status(response.status, response.text())));
    }
    bedrock_invoke::read_answer(io, &call, model_id, messages, &response)
}

/// httpx's `raise_for_status` lets a 2xx through only.
fn is_success(response: &HttpResponse) -> bool {
    (200..300).contains(&response.status)
}

/// The converse handler's model id for the URL (before encoding), and the region a `<region>/` prefix
/// names.
fn converse_model_for_id(model: &str) -> (String, Option<String>) {
    let mut id = model.to_string();
    let mut stripped = model;
    for prefix in ["bedrock/converse/", "bedrock/", "converse/"] {
        if let Some(rest) = stripped.strip_prefix(prefix) {
            stripped = rest;
            break;
        }
    }
    let mut region = None;
    if let Some((first, rest)) = stripped.split_once('/') {
        if BEDROCK_REGIONS.contains(&first) {
            region = Some(first.to_string());
            stripped = rest;
            id = rest.to_string();
        }
    }
    for nova in ["nova-2/", "nova/"] {
        if stripped.starts_with(nova) {
            id = id.replacen(nova, "", 1);
            break;
        }
    }
    (id, region)
}

// ---- region, endpoint, credentials, headers

/// `get_secret(name)`: the variable, but "true" / "false" (any case, spaces around) are booleans,
/// which the callers here skip as not a string.
fn secret(io: &Io<'_>, name: &str) -> Option<String> {
    let value = (io.env)(name)?;
    match value.trim().to_lowercase().as_str() {
        "true" | "false" => None,
        _ => Some(value),
    }
}

/// `_validate_aws_region_name`.
fn validate_region(region: &str) -> Result<(), Raised> {
    let valid = !region.is_empty()
        && region
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if valid {
        Ok(())
    } else {
        Err(Raised::internal(&format!(
            "Invalid AWS region format: {}. Region names must contain only lowercase letters, digits, and hyphens.",
            fmt::repr_str(region)
        )))
    }
}

/// `_get_aws_region_from_model_arn`.
fn region_from_arn(model: &str) -> Option<String> {
    BEDROCK_ARN.search(model)?;
    let region = model.split(':').nth(3)?;
    validate_region(region).ok()?;
    Some(region.to_string())
}

/// `_get_aws_region_name`: the region a `<region>/` prefix named, the ARN's region, AWS_REGION_NAME,
/// AWS_REGION, then boto3's (AWS_DEFAULT_REGION, the `region` of the profile), else "us-west-2".
fn aws_region(io: &Io<'_>, model: &str, from_model: Option<String>) -> Result<String, Raised> {
    if let Some(region) = from_model {
        validate_region(&region)?;
        return Ok(region);
    }
    let region = region_from_arn(model)
        .or_else(|| secret(io, "AWS_REGION_NAME"))
        .or_else(|| secret(io, "AWS_REGION"));
    let region = match region {
        Some(region) => region,
        None => {
            // boto3.Session().region_name; an empty answer counts as none
            let configured = match (io.env)("AWS_DEFAULT_REGION") {
                Some(region) => Some(region),
                None => {
                    let profile = (io.env)("AWS_PROFILE");
                    io.credentials
                        .profile_region(profile.as_deref(), &aws_files(io))
                }
            };
            configured
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "us-west-2".to_string())
        }
    };
    validate_region(&region)?;
    Ok(region)
}

/// `get_aws_dns_suffix`: the partition of the region.
fn dns_suffix(region: &str) -> &'static str {
    const PARTITIONS: [(&str, &str); 6] = [
        ("cn-", "amazonaws.com.cn"),
        ("us-gov-", "amazonaws.com"),
        ("us-isob-", "sc2s.sgov.gov"),
        ("us-isof-", "csp.hci.ic.gov"),
        ("us-iso-", "c2s.ic.gov"),
        ("eu-isoe-", "cloud.adc-e.uk"),
    ];
    PARTITIONS
        .iter()
        .find(|(prefix, _)| region.starts_with(prefix))
        .map_or("amazonaws.com", |(_, suffix)| suffix)
}

/// `get_runtime_endpoint`: AWS_BEDROCK_RUNTIME_ENDPOINT as written when set, else the regional host.
fn endpoint(io: &Io<'_>, region: &str) -> String {
    match secret(io, "AWS_BEDROCK_RUNTIME_ENDPOINT").filter(|e| !e.is_empty()) {
        Some(endpoint) => endpoint,
        None => format!("https://bedrock-runtime.{region}.{}", dns_suffix(region)),
    }
}

/// `os.path.expanduser` with the HOME of the call.
fn expand_user(io: &Io<'_>, path: &str) -> String {
    let rest = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest,
        _ => return crate::py::path::expanduser(path),
    };
    match (io.env)("HOME") {
        Some(home) => {
            let joined = format!("{}{rest}", home.trim_end_matches('/'));
            if joined.is_empty() {
                "/".to_string()
            } else {
                joined
            }
        }
        None => crate::py::path::expanduser(path),
    }
}

/// The two shared files as botocore finds them: the variable, else the file under `~/.aws`.
fn aws_files(io: &Io<'_>) -> AwsFiles {
    let file = |name: &str, default: &str| {
        let path = (io.env)(name)
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| default.to_string());
        crate::py::env::absolute(std::path::Path::new(&expand_user(io, &path)))
    };
    AwsFiles {
        credentials: file("AWS_SHARED_CREDENTIALS_FILE", "~/.aws/credentials"),
        config: file("AWS_CONFIG_FILE", "~/.aws/config"),
    }
}

/// `BaseAWSLLM.get_credentials` in litellm's order: AWS_ROLE_NAME (STS AssumeRole), AWS_PROFILE_NAME,
/// the key pair of the environment (with AWS_SESSION_TOKEN), else boto3's chain (its environment
/// provider first: a key id without its secret fails there). `Ok(None)`: nothing found.
fn credentials(io: &Io<'_>, region: &str) -> Result<Option<AwsCredentials>, Raised> {
    let env = |name: &str| (io.env)(name);
    let kind = if let Some(role_arn) = env("AWS_ROLE_NAME") {
        let session_name = env("AWS_SESSION_NAME")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let now = (io.now)()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                format!("litellm-session-{now}")
            });
        CredentialsKind::AssumeRole {
            role_arn,
            session_name,
            external_id: env("AWS_EXTERNAL_ID"),
            sts_endpoint: env("AWS_STS_ENDPOINT"),
        }
    } else if let Some(name) = env("AWS_PROFILE_NAME") {
        CredentialsKind::Profile { name }
    } else {
        match (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
            (Some(access_key_id), Some(secret_access_key)) => {
                return Ok(Some(AwsCredentials {
                    access_key_id,
                    secret_access_key,
                    // botocore signs no token when it is empty
                    session_token: env("AWS_SESSION_TOKEN").filter(|t| !t.is_empty()),
                }));
            }
            (Some(access_key_id), None) if !access_key_id.is_empty() => {
                return Err(Raised::internal(
                    "Partial credentials found in env, missing: AWS_SECRET_ACCESS_KEY",
                ))
            }
            _ => CredentialsKind::DefaultChain,
        }
    };
    let query = CredentialsQuery {
        kind,
        profile: env("AWS_PROFILE"),
        files: aws_files(io),
        region: region.to_string(),
        imds_disabled: env("AWS_EC2_METADATA_DISABLED")
            .is_some_and(|v| v.eq_ignore_ascii_case("true")),
    };
    io.credentials
        .credentials(&query)
        .map_err(|failure| match failure {
            CredentialsFailure::ProfileNotFound(name) => {
                Raised::internal(&format!("The config profile ({name}) could not be found"))
            }
            CredentialsFailure::Other(text) => Raised::internal(&text),
        })
}

/// AWS_BEARER_TOKEN_BEDROCK when it is a non-empty string.
fn bearer_token(io: &Io<'_>) -> Option<String> {
    secret(io, "AWS_BEARER_TOKEN_BEDROCK").filter(|t| !t.is_empty())
}

/// The headers of a request with a Bedrock API key: no signature.
fn bearer_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("accept".to_string(), "*/*".to_string()),
        ("authorization".to_string(), format!("Bearer {token}")),
    ]
}

/// The headers of a SigV4-signed request (botocore's SigV4Auth, service "bedrock").
fn signed_headers(
    io: &Io<'_>,
    credentials: &AwsCredentials,
    region: &str,
    url: &str,
    body: &[u8],
) -> Result<Vec<(String, String)>, Raised> {
    let mut headers = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("accept".to_string(), "*/*".to_string()),
    ];
    let signed = aws::sigv4_headers(credentials, region, (io.now)(), url, body)
        .map_err(|text| Raised::internal(&text))?;
    headers.extend(signed);
    Ok(headers)
}

// ---- errors (exception_type with custom_llm_provider "bedrock")

/// A failure as litellm raises it, before `exception_type` maps it.
enum Raised {
    /// `BedrockError(status_code, message)`: it carries a response with that status.
    Status { status: u16, text: String },
    /// Any other exception: `str(e)`, and whether it carries an httpx request (a failed send does).
    Other { text: String, request: bool },
}

impl Raised {
    fn status(status: u16, text: String) -> Raised {
        Raised::Status { status, text }
    }

    /// An exception raised by litellm's own code (KeyError, ValueError, botocore's errors, ..).
    fn internal(text: &str) -> Raised {
        Raised::Other {
            text: text.to_string(),
            request: false,
        }
    }

    /// An httpx error of the send itself.
    fn send_failure(text: &str) -> Raised {
        Raised::Other {
            text: text.to_string(),
            request: true,
        }
    }
}

/// litellm's `exception_type` for provider "bedrock": prints the feedback block, then picks the class
/// by the text (`error_str`) first and by the status after (`_map_bedrock_exception`, then
/// `_map_exception_by_status`); a failure with no status is an APIConnectionError.
fn exception_type(io: &Io<'_>, model: &str, raised: Raised) -> LitellmError {
    print_feedback(io);
    let (text, status, request) = match &raised {
        Raised::Status { status, text } => (text.as_str(), Some(*status), true),
        Raised::Other { text, request } => (text.as_str(), None, *request),
    };
    let error = |class: ErrorClass, status_code: u16, message: String| {
        LitellmError::new(class, status_code, "bedrock", model, &message)
    };
    // the status of a class built with the original exception's response, else its own number
    let response_or = |own: u16| status.unwrap_or(own);
    let has = |needle: &str| text.contains(needle);

    if has("Request Timeout Error")
        || has("Request timed out")
        || has("Timed out generating response")
        || has("The read operation timed out")
    {
        return error(
            ErrorClass::Timeout,
            408,
            format!("APITimeoutError - Request timed out. Error_str: {text}"),
        );
    }
    if has("too many tokens")
        || has("expected maxLength:")
        || has("Input is too long")
        || has("prompt is too long")
        || has("prompt: length: 1..")
        || has("Too many input tokens")
    {
        return error(
            ErrorClass::ContextWindowExceededError,
            400,
            format!("litellm.BadRequestError: BedrockException: Context Window Error - {text}"),
        );
    }
    if has("Conversation blocks and tool result blocks cannot be provided in the same turn.") {
        return error(
            ErrorClass::BadRequestError,
            response_or(400),
            format!(
                "BedrockException - {text}\n. Enable 'litellm.modify_params=True' (for PROXY do: \
                 `litellm_settings::modify_params: True`) to insert a dummy assistant message and fix \
                 this error."
            ),
        );
    }
    if has("Malformed input request") {
        return error(
            ErrorClass::BadRequestError,
            response_or(400),
            format!("BedrockException - {text}"),
        );
    }
    if has("A conversation must start with a user message.") {
        return error(
            ErrorClass::BadRequestError,
            response_or(400),
            format!(
                "BedrockException - {text}\n. Pass in default user message via \
                 `completion(..,user_continue_message=)` or enable `litellm.modify_params=True`.\n\
                 For Proxy: do via `litellm_settings::modify_params: True` or user_continue_message \
                 under `litellm_params`"
            ),
        );
    }
    if has("Unable to locate credentials")
        || has("The security token included in the request is invalid")
    {
        return error(
            ErrorClass::AuthenticationError,
            response_or(401),
            format!("BedrockException Invalid Authentication - {text}"),
        );
    }
    if has("AccessDeniedException") {
        if status.is_none() {
            // PermissionDeniedError(response=None) fails to build; litellm then answers with the
            // original exception, unmapped
            return LitellmError::new(ErrorClass::APIConnectionError, 500, "", "", text);
        }
        return error(
            ErrorClass::PermissionDeniedError,
            response_or(403),
            format!("BedrockException PermissionDeniedError - {text}"),
        );
    }
    if has("throttlingException") || has("ThrottlingException") {
        return error(
            ErrorClass::RateLimitError,
            429,
            format!("BedrockException: Rate Limit Error - {text}"),
        );
    }
    if has("Connect timeout on endpoint URL") || has("timed out") {
        return error(
            ErrorClass::Timeout,
            408,
            format!("BedrockException: Timeout Error - {text}"),
        );
    }
    if has("Could not process image") {
        return error(
            ErrorClass::InternalServerError,
            500,
            format!("BedrockException - {text}"),
        );
    }
    let message = format!("BedrockException - {text}");
    if let Some(status) = status {
        match status {
            500 | 503 => return error(ErrorClass::ServiceUnavailableError, 503, message),
            401 => return error(ErrorClass::AuthenticationError, status, message),
            400 | 422 => return error(ErrorClass::BadRequestError, status, message),
            404 => return error(ErrorClass::NotFoundError, status, message),
            408 => return error(ErrorClass::Timeout, 408, message),
            429 => return error(ErrorClass::RateLimitError, 429, message),
            504 => return error(ErrorClass::Timeout, 504, message),
            // _map_exception_by_status
            403 => return error(ErrorClass::PermissionDeniedError, status, message),
            502 => return error(ErrorClass::BadGatewayError, status, message),
            400..=499 => return error(ErrorClass::BadRequestError, status, message),
            501..=u16::MAX => {
                // litellm.APIError: a class the contract's ErrorClass has no variant for
                return LitellmError {
                    class: ErrorClass::InternalServerError,
                    status_code: Some(status),
                    message: format!("litellm.APIError: {message}"),
                    llm_provider: "bedrock".to_string(),
                    model: model.to_string(),
                };
            }
            _ => {}
        }
    }
    if request {
        error(ErrorClass::APIConnectionError, 500, message)
    } else {
        // `f"{original_exception}\n{traceback}"`: the facade keeps the text before the traceback
        error(ErrorClass::APIConnectionError, 500, text.to_string())
    }
}

// ---- the Converse body and answer

/// The Converse body (probe p06); also the body of Nova through InvokeModel.
pub(crate) fn converse_body(messages: &[Message], max_tokens: u64) -> serde_json::Value {
    let (system, prompt) = split_messages(messages);
    // an empty user text leaves no message at all; whitespace is sent as it is
    let turns: Vec<Value> = if prompt.is_empty() {
        Vec::new()
    } else {
        vec![json!({"role": "user", "content": [{"text": prompt}]})]
    };
    let mut body = serde_json::Map::new();
    body.insert("messages".to_string(), Value::Array(turns));
    body.insert(
        "inferenceConfig".to_string(),
        json!({"maxTokens": max_tokens}),
    );
    if let Some(system) = system.filter(|s| !s.is_empty()) {
        body.insert("system".to_string(), json!([{"text": system}]));
    }
    Value::Object(body)
}

/// Reads a status-200 Converse answer (probe p09); `model` is what `ModelResponse.model` gets.
pub(crate) fn read_converse_answer(
    io: &Io<'_>,
    model: &str,
    body: &[u8],
) -> Result<ModelResponse, LitellmError> {
    read_converse(io, model, model, body)
}

/// `read_converse_answer` with the `model` of the errors apart (the id as written after "bedrock/").
fn read_converse(
    io: &Io<'_>,
    model: &str,
    error_model: &str,
    body: &[u8],
) -> Result<ModelResponse, LitellmError> {
    transform_response(model, body).map_err(|raised| exception_type(io, error_model, raised))
}

/// `type(v).__name__` of a value json.loads made.
fn type_name(value: &Value) -> &'static str {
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

/// Python's truth value of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `value[key]`, with Python's error texts (a KeyError's text is the key's repr).
fn subscript<'v>(value: &'v Value, key: &str) -> Result<&'v Value, Raised> {
    match value {
        Value::Object(map) => map
            .get(key)
            .ok_or_else(|| Raised::internal(&fmt::repr_str(key))),
        Value::Array(_) => Err(Raised::internal(
            "list indices must be integers or slices, not str",
        )),
        Value::String(_) => Err(Raised::internal(
            "string indices must be integers, not 'str'",
        )),
        other => Err(Raised::internal(&format!(
            "'{}' object is not subscriptable",
            type_name(other)
        ))),
    }
}

/// `key in value`.
fn has_key(value: &Value, key: &str) -> Result<bool, Raised> {
    match value {
        Value::Object(map) => Ok(map.contains_key(key)),
        Value::Array(items) => Ok(items.iter().any(|item| item.as_str() == Some(key))),
        Value::String(s) => Ok(s.contains(key)),
        other => Err(Raised::internal(&format!(
            "argument of type '{}' is not iterable",
            type_name(other)
        ))),
    }
}

/// `for item in value`: a list's items, a dict's keys, a str's characters.
fn iterate(value: &Value) -> Result<Vec<Value>, Raised> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::Object(map) => Ok(map.keys().map(|k| Value::String(k.clone())).collect()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        other => Err(Raised::internal(&format!(
            "'{}' object is not iterable",
            type_name(other)
        ))),
    }
}

/// A token count as Python adds it: an integer, a float without its fraction, true as 1.
fn count(value: &Value) -> u64 {
    match value {
        Value::Bool(b) => u64::from(*b),
        Value::Number(n) => n
            .as_u64()
            .unwrap_or_else(|| n.as_f64().map_or(0, |x| x.max(0.0) as u64)),
        _ => 0,
    }
}

/// `_parse_content_for_reasoning(text)`: the text to add to the content, or None.
fn text_of_block(text: &Value) -> Result<Option<String>, Raised> {
    if !truthy(text) {
        return match text {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            // `content_str += <falsy value>`
            other => Err(Raised::internal(&format!(
                "can only concatenate str (not \"{}\") to str",
                type_name(other)
            ))),
        };
    }
    let Value::String(text) = text else {
        return Err(Raised::internal(&format!(
            "expected string or bytes-like object, got '{}'",
            type_name(text)
        )));
    };
    Ok(Some(match REASONING_TEXT.match_(text) {
        Some(m) => m.group(2).unwrap_or("").to_string(),
        None => text.clone(),
    }))
}

/// `_translate_message_content`: the text of the blocks, and the citationsContent blocks.
fn translate_content(blocks: &Value) -> Result<(String, Vec<Value>), Raised> {
    let mut content = String::new();
    let mut citations = Vec::new();
    for block in iterate(blocks)? {
        if has_key(&block, "text")? {
            if let Some(text) = text_of_block(subscript(&block, "text")?)? {
                content.push_str(&text);
            }
        }
        if has_key(&block, "toolUse")? {
            let tool_use = subscript(&block, "toolUse")?;
            subscript(tool_use, "name")?;
            subscript(tool_use, "input")?;
            subscript(tool_use, "toolUseId")?;
        }
        if has_key(&block, "reasoningContent")? {
            subscript(&block, "reasoningContent")?;
        }
        if has_key(&block, "citationsContent")? {
            citations.push(subscript(&block, "citationsContent")?.clone());
        }
    }
    Ok((content, citations))
}

/// `_transform_citations_to_annotations`: the text of the citationsContent blocks, joined.
fn citations_text(citations: &[Value]) -> Result<String, Raised> {
    let mut text = String::new();
    for block in citations {
        let Value::Object(block) = block else {
            return Err(Raised::internal(&format!(
                "'{}' object has no attribute 'get'",
                type_name(block)
            )));
        };
        if let Some(Value::Array(parts)) = block.get("content") {
            for part in parts {
                if let Some(Value::String(part_text)) = part.get("text") {
                    text.push_str(part_text);
                }
            }
        }
    }
    Ok(text)
}

/// `map_finish_reason`: litellm's table, "stop" for anything it does not know.
fn finish_reason(stop_reason: &Value) -> Result<String, Raised> {
    let reason = match stop_reason {
        Value::String(reason) => reason.as_str(),
        Value::Array(_) => return Err(Raised::internal("unhashable type: 'list'")),
        Value::Object(_) => return Err(Raised::internal("unhashable type: 'dict'")),
        _ => "",
    };
    let mapped = match reason {
        "max_tokens" | "MAX_TOKENS" | "compaction" | "length" => "length",
        "tool_use" | "tool_calls" => "tool_calls",
        "function_call" => "function_call",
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
        _ => "stop",
    };
    Ok(mapped.to_string())
}

/// `AmazonConverseConfig._transform_response`, in its order of reads.
fn transform_response(model: &str, body: &[u8]) -> Result<ModelResponse, Raised> {
    let converting = |e: String| {
        Raised::status(
            422,
            format!(
                "Error converting to valid response block={e}. File an issue if litellm error - \
                 https://github.com/BerriAI/litellm/issues"
            ),
        )
    };
    // httpx's response.json(): json.loads of the bytes (a UTF-8 BOM is dropped there)
    let text = String::from_utf8_lossy(body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body));
    let answer = loads(&text).map_err(|e| converting(e.to_string()))?;
    if !answer.is_object() {
        return Err(converting(format!(
            "litellm.types.llms.bedrock.ConverseResponseBlock() argument after ** must be a mapping, not {}",
            type_name(&answer)
        )));
    }
    let message = subscript(subscript(&answer, "output")?, "message")?;
    let (mut content, citations) = match message {
        Value::Null => (String::new(), Vec::new()),
        message => translate_content(subscript(message, "content")?)?,
    };
    if !citations.is_empty() {
        let cited = citations_text(&citations)?;
        if !cited.is_empty() {
            let stripped = content.trim();
            if stripped.is_empty() {
                content = cited;
            } else if !stripped.chars().any(char::is_alphanumeric) {
                content = format!("{cited}{content}");
            }
        }
    }
    let usage = subscript(&answer, "usage")?;
    let input_tokens = count(subscript(usage, "inputTokens")?);
    let output_tokens = count(subscript(usage, "outputTokens")?);
    let total_tokens = count(subscript(usage, "totalTokens")?);
    let mut prompt_tokens = input_tokens;
    let mut cache_read = 0;
    if has_key(usage, "cacheReadInputTokens")? {
        cache_read = count(subscript(usage, "cacheReadInputTokens")?);
        prompt_tokens += cache_read;
    }
    if has_key(usage, "cacheWriteInputTokens")? {
        prompt_tokens += count(subscript(usage, "cacheWriteInputTokens")?);
    }
    let finish_reason = finish_reason(subscript(&answer, "stopReason")?)?;
    Ok(ModelResponse {
        model: Some(model.to_string()),
        choices: vec![Choice {
            finish_reason: Some(finish_reason),
            message: ChoiceMessage {
                content: Some(content),
            },
        }],
        usage: Some(Usage {
            prompt_tokens,
            completion_tokens: output_tokens,
            total_tokens,
            prompt_tokens_details: Some(PromptTokensDetails {
                cached_tokens: Some(cache_read),
            }),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::litellm::{
        CredentialsSource, StaticCredentials, Transport, DEFAULT_TIMEOUT_SECONDS,
    };
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};

    const FEEDBACK: &str = "\n\x1b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\x1b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n";
    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const KEYS: [(&str, &str); 2] = [
        ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        ("AWS_SECRET_ACCESS_KEY", SECRET),
    ];
    const REGION: [(&str, &str); 2] = [
        ("AWS_DEFAULT_REGION", "us-east-1"),
        ("AWS_REGION_NAME", "us-east-1"),
    ];
    /// `json.dumps(CONVERSE)` of the probes: the answer every request case gets.
    const CONVERSE: &str = "{\"metrics\": {\"latencyMs\": 100}, \"output\": {\"message\": {\"role\": \"assistant\", \"content\": [{\"text\": \"hello\"}]}}, \"stopReason\": \"end_turn\", \"usage\": {\"inputTokens\": 11, \"outputTokens\": 2, \"totalTokens\": 13}}";
    const SONNET_35: &str = "anthropic.claude-3-5-sonnet-20241022-v2:0";
    const SONNET_4_US: &str = "us.anthropic.claude-sonnet-4-20250514-v1:0";
    const SONNET_35_URL: &str = "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse";

    /// The clock botocore signed with in the probes: 2025-01-02T03:04:05Z.
    fn probe_clock() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_735_787_045)
    }

    /// The probes' transport: records each request and answers with the same reply.
    struct Recorder {
        reply: Result<HttpResponse, SendError>,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl Transport for Recorder {
        fn post(&self, request: &HttpRequest) -> Result<HttpResponse, SendError> {
            self.seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(request.clone());
            self.reply.clone()
        }
    }

    fn reply(status: u16, body: &str) -> Result<HttpResponse, SendError> {
        Ok(HttpResponse {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.as_bytes().to_vec(),
        })
    }

    /// The files of p08 (`~/.aws/credentials`, `~/.aws/config`, `other-credentials`), as boto3 reads
    /// them; it records the questions.
    #[derive(Default)]
    struct ProbeFiles {
        queries: Mutex<Vec<CredentialsQuery>>,
    }

    fn keys(id: &str, secret: &str, token: Option<&str>) -> AwsCredentials {
        AwsCredentials {
            access_key_id: id.to_string(),
            secret_access_key: secret.to_string(),
            session_token: token.map(str::to_string),
        }
    }

    impl CredentialsSource for ProbeFiles {
        fn credentials(
            &self,
            query: &CredentialsQuery,
        ) -> Result<Option<AwsCredentials>, CredentialsFailure> {
            self.queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(query.clone());
            if query.files.credentials.ends_with("other-credentials") {
                return Ok(Some(keys("AKIDOTHERFILE", "secretother", None)));
            }
            let profile = match &query.kind {
                CredentialsKind::Profile { name } => name.clone(),
                _ => query
                    .profile
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
            };
            match profile.as_str() {
                "default" => Ok(Some(keys("AKIDDEFAULTFILE", "secretdefault", None))),
                "work" => Ok(Some(keys("AKIDWORKFILE", "secretwork", Some("worktoken")))),
                other => Err(CredentialsFailure::ProfileNotFound(other.to_string())),
            }
        }

        fn profile_region(&self, profile: Option<&str>, _files: &AwsFiles) -> Option<String> {
            match profile.unwrap_or("default") {
                "default" => Some("eu-central-1".to_string()),
                "work" => Some("ap-northeast-1".to_string()),
                _ => None,
            }
        }
    }

    /// What one call gave: its result, the requests sent and the text printed on stdout.
    struct Outcome {
        result: Result<ModelResponse, LitellmError>,
        requests: Vec<HttpRequest>,
        stdout: String,
    }

    impl Outcome {
        fn request(&self) -> &HttpRequest {
            assert_eq!(self.requests.len(), 1, "one request");
            &self.requests[0]
        }

        fn header(&self, name: &str) -> Option<&str> {
            let request = self.request();
            request
                .headers
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        }

        fn answer(&self) -> &ModelResponse {
            match &self.result {
                Ok(answer) => answer,
                Err(e) => panic!("an answer expected, got {e}"),
            }
        }

        fn error(&self) -> &LitellmError {
            match &self.result {
                Ok(answer) => panic!("an error expected, got {answer:?}"),
                Err(e) => e,
            }
        }

        fn content(&self) -> Option<&str> {
            self.answer().choices[0].message.content.as_deref()
        }
    }

    /// `llm_services._messages(prompt, system_prompt)`.
    fn messages(prompt: &str, system: Option<&str>) -> Vec<Message> {
        let mut out = Vec::new();
        if let Some(system) = system.filter(|s| !s.is_empty()) {
            out.push(Message::new("system", system));
        }
        out.push(Message::new("user", prompt));
        out
    }

    /// One `completion("bedrock/<model_id>", ..)` with the probes' clock and a recording transport.
    fn call_with(
        env: &[(&str, &str)],
        source: &dyn CredentialsSource,
        answer: Result<HttpResponse, SendError>,
        model_id: &str,
        messages: &[Message],
        max_tokens: u64,
    ) -> Outcome {
        let vars: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let lookup = move |name: &str| vars.get(name).cloned();
        let printed = RefCell::new(String::new());
        let stdout = |text: &str| printed.borrow_mut().push_str(text);
        let transport = Recorder {
            reply: answer,
            seen: Mutex::new(Vec::new()),
        };
        let io = Io {
            env: &lookup,
            now: &probe_clock,
            credentials: source,
            transport: &transport,
            stdout: &stdout,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
        };
        let result = complete(&io, model_id, messages, max_tokens);
        let requests = transport
            .seen
            .into_inner()
            .unwrap_or_else(|e| e.into_inner());
        Outcome {
            result,
            requests,
            stdout: printed.into_inner(),
        }
    }

    /// The probes' usual case: prompt "p", max_tokens 1, no AWS files.
    fn call(
        env: &[(&str, &str)],
        answer: Result<HttpResponse, SendError>,
        model_id: &str,
    ) -> Outcome {
        call_with(
            env,
            &StaticCredentials(None),
            answer,
            model_id,
            &messages("p", None),
            1,
        )
    }

    fn env_of(parts: &[&[(&'static str, &'static str)]]) -> Vec<(&'static str, &'static str)> {
        parts.iter().flat_map(|part| part.iter().copied()).collect()
    }

    /// botocore's Authorization header.
    fn sigv4(key: &str, region: &str, token: bool, signature: &str) -> String {
        let signed = if token {
            "content-type;host;x-amz-date;x-amz-security-token"
        } else {
            "content-type;host;x-amz-date"
        };
        format!(
            "AWS4-HMAC-SHA256 Credential={key}/20250102/{region}/bedrock/aws4_request, \
             SignedHeaders={signed}, Signature={signature}"
        )
    }

    fn route_name(route: BedrockRoute) -> &'static str {
        match route {
            BedrockRoute::Converse => "converse",
            BedrockRoute::Invoke => "invoke",
            BedrockRoute::Unsupported(name) => name,
        }
    }

    #[test]
    fn p12_routes() {
        // the first line of p12: BedrockModelInfo.get_bedrock_route("bedrock/" + id)
        let table = [
            ("anthropic.claude-3-5-sonnet-20241022-v2:0", "converse"),
            ("us.anthropic.claude-3-5-sonnet-20241022-v2:0", "converse"),
            ("eu.anthropic.claude-sonnet-4-20250514-v1:0", "converse"),
            ("apac.anthropic.claude-sonnet-4-20250514-v1:0", "converse"),
            ("global.anthropic.claude-sonnet-4-5-20250929-v1:0", "converse"),
            ("us-gov.anthropic.claude-sonnet-4-5-20250929-v1:0", "converse"),
            ("au.anthropic.claude-sonnet-4-5-20250929-v1:0", "converse"),
            ("jp.anthropic.claude-sonnet-4-5-20250929-v1:0", "converse"),
            ("us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0", "converse"),
            ("us-east-1/us.anthropic.claude-sonnet-4-20250514-v1:0", "converse"),
            ("anthropic.claude-3-5-sonnet-20241022-v2:0:200k", "converse"),
            ("us.anthropic.claude-opus-4-6-v1[1m]", "converse"),
            ("anthropic.claude-not-in-the-map-v1:0", "invoke"),
            ("us.anthropic.claude-not-in-the-map-v1:0", "invoke"),
            ("anthropic.claude-v2:1", "converse"),
            ("anthropic.claude-instant-v1", "converse"),
            ("amazon.nova-pro-v1:0", "converse"),
            ("us.amazon.nova-premier-v1:0", "converse"),
            ("nova/arn:aws:bedrock:us-east-1:123456789012:custom-model-deployment/abc", "converse"),
            ("amazon.titan-text-express-v1", "invoke"),
            ("amazon.titan-text-premier-v1:0", "invoke"),
            ("meta.llama2-13b-chat-v1", "invoke"),
            ("meta.llama3-70b-instruct-v1:0", "converse"),
            ("us.meta.llama4-maverick-17b-instruct-v1:0", "converse"),
            ("mistral.mistral-7b-instruct-v0:2", "invoke"),
            ("mistral.mistral-large-2407-v1:0", "converse"),
            ("cohere.command-text-v14", "invoke"),
            ("cohere.command-r-plus-v1:0", "invoke"),
            ("ai21.j2-ultra-v1", "invoke"),
            ("ai21.jamba-1-5-large-v1:0", "converse"),
            ("deepseek.v3-v1:0", "converse"),
            ("us.deepseek.r1-v1:0", "converse"),
            ("openai.gpt-oss-120b-1:0", "converse"),
            ("qwen.qwen3-coder-30b-a3b-v1:0", "converse"),
            ("moonshotai.kimi-k2.5", "converse"),
            ("writer.palmyra-x5-v1:0", "converse"),
            ("newvendor.model-v1:0", "invoke"),
            ("arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123", "converse"),
            ("arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude-sonnet-4-20250514-v1:0", "converse"),
            ("arn:aws:bedrock:us-east-1:123456789012:provisioned-model/abc123", "invoke"),
            ("arn:aws:bedrock:us-east-1:123456789012:imported-model/abc123", "invoke"),
            ("llama/arn:aws:bedrock:us-east-1:123456789012:imported-model/abc123", "invoke"),
            ("converse/anthropic.claude-not-in-the-map-v1:0", "converse"),
            ("invoke/anthropic.claude-3-5-sonnet-20241022-v2:0", "invoke"),
            ("converse_like/some-model", "converse_like"),
            ("claude_platform/claude-sonnet-4-5", "claude_platform"),
            ("openai/gpt-oss-120b", "openai"),
            ("mantle/openai.gpt-5.5", "mantle"),
            ("agent/AGENTID/ALIASID", "agent"),
            ("agentcore/arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc", "agentcore"),
            ("async_invoke/amazon.nova-reel-v1:0", "async_invoke"),
        ];
        assert_eq!(table.len(), 51);
        for (id, expected) in table {
            assert_eq!(route_name(bedrock_route(id)), expected, "route of {id}");
        }
        // the ids p07 sends on the wire go to Converse too
        for id in [
            "eu-central-1/qwen.qwen3-coder-next",
            "anthropic.claude-sonnet-4-6",
        ] {
            assert_eq!(bedrock_route(id), BedrockRoute::Converse, "route of {id}");
        }
    }

    #[test]
    fn p06_converse_request_and_signature() {
        let env = env_of(&[&KEYS, &REGION]);
        let non_ascii = "Ti\u{1ebf}ng Vi\u{1ec7}t \"q\" 'a' \\ /\n\ttab \x01\x7f \u{e9} \u{65e5}\u{672c} \u{1F600} </script>  ";
        // (case, prompt, system prompt, max_tokens, body litellm sent, its signature)
        let cases = [
            ("no system prompt", "Group these components.", None, 32768,
             "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Group these components.\"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}}",
             "76a8b57ea7546088d651e662674738855fb0c03529daabd5f0d06cfe7b3dc122"),
            ("system prompt", "Group these components.", Some("You are a helpful assistant."), 32768,
             "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Group these components.\"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}, \"system\": [{\"text\": \"You are a helpful assistant.\"}]}",
             "356858209718f0c4c1132b0a51194dc4d99dfcc4e14fea9efc291f0042efb222"),
            ("non-ascii, quotes, newlines, control chars, trailing spaces", non_ascii, Some("sys\r\n "), 32768,
             "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Ti\\u1ebfng Vi\\u1ec7t \\\"q\\\" 'a' \\\\ /\\n\\ttab \\u0001\\u007f \\u00e9 \\u65e5\\u672c \\ud83d\\ude00 </script>  \"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}, \"system\": [{\"text\": \"sys\\r\\n \"}]}",
             "3d183748277889ae3497182f3f49d0155a01edf3872f77e8873bc1c566954347"),
            ("empty prompt", "", None, 32768,
             "{\"messages\": [], \"inferenceConfig\": {\"maxTokens\": 32768}}",
             "8e064f1bf23927885ffca903a72ae85d65d061b9a4658e408e8cc94bd9fcc43f"),
            ("whitespace prompt", " \n\t", None, 32768,
             "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \" \\n\\t\"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}}",
             "c200ac973eea9b3b31beab2f5bb2ce08acf019a891f3807a3501b34b73bc29f1"),
            ("max_tokens 1", "Group these components.", None, 1,
             "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Group these components.\"}]}], \"inferenceConfig\": {\"maxTokens\": 1}}",
             "1de1496ae3debec84430b4cf5a4961e261636cc00bc9ab6ec6713fad783236e2"),
        ];
        for (case, prompt, system, max_tokens, body, signature) in cases {
            let out = call_with(
                &env,
                &StaticCredentials(None),
                reply(200, CONVERSE),
                SONNET_35,
                &messages(prompt, system),
                max_tokens,
            );
            let request = out.request();
            assert_eq!(request.url, SONNET_35_URL, "{case}");
            assert_eq!(String::from_utf8_lossy(&request.body), body, "{case}");
            assert_eq!(
                out.header("content-type"),
                Some("application/json"),
                "{case}"
            );
            assert_eq!(out.header("accept"), Some("*/*"), "{case}");
            assert_eq!(out.header("x-amz-date"), Some("20250102T030405Z"), "{case}");
            assert_eq!(out.header("x-amz-security-token"), None, "{case}");
            assert_eq!(
                out.header("authorization"),
                Some(sigv4("AKIDEXAMPLE", "us-east-1", false, signature).as_str()),
                "{case}"
            );
            let answer = out.answer();
            assert_eq!(answer.model.as_deref(), Some(SONNET_35), "{case}");
            assert_eq!(answer.choices.len(), 1, "{case}");
            assert_eq!(out.content(), Some("hello"), "{case}");
            assert_eq!(
                answer.choices[0].finish_reason.as_deref(),
                Some("stop"),
                "{case}"
            );
            assert_eq!(
                answer.usage,
                Some(Usage {
                    prompt_tokens: 11,
                    completion_tokens: 2,
                    total_tokens: 13,
                    prompt_tokens_details: Some(PromptTokensDetails {
                        cached_tokens: Some(0)
                    }),
                }),
                "{case}"
            );
            assert_eq!(out.stdout, "", "{case}");
        }
    }

    #[test]
    fn p07_model_ids_in_the_path() {
        let env = env_of(&[&KEYS, &REGION]);
        // (model id, URL, signing region, signature, response.model)
        let cases = [
            ("us.anthropic.claude-sonnet-4-20250514-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-sonnet-4-20250514-v1%3A0/converse", "us-east-1", "b55a11d696e37e17db729cf181a5ce381d367440fa1fb8ba4a99ce61bdfc5372", "us.anthropic.claude-sonnet-4-20250514-v1:0"),
            ("eu.anthropic.claude-haiku-4-5-20251001-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/eu.anthropic.claude-haiku-4-5-20251001-v1%3A0/converse", "us-east-1", "99158aed70cecae6073baa35f7495b50572fcdc815b43525260899636592fb7d", "eu.anthropic.claude-haiku-4-5-20251001-v1:0"),
            ("global.anthropic.claude-sonnet-4-5-20250929-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/global.anthropic.claude-sonnet-4-5-20250929-v1%3A0/converse", "us-east-1", "40b072a1e284e0e068646cd4005f8142dad61971059677f71cb21971bd779e98", "global.anthropic.claude-sonnet-4-5-20250929-v1:0"),
            ("anthropic.claude-sonnet-4-6", "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-sonnet-4-6/converse", "us-east-1", "79f94c5fff428400560d52d08da46024dc296d1d83e0edd58bc85915f1fec1d9", "anthropic.claude-sonnet-4-6"),
            ("amazon.nova-pro-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.nova-pro-v1%3A0/converse", "us-east-1", "fb5e68f6ab97c553126aa7119b57ff19f245a5befa00814ef945c8d295ab74a6", "amazon.nova-pro-v1:0"),
            ("us.amazon.nova-lite-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.amazon.nova-lite-v1%3A0/converse", "us-east-1", "c10f21522a5ed4956b2905ac6d50f75874233dcbca9b2dab5e89167cadd928e4", "us.amazon.nova-lite-v1:0"),
            ("meta.llama3-1-70b-instruct-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/meta.llama3-1-70b-instruct-v1%3A0/converse", "us-east-1", "b64efbec59c246bf834fe95a42bc8a6e1ac55f75765ab486bd0ac374f4e28954", "meta.llama3-1-70b-instruct-v1:0"),
            ("mistral.mistral-large-2407-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/mistral.mistral-large-2407-v1%3A0/converse", "us-east-1", "01a2bc5e8a1b4f5ca5d0b71832db41270d9fd00e0b9166893704bc28b5608dfa", "mistral.mistral-large-2407-v1:0"),
            ("openai.gpt-oss-120b-1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/openai.gpt-oss-120b-1%3A0/converse", "us-east-1", "e1f99ac2b4eef78b2006d66547c065af8e64c2e82162532d41be1cf50bf125eb", "openai.gpt-oss-120b-1:0"),
            ("us.deepseek.r1-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.deepseek.r1-v1%3A0/converse", "us-east-1", "dbeae30108305686c9496ea06558fbcd846bd804e1683d810082d1353a47ceb1", "us.deepseek.r1-v1:0"),
            ("moonshotai.kimi-k2.5", "https://bedrock-runtime.us-east-1.amazonaws.com/model/moonshotai.kimi-k2.5/converse", "us-east-1", "2343811551505fd790145090ecfa7bf102da8f150746c7a45388ee5363ce6ef2", "moonshotai.kimi-k2.5"),
            ("converse/anthropic.claude-not-in-the-map-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-not-in-the-map-v1%3A0/converse", "us-east-1", "26b5b5e08df04f3d7c6af46f68c48a3fe06042d6bff6d4405b39257614e8582b", "anthropic.claude-not-in-the-map-v1:0"),
            ("converse/newvendor.model-v1:0", "https://bedrock-runtime.us-east-1.amazonaws.com/model/newvendor.model-v1%3A0/converse", "us-east-1", "5d143466596193ef441049b467fe500ab99a5329309d14015342229a3f74284d", "newvendor.model-v1:0"),
            ("us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0", "https://bedrock-runtime.us-west-2.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse", "us-west-2", "9414704ab70088141f4821a3623e7800c7e93360b5eea4fb81e368850285d654", "us-west-2/anthropic.claude-3-5-sonnet-20241022-v2:0"),
            ("eu-central-1/qwen.qwen3-coder-next", "https://bedrock-runtime.eu-central-1.amazonaws.com/model/qwen.qwen3-coder-next/converse", "eu-central-1", "e0e1569f42fb67349aa1294792b1a094331bc7654a3432003ef7eb5472722af9", "eu-central-1/qwen.qwen3-coder-next"),
            ("arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123", "https://bedrock-runtime.us-east-1.amazonaws.com/model/arn%3Aaws%3Abedrock%3Aus-east-1%3A123456789012%3Aapplication-inference-profile%2Fabc123/converse", "us-east-1", "605f46f1cb4ae8d2a6dc57aa6d224659d1c028df2b841390ea65ef9bd384ad1b", "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123"),
            ("arn:aws:bedrock:eu-west-3:123456789012:inference-profile/eu.anthropic.claude-sonnet-4-20250514-v1:0", "https://bedrock-runtime.eu-west-3.amazonaws.com/model/arn%3Aaws%3Abedrock%3Aeu-west-3%3A123456789012%3Ainference-profile%2Feu.anthropic.claude-sonnet-4-20250514-v1%3A0/converse", "eu-west-3", "61cce699cc6132c5a46629114cefef2b3af85151098a3989cf66935a5d581bfa", "arn:aws:bedrock:eu-west-3:123456789012:inference-profile/eu.anthropic.claude-sonnet-4-20250514-v1:0"),
            ("anthropic.claude-3-5-sonnet-20241022-v2:0:200k", "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0%3A200k/converse", "us-east-1", "494786b36a85bb4f01052533b861ff025026218cc27589287b46f37c4776ae9f", "anthropic.claude-3-5-sonnet-20241022-v2:0:200k"),
            ("us.anthropic.claude-opus-4-6-v1[1m]", "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-opus-4-6-v1%5B1m%5D/converse", "us-east-1", "e27cec28133dbb11a636d046db53d6fddcbdcca89f36c9c8759793755b8a7269", "us.anthropic.claude-opus-4-6-v1[1m]"),
        ];
        for (id, url, region, signature, model) in cases {
            let out = call(&env, reply(200, CONVERSE), id);
            assert_eq!(out.request().url, url, "{id}");
            assert_eq!(
                out.header("authorization"),
                Some(sigv4("AKIDEXAMPLE", region, false, signature).as_str()),
                "{id}"
            );
            assert_eq!(out.answer().model.as_deref(), Some(model), "{id}");
            assert_eq!(out.content(), Some("hello"), "{id}");
        }
    }

    #[test]
    fn p08_region_and_endpoint() {
        let a9 = "a9c476a4b95591c3f00790b58a41caaf8ea6e3a6b72dd12043b1e7c3fa075f1d";
        let us_west_2 = "9414704ab70088141f4821a3623e7800c7e93360b5eea4fb81e368850285d654";
        let eu_west_1 = "05aacdc6eec4a95b6116b5f63b01e4d72c00eb582de3b95b5ac64dda7db0a103";
        // (case, env besides the keys, URL, signing region, signature)
        let cases: [(&str, Vec<(&str, &str)>, &str, &str, &str); 9] = [
            ("keys and both region names, as CodeWiki sets them", REGION.to_vec(), SONNET_35_URL, "us-east-1", a9),
            ("no region anywhere", vec![],
             "https://bedrock-runtime.us-west-2.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "us-west-2", us_west_2),
            ("AWS_REGION only", vec![("AWS_REGION", "eu-west-1")],
             "https://bedrock-runtime.eu-west-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "eu-west-1", eu_west_1),
            ("AWS_DEFAULT_REGION only", vec![("AWS_DEFAULT_REGION", "ap-south-1")],
             "https://bedrock-runtime.ap-south-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "ap-south-1", "ca4f326871241bf954de0f77766a5535250803aca7a23b267432e83a50b9d04d"),
            ("AWS_REGION_NAME wins over AWS_REGION and AWS_DEFAULT_REGION",
             vec![("AWS_REGION_NAME", "us-west-2"), ("AWS_REGION", "eu-west-1"), ("AWS_DEFAULT_REGION", "ap-south-1")],
             "https://bedrock-runtime.us-west-2.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "us-west-2", us_west_2),
            ("AWS_REGION wins over AWS_DEFAULT_REGION",
             vec![("AWS_REGION", "eu-west-1"), ("AWS_DEFAULT_REGION", "ap-south-1")],
             "https://bedrock-runtime.eu-west-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "eu-west-1", eu_west_1),
            ("GovCloud region", vec![("AWS_REGION_NAME", "us-gov-west-1"), ("AWS_DEFAULT_REGION", "us-gov-west-1")],
             "https://bedrock-runtime.us-gov-west-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "us-gov-west-1", "2751cd12f1e324d5b93960abbdb8d5f2cb6b9a59751e74954d4a4d35ed30c480"),
            ("China region", vec![("AWS_REGION_NAME", "cn-north-1"), ("AWS_DEFAULT_REGION", "cn-north-1")],
             "https://bedrock-runtime.cn-north-1.amazonaws.com.cn/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "cn-north-1", "9d0b76267b999a0c89b982fea88377a2cc5ea9e55b3846bc2ca7dbc2a0dcf9b5"),
            ("AWS_BEDROCK_RUNTIME_ENDPOINT with a path and a trailing slash",
             vec![("AWS_DEFAULT_REGION", "us-east-1"), ("AWS_REGION_NAME", "us-east-1"),
                  ("AWS_BEDROCK_RUNTIME_ENDPOINT", "http://localhost:4566/bedrock/")],
             "http://localhost:4566/bedrock//model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
             "us-east-1", "b2e85459db46759a7ba1e3f38beb19bdefe2e6e62da2bd210ec3fdf3a3cc44aa"),
        ];
        for (case, extra, url, region, signature) in cases {
            let mut env = KEYS.to_vec();
            env.extend(extra);
            let out = call(&env, reply(200, CONVERSE), SONNET_35);
            assert_eq!(out.request().url, url, "{case}");
            assert_eq!(
                out.header("authorization"),
                Some(sigv4("AKIDEXAMPLE", region, false, signature).as_str()),
                "{case}"
            );
            assert_eq!(out.content(), Some("hello"), "{case}");
        }
        let env = env_of(&[
            &KEYS,
            &REGION,
            &[("AWS_BEDROCK_RUNTIME_ENDPOINT", "https://vpce-1.example.com")],
        ]);
        let out = call(&env, reply(200, CONVERSE), SONNET_35);
        assert_eq!(
            out.request().url,
            "https://vpce-1.example.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"
        );
        assert_eq!(
            out.header("authorization"),
            Some(
                sigv4(
                    "AKIDEXAMPLE",
                    "us-east-1",
                    false,
                    "642cb1083d3fa2a26183e7571399639162a0f28168b58fb29edf396f2ea8608c"
                )
                .as_str()
            )
        );
        // the region of the profile in the config file, when no variable names one
        let out = call_with(
            &[],
            &ProbeFiles::default(),
            reply(200, CONVERSE),
            SONNET_35,
            &messages("p", None),
            1,
        );
        assert_eq!(
            out.header("authorization"),
            Some(
                sigv4(
                    "AKIDDEFAULTFILE",
                    "eu-central-1",
                    false,
                    "f731cc9f05c58f247c1aaceb2b8cb2b103ef8f2209e75875ed1a0f3ad33656eb"
                )
                .as_str()
            )
        );
        // a region that is not a region name: nothing is sent
        let env = env_of(&[
            &KEYS,
            &[
                ("AWS_REGION_NAME", "us-east-1.evil.example/x#"),
                ("AWS_DEFAULT_REGION", "us-east-1"),
            ],
        ]);
        let out = call(&env, reply(200, CONVERSE), SONNET_35);
        assert!(out.requests.is_empty());
        let e = out.error();
        assert_eq!(e.class_name(), "APIConnectionError");
        assert_eq!(e.status_code, Some(500));
        assert_eq!(
            e.message,
            "litellm.APIConnectionError: Invalid AWS region format: 'us-east-1.evil.example/x#'. Region names must contain only lowercase letters, digits, and hyphens."
        );
        assert_eq!(out.stdout, FEEDBACK);
    }

    #[test]
    fn p08_credentials_order_and_bearer_token() {
        let a9 = sigv4(
            "AKIDEXAMPLE",
            "us-east-1",
            false,
            "a9c476a4b95591c3f00790b58a41caaf8ea6e3a6b72dd12043b1e7c3fa075f1d",
        );
        let work = sigv4(
            "AKIDWORKFILE",
            "us-east-1",
            true,
            "ff0bcfe55aa9f3f63b96c228a451ebe3ed70cbab54b14bf1ddc26e5a6a3ccaf6",
        );
        // (case, env, Authorization, x-amz-security-token)
        let cases: [(&str, Vec<(&str, &str)>, String, Option<&str>); 10] = [
            (
                "session token",
                env_of(&[
                    &KEYS,
                    &REGION,
                    &[("AWS_SESSION_TOKEN", "FwoGZXIvYXdzEXAMPLETOKEN==")],
                ]),
                sigv4(
                    "AKIDEXAMPLE",
                    "us-east-1",
                    true,
                    "0fd03f20fe134bf26204e4b4300cf1d05adc249722ac2fe44b372231d21ee7df",
                ),
                Some("FwoGZXIvYXdzEXAMPLETOKEN=="),
            ),
            (
                "AWS_BEARER_TOKEN_BEDROCK with keys",
                env_of(&[
                    &KEYS,
                    &REGION,
                    &[("AWS_BEARER_TOKEN_BEDROCK", "bedrock-api-key-abc")],
                ]),
                "Bearer bedrock-api-key-abc".to_string(),
                None,
            ),
            (
                "ANTHROPIC_API_KEY and OPENAI_API_KEY are not used",
                env_of(&[
                    &KEYS,
                    &REGION,
                    &[("ANTHROPIC_API_KEY", "sk-a"), ("OPENAI_API_KEY", "sk-o")],
                ]),
                a9.clone(),
                None,
            ),
            (
                "~/.aws/credentials [default]",
                REGION.to_vec(),
                sigv4(
                    "AKIDDEFAULTFILE",
                    "us-east-1",
                    false,
                    "0022218a622601837a1dfc0a89117fe75805d2beeb2033018dcd770932b18c79",
                ),
                None,
            ),
            (
                "env keys win over the file",
                env_of(&[&KEYS, &REGION]),
                a9.clone(),
                None,
            ),
            (
                "AWS_PROFILE=work",
                env_of(&[&REGION, &[("AWS_PROFILE", "work")]]),
                work.clone(),
                Some("worktoken"),
            ),
            (
                "AWS_PROFILE=work, region from its profile",
                vec![("AWS_PROFILE", "work")],
                sigv4(
                    "AKIDWORKFILE",
                    "ap-northeast-1",
                    true,
                    "f049226f06992f354f19e5dcab80690241fb5775d799c1e11de9773e1ac1751a",
                ),
                Some("worktoken"),
            ),
            (
                "AWS_PROFILE_NAME=work (litellm's own name)",
                env_of(&[&REGION, &[("AWS_PROFILE_NAME", "work")]]),
                work.clone(),
                Some("worktoken"),
            ),
            (
                "env keys and AWS_PROFILE=work",
                env_of(&[&KEYS, &REGION, &[("AWS_PROFILE", "work")]]),
                a9.clone(),
                None,
            ),
            (
                "env keys and AWS_PROFILE_NAME=work",
                env_of(&[&KEYS, &REGION, &[("AWS_PROFILE_NAME", "work")]]),
                work.clone(),
                Some("worktoken"),
            ),
        ];
        for (case, env, authorization, token) in cases {
            let files = ProbeFiles::default();
            let out = call_with(
                &env,
                &files,
                reply(200, CONVERSE),
                SONNET_35,
                &messages("p", None),
                1,
            );
            assert_eq!(
                out.request().url,
                if case.contains("region from") {
                    "https://bedrock-runtime.ap-northeast-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse"
                } else {
                    SONNET_35_URL
                },
                "{case}"
            );
            assert_eq!(
                out.header("authorization"),
                Some(authorization.as_str()),
                "{case}"
            );
            assert_eq!(out.header("x-amz-security-token"), token, "{case}");
            if authorization.starts_with("Bearer") {
                assert_eq!(out.header("x-amz-date"), None, "{case}");
            }
            assert_eq!(out.content(), Some("hello"), "{case}");
            // static keys of the environment never reach the source
            let queries = files
                .queries
                .into_inner()
                .unwrap_or_else(|e| e.into_inner());
            let asked = env.iter().any(|(k, _)| *k == "AWS_PROFILE_NAME")
                || !env.iter().any(|(k, _)| *k == "AWS_ACCESS_KEY_ID");
            assert_eq!(queries.len(), usize::from(asked), "{case}");
            if let Some(query) = queries.first() {
                let profile_name = env.iter().find(|(k, _)| *k == "AWS_PROFILE_NAME");
                match profile_name {
                    Some((_, name)) => assert_eq!(
                        query.kind,
                        CredentialsKind::Profile {
                            name: name.to_string()
                        }
                    ),
                    None => assert_eq!(query.kind, CredentialsKind::DefaultChain),
                }
            }
        }
        // where the files are: HOME of the call, or the two variables
        let files = ProbeFiles::default();
        let env = env_of(&[
            &REGION,
            &[
                ("HOME", "/home/probe"),
                ("AWS_EC2_METADATA_DISABLED", "true"),
            ],
        ]);
        call_with(
            &env,
            &files,
            reply(200, CONVERSE),
            SONNET_35,
            &messages("p", None),
            1,
        );
        let env = env_of(&[
            &REGION,
            &[
                ("AWS_SHARED_CREDENTIALS_FILE", "/tmp/x/other-credentials"),
                ("AWS_CONFIG_FILE", "~/cfg"),
                ("HOME", "/h/"),
            ],
        ]);
        let out = call_with(
            &env,
            &files,
            reply(200, CONVERSE),
            SONNET_35,
            &messages("p", None),
            1,
        );
        assert_eq!(
            out.header("authorization"),
            Some(
                sigv4(
                    "AKIDOTHERFILE",
                    "us-east-1",
                    false,
                    "d4712484c627b21a1b8188dd0fa76a58f2080d5cf9adfa8e24e66ff9086f3bf6"
                )
                .as_str()
            )
        );
        let queries = files
            .queries
            .into_inner()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            queries[0].files.credentials,
            std::path::PathBuf::from("/home/probe/.aws/credentials")
        );
        assert_eq!(
            queries[0].files.config,
            std::path::PathBuf::from("/home/probe/.aws/config")
        );
        assert!(queries[0].imds_disabled);
        assert_eq!(queries[0].region, "us-east-1");
        assert_eq!(
            queries[1].files.credentials,
            std::path::PathBuf::from("/tmp/x/other-credentials")
        );
        assert_eq!(queries[1].files.config, std::path::PathBuf::from("/h/cfg"));
        assert!(!queries[1].imds_disabled);
    }

    #[test]
    fn p08_credentials_failures() {
        let none = "litellm.APIConnectionError: 'NoneType' object has no attribute 'access_key'";
        // (case, env, the AWS files of p08 or none, message)
        let cases: [(&str, Vec<(&str, &str)>, bool, &str); 4] = [
            ("AWS_BEARER_TOKEN_BEDROCK alone", env_of(&[&REGION, &[("AWS_BEARER_TOKEN_BEDROCK", "bedrock-api-key-abc")]]), false, none),
            ("no credentials anywhere", REGION.to_vec(), false, none),
            ("access key id without the secret", env_of(&[&REGION, &[("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")]]), true,
             "litellm.APIConnectionError: Partial credentials found in env, missing: AWS_SECRET_ACCESS_KEY"),
            ("AWS_PROFILE names no profile", env_of(&[&REGION, &[("AWS_PROFILE", "nope")]]), true,
             "litellm.APIConnectionError: The config profile (nope) could not be found"),
        ];
        for (case, env, with_files, message) in cases {
            let files = ProbeFiles::default();
            let nothing = StaticCredentials(None);
            let source: &dyn CredentialsSource = if with_files { &files } else { &nothing };
            let out = call_with(
                &env,
                source,
                reply(200, CONVERSE),
                SONNET_35,
                &messages("p", None),
                1,
            );
            assert!(out.requests.is_empty(), "{case}");
            let e = out.error();
            assert_eq!(e.class_name(), "APIConnectionError", "{case}");
            assert_eq!(e.status_code, Some(500), "{case}");
            assert_eq!(e.message, message, "{case}");
            assert_eq!(e.llm_provider, "bedrock", "{case}");
            assert_eq!(e.model, SONNET_35, "{case}");
            assert_eq!(e.to_string(), message, "{case}");
            assert_eq!(out.stdout, FEEDBACK, "{case}");
        }
    }

    /// p09: the probe's CONVERSE answer with `change` applied to it.
    fn converse_with(change: impl FnOnce(&mut Value)) -> String {
        let mut answer: Value = serde_json::from_str(CONVERSE).unwrap_or(Value::Null);
        change(&mut answer);
        dumps(&answer, &DumpOptions::default())
    }

    fn set<'p>(path: &'p [&'p str], value: Value) -> impl FnOnce(&mut Value) + 'p {
        move |answer: &mut Value| {
            let mut at = answer;
            for key in &path[..path.len() - 1] {
                at = &mut at[*key];
            }
            at[path[path.len() - 1]] = value;
        }
    }

    fn remove(key: &str) -> impl FnOnce(&mut Value) + '_ {
        move |answer: &mut Value| {
            if let Value::Object(map) = answer {
                map.shift_remove(key);
            }
        }
    }

    fn p09_call(answer: String) -> Outcome {
        let env = env_of(&[&KEYS, &REGION]);
        call(&env, reply(200, &answer), SONNET_4_US)
    }

    #[test]
    fn p09_converse_answer() {
        let content = |blocks: Value| set(&["output", "message", "content"], blocks);
        // (case, answer, content)
        let cases = [
            (
                "two text blocks",
                converse_with(content(
                    json!([{"text": "<GROUPED_COMPONENTS>\n"}, {"text": "{}\n</GROUPED_COMPONENTS>"}]),
                )),
                "<GROUPED_COMPONENTS>\n{}\n</GROUPED_COMPONENTS>",
            ),
            (
                "non-ascii text",
                converse_with(content(
                    json!([{"text": "Ti\u{1ebf}ng Vi\u{1ec7}t \u{65e5}\u{672c} \u{1F600}\n"}]),
                )),
                "Ti\u{1ebf}ng Vi\u{1ec7}t \u{65e5}\u{672c} \u{1F600}\n",
            ),
            (
                "empty text",
                converse_with(content(json!([{"text": ""}]))),
                "",
            ),
            ("no content blocks", converse_with(content(json!([]))), ""),
            (
                "reasoning then text",
                converse_with(content(
                    json!([{"reasoningContent": {"reasoningText": {"text": "let me think", "signature": "sig"}}}, {"text": "answer"}]),
                )),
                "answer",
            ),
            (
                "a <think> block in the text",
                converse_with(content(json!([{"text": "<think>hm</think>answer"}]))),
                "answer",
            ),
        ];
        for (case, answer, expected) in cases {
            let out = p09_call(answer);
            assert_eq!(out.content(), Some(expected), "{case}");
            assert_eq!(out.answer().model.as_deref(), Some(SONNET_4_US), "{case}");
            assert_eq!(
                out.answer().choices[0].finish_reason.as_deref(),
                Some("stop"),
                "{case}"
            );
        }
        let out = p09_call(converse_with(|a| {
            set(
                &["output", "message", "content"],
                json!([{"reasoningContent": {"reasoningText": {"text": "let me", "signature": "sig"}}}]),
            )(a);
            set(&["stopReason"], json!("max_tokens"))(a);
        }));
        assert_eq!(
            (
                out.content(),
                out.answer().choices[0].finish_reason.as_deref()
            ),
            (Some(""), Some("length"))
        );
        let out = p09_call(converse_with(|a| {
            set(
                &["output", "message", "content"],
                json!([{"toolUse": {"toolUseId": "tu_1", "name": "f", "input": {"a": 1}}}]),
            )(a);
            set(&["stopReason"], json!("tool_use"))(a);
        }));
        assert_eq!(
            (
                out.content(),
                out.answer().choices[0].finish_reason.as_deref()
            ),
            (Some(""), Some("tool_calls"))
        );
        for (stop, finish) in [
            ("end_turn", "stop"),
            ("max_tokens", "length"),
            ("stop_sequence", "stop"),
            ("tool_use", "tool_calls"),
            ("guardrail_intervened", "content_filter"),
            ("content_filtered", "content_filter"),
            ("model_context_window_exceeded", "stop"),
            ("malformed_model_output", "stop"),
            ("something_new", "stop"),
        ] {
            let out = p09_call(converse_with(set(&["stopReason"], json!(stop))));
            assert_eq!(
                out.answer().choices[0].finish_reason.as_deref(),
                Some(finish),
                "{stop}"
            );
            assert_eq!(out.content(), Some("hello"), "{stop}");
        }
        let out = p09_call(converse_with(set(
            &["usage"],
            json!({"inputTokens": 100, "outputTokens": 20, "totalTokens": 8120, "cacheReadInputTokens": 5000, "cacheWriteInputTokens": 3000}),
        )));
        assert_eq!(
            out.answer().usage,
            Some(Usage {
                prompt_tokens: 8100,
                completion_tokens: 20,
                total_tokens: 8120,
                prompt_tokens_details: Some(PromptTokensDetails {
                    cached_tokens: Some(5000)
                }),
            })
        );
        assert_eq!(out.stdout, "");
    }

    #[test]
    fn p09_bad_bodies_with_status_200() {
        let usage = |u: Value| set(&["usage"], u);
        // (case, answer, class, status_code, message)
        let cases = [
            ("no stopReason key", converse_with(remove("stopReason")), "APIConnectionError", 500,
             "litellm.APIConnectionError: 'stopReason'"),
            ("usage without totalTokens", converse_with(usage(json!({"inputTokens": 100, "outputTokens": 20}))),
             "APIConnectionError", 500, "litellm.APIConnectionError: 'totalTokens'"),
            ("usage empty", converse_with(usage(json!({}))), "APIConnectionError", 500,
             "litellm.APIConnectionError: 'inputTokens'"),
            ("no usage key", converse_with(remove("usage")), "APIConnectionError", 500,
             "litellm.APIConnectionError: 'usage'"),
            ("no output key", converse_with(remove("output")), "APIConnectionError", 500,
             "litellm.APIConnectionError: 'output'"),
            ("output without message", converse_with(set(&["output"], json!({}))), "APIConnectionError", 500,
             "litellm.APIConnectionError: 'message'"),
            ("an error message with status 200", "{\"message\": \"The model returned an error.\"}".to_string(),
             "APIConnectionError", 500, "litellm.APIConnectionError: 'output'"),
            ("body is not JSON", "<html>gateway</html>".to_string(), "BadRequestError", 422,
             "litellm.BadRequestError: BedrockException - Error converting to valid response block=Expecting value: line 1 column 1 (char 0). File an issue if litellm error - https://github.com/BerriAI/litellm/issues"),
            ("empty body", String::new(), "BadRequestError", 422,
             "litellm.BadRequestError: BedrockException - Error converting to valid response block=Expecting value: line 1 column 1 (char 0). File an issue if litellm error - https://github.com/BerriAI/litellm/issues"),
            ("a JSON list", "[1]".to_string(), "BadRequestError", 422,
             "litellm.BadRequestError: BedrockException - Error converting to valid response block=litellm.types.llms.bedrock.ConverseResponseBlock() argument after ** must be a mapping, not list. File an issue if litellm error - https://github.com/BerriAI/litellm/issues"),
            ("output is null", converse_with(set(&["output"], Value::Null)), "APIConnectionError", 500,
             "litellm.APIConnectionError: 'NoneType' object is not subscriptable"),
        ];
        for (case, answer, class, status, message) in cases {
            let out = p09_call(answer);
            assert_eq!(out.requests.len(), 1, "{case}");
            let e = out.error();
            assert_eq!(e.class_name(), class, "{case}");
            assert_eq!(e.status_code, Some(status), "{case}");
            assert_eq!(e.message, message, "{case}");
            assert_eq!(e.llm_provider, "bedrock", "{case}");
            assert_eq!(e.model, SONNET_4_US, "{case}");
            assert_eq!(out.stdout, FEEDBACK, "{case}");
        }
    }

    #[test]
    fn p10_errors_by_status() {
        let env = env_of(&[&KEYS, &REGION]);
        // (case, status, body, class, status_code, message)
        let cases = [
            ("400 ValidationException", 400, "{\"message\": \"The provided model identifier is invalid.\"}", "BadRequestError", 400,
             "litellm.BadRequestError: BedrockException - {\"message\": \"The provided model identifier is invalid.\"}"),
            ("400 input is too long", 400, "{\"message\": \"Input is too long for requested model.\"}", "ContextWindowExceededError", 400,
             "litellm.ContextWindowExceededError: litellm.BadRequestError: BedrockException: Context Window Error - {\"message\": \"Input is too long for requested model.\"}"),
            ("400 prompt is too long", 400, "{\"message\": \"prompt is too long: 250000 tokens > 200000 maximum\"}", "ContextWindowExceededError", 400,
             "litellm.ContextWindowExceededError: litellm.BadRequestError: BedrockException: Context Window Error - {\"message\": \"prompt is too long: 250000 tokens > 200000 maximum\"}"),
            ("400 on-demand throughput not supported", 400,
             "{\"message\": \"Invocation of model ID anthropic.claude-sonnet-4-20250514-v1:0 with on-demand throughput isn\\u2019t supported. Retry your request with the ID or ARN of an inference profile that contains this model.\"}",
             "BadRequestError", 400,
             "litellm.BadRequestError: BedrockException - {\"message\": \"Invocation of model ID anthropic.claude-sonnet-4-20250514-v1:0 with on-demand throughput isn\\u2019t supported. Retry your request with the ID or ARN of an inference profile that contains this model.\"}"),
            ("403 AccessDeniedException", 403, "{\"message\": \"You don't have access to the model with the specified model ID.\"}", "PermissionDeniedError", 403,
             "litellm.PermissionDeniedError: BedrockException - {\"message\": \"You don't have access to the model with the specified model ID.\"}"),
            ("403 expired token", 403, "{\"message\": \"The security token included in the request is expired\"}", "PermissionDeniedError", 403,
             "litellm.PermissionDeniedError: BedrockException - {\"message\": \"The security token included in the request is expired\"}"),
            ("403 unrecognized client", 403, "{\"message\": \"The security token included in the request is invalid.\"}", "AuthenticationError", 403,
             "litellm.AuthenticationError: BedrockException Invalid Authentication - {\"message\": \"The security token included in the request is invalid.\"}"),
            ("404 ResourceNotFoundException", 404, "{\"message\": \"Could not resolve the foundation model from the provided model identifier.\"}", "NotFoundError", 404,
             "litellm.NotFoundError: BedrockException - {\"message\": \"Could not resolve the foundation model from the provided model identifier.\"}"),
            ("408 ModelTimeoutException", 408, "{\"message\": \"Model has timed out in processing the request. Try your request again.\"}", "Timeout", 408,
             "litellm.Timeout: BedrockException: Timeout Error - {\"message\": \"Model has timed out in processing the request. Try your request again.\"}"),
            ("424 ModelErrorException", 424, "{\"message\": \"The request failed due to an error while processing the model.\"}", "BadRequestError", 424,
             "litellm.BadRequestError: BedrockException - {\"message\": \"The request failed due to an error while processing the model.\"}"),
            ("429 ThrottlingException", 429, "{\"message\": \"Too many requests, please wait before trying again.\"}", "RateLimitError", 429,
             "litellm.RateLimitError: BedrockException - {\"message\": \"Too many requests, please wait before trying again.\"}"),
            ("429 too many tokens", 429, "{\"message\": \"Too many tokens, please wait before trying again.\"}", "RateLimitError", 429,
             "litellm.RateLimitError: BedrockException - {\"message\": \"Too many tokens, please wait before trying again.\"}"),
            ("500 InternalServerException", 500, "{\"message\": \"An internal server error occurred. Retry your request.\"}", "ServiceUnavailableError", 503,
             "litellm.ServiceUnavailableError: BedrockException - {\"message\": \"An internal server error occurred. Retry your request.\"}"),
            ("503 ServiceUnavailableException", 503, "{\"message\": \"Bedrock is unable to process your request.\"}", "ServiceUnavailableError", 503,
             "litellm.ServiceUnavailableError: BedrockException - {\"message\": \"Bedrock is unable to process your request.\"}"),
            ("502 html body", 502, "<html>Bad Gateway</html>", "BadGatewayError", 502,
             "litellm.BadGatewayError: BedrockException - <html>Bad Gateway</html>"),
            ("504", 504, "{\"message\": \"Endpoint request timed out\"}", "Timeout", 408,
             "litellm.Timeout: BedrockException: Timeout Error - {\"message\": \"Endpoint request timed out\"}"),
            ("418 a status with no rule", 418, "{\"message\": \"no\"}", "BadRequestError", 418,
             "litellm.BadRequestError: BedrockException - {\"message\": \"no\"}"),
            ("400 empty body", 400, "", "BadRequestError", 400, "litellm.BadRequestError: BedrockException - "),
        ];
        for (case, status, body, class, status_code, message) in cases {
            let out = call(&env, reply(status, body), SONNET_4_US);
            assert_eq!(out.requests.len(), 1, "{case}");
            let e = out.error();
            assert_eq!(e.class_name(), class, "{case}");
            assert_eq!(e.status_code, Some(status_code), "{case}");
            assert_eq!(e.message, message, "{case}");
            assert_eq!(e.llm_provider, "bedrock", "{case}");
            assert_eq!(e.model, SONNET_4_US, "{case}");
            assert_eq!(out.stdout, FEEDBACK, "{case}");
        }
    }

    #[test]
    fn p10_failed_sends() {
        let env = env_of(&[&KEYS, &REGION]);
        // (case, failure, class, status_code, message, llm_provider, model, printed)
        let cases = [
            ("cannot connect", SendError::Other("[Errno -2] Name or service not known".to_string()),
             "APIConnectionError", 500, "litellm.APIConnectionError: BedrockException - [Errno -2] Name or service not known",
             "bedrock", SONNET_4_US, FEEDBACK),
            ("302 redirect", SendError::TooManyRedirects("too many redirects".to_string()),
             "APIConnectionError", 500, "litellm.APIConnectionError: BedrockException - Exceeded maximum allowed redirects.",
             "bedrock", SONNET_4_US, FEEDBACK),
            ("connect timeout", SendError::Timeout("timed out".to_string()),
             "Timeout", 408, "litellm.Timeout: Connection timed out after None seconds.",
             "litellm-httpx-handler", "default-model-name", ""),
            ("read timeout", SendError::Timeout("The read operation timed out".to_string()),
             "Timeout", 408, "litellm.Timeout: Connection timed out after None seconds.",
             "litellm-httpx-handler", "default-model-name", ""),
            ("server closed the connection", SendError::Other("Server disconnected without sending a response.".to_string()),
             "APIConnectionError", 500, "litellm.APIConnectionError: BedrockException - Server disconnected without sending a response.",
             "bedrock", SONNET_4_US, FEEDBACK),
        ];
        for (case, failure, class, status_code, message, provider, model, printed) in cases {
            let out = call(&env, Err(failure), SONNET_4_US);
            assert_eq!(out.requests.len(), 1, "{case}");
            let e = out.error();
            assert_eq!(e.class_name(), class, "{case}");
            assert_eq!(e.status_code, Some(status_code), "{case}");
            assert_eq!(e.message, message, "{case}");
            assert_eq!(e.llm_provider, provider, "{case}");
            assert_eq!(e.model, model, "{case}");
            assert_eq!(out.stdout, printed, "{case}");
        }
    }

    #[test]
    fn left_out_routes_are_bad_request() {
        let env = env_of(&[&KEYS, &REGION]);
        for (id, route) in [
            ("converse_like/some-model", "converse_like"),
            ("claude_platform/claude-sonnet-4-5", "claude_platform"),
            ("openai/gpt-oss-120b", "openai"),
            ("mantle/openai.gpt-5.5", "mantle"),
            ("agent/AGENTID/ALIASID", "agent"),
            (
                "agentcore/arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc",
                "agentcore",
            ),
            ("async_invoke/amazon.nova-reel-v1:0", "async_invoke"),
            (
                "llama/arn:aws:bedrock:us-east-1:123456789012:imported-model/abc123",
                "llama",
            ),
            (
                "invoke/qwen3/arn:aws:bedrock:us-east-1:123456789012:imported-model/abc",
                "qwen3",
            ),
        ] {
            let out = call(&env, reply(200, CONVERSE), id);
            assert!(out.requests.is_empty(), "{id}");
            let e = out.error();
            assert_eq!(e.class_name(), "BadRequestError", "{id}");
            assert_eq!(e.status_code, Some(400), "{id}");
            assert_eq!(e.llm_provider, "bedrock", "{id}");
            assert_eq!(e.model, id, "{id}");
            assert!(
                e.message
                    .starts_with("litellm.BadRequestError: BedrockException - "),
                "{id}"
            );
            assert!(
                e.message.contains(&format!("`{route}/`")),
                "{id}: {}",
                e.message
            );
            assert_eq!(out.stdout, FEEDBACK, "{id}");
        }
    }

    #[test]
    fn error_texts_follow_litellm_rules() {
        // the text rules of `exception_type` come before the status
        let env = env_of(&[&KEYS, &REGION]);
        let cases = [
            (400, "{\"message\": \"Malformed input request: x\"}", "BadRequestError", 400,
             "litellm.BadRequestError: BedrockException - {\"message\": \"Malformed input request: x\"}"),
            (400, "ThrottlingException: slow down", "RateLimitError", 429,
             "litellm.RateLimitError: BedrockException: Rate Limit Error - ThrottlingException: slow down"),
            (500, "Request timed out", "Timeout", 408,
             "litellm.Timeout: APITimeoutError - Request timed out. Error_str: Request timed out"),
            (401, "no", "AuthenticationError", 401, "litellm.AuthenticationError: BedrockException - no"),
            (422, "no", "BadRequestError", 422, "litellm.BadRequestError: BedrockException - no"),
            (504, "gateway", "Timeout", 504, "litellm.Timeout: BedrockException - gateway"),
            (409, "conflict", "BadRequestError", 409, "litellm.BadRequestError: BedrockException - conflict"),
            (304, "", "APIConnectionError", 500, "litellm.APIConnectionError: BedrockException - "),
        ];
        for (status, body, class, status_code, message) in cases {
            let out = call(&env, reply(status, body), SONNET_4_US);
            let e = out.error();
            assert_eq!(
                (e.class_name(), e.status_code, e.message.as_str()),
                (class, Some(status_code), message),
                "{status} {body}"
            );
        }
    }
}
