//! google_provider.py: the native Google provider, Gemini API (`google`) and Vertex AI (`google-vertex`).
//!
//! Agent loops use the pydantic_ai facade's `GoogleModel` with a genai client built here
//! (`GoogleProvider(client=..)`). One-shot completions use the sync genai client, run through
//! `llm_services::blocking_call` because callers may be on the event loop's thread.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::Value;

use crate::deps::genai::types::{
    str_or_none, FinishReason, GenerateContentConfig, GenerateContentResponse,
    GenerateContentResponseUsageMetadata,
};
use crate::deps::genai::{Auth, Client};
use crate::deps::pydantic_ai::{GoogleModel, GoogleProvider, ModelSettings};
use crate::docgen::config::Config;
use crate::llm::api_usage::{normalize_api_usage, record_response};
use crate::llm::backend::{Dict, UsageInput};
use crate::llm::llm_services::blocking_call;
use crate::llm::pricing::price_usage;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::patch::Patch;

static LOGGER: Logger = Logger::new("codewiki.src.be.google_provider");

/// gemini-3.x models are served from the global, us and eu locations; the SDK default (us-central1)
/// does not serve them.
pub const DEFAULT_VERTEX_LOCATION: &str = "global";
/// The OpenAI SDK's default request timeout; the genai facade's client has it built in.
pub const TIMEOUT_MS: u64 = 600_000;
/// The same: the genai facade's client retries three times.
pub const RETRY_ATTEMPTS: u32 = 3;
pub const MODEL_PREFIXES: [&str; 5] = [
    "google/",
    "models/",
    "google-gla:",
    "google-vertex:",
    "google-cloud:",
];

/// Strips the first routing prefix (`google/`, `google-gla:` ..) the Google API rejects.
pub fn normalise_model_name(name: &str) -> &str {
    for prefix in MODEL_PREFIXES {
        if let Some(rest) = name.strip_prefix(prefix) {
            return rest;
        }
    }
    name
}

/// The keyword arguments of `genai.Client(..)` as the source gives them.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientArgs {
    pub vertexai: bool,
    pub api_key: Option<String>,
    pub project: Option<String>,
    pub location: Option<String>,
}
pub type GenaiClientFactory = Arc<dyn Fn(&ClientArgs) -> Result<Client, AnyError> + Send + Sync>;
pub static GENAI_CLIENT: Patch<GenaiClientFactory> =
    Patch::new("codewiki.src.be.google_provider.genai.Client");

/// `genai.Client(**args)`: the test's factory when one is set, else the facade's client.
fn build_client(args: &ClientArgs) -> Result<Client, AnyError> {
    if let Some(factory) = GENAI_CLIENT.get() {
        return factory(args);
    }
    let auth = if args.vertexai {
        Auth::Vertex {
            project: args.project.clone().unwrap_or_default(),
            location: args.location.clone().unwrap_or_default(),
        }
    } else {
        Auth::ApiKey(args.api_key.clone().unwrap_or_default())
    };
    Ok(Client::new(auth)?)
}

/// Builds a genai client for `google` (API key) or `google-vertex` (Application Default Credentials).
pub fn create_client(
    provider: &str,
    api_key: Option<&str>,
    project: &str,
    location: &str,
) -> Result<Client, AnyError> {
    if provider == "google-vertex" {
        let project = if project.is_empty() {
            crate::py::env::var("GOOGLE_CLOUD_PROJECT").unwrap_or_default()
        } else {
            project.to_string()
        };
        if project.is_empty() {
            return Err(BuiltinError::ValueError(
                "google-vertex needs a Google Cloud project: pass --google-project \
                 ('codewiki config set --google-project <id>') or set GOOGLE_CLOUD_PROJECT."
                    .to_string(),
            )
            .into());
        }
        let location = if location.is_empty() {
            crate::py::env::var("GOOGLE_CLOUD_LOCATION")
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| DEFAULT_VERTEX_LOCATION.to_string())
        } else {
            location.to_string()
        };
        // Never an api_key: with one, genai switches to Vertex Express Mode, and the stored key may
        // belong to another provider.
        return build_client(&ClientArgs {
            vertexai: true,
            api_key: None,
            project: Some(project),
            location: Some(location),
        });
    }
    let key = match api_key {
        Some(key) if !key.is_empty() => key,
        _ => {
            return Err(BuiltinError::ValueError(
                "google needs a Gemini API key: run 'codewiki config set --api-key <key>' \
                 or set GEMINI_API_KEY before 'config set'."
                    .to_string(),
            )
            .into())
        }
    };
    build_client(&ClientArgs {
        vertexai: false,
        api_key: Some(key.to_string()),
        project: None,
        location: None,
    })
}

