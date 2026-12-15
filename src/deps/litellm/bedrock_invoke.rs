//! The InvokeModel families of provider "bedrock" in the `litellm` facade: body, prompt string,
//! answer, token counts.
//!
//! What litellm 1.100.4 does for `completion(model="bedrock/<id>", ..)` when the id goes to
//! `POST /model/<id>/invoke`, read from `llms/bedrock/chat/invoke_transformations/` (the family, the
//! bodies and the answers: `base_invoke_transformation.py` and one file per family),
//! `llms/bedrock/base_aws_llm.py` (`get_bedrock_invoke_provider`, `get_bedrock_model_id`),
//! `litellm_core_utils/prompt_templates/factory.py` (the prompt strings) and
//! `litellm_core_utils/token_counter.py` (the count without the count headers). Probe p11 records
//! one call per family.
//!
//! Left out (the facade answers BadRequestError, no request): the families litellm has besides the
//! nine of `Family` (`deepseek_r1`, `qwen2`, `qwen3`, `openai`, `stability`, `moonshot`): each has a
//! body and an answer of its own, and their models go through Converse unless the id says `invoke/`.
//! Where litellm looks for a chat template on Hugging Face (a prompt-string id that none of the
//! bedrock templates fits), the facade asks nothing and uses litellm's fallback, `default_pt`: what
//! Python gives too, since no Hugging Face repository is named like a Bedrock id.

use serde_json::{Map, Value};

use super::{
    bedrock, messages_api, model_map, print_feedback, print_provider_list, Choice, ChoiceMessage,
    ErrorClass, HttpResponse, Io, LitellmError, Message, ModelResponse, PromptTokensDetails, Usage,
};
use crate::deps::tiktoken;
use crate::py::json::loads;
use crate::py::{fmt, text, urlparse};

/// One InvokeModel call, ready but for the endpoint and the signature.
pub(crate) struct InvokeCall {
    /// The id as it stands in the URL path between "/model/" and "/invoke".
    pub path_id: String,
    pub body: serde_json::Value,
    pub family: Family,
}

/// The InvokeModel families litellm knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Anthropic,
    Nova,
    AmazonTitan,
    CohereCommand,
    CohereCommandR,
    Ai21,
    Mistral,
    MetaLlama,
    TwelveLabs,
}

// ---- the family (`get_bedrock_invoke_provider`)

/// `BEDROCK_INVOKE_PROVIDERS_LITERAL` (`constants.py`), in its order: the substring search walks it.
const INVOKE_PROVIDERS: [&str; 15] = [
    "cohere",
    "anthropic",
    "mistral",
    "amazon",
    "meta",
    "llama",
    "ai21",
    "nova",
    "deepseek_r1",
    "qwen3",
    "qwen2",
    "twelvelabs",
    "openai",
    "stability",
    "moonshot",
];

/// `get_bedrock_invoke_provider(model)`: litellm's provider name of the id, None when it has none.
fn invoke_provider(model: &str) -> Option<&'static str> {
    let model = model.strip_prefix("invoke/").unwrap_or(model);
    // "nova" anywhere comes first: amazon.nova-* is not Titan
    if model.to_lowercase().contains("nova") {
        return Some("nova");
    }
    let known = |name: &str| INVOKE_PROVIDERS.iter().copied().find(|p| *p == name);
    // the text before the first "."
    if let Some(provider) = known(model.split('.').next().unwrap_or(model)) {
        return Some(provider);
    }
    // `_get_provider_from_model_path`: the first path segment
    if let Some(provider) = known(model.split('/').next().unwrap_or(model)) {
        return Some(provider);
    }
    INVOKE_PROVIDERS.iter().copied().find(|p| model.contains(p))
}

/// The family of a provider name; None for the families the facade leaves out. Cohere is Command R
/// when the id, as written after "bedrock/", starts with "cohere.command-r" (so an `invoke/` before it
/// gives the Command body: litellm tests `model.startswith`).
fn family_of(provider: &str, model: &str) -> Option<Family> {
    Some(match provider {
        "anthropic" => Family::Anthropic,
        "nova" => Family::Nova,
        "amazon" => Family::AmazonTitan,
        "cohere" if model.starts_with("cohere.command-r") => Family::CohereCommandR,
        "cohere" => Family::CohereCommand,
        "ai21" => Family::Ai21,
        "mistral" => Family::Mistral,
        "meta" | "llama" => Family::MetaLlama,
        "twelvelabs" => Family::TwelveLabs,
        _ => return None,
    })
}

// ---- the id in the URL (`get_bedrock_model_id`)

/// `strip_bedrock_routing_prefix`: each prefix removed in turn when the text starts with it.
fn strip_routing_prefix(model: &str) -> &str {
    let mut model = model;
    for prefix in [
        "bedrock/",
        "converse/",
        "invoke/",
        "openai/",
        "nova-2/",
        "nova/",
    ] {
        if model.starts_with(prefix) {
            model = model.split_once('/').map_or(model, |(_, rest)| rest);
        }
    }
    model
}

/// The id between "/model/" and "/invoke": routing prefixes removed, an ARN percent-encoded, a ":"
/// of a plain id left as it is.
fn path_id(model: &str, provider: Option<&str>) -> String {
    let id = strip_routing_prefix(model);
    if id.starts_with("arn:") {
        return urlparse::quote(id, "");
    }
    let id = id.replacen("invoke/", "", 1);
    // `_get_model_id_from_model_with_spec`: the spec name removed, the rest encoded
    let with_spec = |spec: &str| urlparse::quote(&id.replace(&format!("{spec}/"), ""), "");
    match provider {
        Some(
            spec @ ("llama" | "deepseek_r1" | "openai" | "qwen2" | "qwen3" | "stability"
            | "moonshot"),
        ) if id.contains(&format!("{spec}/")) => with_spec(spec),
        _ if id.contains("nova-2/") => with_spec("nova-2"),
        _ if id.contains("nova/") => with_spec("nova"),
        _ => id,
    }
}

// ---- the prompt strings (`litellm_core_utils/prompt_templates/factory.py`)

/// `custom_prompt(role_dict, messages, initial_prompt_value, final_prompt_value, bos_token,
/// eos_token)`: a role's (pre, post) text around each content; a bos token again before a system or
/// human message that follows an assistant one.
fn custom_prompt(
    roles: &[(&str, &str, &str)],
    messages: &[Message],
    initial: &str,
    bos_token: &str,
    eos_token: &str,
) -> String {
    let mut prompt = format!("{bos_token}{initial}");
    let mut bos_open = true;
    for message in messages {
        let role = message.role.as_str();
        if (role == "system" || role == "human") && !bos_open {
            prompt.push_str(bos_token);
            bos_open = true;
        }
        let (pre, post) = roles
            .iter()
            .find(|(name, _, _)| *name == role)
            .map_or(("", ""), |(_, pre, post)| (*pre, *post));
        prompt.push_str(pre);
        prompt.push_str(&message.content);
        prompt.push_str(post);
        if role == "assistant" {
            prompt.push_str(eos_token);
            bos_open = false;
        }
    }
    prompt
}

