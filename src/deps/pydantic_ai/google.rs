//! `pydantic_ai.models.google` and `pydantic_ai.providers.google`: the Gemini wire mapping.
//!
//! The request body is built here as the genai client sends it (keys in the order sent); the genai
//! facade's client sends it, retries and times out. The answer is read from its JSON.

use serde_json::{json, Map, Value};

use super::exceptions::ModelError;
use super::messages::{
    generate_tool_call_id, FinishReason, ModelMessage, ModelRequestPart, ModelResponse,
    ModelResponsePart, TextPart, ThinkingPart, ToolCallArgs, ToolCallPart,
};
use super::models::{Model, ModelRequestParameters, ModelSettings};
use super::usage::RequestUsage;
use super::{LocalBoxFuture, USER_AGENT};
use crate::deps::genai::{Client, GenaiError};
use crate::py::exceptions::BuiltinError;

type Dict = Map<String, Value>;

/// `GoogleProvider.name`: also with a Vertex AI client (the provider is given a ready client).
const PROVIDER_NAME: &str = "google";
/// `_GEMINI_API_PROVIDER_NAMES`: the names whose thought signatures are sent back.
const ACCEPTED_PROVIDER_NAMES: [&str; 2] = ["google", "google-gla"];

/// `GoogleProvider(client=genai.Client(..))`: the client decides Gemini API or Vertex AI, the key, the
/// time-out and the retries. (The name and the field are fixed by `contracts/deps.md`, 3.5.)
#[derive(Clone)]
pub struct GoogleProvider {
    pub client: crate::deps::genai::Client,
}

impl GoogleProvider {
    pub fn new(client: crate::deps::genai::Client) -> GoogleProvider {
        GoogleProvider { client }
    }
}

/// `GoogleModel(model_name, provider=GoogleProvider(client=..), settings=GoogleModelSettings(max_tokens=N))`.
/// One `generateContent` request per `request`, sent with
/// `genai::Client::generate_content_raw_with_headers`; never streamed.
pub struct GoogleModel {
    model_name: String,
    provider: GoogleProvider,
    settings: Option<ModelSettings>,
}

impl GoogleModel {
    pub fn new(
        model_name: &str,
        provider: GoogleProvider,
        settings: Option<ModelSettings>,
    ) -> GoogleModel {
        GoogleModel {
            model_name: model_name.to_string(),
            provider,
            settings,
        }
    }

    /// `model.client`: the provider's client (`model.client().vertexai()`).
    pub fn client(&self) -> &crate::deps::genai::Client {
        &self.provider.client
    }
}

/// `model_name()` the name given; `settings()` the settings given.
impl Model for GoogleModel {
    fn model_name(&self) -> String {
        self.model_name.clone()
    }

    fn settings(&self) -> Option<ModelSettings> {
        self.settings.clone()
    }

    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        Box::pin(async move {
            let settings = ModelSettings::merge(self.settings.as_ref(), model_settings);
            let body = google_request_body(messages, settings.as_ref(), model_request_parameters)?;
            let headers = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("User-Agent".to_string(), USER_AGENT.to_string()),
            ];
            let client: &Client = &self.provider.client;
            let answer = client
                .generate_content_raw_with_headers(&self.model_name, &body, &headers)
                .await
                .map_err(|e| model_error_from_genai(e, &self.model_name))?;
            process_response_at(
                &answer,
                &self.model_name,
                settings.as_ref(),
                Some(client.base_url()),
            )
        })
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// The `except errors.APIError` of `_generate_content`: a status >= 400 is a ModelHTTPError with the
/// whole JSON as body, a lower one a ModelAPIError with `str(e)`; every other error passes unchanged.
fn model_error_from_genai(error: GenaiError, model_name: &str) -> ModelError {
    match error {
        GenaiError::Api { code, details, .. } if code >= 400 => {
            ModelError::http(code, model_name, Some(details))
        }
        api @ GenaiError::Api { .. } => ModelError::api(model_name, &api.to_string()),
        GenaiError::Decode(decode) => ModelError::other(decode),
        other => ModelError::other(other),
    }
}

// ---- the request

/// The wire body of one request, keys in the order sent.
pub fn google_request_body(
    messages: &[ModelMessage],
    model_settings: Option<&ModelSettings>,
    model_request_parameters: &ModelRequestParameters,
) -> Result<serde_json::Value, ModelError> {
    let (system_instruction, contents) = map_messages(messages);
    let mut body = Dict::new();
    body.insert("contents".to_string(), Value::Array(contents));
    if let Some(system) = system_instruction {
        body.insert("systemInstruction".to_string(), system);
    }
    if let Some(tools) = function_tools(model_request_parameters) {
        body.insert("tools".to_string(), tools);
        body.insert(
            "toolConfig".to_string(),
            json!({"functionCallingConfig": {"mode": "AUTO"}}),
        );
    }
    let mut generation = Dict::new();
    if let Some(n) = model_settings.and_then(|s| s.max_tokens) {
        generation.insert("maxOutputTokens".to_string(), Value::from(n));
    }
    generation.insert("responseModalities".to_string(), json!(["TEXT"]));
    body.insert("generationConfig".to_string(), Value::Object(generation));
    Ok(Value::Object(body))
}

/// `{"parts": [..], "role": role}`: a `Content` as the genai client writes it.
fn content(role: &str, parts: Vec<Value>) -> Value {
    let mut map = Dict::new();
    map.insert("parts".to_string(), Value::Array(parts));
    map.insert("role".to_string(), Value::String(role.to_string()));
    Value::Object(map)
}

/// `{"text": text}`.
fn text_part(text: &str) -> Dict {
    let mut map = Dict::new();
    map.insert("text".to_string(), Value::String(text.to_string()));
    map
}

/// `{"functionResponse": {"id", "name", "response": {key: text}}}`.
fn function_response(id: &str, name: &str, key: &str, text: String) -> Dict {
    let mut response = Dict::new();
    response.insert(key.to_string(), Value::String(text));
    let mut inner = Dict::new();
    inner.insert("id".to_string(), Value::String(id.to_string()));
    inner.insert("name".to_string(), Value::String(name.to_string()));
    inner.insert("response".to_string(), Value::Object(response));
    let mut part = Dict::new();
    part.insert("functionResponse".to_string(), Value::Object(inner));
    part
}

/// `_map_messages`: the system instruction (every system prompt part of the conversation) and the
/// contents. The parts of one request go into `user` turns, a new turn after function responses
/// when a part that is not one follows (the library's work-around of a Gemini bug). The first turn
/// is a `user` turn: an empty text is put first when there is none.
fn map_messages(messages: &[ModelMessage]) -> (Option<Value>, Vec<Value>) {
    let mut contents: Vec<Value> = Vec::new();
    let mut system_parts: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            ModelMessage::Request(request) => {
                let mut message_parts: Vec<Dict> = Vec::new();
                for part in &request.parts {
                    match part {
                        ModelRequestPart::SystemPrompt(p) => {
                            system_parts.push(Value::Object(text_part(&p.content)))
                        }
                        ModelRequestPart::UserPrompt(p) => {
                            message_parts.push(text_part(&p.content))
                        }
                        ModelRequestPart::ToolReturn(p) => message_parts.push(function_response(
                            &p.tool_call_id,
                            &p.tool_name,
                            "return_value",
                            p.content.clone(),
                        )),
                        ModelRequestPart::RetryPrompt(p) => match &p.tool_name {
                            None => message_parts.push(text_part(&p.model_response())),
                            Some(name) => message_parts.push(function_response(
                                &p.tool_call_id,
                                name,
                                "error",
                                p.model_response(),
                            )),
                        },
                    }
                }
                push_user_turns(&mut contents, message_parts);
            }
            ModelMessage::Response(response) => {
                if let Some(turn) = content_model_response(response) {
                    contents.push(turn);
                }
            }
        }
    }
    let starts_with_user = contents
        .first()
        .is_some_and(|c| c.get("role").and_then(Value::as_str) != Some("model"));
    if !starts_with_user {
        contents.insert(0, content("user", vec![Value::Object(text_part(""))]));
    }
    let system_instruction = (!system_parts.is_empty()).then(|| content("user", system_parts));
    (system_instruction, contents)
}

