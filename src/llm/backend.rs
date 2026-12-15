//! backend.py: the backend interface over the API and subscription LLM paths, the usage ledger and
//! the provider tests.
//!
//! Two backends implement [`LLMBackend`]: `PydanticAIBackend` (API keys, and Google credentials for
//! Vertex AI) and `CawBackend` (the `claude` / `codex` programs, the user's subscription). Provider
//! selection happens in one place: [`get_backend`].

use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;

use serde_json::Value;

use crate::analysis::models::Node;
use crate::docgen::config::Config;
use crate::llm::agent_tools::deps::CodeWikiDeps;
use crate::llm::caw_backend::CawBackend;
use crate::llm::pydantic_ai_backend::PydanticAIBackend;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::fmt::round_half_even;

/// A Python dict that is written to JSON: keys keep insertion order.
pub type Dict = serde_json::Map<String, serde_json::Value>;
/// The future of an `async def` that is called through a trait object. Not `Send`.
pub type LocalBoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;

/// Result of one agent run whose last message matters (the updater).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentReply {
    pub text: String,
    pub usage: Option<Dict>,
    pub seconds: f64,
    pub meta: Dict,
}

impl AgentReply {
    pub fn new(text: impl Into<String>) -> AgentReply {
        AgentReply {
            text: text.into(),
            usage: None,
            seconds: 0.0,
            meta: Dict::new(),
        }
    }
}

/// A provider's usage object, as `getattr(usage, name, None)` reads it.
pub trait UsageObject {
    fn attr(&self, name: &str) -> Option<serde_json::Value>;
    fn model_dump(&self) -> Option<Result<Dict, AnyError>> {
        None
    }
}

/// An object given by its attributes (Python's `SimpleNamespace(..)`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsageAttrs(pub Dict);

impl UsageObject for UsageAttrs {
    fn attr(&self, name: &str) -> Option<serde_json::Value> {
        self.0.get(name).cloned()
    }
}

/// The `usage: Any` argument.
#[derive(Clone, Copy)]
pub enum UsageInput<'a> {
    Dict(&'a Dict),
    Object(&'a dyn UsageObject),
}

/// usage_to_dict.
pub fn usage_to_dict(usage: Option<UsageInput<'_>>) -> Option<Dict> {
    match usage? {
        UsageInput::Dict(dict) => {
            let out: Dict = dict
                .iter()
                .filter(|(_, v)| v.is_number())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            non_empty(out)
        }
        UsageInput::Object(object) => {
            let mut out = Dict::new();
            for key in USAGE_ATTRS {
                if let Some(value) = object.attr(key).filter(Value::is_number) {
                    out.insert(key.to_string(), value);
                }
            }
            if out.is_empty() {
                if let Some(dumped) = object.model_dump() {
                    // The source's test here is `isinstance(v, (int, float))`: a bool passes.
                    return match dumped {
                        Ok(dump) => Some(
                            dump.into_iter()
                                .filter(|(_, v)| v.is_number() || v.is_boolean())
                                .collect(),
                        ),
                        Err(_) => None,
                    };
                }
            }
            non_empty(out)
        }
    }
}

/// The attributes `usage_to_dict` reads from a usage object, in this order.
const USAGE_ATTRS: [&str; 9] = [
    "input_tokens",
    "output_tokens",
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "requests",
    "cost_usd",
];

/// `d or None`.
fn non_empty(dict: Dict) -> Option<Dict> {
    if dict.is_empty() {
        None
    } else {
        Some(dict)
    }
}

/// Python's truth test of a JSON value (`if v:`).
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i != 0,
            (None, Some(u)) => u != 0,
            _ => n.as_f64().is_some_and(|f| f != 0.0),
        },
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A JSON number or bool as Python's int (`i128`, so that u64 values fit) or float.
fn as_int(value: &Value) -> Option<i128> {
    match value {
        Value::Bool(b) => Some(i128::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        _ => None,
    }
}

fn int_value(i: i128) -> Value {
    if let Ok(v) = i64::try_from(i) {
        Value::from(v)
    } else if let Ok(v) = u64::try_from(i) {
        Value::from(v)
    } else {
        Value::from(i as f64)
    }
}

pub const TOKEN_KEYS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "prompt_tokens",
    "completion_tokens",
];

