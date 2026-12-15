//! api_usage.py: request-level API accounting, shared with nested agents through a task-local scope.

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::deps::pydantic_ai::{
    self, LocalBoxFuture, ModelError, ModelMessage, ModelRequestParameters, ModelResponse,
    ModelSettings, RequestUsage,
};
use crate::docgen::config::Config;
use crate::llm::backend::{
    add_numbers, usage_to_dict, AddOptions, Dict, LedgerEntry, UsageInput, UsageLedger, UsageObject,
};
use crate::llm::pricing::price_usage;
use crate::py::datetime::monotonic;
use crate::py::exceptions::{AnyError, PyException};

/// `_value(obj, name)`: a dict's key or an object's attribute (None when missing).
fn value_of(usage: UsageInput<'_>, name: &str) -> Option<Value> {
    match usage {
        UsageInput::Dict(dict) => dict.get(name).cloned(),
        UsageInput::Object(object) => object.attr(name),
    }
}

/// `_value(details, "cached_tokens", 0)` where `details` is what `_value` gave before: a dict (or an
/// object, given as a JSON object of its attributes) has the key or gives 0; anything else (None, a
/// number) has no such attribute and gives 0.
fn cached_tokens(details: Option<&Value>) -> Value {
    match details {
        Some(Value::Object(map)) => map
            .get("cached_tokens")
            .cloned()
            .unwrap_or_else(|| Value::from(0)),
        _ => Value::from(0),
    }
}

/// normalize_api_usage: OpenAI aliases and cache details made into inclusive input counts.
///
/// pydantic-ai and Google's adapter already give inclusive input; OpenAI's prompt_tokens also
/// includes cache reads. Aliases and cache subsets are never summed.
pub fn normalize_api_usage(usage: Option<UsageInput<'_>>) -> Option<Dict> {
    let data = usage_to_dict(usage)?;
    let usage = usage?;
    let known = [
        "input_tokens",
        "prompt_tokens",
        "output_tokens",
        "completion_tokens",
    ];
    if data.is_empty() || !known.iter().any(|k| data.contains_key(*k)) {
        return None;
    }
    let details = value_of(usage, "prompt_tokens_details");
    let cached = cached_tokens(details.as_ref());
    // `_value(..) or 0`: None, 0, "" and the like become 0.
    let cached = if crate::llm::backend::truthy(&cached) {
        cached
    } else {
        Value::from(0)
    };
    let zero = Value::from(0);
    let pick = |key: &str, alias: Option<&str>, default: &Value| -> Value {
        data.get(key)
            .or_else(|| alias.and_then(|a| data.get(a)))
            .unwrap_or(default)
            .clone()
    };
    let input = pick("input_tokens", Some("prompt_tokens"), &zero);
    let output = pick("output_tokens", Some("completion_tokens"), &zero);
    let mut out = Dict::new();
    out.insert("input_tokens".to_string(), input.clone());
    out.insert("output_tokens".to_string(), output.clone());
    out.insert(
        "cache_read_tokens".to_string(),
        pick("cache_read_tokens", None, &cached),
    );
    out.insert(
        "cache_write_tokens".to_string(),
        pick("cache_write_tokens", None, &zero),
    );
    out.insert("requests".to_string(), Value::from(1));
    out.insert("total_tokens".to_string(), add_numbers(&input, &output));
    Some(out)
}

/// The accounting scope of one backend call. `clone()` shares the ledger and the entry list, so a
/// nested agent's requests count in its parent's totals.
#[derive(Debug, Clone)]
pub struct UsageContext {
    pub ledger: UsageLedger,
    pub config: Arc<Config>,
    pub kind: String,
    pub target: String,
    entries: Arc<Mutex<Vec<LedgerEntry>>>,
}

/// The keys `UsageContext::totals` adds up, in this order.
const TOTAL_KEYS: [&str; 7] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "total_tokens",
    "requests",
    "cost_usd",
];

