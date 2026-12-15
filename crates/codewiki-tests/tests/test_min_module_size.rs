//! Port of `tests/test_min_module_size.py`: minimum sizes use full file scopes and are enforced before
//! agents run.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use codewiki::analysis::models::core::Node;
use codewiki::deps::click::testing::CliRunner;
use codewiki::docgen::cluster_modules::{
    cluster_modules, ensure_artifact_module, structural_fallback, ClusterArgs, ARTIFACT_MIN_SHARE,
};
use codewiki::docgen::config::{
    Config, FromCliOptions, DEFAULT_MAX_TOKEN_PER_LEAF_MODULE, DEFAULT_MIN_TOKEN_PER_MODULE,
};
use codewiki::docgen::module_scope::{
    can_split_module, coalesce_small_modules, component_files, get_module_token_count,
    prepare_sized_submodule_partition, validate_module_file_coverage,
};
use codewiki::docgen::utils::count_tokens;
use codewiki::interface::cli::commands::config::{config_set, config_show};
use codewiki::interface::cli::commands::generate::generate_command;
use codewiki::interface::cli::config_manager as cm;
use codewiki::interface::cli::models::config::Configuration;
use codewiki::interface::cli::utils::errors::CodeWikiError;
use codewiki::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree, SharedDeps};
use codewiki::llm::agent_tools::doc_guard::{
    AgentRun, AgentRunOptions, AgentSpec, DocAgent, RunUntilOptions,
};
use codewiki::llm::agent_tools::generate_sub_module_documentations as module;
use codewiki::llm::backend::LocalBoxFuture;
use codewiki::llm::caw_toolkit::{CawToolKit, ModuleAgentRunner};
use codewiki::py::exceptions::{downcast, AnyError, BuiltinError};
use codewiki::py::patch::PatchGuard;

// ---------------------------------------------------------------------------------------------------
// Helpers of the source file
// ---------------------------------------------------------------------------------------------------

/// `node(path, tokens)`: one `function` entry point whose source is `tokens` tokens long.
fn node(path: &str, tokens: usize) -> Node {
    let source = " x".repeat(tokens);
    assert_eq!(count_tokens(&source).expect("count_tokens"), tokens);
    let cid = format!("{path}::entry");
    let mut n = Node::new(cid, "entry", "function", path, path);
    n.source_code = Some(source);
    n
}

/// `graph(**sizes)`: id -> node, in the order of `sizes`.
fn graph(sizes: &[(&str, usize)]) -> IndexMap<String, Node> {
    sizes
        .iter()
        .map(|(path, tokens)| {
            let n = node(path, *tokens);
            (n.id.clone(), n)
        })
        .collect()
}

/// `config(tmp_path, **overrides)`: `Config.from_cli` with the test's fixed settings.
fn try_config(tmp: &Path, options: FromCliOptions) -> Result<Config, AnyError> {
    let dir = tmp.to_string_lossy().to_string();
    Config::from_cli(
        &dir,
        &dir,
        "http://localhost",
        "test",
        "test",
        "test",
        options,
    )
}

fn config(tmp: &Path, options: FromCliOptions) -> Config {
    try_config(tmp, options).expect("Config.from_cli")
}

/// `partition(components)`: one module per component, named after its file.
fn partition<'a>(components: impl IntoIterator<Item = &'a String>) -> Map<String, Value> {
    components
        .into_iter()
        .map(|cid| {
            let name = cid.split("::").next().unwrap_or_default().to_string();
            (name, json!({"components": [cid], "children": {}}))
        })
        .collect()
}

/// Python's `repr()` of the plain JSON the tests hand the model (dicts, lists and texts only).
fn py_repr(value: &Value) -> String {
    match value {
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(&Value::String(k.clone())), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
    }
}

fn grouped_answer(components: &IndexMap<String, Node>) -> String {
    format!(
        "<GROUPED_COMPONENTS>{}</GROUPED_COMPONENTS>",
        py_repr(&Value::Object(partition(components.keys())))
    )
}

