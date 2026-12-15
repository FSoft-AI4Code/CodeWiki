//! llm_services.py: the model factories of the agent loop and the one-shot `call_llm`.
//!
//! Includes a compatibility layer for OpenAI-compatible API proxies that may return slightly
//! non-standard answers (`choices[].index = None`), and Anthropic-style prompt-cache marks.
//! Providers: openai-compatible, anthropic, bedrock, azure-openai, google and google-vertex.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::Value;

use crate::deps::openai::{AzureOpenAI, ChatRequest, OpenAI, OpenAIError};
use crate::deps::pydantic_ai::{
    FallbackModel, FallbackOn, Model, ModelError, ModelMessage, ModelRequestParameters,
    ModelResponse, ModelSettings, OpenAIChatHooks, OpenAIChatModel, OpenAIProvider,
};
use crate::docgen::config::Config;
use crate::llm::api_usage::{record_response, UsageModel};
use crate::llm::backend::{
    is_google_provider, usage_to_dict, Dict, LocalBoxFuture, UsageAttrs, UsageInput,
};
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::patch::Patch;

static LOGGER: Logger = Logger::new("codewiki.src.be.llm_services");

type CacheSet = Arc<Mutex<HashSet<(String, String)>>>;

/// `_CACHE_UNSUPPORTED` of the process: the (base_url, model_name) pairs whose provider refused
/// cache_control marks. Module-level because sub-agent runs build their models again per tool call:
/// the probe happens once per provider and model.
static PROCESS_CACHE_UNSUPPORTED: LazyLock<CacheSet> =
    LazyLock::new(|| Arc::new(Mutex::new(HashSet::new())));

/// `_CACHE_UNSUPPORTED`: the set a test gave, else the process's.
pub fn cache_unsupported() -> CacheSet {
    CACHE_UNSUPPORTED
        .get()
        .unwrap_or_else(|| PROCESS_CACHE_UNSUPPORTED.clone())
}
pub static CACHE_UNSUPPORTED: Patch<CacheSet> =
    Patch::new("codewiki.src.be.llm_services._CACHE_UNSUPPORTED");

/// `dict(_EPHEMERAL_CACHE)`: a new `{"type": "ephemeral"}` each time.
fn ephemeral_cache() -> Value {
    serde_json::json!({"type": "ephemeral"})
}

/// Attaches an ephemeral `cache_control` mark to an OpenAI-format message, in place.
///
/// Tool messages get the mark at message level: OpenAI-compatible proxies (e.g. LiteLLM) map that onto
/// the Anthropic `tool_result` block, whereas a part-level mark would land on a nested block, which
/// Anthropic rejects. Other roles get it on the last content part (string content becomes one text part).
pub fn add_cache_control_to_message(message: &mut Dict) {
    if message.get("role").and_then(Value::as_str) == Some("tool") {
        if !message.contains_key("cache_control") {
            message.insert("cache_control".to_string(), ephemeral_cache());
        }
        return;
    }
    match message.get_mut("content") {
        Some(content @ Value::String(_)) => {
            let text = content.as_str().unwrap_or_default().to_string();
            if !text.is_empty() {
                *content = serde_json::json!([{"type": "text", "text": text, "cache_control": ephemeral_cache()}]);
            }
        }
        Some(Value::Array(parts)) => {
            if let Some(Value::Object(last_part)) = parts.last_mut() {
                if !last_part.contains_key("cache_control") {
                    last_part.insert("cache_control".to_string(), ephemeral_cache());
                }
            }
        }
        _ => {}
    }
}

/// Whether to use max_completion_tokens instead of max_tokens: newer OpenAI models (o1, o3, o4,
/// gpt-4o, gpt-5, ..) need it, and so may every model behind api.openai.com.
pub fn should_use_max_completion_tokens(model_name: &str, base_url: &str) -> bool {
    let model_lower = model_name.to_lowercase();
    const NEW_OPENAI_PATTERNS: [&str; 6] = ["o1", "o3", "o4", "gpt-4o", "gpt-4-turbo", "gpt-5"];
    if NEW_OPENAI_PATTERNS
        .iter()
        .any(|pattern| model_lower.contains(pattern))
    {
        return true;
    }
    !base_url.is_empty() && base_url.contains("api.openai.com")
}

