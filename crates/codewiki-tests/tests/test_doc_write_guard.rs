//! An agent that ends without writing its page is reminded to write it (issue #134).
//! Translation of `tests/test_doc_write_guard.py`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use codewiki::analysis::models::core::Node;
use codewiki::deps::pydantic_ai::{
    Agent, AgentInfo, AgentOptions, ModelMessage, ModelRequestPart, ModelResponse,
    ModelResponsePart, RunOptions, TextPart, ToolCallArgs, ToolCallPart,
};
use codewiki::docgen::config::{Config, FromCliOptions};
use codewiki::docgen::documentation_generator::DocumentationGenerator;
use codewiki::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree, SharedDeps};
use codewiki::llm::agent_tools::doc_guard::{
    doc_written, run_until_doc_written, AgentFactory, AgentRun, AgentRunOptions, AgentSpec,
    DocAgent, DocumentationWriteError, RunUntilOptions, DOC_WRITE_REMINDERS,
};
use codewiki::llm::agent_tools::generate_sub_module_documentations::{
    self as gsm, generate_sub_module_documentation, FallbackModelsFn, RunUntilDocWrittenFn,
};
use codewiki::llm::agent_tools::str_replace_editor::str_replace_editor_tool;
use codewiki::llm::backend::{Dict, LLMBackend, LocalBoxFuture, UsageLedger};
use codewiki::llm::caw_backend::{
    CawAgentArgs, CawAgentFactory, CawAgentLike, CawBackend, CawRunResult, CAW_AGENT,
};
use codewiki::llm::pydantic_ai_backend::{PydanticAIBackend, AGENT};
use codewiki::py::exceptions::{downcast, AnyError, BuiltinError};
use codewiki::py::logging::{capture, WARNING};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => panic!("not an object"),
    }
}

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(fut)
}

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

/// `config=SimpleNamespace()`: the deps' config; the tests here read none of it.
fn bare_config(dir: &Path) -> Config {
    Config::new(&s(dir), "", "", &s(dir), 2, "", "", "", "").expect("config")
}

fn _deps(tmp_path: &Path, module_tree: Option<Dict>) -> SharedDeps {
    Rc::new(RefCell::new(CodeWikiDeps {
        absolute_docs_path: s(tmp_path),
        absolute_repo_path: s(tmp_path),
        registry: Dict::new(),
        components: Arc::new(IndexMap::new()),
        path_to_current_module: Vec::new(),
        current_module_name: "repo".to_string(),
        module_tree: ModuleTree::new(module_tree.unwrap_or_default()),
        max_depth: 2,
        current_depth: 1,
        config: bare_config(tmp_path),
        custom_instructions: None,
        allowed_write_paths: None,
        scope_component_ids: None,
    }))
}

fn _create(path: &str) -> ModelResponsePart {
    ModelResponsePart::ToolCall(ToolCallPart::new(
        "str_replace_editor",
        ToolCallArgs::Dict(obj(json!({
            "working_dir": "docs", "command": "create", "path": path, "file_text": "# Page\n"
        }))),
    ))
}

fn text(t: &str) -> ModelResponsePart {
    ModelResponsePart::Text(TextPart::new(t))
}

/// `Agent(FunctionModel(model), deps_type=CodeWikiDeps, tools=[str_replace_editor_tool])` as the code
/// under test sees an agent.
struct ScriptedAgent(Agent<CodeWikiDeps>);

impl DocAgent for ScriptedAgent {
    fn run<'a>(
        &'a self,
        user_prompt: &'a str,
        deps: SharedDeps,
        options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async move {
            let options = RunOptions {
                usage_limits: options.usage_limits,
                message_history: options.message_history,
            };
            match self.0.run(user_prompt, deps, options).await {
                Ok(result) => Ok(AgentRun::from(result)),
                Err(e) => Err(e.into_any()),
            }
        })
    }
}

type Calls = Rc<RefCell<Vec<Vec<ModelMessage>>>>;