/// Python's `a + b` of two JSON numbers.
/// A bool counts as the int 0 or 1, as in Python; any other value (never met: the ledger keeps numbers
/// only under the keys that are summed) counts as 0.
pub fn add_numbers(a: &serde_json::Value, b: &serde_json::Value) -> serde_json::Value {
    match (as_int(a), as_int(b)) {
        (Some(x), Some(y)) => match x.checked_add(y) {
            Some(sum) => int_value(sum),
            None => Value::from(x as f64 + y as f64),
        },
        _ => Value::from(as_float(a) + as_float(b)),
    }
}

/// The float value of a JSON number or bool (0.0 for anything else).
fn as_float(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::Bool(b) => f64::from(u8::from(*b)),
        _ => 0.0,
    }
}

/// Every LLM call of one run, with its tokens and cost. A handle: `clone()` is the same ledger.
#[derive(Debug, Clone)]
pub struct UsageLedger {
    inner: Arc<std::sync::Mutex<LedgerState>>,
}

#[derive(Debug)]
struct LedgerState {
    phase: String,
    target: String,
    entries: Vec<Dict>,
    incomplete: bool,
}

impl Default for UsageLedger {
    fn default() -> Self {
        UsageLedger {
            inner: Arc::new(std::sync::Mutex::new(LedgerState {
                phase: "generate".to_string(),
                target: String::new(),
                entries: Vec::new(),
                incomplete: false,
            })),
        }
    }
}

impl UsageLedger {
    pub fn new() -> UsageLedger {
        UsageLedger::default()
    }

