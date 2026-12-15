//! `pydantic_ai.models.openai.OpenAIChatModel`: the OpenAI chat wire mapping and answer checks.
//!
//! The request side follows `OpenAIChatModel._map_messages`, `_map_tool_definition` (after the
//! `OpenAIJsonSchemaTransformer` walk that `prepare_request` runs on every tool schema) and the body the
//! OpenAI client builds. The answer side follows `_process_response`: the answer is checked the way
//! `_ChatCompletion.model_validate(response.model_dump())` checks it (pydantic's error text), then read
//! into a `ModelResponse`. The agent graph's check of an answer with nothing to act on (the token-limit
//! error, the content filter) is done here too, as the contract says.

use serde_json::{json, Map, Value};

use super::{
    generate_tool_call_id, FinishReason, LocalBoxFuture, Model, ModelError, ModelMessage,
    ModelRequestParameters, ModelRequestPart, ModelResponse, ModelResponsePart, ModelSettings,
    OpenAIProvider, RequestUsage, TextPart, ThinkingPart, ToolCallArgs, ToolCallPart,
    ToolDefinition,
};
use crate::py::exceptions::{BuiltinError, PyException};

type Dict = Map<String, Value>;

/// `self.system` of the model and `provider.name`: the word the library writes into `provider_name`.
const SYSTEM: &str = "openai";
/// The thinking tags of every OpenAI model profile.
const THINK_START: &str = "<think>";
const THINK_END: &str = "</think>";

/// What the source overrides of `OpenAIChatModel` (its subclasses CompatibleOpenAIModel and
/// CachingOpenAIModel): each method's default is the base class. A subclass in Rust is a struct that
/// holds an `OpenAIChatModel`, implements this trait, and implements `Model::request` as
/// `self.base.request_with(self, messages, model_settings, model_request_parameters)`.
pub trait OpenAIChatHooks {
    /// `_map_messages(messages, model_request_parameters, *, model_settings)`: the message list of the
    /// request body. Default: `base.map_messages(..)`.
    fn map_messages(
        &self,
        base: &OpenAIChatModel,
        messages: &[ModelMessage],
        model_request_parameters: &ModelRequestParameters,
        model_settings: Option<&ModelSettings>,
    ) -> Result<Vec<Value>, ModelError> {
        base.map_messages(messages, model_request_parameters, model_settings)
    }
    /// `_validate_completion(response)`, the part before `super()`: may repair the raw answer before
    /// the base check reads it. Default: nothing.
    fn validate_completion(&self, response: &mut Value) {
        let _ = response;
    }
    /// `_completions_create(messages, False, model_settings, model_request_parameters)`: the raw
    /// answer. Default: `base.completions_create(self, ..)`.
    fn completions_create<'a>(
        &'a self,
        base: &'a OpenAIChatModel,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<Value, ModelError>> {
        Box::pin(base.completions_create(self, messages, model_settings, model_request_parameters))
    }
}

/// The base class alone.
pub struct NoHooks;
impl OpenAIChatHooks for NoHooks {}

/// `OpenAIChatModel(model_name, provider=, settings=)`: one POST `chat/completions` per request, never
/// streamed.
pub struct OpenAIChatModel {
    model_name: String,
    provider: OpenAIProvider,
    settings: Option<ModelSettings>,
}

impl OpenAIChatModel {
    pub fn new(
        model_name: &str,
        provider: OpenAIProvider,
        settings: Option<ModelSettings>,
    ) -> OpenAIChatModel {
        OpenAIChatModel {
            model_name: model_name.to_string(),
            provider,
            settings,
        }
    }

    pub fn provider(&self) -> &OpenAIProvider {
        &self.provider
    }

    /// `model.base_url`: the provider's.
    pub fn base_url(&self) -> &str {
        self.provider.base_url()
    }

    /// `profile.openai_system_prompt_role or 'system'`: `user` for the o1-mini models, else `system`.
    fn system_prompt_role(&self) -> &'static str {
        if self.model_name.starts_with("o1-mini") {
            "user"
        } else {
            "system"
        }
    }

    /// The base `_map_messages`: the conversation as OpenAI messages, plain JSON objects with the keys
    /// in the order sent.
    pub fn map_messages(
        &self,
        messages: &[ModelMessage],
        model_request_parameters: &ModelRequestParameters,
        model_settings: Option<&ModelSettings>,
    ) -> Result<Vec<Value>, ModelError> {
        // No instructions and no file parts exist in this facade; the parameters and the settings
        // change nothing of the mapping (they are the hook's to read).
        let _ = (model_request_parameters, model_settings);
        let mut openai_messages = Vec::new();
        for message in messages {
            match message {
                ModelMessage::Request(request) => {
                    for part in &request.parts {
                        openai_messages.push(self.map_request_part(part));
                    }
                }
                ModelMessage::Response(response) => {
                    if let Some(mapped) = map_model_response(response) {
                        openai_messages.push(mapped);
                    }
                }
            }
        }
        Ok(openai_messages)
    }

    /// `_map_user_message` for one part.
    fn map_request_part(&self, part: &ModelRequestPart) -> Value {
        match part {
            ModelRequestPart::SystemPrompt(p) => {
                json!({"role": self.system_prompt_role(), "content": p.content})
            }
            ModelRequestPart::UserPrompt(p) => json!({"role": "user", "content": p.content}),
            ModelRequestPart::ToolReturn(p) => json!({
                "role": "tool",
                "tool_call_id": guard_tool_call_id(&p.tool_call_id),
                "content": p.model_response_str(),
            }),
            ModelRequestPart::RetryPrompt(p) => match p.tool_name {
                None => json!({"role": "user", "content": p.model_response()}),
                Some(_) => json!({
                    "role": "tool",
                    "tool_call_id": guard_tool_call_id(&p.tool_call_id),
                    "content": p.model_response(),
                }),
            },
        }
    }

    /// The tool definitions on the OpenAI wire.
    pub fn map_tools(&self, model_request_parameters: &ModelRequestParameters) -> Vec<Value> {
        // `model_request_parameters.tool_defs` is a dict by name: a later definition of the same name
        // takes the place of the first.
        let mut by_name: indexmap::IndexMap<&str, &ToolDefinition> = indexmap::IndexMap::new();
        for tool in &model_request_parameters.function_tools {
            by_name.insert(tool.name.as_str(), tool);
        }
        by_name
            .values()
            .map(|tool| map_tool_definition(tool))
            .collect()
    }

    /// The request body, keys in this order: `messages`, `model`, `max_completion_tokens` (only with a
    /// `max_tokens` setting), `stream: false`, `tool_choice: "auto"` and `tools` (both only with tools).
    pub fn request_body(
        &self,
        openai_messages: Vec<Value>,
        model_settings: Option<&ModelSettings>,
        model_request_parameters: &ModelRequestParameters,
    ) -> Value {
        let tools = self.map_tools(model_request_parameters);
        let mut body = Dict::new();
        body.insert("messages".to_string(), Value::Array(openai_messages));
        body.insert("model".to_string(), Value::String(self.model_name.clone()));
        // The token quirk: `max_tokens` goes out as `max_completion_tokens`; nothing else caps.
        if let Some(max_tokens) = model_settings.and_then(|s| s.max_tokens) {
            body.insert("max_completion_tokens".to_string(), Value::from(max_tokens));
        }
        body.insert("stream".to_string(), Value::Bool(false));
        if !tools.is_empty() {
            body.insert("tool_choice".to_string(), Value::String("auto".to_string()));
            body.insert("tools".to_string(), Value::Array(tools));
        }
        Value::Object(body)
    }

    /// The base `_completions_create`: `hooks.map_messages(self, ..)`, `request_body`, then
    /// `provider.post_chat_completions`.
    pub async fn completions_create<H: OpenAIChatHooks + ?Sized>(
        &self,
        hooks: &H,
        messages: &[ModelMessage],
        model_settings: Option<&ModelSettings>,
        model_request_parameters: &ModelRequestParameters,
    ) -> Result<Value, ModelError> {
        let openai_messages =
            hooks.map_messages(self, messages, model_request_parameters, model_settings)?;
        let body = self.request_body(openai_messages, model_settings, model_request_parameters);
        self.provider
            .post_chat_completions(&self.model_name, &body)
            .await
    }

    /// The base `_validate_completion`: the answer must be a full `chat.completion`.
    pub fn validate_completion(&self, response: &Value) -> Result<(), ModelError> {
        if !response.is_object() {
            return Err(expected_json_data());
        }
        // The two repairs `_process_response` makes before the check (a missing `created`, a null
        // `finish_reason` of the first choice); doing them again here changes nothing.
        let mut answer = response.clone();
        let _ = prepare_answer(&mut answer);
        let Value::Object(top) = &answer else {
            return Err(expected_json_data());
        };
        let mut checker = Checker::default();
        check_chat_completion(&mut checker, top);
        if checker.errors.is_empty() {
            Ok(())
        } else {
            Err(ModelError::unexpected(&format!(
                "Invalid response from {SYSTEM} chat completions endpoint: {}",
                validation_error_text("ChatCompletion", &checker.errors)
            )))
        }
    }

    /// `_process_response`: `hooks.validate_completion(&mut response)`, the base check, then the
    /// answer as a `ModelResponse`.
    pub fn process_response<H: OpenAIChatHooks + ?Sized>(
        &self,
        hooks: &H,
        response: Value,
        model_settings: Option<&ModelSettings>,
    ) -> Result<ModelResponse, ModelError> {
        let mut response = response;
        if !response.is_object() {
            return Err(expected_json_data());
        }
        prepare_answer(&mut response)?;
        hooks.validate_completion(&mut response);
        self.validate_completion(&response)?;

        // The check passed: `choices` is a list of objects, each with a `message` object.
        let Some(choice) = response
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        else {
            return Err(ModelError::other(BuiltinError::IndexError(
                "list index out of range".to_string(),
            )));
        };
        let empty = Dict::new();
        let message = choice
            .get("message")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let usage = openai_usage(response.get("usage"), self.base_url());
        let model_name = response
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
        let response_id = response
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string);

        // A refusal (the structured output safety filter): no parts, a content_filter finish.
        if let Some(refusal) = message
            .get("refusal")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
        {
            let mut details = provider_details(choice);
            details.shift_remove("finish_reason");
            details.insert("refusal".to_string(), Value::String(refusal.to_string()));
            let answer = ModelResponse {
                parts: Vec::new(),
                usage,
                model_name,
                finish_reason: Some(FinishReason::ContentFilter),
                provider_name: Some(SYSTEM.to_string()),
                provider_response_id: response_id,
                provider_details: Some(details),
            };
            return self.check_actionable(answer, model_settings);
        }

        let mut parts: Vec<ModelResponsePart> = Vec::new();
        if let Some(thinking) = process_thinking(message) {
            parts.push(ModelResponsePart::Thinking(thinking));
        }
        if let Some(content) = message
            .get("content")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
        {
            parts.extend(split_content_into_text_and_thinking(content));
        }
        if let Some(Value::Array(calls)) = message.get("tool_calls") {
            for call in calls {
                let Value::Object(call) = call else { continue };
                if is_custom_call(call) {
                    return Err(ModelError::other(BuiltinError::RuntimeError(
                        "Custom tool calls are not supported".to_string(),
                    )));
                }
                let function = field(call, "function");
                let text = |key: &str| {
                    function
                        .get(key)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                parts.push(ModelResponsePart::ToolCall(ToolCallPart::with_id(
                    &text("name"),
                    Some(ToolCallArgs::Json(text("arguments"))),
                    &guard_tool_call_id(id),
                )));
            }
        }

        let raw_finish = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let details = provider_details(choice);
        let answer = ModelResponse {
            parts,
            usage,
            model_name,
            finish_reason: map_finish_reason(raw_finish),
            provider_name: Some(SYSTEM.to_string()),
            provider_response_id: response_id,
            provider_details: if details.is_empty() {
                None
            } else {
                Some(details)
            },
        };
        self.check_actionable(answer, model_settings)
    }

    /// The agent graph's check of an answer with nothing to act on (no parts, or thinking only): a
    /// `length` finish is the token-limit error; no parts with a `content_filter` finish is a
    /// ContentFilterError. Every other answer is given back.
    fn check_actionable(
        &self,
        answer: ModelResponse,
        model_settings: Option<&ModelSettings>,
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
            let given = |key: &str| details.get(key).filter(|v| py_truthy(v));
            let message = if let Some(reason) = given("finish_reason") {
                format!(
                    "Content filter triggered. Finish reason: '{}'",
                    crate::py::fmt::str_value(reason)
                )
            } else if let Some(reason) = given("block_reason") {
                format!(
                    "Content filter triggered. Block reason: '{}'",
                    crate::py::fmt::str_value(reason)
                )
            } else if let Some(refusal) = given("refusal") {
                format!(
                    "Content filter triggered. Refusal: {}",
                    crate::py::fmt::repr_value(refusal)
                )
            } else {
                "Content filter triggered.".to_string()
            };
            let body = crate::py::json::dumps(
                &Value::Array(vec![self.response_dump(&answer)]),
                &crate::py::json::DumpOptions::default().compact(),
            );
            return Err(ModelError::content_filter(&message, Some(&body)));
        }
        Ok(answer)
    }

    /// `ModelMessagesTypeAdapter.dump_json([response])` of an answer without parts, the library's keys
    /// in its order; the time stamps and the run ids are left out.
    fn response_dump(&self, answer: &ModelResponse) -> Value {
        let usage = &answer.usage;
        let details: Dict = usage
            .details
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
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
            "provider_url": self.base_url(),
            "provider_details": answer.provider_details,
            "provider_response_id": answer.provider_response_id,
            "finish_reason": answer.finish_reason.map(|f| f.as_str()),
            "metadata": null,
            "state": "complete",
        })
    }

    /// The base `request`: merges the model's settings with the given ones, then
    /// `hooks.completions_create(self, ..)`, then `process_response(hooks, ..)`.
    pub async fn request_with<H: OpenAIChatHooks + ?Sized>(
        &self,
        hooks: &H,
        messages: &[ModelMessage],
        model_settings: Option<&ModelSettings>,
        model_request_parameters: &ModelRequestParameters,
    ) -> Result<ModelResponse, ModelError> {
        let merged = ModelSettings::merge(self.settings.as_ref(), model_settings);
        let response = hooks
            .completions_create(self, messages, merged.as_ref(), model_request_parameters)
            .await?;
        self.process_response(hooks, response, merged.as_ref())
    }
}