/// Agent whose model replies with `responses` in order, one per request.
fn _scripted_agent(responses: Vec<Vec<ModelResponsePart>>) -> (ScriptedAgent, Calls) {
    let calls: Calls = Rc::new(RefCell::new(Vec::new()));
    let seen = calls.clone();
    let model = codewiki::deps::pydantic_ai::FunctionModel::new(
        move |messages: &[ModelMessage], _info: &AgentInfo| {
            seen.borrow_mut().push(messages.to_vec());
            let n = seen.borrow().len();
            Ok(ModelResponse::new(responses[n - 1].clone()))
        },
    );
    let options = AgentOptions {
        tools: vec![str_replace_editor_tool()],
        ..AgentOptions::default()
    };
    (
        ScriptedAgent(Agent::new(Some(Rc::new(model)), options)),
        calls,
    )
}

fn _run(
    agent: &ScriptedAgent,
    deps: &SharedDeps,
    module_name: &str,
    module_path: &[&str],
) -> Result<(AgentRun, Option<codewiki::deps::pydantic_ai::RunUsage>), AnyError> {
    let options = RunUntilOptions {
        module_name: module_name.to_string(),
        module_path: module_path.iter().map(|s| s.to_string()).collect(),
        layout: Some("flat".to_string()),
        usage_limits: None,
    };
    block_on(run_until_doc_written(agent, "document it", deps, &options))
}

/// `.parts[-1].content` of a message.
fn last_part_content(message: &ModelMessage) -> String {
    match message {
        ModelMessage::Request(req) => match req.parts.last().expect("a part") {
            ModelRequestPart::UserPrompt(p) => p.content.clone(),
            ModelRequestPart::SystemPrompt(p) => p.content.clone(),
            ModelRequestPart::ToolReturn(p) => p.content.clone(),
            ModelRequestPart::RetryPrompt(p) => format!("{:?}", p.content),
        },
        ModelMessage::Response(resp) => match resp.parts.last().expect("a part") {
            ModelResponsePart::Text(t) => t.content.clone(),
            other => panic!("the last part has no text content: {other:?}"),
        },
    }
}

/// The backends change the process's current folder during a run (`os.chdir` of the source) and a
/// test checks it is put back: `cargo test` runs the tests of this file as threads of one process,
/// so they take turns.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn test_agent_reminded_until_page_written() {
    let _serial = serial();
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let (agent, calls) = _scripted_agent(vec![
        vec![text("Here is the documentation: ...")],
        vec![_create("./repo.md")],
        vec![text("done")],
    ]);
    let caplog = capture();
    caplog.set_level(WARNING, "");
    let (result, usage) = _run(&agent, &_deps(tmp_path, None), "repo", &[]).expect("run");

    assert_eq!(
        std::fs::read_to_string(tmp_path.join("repo.md")).unwrap(),
        "# Page\n"
    );
    assert_eq!(result.output, "done");
    assert_eq!(usage.expect("usage").requests, 3);
    // The reminder continues the same conversation and names the exact file.
    let calls = calls.borrow();
    assert_eq!(calls[1].len(), 3);
    assert!(last_part_content(calls[1].last().unwrap()).contains("./repo.md"));
    let log = caplog.text();
    assert!(log.contains("finished without writing repo.md"));
    assert!(log.contains("Here is the documentation"));
    assert!(log.contains("editor writes: none"));
}

#[test]
fn test_written_page_needs_no_reminder() {
    let _serial = serial();
    let tmp = tempfile::tempdir().unwrap();
    let (agent, calls) = _scripted_agent(vec![vec![_create("./billing.md")], vec![text("done")]]);
    let deps = _deps(
        tmp.path(),
        Some(obj(json!({"billing": {"components": [], "children": {}}}))),
    );
    _run(&agent, &deps, "billing", &["billing"]).expect("run");
    assert_eq!(calls.borrow().len(), 2);
}

