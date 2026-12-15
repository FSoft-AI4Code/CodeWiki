//! Pricing configuration, request accounting, and persisted run reports.
//! (source: tests/test_pricing.py)

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use codewiki::deps::click::testing::{Capture, CaptureOptions, CliRunner};
use codewiki::deps::pydantic_ai::{
    Agent, AgentError, AgentOptions, FunctionModel, Model, ModelError, ModelMessage, ModelResponse,
    RequestUsage, RunOptions, TextPart, Tool, ToolCallPart, ToolError,
};
use codewiki::docgen::config::{Config, FromCliOptions};
use codewiki::docgen::documentation_generator::{DocumentationGenerator, BUILD_DEPENDENCY_GRAPH};
use codewiki::docgen::updater::record::UpdateRecord;
use codewiki::interface::cli::adapters::doc_generator::{
    CLIDocumentationGenerator, GeneratorConfig, GeneratorOptions, CONFIGURE_BACKEND_LOGGING,
};
use codewiki::interface::cli::commands::config::config_group;
use codewiki::interface::cli::config_manager::{
    self as cm, ConfigManager, SaveOptions, CONFIG_DIR, CONFIG_FILE, CREDENTIALS_FILE,
};
use codewiki::interface::cli::models::config::Configuration;
use codewiki::interface::cli::utils::errors::CodeWikiError;
use codewiki::interface::cli::utils::instructions::echo_usage;
use codewiki::llm::api_usage::{normalize_api_usage, track_usage, usage_target, UsageModel};
use codewiki::llm::backend::{AddOptions, Dict, LLMBackend, UsageAttrs, UsageInput, UsageLedger};
use codewiki::llm::llm_services::{
    create_fallback_models, ChatChoice, ChatCompletionsClient, ChatReply, ModelFactory,
    OpenAIClientFactory, CREATE_FALLBACK_MODEL, CREATE_MAIN_MODEL, CREATE_OPENAI_CLIENT,
};
use codewiki::llm::pricing::{price_usage, validate_pricing};
use codewiki::llm::pydantic_ai_backend::PydanticAIBackend;
use codewiki::py::exceptions::{downcast, AnyError, BuiltinError, Raised};
use codewiki::py::patch::PatchGuard;

// ---------------------------------------------------------------------------------------------------
// Helpers

fn dict(value: Value) -> Dict {
    match value {
        Value::Object(map) => map,
        other => panic!("not a JSON object: {other}"),
    }
}

fn rates() -> Value {
    json!({"input": 1, "output": 2, "cache_read": 0.25, "cache_write": 1.5})
}

fn pricing() -> Dict {
    dict(json!({"openai-compatible": {"main": rates()}}))
}

/// Python's `==` of two JSON values: an int equals a float of the same value (and a bool is 0 or 1);
/// dicts compare by their keys and values, whatever the order.
fn py_eq(a: &Value, b: &Value) -> bool {
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i == j,
            _ => x.as_f64() == y.as_f64(),
        },
        (Value::Bool(_), Value::Number(_)) | (Value::Number(_), Value::Bool(_)) => num(a) == num(b),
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

/// `x == pytest.approx(expected)`: relative 1e-6, absolute 1e-12. A value that is no number fails.
fn assert_approx(got: &Value, expected: f64) {
    let Some(x) = got.as_f64().filter(|_| got.is_number()) else {
        panic!("expected a number approx {expected}, got {got}");
    };
    let tolerance = (expected.abs() * 1e-6).max(1e-12);
    assert!(
        (x - expected).abs() <= tolerance,
        "expected approx {expected}, got {x}"
    );
}

/// The `config_store` fixture: the config paths under a temp folder, CODEWIKI_NO_KEYRING=1.
struct ConfigStore {
    _dir: tempfile::TempDir,
    _env: codewiki::py::env::EnvGuard,
    _patches: Vec<PatchGuard>,
}

impl ConfigStore {
    fn new() -> ConfigStore {
        let dir = tempfile::tempdir().unwrap();
        let env = codewiki::py::env::isolate();
        let path = dir.path().to_path_buf();
        let patches = vec![
            CONFIG_DIR.set(path.clone()),
            CONFIG_FILE.set(path.join("config.json")),
            CREDENTIALS_FILE.set(path.join("credentials.json")),
        ];
        codewiki::py::env::set("CODEWIKI_NO_KEYRING", "1");
        ConfigStore {
            _dir: dir,
            _env: env,
            _patches: patches,
        }
    }
}

