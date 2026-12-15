//! Agent run limits, fallback triggers, overview instructions and packaging.
//! (source: tests/test_agent_limits.py)

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{json, Value};

use codewiki::analysis::models::Node;
use codewiki::deps::pydantic_ai::{FallbackOn, FunctionModel, Model, ModelResponse};
use codewiki::docgen::config::{
    Config, FromCliOptions, DEFAULT_AGENT_RETRIES, DEFAULT_REQUEST_LIMIT,
};
use codewiki::docgen::prompt_template::format_overview_system_prompt;
use codewiki::interface::cli::models::config::Configuration;
use codewiki::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree, SharedDeps};
use codewiki::llm::agent_tools::doc_guard::{
    AgentFactory, AgentRun, AgentRunOptions, AgentSpec, DocAgent,
};
use codewiki::llm::agent_tools::generate_sub_module_documentations::{
    generate_sub_module_documentation, FallbackModelsFn, AGENT as SUB_AGENT,
    CREATE_FALLBACK_MODELS as SUB_CREATE_FALLBACK_MODELS,
};
use codewiki::llm::backend::{Dict, LocalBoxFuture};
use codewiki::llm::llm_services::{
    self, create_fallback_models, ModelFactory, CREATE_FALLBACK_MODEL, CREATE_MAIN_MODEL,
};
use codewiki::py::exceptions::AnyError;

fn dict(value: Value) -> Dict {
    match value {
        Value::Object(map) => map,
        other => panic!("not a JSON object: {other}"),
    }
}

#[test]
fn test_configuration_round_trips_agent_limits() {
    let cfg = Configuration::from_dict(&dict(json!({
        "base_url": "http://x",
        "main_model": "m",
        "cluster_model": "m",
        "request_limit": 250,
        "agent_retries": 5,
    })))
    .unwrap();
    assert_eq!((cfg.request_limit, cfg.agent_retries), (250, 5));
    assert_eq!(
        Configuration::from_dict(&cfg.to_dict())
            .unwrap()
            .request_limit,
        250
    );
    let backend = cfg.to_backend_config(".", "/tmp/out", "k", None).unwrap();
    assert_eq!((backend.request_limit, backend.agent_retries), (250, 5));
}

#[test]
fn test_backend_config_defaults() {
    let cfg = Config::from_cli(
        ".",
        "/tmp/out",
        "http://x",
        "k",
        "m",
        "m",
        FromCliOptions::default(),
    )
    .unwrap();
    assert!(cfg.request_limit == DEFAULT_REQUEST_LIMIT && DEFAULT_REQUEST_LIMIT == 100);
    assert!(cfg.agent_retries == DEFAULT_AGENT_RETRIES && DEFAULT_AGENT_RETRIES == 3);
}

#[test]
fn test_fallback_covers_malformed_responses() {
    // `FunctionModel(lambda m, i: None)` for both models: they are never called here.
    let factory: ModelFactory = Arc::new(|_config: &Config| {
        Ok(Rc::new(FunctionModel::new(|_m, _i| Ok(ModelResponse::default()))) as Rc<dyn Model>)
    });
    let _main = CREATE_MAIN_MODEL.set(factory.clone());
    let _fallback = CREATE_FALLBACK_MODEL.set(factory);
    // `SimpleNamespace(main_model="main", fallback_model="fallback")`
    let mut config = Config::new("", "", "", "", 2, "", "", "main", "").unwrap();
    config.fallback_model = "fallback".to_string();
    // The source replaces `FallbackModel` to catch its `fallback_on` keyword; the target's
    // FallbackModel keeps `fallback_on` as a field, read here.
    let model = create_fallback_models(&config).unwrap();
    let captured: HashSet<FallbackOn> = model.fallback_on.iter().copied().collect();
    // a 200 response with an unparseable body must also switch to the fallback model
    assert_eq!(
        captured,
        HashSet::from([
            FallbackOn::ModelAPIError,
            FallbackOn::UnexpectedModelBehavior
        ])
    );
}

#[test]
fn test_overview_system_prompt() {
    assert_eq!(format_overview_system_prompt(Some("")), None);
    assert_eq!(format_overview_system_prompt(None), None);
    let text = format_overview_system_prompt(Some("Write in Portuguese."))
        .expect("a prompt for non-empty instructions");
    assert!(
        text.contains("<CUSTOM_INSTRUCTIONS>\nWrite in Portuguese.\n</CUSTOM_INSTRUCTIONS>"),
        "{text}"
    );
}