#[test]
fn test_gives_up_after_reminders_and_logs_tool_errors() {
    let _serial = serial();
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    // The model keeps writing to the repo, which the tool rejects.
    let bad_write = vec![ModelResponsePart::ToolCall(ToolCallPart::new(
        "str_replace_editor",
        ToolCallArgs::Dict(obj(
            json!({"working_dir": "repo", "command": "create", "path": "x.md", "file_text": "#"}),
        )),
    ))];
    let mut responses = Vec::new();
    for _ in 0..DOC_WRITE_REMINDERS + 1 {
        responses.push(bad_write.clone());
        responses.push(vec![text("I wrote it")]);
    }
    let (agent, calls) = _scripted_agent(responses);
    let caplog = capture();
    caplog.set_level(WARNING, "");
    let err = match _run(&agent, &_deps(tmp_path, None), "repo", &[]) {
        Ok(_) => panic!("expected DocumentationWriteError matching '2 reminders'"),
        Err(e) => e,
    };
    assert!(
        downcast::<DocumentationWriteError>(&err).is_some(),
        "not a DocumentationWriteError: {err}"
    );
    assert!(err.to_string().contains("2 reminders"), "message: {err}");

    assert_eq!(calls.borrow().len(), 2 * (DOC_WRITE_REMINDERS + 1));
    assert!(!doc_written(&s(tmp_path), "repo", &[], Some(&Dict::new())).expect("doc_written"));
    let log = caplog.text();
    assert!(log.contains("still has not written repo.md"));
    assert!(log.contains("The `view` command is the only allowed command"));
}

#[test]
fn test_warning_reports_rejected_tool_calls() {
    let _serial = serial();
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    // A call missing required arguments is rejected by validation before the tool runs.
    let (agent, _) = _scripted_agent(vec![
        vec![ModelResponsePart::ToolCall(ToolCallPart::new(
            "str_replace_editor",
            ToolCallArgs::Dict(obj(json!({"command": "create"}))),
        ))],
        vec![text("giving up")],
        vec![_create("./repo.md")],
        vec![text("done")],
    ]);
    let caplog = capture();
    caplog.set_level(WARNING, "");
    _run(&agent, &_deps(tmp_path, None), "repo", &[]).expect("run");
    assert!(tmp_path.join("repo.md").exists());
    assert!(caplog
        .text()
        .contains("rejected tool calls (1): str_replace_editor"));
}

#[test]
fn test_doc_written_accepts_overview_for_whole_repo() {
    let _serial = serial();
    let tmp = tempfile::tempdir().unwrap();
    let dir = s(tmp.path());
    assert!(!doc_written(&dir, "repo", &[], Some(&Dict::new())).expect("doc_written"));
    std::fs::write(tmp.path().join("overview.md"), "# x\n").unwrap();
    assert!(doc_written(&dir, "repo", &[], Some(&Dict::new())).expect("doc_written"));
}

#[test]
fn test_doc_written_finds_nested_and_sanitized_pages() {
    let _serial = serial();
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let dir = s(tmp_path);
    let mut tree = obj(json!({"parent": {"children": {"Build Process": {"children": {}}}}}));
    std::fs::write(tmp_path.join("build_process.md"), "# Build\n").unwrap();
    let path = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<String>>();
    assert!(doc_written(
        &dir,
        "Build Process",
        &path(&["parent", "Build Process"]),
        Some(&tree)
    )
    .expect("doc_written"));
    std::fs::create_dir(tmp_path.join("parent")).unwrap();
    std::fs::write(tmp_path.join("parent").join("child.md"), "# Child\n").unwrap();
    tree["parent"]["children"]["child"] = json!({"children": {}});
    assert!(
        doc_written(&dir, "child", &path(&["parent", "child"]), Some(&tree)).expect("doc_written")
    );
}

// ------------------------------------------------------------------ backends with fake agents

/// `run(prompt, deps)` of the tests: what the fake agent does with the prompt and the deps.
type RunFn = Arc<dyn Fn(&str, &mut CodeWikiDeps) -> Result<(), AnyError> + Send + Sync>;

/// The pydantic backend's fake `Agent`: `run` calls the test's `run` and answers "I'll write it".
struct FakePydanticAgent {
    run: RunFn,
}

impl DocAgent for FakePydanticAgent {
    fn run<'a>(
        &'a self,
        user_prompt: &'a str,
        deps: SharedDeps,
        _options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async move {
            (self.run)(user_prompt, &mut deps.borrow_mut())?;
            // SimpleNamespace(output="I'll write it", new_messages=lambda: [], all_messages=lambda: [])
            Ok(AgentRun {
                output: "I'll write it".to_string(),
                usage: None,
                new_messages: vec![],
                all_messages: vec![],
            })
        })
    }
}

/// The caw backend's fake `CawAgent`: keeps the deps of its first tool server.
struct FakeCawAgent {
    deps: Arc<Mutex<CodeWikiDeps>>,
    run: RunFn,
}