/// `llama_2_chat_pt`.
fn llama_2_chat_pt(messages: &[Message]) -> String {
    custom_prompt(
        &[
            ("system", "[INST] <<SYS>>\n", "\n<</SYS>>\n [/INST]\n"),
            ("user", "[INST] ", " [/INST]\n"),
            ("assistant", "", "\n"),
        ],
        messages,
        "",
        "<s>",
        "</s>",
    )
}

/// `mistral_instruct_pt`.
fn mistral_instruct_pt(messages: &[Message]) -> String {
    custom_prompt(
        &[
            ("system", "[INST] \n", " [/INST]\n"),
            ("user", "[INST] ", " [/INST]\n"),
            ("assistant", " ", "</s> "),
        ],
        messages,
        "<s>",
        "",
        "",
    )
}

/// The chat template of `meta-llama/Meta-Llama-3-8B-Instruct` that litellm carries
/// (`known_tokenizer_config` in `constants.py`), rendered: each message as a header block with its
/// content trimmed, the bos token before the first, an open assistant header at the end.
fn llama_3_instruct_pt(messages: &[Message]) -> String {
    let mut prompt = String::new();
    for (index, message) in messages.iter().enumerate() {
        if index == 0 {
            prompt.push_str("<|begin_of_text|>");
        }
        prompt.push_str("<|start_header_id|>");
        prompt.push_str(&message.role);
        prompt.push_str("<|end_header_id|>\n\n");
        prompt.push_str(text::strip(&message.content));
        prompt.push_str("<|eot_id|>");
    }
    prompt.push_str("<|start_header_id|>assistant<|end_header_id|>\n\n");
    prompt
}

/// `amazon_titan_pt` and `anthropic_pt`: the same walk with other words for the two sides.
fn human_ai_pt(human: &str, ai: &str, messages: &[Message]) -> String {
    let mut prompt = String::new();
    for (index, message) in messages.iter().enumerate() {
        match message.role.as_str() {
            "user" => prompt.push_str(&format!("{human}{}", message.content)),
            "system" => prompt.push_str(&format!("{human}<admin>{}</admin>", message.content)),
            _ => prompt.push_str(&format!("{ai}{}", message.content)),
        }
        // the prompt always starts with the human words
        if index == 0 && message.role == "assistant" {
            prompt = format!("{human}{prompt}");
        }
    }
    if messages.last().is_some_and(|m| m.role != "assistant") {
        prompt.push_str(ai);
    }
    prompt
}

/// `claude_2_1_pt`: the system text bare, a blank human turn between a system and an assistant one.
fn claude_2_1_pt(messages: &[Message]) -> String {
    const HUMAN: &str = "\n\nHuman: ";
    const AI: &str = "\n\nAssistant: ";
    let mut prompt = String::new();
    for (index, message) in messages.iter().enumerate() {
        match message.role.as_str() {
            "user" => prompt.push_str(&format!("{HUMAN}{}", message.content)),
            "system" => prompt.push_str(&message.content),
            "assistant" => {
                if index > 0 && messages[index - 1].role == "system" {
                    prompt.push_str(HUMAN);
                }
                prompt.push_str(&format!("{AI}{}", message.content));
            }
            _ => {}
        }
    }
    if messages.last().is_some_and(|m| m.role != "assistant") {
        prompt.push_str(AI);
    }
    prompt
}

