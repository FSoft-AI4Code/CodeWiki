//! Usage ledger: every LLM call of a run, summed into tokens and cost.
//! (source: tests/test_usage_ledger.py)

use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{json, Value};

use codewiki::analysis::models::Node;
use codewiki::deps::click::testing::{Capture, CaptureOptions};
use codewiki::docgen::config::Config;
use codewiki::docgen::documentation_generator::DocumentationGenerator;
use codewiki::interface::cli::utils::instructions::echo_usage;
use codewiki::llm::backend::{
    AddOptions, BackendBase, Dict, LLMBackend, LocalBoxFuture, UsageAttrs, UsageInput, UsageLedger,
};
use codewiki::llm::caw_backend::{
    CawAgentArgs, CawAgentFactory, CawAgentLike, CawBackend, CawRunResult, CAW_AGENT,
};
use codewiki::py::exceptions::AnyError;

fn dict(value: Value) -> Dict {
    match value {
        Value::Object(map) => map,
        other => panic!("not a JSON object: {other}"),
    }
}

/// Python's `==` of two JSON values: an int equals a float of the same value; dicts compare by keys
/// and values, whatever the order.
fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i == j,
            _ => x.as_f64() == y.as_f64(),
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => a == b,
    }
}

fn assert_py_eq(got: &Value, expected: &Value) {
    assert!(py_eq(got, expected), "expected {expected}, got {got}");
}

/// `_usage(..)`: a stand-in for caw's UsageStats (an object with these five attributes).
fn usage(
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cost_usd: f64,
) -> UsageAttrs {
    UsageAttrs(dict(json!({
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "cache_read_tokens": cache_read_tokens,
        "cache_write_tokens": 0,
        "cost_usd": cost_usd,
    })))
}

fn add(ledger: &UsageLedger, kind: &str, target: &str, usage: Option<Value>, model: Option<&str>) {
    let usage = usage.map(dict);
    ledger.add(
        kind,
        target,
        usage.as_ref(),
        AddOptions {
            seconds: 0.0,
            model: model.map(str::to_string),
            metadata: Dict::new(),
        },
    );
}