impl CawAgentLike for FakeCawAgent {
    fn completion(&self, prompt: &str) -> Result<CawRunResult, AnyError> {
        let mut deps = self.deps.lock().unwrap_or_else(|p| p.into_inner());
        (self.run)(prompt, &mut deps)?;
        Ok(CawRunResult {
            result: Some("I'll write it".to_string()),
            total_usage: None,
            model: None,
            num_turns: 1,
            total_tool_calls: 0,
        })
    }
}

/// What `_backend` leaves in place: the backend and the patch guard of its fake agent.
struct FakeBackendSetup {
    backend: Rc<dyn LLMBackend>,
    config: Config,
    _patch: codewiki::py::patch::PatchGuard,
}

fn _backend(
    tmp_path: &Path,
    kind: &str,
    run: RunFn,
    tweak: impl FnOnce(&mut Config),
) -> FakeBackendSetup {
    let mut config = Config::from_cli(
        &s(tmp_path),
        &s(tmp_path),
        "https://example.invalid",
        "test",
        "test",
        "test",
        FromCliOptions::default(),
    )
    .expect("from_cli");
    tweak(&mut config);
    let (backend, patch): (Rc<dyn LLMBackend>, _) = if kind == "pydantic" {
        let factory: AgentFactory = Arc::new(move |_spec: AgentSpec| -> Box<dyn DocAgent> {
            Box::new(FakePydanticAgent { run: run.clone() })
        });
        let patch = AGENT.set(factory);
        let backend = PydanticAIBackend::from_parts(
            &config,
            None,
            Some(String::new()),
            Some(UsageLedger::new()),
        );
        (Rc::new(backend), patch)
    } else {
        // pytest.importorskip("caw"): the caw facade is always part of the target.
        let factory: CawAgentFactory = Arc::new(
            move |args: CawAgentArgs| -> Result<Box<dyn CawAgentLike>, AnyError> {
                let deps = args.tool_servers[0].deps();
                Ok(Box::new(FakeCawAgent {
                    deps,
                    run: run.clone(),
                }))
            },
        );
        let patch = CAW_AGENT.set(factory);
        let backend = CawBackend::from_parts(
            Some(&config),
            "codex",
            Some("test"),
            &s(tmp_path),
            Some(UsageLedger::new()),
        );
        (Rc::new(backend), patch)
    };
    std::fs::write(tmp_path.join("module_tree.json"), "{}").unwrap();
    FakeBackendSetup {
        backend,
        config,
        _patch: patch,
    }
}

fn recorder() -> (Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    (calls.clone(), calls)
}

fn backend_failure_is_explicit_and_preserves_reserved_children(kind: &str, expected_calls: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let (calls, seen) = recorder();
    let run: RunFn = Arc::new(move |prompt: &str, deps: &mut CodeWikiDeps| {
        seen.lock().unwrap().push(prompt.to_string());
        deps.module_tree.with(|t| {
            t.insert(
                "reserved".to_string(),
                json!({"components": [], "children": {}}),
            );
        });
        Ok(())
    });
    let setup = _backend(tmp_path, kind, run, |_| {});
    let cwd = std::env::current_dir().unwrap();
    let result = block_on(setup.backend.run_module_agent(
        "repo",
        Arc::new(IndexMap::new()),
        vec![],
        vec![],
        &s(tmp_path),
    ));
    let err = match result {
        Ok(_) => panic!("expected DocumentationWriteError matching 'repo.md'"),
        Err(e) => e,
    };
    assert!(
        downcast::<DocumentationWriteError>(&err).is_some(),
        "not a DocumentationWriteError: {err}"
    );
    assert!(err.to_string().contains("repo.md"), "message: {err}");
    assert_eq!(calls.lock().unwrap().len(), expected_calls);
    let tree: Value =
        serde_json::from_str(&std::fs::read_to_string(tmp_path.join("module_tree.json")).unwrap())
            .unwrap();
    assert!(tree.get("reserved").is_some());
    assert_eq!(std::env::current_dir().unwrap(), cwd);
}

#[test]
fn test_backend_failure_is_explicit_and_preserves_reserved_children_pydantic() {
    let _serial = serial();
    backend_failure_is_explicit_and_preserves_reserved_children("pydantic", 3);
}

#[test]
fn test_backend_failure_is_explicit_and_preserves_reserved_children_caw() {
    let _serial = serial();
    backend_failure_is_explicit_and_preserves_reserved_children("caw", 1);
}