/// The model settings with the right token key. No temperature is sent: some models only accept
/// their default.
pub fn build_model_settings(config: &Config, model_name: &str) -> ModelSettings {
    if should_use_max_completion_tokens(model_name, &config.llm_base_url) {
        return ModelSettings::default().with("max_completion_tokens", config.max_tokens);
    }
    ModelSettings::max_tokens(config.max_tokens)
}

/// The litellm name of a model: `bedrock/` or `anthropic/` in front, unless already there.
pub fn get_litellm_model_name(model_name: &str, provider: &str) -> String {
    match provider {
        "bedrock" if !model_name.starts_with("bedrock/") => format!("bedrock/{model_name}"),
        "anthropic" if !model_name.starts_with("anthropic/") => format!("anthropic/{model_name}"),
        _ => model_name.to_string(),
    }
}

/// `CompatibleOpenAIModel._validate_completion`, the part before `super()`: `choices[i].index` null
/// becomes `i`.
fn repair_choice_indexes(response: &mut Value) {
    if let Some(Value::Array(choices)) = response.get_mut("choices") {
        for (i, choice) in choices.iter_mut().enumerate() {
            if let Some(index) = choice.as_object_mut().and_then(|c| c.get_mut("index")) {
                if index.is_null() {
                    *index = Value::from(i);
                }
            }
        }
    }
}