#[test]
fn test_summary_totals_and_phases() {
    let ledger = UsageLedger::new();
    {
        let _phase = ledger.in_phase("clustering", "");
        add(
            &ledger,
            "complete",
            "",
            Some(json!({"input_tokens": 100, "output_tokens": 10, "cost_usd": 0.5})),
            None,
        );
    }
    {
        let _phase = ledger.in_phase("modules", "");
        add(
            &ledger,
            "module_agent",
            "auth",
            Some(json!({"input_tokens": 200, "output_tokens": 20, "cost_usd": 1.0})),
            None,
        );
        add(
            &ledger,
            "module_agent",
            "db",
            Some(json!({"input_tokens": 300, "output_tokens": 30, "cost_usd": 1.5})),
            None,
        );
    }

    let summary = ledger.summary();
    assert_py_eq(&summary["n_calls"], &json!(3));
    assert_py_eq(
        &summary["totals"],
        &json!({"input_tokens": 600, "output_tokens": 60, "cost_usd": 3.0}),
    );
    assert_py_eq(&summary["by_phase"]["clustering"]["calls"], &json!(1));
    assert_py_eq(
        &summary["by_phase"]["modules"],
        &json!({"calls": 2, "input_tokens": 500, "output_tokens": 50, "cost_usd": 2.5}),
    );
    assert_py_eq(&summary["unpriced_models"], &json!([]));
    let targets: Vec<Value> = summary["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["target"].clone())
        .collect();
    assert_py_eq(&Value::Array(targets), &json!(["", "auth", "db"]));
}

#[test]
fn test_in_phase_restores_and_labels_target() {
    let ledger = UsageLedger::new();
    {
        let _phase = ledger.in_phase("overview", "repo");
        add(&ledger, "complete", "", None, None);
    }
    add(&ledger, "complete", "", None, None);
    let calls = ledger.summary()["calls"].clone();
    assert_py_eq(
        &json!([calls[0]["phase"], calls[0]["target"]]),
        &json!(["overview", "repo"]),
    );
    assert_py_eq(
        &json!([calls[1]["phase"], calls[1]["target"]]),
        &json!(["generate", ""]),
    );
}

#[test]
fn test_tokens_without_cost_are_unpriced() {
    let ledger = UsageLedger::new();
    add(
        &ledger,
        "module_agent",
        "a",
        Some(json!({"input_tokens": 10, "cost_usd": 0.0})),
        Some("gpt-x"),
    );
    add(
        &ledger,
        "module_agent",
        "b",
        Some(json!({"input_tokens": 10})),
        Some(""),
    );
    add(&ledger, "module_agent", "c", None, Some("missing-usage"));
    assert_py_eq(
        &ledger.summary()["unpriced_models"],
        &json!(["<default>", "gpt-x", "missing-usage"]),
    );
    assert_py_eq(&ledger.summary()["unknown_usage_calls"], &json!(1));
}

#[test]
fn test_add_is_thread_safe() {
    let ledger = UsageLedger::new();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let ledger = ledger.clone();
            std::thread::spawn(move || {
                for _ in 0..500 {
                    add(
                        &ledger,
                        "module_agent",
                        "m",
                        Some(json!({"input_tokens": 1, "cost_usd": 0.001})),
                        None,
                    );
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let summary = ledger.summary();
    assert_py_eq(&summary["n_calls"], &json!(4000));
    assert_py_eq(&summary["totals"]["input_tokens"], &json!(4000));
}

/// The fake `CawAgent`: every completion is the same trajectory.
struct FakeCawAgent {
    usage: UsageAttrs,
}

impl CawAgentLike for FakeCawAgent {
    fn completion(&self, _prompt: &str) -> Result<CawRunResult, AnyError> {
        Ok(CawRunResult {
            result: Some("ok".to_string()),
            total_usage: Some(self.usage.clone()),
            model: Some("opus".to_string()),
            num_turns: 1,
            total_tool_calls: 0,
        })
    }
}

/// `_caw_backend(monkeypatch, usage)`: the fake agent in place of CawAgent, and a backend made
/// without `__init__` (no CLI-on-PATH check): caw provider "claude_code", no model.
fn caw_backend(usage: UsageAttrs) -> (CawBackend, codewiki::py::patch::PatchGuard) {
    let factory: CawAgentFactory = Arc::new(move |_args: CawAgentArgs| {
        Ok(Box::new(FakeCawAgent {
            usage: usage.clone(),
        }) as Box<dyn CawAgentLike>)
    });
    let guard = CAW_AGENT.set(factory);
    let backend = CawBackend::from_parts(None, "claude_code", None, "", None);
    (backend, guard)
}

#[test]
fn test_caw_complete_records_usage() {
    let (backend, _patch) = caw_backend(usage(1000, 200, 50, 0.12));

    {
        let _phase = backend.usage_ledger().in_phase("overview", "repo");
        assert_eq!(
            backend.complete("prompt", None, None).unwrap(),
            Some("ok".to_string())
        );
    }

    let last_usage = backend.last_usage().expect("last_usage is None");
    assert_py_eq(&last_usage["cost_usd"], &json!(0.12));
    let calls = backend.usage_ledger().summary()["calls"].clone();
    let calls = calls.as_array().unwrap();
    assert_eq!(calls.len(), 1, "exactly one call: {calls:?}");
    let call = &calls[0];
    assert_py_eq(&call["phase"], &json!("overview"));
    assert_py_eq(&call["target"], &json!("repo"));
    assert_py_eq(&call["kind"], &json!("complete"));
    assert_py_eq(&call["model"], &json!("opus"));
    // normalized inclusive input, including cache reads
    assert_py_eq(&call["input_tokens"], &json!(1050));
    assert_py_eq(&call["total_tokens"], &json!(1250));
    assert_py_eq(&call["cost_usd"], &json!(0.12));
}

/// `_StubBackend`: `complete` records one usage and answers "ok"; `run_module_agent` returns {}.
struct StubBackend {
    base: BackendBase,
}

impl LLMBackend for StubBackend {
    fn base(&self) -> &BackendBase {
        &self.base
    }
    fn class_name(&self) -> &str {
        "_StubBackend"
    }
    fn complete(
        &self,
        _prompt: &str,
        _model: Option<&str>,
        _system_prompt: Option<&str>,
    ) -> Result<Option<String>, AnyError> {
        let u = usage(10, 0, 0, 0.25);
        self.record_usage("complete", "", Some(UsageInput::Object(&u)), 0.0, None);
        Ok(Some("ok".to_string()))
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
fn test_metadata_includes_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = StubBackend {
        base: BackendBase::new(),
    };
    backend.complete("prompt", None, None).unwrap();

    // `gen.config = SimpleNamespace(main_model="opus", provider="claude-code", repo_path=".",
    // max_depth=2, layout="flat")`, `gen.commit_id = None`.
    let mut config = Config::new(".", "", "", "", 2, "", "", "opus", "").unwrap();
    config.provider = "claude-code".to_string();
    config.layout = "flat".to_string();
    let backend: Rc<dyn LLMBackend> = Rc::new(backend);
    let gen = DocumentationGenerator::new(config, None, Some(backend)).unwrap();
    gen.create_documentation_metadata(&tmp.path().to_string_lossy(), &IndexMap::new(), 0)
        .unwrap();

    let metadata: Value =
        serde_json::from_str(&std::fs::read_to_string(tmp.path().join("metadata.json")).unwrap())
            .unwrap();
    assert_py_eq(
        &metadata["generation_info"]["provider"],
        &json!("claude-code"),
    );
    assert_py_eq(&metadata["usage"]["n_calls"], &json!(1));
    assert_py_eq(&metadata["usage"]["totals"]["cost_usd"], &json!(0.25));
}

#[test]
fn test_cli_prints_tokens_and_cost() {
    let capsys = Capture::start(CaptureOptions::default());
    echo_usage(&dict(json!({
        "total_tokens_used": 1_250_000,
        "usage_totals": {"input_tokens": 1_000_000, "output_tokens": 250_000},
        "total_cost_usd": 4.2,
        "unpriced_models": [],
        "provider": "claude-code",
    })))
    .unwrap();
    let out = capsys.stdout();
    assert!(out.contains("1,250,000 (in 1.0M / out 250.0k)"), "{out}");
    assert!(
        out.contains("$4.20 (API-equivalent; billed to your subscription)"),
        "{out}"
    );
}

#[test]
fn test_cli_flags_unpriced_codex_models() {
    let capsys = Capture::start(CaptureOptions::default());
    echo_usage(&dict(json!({
        "total_tokens_used": 10,
        "usage_totals": {"input_tokens": 10},
        "total_cost_usd": 0.0,
        "unpriced_models": ["gpt-x"],
        "provider": "codex",
    })))
    .unwrap();
    let out = capsys.stdout();
    assert!(!out.contains("Est. cost"), "{out}");
    assert!(out.contains("Cost unknown for:  gpt-x"), "{out}");
    assert!(out.contains("caw pricing set codex"), "{out}");
}

#[test]
fn test_cli_silent_without_usage() {
    let capsys = Capture::start(CaptureOptions::default());
    echo_usage(&dict(json!({"total_tokens_used": 0}))).unwrap();
    assert_eq!(capsys.stdout(), "");
}