pub type CheckAccessFn =
    Arc<dyn Fn(&str, Option<&str>, &str, &str, &str) -> Result<(), AnyError> + Send + Sync>;
pub static CHECK_ACCESS: Patch<CheckAccessFn> =
    Patch::new("codewiki.src.be.google_provider.check_access");

/// Fails when the credentials cannot see `model` (auth, project, location or name wrong).
pub fn check_access(
    provider: &str,
    api_key: Option<&str>,
    model: &str,
    project: &str,
    location: &str,
) -> Result<(), AnyError> {
    if let Some(f) = CHECK_ACCESS.get() {
        return f(provider, api_key, model, project, location);
    }
    // The sync client blocks and owns a runtime: build, call and drop it off the caller's thread.
    blocking_call(|| -> Result<(), AnyError> {
        let client = create_client(provider, api_key, project, location)?;
        client.get_model(normalise_model_name(model))?;
        Ok(())
    })
}

/// `_client_for(config)`.
pub fn client_for(config: &Config) -> Result<Client, AnyError> {
    create_client(
        &config.provider,
        Some(&config.llm_api_key),
        &config.google_project,
        &config.google_location,
    )
}

/// The one call a one-shot completion makes on the client (`client.models.generate_content`), sync.
pub trait GoogleSyncClient: Send + Sync {
    fn generate_content(
        &self,
        model: &str,
        contents: &str,
        config: &GenerateContentConfig,
    ) -> Result<GenerateContentResponse, AnyError>;
}
impl GoogleSyncClient for Client {
    fn generate_content(
        &self,
        model: &str,
        contents: &str,
        config: &GenerateContentConfig,
    ) -> Result<GenerateContentResponse, AnyError> {
        Ok(Client::generate_content(self, model, contents, config)?)
    }
}

pub type SyncClientFactory =
    Arc<dyn Fn(&Config) -> Result<Arc<dyn GoogleSyncClient>, AnyError> + Send + Sync>;
pub static CLIENT_FOR: Patch<SyncClientFactory> =
    Patch::new("codewiki.src.be.google_provider._client_for");
pub type SyncClientKey = (String, Option<String>, String, String);
pub type SyncClients = Arc<Mutex<HashMap<SyncClientKey, Arc<dyn GoogleSyncClient>>>>;

/// `_SYNC_CLIENTS` of the process: one sync client per credential set.
static PROCESS_SYNC_CLIENTS: LazyLock<SyncClients> =
    LazyLock::new(|| Arc::new(Mutex::new(HashMap::new())));

/// The cache a test set, else the process's.
pub fn sync_clients() -> SyncClients {
    SYNC_CLIENTS
        .get()
        .unwrap_or_else(|| PROCESS_SYNC_CLIENTS.clone())
}
pub static SYNC_CLIENTS: Patch<SyncClients> =
    Patch::new("codewiki.src.be.google_provider._SYNC_CLIENTS");

/// `_sync_client_for(config)`: the cached client of the credential set, built on first use.
pub fn sync_client_for(config: &Config) -> Result<Arc<dyn GoogleSyncClient>, AnyError> {
    let key: SyncClientKey = (
        config.provider.clone(),
        Some(config.llm_api_key.clone()),
        config.google_project.clone(),
        config.google_location.clone(),
    );
    let clients = sync_clients();
    let cached = clients
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned();
    if let Some(client) = cached {
        return Ok(client);
    }
    let client: Arc<dyn GoogleSyncClient> = match CLIENT_FOR.get() {
        Some(f) => f(config)?,
        None => Arc::new(client_for(config)?),
    };
    clients
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, client.clone());
    Ok(client)
}

/// GoogleModel for the agent loop. No temperature and no thinking config: the model defaults apply.
pub fn create_google_model(config: &Config, model_name: &str) -> Result<GoogleModel, AnyError> {
    let provider = GoogleProvider::new(client_for(config)?);
    Ok(GoogleModel::new(
        normalise_model_name(model_name),
        provider,
        Some(ModelSettings::max_tokens(config.max_tokens)),
    ))
}

/// `_usage_dict(metadata)`.
pub fn usage_dict(metadata: Option<&GenerateContentResponseUsageMetadata>) -> Dict {
    let mut usage = Dict::new();
    let Some(metadata) = metadata else {
        usage.insert("requests".to_string(), Value::from(1));
        return usage;
    };
    let input_tokens = metadata.prompt_token_count.unwrap_or(0)
        + metadata.tool_use_prompt_token_count.unwrap_or(0);
    // Thinking is billed as output.
    let output_tokens =
        metadata.candidates_token_count.unwrap_or(0) + metadata.thoughts_token_count.unwrap_or(0);
    usage.insert("input_tokens".to_string(), Value::from(input_tokens));
    usage.insert("output_tokens".to_string(), Value::from(output_tokens));
    usage.insert("requests".to_string(), Value::from(1));
    if let Some(cached) = metadata.cached_content_token_count.filter(|n| *n != 0) {
        usage.insert("cache_read_tokens".to_string(), Value::from(cached));
    }
    usage
}