fn ids_of(components: &IndexMap<String, Node>) -> Vec<String> {
    components.keys().cloned().collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// `v["components"]` of a tree entry, as the ids `component_files` takes.
fn components_of(info: &Value) -> Vec<String> {
    info["components"]
        .as_array()
        .expect("components is a list")
        .iter()
        .map(|v| v.as_str().expect("component id is a str").to_string())
        .collect()
}

fn tmp_dir() -> tempfile::TempDir {
    tempfile::TempDir::new().expect("temp dir")
}

/// `pytest.raises(ValueError, match="positive integer")` on an AnyError.
fn assert_value_error_matching(result: Result<Config, AnyError>, needle: &str) {
    match result {
        Ok(_) => panic!("expected ValueError matching {needle:?}, got Ok"),
        Err(e) => match downcast::<BuiltinError>(&e) {
            Some(BuiltinError::ValueError(message)) => {
                assert!(
                    message.contains(needle),
                    "ValueError {message:?} does not match {needle:?}"
                )
            }
            _ => panic!(
                "expected ValueError matching {needle:?}, got {}: {}",
                e.class_name(),
                e
            ),
        },
    }
}

// ---------------------------------------------------------------------------------------------------
// test_shared_gate_respects_minimum_leaf_budget_and_depth (parametrized)
// ---------------------------------------------------------------------------------------------------

fn shared_gate_respects_minimum_leaf_budget_and_depth(tokens: usize, depth: i64, expected: bool) {
    let tmp = tmp_dir();
    let components = graph(&[("a.py", tokens / 2), ("b.py", tokens - tokens / 2)]);
    let cfg = config(
        tmp.path(),
        FromCliOptions {
            max_depth: 3,
            max_token_per_leaf_module: 2000,
            ..FromCliOptions::default()
        },
    );
    assert_eq!(
        can_split_module(&components, &ids_of(&components), &cfg, depth, None).unwrap(),
        expected
    );
    let one_file: IndexMap<String, Node> = components
        .iter()
        .map(|(cid, n)| {
            let mut copy = n.clone();
            copy.relative_path = "one.py".to_string();
            (cid.clone(), copy)
        })
        .collect();
    assert!(!can_split_module(&one_file, &ids_of(&one_file), &cfg, depth, None).unwrap());
}

#[test]
fn test_shared_gate_respects_minimum_leaf_budget_and_depth_1999_1_false() {
    shared_gate_respects_minimum_leaf_budget_and_depth(1999, 1, false);
}

#[test]
fn test_shared_gate_respects_minimum_leaf_budget_and_depth_2000_1_true() {
    shared_gate_respects_minimum_leaf_budget_and_depth(2000, 1, true);
}

#[test]
fn test_shared_gate_respects_minimum_leaf_budget_and_depth_3999_2_false() {
    shared_gate_respects_minimum_leaf_budget_and_depth(3999, 2, false);
}

#[test]
fn test_shared_gate_respects_minimum_leaf_budget_and_depth_4000_2_true() {
    shared_gate_respects_minimum_leaf_budget_and_depth(4000, 2, true);
}

#[test]
fn test_shared_gate_respects_minimum_leaf_budget_and_depth_12000_3_false() {
    shared_gate_respects_minimum_leaf_budget_and_depth(12000, 3, false);
}

// ---------------------------------------------------------------------------------------------------
// test_size_includes_unlisted_methods_in_owned_files (parametrized)
// ---------------------------------------------------------------------------------------------------

fn size_includes_unlisted_methods_in_owned_files(extension: &str) {
    let tmp = tmp_dir();
    let a = format!("a.{extension}");
    let b = format!("b.{extension}");
    let mut components = graph(&[(&a, 10), (&b, 1000)]);
    let entry_ids = ids_of(&components);
    let mut method = node(&a, 990);
    method.id = format!("a.{extension}::method");
    components.insert(method.id.clone(), method);
    let cfg = config(
        tmp.path(),
        FromCliOptions {
            max_token_per_leaf_module: 1,
            ..FromCliOptions::default()
        },
    );
    assert!(can_split_module(&components, &entry_ids, &cfg, 1, None).unwrap());
    let mut specs: IndexMap<String, Vec<String>> = IndexMap::new();
    specs.insert("a".to_string(), vec![entry_ids[0].clone()]);
    specs.insert("b".to_string(), vec![entry_ids[1].clone()]);
    let (specs, rejected) =
        prepare_sized_submodule_partition(&specs, &entry_ids, &components, &Map::new(), 1000, None)
            .unwrap();
    let names: BTreeSet<&str> = specs.keys().map(String::as_str).collect();
    assert!(
        names == BTreeSet::from(["a", "b"]) && rejected.is_empty(),
        "specs={specs:?} rejected={rejected:?}"
    );
}

#[test]
fn test_size_includes_unlisted_methods_in_owned_files_c() {
    size_includes_unlisted_methods_in_owned_files("c");
}

#[test]
fn test_size_includes_unlisted_methods_in_owned_files_cpp() {
    size_includes_unlisted_methods_in_owned_files("cpp");
}

#[test]
fn test_size_includes_unlisted_methods_in_owned_files_cs() {
    size_includes_unlisted_methods_in_owned_files("cs");
}

#[test]
fn test_size_includes_unlisted_methods_in_owned_files_go() {
    size_includes_unlisted_methods_in_owned_files("go");
}

#[test]
fn test_size_includes_unlisted_methods_in_owned_files_py() {
    size_includes_unlisted_methods_in_owned_files("py");
}

#[test]
fn test_size_includes_unlisted_methods_in_owned_files_ts() {
    size_includes_unlisted_methods_in_owned_files("ts");
}

// ---------------------------------------------------------------------------------------------------
// test_coalesce_boundary_preserves_all_files_and_input (parametrized)
// ---------------------------------------------------------------------------------------------------

fn coalesce_boundary_preserves_all_files_and_input(small: usize, expected_count: usize) {
    let components = graph(&[("src/a.c", small), ("src/b.c", 1000), ("other/c.c", 1000)]);
    let original = partition(components.keys());
    let before = original.clone();
    let (tree, rejected) =
        coalesce_small_modules(original.clone(), &components, 1000, None).unwrap();
    assert_eq!(tree.len(), expected_count);
    // The function takes its own copy of the tree (ownership), so the caller's tree cannot change; kept
    // as the source's check.
    assert_eq!(original, before);
    assert!(tree.values().all(|v| {
        let files = component_files(&components_of(v), &components);
        get_module_token_count(&components, Some(&files)).unwrap() >= 1000
    }));
    validate_module_file_coverage(&tree, &components, None).unwrap();
    if small == 999 {
        assert!(
            rejected["src/a.c"].contains("999 code tokens below minimum 1000"),
            "{:?}",
            rejected["src/a.c"]
        );
        assert!(
            rejected["src/a.c"].contains("src/b.c"),
            "{:?}",
            rejected["src/a.c"]
        );
    }
    let reversed: Map<String, Value> = original
        .iter()
        .rev()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let (reverse, _) = coalesce_small_modules(reversed, &components, 1000, None).unwrap();
    // Python's dict equality ignores key order; serde_json's Map (an IndexMap) compares the same way.
    assert_eq!(reverse, tree);
}

#[test]
fn test_coalesce_boundary_preserves_all_files_and_input_999_2() {
    coalesce_boundary_preserves_all_files_and_input(999, 2);
}

#[test]
fn test_coalesce_boundary_preserves_all_files_and_input_1000_3() {
    coalesce_boundary_preserves_all_files_and_input(1000, 3);
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn test_coalesce_prefers_fitting_sibling_and_reports_final_destination() {
    let components = graph(&[
        ("src/tiny.c", 100),
        ("src/huge.c", 4000),
        ("other/room.c", 1000),
    ]);
    let (tree, rejected) =
        coalesce_small_modules(partition(components.keys()), &components, 1000, Some(4000))
            .unwrap();
    assert!(
        rejected["src/tiny.c"].contains("other/room.c"),
        "{:?}",
        rejected["src/tiny.c"]
    );
    validate_module_file_coverage(&tree, &components, None).unwrap();
    let smalls = graph(&[("a.c", 100), ("b.c", 200), ("c.c", 800)]);
    let (tree, rejected) =
        coalesce_small_modules(partition(smalls.keys()), &smalls, 1000, None).unwrap();
    let names: BTreeSet<&str> = tree.keys().map(String::as_str).collect();
    assert_eq!(names, BTreeSet::from(["c.c"]));
    assert!(
        rejected
            .values()
            .all(|reason| reason.contains("merged into 'c.c'")),
        "{rejected:?}"
    );
}

// ---------------------------------------------------------------------------------------------------
// test_scanner_header_does_not_create_an_identical_child (parametrized)
// ---------------------------------------------------------------------------------------------------

fn scanner_header_does_not_create_an_identical_child(mode: &str) {
    let tmp = tmp_dir();
    let components = graph(&[("src/scanners.c", 70645), ("src/scanners.h", 879)]);
    let cfg = config(tmp.path(), FromCliOptions::default());
    let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let answer = grouped_answer(&components);
    let complete = |prompt: &str| {
        calls.borrow_mut().push(prompt.to_string());
        Ok(if mode == "llm" {
            Some(answer.clone())
        } else {
            None
        })
    };
    let tree = cluster_modules(
        &ids_of(&components),
        &components,
        &cfg,
        ClusterArgs {
            completer: Some(&complete),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert!(
        tree.is_empty() && calls.borrow().len() == 1,
        "tree={tree:?} calls={}",
        calls.borrow().len()
    );
    let fallback = structural_fallback(
        &ids_of(&components),
        &components,
        cfg.max_token_per_module,
        DEFAULT_MIN_TOKEN_PER_MODULE,
    )
    .unwrap();
    assert_eq!(fallback, Map::new());
    let (packed, _) =
        coalesce_small_modules(partition(components.keys()), &components, 1000, None).unwrap();
    assert_eq!(packed.len(), 1);
    validate_module_file_coverage(&packed, &components, None).unwrap();
}

#[test]
fn test_scanner_header_does_not_create_an_identical_child_llm() {
    scanner_header_does_not_create_an_identical_child("llm");
}

#[test]
fn test_scanner_header_does_not_create_an_identical_child_fallback() {
    scanner_header_does_not_create_an_identical_child("fallback");
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn test_clustering_coalesces_before_recursion_and_restores_coverage() {
    let tmp = tmp_dir();
    let components = graph(&[("src/a.c", 999), ("src/b.c", 2000), ("other/c.c", 2000)]);
    let cfg = config(
        tmp.path(),
        FromCliOptions {
            max_token_per_module: 4000,
            ..FromCliOptions::default()
        },
    );
    let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let answer = grouped_answer(&components);
    let complete = |prompt: &str| {
        calls.borrow_mut().push(prompt.to_string());
        Ok(Some(answer.clone()))
    };
    let tree = cluster_modules(
        &ids_of(&components),
        &components,
        &cfg,
        ClusterArgs {
            completer: Some(&complete),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert!(
        tree.len() == 2 && calls.borrow().len() == 1,
        "tree={tree:?} calls={}",
        calls.borrow().len()
    );
    assert!(
        tree.values().all(|v| match v.get("children") {
            // `v["children"]`: a missing key is a KeyError in the source.
            None => false,
            Some(Value::Null) => true,
            Some(Value::Object(m)) => m.is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            Some(_) => false,
        }),
        "{tree:?}"
    );
    validate_module_file_coverage(&tree, &components, None).unwrap();
}

#[test]
fn test_all_small_clusters_can_combine_into_two_viable_modules() {
    let tmp = tmp_dir();
    let paths: Vec<String> = (0..4).map(|i| format!("src/{i}.c")).collect();
    let sizes: Vec<(&str, usize)> = paths.iter().map(|p| (p.as_str(), 500)).collect();
    let components = graph(&sizes);
    let cfg = config(
        tmp.path(),
        FromCliOptions {
            max_token_per_module: 1000,
            ..FromCliOptions::default()
        },
    );
    let answer = grouped_answer(&components);
    let complete = |_prompt: &str| Ok(Some(answer.clone()));
    let tree = cluster_modules(
        &ids_of(&components),
        &components,
        &cfg,
        ClusterArgs {
            completer: Some(&complete),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert_eq!(tree.len(), 2, "{tree:?}");
    validate_module_file_coverage(&tree, &components, None).unwrap();
}

#[test]
fn test_parent_too_small_for_two_children_skips_clustering() {
    let tmp = tmp_dir();
    let components = graph(&[("a.c", 700), ("b.c", 700)]);
    let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let complete = |prompt: &str| {
        calls.borrow_mut().push(prompt.to_string());
        Ok(None)
    };
    let cfg = config(
        tmp.path(),
        FromCliOptions {
            max_token_per_module: 1000,
            ..FromCliOptions::default()
        },
    );
    let tree = cluster_modules(
        &ids_of(&components),
        &components,
        &cfg,
        ClusterArgs {
            completer: Some(&complete),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert_eq!(tree, Map::new());
    assert!(calls.borrow().is_empty());
}

// ---------------------------------------------------------------------------------------------------
// The `delegate` fixture (params "pydantic", "caw") and `deps_for`
// ---------------------------------------------------------------------------------------------------

type Runs = Arc<Mutex<Vec<(String, Vec<String>)>>>;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Pydantic,
    Caw,
}

/// `FakeAgent`: built by the tool, never run (the fake `run_until_doc_written` does the work).
struct FakeAgent;

impl DocAgent for FakeAgent {
    fn run<'a>(
        &'a self,
        _user_prompt: &'a str,
        _deps: SharedDeps,
        _options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async {
            Err(BuiltinError::RuntimeError("FakeAgent.run is not used".to_string()).into())
        })
    }
}

/// The caw path's `Backend`: records the run and writes `<tmp_path>/<module_name>.md`.
struct Backend {
    runs: Runs,
    tmp_path: PathBuf,
}

impl ModuleAgentRunner for Backend {
    fn run_module_agent_sync(
        &self,
        module_name: &str,
        _components: Arc<IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        _module_path: Vec<String>,
        _working_dir: &str,
        _start_depth: i64,
        _module_tree: Option<ModuleTree>,
    ) -> Result<Map<String, Value>, AnyError> {
        self.runs
            .lock()
            .unwrap()
            .push((module_name.to_string(), core_component_ids));
        std::fs::write(
            self.tmp_path.join(format!("{module_name}.md")),
            "# Module\n\nDocumentation.",
        )
        .expect("write module doc");
        Ok(Map::new())
    }
}

/// `delegate`: `(call, runs)`; the patches hold until it is dropped.
struct Delegate {
    kind: Kind,
    runs: Runs,
    tmp_path: PathBuf,
    _guards: Vec<PatchGuard>,
}

fn delegate(kind: Kind, tmp_path: &Path) -> Delegate {
    let runs: Runs = Arc::new(Mutex::new(Vec::new()));
    let mut guards = Vec::new();
    if kind == Kind::Pydantic {
        let factory: codewiki::llm::agent_tools::doc_guard::AgentFactory =
            Arc::new(|_spec: AgentSpec| Box::new(FakeAgent) as Box<dyn DocAgent>);
        guards.push(module::AGENT.set(factory));
        let fallback: module::FallbackModelsFn = Arc::new(|_c: &Config| Ok(None));
        guards.push(module::CREATE_FALLBACK_MODELS.set(fallback));
        let recorded = runs.clone();
        let write: module::RunUntilDocWrittenFn = Arc::new(
            move |_agent: &dyn DocAgent,
                  _prompt: &str,
                  deps: SharedDeps,
                  _options: RunUntilOptions| {
                let result: Result<(), AnyError> = (|| {
                    let d = deps.borrow();
                    let ids = d.module_component_ids()?;
                    recorded
                        .lock()
                        .unwrap()
                        .push((d.current_module_name.clone(), ids));
                    std::fs::write(
                        Path::new(&d.absolute_docs_path)
                            .join(format!("{}.md", d.current_module_name)),
                        "# Module\n\nDocumentation.",
                    )
                    .expect("write module doc");
                    Ok(())
                })();
                Box::pin(async move { result }) as LocalBoxFuture<'static, Result<(), AnyError>>
            },
        );
        guards.push(module::RUN_UNTIL_DOC_WRITTEN.set(write));
    }
    Delegate {
        kind,
        runs,
        tmp_path: tmp_path.to_path_buf(),
        _guards: guards,
    }
}

impl Delegate {
    /// `call(deps, specs)`: the report, and the deps as the call left them.
    fn call(
        &self,
        deps: CodeWikiDeps,
        specs: IndexMap<String, Vec<String>>,
    ) -> (String, CodeWikiDeps) {
        match self.kind {
            Kind::Pydantic => {
                let shared: SharedDeps = Rc::new(RefCell::new(deps));
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                let report = runtime
                    .block_on(module::generate_sub_module_documentation(&shared, specs))
                    .unwrap_or_else(|e| {
                        panic!(
                            "generate_sub_module_documentation: {}: {}",
                            e.class_name(),
                            e
                        )
                    });
                let deps = shared.borrow().clone();
                (report, deps)
            }
            Kind::Caw => {
                let backend = Backend {
                    runs: self.runs.clone(),
                    tmp_path: self.tmp_path.clone(),
                };
                let kit = CawToolKit::new(deps, Some(Arc::new(backend)), true);
                let report = kit
                    .run_sub_modules(specs)
                    .unwrap_or_else(|e| panic!("_run_sub_modules: {}: {}", e.class_name(), e));
                let deps = kit.deps().lock().unwrap().clone();
                (report, deps)
            }
        }
    }

    fn runs(&self) -> Vec<(String, Vec<String>)> {
        self.runs.lock().unwrap().clone()
    }
}

fn deps_for(tmp_path: &Path, components: IndexMap<String, Node>) -> CodeWikiDeps {
    let dir = tmp_path.to_string_lossy().to_string();
    CodeWikiDeps {
        absolute_docs_path: dir.clone(),
        absolute_repo_path: dir,
        registry: Map::new(),
        components: Arc::new(components),
        path_to_current_module: Vec::new(),
        current_module_name: "repo".to_string(),
        module_tree: ModuleTree::new(Map::new()),
        max_depth: 3,
        current_depth: 1,
        config: config(
            tmp_path,
            FromCliOptions {
                max_depth: 3,
                max_token_per_leaf_module: 4000,
                ..FromCliOptions::default()
            },
        ),
        custom_instructions: Some(String::new()),
        allowed_write_paths: None,
        scope_component_ids: None,
    }
}

fn specs_of(items: &[(&str, Vec<String>)]) -> IndexMap<String, Vec<String>> {
    items
        .iter()
        .map(|(name, ids)| (name.to_string(), ids.clone()))
        .collect()
}

fn dir_entries(path: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(path)
        .expect("read_dir")
        .map(|e| e.expect("entry").path())
        .collect()
}

// ---------------------------------------------------------------------------------------------------
// test_tools_reject_without_mutating_or_running_agents (delegate x kind)
// ---------------------------------------------------------------------------------------------------

fn tools_reject_without_mutating_or_running_agents(which: Kind, kind: &str) {
    let tmp = tmp_dir();
    let tmp_path = tmp.path();
    let components = graph(&[("a.c", 5000), ("b.c", 100)]);
    let mut deps = deps_for(tmp_path, components.clone());
    let ids = ids_of(&components);
    let mut specs = if kind == "all" {
        specs_of(&[("all", ids.clone())])
    } else {
        specs_of(&[("large", ids[..1].to_vec()), ("tiny", ids[1..].to_vec())])
    };
    if kind == "single_file" {
        let mut only: IndexMap<String, Node> = IndexMap::new();
        only.insert(ids[0].clone(), components[&ids[0]].clone());
        deps.components = Arc::new(only);
        specs = specs_of(&[("one", ids[..1].to_vec())]);
    } else if kind == "small_parent" {
        deps.components = Arc::new(graph(&[("a.c", 240), ("b.c", 66)]));
    } else if kind == "depth" {
        deps.current_depth = deps.max_depth;
    }
    let before = deps.module_tree.snapshot();
    let call = delegate(which, tmp_path);
    let (report, deps) = call.call(deps, specs);
    assert!(
        deps.module_tree.snapshot() == before && call.runs().is_empty(),
        "runs={:?}",
        call.runs()
    );
    assert_eq!(dir_entries(tmp_path), Vec::<PathBuf>::new());
    assert!(
        report.contains("Skipped") && report.contains("directly"),
        "{report}"
    );
    assert!(
        deps.current_module_name == "repo" && deps.path_to_current_module.is_empty(),
        "{} {:?}",
        deps.current_module_name,
        deps.path_to_current_module
    );
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_pydantic_all() {
    tools_reject_without_mutating_or_running_agents(Kind::Pydantic, "all");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_pydantic_almost() {
    tools_reject_without_mutating_or_running_agents(Kind::Pydantic, "almost");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_pydantic_single_file() {
    tools_reject_without_mutating_or_running_agents(Kind::Pydantic, "single_file");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_pydantic_small_parent() {
    tools_reject_without_mutating_or_running_agents(Kind::Pydantic, "small_parent");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_pydantic_depth() {
    tools_reject_without_mutating_or_running_agents(Kind::Pydantic, "depth");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_caw_all() {
    tools_reject_without_mutating_or_running_agents(Kind::Caw, "all");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_caw_almost() {
    tools_reject_without_mutating_or_running_agents(Kind::Caw, "almost");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_caw_single_file() {
    tools_reject_without_mutating_or_running_agents(Kind::Caw, "single_file");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_caw_small_parent() {
    tools_reject_without_mutating_or_running_agents(Kind::Caw, "small_parent");
}

#[test]
fn test_tools_reject_without_mutating_or_running_agents_caw_depth() {
    tools_reject_without_mutating_or_running_agents(Kind::Caw, "depth");
}

// ---------------------------------------------------------------------------------------------------
// test_tools_merge_tiny_child_into_nearby_sibling_and_restore_scope (delegate)
// ---------------------------------------------------------------------------------------------------

fn tools_merge_tiny_child_into_nearby_sibling_and_restore_scope(which: Kind) {
    let tmp = tmp_dir();
    let tmp_path = tmp.path();
    let components = graph(&[
        ("src/tiny.c", 999),
        ("src/near.c", 2000),
        ("other/far.c", 2000),
    ]);
    let deps = deps_for(tmp_path, components.clone());
    let call = delegate(which, tmp_path);
    let (report, deps) = call.call(
        deps,
        specs_of(&[
            ("tiny", strings(&["src/tiny.c::entry"])),
            ("near", strings(&["src/near.c::entry"])),
            ("far", strings(&["other/far.c::entry"])),
        ]),
    );
    let names: BTreeSet<String> = call.runs().into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        names,
        BTreeSet::from(["near".to_string(), "far".to_string()])
    );
    assert!(!tmp_path.join("tiny.md").exists());
    assert!(
        report.contains("999 code tokens below minimum 1000")
            && report.contains("merged into 'near'"),
        "{report}"
    );
    assert!(!report.contains("link the existing pages"), "{report}");
    assert!(
        deps.current_depth == 1 && deps.scope_component_ids.is_none(),
        "{} {:?}",
        deps.current_depth,
        deps.scope_component_ids
    );
    validate_module_file_coverage(&deps.module_tree.snapshot(), &components, None).unwrap();
    let (again, _) = call.call(deps, specs_of(&[("tiny", ids_of(&components))]));
    assert!(
        call.runs().len() == 2 && again.contains("no unassigned files"),
        "runs={:?} again={again}",
        call.runs()
    );
}

#[test]
fn test_tools_merge_tiny_child_into_nearby_sibling_and_restore_scope_pydantic() {
    tools_merge_tiny_child_into_nearby_sibling_and_restore_scope(Kind::Pydantic);
}

#[test]
fn test_tools_merge_tiny_child_into_nearby_sibling_and_restore_scope_caw() {
    tools_merge_tiny_child_into_nearby_sibling_and_restore_scope(Kind::Caw);
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn test_small_artifact_bundle_merges_into_leaf_and_updates_ancestors() {
    let mut components = graph(&[("src/core.c", 2000), ("ci/task.yml", 50)]);
    let artifact_id = "ci/task.yml::entry".to_string();
    {
        let artifact = components.get_mut(&artifact_id).expect("artifact");
        artifact.component_type = "artifact".to_string();
        artifact.artifact_class = Some("ci".to_string());
    }
    let tree = json!({
        "Core": {
            "components": ["src/core.c::entry"],
            "children": {"Implementation": {"components": ["src/core.c::entry"], "children": {}}},
        }
    });
    let Value::Object(tree) = tree else {
        unreachable!()
    };
    let result = ensure_artifact_module(
        tree,
        &ids_of(&components),
        &components,
        ARTIFACT_MIN_SHARE,
        DEFAULT_MIN_TOKEN_PER_MODULE as usize,
    )
    .unwrap();
    let names: BTreeSet<&str> = result.keys().map(String::as_str).collect();
    assert_eq!(names, BTreeSet::from(["Core"]));
    assert!(
        components_of(&result["Core"]).contains(&artifact_id),
        "{result:?}"
    );
    assert!(
        components_of(&result["Core"]["children"]["Implementation"]).contains(&artifact_id),
        "{result:?}"
    );
    validate_module_file_coverage(&result, &components, None).unwrap();
}

// ---------------------------------------------------------------------------------------------------
// test_invalid_minimum_is_rejected_by_config (parametrized: 0, -1, True, 1.5, "1000")
// ---------------------------------------------------------------------------------------------------

/// `Configuration.from_dict({"min_token_per_module": value})` raises ConfigurationError "positive integer".
fn assert_configuration_rejects(value: Value) {
    let mut data = Map::new();
    data.insert("min_token_per_module".to_string(), value.clone());
    match Configuration::from_dict(&data) {
        Ok(_) => panic!("Configuration.from_dict accepted min_token_per_module={value}"),
        Err(CodeWikiError::Configuration(message)) => {
            assert!(
                message.contains("positive integer"),
                "ConfigurationError {message:?}"
            )
        }
        Err(other) => panic!("expected ConfigurationError, got {other:?}"),
    }
}

/// `config(tmp_path, min_token_per_module=value)` raises ValueError "positive integer".
fn assert_config_rejects(value: i64) {
    let tmp = tmp_dir();
    assert_value_error_matching(
        try_config(
            tmp.path(),
            FromCliOptions {
                min_token_per_module: value,
                ..FromCliOptions::default()
            },
        ),
        "positive integer",
    );
}

#[test]
fn test_invalid_minimum_is_rejected_by_config_0() {
    assert_config_rejects(0);
    assert_configuration_rejects(json!(0));
}

#[test]
fn test_invalid_minimum_is_rejected_by_config_minus_1() {
    assert_config_rejects(-1);
    assert_configuration_rejects(json!(-1));
}

// For True, 1.5 and "1000" the `Config.from_cli` half of the case cannot be written: its
// `min_token_per_module` is an `i64`, so the target's types refuse a bool, a float or a text before
// the call. `Configuration.from_dict` reads untyped JSON and is checked as the source checks it.
#[test]
fn test_invalid_minimum_is_rejected_by_config_true() {
    assert_configuration_rejects(json!(true));
}

#[test]
fn test_invalid_minimum_is_rejected_by_config_1_5() {
    assert_configuration_rejects(json!(1.5));
}

#[test]
fn test_invalid_minimum_is_rejected_by_config_str_1000() {
    assert_configuration_rejects(json!("1000"));
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn test_default_and_custom_minimum_reach_backend() {
    let tmp = tmp_dir();
    let tmp_str = tmp.path().to_string_lossy().to_string();
    for (data, expected) in [
        (json!({}), 1000i64),
        (json!({"min_token_per_module": 2000}), 2000),
    ] {
        let Value::Object(data) = data else {
            unreachable!()
        };
        let cfg = Configuration::from_dict(&data).expect("from_dict");
        assert_eq!(cfg.min_token_per_module, expected);
        let round_trip = Configuration::from_dict(&cfg.to_dict()).expect("from_dict(to_dict())");
        assert_eq!(
            round_trip
                .to_backend_config(".", &tmp_str, "test", None)
                .unwrap_or_else(|e| panic!("to_backend_config: {e}"))
                .min_token_per_module,
            expected
        );
    }
}

#[test]
fn test_cli_persists_and_shows_minimum() {
    let tmp = tmp_dir();
    let tmp_path = tmp.path();
    // Not in the source: the real home is never read or written by a test (the source leaves
    // CREDENTIALS_FILE under the real home); a fake HOME keeps it in a temp folder.
    let home = tmp_dir();
    let _env = codewiki::py::env::isolate();
    codewiki::py::env::set("HOME", &home.path().to_string_lossy());
    let _dir = cm::CONFIG_DIR.set(tmp_path.to_path_buf());
    let _file = cm::CONFIG_FILE.set(tmp_path.join("config.json"));
    codewiki::py::env::set("CODEWIKI_NO_KEYRING", "1");
    let runner = CliRunner::new();
    let result = runner.invoke(&config_set(), &["--min-token-per-module", "2000"]);
    assert_eq!(result.exit_code, 0, "{}", result.output);
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(tmp_path.join("config.json")).expect("config.json"),
    )
    .expect("json");
    assert_eq!(saved["min_token_per_module"], json!(2000));
    assert!(runner.invoke(&config_show(), &[]).output.contains("2000"));
    for command in [config_set(), generate_command()] {
        let result = runner.invoke(&command, &["--min-token-per-module", "0"]);
        assert!(
            result.exit_code != 0 && result.output.contains('0'),
            "{} {}",
            result.exit_code,
            result.output
        );
        assert!(runner
            .invoke(&command, &["--help"])
            .output
            .contains("--min-token-per-module"));
    }
}

#[test]
fn test_artifact_entry_points_follow_their_existing_file_owner() {
    let mut components = graph(&[("src/core.c", 2000), ("src/other.c", 2000)]);
    let mut artifact = node("src/core.c", 50);
    artifact.id = "src/core.c::artifact".to_string();
    artifact.component_type = "artifact".to_string();
    artifact.artifact_class = Some("config".to_string());
    let artifact_id = artifact.id.clone();
    components.insert(artifact.id.clone(), artifact);
    let Value::Object(tree) = json!({
        "Core": {"components": ["src/core.c::entry"], "children": {}},
        "Other": {"components": ["src/other.c::entry"], "children": {}},
    }) else {
        unreachable!()
    };
    let result = ensure_artifact_module(
        tree,
        &ids_of(&components),
        &components,
        ARTIFACT_MIN_SHARE,
        DEFAULT_MIN_TOKEN_PER_MODULE as usize,
    )
    .unwrap();
    let names: BTreeSet<&str> = result.keys().map(String::as_str).collect();
    assert_eq!(names, BTreeSet::from(["Core", "Other"]));
    assert!(
        components_of(&result["Core"]).contains(&artifact_id),
        "{result:?}"
    );
    validate_module_file_coverage(&result, &components, None).unwrap();
}

// ---------------------------------------------------------------------------------------------------
// test_default_delegation_gate_is_eight_thousand (parametrized)
// ---------------------------------------------------------------------------------------------------

fn default_delegation_gate_is_eight_thousand(tokens: usize, depth: i64, expected: bool) {
    let tmp = tmp_dir();
    let tmp_str = tmp.path().to_string_lossy().to_string();
    let cfg = config(
        tmp.path(),
        FromCliOptions {
            max_depth: 3,
            ..FromCliOptions::default()
        },
    );
    let cli_cfg = Configuration::from_dict(&Map::new()).expect("from_dict");
    assert_eq!(
        cfg.max_token_per_leaf_module,
        cli_cfg.max_token_per_leaf_module
    );
    assert_eq!(
        cli_cfg.max_token_per_leaf_module,
        DEFAULT_MAX_TOKEN_PER_LEAF_MODULE
    );
    assert_eq!(DEFAULT_MAX_TOKEN_PER_LEAF_MODULE, 8000);
    assert_eq!(
        cli_cfg
            .to_backend_config(".", &tmp_str, "test", None)
            .unwrap_or_else(|e| panic!("to_backend_config: {e}"))
            .max_token_per_leaf_module,
        8000
    );
    let components = graph(&[("a.py", tokens / 2), ("b.py", tokens - tokens / 2)]);
    assert_eq!(
        can_split_module(&components, &ids_of(&components), &cfg, depth, None).unwrap(),
        expected
    );
    // Existing explicit settings continue to override the new default.
    let mut data = Map::new();
    data.insert("max_token_per_leaf_module".to_string(), json!(4000));
    assert_eq!(
        Configuration::from_dict(&data)
            .expect("from_dict")
            .max_token_per_leaf_module,
        4000
    );
}

#[test]
fn test_default_delegation_gate_is_eight_thousand_7999_1_false() {
    default_delegation_gate_is_eight_thousand(7999, 1, false);
}

#[test]
fn test_default_delegation_gate_is_eight_thousand_8000_1_true() {
    default_delegation_gate_is_eight_thousand(8000, 1, true);
}

#[test]
fn test_default_delegation_gate_is_eight_thousand_15999_2_false() {
    default_delegation_gate_is_eight_thousand(15999, 2, false);
}

#[test]
fn test_default_delegation_gate_is_eight_thousand_16000_2_true() {
    default_delegation_gate_is_eight_thousand(16000, 2, true);
}