/// `request` is `request_with(&NoHooks, ..)`; `model_name()` the name given; `settings()` the settings given.
impl Model for OpenAIChatModel {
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
        Box::pin(self.request_with(&NoHooks, messages, model_settings, model_request_parameters))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// `_guard_tool_call_id`: the id, or a new `pyd_ai_..` id when it is empty.
fn guard_tool_call_id(tool_call_id: &str) -> String {
    if tool_call_id.is_empty() {
        generate_tool_call_id()
    } else {
        tool_call_id.to_string()
    }
}

/// `_MapModelResponseContext.map_assistant_message`: one assistant message, or None for an answer
/// with nothing to send back (no parts).
fn map_model_response(response: &ModelResponse) -> Option<Value> {
    let mut texts: Vec<String> = Vec::new();
    let mut thinkings: indexmap::IndexMap<String, Vec<String>> = indexmap::IndexMap::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    for part in &response.parts {
        match part {
            ModelResponsePart::Text(text) => texts.push(text.content.clone()),
            ModelResponsePart::Thinking(thinking) => {
                // 'auto' mode with no custom field: a part read from a field of this provider goes
                // back in that field; any other (from `<think>` tags, another provider) as tags.
                match thinking.id.as_deref() {
                    Some(id)
                        if !id.is_empty()
                            && id != "content"
                            && thinking.provider_name.as_deref() == Some(SYSTEM) =>
                    {
                        thinkings
                            .entry(id.to_string())
                            .or_default()
                            .push(thinking.content.clone());
                    }
                    _ => texts.push([THINK_START, thinking.content.as_str(), THINK_END].join("\n")),
                }
            }
            ModelResponsePart::ToolCall(call) => tool_calls.push(map_tool_call(call)),
        }
    }
    if texts.is_empty() && thinkings.is_empty() && tool_calls.is_empty() {
        return None;
    }
    let mut message = Dict::new();
    message.insert("role".to_string(), Value::String("assistant".to_string()));
    for (field, contents) in thinkings {
        message.insert(field, Value::String(contents.join("\n\n")));
    }
    let content = if texts.is_empty() {
        Value::Null
    } else {
        Value::String(texts.join("\n\n"))
    };
    message.insert("content".to_string(), content);
    if !tool_calls.is_empty() {
        message.insert("tool_calls".to_string(), Value::Array(tool_calls));
    }
    Some(Value::Object(message))
}

/// `_map_tool_call`.
fn map_tool_call(call: &ToolCallPart) -> Value {
    json!({
        "id": guard_tool_call_id(&call.tool_call_id),
        "type": "function",
        "function": {"name": call.tool_name, "arguments": call.args_as_json_str()},
    })
}

/// `_map_tool_definition` of the definition `_customize_tool_def` made: the schema after the
/// transformer's walk, and `strict: true` when the definition is strict (given, or found fit).
fn map_tool_definition(tool: &ToolDefinition) -> Value {
    let (parameters, strict) = customize_schema(&tool.parameters_json_schema, tool.strict);
    let mut function = Dict::new();
    function.insert("name".to_string(), Value::String(tool.name.clone()));
    function.insert(
        "description".to_string(),
        Value::String(tool.description.clone().unwrap_or_default()),
    );
    function.insert("parameters".to_string(), parameters);
    if strict {
        function.insert("strict".to_string(), Value::Bool(true));
    }
    json!({"type": "function", "function": Value::Object(function)})
}

/// `_customize_tool_def` with `OpenAIJsonSchemaTransformer`: the walked schema, and the strict flag
/// (the given one, or whether the schema was found fit for strict mode).
fn customize_schema(schema: &Value, strict: Option<bool>) -> (Value, bool) {
    let mut transformer = SchemaTransformer::new(schema, strict);
    let walked = transformer.walk();
    let strict = strict.unwrap_or(transformer.is_strict_compatible);
    (walked, strict)
}

/// The keys strict mode does not take (`_STRICT_INCOMPATIBLE_KEYS`).
const STRICT_INCOMPATIBLE_KEYS: [&str; 12] = [
    "minLength",
    "maxLength",
    "patternProperties",
    "unevaluatedProperties",
    "propertyNames",
    "minProperties",
    "maxProperties",
    "unevaluatedItems",
    "contains",
    "minContains",
    "maxContains",
    "uniqueItems",
];

/// The string formats strict mode takes (`_STRICT_COMPATIBLE_STRING_FORMATS`).
const STRICT_COMPATIBLE_STRING_FORMATS: [&str; 9] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "ipv4",
    "ipv6",
    "uuid",
];

/// `JsonSchemaTransformer` with the `transform` of `OpenAIJsonSchemaTransformer` (no inlined defs).
struct SchemaTransformer {
    schema: Value,
    strict: Option<bool>,
    is_strict_compatible: bool,
    root_ref: Option<String>,
    defs: Dict,
}

impl SchemaTransformer {
    fn new(schema: &Value, strict: Option<bool>) -> SchemaTransformer {
        let defs = match schema.get("$defs") {
            Some(Value::Object(defs)) => defs.clone(),
            _ => Dict::new(),
        };
        SchemaTransformer {
            schema: schema.clone(),
            strict,
            is_strict_compatible: true,
            root_ref: schema
                .get("$ref")
                .and_then(Value::as_str)
                .map(str::to_string),
            defs,
        }
    }

    /// `walk()`: everything but `$defs`, then the `$defs` (each walked), then the root `$ref` folded in.
    fn walk(&mut self) -> Value {
        let mut schema = self.schema.clone();
        if let Value::Object(map) = &mut schema {
            map.shift_remove("$defs");
        }
        let mut handled = self.handle(schema);
        if !self.defs.is_empty() {
            let defs: Vec<(String, Value)> = self
                .defs
                .clone()
                .into_iter()
                .map(|(k, v)| (k, self.handle(v)))
                .collect();
            if let Value::Object(map) = &mut handled {
                map.insert(
                    "$defs".to_string(),
                    Value::Object(defs.into_iter().collect()),
                );
            }
        }
        if let (Some(root_ref), Value::Object(map)) = (self.root_ref.clone(), &mut handled) {
            map.shift_remove("$ref");
            let root_key = root_ref.strip_prefix("#/$defs/").unwrap_or(&root_ref);
            if let Some(Value::Object(def)) = self.defs.get(root_key) {
                for (key, value) in def {
                    map.insert(key.clone(), value.clone());
                }
            }
        }
        handled
    }

    /// `_handle`: the members by the node's type, then `transform`.
    fn handle(&mut self, schema: Value) -> Value {
        let Value::Object(mut map) = schema else {
            return schema;
        };
        match map.get("type") {
            Some(Value::String(t)) if t == "object" => self.handle_object(&mut map),
            Some(Value::String(t)) if t == "array" => self.handle_array(&mut map),
            None | Some(Value::Null) => {
                map = self.handle_union(map, "anyOf");
                map = self.handle_union(map, "oneOf");
            }
            _ => {}
        }
        self.transform(&mut map);
        Value::Object(map)
    }

    fn handle_object(&mut self, map: &mut Dict) {
        if let Some(Value::Object(properties)) = map.get("properties") {
            if !properties.is_empty() {
                let properties = properties.clone();
                let handled: Dict = properties
                    .into_iter()
                    .map(|(k, v)| (k, self.handle(v)))
                    .collect();
                map.insert("properties".to_string(), Value::Object(handled));
            }
        }
        if let Some(additional) = map.get("additionalProperties").cloned() {
            if !additional.is_null() && !additional.is_boolean() {
                let handled = self.handle(additional);
                map.insert("additionalProperties".to_string(), handled);
            }
        }
        if let Some(Value::Object(patterns)) = map.get("patternProperties").cloned() {
            let handled: Dict = patterns
                .into_iter()
                .map(|(k, v)| (k, self.handle(v)))
                .collect();
            map.insert("patternProperties".to_string(), Value::Object(handled));
        }
    }

    fn handle_array(&mut self, map: &mut Dict) {
        if let Some(Value::Array(prefix)) = map.get("prefixItems").cloned() {
            if !prefix.is_empty() {
                let handled: Vec<Value> = prefix.into_iter().map(|v| self.handle(v)).collect();
                map.insert("prefixItems".to_string(), Value::Array(handled));
            }
        }
        if let Some(items) = map.get("items").cloned() {
            if py_truthy(&items) {
                let handled = self.handle(items);
                map.insert("items".to_string(), handled);
            }
        }
    }

    /// `_handle_union`: the members walked; the union key goes to the end (a one-member union of an
    /// object is merged into the node, the member's keys first).
    fn handle_union(&mut self, mut map: Dict, kind: &str) -> Dict {
        let Some(members) = map.shift_remove(kind) else {
            return map;
        };
        let handled: Vec<Value> = match members {
            Value::Array(items) => items.into_iter().map(|v| self.handle(v)).collect(),
            other => vec![other],
        };
        if handled.len() == 1 {
            if let Value::Object(member) = &handled[0] {
                let mut merged = member.clone();
                for (key, value) in map {
                    merged.insert(key, value);
                }
                return merged;
            }
        }
        map.insert(kind.to_string(), Value::Array(handled));
        map
    }

    /// `OpenAIJsonSchemaTransformer.transform`.
    fn transform(&mut self, map: &mut Dict) {
        map.shift_remove("title");
        map.shift_remove("$schema");
        map.shift_remove("discriminator");

        if map.contains_key("default") {
            match self.strict {
                Some(true) => {
                    map.shift_remove("default");
                }
                None => self.is_strict_compatible = false,
                Some(false) => {}
            }
        }

        if let Some(schema_ref) = map
            .get("$ref")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
        {
            if Some(schema_ref) == self.root_ref.as_deref() {
                map.insert("$ref".to_string(), Value::String("#".to_string()));
            }
            if map.len() > 1 {
                if let Some(reference) = map.shift_remove("$ref") {
                    map.insert("anyOf".to_string(), json!([{"$ref": reference}]));
                }
            }
        }

        let mut incompatible: Vec<(String, Value)> = Vec::new();
        for key in STRICT_INCOMPATIBLE_KEYS {
            if let Some(value) = map.get(key) {
                incompatible.push((key.to_string(), value.clone()));
            }
        }
        if let Some(format) = map.get("format").filter(|f| py_truthy(f)) {
            let known = format
                .as_str()
                .is_some_and(|f| STRICT_COMPATIBLE_STRING_FORMATS.contains(&f));
            if !known {
                incompatible.push(("format".to_string(), format.clone()));
            }
        }
        if let Some(Value::String(pattern)) = map.get("pattern") {
            if regex_contains_lookaround(pattern) {
                incompatible.push(("pattern".to_string(), Value::String(pattern.clone())));
            }
        }
        if !incompatible.is_empty() {
            match self.strict {
                Some(true) => {
                    let description = map.get("description").cloned();
                    let notes: Vec<String> = incompatible
                        .iter()
                        .map(|(key, value)| {
                            map.shift_remove(key);
                            format!("{key}={}", crate::py::fmt::str_value(value))
                        })
                        .collect();
                    let notes = notes.join(", ");
                    let text = match description.filter(py_truthy) {
                        Some(d) => format!("{} ({notes})", crate::py::fmt::str_value(&d)),
                        None => notes,
                    };
                    map.insert("description".to_string(), Value::String(text));
                }
                None => self.is_strict_compatible = false,
                Some(false) => {}
            }
        }

        if map.contains_key("oneOf") {
            if self.strict == Some(true) {
                if let Some(one_of) = map.shift_remove("oneOf") {
                    map.insert("anyOf".to_string(), one_of);
                }
            } else {
                self.is_strict_compatible = false;
            }
        }

        if map.get("type").and_then(Value::as_str) == Some("object") {
            if !map.contains_key("properties") {
                map.insert("properties".to_string(), Value::Object(Dict::new()));
            }
            match self.strict {
                Some(true) => {
                    map.insert("additionalProperties".to_string(), Value::Bool(false));
                    let names: Vec<Value> = match map.get("properties") {
                        Some(Value::Object(p)) => {
                            p.keys().map(|k| Value::String(k.clone())).collect()
                        }
                        _ => Vec::new(),
                    };
                    map.insert("required".to_string(), Value::Array(names));
                }
                None => {
                    match map.get("additionalProperties") {
                        None | Some(Value::Null) | Some(Value::Bool(false)) => {
                            map.insert("additionalProperties".to_string(), Value::Bool(false));
                        }
                        Some(_) => self.is_strict_compatible = false,
                    }
                    match (map.get("properties"), map.get("required")) {
                        (Some(properties), Some(required)) => {
                            let names: Vec<String> = match properties {
                                Value::Object(p) => p.keys().cloned().collect(),
                                _ => Vec::new(),
                            };
                            for name in names {
                                if !py_contains(required, &name) {
                                    self.is_strict_compatible = false;
                                }
                            }
                        }
                        _ => self.is_strict_compatible = false,
                    }
                }
                Some(false) => {}
            }
        }
    }
}