/// The parts of one request as `user` turns, split after function responses.
fn push_user_turns(contents: &mut Vec<Value>, message_parts: Vec<Dict>) {
    if message_parts.is_empty() {
        return;
    }
    let mut turn: Vec<Value> = Vec::new();
    for part in message_parts {
        let after_response = turn
            .last()
            .is_some_and(|last| last.get("functionResponse").is_some());
        if after_response && !part.contains_key("functionResponse") {
            contents.push(content("user", std::mem::take(&mut turn)));
        }
        turn.push(Value::Object(part));
    }
    contents.push(content("user", turn));
}

/// The fields a response part carries for the signature rule.
fn part_provider(item: &ModelResponsePart) -> (Option<&str>, Option<&Dict>) {
    match item {
        ModelResponsePart::Text(p) => (p.provider_name.as_deref(), p.provider_details.as_ref()),
        ModelResponsePart::ToolCall(p) => (p.provider_name.as_deref(), p.provider_details.as_ref()),
        ModelResponsePart::Thinking(p) => (p.provider_name.as_deref(), p.provider_details.as_ref()),
    }
}

fn is_accepted(provider_name: Option<&str>) -> bool {
    provider_name.is_some_and(|name| ACCEPTED_PROVIDER_NAMES.contains(&name))
}

/// `_decode_inline_thought_signature`: the `thought_signature` of the part's provider details, when
/// the answer or the part came from this provider.
fn inline_thought_signature(item: &ModelResponsePart, response: &ModelResponse) -> Option<String> {
    let (provider_name, details) = part_provider(item);
    let details = details.filter(|d| !d.is_empty())?;
    if !is_accepted(response.provider_name.as_deref()) && !is_accepted(provider_name) {
        return None;
    }
    details
        .get("thought_signature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `_attach_signature`.
fn attach_signature(mut part: Dict, signature: Option<&str>) -> Dict {
    if let Some(signature) = signature {
        part.insert(
            "thoughtSignature".to_string(),
            Value::String(signature.to_string()),
        );
    }
    part
}

/// `_content_model_response`: an answer of the model as a `model` turn; None when nothing of it is
/// sent. Thought parts go back as `{"text", "thought": true}`; signatures go back unchanged; the
/// first function call of the turn without one gets `SKIP_THOUGHT_SIGNATURE`.
fn content_model_response(response: &ModelResponse) -> Option<Value> {
    let mut parts: Vec<Value> = Vec::new();
    let mut pending_thinking_signature: Option<String> = None;
    let mut needs_function_call_signature = true;
    for item in &response.parts {
        let pending = pending_thinking_signature.take();
        let signature = inline_thought_signature(item, response).or(pending);
        let part = match item {
            ModelResponsePart::ToolCall(call) => {
                let mut inner = Dict::new();
                inner.insert("id".to_string(), Value::String(call.tool_call_id.clone()));
                inner.insert("args".to_string(), Value::Object(call.args_as_dict()));
                inner.insert("name".to_string(), Value::String(call.tool_name.clone()));
                let mut part = Dict::new();
                part.insert("functionCall".to_string(), Value::Object(inner));
                let mut part = attach_signature(part, signature.as_deref());
                if signature.is_none() && needs_function_call_signature {
                    part.insert(
                        "thoughtSignature".to_string(),
                        Value::String(SKIP_THOUGHT_SIGNATURE.to_string()),
                    );
                }
                needs_function_call_signature = false;
                Some(part)
            }
            ModelResponsePart::Text(text) => Some(attach_signature(
                text_part(&text.content),
                signature.as_deref(),
            )),
            ModelResponsePart::Thinking(thinking) => {
                if is_accepted(thinking.provider_name.as_deref()) {
                    if let Some(sig) = thinking.signature.as_deref().filter(|s| !s.is_empty()) {
                        // The signature goes with the NEXT part.
                        pending_thinking_signature = Some(sig.to_string());
                    }
                }
                if thinking.content.is_empty() {
                    None
                } else {
                    let mut part = text_part(&thinking.content);
                    part.insert("thought".to_string(), Value::Bool(true));
                    Some(attach_signature(part, signature.as_deref()))
                }
            }
        };
        if let Some(part) = part {
            parts.push(Value::Object(part));
        }
    }
    (!parts.is_empty()).then(|| content("model", parts))
}

/// `_get_tool_config`: one `tools` entry with every function declaration (the genai client joins
/// the library's one-entry-per-tool list), keyed by name as the library's dict of tools is.
fn function_tools(parameters: &ModelRequestParameters) -> Option<Value> {
    if parameters.function_tools.is_empty() {
        return None;
    }
    let mut declarations: indexmap::IndexMap<&str, Value> = indexmap::IndexMap::new();
    for tool in &parameters.function_tools {
        let mut declaration = Dict::new();
        declaration.insert(
            "description".to_string(),
            Value::String(tool.description.clone().unwrap_or_default()),
        );
        declaration.insert("name".to_string(), Value::String(tool.name.clone()));
        declaration.insert(
            "parameters_json_schema".to_string(),
            tool.parameters_json_schema.clone(),
        );
        declarations.insert(tool.name.as_str(), Value::Object(declaration));
    }
    let mut entry = Dict::new();
    entry.insert(
        "functionDeclarations".to_string(),
        Value::Array(declarations.into_values().collect()),
    );
    Some(Value::Array(vec![Value::Object(entry)]))
}

// ---- the answer

/// One answer as a `ModelResponse`.
pub fn google_process_response(
    response: &serde_json::Value,
    model_name: &str,
    model_settings: Option<&ModelSettings>,
) -> Result<ModelResponse, ModelError> {
    process_response_at(response, model_name, model_settings, None)
}

/// `_process_response` of a model whose provider has the base URL `provider_url`
/// (`provider.base_url`, written in the body of a content-filter error).
fn process_response_at(
    response: &serde_json::Value,
    model_name: &str,
    model_settings: Option<&ModelSettings>,
    provider_url: Option<&str>,
) -> Result<ModelResponse, ModelError> {
    // `GenerateContentResponse._from_response`: a field of the wrong JSON type fails here.
    crate::deps::genai::types::GenerateContentResponse::from_value(response)
        .map_err(ModelError::other)?;

    let candidate = response
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .filter(|c| c.is_object());
    let mut vendor_details = Dict::new();
    let mut finish_reason: Option<FinishReason> = None;
    let raw_finish_reason = candidate.and_then(|c| text_of(c, "finishReason"));
    if let (Some(candidate), Some(raw)) = (candidate, raw_finish_reason) {
        vendor_details.insert("finish_reason".to_string(), Value::String(raw.to_string()));
        if let Some(ratings) = safety_ratings(candidate) {
            vendor_details.insert("safety_ratings".to_string(), ratings);
        }
        finish_reason = map_finish_reason(raw);
    } else if candidate.is_none() {
        let feedback = response.get("promptFeedback").filter(|f| f.is_object());
        if let Some((feedback, block)) =
            feedback.and_then(|f| text_of(f, "blockReason").map(|b| (f, b)))
        {
            vendor_details.insert("block_reason".to_string(), Value::String(block.to_string()));
            if let Some(message) = text_of(feedback, "blockReasonMessage").filter(|m| !m.is_empty())
            {
                vendor_details.insert(
                    "block_reason_message".to_string(),
                    Value::String(message.to_string()),
                );
            }
            if let Some(ratings) = safety_ratings(feedback) {
                vendor_details.insert("safety_ratings".to_string(), ratings);
            }
            finish_reason = Some(FinishReason::ContentFilter);
        }
    }
    let metadata = response.get("usageMetadata").filter(|m| m.is_object());
    if let Some(traffic) = metadata.and_then(|m| text_of(m, "trafficType")) {
        vendor_details.insert(
            "traffic_type".to_string(),
            Value::String(traffic.to_string()),
        );
    }

    let no_parts: Vec<Value> = Vec::new();
    let parts = candidate
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
        .unwrap_or(&no_parts);
    let mut items: Vec<ModelResponsePart> = Vec::new();
    for part in parts {
        if let Some(item) = process_part(part)? {
            items.push(item);
        }
    }

    let answer = ModelResponse {
        parts: items,
        usage: metadata_as_usage(metadata),
        model_name: Some(
            text_of(response, "modelVersion")
                .filter(|v| !v.is_empty())
                .unwrap_or(model_name)
                .to_string(),
        ),
        finish_reason,
        provider_name: Some(PROVIDER_NAME.to_string()),
        provider_response_id: text_of(response, "responseId").map(str::to_string),
        provider_details: (!vendor_details.is_empty()).then_some(vendor_details),
    };
    check_actionable(answer, model_settings, provider_url)
}

/// A text field of a JSON object (None when missing, null or not text).
fn text_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// `_FINISH_REASON_MAP`.
fn map_finish_reason(raw: &str) -> Option<FinishReason> {
    match raw {
        "STOP" => Some(FinishReason::Stop),
        "MAX_TOKENS" => Some(FinishReason::Length),
        "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT" => Some(FinishReason::ContentFilter),
        "LANGUAGE" | "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "NO_IMAGE" => {
            Some(FinishReason::Error)
        }
        _ => None,
    }
}

/// `[r.model_dump(by_alias=True) for r in safety_ratings]` when the list is not empty: every field of
/// `SafetyRating`, a missing one as null.
fn safety_ratings(holder: &Value) -> Option<Value> {
    const FIELDS: [&str; 7] = [
        "blocked",
        "category",
        "overwrittenThreshold",
        "probability",
        "probabilityScore",
        "severity",
        "severityScore",
    ];
    let ratings = holder
        .get("safetyRatings")
        .and_then(Value::as_array)
        .filter(|r| !r.is_empty())?;
    let dumped = ratings
        .iter()
        .map(|rating| {
            let mut map = Dict::new();
            for field in FIELDS {
                map.insert(
                    field.to_string(),
                    rating.get(field).cloned().unwrap_or(Value::Null),
                );
            }
            Value::Object(map)
        })
        .collect();
    Some(Value::Array(dumped))
}

/// `_process_part`: one part of the answer; None for an empty text without a signature.
fn process_part(part: &Value) -> Result<Option<ModelResponsePart>, ModelError> {
    let provider_details = text_of(part, "thoughtSignature")
        .filter(|s| !s.is_empty())
        .map(|signature| {
            let mut details = Dict::new();
            details.insert(
                "thought_signature".to_string(),
                Value::String(signature.to_string()),
            );
            details
        });
    let present = |key: &str| part.get(key).is_some_and(|v| !v.is_null());
    let mut item = if present("executableCode") || present("codeExecutionResult") {
        return Err(unsupported_part(part));
    } else if let Some(text) = text_of(part, "text") {
        if text.is_empty() && provider_details.is_none() {
            return Ok(None);
        }
        if part
            .get("thought")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            ModelResponsePart::Thinking(ThinkingPart {
                content: text.to_string(),
                ..ThinkingPart::default()
            })
        } else {
            ModelResponsePart::Text(TextPart::new(text))
        }
    } else if let Some(call) = part.get("functionCall").filter(|c| c.is_object()) {
        let Some(name) = text_of(call, "name") else {
            return Err(ModelError::other(BuiltinError::AssertionError(
                String::new(),
            )));
        };
        let args = match call.get("args") {
            Some(Value::Object(map)) => Some(ToolCallArgs::Dict(map.clone())),
            _ => None,
        };
        let id = text_of(call, "id").map_or_else(generate_tool_call_id, str::to_string);
        ModelResponsePart::ToolCall(ToolCallPart::with_id(name, args, &id))
    } else {
        return Err(unsupported_part(part));
    };
    if let Some(details) = provider_details {
        let (name_slot, details_slot) = match &mut item {
            ModelResponsePart::Text(p) => (&mut p.provider_name, &mut p.provider_details),
            ModelResponsePart::ToolCall(p) => (&mut p.provider_name, &mut p.provider_details),
            ModelResponsePart::Thinking(p) => (&mut p.provider_name, &mut p.provider_details),
        };
        let mut merged = details_slot.take().unwrap_or_default();
        merged.extend(details);
        *details_slot = Some(merged);
        *name_slot = Some(PROVIDER_NAME.to_string());
    }
    Ok(Some(item))
}