/// `config(tmp_path, **kwargs)`: `Config.from_cli` with the test's settings.
fn config_with(tmp_path: &Path, pricing: Dict) -> Config {
    let repo = tmp_path.to_string_lossy().to_string();
    let docs = tmp_path.join("docs").to_string_lossy().to_string();
    Config::from_cli(
        &repo,
        &docs,
        "https://example.invalid/v1",
        "test-key",
        "main",
        "cluster",
        FromCliOptions {
            fallback_model: "backup".to_string(),
            pricing: Some(pricing),
            ..FromCliOptions::default()
        },
    )
    .unwrap()
}

fn config(tmp_path: &Path) -> Config {
    config_with(tmp_path, pricing())
}

/// `response(name, input_tokens=100, output_tokens=20, cache_read_tokens=40)`.
fn response_named(name: &str) -> ModelResponse {
    ModelResponse {
        parts: vec![TextPart::new("ok").into()],
        model_name: Some(name.to_string()),
        usage: RequestUsage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_tokens: 40,
            ..RequestUsage::default()
        },
        ..ModelResponse::default()
    }
}

fn response() -> ModelResponse {
    response_named("main")
}

fn no_deps() -> Rc<RefCell<()>> {
    Rc::new(RefCell::new(()))
}

fn add_opts(model: Option<&str>, metadata: Value) -> AddOptions {
    AddOptions {
        seconds: 0.0,
        model: model.map(str::to_string),
        metadata: dict(metadata),
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `pytest.raises(E, match=text)` of an error: its class and `re.search(text, str(e))`.
fn assert_raised(class_name: &str, message: &str, text: &str, expected_class: &str) {
    assert_eq!(class_name, expected_class, "error was: {text}");
    assert!(text.contains(message), "{message:?} not in {text:?}");
}

// ---------------------------------------------------------------------------------------------------
// Tests

#[test]
fn test_pricing_commands_preserve_other_settings() {
    let _store = ConfigStore::new();
    let mut manager = ConfigManager::new();
    manager
        .save(SaveOptions {
            provider: Some("openai-compatible".to_string()),
            base_url: Some("https://example.invalid/v1".to_string()),
            main_model: Some("main".to_string()),
            cluster_model: Some("main".to_string()),
            fallback_model: Some("main".to_string()),
            ..SaveOptions::default()
        })
        .unwrap();
    let runner = CliRunner::new();
    let group = config_group();
    let result = runner.invoke(
        &group,
        &[
            "pricing",
            "set",
            "main",
            "--input",
            "1",
            "--output",
            "2",
            "--cache-read",
            "0.25",
        ],
    );
    assert_eq!(result.exit_code, 0, "{}", result.output);
    let mut manager = ConfigManager::new();
    manager.load().unwrap();
    let cfg = manager.get_config().unwrap().clone();
    assert_eq!(cfg.main_model, "main");
    assert_py_eq(
        &cfg.pricing["openai-compatible"]["main"]["cache_read"],
        &json!(0.25),
    );
    manager
        .save(SaveOptions {
            max_tokens: Some(1234),
            ..SaveOptions::default()
        })
        .unwrap();
    let mut again = ConfigManager::new();
    again.load().unwrap();
    assert_py_eq(
        &Value::Object(again.get_config().unwrap().pricing.clone()),
        &Value::Object(cfg.pricing.clone()),
    );
    let shown = runner.invoke(&group, &["pricing", "show", "--json"]);
    let parsed: Value = serde_json::from_str(&shown.output).unwrap();
    assert_py_eq(&parsed, &Value::Object(cfg.pricing.clone()));
    let shown = runner.invoke(&group, &["show", "--json"]);
    let parsed: Value = serde_json::from_str(&shown.output).unwrap();
    assert_py_eq(&parsed["pricing"], &Value::Object(cfg.pricing.clone()));
    let removed = runner.invoke(&group, &["pricing", "remove", "main"]);
    assert_eq!(removed.exit_code, 0, "{}", removed.output);
    let shown = runner.invoke(&group, &["pricing", "show", "--json"]);
    let parsed: Value = serde_json::from_str(&shown.output).unwrap();
    assert_py_eq(&parsed, &json!({}));
}

fn invalid_cli_prices_do_not_save(bad: &str) {
    let _store = ConfigStore::new();
    let result = CliRunner::new().invoke(
        &config_group(),
        &["pricing", "set", "main", "--input", bad, "--output", "1"],
    );
    assert_ne!(result.exit_code, 0);
    assert!(!cm::config_file().exists());
}

#[test]
fn test_invalid_cli_prices_do_not_save_neg_1() {
    invalid_cli_prices_do_not_save("-1");
}

#[test]
fn test_invalid_cli_prices_do_not_save_nan() {
    invalid_cli_prices_do_not_save("nan");
}

#[test]
fn test_invalid_cli_prices_do_not_save_inf() {
    invalid_cli_prices_do_not_save("inf");
}

#[test]
fn test_invalid_cli_prices_do_not_save_neg_inf() {
    invalid_cli_prices_do_not_save("-inf");
}

#[test]
fn test_pricing_before_provider_setup_and_provider_isolation() {
    let _store = ConfigStore::new();
    let runner = CliRunner::new();
    let group = config_group();
    let result = runner.invoke(
        &group,
        &[
            "pricing",
            "set",
            "main",
            "--input",
            "0",
            "--output",
            "0",
            "--provider",
            "google",
        ],
    );
    assert_eq!(result.exit_code, 0, "{}", result.output);
    let mut manager = ConfigManager::new();
    manager.load().unwrap();
    assert_py_eq(
        &Value::Object(manager.get_config().unwrap().pricing.clone()),
        &json!({"google": {"main": {"input": 0.0, "output": 0.0}}}),
    );
    let result = runner.invoke(
        &group,
        &[
            "pricing",
            "set",
            "main",
            "--input",
            "1",
            "--output",
            "1",
            "--provider",
            "codex",
        ],
    );
    assert_ne!(result.exit_code, 0);
    assert!(
        result.output.contains("provider cost results"),
        "{}",
        result.output
    );
}

#[test]
fn test_pricing_config_compatibility_and_backend_propagation() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let cfg = Configuration::from_dict(&dict(json!({"main_model": "main", "pricing": pricing()})))
        .unwrap();
    let restored = Configuration::from_dict(&cfg.to_dict()).unwrap();
    let backend = restored
        .to_backend_config(
            &tmp_path.to_string_lossy(),
            &tmp_path.join("docs").to_string_lossy(),
            "key",
            None,
        )
        .unwrap();
    assert_py_eq(&Value::Object(backend.pricing), &Value::Object(pricing()));
    assert_py_eq(
        &Value::Object(Configuration::from_dict(&Map::new()).unwrap().pricing),
        &json!({}),
    );
    let err = validate_pricing(&json!({"api": {"m": {"input": true, "output": 1}}})).unwrap_err();
    assert!(
        matches!(err, BuiltinError::ValueError(_)),
        "expected ValueError, got {err:?}"
    );
}

#[test]
fn test_cache_arithmetic_alias_and_rate_snapshot() {
    let usage = dict(json!({
        "input_tokens": 1000,
        "output_tokens": 200,
        "cache_read_tokens": 400,
        "cache_write_tokens": 100,
    }));
    let priced = price_usage(
        Some(&usage),
        &pricing(),
        "openai-compatible",
        "response-alias",
        "main",
    )
    .unwrap();
    assert_approx(
        &priced["cost_usd"],
        (500.0 + 400.0 + 100.0 + 150.0) / 1_000_000.0,
    );
    assert_py_eq(&priced["pricing_model"], &json!("main"));
    assert_py_eq(&priced["rates"], &rates());
    assert_py_eq(
        &Value::Object(price_usage(Some(&usage), &pricing(), "google", "main", "main").unwrap()),
        &json!({"cost_source": "unknown"}),
    );
    assert_py_eq(
        &Value::Object(price_usage(None, &pricing(), "openai-compatible", "main", "main").unwrap()),
        &json!({"cost_source": "unknown"}),
    );
    let over = dict(json!({
        "openai-compatible": {"main": rates(), "response-alias": {"input": 0, "output": 0}}
    }));
    let priced = price_usage(
        Some(&usage),
        &over,
        "openai-compatible",
        "response-alias",
        "main",
    )
    .unwrap();
    assert_py_eq(&priced["cost_usd"], &json!(0));
}

#[test]
fn test_cache_rates_default_to_input() {
    let priced = price_usage(
        Some(&dict(
            json!({"input_tokens": 100, "cache_read_tokens": 50, "output_tokens": 10}),
        )),
        &dict(json!({"api": {"m": {"input": 2, "output": 3}}})),
        "api",
        "m",
        "m",
    )
    .unwrap();
    assert_approx(&priced["cost_usd"], 230.0 / 1_000_000.0);
}

#[test]
fn test_openai_usage_aliases_and_cached_details() {
    let usage = UsageAttrs(dict(json!({
        "prompt_tokens": 100,
        "completion_tokens": 20,
        "total_tokens": 120,
        "prompt_tokens_details": {"cached_tokens": 40},
    })));
    let normalized = normalize_api_usage(Some(UsageInput::Object(&usage))).unwrap();
    assert_py_eq(&normalized["total_tokens"], &json!(120));
    assert_py_eq(&normalized["input_tokens"], &json!(100));
    assert_py_eq(&normalized["cache_read_tokens"], &json!(40));
    assert!(!normalized.contains_key("prompt_tokens"));
    let only_requests = dict(json!({"requests": 1}));
    assert_eq!(
        normalize_api_usage(Some(UsageInput::Dict(&only_requests))),
        None
    );
}

/// The fake `client.chat.completions.create(**kw)`: always the same reply.
struct FakeClient(ChatReply);

impl ChatCompletionsClient for FakeClient {
    fn create(
        &self,
        _model: &str,
        _messages: &[Dict],
        _token_key: &str,
        _max_tokens: i64,
    ) -> Result<ChatReply, codewiki::deps::openai::OpenAIError> {
        Ok(self.0.clone())
    }
}

#[test]
fn test_complete_records_actual_model_and_configured_cost() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = PydanticAIBackend::new(&config(tmp.path())).unwrap();
    let reply = ChatReply {
        choices: Some(vec![ChatChoice {
            content: Some("ok".to_string()),
            finish_reason: Some("stop".to_string()),
        }]),
        usage: Some(UsageAttrs(dict(json!({
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "prompt_tokens_details": {"cached_tokens": 40},
        })))),
        model: Some("alias".to_string()),
    };
    let factory: OpenAIClientFactory = Arc::new(move |_cfg: &Config| {
        Ok(Box::new(FakeClient(reply.clone())) as Box<dyn ChatCompletionsClient>)
    });
    let _patch = CREATE_OPENAI_CLIENT.set(factory);
    {
        let _phase = backend.usage_ledger().in_phase("overview", "repo");
        assert_eq!(
            backend.complete("hello", None, None).unwrap(),
            Some("ok".to_string())
        );
    }
    let report = backend.usage_ledger().summary();
    assert_py_eq(&report["n_calls"], &json!(1));
    assert_py_eq(&report["calls"][0]["model"], &json!("alias"));
    assert_py_eq(&report["calls"][0]["requested_model"], &json!("main"));
    assert_approx(&report["totals"]["cost_usd"], 110.0 / 1_000_000.0);
    let last_usage = backend
        .last_usage()
        .map(Value::Object)
        .expect("test_pricing.py:214 expects last_usage == the report's totals; it is None");
    assert_py_eq(&last_usage, &report["totals"]);
}