/// OpenAIChatModel that repairs answers of proxies before the facade checks them.
pub struct CompatibleOpenAIModel {
    model_name: String,
    base: OpenAIChatModel,
}
impl CompatibleOpenAIModel {
    pub fn new(
        model_name: &str,
        provider: OpenAIProvider,
        settings: Option<ModelSettings>,
    ) -> CompatibleOpenAIModel {
        CompatibleOpenAIModel {
            model_name: model_name.to_string(),
            base: OpenAIChatModel::new(model_name, provider, settings),
        }
    }
    pub fn model_name(&self) -> &str {
        &self.model_name
    }
    /// The `_validate_completion` hook: the repair, done on the raw answer before the facade checks it.
    pub fn validate_completion(&self, response: &mut Value) {
        repair_choice_indexes(response);
    }
}
impl OpenAIChatHooks for CompatibleOpenAIModel {
    fn validate_completion(&self, response: &mut Value) {
        repair_choice_indexes(response);
    }
}
impl Model for CompatibleOpenAIModel {
    fn model_name(&self) -> String {
        self.model_name.clone()
    }
    fn settings(&self) -> Option<ModelSettings> {
        Model::settings(&self.base)
    }
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        Box::pin(
            self.base
                .request_with(self, messages, model_settings, model_request_parameters),
        )
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// The keyword arguments of CachingOpenAIModel(model_name, *, prompt_caching=True, cache_registry_key="", provider=, settings=).
#[derive(Clone)]
pub struct CachingOptions {
    pub prompt_caching: bool,
    pub cache_registry_key: String,
    pub provider: OpenAIProvider,
    pub settings: Option<ModelSettings>,
}

/// CompatibleOpenAIModel that adds Anthropic-style prompt-cache breakpoints.
///
/// Puts `cache_control: {"type": "ephemeral"}` on the last system message (on Anthropic this caches the
/// tools and the system prefix) and on the final message (each turn reads the longest cached prefix and
/// extends it). Providers that refuse the marks with a 4xx get the request once more without them, and
/// the (base_url, model) pair is remembered so that later calls skip them.
pub struct CachingOpenAIModel {
    model_name: String,
    base: OpenAIChatModel,
    prompt_caching_enabled: bool,
    cache_registry_key: (String, String),
}
impl CachingOpenAIModel {
    pub fn new(model_name: &str, options: CachingOptions) -> CachingOpenAIModel {
        CachingOpenAIModel {
            model_name: model_name.to_string(),
            base: OpenAIChatModel::new(model_name, options.provider, options.settings),
            prompt_caching_enabled: options.prompt_caching,
            cache_registry_key: (options.cache_registry_key, model_name.to_string()),
        }
    }
    pub fn model_name(&self) -> &str {
        &self.model_name
    }
    /// `_prompt_caching_active`.
    pub fn prompt_caching_active(&self) -> bool {
        self.prompt_caching_enabled
            && !cache_unsupported()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&self.cache_registry_key)
    }
    /// The marks of `_map_messages`, when caching is active.
    pub fn mark_messages(&self, openai_messages: &mut Vec<Value>) {
        if !self.prompt_caching_active() {
            return;
        }
        // Breakpoint 1: the last system / developer message (covers tools + system).
        for message in openai_messages.iter_mut().rev() {
            if let Some(message) = message.as_object_mut() {
                if matches!(
                    message.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                ) {
                    add_cache_control_to_message(message);
                    break;
                }
            }
        }
        // Breakpoint 2: the final message (covers the whole conversation prefix).
        if let Some(Value::Object(last)) = openai_messages.last_mut() {
            add_cache_control_to_message(last);
        }
    }
    /// `_map_messages`: the facade's mapping to OpenAI messages, then `mark_messages`.
    pub async fn map_messages(
        &self,
        messages: &[ModelMessage],
        model_request_parameters: &ModelRequestParameters,
        model_settings: Option<&ModelSettings>,
    ) -> Result<Vec<Value>, ModelError> {
        let mut openai_messages =
            self.base
                .map_messages(messages, model_request_parameters, model_settings)?;
        self.mark_messages(&mut openai_messages);
        Ok(openai_messages)
    }
    /// `super()._completions_create(..)`: the test's function when one is set, else the facade's call
    /// (which maps the messages again through the hooks of this model).
    async fn base_completions_create(
        &self,
        messages: &[ModelMessage],
        model_settings: Option<&ModelSettings>,
        model_request_parameters: &ModelRequestParameters,
    ) -> Result<Value, ModelError> {
        if let Some(f) = BASE_COMPLETIONS_CREATE.get() {
            return f(self, messages);
        }
        self.base
            .completions_create(self, messages, model_settings, model_request_parameters)
            .await
    }
    /// `_completions_create`: on HTTP 400 / 422 while caching is active, remember the pair and ask once
    /// more without marks; when that fails with an HTTP error too, the marks were not the cause.
    pub async fn completions_create(
        &self,
        messages: &[ModelMessage],
        model_settings: Option<&ModelSettings>,
        model_request_parameters: &ModelRequestParameters,
    ) -> Result<Value, ModelError> {
        if !self.prompt_caching_active() {
            return self
                .base_completions_create(messages, model_settings, model_request_parameters)
                .await;
        }
        let error = match self
            .base_completions_create(messages, model_settings, model_request_parameters)
            .await
        {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        let status_code = match error.status_code() {
            Some(code @ (400 | 422)) => code,
            _ => return Err(error),
        };
        cache_unsupported()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.cache_registry_key.clone());
        LOGGER.warning(&format!(
            "Provider rejected prompt caching markers for model {} (HTTP {}); retrying without prompt caching.",
            self.model_name, status_code
        ));
        match self
            .base_completions_create(messages, model_settings, model_request_parameters)
            .await
        {
            Ok(result) => {
                LOGGER.warning(&format!(
                    "Prompt caching disabled for model {} at this endpoint; continuing with normal calls.",
                    self.model_name
                ));
                Ok(result)
            }
            Err(error) => {
                if error.status_code().is_some() {
                    // The failure wasn't (only) about caching: don't blame the marks.
                    cache_unsupported()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&self.cache_registry_key);
                }
                Err(error)
            }
        }
    }
}
impl OpenAIChatHooks for CachingOpenAIModel {
    fn map_messages(
        &self,
        base: &OpenAIChatModel,
        messages: &[ModelMessage],
        model_request_parameters: &ModelRequestParameters,
        model_settings: Option<&ModelSettings>,
    ) -> Result<Vec<Value>, ModelError> {
        let mut openai_messages =
            base.map_messages(messages, model_request_parameters, model_settings)?;
        self.mark_messages(&mut openai_messages);
        Ok(openai_messages)
    }
    fn validate_completion(&self, response: &mut Value) {
        repair_choice_indexes(response);
    }
    fn completions_create<'a>(
        &'a self,
        _base: &'a OpenAIChatModel,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<Value, ModelError>> {
        Box::pin(CachingOpenAIModel::completions_create(
            self,
            messages,
            model_settings,
            model_request_parameters,
        ))
    }
}
impl Model for CachingOpenAIModel {
    fn model_name(&self) -> String {
        self.model_name.clone()
    }
    fn settings(&self) -> Option<ModelSettings> {
        Model::settings(&self.base)
    }
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        Box::pin(
            self.base
                .request_with(self, messages, model_settings, model_request_parameters),
        )
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub type BaseCompletionsCreate =
    Arc<dyn Fn(&CachingOpenAIModel, &[ModelMessage]) -> Result<Value, ModelError> + Send + Sync>;
pub static BASE_COMPLETIONS_CREATE: Patch<BaseCompletionsCreate> =
    Patch::new("pydantic_ai.models.openai.OpenAIChatModel._completions_create");

pub type ModelFactory = Arc<dyn Fn(&Config) -> Result<Rc<dyn Model>, AnyError> + Send + Sync>;
pub static CREATE_MAIN_MODEL: Patch<ModelFactory> =
    Patch::new("codewiki.src.be.llm_services.create_main_model");
pub static CREATE_FALLBACK_MODEL: Patch<ModelFactory> =
    Patch::new("codewiki.src.be.llm_services.create_fallback_model");

/// The model of `model_name` for the provider of `config`: a GoogleModel for Google, else a
/// CachingOpenAIModel on the configured endpoint.
fn create_model(config: &Config, model_name: &str) -> Result<Rc<dyn Model>, AnyError> {
    if is_google_provider(&config.provider) {
        let model = crate::llm::google_provider::create_google_model(config, model_name)?;
        return Ok(Rc::new(model));
    }
    let provider = OpenAIProvider::new(Some(&config.llm_base_url), Some(&config.llm_api_key))?;
    Ok(Rc::new(CachingOpenAIModel::new(
        model_name,
        CachingOptions {
            prompt_caching: config.prompt_caching,
            cache_registry_key: config.llm_base_url.clone(),
            provider,
            settings: Some(build_model_settings(config, model_name)),
        },
    )))
}

/// Creates the main model from the configuration.
pub fn create_main_model(config: &Config) -> Result<Rc<dyn Model>, AnyError> {
    if let Some(f) = CREATE_MAIN_MODEL.get() {
        return f(config);
    }
    create_model(config, &config.main_model)
}

/// Creates the fallback model from the configuration.
pub fn create_fallback_model(config: &Config) -> Result<Rc<dyn Model>, AnyError> {
    if let Some(f) = CREATE_FALLBACK_MODEL.get() {
        return f(config);
    }
    create_model(config, &config.fallback_model)
}

/// The fallback chain: main, then fallback, each wrapped so that its requests are recorded. The
/// library's default `fallback_on` misses UnexpectedModelBehavior, which pydantic-ai raises for a 200
/// answer whose body does not parse (e.g. choices=None from a gateway); without it such an answer
/// would skip the fallback model.
pub fn create_fallback_models(config: &Config) -> Result<FallbackModel, AnyError> {
    let main: Rc<dyn Model> = Rc::new(UsageModel::new(
        create_main_model(config)?,
        &config.main_model,
    ));
    let fallback: Rc<dyn Model> = Rc::new(UsageModel::new(
        create_fallback_model(config)?,
        &config.fallback_model,
    ));
    Ok(
        FallbackModel::new(vec![main, fallback]).with_fallback_on(vec![
            FallbackOn::ModelAPIError,
            FallbackOn::UnexpectedModelBehavior,
        ]),
    )
}

/// What `_extract_content` reads of one choice.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatChoice {
    pub content: Option<String>,
    pub finish_reason: Option<String>,
}
/// What `_extract_content` reads of an answer (openai ChatCompletion, litellm ModelResponse, a fake).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatReply {
    pub choices: Option<Vec<ChatChoice>>,
    pub usage: Option<UsageAttrs>,
    pub model: Option<String>,
}

