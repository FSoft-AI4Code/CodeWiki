//! `caw/pricing.py` and `caw/defaults/pricing.json`: the price of a run's tokens.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{Map, Value};

use crate::deps::caw::config::{canonical_provider, load_user_config};
use crate::deps::caw::{CawError, UsageStats};
use crate::py::exceptions::BuiltinError;
use crate::py::logging::Logger;
use crate::py::patch::{Patch, PatchGuard};

static LOGGER: Logger = Logger::new("caw.pricing");

/// The vendored table, byte for byte.
const PRICING_JSON: &str = include_str!("pricing.json");

pub const RATE_FIELDS: [&str; 3] = ["input", "cached_input", "output"];

/// Agents that run OpenAI models under their bare name and can borrow opencode's `openai/<model>` rates.
const OPENAI_FALLBACK_AGENTS: [&str; 1] = ["codex"];

/// The rates of one (agent, model), USD per 1 million tokens: only the fields that are configured.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rates {
    pub input: Option<f64>,
    pub cached_input: Option<f64>,
    pub output: Option<f64>,
}

impl Rates {
    pub fn is_empty(&self) -> bool {
        self.input.is_none() && self.cached_input.is_none() && self.output.is_none()
    }

    fn field_mut(&mut self, name: &str) -> Option<&mut Option<f64>> {
        match name {
            "input" => Some(&mut self.input),
            "cached_input" => Some(&mut self.cached_input),
            "output" => Some(&mut self.output),
            _ => None,
        }
    }
}

static BAKED: LazyLock<Value> = LazyLock::new(|| {
    // `_baked_pricing`: the file is part of the build; a table that does not parse would be `{}`.
    // `py::json::loads` reads each float as Python does (correctly rounded).
    crate::py::json::loads(PRICING_JSON).unwrap_or_else(|_| Value::Object(Map::new()))
});

/// The table built into the program (parsed once).
pub fn baked_pricing() -> &'static Value {
    &BAKED
}

/// Python's `type(x).__name__` of a JSON value.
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

/// `obj.get(key, {})`, where `obj` is `None` for the `{}` default of the call before. A JSON value that is
/// no object has no `.get`: Python's AttributeError.
fn dict_get<'a>(obj: Option<&'a Value>, key: &str) -> Result<Option<&'a Value>, CawError> {
    match obj {
        None => Ok(None),
        Some(Value::Object(map)) => Ok(map.get(key)),
        Some(other) => Err(BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'get'",
            type_name(other)
        ))
        .into()),
    }
}

/// `_entry_rates`: the rates configured for exactly `agent`/`model` (baked overlaid by user).
fn entry_rates(agent: &str, model: &str) -> Result<Rates, CawError> {
    let baked = dict_get(dict_get(Some(baked_pricing()), agent)?, model)?;
    // `_user_pricing()`: `pricing` of config.json, `{}` when it is no object.
    let user_config = load_user_config()?;
    let user_pricing = user_config.get("pricing").filter(|v| v.is_object());
    let user = dict_get(dict_get(user_pricing, agent)?, model)?;
    // `{**baked, **(user if isinstance(user, dict) else {})}`
    let baked: Option<&Map<String, Value>> = match baked {
        None => None,
        Some(Value::Object(map)) => Some(map),
        Some(other) => {
            return Err(BuiltinError::TypeError(format!(
                "'{}' object is not a mapping",
                type_name(other)
            ))
            .into())
        }
    };
    let user: Option<&Map<String, Value>> = user.and_then(Value::as_object);
    let mut rates = Rates::default();
    for field in RATE_FIELDS {
        let value = user
            .and_then(|m| m.get(field))
            .or_else(|| baked.and_then(|m| m.get(field)));
        // `isinstance(v, (int, float))` (a bool is an int), then `float(v)`.
        let number = match value {
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        };
        if let (Some(number), Some(slot)) = (number, rates.field_mut(field)) {
            *slot = Some(number);
        }
    }
    Ok(rates)
}

/// `get_pricing`: the built-in entry overlaid field by field by `pricing.<agent>.<model>` of the user's
/// config.json; a codex model with no entry takes the entry `opencode` / `openai/<model>`.
pub fn get_pricing(agent: &str, model: &str) -> Result<Rates, CawError> {
    let agent = canonical_provider(agent);
    let mut rates = entry_rates(&agent, model)?;
    if rates.is_empty() && !model.is_empty() && OPENAI_FALLBACK_AGENTS.contains(&agent.as_str()) {
        rates = entry_rates("opencode", &format!("openai/{model}"))?;
    }
    Ok(rates)
}