/// `UnexpectedModelBehavior(f'Unsupported response from Gemini: {part!r}')`: the part's fields in
/// genai's repr form (`Part(\n  name=value\n)`, the fields sorted), each value on one line.
fn unsupported_part(part: &Value) -> ModelError {
    let mut fields: Vec<(String, String)> = part
        .as_object()
        .map(|map| {
            map.iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (snake_case(k), crate::py::fmt::repr_value(v)))
                .collect()
        })
        .unwrap_or_default();
    fields.sort();
    let repr = if fields.is_empty() {
        "Part()".to_string()
    } else {
        let lines: Vec<String> = fields.iter().map(|(k, v)| format!("  {k}={v}")).collect();
        format!("Part(\n{}\n)", lines.join(",\n"))
    };
    ModelError::unexpected(&format!("Unsupported response from Gemini: {repr}"))
}

/// `thoughtSignature` -> `thought_signature`.
fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// `_metadata_as_usage` with genai-prices' extractor of the Gemini API: input = prompt + tool use
/// prompt, output = candidates + thoughts, cache read = cached content; details hold the counts that
/// are not zero and the counts per modality.
fn metadata_as_usage(metadata: Option<&Value>) -> RequestUsage {
    let Some(metadata) = metadata else {
        return RequestUsage::default();
    };
    let count = |key: &str| metadata.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut details: indexmap::IndexMap<String, i64> = indexmap::IndexMap::new();
    for (key, name) in [
        ("cachedContentTokenCount", "cached_content_tokens"),
        ("thoughtsTokenCount", "thoughts_tokens"),
        ("toolUsePromptTokenCount", "tool_use_prompt_tokens"),
    ] {
        if let Some(n) = metadata
            .get(key)
            .and_then(Value::as_i64)
            .filter(|n| *n != 0)
        {
            details.insert(name.to_string(), n);
        }
    }
    for (key, prefix) in [
        ("promptTokensDetails", "prompt"),
        ("cacheTokensDetails", "cache"),
        ("candidatesTokensDetails", "candidates"),
        ("toolUsePromptTokensDetails", "tool_use_prompt"),
    ] {
        let Some(entries) = metadata.get(key).and_then(Value::as_array) else {
            continue;
        };
        for entry in entries {
            let modality = text_of(entry, "modality").filter(|m| !m.is_empty());
            let tokens = entry
                .get("tokenCount")
                .and_then(Value::as_i64)
                .filter(|n| *n != 0);
            if let (Some(modality), Some(tokens)) = (modality, tokens) {
                details.insert(
                    format!("{}_{prefix}_tokens", modality.to_lowercase()),
                    tokens,
                );
            }
        }
    }
    RequestUsage {
        input_tokens: count("promptTokenCount") + count("toolUsePromptTokenCount"),
        output_tokens: count("candidatesTokenCount") + count("thoughtsTokenCount"),
        cache_read_tokens: count("cachedContentTokenCount"),
        cache_write_tokens: 0,
        details,
    }
}