#[test]
fn test_nested_agent_requests_counted_once_with_own_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = UsageLedger::new();
    let cfg = Arc::new(config(tmp.path()));
    let child_model: Rc<dyn Model> = Rc::new(UsageModel::new(
        Rc::new(FunctionModel::new(|_m, _i| Ok(response())).with_model_name("main")),
        "main",
    ));
    let child = Rc::new(Agent::<()>::new(Some(child_model), AgentOptions::default()));

    let delegate = Tool::<()>::plain("delegate", move |_ctx| {
        let child = Rc::clone(&child);
        async move {
            usage_target("child", async move {
                child
                    .run("child request", no_deps(), RunOptions::default())
                    .await
                    .map(|r| r.output)
                    .map_err(|e| ToolError::Other(e.into_any()))
            })
            .await
        }
    });

    let parent = |messages: &[ModelMessage], _info: &_| {
        if messages.len() == 1 {
            let mut result = response();
            result.parts = vec![ToolCallPart::new("delegate", json!({})).into()];
            return Ok(result);
        }
        Ok(response())
    };
    let parent_model: Rc<dyn Model> = Rc::new(UsageModel::new(
        Rc::new(FunctionModel::new(parent).with_model_name("main")),
        "main",
    ));
    let agent = Agent::<()>::new(
        Some(parent_model),
        AgentOptions {
            tools: vec![delegate],
            ..AgentOptions::default()
        },
    );

    codewiki::rt::block_on(track_usage(
        &ledger,
        &cfg,
        "module_agent",
        "parent",
        |scope| {
            let agent = &agent;
            async move {
                agent
                    .run("parent request", no_deps(), RunOptions::default())
                    .await
                    .unwrap();
                let totals = scope.totals().expect("scope totals");
                assert_py_eq(&totals["input_tokens"], &json!(300));
            }
        },
    ));
    let report = ledger.summary();
    assert_py_eq(&report["n_calls"], &json!(3));
    let targets: Vec<Value> = report["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["target"].clone())
        .collect();
    assert_py_eq(
        &Value::Array(targets),
        &json!(["parent", "child", "parent"]),
    );
    assert_py_eq(&report["totals"]["total_tokens"], &json!(360));
    assert_py_eq(&report["cost_status"], &json!("complete"));
}