type WarnedSet = Arc<Mutex<HashSet<(String, String)>>>;

/// `_warned_unpriced`: the (agent, model) pairs already warned about in this process.
static WARNED_UNPRICED: LazyLock<WarnedSet> =
    LazyLock::new(|| Arc::new(Mutex::new(HashSet::new())));
/// Tests: a set of their own (`fresh_warned_state`).
static WARNED_SEAM: Patch<WarnedSet> = Patch::new("caw.pricing._warned_unpriced");

fn warned_set() -> WarnedSet {
    WARNED_SEAM.get().unwrap_or_else(|| WARNED_UNPRICED.clone())
}

/// `compute_cost`: one warning per (agent, model) and process under `caw.pricing` when no rate is known.
pub fn compute_cost(agent: &str, model: &str, usage: &UsageStats) -> Result<f64, CawError> {
    let pricing = get_pricing(agent, model)?;
    if pricing.is_empty() && usage.total_tokens() > 0 {
        let key = (canonical_provider(agent), model.to_string());
        let set = warned_set();
        let first = {
            let mut warned = set.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            warned.insert(key.clone())
        };
        if first {
            let shown_model = if model.is_empty() {
                "<default model>"
            } else {
                model
            };
            let set_model = if model.is_empty() { "<model>" } else { model };
            LOGGER.warning(&format!(
                "No pricing for {}/{}; cost is reported as 0. Set it with: caw pricing set {} {} --input <usd/1M> --output <usd/1M>",
                key.0, shown_model, key.0, set_model
            ));
        }
    }
    let cost = (usage.input_tokens as f64 * pricing.input.unwrap_or(0.0)
        + usage.cache_read_tokens as f64 * pricing.cached_input.unwrap_or(0.0)
        + usage.output_tokens as f64 * pricing.output.unwrap_or(0.0))
        / 1_000_000.0;
    Ok(cost)
}

/// Tests: a fresh "already warned" set for the calling thread until the guard is dropped.
pub fn fresh_warned_state() -> WarnedGuard {
    WarnedGuard {
        _patch: WARNED_SEAM.set(Arc::new(Mutex::new(HashSet::new()))),
    }
}

pub struct WarnedGuard {
    _patch: PatchGuard,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A test's own CAW_HOME (an empty folder) under its own environment overlay.
    fn caw_home_dir() -> (crate::py::env::EnvGuard, PathBuf) {
        let env = crate::py::env::isolate();
        let dir = crate::py::fs::mkdtemp("caw_pricing_test_").expect("a temp folder");
        crate::py::env::set("CAW_HOME", &crate::py::path::to_text(&dir));
        (env, dir)
    }

    fn usage() -> UsageStats {
        UsageStats {
            input_tokens: 600,
            output_tokens: 200,
            cache_read_tokens: 400,
            ..UsageStats::default()
        }
    }

    fn write_config(dir: &std::path::Path, text: &str) {
        crate::py::fs::write_text(&dir.join("config.json"), text).expect("config written");
    }

    #[test]
    fn test_cost_by_model_of_probe_04() {
        let (_env, dir) = caw_home_dir();
        let _state = fresh_warned_state();
        assert_eq!(
            compute_cost("codex", "gpt-5.3-codex", &usage()).unwrap(),
            0.00392
        );
        // No codex entry: the opencode `openai/<model>` entry.
        assert_eq!(compute_cost("codex", "gpt-5.5", &usage()).unwrap(), 0.0092);
        assert_eq!(
            compute_cost("codex", "gpt-5.4-mini", &usage()).unwrap(),
            0.00138
        );
        assert_eq!(
            compute_cost("codex", "gpt-5.5-pro", &usage()).unwrap(),
            0.054
        );
        assert_eq!(
            compute_cost("codex", "no-such-model", &usage()).unwrap(),
            0.0
        );
        // The fallback is codex's only, and needs a model.
        assert!(get_pricing("claude", "gpt-5.5").unwrap().is_empty());
        assert!(get_pricing("codex", "").unwrap().is_empty());
        crate::py::fs::rmtree(&dir, true).ok();
    }