/// The agent graph's check of an answer with nothing to act on (no parts, or thinking only): a
/// `length` finish is the token-limit error; no parts with a `content_filter` finish is a
/// ContentFilterError. Every other answer is given back.
fn check_actionable(
    answer: ModelResponse,
    model_settings: Option<&ModelSettings>,
    provider_url: Option<&str>,
) -> Result<ModelResponse, ModelError> {
    let is_empty = answer.parts.is_empty();
    let thinking_only = !is_empty
        && answer
            .parts
            .iter()
            .all(|p| matches!(p, ModelResponsePart::Thinking(_)));
    if !(is_empty || thinking_only) {
        return Ok(answer);
    }
    if answer.finish_reason == Some(FinishReason::Length) {
        let limit = model_settings
            .and_then(|s| s.max_tokens)
            .filter(|n| *n != 0)
            .map_or_else(|| "provider default".to_string(), |n| n.to_string());
        return Err(ModelError::unexpected(&format!(
            "Model token limit ({limit}) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit."
        )));
    }
    if is_empty && answer.finish_reason == Some(FinishReason::ContentFilter) {
        let details = answer.provider_details.clone().unwrap_or_default();
        let reason = |key: &str| {
            details
                .get(key)
                .filter(|v| crate::py::fmt::str_value(v) != "" && !v.is_null())
                .map(crate::py::fmt::str_value)
        };
        let message = if let Some(reason) = reason("finish_reason") {
            format!("Content filter triggered. Finish reason: '{reason}'")
        } else if let Some(reason) = reason("block_reason") {
            format!("Content filter triggered. Block reason: '{reason}'")
        } else {
            "Content filter triggered.".to_string()
        };
        let body = crate::py::json::dumps(
            &Value::Array(vec![response_dump(&answer, provider_url)]),
            &crate::py::json::DumpOptions::default().compact(),
        );
        return Err(ModelError::content_filter(&message, Some(&body)));
    }
    Ok(answer)
}

/// `ModelMessagesTypeAdapter.dump_json([response])` of an answer without parts, the library's keys in
/// its order; the time stamp and the run ids are left out.
fn response_dump(answer: &ModelResponse, provider_url: Option<&str>) -> Value {
    let usage = &answer.usage;
    let mut details = Dict::new();
    for (key, value) in &usage.details {
        details.insert(key.clone(), Value::from(*value));
    }
    json!({
        "parts": [],
        "usage": {
            "input_tokens": usage.input_tokens,
            "cache_write_tokens": usage.cache_write_tokens,
            "cache_read_tokens": usage.cache_read_tokens,
            "output_tokens": usage.output_tokens,
            "input_audio_tokens": 0,
            "cache_audio_read_tokens": 0,
            "output_audio_tokens": 0,
            "details": details,
        },
        "model_name": answer.model_name,
        "kind": "response",
        "provider_name": answer.provider_name,
        "provider_url": provider_url,
        "provider_details": answer.provider_details,
        "provider_response_id": answer.provider_response_id,
        "finish_reason": answer.finish_reason.map(|f| f.as_str()),
        "metadata": null,
        "state": "complete",
    })
}