/// A JSON value as Python's `str()` gives it; null is None.
fn text_of(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(crate::py::fmt::str_value(other)),
    }
}

/// The parts of an openai `ChatCompletion` that `_extract_content` reads.
fn reply_from_openai(completion: crate::deps::openai::ChatCompletion) -> ChatReply {
    ChatReply {
        choices: completion.choices.map(|choices| {
            choices
                .into_iter()
                .map(|choice| ChatChoice {
                    content: text_of(choice.message.as_ref().and_then(|m| m.content.as_ref())),
                    finish_reason: text_of(choice.finish_reason.as_ref()),
                })
                .collect()
        }),
        usage: completion.usage.map(|usage| UsageAttrs(usage.model_dump())),
        model: text_of(completion.model.as_ref()),
    }
}

/// The parts of a litellm `ModelResponse` that `_extract_content` reads.
fn reply_from_litellm(response: crate::deps::litellm::ModelResponse) -> ChatReply {
    ChatReply {
        choices: Some(
            response
                .choices
                .into_iter()
                .map(|choice| ChatChoice {
                    content: choice.message.content,
                    finish_reason: choice.finish_reason,
                })
                .collect(),
        ),
        usage: response.usage.map(|usage| {
            let mut attrs = Dict::new();
            attrs.insert(
                "prompt_tokens".to_string(),
                Value::from(usage.prompt_tokens),
            );
            attrs.insert(
                "completion_tokens".to_string(),
                Value::from(usage.completion_tokens),
            );
            attrs.insert("total_tokens".to_string(), Value::from(usage.total_tokens));
            let details = usage.prompt_tokens_details.map(|d| {
                let mut details = Dict::new();
                details.insert(
                    "cached_tokens".to_string(),
                    d.cached_tokens.map(Value::from).unwrap_or(Value::Null),
                );
                Value::Object(details)
            });
            attrs.insert(
                "prompt_tokens_details".to_string(),
                details.unwrap_or(Value::Null),
            );
            UsageAttrs(attrs)
        }),
        model: response.model,
    }
}