impl UsageContext {
    pub fn new(ledger: UsageLedger, config: Arc<Config>, kind: &str, target: &str) -> UsageContext {
        UsageContext {
            ledger,
            config,
            kind: kind.to_string(),
            target: target.to_string(),
            entries: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn entry_list(&self) -> std::sync::MutexGuard<'_, Vec<LedgerEntry>> {
        // Every change under this lock is one push: a poisoned lock still holds whole data.
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `context.entries`: the ledger entries made in this scope (and its nested scopes).
    pub fn entries(&self) -> Vec<LedgerEntry> {
        self.entry_list().clone()
    }

    /// Sums over the entries; None when no entry has one of the keys.
    pub fn totals(&self) -> Option<Dict> {
        let mut totals = Dict::new();
        for entry in self.entries() {
            let entry = entry.get();
            for key in TOTAL_KEYS {
                if let Some(value) = entry.get(key) {
                    let sum = add_numbers(totals.get(key).unwrap_or(&Value::from(0)), value);
                    totals.insert(key.to_string(), sum);
                }
            }
        }
        if totals.is_empty() {
            None
        } else {
            Some(totals)
        }
    }
}

tokio::task_local! {
    /// `_CONTEXT`: the accounting scope of the running task (`None` inside a `usage_target` that had
    /// no parent, as the source sets None there).
    static CONTEXT: Option<UsageContext>;
}

/// `_CONTEXT.get()`: the scope the calling task is in.
pub fn current_context() -> Option<UsageContext> {
    CONTEXT.try_with(Clone::clone).ok().flatten()
}

/// `with track_usage(ledger, config, kind, target) as tracked:` around code that awaits. The scope
/// ends with the body, whichever way it ends (also when the future is dropped).
pub async fn track_usage<T, F: std::future::Future<Output = T>>(
    ledger: &UsageLedger,
    config: &Arc<Config>,
    kind: &str,
    target: &str,
    body: impl FnOnce(UsageContext) -> F,
) -> T {
    let context = UsageContext::new(ledger.clone(), Arc::clone(config), kind, target);
    let scoped = context.clone();
    CONTEXT
        .scope(Some(scoped), async move { body(context).await })
        .await
}

/// The same around sync code (`PydanticAIBackend.complete`).
pub fn track_usage_sync<T>(
    ledger: &UsageLedger,
    config: &Arc<Config>,
    kind: &str,
    target: &str,
    body: impl FnOnce(&UsageContext) -> T,
) -> T {
    let context = UsageContext::new(ledger.clone(), Arc::clone(config), kind, target);
    CONTEXT.sync_scope(Some(context.clone()), || body(&context))
}

/// `with usage_target(target):` — nested agents share accounting but label their own page.
pub async fn usage_target<T>(target: &str, body: impl std::future::Future<Output = T>) -> T {
    let scope = current_context().map(|parent| UsageContext {
        target: target.to_string(),
        ..parent
    });
    CONTEXT.scope(scope, body).await
}

/// record_response(usage, requested_model, *, model, seconds, error).
///
/// Without a scope: the normalized usage. With one: prices it, adds a ledger entry, keeps it in the
/// scope and returns the normalized usage plus cost_usd when priced (None when that is empty).
pub fn record_response(
    usage: Option<UsageInput<'_>>,
    requested_model: &str,
    model: Option<&str>,
    seconds: f64,
    error: Option<&str>,
) -> Result<Option<Dict>, AnyError> {
    let context = current_context();
    let normalized = normalize_api_usage(usage);
    let Some(context) = context else {
        return Ok(normalized);
    };
    let actual_model = model.filter(|m| !m.is_empty()).unwrap_or(requested_model);
    let provider = context.config.provider.clone();
    let priced = price_usage(
        normalized.as_ref(),
        &context.config.pricing,
        &provider,
        actual_model,
        requested_model,
    )?;
    let mut metadata = Dict::new();
    metadata.insert("provider".to_string(), Value::from(provider));
    metadata.insert("requested_model".to_string(), Value::from(requested_model));
    for (key, value) in &priced {
        metadata.insert(key.clone(), value.clone());
    }
    if let Some(error) = error.filter(|e| !e.is_empty()) {
        metadata.insert("error".to_string(), Value::from(error));
    }
    let entry = context.ledger.add(
        &context.kind,
        &context.target,
        normalized.as_ref(),
        AddOptions {
            seconds,
            model: Some(actual_model.to_string()),
            metadata,
        },
    );
    context.entry_list().push(entry);
    let mut out = normalized.unwrap_or_default();
    if let Some(cost) = priced.get("cost_usd") {
        out.insert("cost_usd".to_string(), cost.clone());
    }
    Ok(if out.is_empty() { None } else { Some(out) })
}

/// `pydantic_ai.usage.RequestUsage` as `getattr` reads it: its fields and the properties
/// `total_tokens` and `requests` (always 1). It has no `model_dump` (a dataclass).
impl UsageObject for RequestUsage {
    fn attr(&self, name: &str) -> Option<Value> {
        match name {
            "input_tokens" => Some(Value::from(self.input_tokens)),
            "output_tokens" => Some(Value::from(self.output_tokens)),
            "cache_read_tokens" => Some(Value::from(self.cache_read_tokens)),
            "cache_write_tokens" => Some(Value::from(self.cache_write_tokens)),
            "total_tokens" => Some(Value::from(self.input_tokens + self.output_tokens)),
            "requests" => Some(Value::from(1)),
            "input_audio_tokens" | "cache_audio_read_tokens" | "output_audio_tokens" => {
                Some(Value::from(0))
            }
            "details" => Some(Value::Object(
                self.details
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::from(*v)))
                    .collect(),
            )),
            _ => None,
        }
    }
}