#[test]
fn test_fallback_attribution_and_unknown_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let main: ModelFactory = Arc::new(|_c: &Config| {
        let model =
            FunctionModel::new(|_m, _i| Err(ModelError::http(503, "main", Some(json!("failed")))))
                .with_model_name("main");
        Ok(Rc::new(model) as Rc<dyn Model>)
    });
    let fallback: ModelFactory = Arc::new(|_c: &Config| {
        let model =
            FunctionModel::new(|_m, _i| Ok(response_named("backup"))).with_model_name("backup");
        Ok(Rc::new(model) as Rc<dyn Model>)
    });
    let _main = CREATE_MAIN_MODEL.set(main);
    let _fallback = CREATE_FALLBACK_MODEL.set(fallback);
    let cfg = Arc::new(config_with(
        tmp.path(),
        dict(json!({"openai-compatible": {"backup": rates()}})),
    ));
    let ledger = UsageLedger::new();

    codewiki::rt::block_on(track_usage(
        &ledger,
        &cfg,
        "update_agent",
        "page",
        |_scope| {
            let cfg = Arc::clone(&cfg);
            async move {
                let models: Rc<dyn Model> = Rc::new(create_fallback_models(&cfg).unwrap());
                let agent = Agent::<()>::new(Some(models), AgentOptions::default());
                let result = agent
                    .run("hi", no_deps(), RunOptions::default())
                    .await
                    .unwrap();
                assert_eq!(result.output, "ok");
            }
        },
    ));
    let report = ledger.summary();
    assert_py_eq(&report["n_calls"], &json!(2));
    assert_py_eq(&report["cost_status"], &json!("partial"));
    assert_py_eq(&report["unknown_usage_calls"], &json!(1));
    assert_py_eq(&report["unpriced_models"], &json!(["main"]));
    assert_py_eq(&report["calls"][1]["pricing_model"], &json!("backup"));
}