/// The one call the code makes on an OpenAI client: `client.chat.completions.create(model=, messages=,
/// <token_key>=max_tokens)`.
pub trait ChatCompletionsClient {
    fn create(
        &self,
        model: &str,
        messages: &[Dict],
        token_key: &str,
        max_tokens: i64,
    ) -> Result<ChatReply, OpenAIError>;
}

/// The request of `create(model=, messages=, <token_key>=max_tokens)`.
fn chat_request(model: &str, messages: &[Dict], token_key: &str, max_tokens: i64) -> ChatRequest {
    let request = ChatRequest::new(model, messages.to_vec());
    if token_key == "max_completion_tokens" {
        request.max_completion_tokens(max_tokens)
    } else {
        request.max_tokens(max_tokens)
    }
}

impl ChatCompletionsClient for OpenAI {
    fn create(
        &self,
        model: &str,
        messages: &[Dict],
        token_key: &str,
        max_tokens: i64,
    ) -> Result<ChatReply, OpenAIError> {
        let completion =
            self.chat_completions_create(&chat_request(model, messages, token_key, max_tokens))?;
        Ok(reply_from_openai(completion))
    }
}
impl ChatCompletionsClient for AzureOpenAI {
    fn create(
        &self,
        model: &str,
        messages: &[Dict],
        token_key: &str,
        max_tokens: i64,
    ) -> Result<ChatReply, OpenAIError> {
        let completion =
            self.chat_completions_create(&chat_request(model, messages, token_key, max_tokens))?;
        Ok(reply_from_openai(completion))
    }
}

pub type OpenAIClientFactory =
    Arc<dyn Fn(&Config) -> Result<Box<dyn ChatCompletionsClient>, AnyError> + Send + Sync>;
pub static CREATE_OPENAI_CLIENT: Patch<OpenAIClientFactory> =
    Patch::new("codewiki.src.be.llm_services.create_openai_client");

/// Creates the OpenAI client of the configuration.
pub fn create_openai_client(config: &Config) -> Result<Box<dyn ChatCompletionsClient>, AnyError> {
    if let Some(f) = CREATE_OPENAI_CLIENT.get() {
        return f(config);
    }
    Ok(Box::new(OpenAI::new(
        Some(&config.llm_api_key),
        Some(&config.llm_base_url),
    )?))
}

/// `os.environ.setdefault(name, value)`.
fn env_setdefault(name: &str, value: &str) {
    if crate::py::env::var(name).is_none() {
        crate::py::env::set(name, value);
    }
}