/// base64 of `skip_thought_signature_validator`.
pub const SKIP_THOUGHT_SIGNATURE: &str = "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I=";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::pydantic_ai::{
        ErrorDetails, ModelRequest, RetryContent, RetryPromptPart, SystemPromptPart,
        ToolDefinition, ToolReturnPart, UserPromptPart,
    };
    use crate::py::exceptions::PyException;
    use crate::py::json::{dumps, DumpOptions};

    const SYSTEM: &str = "You are a documentation writer.";
    const PROMPT: &str = "Document module x.";
    const READ_RETURN: &str =
        "# Component a.py::A:\nclass A: pass\n\n\n# Component b.py::B:\nnot found\n\n";

    /// Compact JSON text: key order is part of what is compared.
    fn text(value: &Value) -> String {
        dumps(value, &DumpOptions::default().compact().unicode())
    }

    fn dict(value: Value) -> Dict {
        match value {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    fn read_tool() -> ToolDefinition {
        ToolDefinition {
            name: "read_code_components".to_string(),
            description: Some("Read the code of a given list of component ids".to_string()),
            parameters_json_schema: json!({
                "additionalProperties": false,
                "properties": {"component_ids": {
                    "description": "The ids of the components to read",
                    "items": {"type": "string"},
                    "type": "array"}},
                "required": ["component_ids"],
                "type": "object"}),
            strict: None,
        }
    }

    fn params(tools: Vec<ToolDefinition>) -> ModelRequestParameters {
        ModelRequestParameters {
            function_tools: tools,
        }
    }

    fn first_request(system: Option<&str>, prompt: &str) -> ModelMessage {
        let mut parts = Vec::new();
        if let Some(system) = system {
            parts.push(ModelRequestPart::SystemPrompt(SystemPromptPart::new(
                system,
            )));
        }
        parts.push(ModelRequestPart::UserPrompt(UserPromptPart::new(prompt)));
        ModelMessage::Request(ModelRequest::new(parts))
    }

    /// An answer as google_process_response gives it (provider google).
    fn google_answer(parts: Vec<ModelResponsePart>) -> ModelMessage {
        ModelMessage::Response(ModelResponse {
            parts,
            provider_name: Some("google".to_string()),
            ..ModelResponse::default()
        })
    }

    /// The tail of every body of the probe's agent: system prompt, the one tool, max_tokens 32768.
    fn probe_tail() -> String {
        let tail = json!({
            "systemInstruction": {"parts": [{"text": SYSTEM}], "role": "user"},
            "tools": [{"functionDeclarations": [{
                "description": "Read the code of a given list of component ids",
                "name": "read_code_components",
                "parameters_json_schema": read_tool().parameters_json_schema}]}],
            "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}},
            "generationConfig": {"maxOutputTokens": 32768, "responseModalities": ["TEXT"]}});
        let tail = text(&tail);
        tail[1..].to_string()
    }

    fn probe_body(contents: Value) -> String {
        format!("{{\"contents\":{},{}", text(&contents), probe_tail())
    }

    #[test]
    fn test_request_body_matches_probe() {
        let settings = ModelSettings {
            max_tokens: Some(32768),
            ..ModelSettings::default()
        };
        let tools = params(vec![read_tool()]);

        // "tool call then text": the first and the second request.
        let mut messages = vec![first_request(Some(SYSTEM), PROMPT)];
        let body = google_request_body(&messages, Some(&settings), &tools).unwrap();
        assert_eq!(
            text(&body),
            probe_body(json!([{"parts": [{"text": PROMPT}], "role": "user"}]))
        );
        let args = dict(json!({"component_ids": ["a.py::A", "b.py::B"]}));
        messages.push(google_answer(vec![ModelResponsePart::ToolCall(
            ToolCallPart::with_id(
                "read_code_components",
                Some(ToolCallArgs::Dict(args)),
                "pyd_ai_1",
            ),
        )]));
        messages.push(ModelMessage::Request(ModelRequest::new(vec![
            ModelRequestPart::ToolReturn(ToolReturnPart::new(
                "read_code_components",
                READ_RETURN,
                "pyd_ai_1",
            )),
        ])));
        let body = google_request_body(&messages, Some(&settings), &tools).unwrap();
        assert_eq!(
            text(&body),
            probe_body(json!([
                {"parts": [{"text": PROMPT}], "role": "user"},
                {"parts": [{"functionCall": {"id": "pyd_ai_1",
                    "args": {"component_ids": ["a.py::A", "b.py::B"]}, "name": "read_code_components"},
                    "thoughtSignature": SKIP_THOUGHT_SIGNATURE}], "role": "model"},
                {"parts": [{"functionResponse": {"id": "pyd_ai_1", "name": "read_code_components",
                    "response": {"return_value": READ_RETURN}}}], "role": "user"}]))
        );

        // "rejected arguments and unknown tool": two rejected calls in one user turn.
        let errors = RetryContent::Errors(vec![
            ErrorDetails::new(
                "missing",
                vec![json!("component_ids")],
                "Field required",
                json!({"ids": 1}),
            ),
            ErrorDetails::new(
                "extra_forbidden",
                vec![json!("ids")],
                "Extra inputs are not permitted",
                json!(1),
            ),
        ]);
        let unknown = RetryContent::Text(
            "Unknown tool name: 'write_file'. Available tools: 'read_code_components'".to_string(),
        );
        let messages = vec![
            first_request(Some(SYSTEM), PROMPT),
            google_answer(vec![
                ModelResponsePart::ToolCall(ToolCallPart::with_id(
                    "read_code_components",
                    Some(ToolCallArgs::Dict(dict(json!({"ids": 1})))),
                    "pyd_ai_a",
                )),
                ModelResponsePart::ToolCall(ToolCallPart::with_id(
                    "write_file",
                    Some(ToolCallArgs::Dict(Dict::new())),
                    "pyd_ai_b",
                )),
            ]),
            ModelMessage::Request(ModelRequest::new(vec![
                ModelRequestPart::RetryPrompt(RetryPromptPart::new(
                    errors,
                    Some("read_code_components"),
                    Some("pyd_ai_a"),
                )),
                ModelRequestPart::RetryPrompt(RetryPromptPart::new(
                    unknown,
                    Some("write_file"),
                    Some("pyd_ai_b"),
                )),
            ])),
        ];
        let body = google_request_body(&messages, Some(&settings), &tools).unwrap();
        let first_error = "2 validation errors:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"component_ids\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"ids\": 1\n    }\n  },\n  {\n    \"type\": \"extra_forbidden\",\n    \"loc\": [\n      \"ids\"\n    ],\n    \"msg\": \"Extra inputs are not permitted\",\n    \"input\": 1\n  }\n]\n```\n\nFix the errors and try again.";
        assert_eq!(
            text(&body),
            probe_body(json!([
                {"parts": [{"text": PROMPT}], "role": "user"},
                {"parts": [
                    {"functionCall": {"id": "pyd_ai_a", "args": {"ids": 1}, "name": "read_code_components"},
                     "thoughtSignature": SKIP_THOUGHT_SIGNATURE},
                    {"functionCall": {"id": "pyd_ai_b", "args": {}, "name": "write_file"}}], "role": "model"},
                {"parts": [
                    {"functionResponse": {"id": "pyd_ai_a", "name": "read_code_components",
                        "response": {"error": first_error}}},
                    {"functionResponse": {"id": "pyd_ai_b", "name": "write_file",
                        "response": {"error": "Unknown tool name: 'write_file'. Available tools: 'read_code_components'\n\nFix the errors and try again."}}}],
                 "role": "user"}]))
        );

        // "reminder run with message_history": the history, then the user prompt alone.
        let messages = vec![
            first_request(Some(SYSTEM), PROMPT),
            google_answer(vec![ModelResponsePart::Text(TextPart::new(
                "Here is the documentation: ...",
            ))]),
            first_request(None, "You finished without creating `x.md`."),
        ];
        let body = google_request_body(&messages, Some(&settings), &tools).unwrap();
        assert_eq!(
            text(&body),
            probe_body(json!([
                {"parts": [{"text": PROMPT}], "role": "user"},
                {"parts": [{"text": "Here is the documentation: ..."}], "role": "model"},
                {"parts": [{"text": "You finished without creating `x.md`."}], "role": "user"}]))
        );

        // "no system prompt": no systemInstruction key.
        let body =
            google_request_body(&[first_request(None, PROMPT)], Some(&settings), &tools).unwrap();
        let keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            ["contents", "tools", "toolConfig", "generationConfig"]
        );

        // An answer without parts and an empty request add nothing ("STOP with empty parts then text").
        let messages = vec![
            first_request(Some(SYSTEM), PROMPT),
            google_answer(vec![]),
            ModelMessage::Request(ModelRequest::default()),
        ];
        let body = google_request_body(&messages, Some(&settings), &tools).unwrap();
        assert_eq!(
            text(&body),
            probe_body(json!([{"parts": [{"text": PROMPT}], "role": "user"}]))
        );

        // A retry prompt without a tool after a function response starts a new user turn; a
        // conversation that starts with the model gets an empty user text first.
        let messages = vec![
            google_answer(vec![ModelResponsePart::Text(TextPart::new("hi"))]),
            ModelMessage::Request(ModelRequest::new(vec![
                ModelRequestPart::ToolReturn(ToolReturnPart::new("t", "r", "c1")),
                ModelRequestPart::RetryPrompt(RetryPromptPart::new(
                    RetryContent::Text("empty".to_string()),
                    None,
                    Some("x"),
                )),
                ModelRequestPart::UserPrompt(UserPromptPart::new("u")),
            ])),
        ];
        let body = google_request_body(&messages, None, &params(vec![])).unwrap();
        assert_eq!(
            text(&body),
            text(&json!({
                "contents": [
                    {"parts": [{"text": ""}], "role": "user"},
                    {"parts": [{"text": "hi"}], "role": "model"},
                    {"parts": [{"functionResponse": {"id": "c1", "name": "t", "response": {"return_value": "r"}}}], "role": "user"},
                    {"parts": [{"text": "Validation feedback:\nempty\n\nFix the errors and try again."}, {"text": "u"}], "role": "user"}],
                "generationConfig": {"responseModalities": ["TEXT"]}}))
        );
        // No message at all: one empty user text.
        let body = google_request_body(&[], None, &params(vec![])).unwrap();
        assert_eq!(
            text(&body["contents"]),
            r#"[{"parts":[{"text":""}],"role":"user"}]"#
        );
    }

    #[test]
    fn test_tools_on_the_gemini_wire() {
        let editor = ToolDefinition {
            name: "str_replace_editor".to_string(),
            description: Some("Custom editing tool".to_string()),
            parameters_json_schema: json!({"additionalProperties": false,
                "properties": {"working_dir": {"enum": ["repo", "docs"], "type": "string"}},
                "required": ["working_dir"], "type": "object"}),
            strict: None,
        };
        let delegate = ToolDefinition {
            name: "delegate".to_string(),
            description: None,
            parameters_json_schema: json!({"additionalProperties": false, "properties": {}, "type": "object"}),
            strict: Some(true),
        };
        let tools = params(vec![read_tool(), editor.clone(), delegate.clone()]);
        let body =
            google_request_body(&[first_request(Some("SYSTEM"), "USER")], None, &tools).unwrap();
        // One entry with every declaration, in the order of the tools; the schema as defined; no
        // description is an empty one; `strict` is not sent.
        assert_eq!(
            text(&body),
            text(&json!({
                "contents": [{"parts": [{"text": "USER"}], "role": "user"}],
                "systemInstruction": {"parts": [{"text": "SYSTEM"}], "role": "user"},
                "tools": [{"functionDeclarations": [
                    {"description": "Read the code of a given list of component ids", "name": "read_code_components",
                     "parameters_json_schema": read_tool().parameters_json_schema},
                    {"description": "Custom editing tool", "name": "str_replace_editor",
                     "parameters_json_schema": editor.parameters_json_schema},
                    {"description": "", "name": "delegate",
                     "parameters_json_schema": delegate.parameters_json_schema}]}],
                "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}},
                "generationConfig": {"responseModalities": ["TEXT"]}}))
        );

        // "gemini request without tools": neither tools nor toolConfig.
        let settings = ModelSettings {
            max_tokens: Some(32768),
            ..ModelSettings::default()
        };
        let body = google_request_body(
            &[first_request(Some("SYSTEM"), "USER")],
            Some(&settings),
            &params(vec![]),
        )
        .unwrap();
        assert_eq!(
            text(&body),
            r#"{"contents":[{"parts":[{"text":"USER"}],"role":"user"}],"systemInstruction":{"parts":[{"text":"SYSTEM"}],"role":"user"},"generationConfig":{"maxOutputTokens":32768,"responseModalities":["TEXT"]}}"#
        );

        // Two tools with one name: one declaration, at the first place, the last definition.
        let mut second = read_tool();
        second.description = Some("again".to_string());
        let body =
            google_request_body(&[], None, &params(vec![read_tool(), editor, second])).unwrap();
        let declarations = body["tools"][0]["functionDeclarations"].as_array().unwrap();
        let names: Vec<&str> = declarations
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["read_code_components", "str_replace_editor"]);
        assert_eq!(declarations[0]["description"], "again");
    }

    #[test]
    fn test_thought_signature_round_trip() {
        // The first answer of "thought signature round trip".
        let answer = json!({
            "candidates": [{"content": {"role": "model", "parts": [
                {"text": "I should read A.", "thought": true},
                {"functionCall": {"name": "read_code_components", "args": {"component_ids": ["a.py::A"]}, "id": "fc-1"},
                 "thoughtSignature": "c2lnbmF0dXJlLTE="}]}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 20, "totalTokenCount": 120},
            "modelVersion": "gemini-served", "responseId": "resp-1"});
        let response = google_process_response(&answer, "gemini-3-pro-preview", None).unwrap();
        let thinking = ThinkingPart {
            content: "I should read A.".to_string(),
            ..ThinkingPart::default()
        };
        let mut call = ToolCallPart::with_id(
            "read_code_components",
            Some(ToolCallArgs::Dict(dict(
                json!({"component_ids": ["a.py::A"]}),
            ))),
            "fc-1",
        );
        call.provider_name = Some("google".to_string());
        call.provider_details = Some(dict(json!({"thought_signature": "c2lnbmF0dXJlLTE="})));
        assert_eq!(
            response.parts,
            vec![
                ModelResponsePart::Thinking(thinking),
                ModelResponsePart::ToolCall(call)
            ]
        );

        // Sent back: the thought part as it came, the signature unchanged (no skip value).
        let messages = vec![
            first_request(Some(SYSTEM), PROMPT),
            ModelMessage::Response(response),
            ModelMessage::Request(ModelRequest::new(vec![ModelRequestPart::ToolReturn(
                ToolReturnPart::new(
                    "read_code_components",
                    "# Component a.py::A:\nclass A: pass\n\n",
                    "fc-1",
                ),
            )])),
        ];
        let body = google_request_body(&messages, None, &params(vec![])).unwrap();
        assert_eq!(
            text(&body["contents"]),
            text(&json!([
                {"parts": [{"text": PROMPT}], "role": "user"},
                {"parts": [{"text": "I should read A.", "thought": true},
                           {"functionCall": {"id": "fc-1", "args": {"component_ids": ["a.py::A"]}, "name": "read_code_components"},
                            "thoughtSignature": "c2lnbmF0dXJlLTE="}], "role": "model"},
                {"parts": [{"functionResponse": {"id": "fc-1", "name": "read_code_components",
                    "response": {"return_value": "# Component a.py::A:\nclass A: pass\n\n"}}}], "role": "user"}]))
        );

        // A text with a signature keeps it, and so does an empty text.
        let answer = json!({"candidates": [{"content": {"role": "model", "parts": [
            {"text": "done", "thoughtSignature": "c2lnbmF0dXJlLTI="},
            {"text": "", "thoughtSignature": "c2lnLTM="},
            {"text": ""}]}, "finishReason": "STOP"}]});
        let response = google_process_response(&answer, "m", None).unwrap();
        assert_eq!(response.parts.len(), 2);
        let ModelResponsePart::Text(done) = &response.parts[0] else {
            panic!("a text part")
        };
        assert_eq!(done.content, "done");
        assert_eq!(done.provider_name.as_deref(), Some("google"));
        assert_eq!(
            done.provider_details,
            Some(dict(json!({"thought_signature": "c2lnbmF0dXJlLTI="})))
        );
        let content = content_model_response(&response).unwrap();
        assert_eq!(
            text(&content),
            r#"{"parts":[{"text":"done","thoughtSignature":"c2lnbmF0dXJlLTI="},{"text":"","thoughtSignature":"c2lnLTM="}],"role":"model"}"#
        );

        // "text with two function calls": only the first call gets the skip value.
        let answer = ModelResponse {
            parts: vec![
                ModelResponsePart::Text(TextPart::new("Let me read.")),
                ModelResponsePart::ToolCall(ToolCallPart::with_id(
                    "t",
                    Some(ToolCallArgs::Dict(Dict::new())),
                    "c1",
                )),
                ModelResponsePart::ToolCall(ToolCallPart::with_id("t", None, "c2")),
            ],
            provider_name: Some("google".to_string()),
            ..ModelResponse::default()
        };
        assert_eq!(
            text(&content_model_response(&answer).unwrap()),
            format!(
                r#"{{"parts":[{{"text":"Let me read."}},{{"functionCall":{{"id":"c1","args":{{}},"name":"t"}},"thoughtSignature":"{SKIP_THOUGHT_SIGNATURE}"}},{{"functionCall":{{"id":"c2","args":{{}},"name":"t"}}}}],"role":"model"}}"#
            )
        );

        // A thinking signature of this provider goes with the next part; an empty thought is not sent.
        let answer = ModelResponse {
            parts: vec![
                ModelResponsePart::Thinking(ThinkingPart {
                    signature: Some("c2lnLTQ=".to_string()),
                    provider_name: Some("google-gla".to_string()),
                    ..ThinkingPart::default()
                }),
                ModelResponsePart::ToolCall(ToolCallPart::with_id(
                    "t",
                    Some(ToolCallArgs::Json("{\"a\":1}".to_string())),
                    "c1",
                )),
            ],
            provider_name: Some("google".to_string()),
            ..ModelResponse::default()
        };
        assert_eq!(
            text(&content_model_response(&answer).unwrap()),
            r#"{"parts":[{"functionCall":{"id":"c1","args":{"a":1},"name":"t"},"thoughtSignature":"c2lnLTQ="}],"role":"model"}"#
        );

        // Signatures of another provider are not sent; the first call then gets the skip value.
        let mut foreign = ToolCallPart::with_id("t", None, "c1");
        foreign.provider_details = Some(dict(json!({"thought_signature": "b3RoZXI="})));
        let answer = ModelResponse {
            parts: vec![
                ModelResponsePart::Thinking(ThinkingPart {
                    content: "hmm".to_string(),
                    signature: Some("b3RoZXI=".to_string()),
                    provider_name: Some("openai".to_string()),
                    ..ThinkingPart::default()
                }),
                ModelResponsePart::ToolCall(foreign),
            ],
            provider_name: Some("openai".to_string()),
            ..ModelResponse::default()
        };
        assert_eq!(
            text(&content_model_response(&answer).unwrap()),
            format!(
                r#"{{"parts":[{{"text":"hmm","thought":true}},{{"functionCall":{{"id":"c1","args":{{}},"name":"t"}},"thoughtSignature":"{SKIP_THOUGHT_SIGNATURE}"}}],"role":"model"}}"#
            )
        );
        assert_eq!(
            SKIP_THOUGHT_SIGNATURE,
            "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I="
        );
    }

    fn usage_10() -> Value {
        json!({"promptTokenCount": 10, "totalTokenCount": 10})
    }

    #[test]
    fn test_answers_and_finish_reasons() {
        let settings = ModelSettings {
            max_tokens: Some(32768),
            ..ModelSettings::default()
        };
        let finish = |raw: &str| {
            let answer = json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "x"}]}, "finishReason": raw}]});
            google_process_response(&answer, "m", None)
                .unwrap()
                .finish_reason
        };
        assert_eq!(finish("STOP"), Some(FinishReason::Stop));
        assert_eq!(finish("MAX_TOKENS"), Some(FinishReason::Length));
        for raw in [
            "SAFETY",
            "RECITATION",
            "BLOCKLIST",
            "PROHIBITED_CONTENT",
            "SPII",
            "IMAGE_SAFETY",
        ] {
            assert_eq!(finish(raw), Some(FinishReason::ContentFilter), "{raw}");
        }
        for raw in [
            "MALFORMED_FUNCTION_CALL",
            "LANGUAGE",
            "UNEXPECTED_TOOL_CALL",
            "NO_IMAGE",
        ] {
            assert_eq!(finish(raw), Some(FinishReason::Error), "{raw}");
        }
        assert_eq!(finish("OTHER"), None);
        assert_eq!(finish("SOMETHING_NEW"), None);

        // "tool call then text", first answer: a call without an id gets one of the library's own.
        let answer = json!({
            "candidates": [{"content": {"role": "model", "parts": [
                {"functionCall": {"name": "read_code_components", "args": {"component_ids": ["a.py::A", "b.py::B"]}}}]},
                "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 20, "totalTokenCount": 120},
            "modelVersion": "gemini-served", "responseId": "resp-1"});
        let response =
            google_process_response(&answer, "gemini-3-pro-preview", Some(&settings)).unwrap();
        let calls = response.tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool_name, "read_code_components");
        assert!(calls[0].tool_call_id.starts_with("pyd_ai_") && calls[0].tool_call_id.len() == 39);
        assert_eq!(
            calls[0].args,
            Some(ToolCallArgs::Dict(dict(
                json!({"component_ids": ["a.py::A", "b.py::B"]})
            )))
        );
        assert_eq!(calls[0].provider_name, None);
        assert_eq!(response.finish_reason, Some(FinishReason::Stop));
        assert_eq!(
            response.provider_details,
            Some(dict(json!({"finish_reason": "STOP"})))
        );
        assert_eq!(response.provider_response_id.as_deref(), Some("resp-1"));

        // "MAX_TOKENS with no parts".
        let answer = json!({"candidates": [{"content": {"role": "model"}, "finishReason": "MAX_TOKENS", "index": 0}],
            "usageMetadata": usage_10(), "modelVersion": "gemini-served"});
        let error =
            google_process_response(&answer, "gemini-3-pro-preview", Some(&settings)).unwrap_err();
        assert_eq!(error.class_name(), "UnexpectedModelBehavior");
        assert_eq!(
            error.to_string(),
            "Model token limit (32768) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit."
        );
        let error = google_process_response(&answer, "m", None).unwrap_err();
        assert!(error
            .to_string()
            .starts_with("Model token limit (provider default) exceeded"));
        // Thinking only is no answer either.
        let thinking = json!({"candidates": [{"content": {"parts": [{"text": "hm", "thought": true}]}, "finishReason": "MAX_TOKENS"}]});
        assert!(google_process_response(&thinking, "m", Some(&settings))
            .unwrap_err()
            .to_string()
            .starts_with("Model token limit (32768)"));

        // "MAX_TOKENS with some text": the text is the answer.
        let answer = json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "partial"}]}, "finishReason": "MAX_TOKENS"}]});
        let response = google_process_response(&answer, "m", Some(&settings)).unwrap();
        assert_eq!(response.text().as_deref(), Some("partial"));
        assert_eq!(response.finish_reason, Some(FinishReason::Length));

        // "SAFETY finish" and "no candidates, prompt blocked".
        let answer = json!({"candidates": [{"finishReason": "SAFETY", "index": 0}],
            "usageMetadata": usage_10(), "modelVersion": "gemini-served"});
        let error =
            google_process_response(&answer, "gemini-3-pro-preview", Some(&settings)).unwrap_err();
        assert_eq!(error.class_name(), "ContentFilterError");
        assert!(error.is_unexpected_model_behavior());
        assert_eq!(
            error.message(),
            "Content filter triggered. Finish reason: 'SAFETY'"
        );
        let shown = error.to_string();
        assert!(shown.starts_with("Content filter triggered. Finish reason: 'SAFETY', body:\n[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 10,"), "{shown}");
        assert!(
            shown.contains("\"provider_details\": {\n      \"finish_reason\": \"SAFETY\"\n    },"),
            "{shown}"
        );
        assert!(
            shown.contains("\"finish_reason\": \"content_filter\","),
            "{shown}"
        );
        let answer = json!({"promptFeedback": {"blockReason": "SAFETY"}, "usageMetadata": usage_10(), "modelVersion": "gemini-served"});
        let error =
            google_process_response(&answer, "gemini-3-pro-preview", Some(&settings)).unwrap_err();
        assert_eq!(error.class_name(), "ContentFilterError");
        assert_eq!(
            error.message(),
            "Content filter triggered. Block reason: 'SAFETY'"
        );
        assert!(error.to_string().contains("\"block_reason\": \"SAFETY\""));

        // "STOP with empty parts" and "MALFORMED_FUNCTION_CALL": an answer without parts.
        let answer = json!({"candidates": [{"content": {"role": "model", "parts": []}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": usage_10(), "modelVersion": "gemini-served"});
        let response = google_process_response(&answer, "m", Some(&settings)).unwrap();
        assert!(response.parts.is_empty());
        assert_eq!(response.finish_reason, Some(FinishReason::Stop));
        let answer = json!({"candidates": [{"content": {"role": "model"}, "finishReason": "MALFORMED_FUNCTION_CALL", "index": 0}],
            "usageMetadata": usage_10(), "modelVersion": "gemini-served"});
        let response = google_process_response(&answer, "m", Some(&settings)).unwrap();
        assert!(response.parts.is_empty());
        assert_eq!(response.finish_reason, Some(FinishReason::Error));
        assert_eq!(
            response.provider_details,
            Some(dict(json!({"finish_reason": "MALFORMED_FUNCTION_CALL"})))
        );

        // No candidates and nothing blocked: an empty answer without a finish reason.
        let response = google_process_response(&json!({"candidates": []}), "m", None).unwrap();
        assert!(response.parts.is_empty());
        assert_eq!(
            (response.finish_reason, response.provider_details),
            (None, None)
        );

        // Safety ratings go into the provider details, every field of the library's dump.
        let answer = json!({"candidates": [{"content": {"parts": [{"text": "x"}]}, "finishReason": "STOP",
            "safetyRatings": [{"category": "HARM_CATEGORY_HARASSMENT", "probability": "NEGLIGIBLE"}]}]});
        let details = google_process_response(&answer, "m", None)
            .unwrap()
            .provider_details
            .unwrap();
        assert_eq!(
            text(&Value::Object(details)),
            r#"{"finish_reason":"STOP","safety_ratings":[{"blocked":null,"category":"HARM_CATEGORY_HARASSMENT","overwrittenThreshold":null,"probability":"NEGLIGIBLE","probabilityScore":null,"severity":null,"severityScore":null}]}"#
        );

        // A part the facade does not know, and a function call without a name.
        let answer =
            json!({"candidates": [{"content": {"parts": [{"functionResponse": {"name": "x"}}]}}]});
        let error = google_process_response(&answer, "m", None).unwrap_err();
        assert_eq!(error.class_name(), "UnexpectedModelBehavior");
        assert_eq!(
            error.to_string(),
            "Unsupported response from Gemini: Part(\n  function_response={'name': 'x'}\n)"
        );
        let answer = json!({"candidates": [{"content": {"parts": [{}]}}]});
        assert_eq!(
            google_process_response(&answer, "m", None)
                .unwrap_err()
                .to_string(),
            "Unsupported response from Gemini: Part()"
        );
        let answer =
            json!({"candidates": [{"content": {"parts": [{"functionCall": {"args": {}}}]}}]});
        assert_eq!(
            google_process_response(&answer, "m", None)
                .unwrap_err()
                .class_name(),
            "AssertionError"
        );
    }

    #[test]
    fn test_usage_and_model_name() {
        // The second answer of "tool call then text".
        let answer = json!({
            "candidates": [{"content": {"role": "model", "parts": [{"text": "The page is written."}]}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 300, "candidatesTokenCount": 7, "totalTokenCount": 330,
                "thoughtsTokenCount": 23, "cachedContentTokenCount": 120, "toolUsePromptTokenCount": 5,
                "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 300}],
                "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": 120}]},
            "modelVersion": "gemini-served", "responseId": "resp-1"});
        let response = google_process_response(&answer, "gemini-3-pro-preview", None).unwrap();
        let usage = &response.usage;
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens
            ),
            (305, 30, 120, 0)
        );
        let details: Vec<(&str, i64)> = usage
            .details
            .iter()
            .map(|(k, v)| (k.as_str(), *v))
            .collect();
        assert_eq!(
            details,
            [
                ("cached_content_tokens", 120),
                ("thoughts_tokens", 23),
                ("tool_use_prompt_tokens", 5),
                ("text_prompt_tokens", 300),
                ("text_cache_tokens", 120),
            ]
        );
        assert_eq!(response.model_name.as_deref(), Some("gemini-served"));
        assert_eq!(response.provider_name.as_deref(), Some("google"));
        assert_eq!(response.provider_response_id.as_deref(), Some("resp-1"));
        assert_eq!(
            response.parts,
            vec![ModelResponsePart::Text(TextPart::new(
                "The page is written."
            ))]
        );

        // "no usageMetadata and no modelVersion": zero usage, the name asked for, no response id.
        let answer = json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]}, "finishReason": "STOP", "index": 0}]});
        let response = google_process_response(&answer, "gemini-3-pro-preview", None).unwrap();
        assert_eq!(response.usage, RequestUsage::default());
        assert_eq!(response.model_name.as_deref(), Some("gemini-3-pro-preview"));
        assert_eq!(response.provider_response_id, None);

        // Counts of zero and modalities without tokens are not details; a usage block with the
        // prompt count only.
        let answer = json!({"usageMetadata": {"promptTokenCount": 10, "thoughtsTokenCount": 0,
            "candidatesTokensDetails": [{"modality": "AUDIO", "tokenCount": 0}, {"tokenCount": 4}]},
            "candidates": [{"content": {"parts": [{"text": "a"}]}}]});
        let usage = google_process_response(&answer, "m", None).unwrap().usage;
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 0));
        assert!(usage.details.is_empty());

        // A field of the wrong type fails as the genai client's check does.
        let answer = json!({"usageMetadata": {"promptTokenCount": "x"}});
        let error = google_process_response(&answer, "m", None).unwrap_err();
        assert!(matches!(error, ModelError::Other(_)));
    }

    #[test]
    fn test_errors_from_genai() {
        let name = "gemini-3-pro-preview";
        let http = model_error_from_genai(
            GenaiError::from_details(
                400,
                json!({"error": {"code": 400, "message": "nope", "status": "INVALID_ARGUMENT"}}),
            ),
            name,
        );
        assert_eq!(http.class_name(), "ModelHTTPError");
        assert_eq!(http.status_code(), Some(400));
        assert!(http.is_model_api_error());
        assert_eq!(
            http.to_string(),
            "status_code: 400, model_name: gemini-3-pro-preview, body: {'error': {'code': 400, 'message': 'nope', 'status': 'INVALID_ARGUMENT'}}"
        );
        let ModelError::ModelHTTPError { body, .. } = &http else {
            panic!("a ModelHTTPError")
        };
        assert_eq!(
            body,
            &Some(json!({"error": {"code": 400, "message": "nope", "status": "INVALID_ARGUMENT"}}))
        );
        for code in [403u16, 404, 429, 500, 503] {
            let e = model_error_from_genai(
                GenaiError::from_details(code, json!({"error": {"code": code}})),
                name,
            );
            assert_eq!(
                (e.class_name(), e.status_code()),
                ("ModelHTTPError", Some(code))
            );
        }

        // A status below 400: ModelAPIError with the genai error's text.
        let low = GenaiError::from_details(307, json!({"message": "moved"}));
        let expected = low.to_string();
        let api = model_error_from_genai(low, name);
        assert_eq!(api.class_name(), "ModelAPIError");
        assert_eq!(api.to_string(), expected);
        assert!(api.is_model_api_error());

        // "http 200 that is not json": the JSONDecodeError itself, not a model error.
        let decode = crate::py::json::loads("upstream says hello").unwrap_err();
        let e = model_error_from_genai(GenaiError::Decode(decode), name);
        assert_eq!(e.class_name(), "JSONDecodeError");
        assert_eq!(e.to_string(), "Expecting value: line 1 column 1 (char 0)");
        assert!(!e.is_model_api_error() && !e.is_unexpected_model_behavior());

        // Any other error of the client passes as it is.
        let transport = GenaiError::Transport {
            class: "ConnectError".to_string(),
            message: "refused".to_string(),
        };
        let e = model_error_from_genai(transport, name);
        assert_eq!(
            (e.class_name(), e.to_string()),
            ("ConnectError".to_string().as_str(), "refused".to_string())
        );
        let e = model_error_from_genai(GenaiError::Config("model is required.".to_string()), name);
        assert_eq!(e.class_name(), "ValueError");
    }

    #[test]
    fn test_model_and_provider() {
        let _env = crate::py::env::isolate();
        crate::py::env::remove("GOOGLE_GEMINI_BASE_URL");
        let client = Client::new(crate::deps::genai::Auth::ApiKey("test-key".to_string())).unwrap();
        let settings = ModelSettings {
            max_tokens: Some(32768),
            ..ModelSettings::default()
        };
        let model = GoogleModel::new(
            "gemini-3-pro-preview",
            GoogleProvider::new(client),
            Some(settings.clone()),
        );
        assert_eq!(model.model_name(), "gemini-3-pro-preview");
        assert_eq!(model.settings(), Some(settings));
        assert!(!model.client().vertexai());
        assert_eq!(model.client().api_key(), Some("test-key"));
        let dynamic: &dyn Model = &model;
        assert!(dynamic.as_any().downcast_ref::<GoogleModel>().is_some());
    }
}