fn whole_repo_backend_skips_valid_overview_and_recovers_empty_one(
    kind: &str,
    original: &str,
    expected_calls: usize,
) {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let (calls, seen) = recorder();
    let repo_md: PathBuf = tmp_path.join("repo.md");
    let run: RunFn = Arc::new(move |prompt: &str, _deps: &mut CodeWikiDeps| {
        seen.lock().unwrap().push(prompt.to_string());
        std::fs::write(&repo_md, "# Repository\n\nComplete documentation.").unwrap();
        Ok(())
    });
    let setup = _backend(tmp_path, kind, run, |_| {});
    std::fs::write(tmp_path.join("overview.md"), original).unwrap();
    block_on(setup.backend.run_module_agent(
        "repo",
        Arc::new(IndexMap::new()),
        vec![],
        vec![],
        &s(tmp_path),
    ))
    .expect("run_module_agent");
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), expected_calls);
    assert_eq!(
        std::fs::read_to_string(tmp_path.join("overview.md")).unwrap(),
        original
    );
    if !calls.is_empty() {
        assert!(calls[0].contains("An existing root page is incomplete"));
    }
}

#[test]
fn test_whole_repo_backend_skips_valid_overview_and_recovers_empty_one_pydantic_existing() {
    let _serial = serial();
    whole_repo_backend_skips_valid_overview_and_recovers_empty_one("pydantic", "# Existing\n", 0);
}

#[test]
fn test_whole_repo_backend_skips_valid_overview_and_recovers_empty_one_pydantic_empty() {
    let _serial = serial();
    whole_repo_backend_skips_valid_overview_and_recovers_empty_one("pydantic", "", 1);
}

#[test]
fn test_whole_repo_backend_skips_valid_overview_and_recovers_empty_one_caw_existing() {
    let _serial = serial();
    whole_repo_backend_skips_valid_overview_and_recovers_empty_one("caw", "# Existing\n", 0);
}

#[test]
fn test_whole_repo_backend_skips_valid_overview_and_recovers_empty_one_caw_empty() {
    let _serial = serial();
    whole_repo_backend_skips_valid_overview_and_recovers_empty_one("caw", "", 1);
}

/// The sub-agent module's fake `Agent`: the source's FakeAgent has no `run` (it is never called).
struct NoRunAgent;

impl DocAgent for NoRunAgent {
    fn run<'a>(
        &'a self,
        _user_prompt: &'a str,
        _deps: SharedDeps,
        _options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async {
            Err(BuiltinError::AttributeError(
                "'FakeAgent' object has no attribute 'run'".to_string(),
            )
            .into())
        })
    }
}

#[test]
fn test_subagent_failure_restores_dependencies() {
    let _serial = serial();
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let mut node = Node::new("a.py::A", "A", "class", "a.py", "a.py");
    node.source_code = Some("class A: pass".to_string());
    let deps = _deps(tmp_path, None);
    let mut other = node.clone();
    other.id = "b.py::B".to_string();
    other.file_path = "b.py".to_string();
    other.relative_path = "b.py".to_string();
    {
        let mut d = deps.borrow_mut();
        let mut components = IndexMap::new();
        components.insert(node.id.clone(), node.clone());
        components.insert(other.id.clone(), other.clone());
        d.components = Arc::new(components);
        d.scope_component_ids = Some(vec![node.id.clone(), other.id.clone()]);
        // SimpleNamespace(agent_retries=1, request_limit=10, max_token_per_leaf_module=1, layout="flat",
        // min_token_per_module=1, max_token_per_module=36369)
        let mut config = bare_config(tmp_path);
        config.agent_retries = 1;
        config.request_limit = 10;
        config.max_token_per_leaf_module = 1;
        config.layout = "flat".to_string();
        config.min_token_per_module = 1;
        config.max_token_per_module = 36369;
        d.config = config;
    }
    let original_scope = deps.borrow().scope_component_ids.clone();

    let fake_agent: AgentFactory =
        Arc::new(|_spec: AgentSpec| -> Box<dyn DocAgent> { Box::new(NoRunAgent) });
    let _agent = gsm::AGENT.set(fake_agent);
    let no_models: FallbackModelsFn = Arc::new(|_config: &Config| Ok(None));
    let _models = gsm::CREATE_FALLBACK_MODELS.set(no_models);
    let fail: RunUntilDocWrittenFn = Arc::new(
        |_agent: &dyn DocAgent, _prompt: &str, _deps: SharedDeps, _options: RunUntilOptions| {
            Box::pin(async {
                Err(Box::new(DocumentationWriteError("missing child.md".to_string())) as AnyError)
            }) as LocalBoxFuture<'static, Result<(), AnyError>>
        },
    );
    let _run = gsm::RUN_UNTIL_DOC_WRITTEN.set(fail);

    let mut specs: IndexMap<String, Vec<String>> = IndexMap::new();
    specs.insert("child".to_string(), vec![node.id.clone()]);
    specs.insert("other".to_string(), vec![other.id.clone()]);
    let result = block_on(generate_sub_module_documentation(&deps, specs));
    let err = match result {
        Ok(out) => panic!("expected DocumentationWriteError, got Ok({out:?})"),
        Err(e) => e,
    };
    assert!(
        downcast::<DocumentationWriteError>(&err).is_some(),
        "not a DocumentationWriteError: {err}"
    );
    let d = deps.borrow();
    assert_eq!(d.current_module_name, "repo");
    assert_eq!(d.current_depth, 1);
    assert_eq!(d.path_to_current_module, Vec::<String>::new());
    // `deps.scope_component_ids is original_scope`: Rust has no object identity for a plain value
    // (the language has no place for it); the restored value must equal the original one.
    assert_eq!(d.scope_component_ids, original_scope);
    assert!(d.module_tree.snapshot().contains_key("child"));
}