/// `_create_litellm_openai_client` (no caller in the source): an OpenAI-compatible client for the
/// litellm proxy.
pub fn create_litellm_openai_client(
    config: &Config,
) -> Result<Box<dyn ChatCompletionsClient>, AnyError> {
    if config.provider == "bedrock" {
        env_setdefault("AWS_DEFAULT_REGION", &config.aws_region);
        env_setdefault("AWS_REGION_NAME", &config.aws_region);
    }
    let api_key = if config.llm_api_key.is_empty() {
        "not-needed-for-bedrock"
    } else {
        &config.llm_api_key
    };
    let base_url = if config.llm_base_url.is_empty() {
        "https://api.openai.com/v1"
    } else {
        &config.llm_base_url
    };
    Ok(Box::new(OpenAI::new(Some(api_key), Some(base_url))?))
}

thread_local! {
    /// `_LAST_USAGE`: usage of the most recent completion of this thread, read by `complete`.
    static LAST_USAGE: RefCell<Option<Dict>> = const { RefCell::new(None) };
}

/// Usage of the last completion of the calling thread; reading clears it.
pub fn pop_last_usage() -> Option<Dict> {
    LAST_USAGE.with(|cell| cell.borrow_mut().take())
}

fn set_last_usage(usage: Option<Dict>) {
    LAST_USAGE.with(|cell| *cell.borrow_mut() = usage);
}

/// `_remember_usage(response)`.
pub fn remember_usage(response: &ChatReply) {
    set_last_usage(usage_to_dict(
        response.usage.as_ref().map(|u| UsageInput::Object(u)),
    ));
}

/// `_extract_content`: the message content of the answer, or None when the provider gave none.
/// The finish reason is logged so that a cut at max_tokens shows in the logs.
pub fn extract_content(response: &ChatReply, model: &str) -> Result<Option<String>, AnyError> {
    remember_usage(response);
    record_response(
        response.usage.as_ref().map(|u| UsageInput::Object(u)),
        model,
        response.model.as_deref(),
        0.0,
        None,
    )?;
    let choice = match &response.choices {
        None => {
            return Err(BuiltinError::TypeError(
                "'NoneType' object is not subscriptable".to_string(),
            )
            .into())
        }
        Some(choices) => match choices.first() {
            None => {
                return Err(BuiltinError::IndexError("list index out of range".to_string()).into())
            }
            Some(choice) => choice,
        },
    };
    let content = choice.content.clone();
    let finish_reason = choice.finish_reason.as_deref();
    if finish_reason == Some("length") {
        LOGGER.warning(&format!(
            "LLM response from {} stopped at the max_tokens limit (finish_reason=length); output is truncated{}.",
            model,
            if content.as_deref().unwrap_or("").is_empty() { " and empty" } else { "" }
        ));
    }
    if content.is_none() {
        LOGGER.warning(&format!(
            "LLM returned no content (model={}, finish_reason={}); returning None.",
            model,
            finish_reason.unwrap_or("None")
        ));
    }
    Ok(content)
}

/// The answer of a blocking client call, read as `_extract_content` reads it. A 2xx body that is no
/// JSON object is returned by the Python client as it is: the usage is stored and recorded as None,
/// then reading `.choices` fails with the AttributeError the facade gives.
fn finish_reply(
    reply: Result<ChatReply, OpenAIError>,
    model: &str,
) -> Result<Option<String>, AnyError> {
    match reply {
        Ok(reply) => extract_content(&reply, model),
        Err(error @ OpenAIError::WrongBodyType { .. }) => {
            set_last_usage(None);
            record_response(None, model, None, 0.0, None)?;
            Err(error.into())
        }
        Err(error) => Err(error.into()),
    }
}

/// `[{"role": "system", "content": system_prompt}]` when it is truthy, then the user message.
pub fn messages(prompt: &str, system_prompt: Option<&str>) -> Vec<Dict> {
    let message = |role: &str, content: &str| {
        let mut m = Dict::new();
        m.insert("role".to_string(), Value::from(role));
        m.insert("content".to_string(), Value::from(content));
        m
    };
    let mut out = Vec::new();
    if let Some(system) = system_prompt.filter(|s| !s.is_empty()) {
        out.push(message("system", system));
    }
    out.push(message("user", prompt));
    out
}