#[test]
fn test_messages_put_system_first() {
    assert_eq!(
        llm_services::messages("hi", None),
        vec![dict(json!({"role": "user", "content": "hi"}))]
    );
    assert_eq!(
        llm_services::messages("hi", Some("sys")),
        vec![
            dict(json!({"role": "system", "content": "sys"})),
            dict(json!({"role": "user", "content": "hi"})),
        ]
    );
}

/// What the fake agent saw: the `Agent(..)` arguments and the `run(..)` keyword arguments.
#[derive(Default)]
struct Seen {
    init: Option<(i64, String)>,
    run_request_limit: Option<Option<Option<u32>>>,
}

/// The fake `Agent`: `run` writes `<docs>/<current module>.md` and answers "ok".
struct FakeAgent {
    seen: Arc<Mutex<Seen>>,
}

impl DocAgent for FakeAgent {
    fn run<'a>(
        &'a self,
        _user_prompt: &'a str,
        deps: SharedDeps,
        options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async move {
            self.seen.lock().unwrap().run_request_limit =
                Some(options.usage_limits.as_ref().map(|l| l.request_limit));
            let (docs, name) = {
                let d = deps.borrow();
                (d.absolute_docs_path.clone(), d.current_module_name.clone())
            };
            std::fs::write(
                std::path::Path::new(&docs).join(format!("{name}.md")),
                "# x\n",
            )
            .unwrap();
            Ok(AgentRun {
                output: "ok".to_string(),
                ..AgentRun::default()
            })
        })
    }
}

#[test]
fn test_sub_module_agents_get_limits_and_no_literal_none() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let factory_seen = Arc::clone(&seen);
    let factory: AgentFactory = Arc::new(move |spec: AgentSpec| {
        factory_seen.lock().unwrap().init = Some((spec.retries, spec.system_prompt.clone()));
        Box::new(FakeAgent {
            seen: Arc::clone(&factory_seen),
        }) as Box<dyn DocAgent>
    });
    let _agent = SUB_AGENT.set(factory);
    let no_models: FallbackModelsFn = Arc::new(|_config: &Config| Ok(None));
    let _models = SUB_CREATE_FALLBACK_MODELS.set(no_models);

    let source = tmp_path.join("b.py");
    std::fs::write(&source, "def fb(): pass\n").unwrap();
    let mut component = Node::new(
        "b.py::fb",
        "fb",
        "function",
        source.to_string_lossy(),
        "b.py",
    );
    component.source_code = Some(std::fs::read_to_string(&source).unwrap());
    let mut other = component.clone();
    other.id = "c.py::fc".to_string();
    other.file_path = "c.py".to_string();
    other.relative_path = "c.py".to_string();
    let mut components = IndexMap::new();
    components.insert(component.id.clone(), component.clone());
    components.insert(other.id.clone(), other.clone());

    // `config=SimpleNamespace(min_token_per_module=1, max_token_per_module=36369,
    // max_token_per_leaf_module=1, agent_retries=7, request_limit=321)`
    let tmp_text = tmp_path.to_string_lossy().to_string();
    let mut config = Config::new("", "", "", "", 2, "", "", "", "").unwrap();
    config.min_token_per_module = 1;
    config.max_token_per_module = 36369;
    config.max_token_per_leaf_module = 1;
    config.agent_retries = 7;
    config.request_limit = 321;
    let deps = CodeWikiDeps {
        absolute_docs_path: tmp_text.clone(),
        absolute_repo_path: tmp_text,
        registry: Dict::new(),
        components: Arc::new(components),
        path_to_current_module: Vec::new(),
        current_module_name: "root".to_string(),
        module_tree: ModuleTree::new(Dict::new()),
        max_depth: 2,
        current_depth: 1,
        config,
        custom_instructions: None,
        allowed_write_paths: None,
        scope_component_ids: None,
    };
    let deps: SharedDeps = Rc::new(RefCell::new(deps));
    let mut specs = IndexMap::new();
    specs.insert("billing".to_string(), vec!["b.py::fb".to_string()]);
    specs.insert("other".to_string(), vec![other.id.clone()]);
    codewiki::rt::block_on(generate_sub_module_documentation(&deps, specs)).unwrap();

    let seen = seen.lock().unwrap();
    let (retries, system_prompt) = seen.init.clone().expect("the sub-agent was never made");
    assert_eq!(retries, 7);
    let run_limit = seen.run_request_limit.expect("the sub-agent was never run");
    assert_eq!(run_limit, Some(Some(321)), "usage_limits.request_limit");
    // custom_instructions=None used to be formatted into the prompt as the text "None"
    assert!(!system_prompt.ends_with("None"), "{system_prompt}");
}