#[test]
fn test_tool_retry_requests_and_failure_after_billed_response() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = UsageLedger::new();
    // missing prices must not block agent runs
    let cfg = Arc::new(config_with(tmp.path(), Map::new()));
    let requests = Rc::new(Cell::new(0u32));
    let attempts = Rc::new(Cell::new(0u32));

    let tool_attempts = Rc::clone(&attempts);
    let sometimes_fails = Tool::<()>::plain("sometimes_fails", move |_ctx| {
        let attempts = Rc::clone(&tool_attempts);
        async move {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                return Err(ToolError::ModelRetry("try again".to_string()));
            }
            Ok("done".to_string())
        }
    });
    let model_requests = Rc::clone(&requests);
    let model = move |_messages: &[ModelMessage], _info: &_| {
        model_requests.set(model_requests.get() + 1);
        let mut result = response();
        if model_requests.get() <= 2 {
            result.parts = vec![ToolCallPart::new("sometimes_fails", json!({})).into()];
        }
        Ok(result)
    };
    let wrapped: Rc<dyn Model> = Rc::new(UsageModel::new(
        Rc::new(FunctionModel::new(model).with_model_name("main")),
        "main",
    ));
    let agent = Agent::<()>::new(
        Some(wrapped),
        AgentOptions {
            tools: vec![sometimes_fails],
            retries: 1,
            ..AgentOptions::default()
        },
    );

    codewiki::rt::block_on(track_usage(
        &ledger,
        &cfg,
        "module_agent",
        "page",
        |_scope| {
            let agent = &agent;
            async move {
                let result = agent
                    .run("hi", no_deps(), RunOptions::default())
                    .await
                    .unwrap();
                assert_eq!(result.output, "ok");
            }
        },
    ));
    assert!(
        attempts.get() == 2 && requests.get() == 3,
        "attempts {}, requests {}",
        attempts.get(),
        requests.get()
    );
    let report = ledger.summary();
    assert_py_eq(&report["n_calls"], &json!(3));
    assert_py_eq(&report["totals"]["input_tokens"], &json!(300));
    assert_py_eq(&report["cost_status"], &json!("unknown"));

    let fail = Tool::<()>::plain("fail", |_ctx| async move {
        Err(ToolError::Other(Box::new(BuiltinError::RuntimeError(
            "tool failed after billing".to_string(),
        ))))
    });
    let failing_model = |_messages: &[ModelMessage], _info: &_| {
        let mut result = response();
        result.parts = vec![ToolCallPart::new("fail", json!({})).into()];
        Ok(result)
    };
    let ledger = UsageLedger::new();
    let wrapped: Rc<dyn Model> = Rc::new(UsageModel::new(
        Rc::new(FunctionModel::new(failing_model).with_model_name("main")),
        "main",
    ));
    let agent = Agent::<()>::new(
        Some(wrapped),
        AgentOptions {
            tools: vec![fail],
            ..AgentOptions::default()
        },
    );
    let priced_cfg = Arc::new(config(tmp.path()));
    let outcome: Result<(), AgentError> = codewiki::rt::block_on(track_usage(
        &ledger,
        &priced_cfg,
        "module_agent",
        "page",
        |_scope| {
            let agent = &agent;
            async move {
                agent
                    .run("hi", no_deps(), RunOptions::default())
                    .await
                    .map(|_| ())
            }
        },
    ));
    let err = outcome.expect_err("test_pricing.py:333 expects RuntimeError");
    let err: AnyError = err.into_any();
    assert_raised(
        err.class_name(),
        "tool failed after billing",
        &err.to_string(),
        "RuntimeError",
    );
    assert!(
        matches!(
            downcast::<BuiltinError>(&err),
            Some(BuiltinError::RuntimeError(_))
        ),
        "expected RuntimeError, got {err:?}"
    );
    let cost = ledger.summary()["totals"]["cost_usd"].clone();
    assert!(
        cost.as_f64().is_some_and(|c| c > 0.0),
        "cost_usd {cost} is not > 0"
    );
    assert_py_eq(&ledger.summary()["n_calls"], &json!(1));
}