    /// The ledger's state. A thread that panicked while holding the lock left whole data behind (every
    /// change under the lock is one push or one assignment), so a poisoned lock is still used.
    fn state(&self) -> std::sync::MutexGuard<'_, LedgerState> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn phase(&self) -> String {
        self.state().phase.clone()
    }
    pub fn target(&self) -> String {
        self.state().target.clone()
    }
    pub fn incomplete(&self) -> bool {
        self.state().incomplete
    }
    pub fn set_incomplete(&self, incomplete: bool) {
        self.state().incomplete = incomplete;
    }
    pub fn entries(&self) -> Vec<Dict> {
        self.state().entries.clone()
    }
    pub fn len(&self) -> usize {
        self.state().entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.state().entries.is_empty()
    }

    /// `with ledger.in_phase(name, target):` — the guard puts the old phase and target back.
    pub fn in_phase(&self, name: &str, target: &str) -> PhaseGuard {
        let mut state = self.state();
        let old_phase = std::mem::replace(&mut state.phase, name.to_string());
        let old_target = std::mem::replace(&mut state.target, target.to_string());
        drop(state);
        PhaseGuard {
            ledger: self.clone(),
            old_phase,
            old_target,
        }
    }

    /// add(kind, target, usage, *, seconds, model, **metadata): one entry, in the source's key order.
    pub fn add(
        &self,
        kind: &str,
        target: &str,
        usage: Option<&Dict>,
        options: AddOptions,
    ) -> LedgerEntry {
        let mut state = self.state();
        let mut entry = Dict::new();
        entry.insert("phase".to_string(), Value::from(state.phase.clone()));
        entry.insert("kind".to_string(), Value::from(kind));
        let target = if target.is_empty() {
            state.target.clone()
        } else {
            target.to_string()
        };
        entry.insert("target".to_string(), Value::from(target));
        entry.insert(
            "model".to_string(),
            Value::from(options.model.unwrap_or_default()),
        );
        entry.insert(
            "seconds".to_string(),
            Value::from(round_half_even(options.seconds, 2)),
        );
        // A key given twice keeps its first place and takes the last value (dict semantics).
        for (key, value) in usage.into_iter().flatten() {
            entry.insert(key.clone(), value.clone());
        }
        entry.insert("usage_reported".to_string(), Value::from(usage.is_some()));
        for (key, value) in options.metadata {
            entry.insert(key, value);
        }
        state.entries.push(entry);
        let index = state.entries.len() - 1;
        drop(state);
        LedgerEntry {
            ledger: self.clone(),
            index,
        }
    }

    /// summary(): one accounting result, grouped for display without charging twice.
    pub fn summary(&self) -> Dict {
        let (entries, incomplete) = {
            let state = self.state();
            (state.entries.clone(), state.incomplete)
        };
        let mut totals = Dict::new();
        let mut by_phase: IndexMap<String, Dict> = IndexMap::new();
        let mut by_model: IndexMap<String, Dict> = IndexMap::new();
        let mut unpriced: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut priced_calls = 0usize;
        let mut unknown_usage = 0i64;
        for e in &entries {
            let phase = group_name(e.get("phase"), None);
            let model = group_name(e.get("model"), Some("<default>"));
            let phase_totals = by_phase.entry(phase).or_insert_with(new_group);
            let model_totals = by_model.entry(model.clone()).or_insert_with(new_group);
            // `by_phase` and `by_model` are two maps, so both groups can be held at once.
            increment(phase_totals, "calls");
            increment(model_totals, "calls");
            for (k, v) in e {
                if !SUMMED_KEYS.contains(&k.as_str()) || !v.is_number() {
                    continue;
                }
                accumulate(&mut totals, k, v);
                accumulate(phase_totals, k, v);
                accumulate(model_totals, k, v);
            }
            if is_priced(e) {
                priced_calls += 1;
            } else {
                unpriced.insert(model);
                increment(phase_totals, "unpriced_calls");
                increment(model_totals, "unpriced_calls");
            }
            if !e.get("usage_reported").map_or(true, truthy) {
                unknown_usage += 1;
            }
        }
        if entries.is_empty() {
            totals.insert("cost_usd".to_string(), Value::from(0.0));
        }
        let status = if priced_calls == entries.len() {
            "complete"
        } else if priced_calls > 0 {
            "partial"
        } else {
            "unknown"
        };
        let mut out = Dict::new();
        out.insert("schema_version".to_string(), Value::from(2));
        out.insert(
            "scope".to_string(),
            Value::from("this run only (modules resumed from disk cost nothing)"),
        );
        out.insert("currency".to_string(), Value::from("USD"));
        out.insert("cost_status".to_string(), Value::from(status));
        out.insert("incomplete".to_string(), Value::from(incomplete));
        out.insert(
            "unknown_usage_calls".to_string(),
            Value::from(unknown_usage),
        );
        out.insert("n_calls".to_string(), Value::from(entries.len()));
        out.insert("totals".to_string(), Value::Object(totals));
        out.insert("by_phase".to_string(), groups_value(by_phase));
        out.insert("by_model".to_string(), groups_value(by_model));
        out.insert(
            "unpriced_models".to_string(),
            Value::Array(unpriced.into_iter().map(Value::from).collect()),
        );
        out.insert(
            "calls".to_string(),
            Value::Array(entries.into_iter().map(Value::Object).collect()),
        );
        out
    }
}

/// The keys `summary` adds up.
const SUMMED_KEYS: [&str; 9] = [
    "input_tokens",
    "output_tokens",
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "requests",
    "cost_usd",
];

/// The dict key a phase or model is grouped by: `e["phase"]`, `e["model"] or "<default>"`.
fn group_name(value: Option<&Value>, default: Option<&str>) -> String {
    match (value, default) {
        (Some(v), Some(d)) if !truthy(v) => d.to_string(),
        (None, Some(d)) => d.to_string(),
        (Some(Value::String(s)), _) => s.clone(),
        (Some(v), _) => crate::py::fmt::str_value(v),
        (None, None) => String::new(),
    }
}

fn new_group() -> Dict {
    let mut group = Dict::new();
    group.insert("calls".to_string(), Value::from(0));
    group
}

/// `group[key] = group.get(key, 0) + 1`.
fn increment(group: &mut Dict, key: &str) {
    accumulate(group, key, &Value::from(1));
}

/// `group[key] = group.get(key, 0) + value`.
fn accumulate(group: &mut Dict, key: &str, value: &Value) {
    let sum = add_numbers(group.get(key).unwrap_or(&Value::from(0)), value);
    group.insert(key.to_string(), sum);
}