/// UsageModel(wrapped, requested_model): observes each request before FallbackModel can combine
/// the results.
pub struct UsageModel {
    pub requested_model: String,
    wrapped: Rc<dyn pydantic_ai::Model>,
}

impl UsageModel {
    pub fn new(wrapped: Rc<dyn pydantic_ai::Model>, requested_model: &str) -> UsageModel {
        UsageModel {
            requested_model: requested_model.to_string(),
            wrapped,
        }
    }
    pub fn wrapped(&self) -> &Rc<dyn pydantic_ai::Model> {
        &self.wrapped
    }
}

impl pydantic_ai::Model for UsageModel {
    fn model_name(&self) -> String {
        self.wrapped.model_name()
    }
    fn settings(&self) -> Option<ModelSettings> {
        self.wrapped.settings()
    }
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        Box::pin(async move {
            let started = monotonic();
            let result = self
                .wrapped
                .request(messages, model_settings, model_request_parameters)
                .await;
            match result {
                Err(exc) => {
                    // Save the type only: provider errors can hold credentials and prompts.
                    record_response(
                        None,
                        &self.requested_model,
                        None,
                        monotonic() - started,
                        Some(exc.class_name()),
                    )
                    .map_err(ModelError::Other)?;
                    Err(exc)
                }
                Ok(response) => {
                    record_response(
                        Some(UsageInput::Object(&response.usage)),
                        &self.requested_model,
                        response.model_name.as_deref(),
                        monotonic() - started,
                        None,
                    )
                    .map_err(ModelError::Other)?;
                    Ok(response)
                }
            }
        })
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::backend::UsageAttrs;
    use serde_json::json;

    fn dict(value: Value) -> Dict {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    /// A config with only what the accounting reads (provider, pricing).
    fn config(pricing: Value) -> Arc<Config> {
        Arc::new(Config {
            repo_path: String::new(),
            output_dir: String::new(),
            dependency_graph_dir: String::new(),
            docs_dir: String::new(),
            max_depth: 2,
            llm_base_url: String::new(),
            llm_api_key: String::new(),
            main_model: "main".into(),
            cluster_model: "cluster".into(),
            fallback_model: "backup".into(),
            provider: "openai-compatible".into(),
            aws_region: String::new(),
            api_version: String::new(),
            azure_deployment: String::new(),
            google_project: String::new(),
            google_location: String::new(),
            max_tokens: 0,
            min_token_per_module: 0,
            max_token_per_module: 0,
            max_token_per_leaf_module: 0,
            min_modules_for_super_grouping: 0,
            max_leaf_nodes_per_cluster: 0,
            request_limit: 0,
            agent_retries: 0,
            prompt_caching: false,
            pricing: dict(pricing),
            agent_instructions: None,
            use_gitignore: false,
            artifacts_enabled: false,
            artifact_token_budget: 0,
            with_prose: false,
            layout: String::new(),
            cluster_batch_cache: false,
        })
    }

    fn rates() -> Value {
        json!({"openai-compatible": {"main": {"input": 1, "output": 2, "cache_read": 0.25, "cache_write": 1.5}}})
    }

    fn response_usage() -> RequestUsage {
        RequestUsage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_tokens: 40,
            ..RequestUsage::default()
        }
    }