/// One prompt, one answer. Google providers use the genai client, bedrock and anthropic go through
/// litellm, azure-openai through the Azure client, everything else through an OpenAI-compatible
/// client. No temperature is sent. Ok(None): the provider gave no content (e.g. cut at max_tokens
/// before any text).
pub fn call_llm(
    prompt: &str,
    config: &Config,
    model: Option<&str>,
    system_prompt: Option<&str>,
) -> Result<Option<String>, AnyError> {
    let model = model.unwrap_or(&config.main_model);
    let provider = config.provider.as_str();

    if is_google_provider(provider) {
        let (text, usage) =
            crate::llm::google_provider::call_google(prompt, config, model, system_prompt)?;
        set_last_usage(Some(usage));
        return Ok(text);
    }
    if provider == "bedrock" || provider == "anthropic" {
        return call_llm_via_litellm(prompt, config, model, system_prompt);
    }
    if provider == "azure-openai" {
        return call_llm_via_azure(prompt, config, model, system_prompt);
    }

    // Default: OpenAI-compatible. Use the token key that fits the model; when the server refuses it,
    // swap to the other one and ask once more.
    let use_completion_tokens = should_use_max_completion_tokens(model, &config.llm_base_url);
    let (primary_key, fallback_key) = if use_completion_tokens {
        ("max_completion_tokens", "max_tokens")
    } else {
        ("max_tokens", "max_completion_tokens")
    };
    let chat_messages = messages(prompt, system_prompt);
    let reply = blocking_call(|| -> Result<Result<ChatReply, OpenAIError>, AnyError> {
        let client = create_openai_client(config)?;
        Ok(
            match client.create(model, &chat_messages, primary_key, config.max_tokens) {
                Err(error)
                    if error.is_bad_request()
                        && is_unsupported_token_param_error(&error, primary_key) =>
                {
                    LOGGER.info(&format!(
                        "Provider rejected {} for model {}; retrying with {}.",
                        primary_key, model, fallback_key
                    ));
                    client.create(model, &chat_messages, fallback_key, config.max_tokens)
                }
                other => other,
            },
        )
    })?;
    finish_reply(reply, model)
}

/// True when `err` is the OpenAI "unsupported_parameter" error for `param`.
pub fn is_unsupported_token_param_error(err: &OpenAIError, param: &str) -> bool {
    if let Some(Value::Object(body)) = err.body() {
        if let Some(Value::Object(error)) = body.get("error") {
            if error.get("param").and_then(Value::as_str) == Some(param)
                && error.get("code").and_then(Value::as_str) == Some("unsupported_parameter")
            {
                return true;
            }
        }
    }
    // Fallback: a look at the text, for proxies that do not keep the structure.
    let msg = err.to_string().to_lowercase();
    msg.contains("unsupported parameter") && msg.contains(param)
}

/// Bedrock and Anthropic through litellm, which translates the call for the provider.
pub fn call_llm_via_litellm(
    prompt: &str,
    config: &Config,
    model: &str,
    system_prompt: Option<&str>,
) -> Result<Option<String>, AnyError> {
    let litellm_model = get_litellm_model_name(model, &config.provider);
    if config.provider == "bedrock" {
        env_setdefault("AWS_DEFAULT_REGION", &config.aws_region);
        env_setdefault("AWS_REGION_NAME", &config.aws_region);
        LOGGER.debug(&format!(
            "Calling Bedrock model {} in region {}",
            litellm_model, config.aws_region
        ));
    } else if config.provider == "anthropic" {
        LOGGER.debug(&format!(
            "Calling Anthropic model {} via litellm",
            litellm_model
        ));
    }
    let chat_messages: Vec<crate::deps::litellm::Message> = messages(prompt, system_prompt)
        .iter()
        .map(|m| {
            crate::deps::litellm::Message::new(
                m.get("role").and_then(Value::as_str).unwrap_or_default(),
                m.get("content").and_then(Value::as_str).unwrap_or_default(),
            )
        })
        .collect();
    let api_key = if config.provider != "bedrock" {
        Some(config.llm_api_key.as_str())
    } else {
        None
    };
    let max_tokens = u64::try_from(config.max_tokens).unwrap_or(0);
    let response = blocking_call(|| {
        crate::deps::litellm::completion(&litellm_model, &chat_messages, max_tokens, api_key)
    })?;
    extract_content(&reply_from_litellm(response), model)
}