/// `_regex_contains_lookaround`: a `(?=`, `(?!`, `(?<=` or `(?<!` that is not escaped.
fn regex_contains_lookaround(pattern: &str) -> bool {
    let mut escaped = false;
    for (i, c) in pattern.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        let rest = &pattern[i..];
        if ["(?=", "(?!", "(?<=", "(?<!"]
            .iter()
            .any(|t| rest.starts_with(t))
        {
            return true;
        }
    }
    false
}

/// `name in required` for a JSON list (or the keys of an object, or a text's substring).
fn py_contains(container: &Value, name: &str) -> bool {
    match container {
        Value::Array(items) => items.iter().any(|v| v.as_str() == Some(name)),
        Value::Object(map) => map.contains_key(name),
        Value::String(s) => s.contains(name),
        _ => false,
    }
}

/// Python's truth test of a JSON value.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The usage block of an OpenAI-compatible answer, by the endpoint's base URL (the small table of
/// genai-prices 0.0.62).
pub fn openai_usage(usage: Option<&Value>, base_url: &str) -> RequestUsage {
    let Some(Value::Object(usage)) = usage else {
        return RequestUsage::default();
    };
    // `details`: the other integer fields of the block (Python's `int` takes a bool too), then those
    // of `completion_tokens_details`.
    let mut details: indexmap::IndexMap<String, i64> = indexmap::IndexMap::new();
    const COUNTS: [&str; 7] = [
        "completion_tokens",
        "prompt_tokens",
        "total_tokens",
        "completion_tokens_details",
        "prompt_tokens_details",
        "input_tokens",
        "output_tokens",
    ];
    for (key, value) in usage {
        if COUNTS.contains(&key.as_str()) {
            continue;
        }
        if let Some(n) = py_int_value(value) {
            details.insert(key.clone(), n);
        }
    }
    if let Some(Value::Object(completion)) = usage.get("completion_tokens_details") {
        for key in COMPLETION_DETAIL_FIELDS {
            if let Some(n) = completion
                .get(key)
                .filter(|v| !v.is_null())
                .and_then(|v| lax_int(v).ok())
            {
                details.insert(key.to_string(), n);
            }
        }
        for (key, value) in completion {
            if COMPLETION_DETAIL_FIELDS.contains(&key.as_str()) {
                continue;
            }
            if let Some(n) = py_int_value(value) {
                details.insert(key.clone(), n);
            }
        }
    }

    let count =
        |value: Option<&Value>| value.filter(|v| !v.is_null()).and_then(|v| lax_int(v).ok());
    let prompt_detail = |key: &str| match usage.get("prompt_tokens_details") {
        Some(Value::Object(d)) => count(d.get(key)),
        _ => None,
    };
    let tokens = |n: Option<i64>| u64::try_from(n.unwrap_or(0)).unwrap_or(0);
    let input_tokens = tokens(count(usage.get("prompt_tokens")));
    let output_tokens = tokens(count(usage.get("completion_tokens")));
    // genai-prices picks the provider whose API pattern matches the start of the URL; only three
    // of them read a chat usage block otherwise than the OpenAI rule every other URL falls back to.
    let (cache_read_tokens, cache_write_tokens) =
        if base_url.starts_with("https://api.anthropic.com") {
            // The Anthropic rule reads a top-level `cached_tokens`, which an int must be.
            (tokens(usage.get("cached_tokens").and_then(py_int_value)), 0)
        } else if base_url.starts_with("https://api.cerebras.ai") {
            (0, 0)
        } else if base_url.starts_with("https://openrouter.ai")
            || base_url.starts_with("https://api.openrouter.ai")
        {
            (
                tokens(prompt_detail("cached_tokens")),
                tokens(prompt_detail("cache_write_tokens")),
            )
        } else {
            (tokens(prompt_detail("cached_tokens")), 0)
        };
    RequestUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        details,
    }
}

/// A value Python's `isinstance(v, int)` takes: an integer or a bool.
fn py_int_value(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| n.as_u64().map(|_| i64::MAX)),
        _ => None,
    }
}

/// `UnexpectedModelBehavior` for an answer that is not a JSON object.
fn expected_json_data() -> ModelError {
    ModelError::unexpected(&format!(
        "Invalid response from {SYSTEM} chat completions endpoint, expected JSON data"
    ))
}

/// What `_process_response` does to the answer before the check: a `created` that is not given (or
/// zero, empty) becomes the time now; a missing or null `finish_reason` of the first choice becomes
/// `stop` (the Ollama workaround). Reading the first choice of `choices` that is not a list fails the
/// way Python fails on it.
fn prepare_answer(response: &mut Value) -> Result<(), ModelError> {
    let Value::Object(top) = response else {
        return Ok(());
    };
    if !py_truthy(field(top, "created")) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        top.insert("created".to_string(), Value::from(now));
    }
    let Some(choices) = top.get_mut("choices") else {
        return Ok(());
    };
    if !py_truthy(choices) {
        return Ok(());
    }
    let first = match choices {
        Value::Array(items) => &mut items[0],
        Value::String(_) => return Err(attribute_error("str")),
        Value::Number(n) => {
            let class = if n.is_f64() { "float" } else { "int" };
            return Err(ModelError::other(BuiltinError::TypeError(format!(
                "'{class}' object is not subscriptable"
            ))));
        }
        Value::Bool(_) => {
            return Err(ModelError::other(BuiltinError::TypeError(
                "'bool' object is not subscriptable".to_string(),
            )));
        }
        Value::Object(_) => return Err(ModelError::other(PyKeyError("0".to_string()))),
        Value::Null => return Ok(()),
    };
    match first {
        Value::Object(choice) => {
            if field(choice, "finish_reason").is_null() {
                choice.insert(
                    "finish_reason".to_string(),
                    Value::String("stop".to_string()),
                );
            }
            Ok(())
        }
        other if !py_truthy(other) => Ok(()),
        other => Err(attribute_error(py_type_name(other))),
    }
}

/// `AttributeError: '<class>' object has no attribute 'finish_reason'`.
fn attribute_error(class: &str) -> ModelError {
    ModelError::other(BuiltinError::AttributeError(format!(
        "'{class}' object has no attribute 'finish_reason'"
    )))
}

/// `KeyError(0)`: a key that is not a text (`str()` is the key as Python prints an int).
#[derive(Debug)]
struct PyKeyError(String);

impl std::fmt::Display for PyKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PyKeyError {}