#[test]
fn test_zero_unknown_partial_and_small_cost_output() {
    let capsys = Capture::start(CaptureOptions::default());
    let ledger = UsageLedger::new();
    echo_usage(&dict(json!({"usage_report": ledger.summary()}))).unwrap();
    assert!(capsys.stdout().contains("$0.00"), "{}", capsys.stdout());
    capsys.clear();
    ledger.add(
        "request",
        "a",
        Some(&dict(json!({"input_tokens": 1, "cost_usd": 0.000001}))),
        add_opts(Some("priced"), json!({"cost_source": "configured"})),
    );
    ledger.add(
        "request",
        "b",
        Some(&dict(json!({"input_tokens": 1}))),
        add_opts(Some("unpriced"), json!({})),
    );
    echo_usage(&dict(json!({"usage_report": ledger.summary()}))).unwrap();
    let output = capsys.stdout();
    capsys.clear();
    assert!(
        output.contains("$0.000001") && output.contains("partial"),
        "{output}"
    );
    assert!(
        output.contains("By model") && output.contains("By phase"),
        "{output}"
    );
    assert!(output.contains("codewiki config pricing set"), "{output}");
    let zero = UsageLedger::new();
    zero.add(
        "request",
        "",
        Some(&dict(json!({"input_tokens": 10, "cost_usd": 0}))),
        add_opts(None, json!({"cost_source": "configured"})),
    );
    assert_py_eq(&zero.summary()["cost_status"], &json!("complete"));
    let unpriced = zero.summary()["unpriced_models"].clone();
    assert!(
        unpriced.as_array().is_some_and(|a| a.is_empty()),
        "unpriced_models should be empty: {unpriced}"
    );
}

/// `adapter(tmp_path, ledger)`: a CLIDocumentationGenerator made without `__init__`, with a ledger, an
/// output folder, `{"provider": "openai-compatible"}` and a new job.
fn adapter(tmp_path: &Path, ledger: UsageLedger) -> CLIDocumentationGenerator {
    // `object.__new__`: `__init__` (and so the logging setup) does not run.
    let _no_logging = CONFIGURE_BACKEND_LOGGING.set(Arc::new(|_: &CLIDocumentationGenerator| {}));
    let config = GeneratorConfig {
        provider: "openai-compatible".to_string(),
        ..GeneratorConfig::default()
    };
    let mut instance =
        CLIDocumentationGenerator::new(tmp_path, tmp_path, config, GeneratorOptions::default());
    instance.usage_ledger = Some(ledger);
    instance.output_dir = tmp_path.to_path_buf();
    instance
}