fn groups_value(groups: IndexMap<String, Dict>) -> Value {
    Value::Object(
        groups
            .into_iter()
            .map(|(k, v)| (k, Value::Object(v)))
            .collect(),
    )
}

/// Python's `v != 0` is false: a zero int or float, or False.
fn equals_zero(value: &Value) -> bool {
    match value {
        Value::Bool(b) => !*b,
        Value::Number(_) => !truthy(value),
        _ => false,
    }
}

/// Legacy integrations use zero for "no rate"; an explicitly priced zero is valid.
fn is_priced(e: &Dict) -> bool {
    let Some(cost) = e.get("cost_usd").filter(|v| !v.is_null()) else {
        return false;
    };
    let source_set = matches!(
        e.get("cost_source").and_then(Value::as_str),
        Some("configured") | Some("provider")
    );
    !equals_zero(cost) || source_set || !TOKEN_KEYS.iter().any(|k| e.get(*k).is_some_and(truthy))
}

/// The keyword arguments of `add`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AddOptions {
    pub seconds: f64,
    pub model: Option<String>,
    pub metadata: Dict,
}

pub struct PhaseGuard {
    ledger: UsageLedger,
    old_phase: String,
    old_target: String,
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        let mut state = self.ledger.state();
        state.phase = std::mem::take(&mut self.old_phase);
        state.target = std::mem::take(&mut self.old_target);
    }
}

/// The dict `add` returned: the SAME entry the ledger keeps.
#[derive(Debug, Clone)]
pub struct LedgerEntry {
    ledger: UsageLedger,
    index: usize,
}

impl LedgerEntry {
    pub fn get(&self) -> Dict {
        self.ledger
            .state()
            .entries
            .get(self.index)
            .cloned()
            .unwrap_or_default()
    }
    pub fn set(&self, key: &str, value: serde_json::Value) {
        if let Some(entry) = self.ledger.state().entries.get_mut(self.index) {
            entry.insert(key.to_string(), value);
        }
    }
}

pub const CAW_PROVIDERS: [&str; 2] = ["claude-code", "codex"];
pub const GOOGLE_PROVIDERS: [&str; 2] = ["google", "google-vertex"];

/// True if `provider` uses caw (CLI subscription mode).
pub fn is_caw_provider(provider: &str) -> bool {
    CAW_PROVIDERS.contains(&provider)
}
/// True if `provider` talks to Gemini natively (Gemini API or Vertex AI).
pub fn is_google_provider(provider: &str) -> bool {
    GOOGLE_PROVIDERS.contains(&provider)
}
/// True if `provider` authenticates with a stored API key. caw providers use the CLI's OAuth login,
/// google-vertex uses Google credentials.
pub fn needs_api_key(provider: &str) -> bool {
    !is_caw_provider(provider) && provider != "google-vertex"
}
/// True if `provider` needs a configured base URL.
pub fn needs_base_url(provider: &str) -> bool {
    !is_caw_provider(provider) && !is_google_provider(provider)
}

/// What every backend holds (`last_usage`, `_usage_ledger`).
#[derive(Debug, Default)]
pub struct BackendBase {
    last_usage: std::sync::Mutex<Option<Dict>>,
    ledger: std::sync::Mutex<Option<UsageLedger>>,
}

impl BackendBase {
    /// last_usage None, a ledger made on first use.
    pub fn new() -> BackendBase {
        BackendBase::default()
    }
    /// `backend._usage_ledger = ledger`.
    pub fn with_ledger(ledger: UsageLedger) -> BackendBase {
        BackendBase {
            last_usage: std::sync::Mutex::new(None),
            ledger: std::sync::Mutex::new(Some(ledger)),
        }
    }
    pub fn last_usage(&self) -> Option<Dict> {
        lock(&self.last_usage).clone()
    }
    pub fn set_last_usage(&self, usage: Option<Dict>) {
        *lock(&self.last_usage) = usage;
    }
    /// The same ledger on every call (made on the first).
    pub fn usage_ledger(&self) -> UsageLedger {
        lock(&self.ledger)
            .get_or_insert_with(UsageLedger::new)
            .clone()
    }
}