impl PyException for PyKeyError {
    fn class_name(&self) -> &str {
        "KeyError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// `_map_provider_details`: the log probabilities when there are some, the finish reason as sent.
fn provider_details(choice: &Value) -> Dict {
    let mut details = Dict::new();
    if let Some(Value::Array(content)) = choice.get("logprobs").and_then(|lp| lp.get("content")) {
        if !content.is_empty() {
            details.insert(
                "logprobs".to_string(),
                Value::Array(content.iter().map(map_logprob).collect()),
            );
        }
    }
    if let Some(reason) = choice.get("finish_reason").filter(|r| py_truthy(r)) {
        details.insert("finish_reason".to_string(), reason.clone());
    }
    details
}

/// `_map_logprobs` of one token.
fn map_logprob(token: &Value) -> Value {
    let one = |v: &Value| {
        json!({
            "token": field_of(v, "token"),
            "bytes": field_of(v, "bytes"),
            "logprob": field_of(v, "logprob").as_f64().map_or(Value::Null, Value::from),
        })
    };
    let mut out = one(token);
    let tops: Vec<Value> = match token.get("top_logprobs") {
        Some(Value::Array(items)) => items.iter().map(one).collect(),
        _ => Vec::new(),
    };
    if let Value::Object(map) = &mut out {
        map.insert("top_logprobs".to_string(), Value::Array(tops));
    }
    out
}

fn field_of(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

/// `_CHAT_FINISH_REASON_MAP`.
fn map_finish_reason(raw: &str) -> Option<FinishReason> {
    match raw {
        "stop" => Some(FinishReason::Stop),
        "length" => Some(FinishReason::Length),
        "tool_calls" | "function_call" => Some(FinishReason::ToolCall),
        "content_filter" => Some(FinishReason::ContentFilter),
        _ => None,
    }
}

/// `_process_thinking`: the first of `reasoning`, `reasoning_content` that is a text that is not
/// empty (a value of another kind is passed over, as the library does after its warning).
fn process_thinking(message: &Dict) -> Option<ThinkingPart> {
    for name in ["reasoning", "reasoning_content"] {
        if let Some(Value::String(text)) = message.get(name) {
            if !text.is_empty() {
                return Some(ThinkingPart {
                    content: text.clone(),
                    id: Some(name.to_string()),
                    provider_name: Some(SYSTEM.to_string()),
                    ..ThinkingPart::default()
                });
            }
        }
    }
    None
}

/// `split_content_into_text_and_thinking` with the `<think>` tags: the thinking parts get the id
/// `content` and this provider's name.
fn split_content_into_text_and_thinking(content: &str) -> Vec<ModelResponsePart> {
    let mut parts = Vec::new();
    let mut rest = content.to_string();
    while let Some(start) = rest.find(THINK_START) {
        let before = rest[..start].to_string();
        rest = rest[start + THINK_START.len()..].to_string();
        if !before.is_empty() {
            parts.push(ModelResponsePart::Text(TextPart::new(&before)));
        }
        match rest.find(THINK_END) {
            Some(end) => {
                let thought = rest[..end].to_string();
                rest = rest[end + THINK_END.len()..].to_string();
                parts.push(ModelResponsePart::Thinking(ThinkingPart {
                    content: thought,
                    id: Some("content".to_string()),
                    provider_name: Some(SYSTEM.to_string()),
                    ..ThinkingPart::default()
                }));
            }
            None => {
                // The `<think>` tag is lost, as in the library.
                parts.push(ModelResponsePart::Text(TextPart::new(&rest)));
                rest.clear();
            }
        }
    }
    if !rest.is_empty() {
        parts.push(ModelResponsePart::Text(TextPart::new(&rest)));
    }
    parts
}

// ---------------------------------------------------------------------------------------------
// The answer check: `_ChatCompletion.model_validate(response.model_dump())`, pydantic's lax mode.
// ---------------------------------------------------------------------------------------------

/// A missing key reads as `None`: the OpenAI client builds the answer without checking it, and its
/// `model_dump()` writes every declared field, `None` for one the answer left out.
static NULL: Value = Value::Null;

/// The pydantic version in the error links.
const PYDANTIC_DOCS: &str = "https://errors.pydantic.dev/2.12/v/";

/// One entry of pydantic's ValidationError.
#[derive(Debug, Clone, PartialEq)]
struct LineError {
    loc: Vec<String>,
    kind: &'static str,
    msg: String,
    input: Value,
}

/// `str(ValidationError)`: `N validation error(s) for ChatCompletion` and three lines per entry.
fn validation_error_text(title: &str, errors: &[LineError]) -> String {
    let plural = if errors.len() == 1 { "" } else { "s" };
    let mut text = format!("{} validation error{plural} for {title}", errors.len());
    for e in errors {
        text.push('\n');
        text.push_str(&e.loc.join("."));
        text.push_str(&format!(
            "\n  {} [type={}, input_value={}, input_type={}]",
            e.msg,
            e.kind,
            truncated_repr(&e.input),
            py_type_name(&e.input)
        ));
        text.push_str(&format!(
            "\n    For further information visit {PYDANTIC_DOCS}{}",
            e.kind
        ));
    }
    text
}

/// pydantic's `input_value`: the repr, cut to its first 25 and last 24 characters when it is longer
/// than 50.
fn truncated_repr(value: &Value) -> String {
    let repr = crate::py::fmt::repr_value(value);
    let chars: Vec<char> = repr.chars().collect();
    if chars.len() > 50 {
        let head: String = chars[..25].iter().collect();
        let tail: String = chars[chars.len() - 24..].iter().collect();
        format!("{head}...{tail}")
    } else {
        repr
    }
}

/// `type(value).__name__` of a JSON value read by Python.
fn py_type_name(value: &Value) -> &'static str {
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

/// Why a value is not an `int` in lax mode: pydantic's type and message.
type Refusal = (&'static str, &'static str);

const INT_TYPE: Refusal = ("int_type", "Input should be a valid integer");
const INT_PARSING: Refusal = (
    "int_parsing",
    "Input should be a valid integer, unable to parse string as an integer",
);
const INT_FROM_FLOAT: Refusal = (
    "int_from_float",
    "Input should be a valid integer, got a number with a fractional part",
);
const INT_PARSING_SIZE: Refusal = (
    "int_parsing_size",
    "Unable to parse input string as an integer, exceeded maximum size",
);
const FLOAT_TYPE: Refusal = ("float_type", "Input should be a valid number");
const FLOAT_PARSING: Refusal = (
    "float_parsing",
    "Input should be a valid number, unable to parse string as a number",
);
const STRING_TYPE: Refusal = ("string_type", "Input should be a valid string");
const LIST_TYPE: Refusal = ("list_type", "Input should be a valid list");

/// pydantic's lax `int`: an integer, a bool, a float without a fraction (within 64 bits), or a text
/// of ASCII digits (spaces around, a sign, `_` between digits and a `.0..` end allowed). Integers
/// beyond 64 bits are kept at the nearest bound.
fn lax_int(value: &Value) -> Result<i64, Refusal> {
    match value {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if n.as_u64().is_some() {
                Ok(i64::MAX)
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.fract() != 0.0 {
                    Err(INT_FROM_FLOAT)
                } else if f >= 9.223_372_036_854_775_807e18 || f < -9.223_372_036_854_775_808e18 {
                    Err(INT_PARSING_SIZE)
                } else {
                    // The value is whole and within the i64 range: the cast is exact.
                    Ok(f as i64)
                }
            }
        }
        Value::String(text) => parse_int_text(text).ok_or(INT_PARSING),
        _ => Err(INT_TYPE),
    }
}

/// pydantic-core's `str_as_int`: see `lax_int`.
fn parse_int_text(text: &str) -> Option<i64> {
    let mut s = text.trim();
    if let Some((whole, fraction)) = s.split_once('.') {
        if !fraction.chars().all(|c| c == '0') {
            return None;
        }
        s = whole;
    }
    let (negative, digits) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i64 = 0;
    for c in digits.chars() {
        if c == '_' {
            continue;
        }
        let d = c.to_digit(10).filter(|_| c.is_ascii_digit())?;
        value = value.saturating_mul(10).saturating_add(i64::from(d));
    }
    Some(if negative {
        value.saturating_neg()
    } else {
        value
    })
}

/// pydantic's lax `float`: a number, a bool, or a text that parses as a number.
fn lax_float(value: &Value) -> Result<f64, Refusal> {
    match value {
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => Ok(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => {
            let t = text.trim().replace('_', "");
            match t.to_ascii_lowercase().as_str() {
                "inf" | "+inf" | "infinity" | "+infinity" => Ok(f64::INFINITY),
                "-inf" | "-infinity" => Ok(f64::NEG_INFINITY),
                "nan" | "+nan" | "-nan" => Ok(f64::NAN),
                other => other.parse::<f64>().map_err(|_| FLOAT_PARSING),
            }
        }
        _ => Err(FLOAT_TYPE),
    }
}

/// The location of a field: the path so far and one more step.
fn at(loc: &[String], step: impl Into<String>) -> Vec<String> {
    let mut out = loc.to_vec();
    out.push(step.into());
    out
}

/// The field of a dumped model: missing reads as `None`.
fn field<'v>(map: &'v Dict, key: &str) -> &'v Value {
    map.get(key).unwrap_or(&NULL)
}

/// Collects the entries of one check, field by field in the order the models declare them.
#[derive(Default)]
struct Checker {
    errors: Vec<LineError>,
}

impl Checker {
    fn push(&mut self, loc: Vec<String>, refusal: Refusal, input: &Value) {
        self.push_msg(loc, refusal.0, refusal.1.to_string(), input);
    }

    fn push_msg(&mut self, loc: Vec<String>, kind: &'static str, msg: String, input: &Value) {
        self.errors.push(LineError {
            loc,
            kind,
            msg,
            input: input.clone(),
        });
    }

    /// A field that is absent from a dumped model (`Field required`, the input is the whole model).
    fn missing(&mut self, loc: Vec<String>, model: &Dict) {
        self.push_msg(
            loc,
            "missing",
            "Field required".to_string(),
            &Value::Object(model.clone()),
        );
    }

    fn string(&mut self, loc: Vec<String>, value: &Value, optional: bool) {
        match value {
            Value::String(_) => {}
            Value::Null if optional => {}
            other => self.push(loc, STRING_TYPE, other),
        }
    }

    fn int(&mut self, loc: Vec<String>, value: &Value, optional: bool) {
        if value.is_null() {
            if !optional {
                self.push(loc, INT_TYPE, value);
            }
            return;
        }
        if let Err(refusal) = lax_int(value) {
            self.push(loc, refusal, value);
        }
    }

    fn float(&mut self, loc: Vec<String>, value: &Value) {
        if value.is_null() {
            self.push(loc, FLOAT_TYPE, value);
            return;
        }
        if let Err(refusal) = lax_float(value) {
            self.push(loc, refusal, value);
        }
    }

    /// A `Literal[..]` of texts: `Input should be 'a', 'b' or 'c'`.
    fn literal(&mut self, loc: Vec<String>, value: &Value, allowed: &[&str], optional: bool) {
        if value.is_null() && optional {
            return;
        }
        if value.as_str().is_some_and(|s| allowed.contains(&s)) {
            return;
        }
        let quoted: Vec<String> = allowed
            .iter()
            .map(|a| crate::py::fmt::repr_str(a))
            .collect();
        let expected = match quoted.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
            _ => quoted.join(""),
        };
        self.push_msg(
            loc,
            "literal_error",
            format!("Input should be {expected}"),
            value,
        );
    }

    /// A field that holds a model: a dict is checked by `check`, anything else is `model_type`.
    fn model(
        &mut self,
        loc: Vec<String>,
        value: &Value,
        class: &str,
        optional: bool,
        check: impl FnOnce(&mut Checker, &[String], &Dict),
    ) {
        match value {
            Value::Object(map) => check(self, &loc, map),
            Value::Null if optional => {}
            other => self.push_msg(
                loc,
                "model_type",
                format!("Input should be a valid dictionary or instance of {class}"),
                other,
            ),
        }
    }

    /// A field that holds a list: each item is checked by `item` with its index in the location.
    fn list(
        &mut self,
        loc: Vec<String>,
        value: &Value,
        optional: bool,
        mut item: impl FnMut(&mut Checker, Vec<String>, &Value),
    ) {
        match value {
            Value::Array(items) => {
                for (i, v) in items.iter().enumerate() {
                    item(self, at(&loc, i.to_string()), v);
                }
            }
            Value::Null if optional => {}
            other => self.push(loc, LIST_TYPE, other),
        }
    }
}

/// The words `finish_reason` may hold.
const FINISH_REASONS: [&str; 5] = [
    "stop",
    "length",
    "tool_calls",
    "content_filter",
    "function_call",
];

/// `ChatCompletion` (pydantic-ai's `_ChatCompletion`: `service_tier` any text).
fn check_chat_completion(c: &mut Checker, top: &Dict) {
    let root: Vec<String> = Vec::new();
    c.string(at(&root, "id"), field(top, "id"), false);
    c.list(
        at(&root, "choices"),
        field(top, "choices"),
        false,
        |c, loc, item| {
            c.model(loc, item, "Choice", false, check_choice);
        },
    );
    c.int(at(&root, "created"), field(top, "created"), false);
    c.string(at(&root, "model"), field(top, "model"), false);
    c.literal(
        at(&root, "object"),
        field(top, "object"),
        &["chat.completion"],
        false,
    );
    c.string(at(&root, "service_tier"), field(top, "service_tier"), true);
    c.string(
        at(&root, "system_fingerprint"),
        field(top, "system_fingerprint"),
        true,
    );
    c.model(
        at(&root, "usage"),
        field(top, "usage"),
        "CompletionUsage",
        true,
        check_usage,
    );
}

/// `Choice`: finish_reason, index, logprobs, message.
fn check_choice(c: &mut Checker, loc: &[String], choice: &Dict) {
    c.literal(
        at(loc, "finish_reason"),
        field(choice, "finish_reason"),
        &FINISH_REASONS,
        false,
    );
    c.int(at(loc, "index"), field(choice, "index"), false);
    c.model(
        at(loc, "logprobs"),
        field(choice, "logprobs"),
        "ChoiceLogprobs",
        true,
        |c, loc, lp| {
            for key in ["content", "refusal"] {
                c.list(at(loc, key), field(lp, key), true, |c, loc, item| {
                    c.model(
                        loc,
                        item,
                        "ChatCompletionTokenLogprob",
                        false,
                        |c, loc, token| {
                            c.string(at(loc, "token"), field(token, "token"), false);
                            check_bytes(c, at(loc, "bytes"), field(token, "bytes"));
                            c.float(at(loc, "logprob"), field(token, "logprob"));
                            c.list(
                                at(loc, "top_logprobs"),
                                field(token, "top_logprobs"),
                                false,
                                |c, loc, top| {
                                    c.model(loc, top, "TopLogprob", false, |c, loc, top| {
                                        c.string(at(loc, "token"), field(top, "token"), false);
                                        check_bytes(c, at(loc, "bytes"), field(top, "bytes"));
                                        c.float(at(loc, "logprob"), field(top, "logprob"));
                                    });
                                },
                            );
                        },
                    );
                });
            }
        },
    );
    c.model(
        at(loc, "message"),
        field(choice, "message"),
        "ChatCompletionMessage",
        false,
        check_message,
    );
}

/// `Optional[List[int]]`.
fn check_bytes(c: &mut Checker, loc: Vec<String>, value: &Value) {
    c.list(loc, value, true, |c, loc, item| c.int(loc, item, false));
}

/// `ChatCompletionMessage`: content, refusal, role, annotations, audio, function_call, tool_calls.
fn check_message(c: &mut Checker, loc: &[String], message: &Dict) {
    c.string(at(loc, "content"), field(message, "content"), true);
    c.string(at(loc, "refusal"), field(message, "refusal"), true);
    c.literal(
        at(loc, "role"),
        field(message, "role"),
        &["assistant"],
        false,
    );
    c.list(
        at(loc, "annotations"),
        field(message, "annotations"),
        true,
        |c, loc, item| {
            c.model(loc, item, "Annotation", false, |c, loc, annotation| {
                c.literal(
                    at(loc, "type"),
                    field(annotation, "type"),
                    &["url_citation"],
                    false,
                );
                c.model(
                    at(loc, "url_citation"),
                    field(annotation, "url_citation"),
                    "AnnotationURLCitation",
                    false,
                    |c, loc, citation| {
                        c.int(at(loc, "end_index"), field(citation, "end_index"), false);
                        c.int(
                            at(loc, "start_index"),
                            field(citation, "start_index"),
                            false,
                        );
                        c.string(at(loc, "title"), field(citation, "title"), false);
                        c.string(at(loc, "url"), field(citation, "url"), false);
                    },
                );
            });
        },
    );
    c.model(
        at(loc, "audio"),
        field(message, "audio"),
        "ChatCompletionAudio",
        true,
        |c, loc, audio| {
            c.string(at(loc, "id"), field(audio, "id"), false);
            c.string(at(loc, "data"), field(audio, "data"), false);
            c.int(at(loc, "expires_at"), field(audio, "expires_at"), false);
            c.string(at(loc, "transcript"), field(audio, "transcript"), false);
        },
    );
    c.model(
        at(loc, "function_call"),
        field(message, "function_call"),
        "FunctionCall",
        true,
        |c, loc, call| {
            c.string(at(loc, "arguments"), field(call, "arguments"), false);
            c.string(at(loc, "name"), field(call, "name"), false);
        },
    );
    c.list(
        at(loc, "tool_calls"),
        field(message, "tool_calls"),
        true,
        check_tool_call,
    );
}