#[test]
fn test_failure_report_preserves_metadata_and_raises_original() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let ledger = UsageLedger::new();
    ledger.add(
        "request",
        "",
        Some(&dict(
            json!({"input_tokens": 10, "output_tokens": 2, "cost_usd": 0.001}),
        )),
        add_opts(Some("main"), json!({})),
    );
    std::fs::write(
        tmp_path.join("metadata.json"),
        json!({"generation_info": {"commit_id": "old"}}).to_string(),
    )
    .unwrap();
    // `config(tmp_path).__dict__`: the backend config's fields as the generator's config dict.
    let backend_cfg = config(tmp_path);
    let generator_config = GeneratorConfig {
        main_model: backend_cfg.main_model.clone(),
        cluster_model: backend_cfg.cluster_model.clone(),
        fallback_model: backend_cfg.fallback_model.clone(),
        provider: backend_cfg.provider.clone(),
        pricing: backend_cfg.pricing.clone(),
        aws_region: backend_cfg.aws_region.clone(),
        max_tokens: backend_cfg.max_tokens,
        min_token_per_module: backend_cfg.min_token_per_module,
        max_token_per_module: backend_cfg.max_token_per_module,
        max_token_per_leaf_module: backend_cfg.max_token_per_leaf_module,
        max_leaf_nodes_per_cluster: backend_cfg.max_leaf_nodes_per_cluster,
        max_depth: backend_cfg.max_depth,
        request_limit: backend_cfg.request_limit,
        agent_retries: backend_cfg.agent_retries,
        use_gitignore: backend_cfg.use_gitignore,
        prompt_caching: backend_cfg.prompt_caching,
        artifacts_enabled: backend_cfg.artifacts_enabled,
        artifact_token_budget: backend_cfg.artifact_token_budget,
        with_prose: backend_cfg.with_prose,
        layout: backend_cfg.layout.clone(),
        ..GeneratorConfig::default()
    };
    let capsys = Capture::start(CaptureOptions::default());
    let mut instance = CLIDocumentationGenerator::new(
        tmp_path,
        tmp_path,
        generator_config,
        GeneratorOptions::default(),
    );
    let fake_ledger = ledger.clone();
    instance.run_backend_generation_override = Some(Arc::new(
        move |generator: &mut CLIDocumentationGenerator, _cfg: &mut Config| {
            generator.usage_ledger = Some(fake_ledger.clone());
            Err(Raised::from(CodeWikiError::Api(
                "original failure".to_string(),
            )))
        },
    ));
    let raised = instance
        .generate()
        .expect_err("test_pricing.py:384 expects APIError");
    let text = raised.to_string();
    let class_name = raised.class_name().to_string();
    let error = raised
        .exception()
        .expect("an Exception, not a BaseException");
    assert_raised(&class_name, "original failure", &text, "APIError");
    assert!(
        matches!(
            downcast::<CodeWikiError>(&error),
            Some(CodeWikiError::Api(_))
        ),
        "expected APIError, got {error:?}"
    );
    let metadata = read_json(&tmp_path.join("metadata.json"));
    assert_py_eq(&metadata["generation_info"]["commit_id"], &json!("old"));
    assert_eq!(metadata["usage"]["incomplete"], json!(true));
    assert_py_eq(&metadata["usage"]["totals"]["cost_usd"], &json!(0.001));
    let out = capsys.stdout();
    assert!(out.contains("Run incomplete"), "{out}");
}

#[test]
fn test_final_report_and_update_history_are_one_result_per_run() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let mut instance = adapter(tmp_path, UsageLedger::new());
    let first = UpdateRecord::default();
    instance.last_update_record = Some(first.clone());
    instance.finish_usage(false).unwrap();
    instance.finish_usage(false).unwrap();
    let second = UpdateRecord::default();
    instance.last_update_record = Some(second.clone());
    instance.finish_usage(false).unwrap();
    let metadata = read_json(&tmp_path.join("metadata.json"));
    let record = read_json(&tmp_path.join("update_record.json"));
    assert_eq!(metadata["update_history"].as_array().map(Vec::len), Some(2));
    assert_ne!(first.run_id, second.run_id);
    assert_py_eq(&record["usage_report"], &metadata["usage"]);
    assert_py_eq(&metadata["usage"], &metadata["last_update"]["usage"]);
    assert_eq!(instance.job.statistics.total_tokens_used, 0);
}