    #[test]
    fn test_user_overrides_of_probe_04() {
        let (_env, dir) = caw_home_dir();
        let _state = fresh_warned_state();
        write_config(
            &dir,
            r#"{"pricing": {"codex": {"gpt-5.5": {"output": 100}, "no-such-model": {"input": 1, "cached_input": "bad", "output": 2}}}}"#,
        );
        assert_eq!(compute_cost("codex", "gpt-5.5", &usage()).unwrap(), 0.02);
        assert_eq!(
            compute_cost("codex", "no-such-model", &usage()).unwrap(),
            0.001
        );
        assert_eq!(
            compute_cost("codex", "gpt-5.3-codex", &usage()).unwrap(),
            0.00392
        );
        assert_eq!(
            get_pricing("codex", "no-such-model").unwrap(),
            Rates {
                input: Some(1.0),
                cached_input: None,
                output: Some(2.0)
            }
        );
        // A bool is an int in Python: True is 1.0. A null replaces the built-in rate, then is no number.
        write_config(
            &dir,
            r#"{"pricing": {"codex": {"gpt-5.3-codex": {"input": true, "output": null}}}}"#,
        );
        assert_eq!(
            get_pricing("codex", "gpt-5.3-codex").unwrap(),
            Rates {
                input: Some(1.0),
                cached_input: Some(0.175),
                output: None
            }
        );
        // `pricing` that is no object counts as `{}`; an agent entry of the wrong kind is Python's AttributeError.
        write_config(&dir, r#"{"pricing": [1]}"#);
        assert_eq!(
            compute_cost("codex", "gpt-5.3-codex", &usage()).unwrap(),
            0.00392
        );
        write_config(&dir, r#"{"pricing": {"codex": "x"}}"#);
        let err = get_pricing("codex", "gpt-5.3-codex").unwrap_err();
        assert_eq!(
            crate::py::exceptions::PyException::class_name(&err),
            "AttributeError"
        );
        assert_eq!(err.to_string(), "'str' object has no attribute 'get'");
        crate::py::fs::rmtree(&dir, true).ok();
    }

    #[test]
    fn test_malformed_config_is_ignored_with_a_warning() {
        let (_env, dir) = caw_home_dir();
        let _state = fresh_warned_state();
        let capture = crate::py::logging::capture();
        write_config(&dir, "{not json");
        assert_eq!(compute_cost("codex", "gpt-5.5", &usage()).unwrap(), 0.0092);
        let records = capture.records();
        let path = crate::py::path::to_text(&dir.join("config.json"));
        assert!(!records.is_empty());
        for record in &records {
            assert_eq!(record.name, "caw.config");
            assert_eq!(
                record.message,
                format!("Ignoring malformed config at {path}")
            );
            assert_eq!(
                record.exc_text.as_deref(),
                Some("JSONDecodeError: Expecting property name enclosed in double quotes: line 1 column 2 (char 1)")
            );
        }
        crate::py::fs::rmtree(&dir, true).ok();
    }

    #[test]
    fn test_not_utf8_config_is_an_error() {
        let (_env, dir) = caw_home_dir();
        std::fs::write(dir.join("config.json"), b"{\"a\": \"\xff\"}").expect("written");
        let err = crate::deps::caw::config::load_user_config().unwrap_err();
        assert_eq!(
            crate::py::exceptions::PyException::class_name(&err),
            "UnicodeDecodeError"
        );
        crate::py::fs::rmtree(&dir, true).ok();
    }

    #[test]
    fn test_unpriced_warning_once_per_agent_and_model() {
        let (_env, dir) = caw_home_dir();
        let _state = fresh_warned_state();
        let capture = crate::py::logging::capture();
        assert_eq!(compute_cost("codex", "", &usage()).unwrap(), 0.0);
        assert_eq!(compute_cost("codex", "", &usage()).unwrap(), 0.0);
        assert_eq!(compute_cost("cc", "m", &usage()).unwrap(), 0.0);
        assert_eq!(compute_cost("claude", "m", &usage()).unwrap(), 0.0);
        // No tokens: no warning.
        assert_eq!(
            compute_cost("codex", "zero", &UsageStats::default()).unwrap(),
            0.0
        );
        let messages: Vec<String> = capture
            .records()
            .into_iter()
            .filter(|r| r.name == "caw.pricing")
            .map(|r| r.message)
            .collect();
        assert_eq!(
            messages,
            [
                "No pricing for codex/<default model>; cost is reported as 0. Set it with: caw pricing set codex <model> --input <usd/1M> --output <usd/1M>",
                "No pricing for claude_code/m; cost is reported as 0. Set it with: caw pricing set claude_code m --input <usd/1M> --output <usd/1M>",
            ]
        );
        crate::py::fs::rmtree(&dir, true).ok();
    }

    #[test]
    fn test_baked_table_is_the_vendored_file() {
        assert_eq!(
            baked_pricing()["codex"]["gpt-6.1-sol"]["cached_input"].as_f64(),
            Some(0.1)
        );
        assert!(baked_pricing()["opencode"]["openai/gpt-5.5-pro"]
            .get("cached_input")
            .is_none());
    }
}