/// The two members of the tool-call union, as pydantic names them in a location.
const FUNCTION_TOOL_CALL: &str = "ChatCompletionMessageFunctionToolCall";
const CUSTOM_TOOL_CALL: &str = "ChatCompletionMessageCustomToolCall";

/// Whether a tool call is read as the custom kind (the OpenAI client picks the member by `type`).
fn is_custom_call(call: &Dict) -> bool {
    call.get("type").and_then(Value::as_str) == Some("custom")
}

/// A tool call as the OpenAI client's `model_dump()` writes it: the declared fields of the member it
/// was built as (`None` for a missing one), the inner object likewise, then the other keys.
fn dump_tool_call(call: &Dict) -> Dict {
    let (inner_key, inner_fields): (&str, [&str; 2]) = if is_custom_call(call) {
        ("custom", ["input", "name"])
    } else {
        ("function", ["arguments", "name"])
    };
    let inner = match call.get(inner_key) {
        Some(Value::Object(map)) => Value::Object(dump_fields(map, &inner_fields)),
        Some(other) => other.clone(),
        None => Value::Null,
    };
    let mut out = Dict::new();
    out.insert("id".to_string(), field(call, "id").clone());
    out.insert(inner_key.to_string(), inner);
    out.insert("type".to_string(), field(call, "type").clone());
    for (key, value) in call {
        if !out.contains_key(key) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// The declared fields first (`None` when missing), then the other keys.
fn dump_fields(map: &Dict, declared: &[&str]) -> Dict {
    let mut out = Dict::new();
    for key in declared {
        out.insert((*key).to_string(), field(map, key).clone());
    }
    for (key, value) in map {
        if !out.contains_key(key) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// One item of `tool_calls`: pydantic's smart union of the function and the custom member. When
/// neither takes the item, the entries of both are given, the function member's first.
fn check_tool_call(c: &mut Checker, loc: Vec<String>, item: &Value) {
    let Value::Object(call) = item else {
        for class in [FUNCTION_TOOL_CALL, CUSTOM_TOOL_CALL] {
            c.push_msg(
                at(&loc, class),
                "model_type",
                format!("Input should be a valid dictionary or instance of {class}"),
                item,
            );
        }
        return;
    };
    let dumped = dump_tool_call(call);
    let mut function = Checker::default();
    check_call_member(
        &mut function,
        &at(&loc, FUNCTION_TOOL_CALL),
        &dumped,
        "function",
        "Function",
        ["arguments", "name"],
    );
    if function.errors.is_empty() {
        return;
    }
    let mut custom = Checker::default();
    check_call_member(
        &mut custom,
        &at(&loc, CUSTOM_TOOL_CALL),
        &dumped,
        "custom",
        "Custom",
        ["input", "name"],
    );
    if custom.errors.is_empty() {
        return;
    }
    c.errors.extend(function.errors);
    c.errors.extend(custom.errors);
}

/// One member of the union: `id`, the inner model (`function` / `custom`), `type`.
fn check_call_member(
    c: &mut Checker,
    loc: &[String],
    call: &Dict,
    kind: &str,
    class: &str,
    inner_fields: [&str; 2],
) {
    c.string(at(loc, "id"), field(call, "id"), false);
    match call.get(kind) {
        None => c.missing(at(loc, kind), call),
        Some(value) => c.model(at(loc, kind), value, class, false, |c, loc, inner| {
            for key in inner_fields {
                c.string(at(loc, key), field(inner, key), false);
            }
        }),
    }
    c.literal(at(loc, "type"), field(call, "type"), &[kind], false);
}

/// `CompletionUsage`: the three counts, then the two detail blocks.
fn check_usage(c: &mut Checker, loc: &[String], usage: &Dict) {
    for key in ["completion_tokens", "prompt_tokens", "total_tokens"] {
        c.int(at(loc, key), field(usage, key), false);
    }
    c.model(
        at(loc, "completion_tokens_details"),
        field(usage, "completion_tokens_details"),
        "CompletionTokensDetails",
        true,
        |c, loc, details| {
            for key in COMPLETION_DETAIL_FIELDS {
                c.int(at(loc, key), field(details, key), true);
            }
        },
    );
    c.model(
        at(loc, "prompt_tokens_details"),
        field(usage, "prompt_tokens_details"),
        "PromptTokensDetails",
        true,
        |c, loc, details| {
            for key in ["audio_tokens", "cached_tokens"] {
                c.int(at(loc, key), field(details, key), true);
            }
        },
    );
}

/// The declared fields of `CompletionTokensDetails`, in order.
const COMPLETION_DETAIL_FIELDS: [&str; 4] = [
    "accepted_prediction_tokens",
    "audio_tokens",
    "reasoning_tokens",
    "rejected_prediction_tokens",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::pydantic_ai::{
        ModelRequest, RetryContent, RetryPromptPart, SystemPromptPart, ToolReturnPart,
        UserPromptPart,
    };
    use crate::py::json::{dumps, DumpOptions};
    use std::cell::RefCell;

    const SYSTEM_PROMPT: &str = "You are a documentation writer.";
    const PROMPT: &str = "Document module x.";
    const READ_RETURN: &str =
        "# Component a.py::A:\nclass A: pass\n\n\n# Component b.py::B:\nnot found\n\n";

    /// Compact JSON text, not ASCII-escaped: key order is part of what is compared.
    fn text(value: &Value) -> String {
        dumps(value, &DumpOptions::default().compact().unicode())
    }

    fn texts(values: &[Value]) -> String {
        text(&Value::Array(values.to_vec()))
    }

    fn provider(base: &str) -> OpenAIProvider {
        OpenAIProvider::new(Some(base), Some("test-key")).expect("a key is given")
    }

    fn model(name: &str, settings: Option<ModelSettings>) -> OpenAIChatModel {
        OpenAIChatModel::new(name, provider("http://x.example/v1"), settings)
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
                    "type": "array"
                }},
                "required": ["component_ids"],
                "type": "object"
            }),
            strict: None,
        }
    }

    fn params(tools: Vec<ToolDefinition>) -> ModelRequestParameters {
        ModelRequestParameters {
            function_tools: tools,
        }
    }

    fn first_request() -> ModelMessage {
        ModelMessage::Request(ModelRequest::new(vec![
            ModelRequestPart::SystemPrompt(SystemPromptPart::new(SYSTEM_PROMPT)),
            ModelRequestPart::UserPrompt(UserPromptPart::new(PROMPT)),
        ]))
    }

    fn answer_with(parts: Vec<ModelResponsePart>) -> ModelMessage {
        ModelMessage::Response(ModelResponse::new(parts))
    }

    fn call(name: &str, args: &str, id: &str) -> ModelResponsePart {
        ModelResponsePart::ToolCall(ToolCallPart::with_id(
            name,
            Some(ToolCallArgs::Json(args.to_string())),
            id,
        ))
    }

    fn tool_return(name: &str, content: &str, id: &str) -> ModelMessage {
        ModelMessage::Request(ModelRequest::new(vec![ModelRequestPart::ToolReturn(
            ToolReturnPart::new(name, content, id),
        )]))
    }

    /// The answer of the probe's local server: `completion(message, finish, usage)`.
    fn completion(message: Value, finish: &str) -> Value {
        let mut msg = json!({"role": "assistant"});
        if let (Value::Object(m), Value::Object(extra)) = (&mut msg, message) {
            m.extend(extra);
        }
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "created": 1700000000,
            "model": "served-model",
            "choices": [{"index": 0, "message": msg, "finish_reason": finish}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120},
        })
    }

    #[test]
    fn test_map_messages_matches_probe() {
        let m = model("main-model", None);
        let p = params(vec![read_tool()]);

        // "tool call then text": the second request.
        let conversation = vec![
            first_request(),
            answer_with(vec![call(
                "read_code_components",
                r##"{"component_ids": ["a.py::A", "b.py::B"]}"##,
                "call_1",
            )]),
            tool_return("read_code_components", READ_RETURN, "call_1"),
        ];
        let mapped = m.map_messages(&conversation, &p, None).unwrap();
        assert_eq!(
            texts(&mapped),
            r##"[{"role":"system","content":"You are a documentation writer."},{"role":"user","content":"Document module x."},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"read_code_components","arguments":"{\"component_ids\": [\"a.py::A\", \"b.py::B\"]}"}}]},{"role":"tool","tool_call_id":"call_1","content":"# Component a.py::A:\nclass A: pass\n\n\n# Component b.py::B:\nnot found\n\n"}]"##
        );

        // "text with two tool calls": text next to the calls, two returns in call order.
        let conversation = vec![
            first_request(),
            answer_with(vec![
                ModelResponsePart::Text(TextPart::new("Let me read.")),
                call(
                    "read_code_components",
                    r##"{"component_ids": ["a.py::A"]}"##,
                    "call_a",
                ),
                call(
                    "read_code_components",
                    r##"{"component_ids": []}"##,
                    "call_b",
                ),
            ]),
            ModelMessage::Request(ModelRequest::new(vec![
                ModelRequestPart::ToolReturn(ToolReturnPart::new(
                    "read_code_components",
                    "# Component a.py::A:\nclass A: pass\n\n",
                    "call_a",
                )),
                ModelRequestPart::ToolReturn(ToolReturnPart::new(
                    "read_code_components",
                    "",
                    "call_b",
                )),
            ])),
        ];
        let mapped = m.map_messages(&conversation, &p, None).unwrap();
        assert_eq!(
            text(&mapped[2]),
            r##"{"role":"assistant","content":"Let me read.","tool_calls":[{"id":"call_a","type":"function","function":{"name":"read_code_components","arguments":"{\"component_ids\": [\"a.py::A\"]}"}},{"id":"call_b","type":"function","function":{"name":"read_code_components","arguments":"{\"component_ids\": []}"}}]}"##
        );
        assert_eq!(
            text(&mapped[3]),
            r##"{"role":"tool","tool_call_id":"call_a","content":"# Component a.py::A:\nclass A: pass\n\n"}"##
        );
        assert_eq!(
            text(&mapped[4]),
            r##"{"role":"tool","tool_call_id":"call_b","content":""}"##
        );

        // "reminder run with message_history": the history, then the new user prompt only.
        let conversation = vec![
            first_request(),
            answer_with(vec![ModelResponsePart::Text(TextPart::new(
                "Here is the documentation: ...",
            ))]),
            ModelMessage::Request(ModelRequest::new(vec![ModelRequestPart::UserPrompt(
                UserPromptPart::new("You finished without creating `x.md`."),
            )])),
        ];
        assert_eq!(
            texts(&m.map_messages(&conversation, &p, None).unwrap()),
            r##"[{"role":"system","content":"You are a documentation writer."},{"role":"user","content":"Document module x."},{"role":"assistant","content":"Here is the documentation: ..."},{"role":"user","content":"You finished without creating `x.md`."}]"##
        );

        // "unknown tool": a rejected call goes back as a tool message; "empty content then text": an
        // answer without parts and an empty request add nothing.
        let conversation = vec![
            first_request(),
            answer_with(vec![call("write_file", r##"{"p": 1}"##, "call_u")]),
            ModelMessage::Request(ModelRequest::new(vec![ModelRequestPart::RetryPrompt(
                RetryPromptPart::new(
                    RetryContent::Text(
                        "Unknown tool name: 'write_file'. Available tools: 'read_code_components'"
                            .to_string(),
                    ),
                    Some("write_file"),
                    Some("call_u"),
                ),
            )])),
            answer_with(vec![]),
            ModelMessage::Request(ModelRequest::new(vec![])),
            ModelMessage::Request(ModelRequest::new(vec![ModelRequestPart::RetryPrompt(
                RetryPromptPart::new(
                    RetryContent::Text("Please return text or call a tool.".to_string()),
                    None,
                    None,
                ),
            )])),
        ];
        let mapped = m.map_messages(&conversation, &p, None).unwrap();
        assert_eq!(mapped.len(), 5);
        assert_eq!(
            text(&mapped[3]),
            r##"{"role":"tool","tool_call_id":"call_u","content":"Unknown tool name: 'write_file'. Available tools: 'read_code_components'\n\nFix the errors and try again."}"##
        );
        assert_eq!(
            text(&mapped[4]),
            r##"{"role":"user","content":"Validation feedback:\nPlease return text or call a tool.\n\nFix the errors and try again."}"##
        );

        // The system role is `system` for every probed model name; o1-mini takes `user`.
        for name in [
            "gpt-4o",
            "gpt-5",
            "o3-mini",
            "claude-sonnet-4-5",
            "deepseek-chat",
            "glm-4.6",
        ] {
            let mapped = model(name, None)
                .map_messages(&[first_request()], &p, None)
                .unwrap();
            assert_eq!(mapped[0]["role"], "system", "{name}");
        }
        let mapped = model("o1-mini", None)
            .map_messages(&[first_request()], &p, None)
            .unwrap();
        assert_eq!(
            text(&mapped[0]),
            r##"{"role":"user","content":"You are a documentation writer."}"##
        );

        // A tool call or a return without an id gets a `pyd_ai_` one.
        let conversation = vec![
            answer_with(vec![call("t", "", "")]),
            tool_return("t", "x", ""),
        ];
        let mapped = m.map_messages(&conversation, &p, None).unwrap();
        let id = mapped[0]["tool_calls"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(id.starts_with("pyd_ai_") && id.len() == 39, "{id}");
        assert_eq!(mapped[0]["tool_calls"][0]["function"]["arguments"], "{}");
        assert!(mapped[1]["tool_call_id"]
            .as_str()
            .unwrap()
            .starts_with("pyd_ai_"));
    }

    #[test]
    fn test_thinking_round_trip() {
        let m = model("main-model", Some(ModelSettings::max_tokens(32768)));
        let p = params(vec![read_tool()]);
        let read_a = r##"{"component_ids": ["a.py::A"]}"##;

        // "reasoning_content round trip": kept as a thinking part, sent back in its field.
        let raw = completion(
            json!({"content": null, "reasoning_content": "I should read A.", "tool_calls": [
                {"id": "call_r", "type": "function", "function": {"name": "read_code_components", "arguments": read_a}}]}),
            "tool_calls",
        );
        let answer = m.process_response(&NoHooks, raw, None).unwrap();
        assert_eq!(
            answer.parts,
            vec![
                ModelResponsePart::Thinking(ThinkingPart {
                    content: "I should read A.".to_string(),
                    id: Some("reasoning_content".to_string()),
                    provider_name: Some("openai".to_string()),
                    ..ThinkingPart::default()
                }),
                call("read_code_components", read_a, "call_r"),
            ]
        );
        assert_eq!(answer.finish_reason, Some(FinishReason::ToolCall));
        let conversation = vec![
            first_request(),
            ModelMessage::Response(answer),
            tool_return(
                "read_code_components",
                "# Component a.py::A:\nclass A: pass\n\n",
                "call_r",
            ),
        ];
        let mapped = m.map_messages(&conversation, &p, None).unwrap();
        assert_eq!(
            text(&mapped[2]),
            r##"{"role":"assistant","reasoning_content":"I should read A.","content":null,"tool_calls":[{"id":"call_r","type":"function","function":{"name":"read_code_components","arguments":"{\"component_ids\": [\"a.py::A\"]}"}}]}"##
        );

        // "think tags in content round trip": a thinking part of id `content`, sent back as tags.
        let raw = completion(
            json!({"content": "<think>I should read A.</think>Reading.", "tool_calls": [
                {"id": "call_t", "type": "function", "function": {"name": "read_code_components", "arguments": read_a}}]}),
            "tool_calls",
        );
        let answer = m.process_response(&NoHooks, raw, None).unwrap();
        assert_eq!(
            answer.parts,
            vec![
                ModelResponsePart::Thinking(ThinkingPart {
                    content: "I should read A.".to_string(),
                    id: Some("content".to_string()),
                    provider_name: Some("openai".to_string()),
                    ..ThinkingPart::default()
                }),
                ModelResponsePart::Text(TextPart::new("Reading.")),
                call("read_code_components", read_a, "call_t"),
            ]
        );
        let mapped = m
            .map_messages(&[first_request(), ModelMessage::Response(answer)], &p, None)
            .unwrap();
        assert_eq!(
            text(&mapped[2]),
            r##"{"role":"assistant","content":"<think>\nI should read A.\n</think>\n\nReading.","tool_calls":[{"id":"call_t","type":"function","function":{"name":"read_code_components","arguments":"{\"component_ids\": [\"a.py::A\"]}"}}]}"##
        );

        // `reasoning` wins over `reasoning_content`; a value that is not a text is passed over.
        let raw = completion(
            json!({"content": "x", "reasoning": "R1", "reasoning_content": "R2"}),
            "stop",
        );
        let answer = m.process_response(&NoHooks, raw, None).unwrap();
        assert!(
            matches!(&answer.parts[0], ModelResponsePart::Thinking(t) if t.content == "R1" && t.id.as_deref() == Some("reasoning"))
        );
        let raw = completion(
            json!({"content": "x", "reasoning": {"a": 1}, "reasoning_content": "R"}),
            "stop",
        );
        let answer = m.process_response(&NoHooks, raw, None).unwrap();
        assert!(
            matches!(&answer.parts[0], ModelResponsePart::Thinking(t) if t.content == "R" && t.id.as_deref() == Some("reasoning_content"))
        );

        // The tag splitter, case by case (the old library's parts).
        let kinds = |content: &str| -> Vec<(String, String)> {
            split_content_into_text_and_thinking(content)
                .into_iter()
                .map(|p| match p {
                    ModelResponsePart::Text(t) => ("text".to_string(), t.content),
                    ModelResponsePart::Thinking(t) => ("thinking".to_string(), t.content),
                    ModelResponsePart::ToolCall(_) => ("call".to_string(), String::new()),
                })
                .collect()
        };
        let pairs = |items: &[(&str, &str)]| -> Vec<(String, String)> {
            items
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        assert_eq!(
            kinds("pre <think>a</think> mid <think>b</think> post"),
            pairs(&[
                ("text", "pre "),
                ("thinking", "a"),
                ("text", " mid "),
                ("thinking", "b"),
                ("text", " post")
            ])
        );
        assert_eq!(kinds("<think>unclosed"), pairs(&[("text", "unclosed")]));
        assert_eq!(
            kinds("\n<think>\nT\n</think>\n\nText"),
            pairs(&[("text", "\n"), ("thinking", "\nT\n"), ("text", "\n\nText")])
        );

        // A thinking part of another provider (or without an id) goes back as tags; two answers'
        // texts are joined with a blank line.
        let foreign = ModelResponse::new(vec![
            ModelResponsePart::Thinking(ThinkingPart {
                content: "T".to_string(),
                id: Some("thought".to_string()),
                provider_name: Some("google".to_string()),
                ..ThinkingPart::default()
            }),
            ModelResponsePart::Text(TextPart::new("A")),
            ModelResponsePart::Text(TextPart::new("B")),
        ]);
        let mapped = m
            .map_messages(&[ModelMessage::Response(foreign)], &p, None)
            .unwrap();
        assert_eq!(
            text(&mapped[0]),
            r##"{"role":"assistant","content":"<think>\nT\n</think>\n\nA\n\nB"}"##
        );
    }

    /// The fixture of the tool tests: the three tools as defined and as sent (probe tool_definitions.py),
    /// and the old library's schema transformer on a few schemas.
    fn tools_fixture() -> Value {
        serde_json::from_str(include_str!("testdata/openai_chat_tools.json"))
            .expect("the fixture is JSON")
    }

    #[test]
    fn test_tool_definitions_on_the_wire() {
        let fixture = tools_fixture();
        let definitions: Vec<ToolDefinition> = fixture["definitions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| ToolDefinition {
                name: d["name"].as_str().unwrap().to_string(),
                description: d["description"].as_str().map(str::to_string),
                parameters_json_schema: d["parameters_json_schema"].clone(),
                strict: None,
            })
            .collect();
        let m = model("gpt-4o", Some(ModelSettings::max_tokens(32768)));
        let sent = m.map_tools(&params(definitions.clone()));
        assert_eq!(texts(&sent), text(&fixture["tools_as_sent"]));

        // A leaf agent sends the first two only; no tools: no `tools` and no `tool_choice` key.
        let leaf = m.map_tools(&params(definitions[..2].to_vec()));
        assert_eq!(leaf.len(), 2);
        assert!(m.map_tools(&params(vec![])).is_empty());

        // A tool without parameters: no strict key, `description` "".
        let plain = ToolDefinition {
            name: "delegate".to_string(),
            description: None,
            parameters_json_schema: json!({"additionalProperties": false, "properties": {}, "type": "object"}),
            strict: None,
        };
        assert_eq!(
            texts(&m.map_tools(&params(vec![plain]))),
            r##"[{"type":"function","function":{"name":"delegate","description":"","parameters":{"additionalProperties":false,"properties":{},"type":"object"}}}]"##
        );

        // The transformer against the old library, schema by schema.
        for (name, case) in fixture["transformer"].as_object().unwrap() {
            let strict = case["strict"].as_bool();
            let (walked, is_strict) = customize_schema(&case["in"], strict);
            assert_eq!(text(&walked), text(&case["out"]), "{name}");
            let expected_strict = strict.unwrap_or(case["compatible"].as_bool().unwrap());
            assert_eq!(is_strict, expected_strict, "{name}");
        }

        // A name given twice is sent once, at its first place, with the later definition.
        let mut second = read_tool();
        second.description = Some("later".to_string());
        let sent = m.map_tools(&params(vec![read_tool(), plain_tool("b"), second]));
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["function"]["description"], "later");
    }

    fn plain_tool(name: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: None,
            parameters_json_schema: json!({"additionalProperties": false, "properties": {}, "type": "object"}),
            strict: None,
        }
    }

    #[test]
    fn test_request_body_token_quirk() {
        // "one request as sent": the raw body, byte for byte.
        let m = model("main-model", Some(ModelSettings::max_tokens(32768)));
        let p = params(vec![read_tool()]);
        let messages = m.map_messages(&[first_request()], &p, None).unwrap();
        let body = m.request_body(messages, Some(&ModelSettings::max_tokens(32768)), &p);
        assert_eq!(
            text(&body),
            r##"{"messages":[{"role":"system","content":"You are a documentation writer."},{"role":"user","content":"Document module x."}],"model":"main-model","max_completion_tokens":32768,"stream":false,"tool_choice":"auto","tools":[{"type":"function","function":{"name":"read_code_components","description":"Read the code of a given list of component ids","parameters":{"additionalProperties":false,"properties":{"component_ids":{"description":"The ids of the components to read","items":{"type":"string"},"type":"array"}},"required":["component_ids"],"type":"object"},"strict":true}}]}"##
        );

        // "body keys for settings=..": max_tokens goes out as max_completion_tokens for every model
        // name; a max_completion_tokens setting and no setting send no cap.
        for name in ["claude-sonnet-4", "gpt-4o", "gpt-5", "o3-mini"] {
            let m = model(name, None);
            let keys = |settings: Option<&ModelSettings>| {
                let mut body = m.request_body(vec![], settings, &params(vec![]));
                body.as_object_mut().unwrap().shift_remove("messages");
                text(&body)
            };
            assert_eq!(
                keys(Some(&ModelSettings::max_tokens(4096))),
                format!(r##"{{"model":"{name}","max_completion_tokens":4096,"stream":false}}"##)
            );
            let other = ModelSettings::default().with("max_completion_tokens", 4096);
            assert_eq!(
                keys(Some(&other)),
                format!(r##"{{"model":"{name}","stream":false}}"##)
            );
            assert_eq!(
                keys(Some(&ModelSettings::default())),
                format!(r##"{{"model":"{name}","stream":false}}"##)
            );
            assert_eq!(
                keys(None),
                format!(r##"{{"model":"{name}","stream":false}}"##)
            );
        }
        // Never a max_tokens, temperature or parallel_tool_calls key.
        let settings = ModelSettings::max_tokens(5)
            .with("temperature", 0.2)
            .with("parallel_tool_calls", false);
        let body = text(&m.request_body(vec![], Some(&settings), &p));
        for key in ["\"max_tokens\"", "temperature", "parallel_tool_calls"] {
            assert!(!body.contains(key), "{body}");
        }
    }

    /// An answer read the way the oracle script prints it: the parts, the finish reason, the model,
    /// the id, the provider details and the usage (in, out, cache read, cache write, details).
    fn summary(answer: &ModelResponse) -> Value {
        let parts: Vec<Value> = answer
            .parts
            .iter()
            .map(|part| {
                let mut out = Dict::new();
                let mut put = |key: &str, value: Option<String>| {
                    if let Some(v) = value {
                        out.insert(key.to_string(), Value::String(v));
                    }
                };
                match part {
                    ModelResponsePart::Text(t) => {
                        put("kind", Some("text".to_string()));
                        put("content", Some(t.content.clone()));
                        put("id", t.id.clone());
                        put("provider_name", t.provider_name.clone());
                    }
                    ModelResponsePart::Thinking(t) => {
                        put("kind", Some("thinking".to_string()));
                        put("content", Some(t.content.clone()));
                        put("id", t.id.clone());
                        put("provider_name", t.provider_name.clone());
                    }
                    ModelResponsePart::ToolCall(c) => {
                        put("kind", Some("tool-call".to_string()));
                        put("tool_name", Some(c.tool_name.clone()));
                        let args = match &c.args {
                            Some(ToolCallArgs::Json(s)) => Some(s.clone()),
                            Some(ToolCallArgs::Dict(_)) => Some(c.args_as_json_str()),
                            None => None,
                        };
                        put("args", args);
                        let id = if c.tool_call_id.starts_with("pyd_ai_") {
                            "pyd_ai_".to_string()
                        } else {
                            c.tool_call_id.clone()
                        };
                        put("tool_call_id", Some(id));
                        put("id", c.id.clone());
                        put("provider_name", c.provider_name.clone());
                    }
                }
                Value::Object(out)
            })
            .collect();
        let usage = &answer.usage;
        let details: Dict = usage
            .details
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
        json!({
            "parts": parts,
            "finish": answer.finish_reason.map(|f| f.as_str()),
            "model": answer.model_name,
            "id": answer.provider_response_id,
            "details": answer.provider_details.clone().unwrap_or_default(),
            "usage": [usage.input_tokens, usage.output_tokens, usage.cache_read_tokens, usage.cache_write_tokens, details],
        })
    }

    #[test]
    fn test_answer_checks_match_probe() {
        // Every answer of probe openai_wire.py ("answers of proxies: accepted or not", the parse
        // cases) and more, each with what the old library made of it (`_process_response` on the
        // answer as the OpenAI client builds it): pydantic's full text for a refused one. Two cases
        // differ by type only and are written as Rust keeps them: a bool among the usage details is
        // counted as 0 or 1, and a negative token count (no case of the fixture) would read as 0.
        let fixture: Value =
            serde_json::from_str(include_str!("testdata/openai_chat_answers.json"))
                .expect("the fixture is JSON");
        let m = OpenAIChatModel::new("m", provider("http://x.example/v1"), None);
        let mut checked = 0;
        for case in fixture.as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let expect = &case["expect"];
            let got = m.process_response(&NoHooks, case["answer"].clone(), None);
            match (expect.get("raises"), got) {
                (Some(class), Err(e)) => {
                    assert_eq!(e.class_name(), class.as_str().unwrap(), "{name}");
                    assert_eq!(e.to_string(), expect["str"].as_str().unwrap(), "{name}");
                }
                (None, Ok(answer)) => assert_eq!(summary(&answer), *expect, "{name}"),
                (Some(_), Ok(answer)) => panic!(
                    "{name}: accepted as {}, expected {expect}",
                    summary(&answer)
                ),
                (None, Err(e)) => panic!(
                    "{name}: refused with {}: {e}, expected {expect}",
                    e.class_name()
                ),
            }
            checked += 1;
        }
        assert!(checked > 150, "{checked}");

        // The probe's recorded lines, for two cases.
        let refused = |raw: Value| {
            m.process_response(&NoHooks, raw, None)
                .unwrap_err()
                .to_string()
        };
        let mut raw = completion(json!({"content": "ok"}), "stop");
        raw["choices"][0]["finish_reason"] = json!("end_turn");
        let lines: Vec<String> = refused(raw).lines().map(str::to_string).collect();
        assert_eq!(lines[0], "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion");
        assert_eq!(lines[1], "choices.0.finish_reason");
        assert_eq!(
            lines[2],
            "  Input should be 'stop', 'length', 'tool_calls', 'content_filter' or 'function_call' [type=literal_error, input_value='end_turn', input_type=str]"
        );
        let mut raw = completion(json!({"content": "ok"}), "stop");
        raw["created"] = json!(1700000000.5);
        assert_eq!(
            refused(raw).lines().nth(2).unwrap(),
            "  Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value=1700000000.5, input_type=float]"
        );

        // `validate_completion` alone: the same check.
        let mut raw = completion(json!({"content": "ok"}), "stop");
        assert!(m.validate_completion(&raw).is_ok());
        raw.as_object_mut().unwrap().shift_remove("created");
        assert!(m.validate_completion(&raw).is_ok());
        raw["choices"][0]["index"] = Value::Null;
        assert!(m
            .validate_completion(&raw)
            .unwrap_err()
            .to_string()
            .contains("choices.0.index"));
        assert_eq!(
            m.validate_completion(&json!([1])).unwrap_err().to_string(),
            "Invalid response from openai chat completions endpoint, expected JSON data"
        );
    }

    #[test]
    fn test_process_response_errors() {
        let m = model("main-model", Some(ModelSettings::max_tokens(32768)));
        let settings = ModelSettings::max_tokens(32768);

        // "choices empty": Python's IndexError, not an UnexpectedModelBehavior (no fallback).
        let mut raw = completion(json!({"content": "x"}), "stop");
        raw["choices"] = json!([]);
        let e = m
            .process_response(&NoHooks, raw, Some(&settings))
            .unwrap_err();
        assert_eq!(e.class_name(), "IndexError");
        assert_eq!(e.to_string(), "list index out of range");
        assert!(!e.is_unexpected_model_behavior() && !e.is_model_api_error());

        // "plain text 200".
        let e = m
            .process_response(&NoHooks, json!("upstream says hello"), Some(&settings))
            .unwrap_err();
        assert_eq!(e.class_name(), "UnexpectedModelBehavior");
        assert_eq!(
            e.to_string(),
            "Invalid response from openai chat completions endpoint, expected JSON data"
        );

        // "finish_reason length with null content": the token limit of the settings.
        let token_limit = "Model token limit (32768) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit.";
        let e = m
            .process_response(
                &NoHooks,
                completion(json!({"content": null}), "length"),
                Some(&settings),
            )
            .unwrap_err();
        assert_eq!(e.class_name(), "UnexpectedModelBehavior");
        assert_eq!(e.to_string(), token_limit);
        let e = m
            .process_response(
                &NoHooks,
                completion(json!({"content": null}), "length"),
                None,
            )
            .unwrap_err();
        assert!(
            e.to_string()
                .starts_with("Model token limit (provider default) exceeded"),
            "{e}"
        );
        // Thinking only is no answer either.
        let raw = completion(
            json!({"content": null, "reasoning_content": "hmm"}),
            "length",
        );
        assert_eq!(
            m.process_response(&NoHooks, raw, Some(&settings))
                .unwrap_err()
                .to_string(),
            token_limit
        );
        // Text cut by the limit is an answer.
        let raw = completion(json!({"content": "partial"}), "length");
        assert_eq!(
            m.process_response(&NoHooks, raw, Some(&settings))
                .unwrap()
                .finish_reason,
            Some(FinishReason::Length)
        );

        // "content filter finish": ContentFilterError, the answer as JSON in the body.
        let e = m
            .process_response(
                &NoHooks,
                completion(json!({"content": null}), "content_filter"),
                Some(&settings),
            )
            .unwrap_err();
        assert_eq!(e.class_name(), "ContentFilterError");
        assert!(e.is_unexpected_model_behavior());
        assert_eq!(
            e.message(),
            "Content filter triggered. Finish reason: 'content_filter'"
        );
        let shown = e.to_string();
        assert!(
            shown.starts_with("Content filter triggered. Finish reason: 'content_filter', body:\n[\n  {\n    \"parts\": [],\n    \"usage\": {\n      \"input_tokens\": 100,\n      \"cache_write_tokens\": 0,\n      \"cache_read_tokens\": 0,\n      \"output_tokens\": 20,\n      \"input_audio_tokens\": 0,\n      \"cache_audio_read_tokens\": 0,\n      \"output_audio_tokens\": 0,\n      \"details\": {}\n    },\n    \"model_name\": \"served-model\",\n"),
            "{shown}"
        );
        assert!(
            shown.contains("\"provider_url\": \"http://x.example/v1/\""),
            "{shown}"
        );
        assert!(shown.ends_with("\"finish_reason\": \"content_filter\",\n    \"metadata\": null,\n    \"state\": \"complete\"\n  }\n]"), "{shown}");

        // "refusal text": a ContentFilterError with the refusal's repr.
        let raw = completion(json!({"content": "ok", "refusal": "I cannot"}), "stop");
        let e = m
            .process_response(&NoHooks, raw, Some(&settings))
            .unwrap_err();
        assert_eq!(e.class_name(), "ContentFilterError");
        assert_eq!(e.message(), "Content filter triggered. Refusal: 'I cannot'");
        assert!(e
            .to_string()
            .starts_with("Content filter triggered. Refusal: 'I cannot', body:\n[\n  {"));

        // An empty answer with finish stop is given back: the agent asks again.
        let answer = m
            .process_response(
                &NoHooks,
                completion(json!({"content": ""}), "stop"),
                Some(&settings),
            )
            .unwrap();
        assert!(answer.parts.is_empty());
        assert_eq!(answer.provider_name.as_deref(), Some("openai"));
        assert_eq!(answer.provider_response_id.as_deref(), Some("chatcmpl-1"));
        assert_eq!(answer.model_name.as_deref(), Some("served-model"));

        // A custom tool call: the library's RuntimeError.
        let mut raw = completion(json!({"content": "ok"}), "stop");
        raw["choices"][0]["message"]["tool_calls"] =
            json!([{"id": "c", "type": "custom", "custom": {"name": "r", "input": "x"}}]);
        let e = m
            .process_response(&NoHooks, raw, Some(&settings))
            .unwrap_err();
        assert_eq!(
            (e.class_name(), e.to_string().as_str()),
            ("RuntimeError", "Custom tool calls are not supported")
        );
    }

    #[test]
    fn test_usage_by_endpoint() {
        // Probe usage_by_endpoint.py: every payload at every URL (the base URL as the client keeps it).
        const URLS: [&str; 11] = [
            "http://localhost:4000/v1/",
            "https://api.openai.com/v1/",
            "https://openrouter.ai/api/v1/",
            "https://api.anthropic.com/v1/",
            "https://api.deepseek.com",
            "https://api.groq.com/openai/v1/",
            "https://api.x.ai/v1/",
            "https://generativelanguage.googleapis.com/v1beta/openai/",
            "https://my-resource.openai.azure.com/openai/v1/",
            "https://api.together.xyz/v1/",
            "https://api.mistral.ai/v1/",
        ];
        let read = |payload: Option<&Value>, url: &str| {
            let u = openai_usage(payload, url);
            let details: Dict = u
                .details
                .iter()
                .map(|(k, v)| (k.clone(), Value::from(*v)))
                .collect();
            json!([
                u.input_tokens,
                u.output_tokens,
                u.cache_read_tokens,
                u.cache_write_tokens,
                details
            ])
        };
        // (payload, read at a private gateway, the URLs that read otherwise and what they read)
        let cases: Vec<(Option<Value>, Value, Vec<(&str, Value)>)> = vec![
            (
                Some(json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120})),
                json!([100, 20, 0, 0, {}]),
                vec![],
            ),
            (
                Some(
                    json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                    "prompt_tokens_details": {"cached_tokens": 40, "audio_tokens": 0},
                    "completion_tokens_details": {"reasoning_tokens": 5, "audio_tokens": 0}}),
                ),
                json!([100, 20, 40, 0, {"audio_tokens": 0, "reasoning_tokens": 5}]),
                vec![(
                    "https://api.anthropic.com/v1/",
                    json!([100, 20, 0, 0, {"audio_tokens": 0, "reasoning_tokens": 5}]),
                )],
            ),
            (
                Some(
                    json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                    "prompt_tokens_details": {"cached_tokens": 40},
                    "cache_creation_input_tokens": 30, "cache_read_input_tokens": 40}),
                ),
                json!([100, 20, 40, 0, {"cache_creation_input_tokens": 30, "cache_read_input_tokens": 40}]),
                vec![(
                    "https://api.anthropic.com/v1/",
                    json!([100, 20, 0, 0, {"cache_creation_input_tokens": 30, "cache_read_input_tokens": 40}]),
                )],
            ),
            (
                Some(
                    json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                    "prompt_tokens_details": {"cached_tokens": 40, "cache_write_tokens": 30}}),
                ),
                json!([100, 20, 40, 0, {}]),
                vec![
                    (
                        "https://openrouter.ai/api/v1/",
                        json!([100, 20, 40, 30, {}]),
                    ),
                    ("https://api.anthropic.com/v1/", json!([100, 20, 0, 0, {}])),
                ],
            ),
            (
                Some(
                    json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                    "prompt_cache_hit_tokens": 40, "prompt_cache_miss_tokens": 60}),
                ),
                json!([100, 20, 0, 0, {"prompt_cache_hit_tokens": 40, "prompt_cache_miss_tokens": 60}]),
                vec![],
            ),
            (
                Some(
                    json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                    "prompt_tokens_details": null, "completion_tokens_details": null}),
                ),
                json!([100, 20, 0, 0, {}]),
                vec![],
            ),
            (None, json!([0, 0, 0, 0, {}]), vec![]),
            (Some(Value::Null), json!([0, 0, 0, 0, {}]), vec![]),
        ];
        for (payload, base, others) in &cases {
            for url in URLS {
                let expected = others
                    .iter()
                    .find(|(u, _)| *u == url)
                    .map_or(base, |(_, v)| v);
                assert_eq!(
                    read(payload.as_ref(), url),
                    *expected,
                    "{payload:?} at {url}"
                );
            }
        }
        // The usage blocks the check refuses ("only totals missing", "completion missing", "empty
        // object") never reach this function: the answer fails first.
        let m = model("main", None);
        for usage in [
            json!({"prompt_tokens": 100, "completion_tokens": 20}),
            json!({"prompt_tokens": 100, "total_tokens": 100}),
            json!({}),
        ] {
            let mut raw = completion(json!({"content": "ok"}), "stop");
            raw["usage"] = usage;
            assert_eq!(
                m.process_response(&NoHooks, raw, None)
                    .unwrap_err()
                    .class_name(),
                "UnexpectedModelBehavior"
            );
        }
        // Counts as text are read as the check reads them; other kinds of extra fields are left out.
        let u = openai_usage(
            Some(
                &json!({"prompt_tokens": "100", "completion_tokens": 2.0, "total_tokens": 3,
            "zz": 5, "aa": true, "ff": 1.5, "ss": "s"}),
            ),
            URLS[0],
        );
        assert_eq!((u.input_tokens, u.output_tokens), (100, 2));
        assert_eq!(
            u.details
                .iter()
                .map(|(k, v)| (k.as_str(), *v))
                .collect::<Vec<_>>(),
            vec![("zz", 5), ("aa", 1)]
        );
        // The Anthropic rule reads a top-level cached_tokens; Cerebras reads no cache.
        let block = json!({"prompt_tokens": 9, "completion_tokens": 1, "total_tokens": 10, "cached_tokens": 4,
            "prompt_tokens_details": {"cached_tokens": 3}});
        assert_eq!(
            openai_usage(Some(&block), "https://api.anthropic.com/v1/").cache_read_tokens,
            4
        );
        assert_eq!(
            openai_usage(Some(&block), "https://api.cerebras.ai/v1/").cache_read_tokens,
            0
        );
        assert_eq!(
            openai_usage(Some(&block), "https://api.openai.com/v1/").cache_read_tokens,
            3
        );
    }

    /// A subclass as the source writes them: cache marks on the last message (CachingOpenAIModel), the
    /// null index repaired (CompatibleOpenAIModel), a second try without marks after a 400.
    struct Hooked {
        base: OpenAIChatModel,
        calls: RefCell<Vec<String>>,
        marks: std::cell::Cell<bool>,
        canned: Option<Value>,
    }

    impl Hooked {
        fn new(base: OpenAIChatModel, canned: Option<Value>) -> Hooked {
            Hooked {
                base,
                calls: RefCell::new(Vec::new()),
                marks: std::cell::Cell::new(true),
                canned,
            }
        }
        fn log(&self, what: &str) {
            self.calls.borrow_mut().push(what.to_string());
        }
    }

    impl OpenAIChatHooks for Hooked {
        fn map_messages(
            &self,
            base: &OpenAIChatModel,
            messages: &[ModelMessage],
            model_request_parameters: &ModelRequestParameters,
            model_settings: Option<&ModelSettings>,
        ) -> Result<Vec<Value>, ModelError> {
            self.log("map_messages");
            let mut mapped =
                base.map_messages(messages, model_request_parameters, model_settings)?;
            if self.marks.get() {
                if let Some(Value::Object(last)) = mapped.last_mut() {
                    last.insert("cache_control".to_string(), json!({"type": "ephemeral"}));
                }
            }
            Ok(mapped)
        }

        fn validate_completion(&self, response: &mut Value) {
            self.log("validate_completion");
            if let Some(Value::Array(choices)) = response.get_mut("choices") {
                for (i, choice) in choices.iter_mut().enumerate() {
                    if choice.get("index").is_some_and(Value::is_null) {
                        choice["index"] = Value::from(i);
                    }
                }
            }
        }

        fn completions_create<'a>(
            &'a self,
            base: &'a OpenAIChatModel,
            messages: &'a [ModelMessage],
            model_settings: Option<&'a ModelSettings>,
            model_request_parameters: &'a ModelRequestParameters,
        ) -> LocalBoxFuture<'a, Result<Value, ModelError>> {
            Box::pin(async move {
                self.log("completions_create");
                if let Some(canned) = &self.canned {
                    return Ok(canned.clone());
                }
                match base
                    .completions_create(self, messages, model_settings, model_request_parameters)
                    .await
                {
                    Err(e) if matches!(e.status_code(), Some(400) | Some(422)) => {
                        self.marks.set(false);
                        base.completions_create(
                            self,
                            messages,
                            model_settings,
                            model_request_parameters,
                        )
                        .await
                    }
                    other => other,
                }
            })
        }
    }

    impl Model for Hooked {
        fn model_name(&self) -> String {
            self.base.model_name()
        }
        fn settings(&self) -> Option<ModelSettings> {
            self.base.settings()
        }
        fn request<'a>(
            &'a self,
            messages: &'a [ModelMessage],
            model_settings: Option<&'a ModelSettings>,
            model_request_parameters: &'a ModelRequestParameters,
        ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
            Box::pin(self.base.request_with(
                self,
                messages,
                model_settings,
                model_request_parameters,
            ))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    #[tokio::test]
    async fn test_hooks_are_called() {
        // "choice index null": the base check refuses it, the subclass's repair makes it pass.
        let mut raw = completion(json!({"content": "ok"}), "stop");
        raw["choices"][0]["index"] = Value::Null;
        let base = model("main-model", Some(ModelSettings::max_tokens(32768)));
        let e = base
            .process_response(&NoHooks, raw.clone(), None)
            .unwrap_err();
        assert!(e.to_string().starts_with(
            "Invalid response from openai chat completions endpoint: 1 validation error for ChatCompletion\nchoices.0.index\n  Input should be a valid integer [type=int_type, input_value=None, input_type=NoneType]"
        ));

        let hooked = Hooked::new(
            model("main-model", Some(ModelSettings::max_tokens(32768))),
            Some(raw),
        );
        let answer = hooked
            .request(&[first_request()], None, &params(vec![read_tool()]))
            .await
            .expect("the repaired answer passes");
        assert_eq!(answer.text().as_deref(), Some("ok"));
        assert_eq!(
            *hooked.calls.borrow(),
            vec!["completions_create", "validate_completion"]
        );

        // The subclass's message hook gives the messages of the body.
        let mapped = hooked
            .map_messages(&hooked.base, &[first_request()], &params(vec![]), None)
            .unwrap();
        assert_eq!(
            text(&mapped[1]),
            r##"{"role":"user","content":"Document module x.","cache_control":{"type":"ephemeral"}}"##
        );

        // The base class alone: the defaults are the base methods.
        let m = model("main-model", None);
        let p = params(vec![]);
        assert_eq!(
            NoHooks
                .map_messages(&m, &[first_request()], &p, None)
                .unwrap(),
            m.map_messages(&[first_request()], &p, None).unwrap()
        );
        let mut untouched = json!({"choices": [{"index": null}]});
        NoHooks.validate_completion(&mut untouched);
        assert_eq!(untouched, json!({"choices": [{"index": null}]}));
        assert_eq!(m.model_name(), "main-model");
        assert_eq!(m.settings(), None);
        assert_eq!(m.base_url(), "http://x.example/v1/");
        assert_eq!(m.provider().name(), "openai");
        assert!(m.as_any().downcast_ref::<OpenAIChatModel>().is_some());
    }

    /// One request the local server got: the request line, the headers (names in lower case) and the body.
    type Seen = (String, Vec<(String, String)>, String);

    /// A few lines of HTTP/1.1 on 127.0.0.1: each request gets the next scripted (status, body); the
    /// requests are kept. Keep-alive connections are served.
    fn serve(script: Vec<(u16, String)>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Seen>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::{Arc, Mutex};
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("a free port on 127.0.0.1");
        let port = listener
            .local_addr()
            .expect("a bound listener has an address")
            .port();
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(Mutex::new(script));
        let kept = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (seen, script) = (kept.clone(), script.clone());
                std::thread::spawn(move || {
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
                            let line = line.trim_end().to_string();
                            if line.is_empty() {
                                break;
                            }
                            if let Some((n, v)) = line.split_once(':') {
                                headers.push((n.trim().to_ascii_lowercase(), v.trim().to_string()));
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
                        let body = String::from_utf8_lossy(&body).to_string();
                        seen.lock().unwrap().push((
                            request_line.trim_end().to_string(),
                            headers,
                            body,
                        ));
                        let (status, text) = {
                            let mut script = script.lock().unwrap();
                            if script.is_empty() {
                                (500, r##"{"error": {"message": "no script"}}"##.to_string())
                            } else {
                                script.remove(0)
                            }
                        };
                        let head = format!(
                            "HTTP/1.1 {status} Status\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                            text.len()
                        );
                        if writer.write_all(head.as_bytes()).is_err()
                            || writer.write_all(text.as_bytes()).is_err()
                        {
                            return;
                        }
                    }
                });
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), seen)
    }

    #[tokio::test]
    async fn test_request_through_local_server() {
        // "one request as sent": the body as the server reads it, and the answer read back.
        let (base, seen) = serve(vec![(
            200,
            completion(json!({"content": "ok"}), "stop").to_string(),
        )]);
        let m = OpenAIChatModel::new(
            "main-model",
            provider(&base),
            Some(ModelSettings::max_tokens(32768)),
        );
        let answer = m
            .request(
                &[first_request()],
                m.settings().as_ref(),
                &params(vec![read_tool()]),
            )
            .await
            .expect("the server answers");
        assert_eq!(answer.text().as_deref(), Some("ok"));
        assert_eq!(answer.finish_reason, Some(FinishReason::Stop));
        assert_eq!(answer.usage.input_tokens, 100);
        assert_eq!(answer.usage.output_tokens, 20);
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        let (line, headers, body) = &requests[0];
        assert_eq!(line, "POST /v1/chat/completions HTTP/1.1");
        let header = |name: &str| {
            headers
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(header("authorization"), Some("Bearer test-key"));
        assert_eq!(header("user-agent"), Some("pydantic-ai/1.107.7"));
        assert_eq!(
            body,
            r##"{"messages":[{"role":"system","content":"You are a documentation writer."},{"role":"user","content":"Document module x."}],"model":"main-model","max_completion_tokens":32768,"stream":false,"tool_choice":"auto","tools":[{"type":"function","function":{"name":"read_code_components","description":"Read the code of a given list of component ids","parameters":{"additionalProperties":false,"properties":{"component_ids":{"description":"The ids of the components to read","items":{"type":"string"},"type":"array"}},"required":["component_ids"],"type":"object"},"strict":true}}]}"##
        );

        // A subclass: the 400 of the marked body, then the same request without marks; the message
        // hook runs for each send.
        let bad = r##"{"error": {"message": "cache_control not allowed", "type": "invalid_request_error", "code": "bad"}}"##;
        let (base, seen) = serve(vec![
            (400, bad.to_string()),
            (
                200,
                completion(json!({"content": "second"}), "stop").to_string(),
            ),
        ]);
        let hooked = Hooked::new(
            OpenAIChatModel::new("main-model", provider(&base), None),
            None,
        );
        let answer = hooked
            .request(&[first_request()], None, &params(vec![]))
            .await
            .expect("the second try answers");
        assert_eq!(answer.text().as_deref(), Some("second"));
        assert_eq!(
            *hooked.calls.borrow(),
            vec![
                "completions_create",
                "map_messages",
                "map_messages",
                "validate_completion"
            ]
        );
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].2.contains("cache_control"));
        assert_eq!(
            requests[1].2,
            r##"{"messages":[{"role":"system","content":"You are a documentation writer."},{"role":"user","content":"Document module x."}],"model":"main-model","stream":false}"##
        );

        // An HTTP error reaches the caller as ModelHTTPError of the requested model.
        let (base, _seen) = serve(vec![(400, bad.to_string())]);
        let m = OpenAIChatModel::new("main-model", provider(&base), None);
        let e = m
            .request(&[first_request()], None, &params(vec![]))
            .await
            .unwrap_err();
        assert_eq!(e.class_name(), "ModelHTTPError");
        assert_eq!(
            e.to_string(),
            "status_code: 400, model_name: main-model, body: {'message': 'cache_control not allowed', 'type': 'invalid_request_error', 'code': 'bad'}"
        );
    }
}