#[test]
fn test_inclusive_token_statistics_and_resumed_run() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = UsageLedger::new();
    ledger.add(
        "request",
        "",
        Some(&dict(json!({
            "input_tokens": 100,
            "output_tokens": 20,
            "cache_read_tokens": 40,
            "cache_write_tokens": 10,
        }))),
        AddOptions::default(),
    );
    let mut instance = adapter(tmp.path(), ledger);
    instance.record_usage_statistics();
    assert_eq!(instance.job.statistics.total_tokens_used, 120);
    instance.usage_ledger = Some(UsageLedger::new());
    instance.record_usage_statistics();
    assert_eq!(instance.job.statistics.total_tokens_used, 0);
    let cost = instance
        .job
        .statistics
        .total_cost_usd
        .clone()
        .map(Value::Number);
    let cost = cost.expect("test_pricing.py:429 expects total_cost_usd == 0; it is None");
    assert_py_eq(&cost, &json!(0));
}

#[test]
fn test_full_fallback_keeps_attempt_costs_and_prior_history() {
    let tmp = tempfile::tempdir().unwrap();
    let output: PathBuf = tmp.path().join("docs");
    std::fs::create_dir(&output).unwrap();
    std::fs::write(
        output.join("metadata.json"),
        json!({"update_history": [{"run_id": "old"}]}).to_string(),
    )
    .unwrap();
    let ledger = UsageLedger::new();
    let mut instance = adapter(&output, ledger.clone());
    instance.last_update_record = Some(UpdateRecord {
        outcome: "full_fallback".to_string(),
        ..UpdateRecord::default()
    });
    instance.commit_id = Some("new".to_string());
    instance.verbose = false;
    {
        let _phase = ledger.in_phase("update", "");
        ledger.add(
            "routing",
            "",
            Some(&dict(json!({"input_tokens": 100, "cost_usd": 0.001}))),
            add_opts(Some("cluster"), json!({})),
        );
    }
    instance.move_docs_aside().unwrap();
    {
        let _phase = ledger.in_phase("modules", "");
        ledger.add(
            "module_agent",
            "",
            Some(&dict(json!({"input_tokens": 200, "cost_usd": 0.002}))),
            add_opts(Some("main"), json!({})),
        );
    }
    instance
        .merge_update_summary(&output.to_string_lossy(), None)
        .unwrap();
    instance.finish_usage(false).unwrap();
    let metadata = read_json(&output.join("metadata.json"));
    assert_approx(&metadata["usage"]["totals"]["cost_usd"], 0.003);
    assert_py_eq(&metadata["usage"]["n_calls"], &json!(2));
    assert_eq!(metadata["update_history"].as_array().map(Vec::len), Some(2));
    assert_py_eq(&metadata["update_history"][0]["run_id"], &json!("old"));
    assert_py_eq(&metadata["last_update"]["usage"], &metadata["usage"]);
    let preserved = instance
        .preserved_docs_dir
        .clone()
        .map(Value::String)
        .unwrap_or(Value::Null);
    assert_py_eq(&metadata["last_update"]["previous_docs"], &preserved);
}

#[test]
fn test_direct_generation_failure_saves_available_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let backend = PydanticAIBackend::new(&cfg).unwrap();
    backend.usage_ledger().add(
        "request",
        "",
        Some(&dict(json!({"input_tokens": 10, "cost_usd": 0.0001}))),
        AddOptions::default(),
    );
    let backend: Rc<dyn LLMBackend> = Rc::new(backend);
    let mut generator = DocumentationGenerator::new(cfg.clone(), None, Some(backend)).unwrap();
    let _fail = BUILD_DEPENDENCY_GRAPH.set(Arc::new(|_: &mut Config| {
        Err(Raised::from(BuiltinError::RuntimeError(
            "analysis failed".to_string(),
        )))
    }));
    let raised = codewiki::rt::block_on(generator.run())
        .expect_err("test_pricing.py:470 expects RuntimeError");
    let text = raised.to_string();
    let class_name = raised.class_name().to_string();
    let error = raised
        .exception()
        .expect("an Exception, not a BaseException");
    assert_raised(&class_name, "analysis failed", &text, "RuntimeError");
    assert!(
        matches!(
            downcast::<BuiltinError>(&error),
            Some(BuiltinError::RuntimeError(_))
        ),
        "expected RuntimeError, got {error:?}"
    );
    let metadata = read_json(&tmp.path().join("docs").join("metadata.json"));
    assert_eq!(metadata["usage"]["incomplete"], json!(true));
    assert_py_eq(&metadata["usage"]["totals"]["cost_usd"], &json!(0.0001));
}