/// One-shot completion: (text or None, usage). Empty, truncated-before-text or blocked output is
/// logged and given as None, never raised.
pub fn call_google(
    prompt: &str,
    config: &Config,
    model: &str,
    system_prompt: Option<&str>,
) -> Result<(Option<String>, Dict), AnyError> {
    let name = normalise_model_name(model);
    let client = sync_client_for(config)?;
    let request_config = GenerateContentConfig {
        system_instruction: system_prompt.filter(|s| !s.is_empty()).map(str::to_string),
        max_output_tokens: u64::try_from(config.max_tokens).ok(),
    };
    let response = {
        let client = client.clone();
        blocking_call(move || client.generate_content(name, prompt, &request_config))
    }?;
    drop(client);

    let mut usage = usage_dict(response.usage_metadata.as_ref());
    let actual_model = response
        .model_version
        .clone()
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| name.to_string());
    let normalized = normalize_api_usage(Some(UsageInput::Dict(&usage)));
    let priced = price_usage(
        normalized.as_ref(),
        &config.pricing,
        &config.provider,
        &actual_model,
        model,
    )?;
    if let Some(cost) = priced.get("cost_usd") {
        usage.insert("cost_usd".to_string(), cost.clone());
    }
    record_response(
        Some(UsageInput::Dict(&usage)),
        model,
        Some(&actual_model),
        0.0,
        None,
    )?;

    let Some(candidate) = response.candidates.as_ref().and_then(|c| c.first()) else {
        let reason = response
            .prompt_feedback
            .as_ref()
            .and_then(|f| f.block_reason.as_ref());
        LOGGER.warning(&format!(
            "Gemini returned no candidates (model={}, block_reason={}).",
            name,
            str_or_none(reason)
        ));
        return Ok((None, usage));
    };
    let finish = candidate.finish_reason.as_ref();
    let text: String = candidate
        .content
        .as_ref()
        .and_then(|c| c.parts.as_ref())
        .map(|parts| {
            parts
                .iter()
                .filter(|p| !p.thought.unwrap_or(false))
                .filter_map(|p| p.text.as_deref())
                .collect()
        })
        .unwrap_or_default();
    let text = if text.is_empty() { None } else { Some(text) };
    if finish == Some(&FinishReason::MAX_TOKENS) {
        LOGGER.warning(&format!(
            "Gemini response from {} stopped at max_output_tokens (finish_reason=MAX_TOKENS); \
             output is truncated{}. Thinking tokens count against this limit.",
            name,
            if text.is_none() { " and empty" } else { "" }
        ));
    } else if text.is_none() {
        LOGGER.warning(&format!(
            "Gemini returned no text (model={}, finish_reason={}).",
            name,
            str_or_none(finish)
        ));
    }
    Ok((text, usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalise_model_name_strips_one_prefix() {
        assert_eq!(
            normalise_model_name("google/gemini-3.8-flash"),
            "gemini-3.8-flash"
        );
        assert_eq!(normalise_model_name("google-vertex:gemini"), "gemini");
        assert_eq!(normalise_model_name("models/google/x"), "google/x");
        assert_eq!(normalise_model_name("gemini"), "gemini");
    }

    #[test]
    fn test_usage_dict_sums_tool_prompt_and_thoughts() {
        assert_eq!(
            Value::Object(usage_dict(None)),
            serde_json::json!({"requests": 1})
        );
        let metadata = GenerateContentResponseUsageMetadata {
            prompt_token_count: Some(100),
            cached_content_token_count: Some(40),
            candidates_token_count: Some(20),
            thoughts_token_count: Some(30),
            ..Default::default()
        };
        let usage = usage_dict(Some(&metadata));
        assert_eq!(
            Value::Object(usage),
            serde_json::json!({"input_tokens": 100, "output_tokens": 50, "requests": 1, "cache_read_tokens": 40})
        );
        let metadata = GenerateContentResponseUsageMetadata {
            prompt_token_count: Some(5),
            cached_content_token_count: Some(0),
            ..Default::default()
        };
        let usage = usage_dict(Some(&metadata));
        assert!(!usage.contains_key("cache_read_tokens"));
        assert_eq!(usage["output_tokens"], Value::from(0));
    }
}