/// Azure OpenAI: the deployment name is the model of the request.
pub fn call_llm_via_azure(
    prompt: &str,
    config: &Config,
    model: &str,
    system_prompt: Option<&str>,
) -> Result<Option<String>, AnyError> {
    let chat_messages = messages(prompt, system_prompt);
    let reply = blocking_call(|| -> Result<Result<ChatReply, OpenAIError>, AnyError> {
        let client = AzureOpenAI::new(
            Some(&config.llm_api_key),
            Some(&config.api_version),
            Some(&config.llm_base_url),
        )?;
        let deployment = if config.azure_deployment.is_empty() {
            model
        } else {
            config.azure_deployment.as_str()
        };
        LOGGER.debug(&format!(
            "Calling Azure OpenAI deployment {} (api_version={})",
            deployment, config.api_version
        ));
        Ok(client.create(deployment, &chat_messages, "max_tokens", config.max_tokens))
    })?;
    finish_reply(reply, model)
}

/// Runs `f` on a new scoped thread that has the caller's test state and waits for it: how a blocking
/// facade (openai, litellm, the genai sync client) is built, called and dropped from code that may be
/// on the event loop's thread.
pub fn blocking_call<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    let context = crate::rt::thread_context();
    std::thread::scope(|scope| {
        let handle = scope.spawn(move || {
            let _entered = context.enter();
            f()
        });
        match handle.join() {
            Ok(value) => value,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(value: Value) -> Dict {
        match value {
            Value::Object(m) => m,
            _ => unreachable!("test messages are objects"),
        }
    }

    #[test]
    fn test_cache_control_on_tool_message_is_message_level() {
        let mut m =
            message(serde_json::json!({"role": "tool", "content": "x", "tool_call_id": "c"}));
        add_cache_control_to_message(&mut m);
        assert_eq!(m["cache_control"], serde_json::json!({"type": "ephemeral"}));
        assert_eq!(m["content"], Value::from("x"));
    }

    #[test]
    fn test_cache_control_on_string_and_list_content() {
        let mut m = message(serde_json::json!({"role": "system", "content": "sys"}));
        add_cache_control_to_message(&mut m);
        assert_eq!(
            m["content"],
            serde_json::json!([{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}}])
        );
        let mut m = message(
            serde_json::json!({"role": "user", "content": [{"type": "text", "text": "a"}, "b", {"type": "text", "text": "c", "cache_control": 1}]}),
        );
        add_cache_control_to_message(&mut m);
        assert_eq!(m["content"][2]["cache_control"], Value::from(1));
        let mut m = message(serde_json::json!({"role": "user", "content": ""}));
        add_cache_control_to_message(&mut m);
        assert_eq!(m["content"], Value::from(""));
    }

    #[test]
    fn test_should_use_max_completion_tokens() {
        assert!(should_use_max_completion_tokens("GPT-4o-mini", ""));
        assert!(should_use_max_completion_tokens(
            "claude",
            "https://api.openai.com/v1"
        ));
        assert!(!should_use_max_completion_tokens(
            "claude-sonnet",
            "http://localhost:4000"
        ));
    }

    #[test]
    fn test_get_litellm_model_name() {
        assert_eq!(get_litellm_model_name("m", "bedrock"), "bedrock/m");
        assert_eq!(get_litellm_model_name("bedrock/m", "bedrock"), "bedrock/m");
        assert_eq!(get_litellm_model_name("m", "anthropic"), "anthropic/m");
        assert_eq!(get_litellm_model_name("m", "openai-compatible"), "m");
    }

    #[test]
    fn test_messages_skip_empty_system_prompt() {
        assert_eq!(messages("p", Some("")).len(), 1);
        let both = messages("p", Some("s"));
        assert_eq!(
            Value::Object(both[0].clone()),
            serde_json::json!({"role": "system", "content": "s"})
        );
        assert_eq!(
            Value::Object(both[1].clone()),
            serde_json::json!({"role": "user", "content": "p"})
        );
    }

    #[test]
    fn test_repair_choice_indexes() {
        let mut response =
            serde_json::json!({"choices": [{"index": null}, {"index": 5}, {"index": null}]});
        repair_choice_indexes(&mut response);
        assert_eq!(
            response,
            serde_json::json!({"choices": [{"index": 0}, {"index": 5}, {"index": 2}]})
        );
    }

    #[test]
    fn test_pop_last_usage_clears() {
        set_last_usage(Some(Dict::new()));
        assert_eq!(pop_last_usage(), Some(Dict::new()));
        assert_eq!(pop_last_usage(), None);
    }
}