/// The backend interface (`class LLMBackend(abc.ABC)`).
pub trait LLMBackend {
    fn base(&self) -> &BackendBase;
    fn class_name(&self) -> &str;
    fn provider(&self) -> String {
        String::new()
    }
    fn set_layout(&self, _layout: &str) {}
    fn last_usage(&self) -> Option<Dict> {
        self.base().last_usage()
    }
    fn usage_ledger(&self) -> UsageLedger {
        self.base().usage_ledger()
    }
    fn record_usage(
        &self,
        kind: &str,
        target: &str,
        usage: Option<UsageInput<'_>>,
        seconds: f64,
        model: Option<&str>,
    ) -> Option<Dict> {
        let mut usage_dict = usage_to_dict(usage);
        let provider = self.provider();
        if let Some(dict) = usage_dict.as_mut() {
            if is_caw_provider(&provider) {
                // caw exposes uncached input for both CLI providers.
                let zero = Value::from(0);
                let input = ["input_tokens", "cache_read_tokens", "cache_write_tokens"]
                    .iter()
                    .fold(Value::from(0), |sum, k| {
                        add_numbers(&sum, dict.get(*k).unwrap_or(&zero))
                    });
                let total = add_numbers(&input, dict.get("output_tokens").unwrap_or(&zero));
                dict.insert("input_tokens".to_string(), input);
                dict.insert("total_tokens".to_string(), total);
            }
        }
        self.base().set_last_usage(usage_dict.clone());
        let priced_by_provider = usage_dict
            .as_ref()
            .filter(|d| !d.is_empty())
            .and_then(|d| d.get("cost_usd"))
            .is_some_and(truthy);
        let source = if priced_by_provider {
            "provider"
        } else {
            "unknown"
        };
        let mut metadata = Dict::new();
        metadata.insert("provider".to_string(), Value::from(provider));
        metadata.insert("cost_source".to_string(), Value::from(source));
        self.usage_ledger().add(
            kind,
            target,
            usage_dict.as_ref(),
            AddOptions {
                seconds,
                model: model.map(str::to_string),
                metadata,
            },
        );
        usage_dict
    }
    fn complete(
        &self,
        prompt: &str,
        model: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<Option<String>, AnyError>;
    fn run_module_agent<'a>(
        &'a self,
        module_name: &'a str,
        components: Arc<IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        module_path: Vec<String>,
        working_dir: &'a str,
    ) -> LocalBoxFuture<'a, Result<Dict, AnyError>>;
    fn run_update_agent<'a>(
        &'a self,
        _system_prompt: &'a str,
        _user_prompt: &'a str,
        _deps: CodeWikiDeps,
    ) -> LocalBoxFuture<'a, Result<AgentReply, AnyError>> {
        Box::pin(async move {
            Err(BuiltinError::NotImplementedError(format!(
                "{} does not support update agents",
                self.class_name()
            ))
            .into())
        })
    }
}

/// get_backend(config).
/// CawBackend for "claude-code" / "codex", else PydanticAIBackend.
pub fn get_backend(config: &Config) -> Result<Rc<dyn LLMBackend>, AnyError> {
    if is_caw_provider(&config.provider) {
        return Ok(Rc::new(CawBackend::new(config)?));
    }
    Ok(Rc::new(PydanticAIBackend::new(config)?))
}