fn whole_repo_generation_replaces_or_restores_incomplete_overview(kind: &str, fails: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path().to_path_buf();
    let original = "I'll start by reading the child files.\n\n/opt/child.md";
    let page = tmp_path.join("overview.md");

    let page_in_run = page.clone();
    let repo_md = tmp_path.join("repo.md");
    let run: RunFn = Arc::new(move |_prompt: &str, _deps: &mut CodeWikiDeps| {
        if fails {
            std::fs::write(&page_in_run, "partial edit").unwrap();
            return Err(BuiltinError::RuntimeError("agent failed".to_string()).into());
        }
        std::fs::write(&repo_md, "# Repository\n\nComplete documentation.").unwrap();
        Ok(())
    });
    let repo_path = s(&tmp_path.join("repo"));
    let docs_dir = s(&tmp_path);
    let setup = _backend(&tmp_path, kind, run, |c| {
        c.repo_path = repo_path;
        c.docs_dir = docs_dir;
    });
    std::fs::write(&page, original).unwrap();
    let gen = DocumentationGenerator::new(setup.config.clone(), None, Some(setup.backend.clone()))
        .expect("generator");
    let result = block_on(gen.generate_module_documentation(&IndexMap::new(), &[]));
    if fails {
        let err = match result {
            Ok(_) => panic!("expected RuntimeError matching 'agent failed'"),
            Err(e) => e,
        };
        assert_eq!(err.class_name(), "RuntimeError");
        assert!(err.to_string().contains("agent failed"), "message: {err}");
        assert_eq!(std::fs::read_to_string(&page).unwrap(), original);
    } else {
        result.expect("generate_module_documentation");
        assert_eq!(
            std::fs::read_to_string(&page).unwrap(),
            "# Repository\n\nComplete documentation."
        );
        assert!(!tmp_path.join("repo.md").exists());
    }
}

#[test]
fn test_whole_repo_generation_replaces_or_restores_incomplete_overview_pydantic_ok() {
    let _serial = serial();
    whole_repo_generation_replaces_or_restores_incomplete_overview("pydantic", false);
}

#[test]
fn test_whole_repo_generation_replaces_or_restores_incomplete_overview_pydantic_fails() {
    let _serial = serial();
    whole_repo_generation_replaces_or_restores_incomplete_overview("pydantic", true);
}

#[test]
fn test_whole_repo_generation_replaces_or_restores_incomplete_overview_caw_ok() {
    let _serial = serial();
    whole_repo_generation_replaces_or_restores_incomplete_overview("caw", false);
}

#[test]
fn test_whole_repo_generation_replaces_or_restores_incomplete_overview_caw_fails() {
    let _serial = serial();
    whole_repo_generation_replaces_or_restores_incomplete_overview("caw", true);
}