    #[test]
    fn test_openai_usage_aliases_and_cached_details() {
        let usage = UsageAttrs(dict(json!({
            "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
            "prompt_tokens_details": {"cached_tokens": 40}
        })));
        let normalized = normalize_api_usage(Some(UsageInput::Object(&usage))).unwrap();
        assert_eq!(normalized["total_tokens"], json!(120));
        assert_eq!(normalized["input_tokens"], json!(100));
        assert_eq!(normalized["cache_read_tokens"], json!(40));
        assert!(!normalized.contains_key("prompt_tokens"));
        let keys: Vec<&str> = normalized.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_write_tokens",
                "requests",
                "total_tokens"
            ]
        );
        let only_requests = dict(json!({"requests": 1}));
        assert_eq!(
            normalize_api_usage(Some(UsageInput::Dict(&only_requests))),
            None
        );
        assert_eq!(normalize_api_usage(None), None);
        let null_cached =
            dict(json!({"prompt_tokens": 5, "prompt_tokens_details": {"cached_tokens": null}}));
        assert_eq!(
            normalize_api_usage(Some(UsageInput::Dict(&null_cached))).unwrap()["cache_read_tokens"],
            json!(0)
        );
    }

    #[test]
    fn test_record_response_without_scope() {
        let usage = response_usage();
        let got = record_response(Some(UsageInput::Object(&usage)), "main", None, 0.0, None)
            .unwrap()
            .unwrap();
        assert_eq!(got["input_tokens"], json!(100));
        assert_eq!(got["cache_read_tokens"], json!(40));
        assert!(!got.contains_key("cost_usd"));
        assert_eq!(
            record_response(None, "main", None, 0.0, None).unwrap(),
            None
        );
    }

    #[test]
    fn test_complete_records_actual_model_and_configured_cost() {
        let ledger = UsageLedger::new();
        let cfg = config(
            json!({"openai-compatible": {"main": {"input": 1, "output": 2, "cache_read": 0.25, "cache_write": 1.5}}}),
        );
        let usage = UsageAttrs(dict(json!({
            "prompt_tokens": 100, "completion_tokens": 20, "prompt_tokens_details": {"cached_tokens": 40}
        })));
        let _phase = ledger.in_phase("overview", "repo");
        let totals = track_usage_sync(&ledger, &cfg, "complete", "", |tracked| {
            let got = record_response(
                Some(UsageInput::Object(&usage)),
                "main",
                Some("alias"),
                0.5,
                None,
            )
            .unwrap();
            assert_eq!(got.unwrap()["cost_usd"], json!(0.00011));
            tracked.totals()
        });
        assert!(current_context().is_none());
        let report = ledger.summary();
        assert_eq!(report["n_calls"], json!(1));
        assert_eq!(report["calls"][0]["model"], json!("alias"));
        assert_eq!(report["calls"][0]["requested_model"], json!("main"));
        assert_eq!(report["calls"][0]["target"], json!("repo"));
        assert_eq!(report["calls"][0]["pricing_model"], json!("main"));
        assert_eq!(report["totals"]["cost_usd"], json!(0.00011));
        assert_eq!(
            totals.unwrap(),
            report["totals"].as_object().unwrap().clone()
        );
    }

    #[test]
    fn test_nested_requests_counted_once_with_own_targets() {
        let ledger = UsageLedger::new();
        let cfg = config(rates());
        let usage = response_usage();
        let record = || {
            record_response(
                Some(UsageInput::Object(&usage)),
                "main",
                Some("main"),
                0.0,
                None,
            )
            .unwrap()
        };
        let totals = crate::rt::block_on(track_usage(
            &ledger,
            &cfg,
            "module_agent",
            "parent",
            |scope| async move {
                record();
                usage_target("child", async {
                    assert_eq!(current_context().unwrap().target, "child");
                    record();
                })
                .await;
                record();
                scope.totals()
            },
        ));
        assert_eq!(totals.unwrap()["input_tokens"], json!(300));
        let report = ledger.summary();
        assert_eq!(report["n_calls"], json!(3));
        let targets: Vec<&Value> = report["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| &c["target"])
            .collect();
        assert_eq!(
            targets,
            [&json!("parent"), &json!("child"), &json!("parent")]
        );
        assert_eq!(report["totals"]["total_tokens"], json!(360));
        assert_eq!(report["cost_status"], json!("complete"));
        // No parent: the body runs with no scope.
        crate::rt::block_on(usage_target("x", async {
            assert!(current_context().is_none())
        }));
    }

    #[test]
    fn test_unpriced_request_and_error_entry() {
        let ledger = UsageLedger::new();
        let cfg = config(json!({}));
        track_usage_sync(&ledger, &cfg, "update_agent", "page", |_| {
            assert_eq!(
                record_response(None, "main", None, 0.25, Some("ModelHTTPError")).unwrap(),
                None
            );
        });
        let report = ledger.summary();
        let call = &report["calls"][0];
        assert_eq!(call["error"], json!("ModelHTTPError"));
        assert_eq!(call["cost_source"], json!("unknown"));
        assert_eq!(call["usage_reported"], json!(false));
        assert_eq!(report["unknown_usage_calls"], json!(1));
        assert_eq!(report["unpriced_models"], json!(["main"]));
        let keys: Vec<&str> = call
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "phase",
                "kind",
                "target",
                "model",
                "seconds",
                "usage_reported",
                "provider",
                "requested_model",
                "cost_source",
                "error"
            ]
        );
    }
}