/// A lock of the backend's own state; every change under it is one assignment, so a poisoned lock
/// still holds whole data.
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dict(value: Value) -> Dict {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    fn usage(input: i64, output: i64, cache_read: i64, cost: f64) -> UsageAttrs {
        UsageAttrs(dict(json!({
            "input_tokens": input, "output_tokens": output, "cache_read_tokens": cache_read,
            "cache_write_tokens": 0, "cost_usd": cost
        })))
    }

    #[test]
    fn test_summary_totals_and_phases() {
        let ledger = UsageLedger::new();
        {
            let _phase = ledger.in_phase("clustering", "");
            let u = dict(json!({"input_tokens": 100, "output_tokens": 10, "cost_usd": 0.5}));
            ledger.add("complete", "", Some(&u), AddOptions::default());
        }
        {
            let _phase = ledger.in_phase("modules", "");
            let u = dict(json!({"input_tokens": 200, "output_tokens": 20, "cost_usd": 1.0}));
            ledger.add("module_agent", "auth", Some(&u), AddOptions::default());
            let u = dict(json!({"input_tokens": 300, "output_tokens": 30, "cost_usd": 1.5}));
            ledger.add("module_agent", "db", Some(&u), AddOptions::default());
        }
        let summary = ledger.summary();
        assert_eq!(summary["n_calls"], json!(3));
        assert_eq!(
            summary["totals"],
            json!({"input_tokens": 600, "output_tokens": 60, "cost_usd": 3.0})
        );
        assert_eq!(summary["by_phase"]["clustering"]["calls"], json!(1));
        assert_eq!(
            summary["by_phase"]["modules"],
            json!({"calls": 2, "input_tokens": 500, "output_tokens": 50, "cost_usd": 2.5})
        );
        assert_eq!(summary["unpriced_models"], json!([]));
        let targets: Vec<&Value> = summary["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| &c["target"])
            .collect();
        assert_eq!(targets, [&json!(""), &json!("auth"), &json!("db")]);
        let keys: Vec<&str> = summary.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "schema_version",
                "scope",
                "currency",
                "cost_status",
                "incomplete",
                "unknown_usage_calls",
                "n_calls",
                "totals",
                "by_phase",
                "by_model",
                "unpriced_models",
                "calls"
            ]
        );
        assert_eq!(summary["cost_status"], json!("complete"));
        assert_eq!(summary["by_model"]["<default>"]["calls"], json!(3));
    }

    #[test]
    fn test_in_phase_restores_and_labels_target() {
        let ledger = UsageLedger::new();
        {
            let _phase = ledger.in_phase("overview", "repo");
            ledger.add("complete", "", None, AddOptions::default());
        }
        ledger.add("complete", "", None, AddOptions::default());
        let summary = ledger.summary();
        let calls = summary["calls"].as_array().unwrap();
        assert_eq!(
            (&calls[0]["phase"], &calls[0]["target"]),
            (&json!("overview"), &json!("repo"))
        );
        assert_eq!(
            (&calls[1]["phase"], &calls[1]["target"]),
            (&json!("generate"), &json!(""))
        );
        assert_eq!(
            calls[0],
            json!({"phase": "overview", "kind": "complete", "target": "repo", "model": "",
                   "seconds": 0.0, "usage_reported": false})
        );
    }

    #[test]
    fn test_add_entry_order_and_metadata() {
        let ledger = UsageLedger::new();
        let u = dict(json!({"input_tokens": 1}));
        let entry = ledger.add(
            "request",
            "t",
            Some(&u),
            AddOptions {
                seconds: 1.005,
                model: Some("m".into()),
                metadata: dict(json!({"provider": "p", "kind": "override"})),
            },
        );
        let got = entry.get();
        let keys: Vec<&str> = got.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "phase",
                "kind",
                "target",
                "model",
                "seconds",
                "input_tokens",
                "usage_reported",
                "provider"
            ]
        );
        assert_eq!(got["kind"], json!("override"));
        assert_eq!(got["seconds"], json!(1.0));
        entry.set("seconds", json!(2.5));
        assert_eq!(ledger.entries()[0]["seconds"], json!(2.5));
    }

    #[test]
    fn test_tokens_without_cost_are_unpriced() {
        let ledger = UsageLedger::new();
        let model = |m: &str| AddOptions {
            model: Some(m.into()),
            ..AddOptions::default()
        };
        ledger.add(
            "module_agent",
            "a",
            Some(&dict(json!({"input_tokens": 10, "cost_usd": 0.0}))),
            model("gpt-x"),
        );
        ledger.add(
            "module_agent",
            "b",
            Some(&dict(json!({"input_tokens": 10}))),
            model(""),
        );
        ledger.add("module_agent", "c", None, model("missing-usage"));
        let summary = ledger.summary();
        assert_eq!(
            summary["unpriced_models"],
            json!(["<default>", "gpt-x", "missing-usage"])
        );
        assert_eq!(summary["unknown_usage_calls"], json!(1));
        assert_eq!(summary["cost_status"], json!("unknown"));
        assert_eq!(summary["by_model"]["gpt-x"]["unpriced_calls"], json!(1));
    }

    #[test]
    fn test_zero_unknown_partial() {
        let empty = UsageLedger::new().summary();
        assert_eq!(empty["totals"], json!({"cost_usd": 0.0}));
        assert_eq!(empty["cost_status"], json!("complete"));
        let ledger = UsageLedger::new();
        ledger.add(
            "request",
            "a",
            Some(&dict(json!({"input_tokens": 1, "cost_usd": 0.000001}))),
            AddOptions {
                model: Some("priced".into()),
                metadata: dict(json!({"cost_source": "configured"})),
                ..AddOptions::default()
            },
        );
        ledger.add(
            "request",
            "b",
            Some(&dict(json!({"input_tokens": 1}))),
            AddOptions {
                model: Some("unpriced".into()),
                ..AddOptions::default()
            },
        );
        assert_eq!(ledger.summary()["cost_status"], json!("partial"));
        let zero = UsageLedger::new();
        zero.add(
            "request",
            "",
            Some(&dict(json!({"input_tokens": 10, "cost_usd": 0}))),
            AddOptions {
                metadata: dict(json!({"cost_source": "configured"})),
                ..AddOptions::default()
            },
        );
        assert_eq!(zero.summary()["cost_status"], json!("complete"));
        assert_eq!(zero.summary()["unpriced_models"], json!([]));
    }

    #[test]
    fn test_add_is_thread_safe() {
        let ledger = UsageLedger::new();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let ledger = ledger.clone();
                std::thread::spawn(move || {
                    for _ in 0..500 {
                        let u = dict(json!({"input_tokens": 1, "cost_usd": 0.001}));
                        ledger.add("module_agent", "m", Some(&u), AddOptions::default());
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let summary = ledger.summary();
        assert_eq!(summary["n_calls"], json!(4000));
        assert_eq!(summary["totals"]["input_tokens"], json!(4000));
    }

    #[test]
    fn test_usage_to_dict_forms() {
        assert_eq!(usage_to_dict(None), None);
        let d = dict(json!({"a": 1, "b": true, "c": "x", "d": 0.5}));
        assert_eq!(
            usage_to_dict(Some(UsageInput::Dict(&d))),
            Some(dict(json!({"a": 1, "d": 0.5})))
        );
        let none = dict(json!({"b": true}));
        assert_eq!(usage_to_dict(Some(UsageInput::Dict(&none))), None);
        let object = UsageAttrs(dict(
            json!({"cost_usd": 1.5, "requests": false, "input_tokens": 3, "x": 1}),
        ));
        assert_eq!(
            usage_to_dict(Some(UsageInput::Object(&object))),
            Some(dict(json!({"input_tokens": 3, "cost_usd": 1.5})))
        );

        struct Dumped(Result<Dict, ()>);
        impl UsageObject for Dumped {
            fn attr(&self, _name: &str) -> Option<Value> {
                None
            }
            fn model_dump(&self) -> Option<Result<Dict, AnyError>> {
                Some(
                    self.0
                        .clone()
                        .map_err(|_| BuiltinError::ValueError("no".into()).into()),
                )
            }
        }
        let dumped = Dumped(Ok(dict(json!({"a": true, "b": 2, "c": "x"}))));
        assert_eq!(
            usage_to_dict(Some(UsageInput::Object(&dumped))),
            Some(dict(json!({"a": true, "b": 2})))
        );
        let empty = Dumped(Ok(Dict::new()));
        assert_eq!(
            usage_to_dict(Some(UsageInput::Object(&empty))),
            Some(Dict::new())
        );
        let failed = Dumped(Err(()));
        assert_eq!(usage_to_dict(Some(UsageInput::Object(&failed))), None);
        assert_eq!(
            usage_to_dict(Some(UsageInput::Object(&UsageAttrs::default()))),
            None
        );
    }

    #[test]
    fn test_add_numbers_keeps_int_and_float() {
        assert_eq!(add_numbers(&json!(1), &json!(2)), json!(3));
        assert_eq!(add_numbers(&json!(1), &json!(0.5)), json!(1.5));
        assert_eq!(add_numbers(&json!(0), &json!(0.0)), json!(0.0));
        assert!(add_numbers(&json!(1), &json!(2)).is_i64());
    }

    #[test]
    fn test_provider_predicates() {
        assert!(
            is_caw_provider("claude-code")
                && is_caw_provider("codex")
                && !is_caw_provider("claude_code")
        );
        assert!(is_google_provider("google") && is_google_provider("google-vertex"));
        assert!(
            needs_api_key("google") && !needs_api_key("google-vertex") && !needs_api_key("codex")
        );
        assert!(
            needs_base_url("openai-compatible")
                && !needs_base_url("google")
                && !needs_base_url("codex")
        );
    }

    struct StubBackend {
        base: BackendBase,
        provider: String,
    }

    impl LLMBackend for StubBackend {
        fn base(&self) -> &BackendBase {
            &self.base
        }
        fn class_name(&self) -> &str {
            "_StubBackend"
        }
        fn provider(&self) -> String {
            self.provider.clone()
        }
        fn complete(
            &self,
            _prompt: &str,
            _model: Option<&str>,
            _system_prompt: Option<&str>,
        ) -> Result<Option<String>, AnyError> {
            let u = usage(10, 0, 0, 0.25);
            self.record_usage("complete", "", Some(UsageInput::Object(&u)), 0.0, None);
            Ok(Some("ok".into()))
        }
        fn run_module_agent<'a>(
            &'a self,
            _module_name: &'a str,
            _components: Arc<IndexMap<String, Node>>,
            _core_component_ids: Vec<String>,
            _module_path: Vec<String>,
            _working_dir: &'a str,
        ) -> LocalBoxFuture<'a, Result<Dict, AnyError>> {
            Box::pin(async { Ok(Dict::new()) })
        }
    }

    #[test]
    fn test_record_usage_plain_and_caw() {
        let plain = StubBackend {
            base: BackendBase::new(),
            provider: String::new(),
        };
        assert_eq!(
            plain.complete("prompt", None, None).unwrap().as_deref(),
            Some("ok")
        );
        let summary = plain.usage_ledger().summary();
        assert_eq!(summary["n_calls"], json!(1));
        assert_eq!(summary["totals"]["cost_usd"], json!(0.25));
        assert_eq!(summary["calls"][0]["provider"], json!(""));
        assert_eq!(summary["calls"][0]["cost_source"], json!("provider"));

        let caw = StubBackend {
            base: BackendBase::new(),
            provider: "claude-code".into(),
        };
        let _phase = caw.usage_ledger().in_phase("overview", "repo");
        let u = usage(1000, 200, 50, 0.12);
        caw.record_usage(
            "complete",
            "",
            Some(UsageInput::Object(&u)),
            0.0,
            Some("opus"),
        );
        assert_eq!(caw.last_usage().unwrap()["cost_usd"], json!(0.12));
        let call = caw.usage_ledger().entries().remove(0);
        assert_eq!(call["phase"], json!("overview"));
        assert_eq!(call["target"], json!("repo"));
        assert_eq!(call["model"], json!("opus"));
        assert_eq!(call["input_tokens"], json!(1050));
        assert_eq!(call["total_tokens"], json!(1250));

        let unknown = StubBackend {
            base: BackendBase::new(),
            provider: "codex".into(),
        };
        assert_eq!(unknown.record_usage("complete", "", None, 0.0, None), None);
        assert_eq!(
            unknown.usage_ledger().entries()[0]["cost_source"],
            json!("unknown")
        );
        assert_eq!(
            unknown.usage_ledger().entries()[0]["usage_reported"],
            json!(false)
        );
    }

    #[test]
    fn test_with_ledger_shares_the_ledger() {
        let ledger = UsageLedger::new();
        let base = BackendBase::with_ledger(ledger.clone());
        let stub = StubBackend {
            base,
            provider: String::new(),
        };
        ledger.add("x", "", None, AddOptions::default());
        assert_eq!(stub.usage_ledger().len(), 1);
        assert!(stub.last_usage().is_none());
        assert_eq!(AgentReply::new("t").meta, Dict::new());
    }
}