/// `default_pt`: the contents joined by a space.
fn default_pt(messages: &[Message]) -> String {
    messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `prompt_factory(model, messages, custom_llm_provider="bedrock")`: the template by the id (lower
/// case). Where litellm would fetch a template from Hugging Face by the id, its fallback.
fn bedrock_prompt(model: &str, messages: &[Message]) -> String {
    let model = model.to_lowercase();
    let has = |needle: &str| model.contains(needle);
    if has("amazon.titan-text") {
        human_ai_pt("\n\nUser: ", "\n\nBot: ", messages)
    } else if has("anthropic.") {
        if has("claude-2.1") || has("claude-v2:1") {
            claude_2_1_pt(messages)
        } else {
            human_ai_pt("\n\nHuman: ", "\n\nAssistant: ", messages)
        }
    } else if has("mistral.") {
        mistral_instruct_pt(messages)
    } else if has("llama2") && has("chat") {
        llama_2_chat_pt(messages)
    } else if (has("llama3") || has("llama4")) && has("instruct") {
        llama_3_instruct_pt(messages)
    } else if (has("meta-llama/llama-2") && has("chat"))
        || ((has("codellama/codellama") || has("togethercomputer/codellama")) && has("instruct"))
        || (has("togethercomputer/llama-2") && (has("instruct") || has("chat")))
    {
        llama_2_chat_pt(messages)
    } else if (has("meta-llama/llama-3") || has("meta-llama-3")) && has("instruct") {
        llama_3_instruct_pt(messages)
    } else {
        default_pt(messages)
    }
}

/// `cohere_message_pt`: every non-empty content followed by a blank line, the end stripped.
fn cohere_prompt(messages: &[Message]) -> String {
    let mut prompt = String::new();
    for message in messages.iter().filter(|m| !m.content.is_empty()) {
        prompt.push_str(&message.content);
        prompt.push_str("\n\n");
    }
    text::rstrip(&prompt).to_string()
}

/// `AmazonTwelveLabsPegasusConfig._convert_messages_to_prompt`: "role: content" lines, stripped.
fn twelvelabs_prompt(messages: &[Message]) -> String {
    let lines: Vec<String> = messages
        .iter()
        .map(|m| format!("{}: {}", m.role, m.content))
        .collect();
    text::strip(&lines.join("\n")).to_string()
}

/// An object with the keys in the order given.
fn object(entries: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

/// `AmazonInvokeConfig.transform_request` for a family: the body as litellm builds it, with the
/// family's own name for max_tokens.
fn request_body(family: Family, model: &str, messages: &[Message], max_tokens: u64) -> Value {
    let max = Value::from(max_tokens);
    match family {
        Family::Anthropic => messages_api::request_body(None, messages, max_tokens),
        Family::Nova => bedrock::converse_body(messages, max_tokens),
        Family::AmazonTitan => object(vec![
            ("inputText", Value::from(bedrock_prompt(model, messages))),
            ("textGenerationConfig", object(vec![("maxTokenCount", max)])),
        ]),
        Family::CohereCommandR => object(vec![
            ("message", Value::from(cohere_prompt(messages))),
            ("max_tokens", max),
            ("chat_history", Value::Array(Vec::new())),
        ]),
        Family::CohereCommand => object(vec![
            ("prompt", Value::from(cohere_prompt(messages))),
            ("max_tokens", max),
        ]),
        Family::Ai21 => object(vec![
            (
                "prompt",
                Value::from(
                    messages
                        .iter()
                        .map(|m| m.content.as_str())
                        .collect::<String>(),
                ),
            ),
            ("maxTokens", max),
        ]),
        Family::Mistral => object(vec![
            ("prompt", Value::from(bedrock_prompt(model, messages))),
            ("max_tokens", max),
        ]),
        Family::MetaLlama => object(vec![
            ("prompt", Value::from(bedrock_prompt(model, messages))),
            ("max_gen_len", max),
        ]),
        Family::TwelveLabs => object(vec![
            ("inputPrompt", Value::from(twelvelabs_prompt(messages))),
            ("maxOutputTokens", max),
        ]),
    }
}

// ---- the call

/// Family, body and path id for `model_id` (as after "bedrock/", "invoke/" still on it). Err: the
/// NotFoundError of an unknown family, already printed for. Prints the "Provider List" block where
/// Python does (probe p11).
pub(crate) fn prepare(
    io: &Io<'_>,
    model_id: &str,
    messages: &[Message],
    max_tokens: u64,
) -> Result<InvokeCall, LitellmError> {
    let provider = invoke_provider(model_id);
    let path_id = path_id(model_id, provider);
    let Some(provider) = provider else {
        return Err(raise(
            io,
            model_id,
            Failure::Status(
                404,
                format!(
                    "Bedrock Invoke HTTPX: Unknown provider=None, model={model_id}. Try calling via \
                     converse route - `bedrock/converse/<model>`."
                ),
            ),
        ));
    };
    let Some(family) = family_of(provider, model_id) else {
        return Err(raise(
            io,
            model_id,
            Failure::Status(
                400,
                format!(
                    "The Bedrock InvokeModel family `{provider}` is not supported (model={model_id}). \
                     Call the model with `bedrock/converse/<model>`."
                ),
            ),
        ));
    };
    // the Claude request asks litellm's model map about the id, which prints the block when
    // `get_llm_provider` does not know the name (an `invoke/` or a region before the id)
    if family == Family::Anthropic && !model_map::knows_model(model_id) {
        print_provider_list(io);
    }
    Ok(InvokeCall {
        path_id,
        body: request_body(family, model_id, messages, max_tokens),
        family,
    })
}

/// Reads a status-200 InvokeModel answer by family, with the token-count headers or the fallback count.
pub(crate) fn read_answer(
    io: &Io<'_>,
    call: &InvokeCall,
    model_id: &str,
    messages: &[Message],
    response: &HttpResponse,
) -> Result<ModelResponse, LitellmError> {
    match call.family {
        // `AmazonAnthropicClaudeConfig.transform_response`: the Messages answer, its own `model`
        Family::Anthropic => messages_api::read_answer(io, "bedrock", model_id, &response.body),
        // `AmazonInvokeNovaConfig`: the Converse answer, `model` the id as written
        Family::Nova => bedrock::read_converse_answer(io, model_id, &response.body),
        Family::TwelveLabs => read_twelvelabs(model_id, messages, response)
            .map_err(|failure| raise(io, model_id, failure)),
        family => read_prompt_family(family, model_id, messages, response)
            .map_err(|failure| raise(io, model_id, failure)),
    }
}

// ---- failures and their mapping (`exception_type` for provider "bedrock")

/// A failure as litellm raises it in this file, before `exception_type` maps it.
enum Failure {
    /// `BedrockError(status_code, message)`.
    Status(u16, String),
    /// Any other exception (ValueError, AttributeError, ..): `str(e)`.
    Internal(String),
}

/// litellm's `exception_type` for these failures: the feedback block, the "Provider List" block when
/// `get_api_base` asks `get_llm_provider` about a name it does not know (probe p11, "a vendor litellm
/// does not know"), then the class by the text first and by the status after.
fn raise(io: &Io<'_>, model: &str, failure: Failure) -> LitellmError {
    print_feedback(io);
    if !model_map::knows_model(model) {
        print_provider_list(io);
    }
    let (status, text) = match &failure {
        Failure::Status(status, text) => (Some(*status), text.as_str()),
        Failure::Internal(text) => (None, text.as_str()),
    };
    let error = |class: ErrorClass, status_code: u16, message: String| {
        LitellmError::new(class, status_code, "bedrock", model, &message)
    };
    let has = |needle: &str| text.contains(needle);
    let status_or = |own: u16| status.unwrap_or(own);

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
            status_or(400),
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
            status_or(400),
            format!("BedrockException - {text}"),
        );
    }
    if has("A conversation must start with a user message.") {
        return error(
            ErrorClass::BadRequestError,
            status_or(400),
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
            status_or(401),
            format!("BedrockException Invalid Authentication - {text}"),
        );
    }
    if has("AccessDeniedException") {
        if status.is_none() {
            // PermissionDeniedError(response=None) fails to build; litellm answers with the original
            // exception, unmapped
            return LitellmError::new(ErrorClass::APIConnectionError, 500, "", "", text);
        }
        return error(
            ErrorClass::PermissionDeniedError,
            status_or(403),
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
    match status {
        // the statuses this file raises: 400, 404, 422, and the 2xx of the answer
        Some(400 | 422) => error(ErrorClass::BadRequestError, status_or(400), message),
        Some(404) => error(ErrorClass::NotFoundError, 404, message),
        // a BedrockError carries a request: APIConnectionError with the provider's frame
        Some(_) => error(ErrorClass::APIConnectionError, 500, message),
        // `f"{original_exception}\n{traceback}"`: the facade keeps the text before the traceback
        None => error(ErrorClass::APIConnectionError, 500, text.to_string()),
    }
}

// ---- Python's operations on the decoded answer; Err is the `str(e)` of what Python raises

/// `type(v).__name__`.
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

/// Python's truth value.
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

/// `key in value`.
fn contains(value: &Value, key: &str) -> Result<bool, String> {
    match value {
        Value::Object(map) => Ok(map.contains_key(key)),
        Value::Array(items) => Ok(items.iter().any(|item| item.as_str() == Some(key))),
        Value::String(s) => Ok(s.contains(key)),
        other => Err(format!(
            "argument of type '{}' is not iterable",
            type_name(other)
        )),
    }
}

/// `value[key]`.
fn item(value: &Value, key: &str) -> Result<Value, String> {
    match value {
        Value::Object(map) => map.get(key).cloned().ok_or_else(|| fmt::repr_str(key)),
        Value::Array(_) => Err("list indices must be integers or slices, not str".to_string()),
        Value::String(_) => Err("string indices must be integers, not 'str'".to_string()),
        other => Err(format!(
            "'{}' object is not subscriptable",
            type_name(other)
        )),
    }
}

/// `value[0]`.
fn first(value: &Value) -> Result<Value, String> {
    match value {
        Value::Array(items) => items
            .first()
            .cloned()
            .ok_or_else(|| "list index out of range".to_string()),
        Value::String(s) => s
            .chars()
            .next()
            .map(|c| Value::from(c.to_string()))
            .ok_or_else(|| "string index out of range".to_string()),
        // a dict has no key 0: JSON keys are strings
        Value::Object(_) => Err("0".to_string()),
        other => Err(format!(
            "'{}' object is not subscriptable",
            type_name(other)
        )),
    }
}

/// `value.get(key)` (None for a missing key).
fn get(value: &Value, key: &str) -> Result<Value, String> {
    match value {
        Value::Object(map) => Ok(map.get(key).cloned().unwrap_or(Value::Null)),
        other => Err(format!(
            "'{}' object has no attribute 'get'",
            type_name(other)
        )),
    }
}

/// `map_finish_reason(value)` (`litellm_core_utils/core_helpers.py`): litellm's word, "stop" for one
/// it has no entry for. Err: the TypeError of a value that cannot be a dict key.
fn map_finish_reason(value: &Value) -> Result<String, String> {
    let word = match value {
        Value::String(s) => s.as_str(),
        Value::Array(_) | Value::Object(_) => {
            return Err(format!("unhashable type: '{}'", type_name(value)))
        }
        _ => return Ok("stop".to_string()),
    };
    let mapped = match word {
        "stop_sequence"
        | "end_turn"
        | "COMPLETE"
        | "ERROR"
        | "eos_token"
        | "eos"
        | "STOP"
        | "FINISH_REASON_UNSPECIFIED"
        | "MALFORMED_FUNCTION_CALL"
        | "TOO_MANY_TOOL_CALLS"
        | "MALFORMED_RESPONSE"
        | "network_error"
        | "stop"
        | "error" => "stop",
        "max_tokens" | "compaction" | "MAX_TOKENS" | "length" => "length",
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

/// A JSON value put on `choices[0].finish_reason` as it is (Mistral): None for null.
fn raw_finish_reason(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        other => Some(fmt::str_value(other)),
    }
}

// ---- the answers of the prompt-string families (`AmazonInvokeConfig.transform_response`)

/// The output text and the finish reason litellm takes from the answer of a family; the finish
/// reason stays "stop" unless the family sets one.
fn extract(family: Family, answer: &Value) -> Result<(Value, Option<String>), String> {
    let stop = Some("stop".to_string());
    match family {
        Family::CohereCommand | Family::CohereCommandR => {
            if contains(answer, "text")? {
                Ok((item(answer, "text")?, stop))
            } else if contains(answer, "generations")? {
                let generation = first(&item(answer, "generations")?)?;
                let text = item(&generation, "text")?;
                let reason = map_finish_reason(&item(&generation, "finish_reason")?)?;
                Ok((text, Some(reason)))
            } else {
                Ok((Value::Null, stop))
            }
        }
        Family::Ai21 => {
            let completion = first(&get(answer, "completions")?)?;
            Ok((get(&get(&completion, "data")?, "text")?, stop))
        }
        Family::MetaLlama => Ok((item(answer, "generation")?, stop)),
        // `AmazonMistralConfig.get_outputText`: the finish reason as the answer writes it
        Family::Mistral => {
            if contains(answer, "choices")? {
                let choice = first(&item(answer, "choices")?)?;
                let text = item(&item(&choice, "message")?, "content")?;
                Ok((text, raw_finish_reason(&item(&choice, "finish_reason")?)))
            } else if contains(answer, "outputs")? {
                let output = first(&item(answer, "outputs")?)?;
                let text = item(&output, "text")?;
                Ok((text, raw_finish_reason(&item(&output, "stop_reason")?)))
            } else {
                Err("Unexpected mistral completion response".to_string())
            }
        }
        // Titan, and the `else` of litellm
        _ => {
            let result = first(&get(answer, "results")?)?;
            Ok((get(&result, "outputText")?, stop))
        }
    }
}

/// The content litellm sets from the output text: a non-empty value, else the BedrockError of
/// "Error parsing received text" with the status of the answer.
fn output_content(output: &Value, status: u16) -> Result<String, Failure> {
    let fail = |error: &str| {
        Failure::Status(
            status,
            format!(
                "Error parsing received text={}.\nError-{error}",
                fmt::str_value(output)
            ),
        )
    };
    match output {
        Value::String(s) if !s.is_empty() => Ok(s.clone()),
        Value::Array(items) if !items.is_empty() => Ok(fmt::str_value(output)),
        Value::Object(map) if !map.is_empty() => Ok(fmt::str_value(output)),
        Value::Bool(_) | Value::Number(_) => Err(fail(&format!(
            "object of type '{}' has no len()",
            type_name(output)
        ))),
        // None, "", [] and {}: `raise Exception()`, whose text is empty
        _ => Err(fail("")),
    }
}

/// The answer of Titan, Cohere, AI21, Mistral and Llama.
fn read_prompt_family(
    family: Family,
    model: &str,
    messages: &[Message],
    response: &HttpResponse,
) -> Result<ModelResponse, Failure> {
    let raw = response.text();
    let answer = loads(&raw).map_err(|_| Failure::Status(response.status, raw.clone()))?;
    let (output, finish_reason) = extract(family, &answer).map_err(|error| {
        Failure::Status(
            422,
            format!("Error processing={raw}, Received error={error}"),
        )
    })?;
    let content = output_content(&output, response.status)?;
    finish(model, messages, response, content, finish_reason)
}

/// `AmazonTwelveLabsPegasusConfig.transform_response`.
fn read_twelvelabs(
    model: &str,
    messages: &[Message],
    response: &HttpResponse,
) -> Result<ModelResponse, Failure> {
    let raw = response.text();
    let answer = loads(&raw).map_err(|error| {
        Failure::Status(
            response.status,
            format!("Error parsing response: {raw}, error: {error}"),
        )
    })?;
    // `completion_response.get(..)`: an AttributeError for an answer that is no object
    let Value::Object(map) = &answer else {
        return Err(Failure::Internal(
            get(&answer, "message").err().unwrap_or_default(),
        ));
    };
    let message = map
        .get("message")
        .cloned()
        .unwrap_or_else(|| Value::from(""));
    let reason = map
        .get("finishReason")
        .cloned()
        .unwrap_or_else(|| Value::from("stop"));
    let finish_reason = map_finish_reason(&reason).map_err(Failure::Internal)?;
    if !truthy(&message) {
        return Err(Failure::Status(
            response.status,
            format!(
                "Error setting response content: Unable to set message content. Response: {}",
                fmt::repr_value(&answer)
            ),
        ));
    }
    let content = fmt::str_value(&message);
    finish(model, messages, response, content, Some(finish_reason))
}

// ---- usage

/// Python's `int(text)` for a header value: blanks around it, a sign, digits with single "_" between
/// them. Err: the ValueError's text.
fn py_int(value: &str) -> Result<u64, String> {
    let invalid = || {
        format!(
            "invalid literal for int() with base 10: {}",
            fmt::repr_str(value)
        )
    };
    let stripped = text::strip(value);
    let (negative, digits) = match stripped.as_bytes().first() {
        Some(b'-') => (true, &stripped[1..]),
        Some(b'+') => (false, &stripped[1..]),
        _ => (false, stripped),
    };
    let well_formed = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
    if !well_formed {
        return Err(invalid());
    }
    let number: String = digits.chars().filter(|c| *c != '_').collect();
    // a count below zero has no `u64`: it is read as 0 (Bedrock never sends one); a number past
    // `u64::MAX` is kept at the largest
    if negative {
        return Ok(0);
    }
    Ok(number.parse::<u64>().unwrap_or(u64::MAX))
}

/// The number of tokens of a text with cl100k_base; Err: the facade's ValueError text.
fn count(text: &str) -> Result<u64, Failure> {
    tiktoken::count_tokens(text)
        .map(|n| n as u64)
        .map_err(|error| Failure::Internal(error.message()))
}

/// `token_counter(messages=messages)`: 3 per message and the tokens of its role and content, 3 for
/// the reply.
fn count_messages(messages: &[Message]) -> Result<u64, Failure> {
    let mut total = 0;
    for message in messages {
        total += 3 + count(&message.role)? + count(&message.content)?;
    }
    Ok(total + 3)
}

/// One header's count, or the fallback count when it is not there or empty.
fn header_count(
    response: &HttpResponse,
    name: &str,
    fallback: impl FnOnce() -> Result<u64, Failure>,
) -> Result<u64, Failure> {
    match response.header(name).filter(|value| !value.is_empty()) {
        Some(value) => py_int(value).map_err(Failure::Internal),
        None => fallback(),
    }
}

/// The end of litellm's transform: usage from the count headers (Bedrock sends them) or counted with
/// cl100k_base, `model` the id as written after "bedrock/", no cache count.
fn finish(
    model: &str,
    messages: &[Message],
    response: &HttpResponse,
    content: String,
    finish_reason: Option<String>,
) -> Result<ModelResponse, Failure> {
    let prompt_tokens = header_count(response, "x-amzn-bedrock-input-token-count", || {
        count_messages(messages)
    })?;
    let completion_tokens = header_count(response, "x-amzn-bedrock-output-token-count", || {
        count(&content)
    })?;
    Ok(ModelResponse {
        model: Some(model.to_string()),
        choices: vec![Choice {
            finish_reason,
            message: ChoiceMessage {
                content: Some(content),
            },
        }],
        usage: Some(Usage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
            prompt_tokens_details: Some(PromptTokensDetails {
                cached_tokens: None,
            }),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::litellm::{
        HttpRequest, SendError, StaticCredentials, Transport, DEFAULT_TIMEOUT_SECONDS,
    };
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const FEEDBACK: &str = "\n\x1b[1;31mGive Feedback / Get Help: https://github.com/BerriAI/litellm/issues/new\x1b[0m\nLiteLLM.Info: If you need to debug this error, use `litellm._turn_on_debug()'.\n\n";
    const PROVIDER_LIST: &str =
        "\n\x1b[1;31mProvider List: https://docs.litellm.ai/docs/providers\x1b[0m\n\n";
    /// The variables of every p11 case: static keys and the region llm_services sets.
    const ENV: [(&str, &str); 4] = [
        ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        ),
        ("AWS_DEFAULT_REGION", "us-east-1"),
        ("AWS_REGION_NAME", "us-east-1"),
    ];
    const ENDPOINT: &str = "https://bedrock-runtime.us-east-1.amazonaws.com/model/";
    const SYSTEM: &str = "You are a helpful assistant.";
    const PROMPT: &str = "Group these components.";
    /// `json.dumps(MESSAGE)` of p11: the Claude answer.
    const MESSAGE: &str = r#"{"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-3-5-sonnet-20241022", "content": [{"type": "text", "text": "hello"}], "stop_reason": "end_turn", "stop_sequence": null, "usage": {"input_tokens": 100, "output_tokens": 20, "cache_creation_input_tokens": 3000, "cache_read_input_tokens": 5000}}"#;
    const TITAN: &str = r#"{"inputTextTokenCount": 11, "results": [{"tokenCount": 2, "outputText": "hello", "completionReason": "FINISH"}]}"#;
    const COUNTS: [(&str, &str); 2] = [
        ("x-amzn-bedrock-input-token-count", "11"),
        ("x-amzn-bedrock-output-token-count", "2"),
    ];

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

    /// `reply(body, status, headers)` of the probes: content-type JSON and the headers given.
    fn reply(status: u16, body: &str, headers: &[(&str, &str)]) -> Result<HttpResponse, SendError> {
        let mut all = vec![("content-type".to_string(), "application/json".to_string())];
        all.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        Ok(HttpResponse {
            status,
            headers: all,
            body: body.as_bytes().to_vec(),
        })
    }

    /// What one call gave.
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

        fn url(&self) -> &str {
            &self.request().url
        }

        fn body(&self) -> String {
            String::from_utf8(self.request().body.clone()).expect("a UTF-8 body")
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

        /// (content, finish_reason, model, prompt, completion, total, cached).
        #[allow(clippy::type_complexity)]
        fn view(
            &self,
        ) -> (
            Option<&str>,
            Option<&str>,
            Option<&str>,
            u64,
            u64,
            u64,
            Option<u64>,
        ) {
            let answer = self.answer();
            assert_eq!(answer.choices.len(), 1);
            let choice = &answer.choices[0];
            let usage = answer.usage.as_ref().expect("usage");
            let details = usage
                .prompt_tokens_details
                .as_ref()
                .expect("prompt_tokens_details");
            (
                choice.message.content.as_deref(),
                choice.finish_reason.as_deref(),
                answer.model.as_deref(),
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens,
                details.cached_tokens,
            )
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

    /// One `completion("bedrock/<model_id>", ..)` of p11 (max_tokens 32768) through `bedrock::complete`.
    fn call(
        model_id: &str,
        system: Option<&str>,
        prompt: &str,
        answer: Result<HttpResponse, SendError>,
    ) -> Outcome {
        let vars: HashMap<String, String> = ENV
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
        let source = StaticCredentials(None);
        let io = Io {
            env: &lookup,
            now: &probe_clock,
            credentials: &source,
            transport: &transport,
            stdout: &stdout,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
        };
        let result = bedrock::complete(&io, model_id, &messages(prompt, system), 32768);
        Outcome {
            result,
            requests: transport
                .seen
                .into_inner()
                .unwrap_or_else(|e| e.into_inner()),
            stdout: printed.into_inner(),
        }
    }

    /// The usual p11 case: the system prompt and "Group these components.".
    fn case(model_id: &str, body: &str, headers: &[(&str, &str)]) -> Outcome {
        call(model_id, Some(SYSTEM), PROMPT, reply(200, body, headers))
    }

    #[test]
    fn p11_claude_body_url_and_answer() {
        let with_system = r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "Group these components."}]}], "max_tokens": 32768, "system": [{"type": "text", "text": "You are a helpful assistant."}], "anthropic_version": "bedrock-2023-05-31"}"#;
        let without_system = r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "Group these components."}]}], "max_tokens": 32768, "anthropic_version": "bedrock-2023-05-31"}"#;
        let empty_prompt = r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "[System: Empty message content sanitised to satisfy protocol]"}]}], "max_tokens": 32768, "anthropic_version": "bedrock-2023-05-31"}"#;
        let answer = (
            Some("hello"),
            Some("stop"),
            Some("claude-3-5-sonnet-20241022"),
            8100,
            20,
            8120,
            Some(5000),
        );
        // (case, model id, system, prompt, body, URL id, stdout)
        let cases = [
            (
                "Claude id not in the model map",
                "anthropic.claude-not-in-the-map-v1:0",
                Some(SYSTEM),
                PROMPT,
                with_system,
                "anthropic.claude-not-in-the-map-v1:0",
                "",
            ),
            (
                "cross-region",
                "us.anthropic.claude-not-in-the-map-v1:0",
                Some(SYSTEM),
                PROMPT,
                with_system,
                "us.anthropic.claude-not-in-the-map-v1:0",
                "",
            ),
            (
                "no system prompt",
                "anthropic.claude-not-in-the-map-v1:0",
                None,
                PROMPT,
                without_system,
                "anthropic.claude-not-in-the-map-v1:0",
                "",
            ),
            (
                "empty prompt",
                "anthropic.claude-not-in-the-map-v1:0",
                None,
                "",
                empty_prompt,
                "anthropic.claude-not-in-the-map-v1:0",
                "",
            ),
            (
                "invoke/ before a known Claude id",
                "invoke/anthropic.claude-3-5-sonnet-20241022-v2:0",
                Some(SYSTEM),
                PROMPT,
                with_system,
                "anthropic.claude-3-5-sonnet-20241022-v2:0",
                PROVIDER_LIST,
            ),
            // scratch runs of the probe harness on litellm 1.100.4
            (
                "invoke/ before an id the map does not know",
                "invoke/anthropic.claude-not-in-the-map-v1:0",
                Some(SYSTEM),
                PROMPT,
                with_system,
                "anthropic.claude-not-in-the-map-v1:0",
                PROVIDER_LIST,
            ),
            (
                "a region before the id",
                "us-west-2/anthropic.claude-not-in-the-map-v1:0",
                Some(SYSTEM),
                PROMPT,
                with_system,
                "us-west-2/anthropic.claude-not-in-the-map-v1:0",
                PROVIDER_LIST,
            ),
        ];
        for (name, model_id, system, prompt, body, url_id, stdout) in cases {
            let out = call(model_id, system, prompt, reply(200, MESSAGE, &[]));
            assert_eq!(out.url(), format!("{ENDPOINT}{url_id}/invoke"), "{name}");
            assert_eq!(out.body(), body, "{name}");
            assert_eq!(out.view(), answer, "{name}");
            assert_eq!(out.stdout, stdout, "{name}");
            let request = out.request();
            let header = |n: &str| {
                request
                    .headers
                    .iter()
                    .find(|(k, _)| k == n)
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(header("content-type"), Some("application/json"), "{name}");
            assert!(
                header("authorization").is_some_and(|v| v.starts_with("AWS4-HMAC-SHA256 ")),
                "{name}"
            );
        }
    }

    #[test]
    fn p11_nova_uses_the_converse_shapes() {
        let answer = r#"{"output": {"message": {"role": "assistant", "content": [{"text": "hello"}]}}, "stopReason": "end_turn", "usage": {"inputTokens": 11, "outputTokens": 2, "totalTokens": 13}}"#;
        let out = case("invoke/amazon.nova-pro-v1:0", answer, &[]);
        assert_eq!(out.url(), format!("{ENDPOINT}amazon.nova-pro-v1:0/invoke"));
        assert_eq!(
            out.body(),
            r#"{"messages": [{"role": "user", "content": [{"text": "Group these components."}]}], "inferenceConfig": {"maxTokens": 32768}, "system": [{"text": "You are a helpful assistant."}]}"#
        );
        assert_eq!(
            out.view(),
            (
                Some("hello"),
                Some("stop"),
                Some("invoke/amazon.nova-pro-v1:0"),
                11,
                2,
                13,
                Some(0)
            )
        );
        assert_eq!(out.stdout, "");
    }

    #[test]
    fn p11_prompt_string_families() {
        // (case, model id, system, answer, body, content, finish_reason)
        let cases = [
            (
                "Titan Text",
                "amazon.titan-text-express-v1",
                Some(SYSTEM),
                TITAN,
                r#"{"inputText": "\n\nUser: <admin>You are a helpful assistant.</admin>\n\nUser: Group these components.\n\nBot: ", "textGenerationConfig": {"maxTokenCount": 32768}}"#,
                "hello",
                "stop",
            ),
            (
                "Cohere Command R",
                "cohere.command-r-v1:0",
                Some(SYSTEM),
                r#"{"text": "hello", "finish_reason": "COMPLETE"}"#,
                r#"{"message": "You are a helpful assistant.\n\nGroup these components.", "max_tokens": 32768, "chat_history": []}"#,
                "hello",
                "stop",
            ),
            (
                "Cohere Command (text)",
                "cohere.command-text-v14",
                Some(SYSTEM),
                r#"{"generations": [{"text": "hello", "finish_reason": "COMPLETE"}]}"#,
                r#"{"prompt": "You are a helpful assistant.\n\nGroup these components.", "max_tokens": 32768}"#,
                "hello",
                "stop",
            ),
            (
                "AI21 Jurassic-2",
                "ai21.j2-mid-v1",
                Some(SYSTEM),
                r#"{"completions": [{"data": {"text": "hello"}, "finishReason": {"reason": "endoftext"}}]}"#,
                r#"{"prompt": "You are a helpful assistant.Group these components.", "maxTokens": 32768}"#,
                "hello",
                "stop",
            ),
            (
                "Mistral instruct",
                "mistral.mistral-7b-instruct-v0:2",
                Some(SYSTEM),
                r#"{"outputs": [{"text": "hello", "stop_reason": "stop"}]}"#,
                r#"{"prompt": "<s>[INST] \nYou are a helpful assistant. [/INST]\n[INST] Group these components. [/INST]\n", "max_tokens": 32768}"#,
                "hello",
                "stop",
            ),
            (
                "Mistral instruct, cut at max_tokens",
                "mistral.mistral-7b-instruct-v0:2",
                Some(SYSTEM),
                r#"{"outputs": [{"text": "hel", "stop_reason": "length"}]}"#,
                r#"{"prompt": "<s>[INST] \nYou are a helpful assistant. [/INST]\n[INST] Group these components. [/INST]\n", "max_tokens": 32768}"#,
                "hel",
                "length",
            ),
            (
                "Llama 2 chat",
                "meta.llama2-13b-chat-v1",
                Some(SYSTEM),
                r#"{"generation": "hello", "prompt_token_count": 11, "generation_token_count": 2, "stop_reason": "stop"}"#,
                r#"{"prompt": "<s>[INST] <<SYS>>\nYou are a helpful assistant.\n<</SYS>>\n [/INST]\n[INST] Group these components. [/INST]\n", "max_gen_len": 32768}"#,
                "hello",
                "stop",
            ),
            (
                "Llama 2 chat, no system prompt",
                "meta.llama2-13b-chat-v1",
                None,
                r#"{"generation": "hello", "prompt_token_count": 11, "generation_token_count": 2, "stop_reason": "length"}"#,
                r#"{"prompt": "<s>[INST] Group these components. [/INST]\n", "max_gen_len": 32768}"#,
                "hello",
                "stop",
            ),
            (
                "TwelveLabs Pegasus",
                "twelvelabs.pegasus-1-2-v1:0",
                Some(SYSTEM),
                r#"{"message": "hello", "finishReason": "stop"}"#,
                r#"{"inputPrompt": "system: You are a helpful assistant.\nuser: Group these components.", "maxOutputTokens": 32768}"#,
                "hello",
                "stop",
            ),
        ];
        for (name, model_id, system, answer, body, content, finish) in cases {
            let out = call(model_id, system, PROMPT, reply(200, answer, &COUNTS));
            assert_eq!(out.url(), format!("{ENDPOINT}{model_id}/invoke"), "{name}");
            assert_eq!(out.body(), body, "{name}");
            assert_eq!(
                out.view(),
                (Some(content), Some(finish), Some(model_id), 11, 2, 13, None),
                "{name}"
            );
            assert_eq!(out.stdout, "", "{name}");
        }
    }

    #[test]
    fn p11_unknown_family_is_not_found() {
        let not_found = |id: &str| {
            format!(
                "litellm.NotFoundError: BedrockException - Bedrock Invoke HTTPX: Unknown provider=None, \
                 model={id}. Try calling via converse route - `bedrock/converse/<model>`."
            )
        };
        for id in [
            "newvendor.model-v1:0",
            "arn:aws:bedrock:us-east-1:123456789012:provisioned-model/abc123",
            // a scratch run of the probe harness: the id in the text keeps its "invoke/"
            "invoke/newvendor.model-v1:0",
        ] {
            let out = case(id, MESSAGE, &[]);
            assert!(out.requests.is_empty(), "{id}: no request");
            let error = out.error();
            assert_eq!(error.class, ErrorClass::NotFoundError, "{id}");
            assert_eq!(error.class_name(), "NotFoundError", "{id}");
            assert_eq!(error.status_code, Some(404), "{id}");
            assert_eq!(error.message, not_found(id), "{id}");
            assert_eq!(error.to_string(), not_found(id), "{id}");
            assert_eq!(error.llm_provider, "bedrock", "{id}");
            assert_eq!(error.model, id, "{id}");
            assert_eq!(out.stdout, format!("{FEEDBACK}{PROVIDER_LIST}"), "{id}");
        }
    }

    #[test]
    fn p11_token_counts_without_headers() {
        // prompt: 3 + "system" 1 + the system prompt 6 + 3 + "user" 1 + the prompt 4 + 3 = 21
        let out = case("amazon.titan-text-express-v1", TITAN, &[]);
        assert_eq!(
            out.view(),
            (
                Some("hello"),
                Some("stop"),
                Some("amazon.titan-text-express-v1"),
                21,
                1,
                22,
                None
            )
        );
        let out = case(
            "mistral.mistral-7b-instruct-v0:2",
            r#"{"outputs": [{"text": "Tiếng Việt 日本 hello world", "stop_reason": "stop"}]}"#,
            &[],
        );
        assert_eq!(
            out.view(),
            (
                Some("Tiếng Việt 日本 hello world"),
                Some("stop"),
                Some("mistral.mistral-7b-instruct-v0:2"),
                21,
                10,
                31,
                None
            )
        );
        // one header alone: the other count is made
        let out = case(
            "amazon.titan-text-express-v1",
            TITAN,
            &[("x-amzn-bedrock-output-token-count", "7")],
        );
        assert_eq!(out.view().3..=out.view().5, 21..=28);
    }

    #[test]
    fn p10_invoke_route_errors() {
        let id = "anthropic.claude-not-in-the-map-v1:0";
        let headers =
            |kind: &str| format!("{kind}:http://internal.amazon.com/coral/com.amazon.bedrock/");
        let validation = headers("ValidationException");
        let throttling = headers("ThrottlingException");
        // (case, answer, class, status_code, message)
        let cases = [
            ("invoke route: 400 ValidationException",
             reply(400, r#"{"message": "The provided model identifier is invalid."}"#, &[("x-amzn-errortype", validation.as_str())]),
             ErrorClass::BadRequestError, 400,
             r#"litellm.BadRequestError: BedrockException - {"message": "The provided model identifier is invalid."}"#),
            ("invoke route: 429 ThrottlingException",
             reply(429, r#"{"message": "Too many requests, please wait before trying again."}"#, &[("x-amzn-errortype", throttling.as_str())]),
             ErrorClass::RateLimitError, 429,
             r#"litellm.RateLimitError: BedrockException - {"message": "Too many requests, please wait before trying again."}"#),
            ("invoke route: read timeout",
             Err(SendError::Timeout("The read operation timed out".to_string())),
             ErrorClass::Timeout, 408,
             "litellm.Timeout: BedrockException: Timeout Error - litellm.Timeout: Connection timed out after 600.0 seconds."),
        ];
        for (name, answer, class, status_code, message) in cases {
            let out = call(id, None, "p", answer);
            assert_eq!(out.requests.len(), 1, "{name}: one request, no retry");
            assert_eq!(out.url(), format!("{ENDPOINT}{id}/invoke"), "{name}");
            let error = out.error();
            assert_eq!(error.class, class, "{name}");
            assert_eq!(error.status_code, Some(status_code), "{name}");
            assert_eq!(error.message, message, "{name}");
            assert_eq!(error.llm_provider, "bedrock", "{name}");
            assert_eq!(error.model, id, "{name}");
            assert_eq!(out.stdout, FEEDBACK, "{name}");
        }
    }

    /// Cases run on litellm 1.100.4 with the probes' harness (not in recorded.json).
    #[test]
    fn invoke_prefix_and_other_templates() {
        // (model id, prompt, answer, body, content, finish_reason, model)
        let cases = [
            (
                "invoke/amazon.titan-text-express-v1",
                PROMPT,
                TITAN,
                r#"{"inputText": "\n\nUser: <admin>You are a helpful assistant.</admin>\n\nUser: Group these components.\n\nBot: ", "textGenerationConfig": {"maxTokenCount": 32768}}"#,
                "hello",
                "stop",
                "invoke/amazon.titan-text-express-v1",
            ),
            // litellm tests `model.startswith("cohere.command-r")`: with invoke/ it is the Command body
            (
                "invoke/cohere.command-r-v1:0",
                PROMPT,
                r#"{"text": "hello"}"#,
                r#"{"prompt": "You are a helpful assistant.\n\nGroup these components.", "max_tokens": 32768}"#,
                "hello",
                "stop",
                "invoke/cohere.command-r-v1:0",
            ),
            (
                "cohere.command-text-v14",
                PROMPT,
                r#"{"generations": [{"text": "hello", "finish_reason": "MAX_TOKENS"}]}"#,
                r#"{"prompt": "You are a helpful assistant.\n\nGroup these components.", "max_tokens": 32768}"#,
                "hello",
                "length",
                "cohere.command-text-v14",
            ),
            (
                "invoke/meta.llama3-8b-instruct-v1:0",
                PROMPT,
                r#"{"generation": "hello"}"#,
                r#"{"prompt": "<|begin_of_text|><|start_header_id|>system<|end_header_id|>\n\nYou are a helpful assistant.<|eot_id|><|start_header_id|>user<|end_header_id|>\n\nGroup these components.<|eot_id|><|start_header_id|>assistant<|end_header_id|>\n\n", "max_gen_len": 32768}"#,
                "hello",
                "stop",
                "invoke/meta.llama3-8b-instruct-v1:0",
            ),
            (
                "meta.llama2-13b-chat-v1",
                "",
                r#"{"generation": "hello"}"#,
                r#"{"prompt": "<s>[INST] <<SYS>>\nYou are a helpful assistant.\n<</SYS>>\n [/INST]\n[INST]  [/INST]\n", "max_gen_len": 32768}"#,
                "hello",
                "stop",
                "meta.llama2-13b-chat-v1",
            ),
            (
                "cohere.command-r-v1:0",
                "",
                r#"{"text": "hello"}"#,
                r#"{"message": "You are a helpful assistant.", "max_tokens": 32768, "chat_history": []}"#,
                "hello",
                "stop",
                "cohere.command-r-v1:0",
            ),
            // litellm asks Hugging Face for a template named like the id, finds none and joins
            // the contents (`default_pt`); the facade asks nothing
            (
                "amazon.titan-tg1-large",
                PROMPT,
                TITAN,
                r#"{"inputText": "You are a helpful assistant. Group these components.", "textGenerationConfig": {"maxTokenCount": 32768}}"#,
                "hello",
                "stop",
                "amazon.titan-tg1-large",
            ),
        ];
        for (model_id, prompt, answer, body, content, finish, model) in cases {
            let out = call(model_id, Some(SYSTEM), prompt, reply(200, answer, &COUNTS));
            let url_id = model_id.strip_prefix("invoke/").unwrap_or(model_id);
            assert_eq!(
                out.url(),
                format!("{ENDPOINT}{url_id}/invoke"),
                "{model_id}"
            );
            assert_eq!(out.body(), body, "{model_id}");
            assert_eq!(
                out.view(),
                (Some(content), Some(finish), Some(model), 11, 2, 13, None),
                "{model_id}"
            );
            assert_eq!(out.stdout, "", "{model_id}");
        }
    }

    /// Cases run on litellm 1.100.4 with the probes' harness (not in recorded.json).
    #[test]
    fn bad_answers_with_status_200() {
        let titan = "amazon.titan-text-express-v1";
        let bad_count = [
            ("x-amzn-bedrock-input-token-count", "abc"),
            ("x-amzn-bedrock-output-token-count", "2"),
        ];
        // (model id, answer, headers, class, status_code, message)
        let cases: [(&str, &str, &[(&str, &str)], ErrorClass, u16, &str); 8] = [
            (titan, "not json", &COUNTS, ErrorClass::APIConnectionError, 500,
             "litellm.APIConnectionError: BedrockException - not json"),
            (titan, r#"{"x": 1}"#, &COUNTS, ErrorClass::BadRequestError, 422,
             r#"litellm.BadRequestError: BedrockException - Error processing={"x": 1}, Received error='NoneType' object is not subscriptable"#),
            (titan, r#"{"results": [{"outputText": ""}]}"#, &COUNTS, ErrorClass::APIConnectionError, 500,
             "litellm.APIConnectionError: BedrockException - Error parsing received text=.\nError-"),
            (titan, TITAN, &bad_count, ErrorClass::APIConnectionError, 500,
             "litellm.APIConnectionError: invalid literal for int() with base 10: 'abc'"),
            ("mistral.mistral-7b-instruct-v0:2", r#"{"x": 1}"#, &COUNTS, ErrorClass::BadRequestError, 422,
             r#"litellm.BadRequestError: BedrockException - Error processing={"x": 1}, Received error=Unexpected mistral completion response"#),
            ("twelvelabs.pegasus-1-2-v1:0", r#"{"message": "", "finishReason": "length"}"#, &COUNTS,
             ErrorClass::APIConnectionError, 500,
             "litellm.APIConnectionError: BedrockException - Error setting response content: Unable to set message content. Response: {'message': '', 'finishReason': 'length'}"),
            ("twelvelabs.pegasus-1-2-v1:0", "[1]", &COUNTS, ErrorClass::APIConnectionError, 500,
             "litellm.APIConnectionError: 'list' object has no attribute 'get'"),
            ("ai21.j2-mid-v1", r#"{"completions": null}"#, &COUNTS, ErrorClass::BadRequestError, 422,
             r#"litellm.BadRequestError: BedrockException - Error processing={"completions": null}, Received error='NoneType' object is not subscriptable"#),
        ];
        for (model_id, answer, headers, class, status_code, message) in cases {
            let out = case(model_id, answer, headers);
            assert_eq!(out.requests.len(), 1, "{model_id} {answer}");
            let error = out.error();
            assert_eq!(error.class, class, "{model_id} {answer}");
            assert_eq!(error.status_code, Some(status_code), "{model_id} {answer}");
            assert_eq!(error.message, message, "{model_id} {answer}");
            assert_eq!(error.llm_provider, "bedrock", "{model_id} {answer}");
            assert_eq!(error.model, model_id, "{model_id} {answer}");
            assert_eq!(out.stdout, FEEDBACK, "{model_id} {answer}");
        }
    }

    #[test]
    fn left_out_families_are_bad_request() {
        let id = "invoke/qwen.qwen3-32b-v1:0";
        let out = case(id, "{}", &COUNTS);
        assert!(out.requests.is_empty(), "no request");
        let error = out.error();
        assert_eq!(error.class, ErrorClass::BadRequestError);
        assert_eq!(error.status_code, Some(400));
        assert_eq!(
            error.message,
            "litellm.BadRequestError: BedrockException - The Bedrock InvokeModel family `qwen3` is \
             not supported (model=invoke/qwen.qwen3-32b-v1:0). Call the model with \
             `bedrock/converse/<model>`."
        );
        assert_eq!(out.stdout, format!("{FEEDBACK}{PROVIDER_LIST}"));
    }

    #[test]
    fn family_and_path_rules() {
        assert_eq!(invoke_provider("us.amazon.nova-pro-v1:0"), Some("nova"));
        assert_eq!(invoke_provider("us.anthropic.claude-x"), Some("anthropic"));
        assert_eq!(invoke_provider("llama/some-model"), Some("llama"));
        assert_eq!(invoke_provider("newvendor.model-v1:0"), None);
        assert_eq!(path_id("llama/some:model", Some("llama")), "some%3Amodel");
        assert_eq!(
            path_id("invoke/anthropic.claude-v2:1", Some("anthropic")),
            "anthropic.claude-v2:1"
        );
        assert_eq!(
            path_id("arn:aws:bedrock:us-east-1:1:provisioned-model/abc", None),
            "arn%3Aaws%3Abedrock%3Aus-east-1%3A1%3Aprovisioned-model%2Fabc"
        );
        assert_eq!(py_int(" +1_000 "), Ok(1000));
        assert_eq!(
            py_int("1__0"),
            Err("invalid literal for int() with base 10: '1__0'".to_string())
        );
        assert_eq!(
            py_int(""),
            Err("invalid literal for int() with base 10: ''".to_string())
        );
    }
}
