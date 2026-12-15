//! Port of `tests/test_processing_order_update.py`: the module processing order used by
//! generate_module_documentation.
//!
//! Regression coverage for incremental updates (--update / --compare-to): _invalidate_affected_modules
//! deletes affected .md files based on module_tree.json, so the regeneration loop must derive its
//! processing order from that same tree. first_module_tree.json only holds the initial clustering
//! result: it stays {} in whole-repository mode (issue #99) and never learns about sub-modules that
//! agents insert while documenting a complex module.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use codewiki::analysis::dependency_graphs_builder::DependencyGraphBuilder;
use codewiki::analysis::models::core::Node;
use codewiki::docgen::config::Config;
use codewiki::docgen::documentation_generator::DocumentationGenerator;
use codewiki::llm::backend::{BackendBase, LLMBackend, LocalBoxFuture};
use codewiki::py::exceptions::AnyError;

fn as_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not a JSON object: {other}"),
    }
}

fn order_of(items: &[(&[&str], &str)]) -> Vec<(Vec<String>, String)> {
    items
        .iter()
        .map(|(path, name)| {
            (
                path.iter().map(|s| s.to_string()).collect(),
                name.to_string(),
            )
        })
        .collect()
}

// --------------------------------------------------------------------------- #
// get_processing_order unit tests
// --------------------------------------------------------------------------- #

#[test]
fn test_flat_tree_preserves_insertion_order() {
    let tree = as_map(json!({
        "module_a": {"components": ["src/a.py::A"], "children": {}},
        "module_b": {"components": ["src/b.py::B"], "children": {}},
    }));

    let order = DocumentationGenerator::get_processing_order(&tree, None).unwrap();

    assert_eq!(
        order,
        order_of(&[(&["module_a"], "module_a"), (&["module_b"], "module_b")])
    );
}

#[test]
fn test_nested_tree_is_leaf_first() {
    let tree = as_map(json!({
        "parent": {
            "components": [],
            "children": {
                "child": {"components": ["src/c.py::C"], "children": {}},
            },
        },
    }));

    let order = DocumentationGenerator::get_processing_order(&tree, None).unwrap();

    assert_eq!(
        order,
        order_of(&[(&["parent", "child"], "child"), (&["parent"], "parent")])
    );
}

#[test]
fn test_empty_tree_returns_empty_order() {
    assert_eq!(
        DocumentationGenerator::get_processing_order(&Map::new(), None).unwrap(),
        Vec::<(Vec<String>, String)>::new()
    );
}

// --------------------------------------------------------------------------- #
// generate_module_documentation integration tests (no LLM, fake backend)
// --------------------------------------------------------------------------- #

/// Stand-in for LLMBackend that writes a doc file per module agent call.
struct FakeBackend {
    base: BackendBase,
    #[allow(dead_code)]
    working_dir: PathBuf,
    module_agent_calls: RefCell<Vec<String>>,
    complete_calls: Cell<usize>,
}

impl LLMBackend for FakeBackend {
    fn base(&self) -> &BackendBase {
        &self.base
    }

    fn class_name(&self) -> &str {
        "FakeBackend"
    }

    fn complete(
        &self,
        _prompt: &str,
        _model: Option<&str>,
        _system_prompt: Option<&str>,
    ) -> Result<Option<String>, AnyError> {
        self.complete_calls.set(self.complete_calls.get() + 1);
        Ok(Some(
            "<OVERVIEW># Overview\n\nThe repository coordinates its modules.</OVERVIEW>"
                .to_string(),
        ))
    }

    fn run_module_agent<'a>(
        &'a self,
        module_name: &'a str,
        _components: Arc<IndexMap<String, Node>>,
        _core_component_ids: Vec<String>,
        _module_path: Vec<String>,
        working_dir: &'a str,
    ) -> LocalBoxFuture<'a, Result<Map<String, Value>, AnyError>> {
        Box::pin(async move {
            let text = std::fs::read_to_string(Path::new(working_dir).join("module_tree.json"))
                .expect("module_tree.json");
            let module_tree = as_map(serde_json::from_str(&text).expect("json"));
            let doc = Path::new(working_dir).join(format!("{module_name}.md"));
            // Mirror the real backends: a module whose doc already exists is skipped.
            if doc.exists() {
                return Ok(module_tree);
            }
            self.module_agent_calls
                .borrow_mut()
                .push(module_name.to_string());
            std::fs::write(&doc, format!("# {module_name}\n")).expect("write");
            Ok(module_tree)
        })
    }
}

/// The source bypasses `__init__` and gives the generator a SimpleNamespace config with docs_dir,
/// repo_path, get_prompt_addition() == "" and layout "flat": the target's config is a whole `Config`
/// with those values (no agent instructions, so its prompt addition is "").
fn generator(docs_dir: &Path) -> (DocumentationGenerator, Rc<FakeBackend>) {
    let dir = docs_dir.to_string_lossy().to_string();
    let mut config = Config::new(
        &dir,
        &dir,
        &dir,
        &dir,
        2,
        "http://localhost",
        "test",
        "test",
        "test",
    )
    .unwrap_or_else(|e| panic!("Config: {e}"));
    config.layout = "flat".to_string();
    assert_eq!(config.get_prompt_addition(), "");
    let backend = Rc::new(FakeBackend {
        base: BackendBase::new(),
        working_dir: docs_dir.to_path_buf(),
        module_agent_calls: RefCell::new(Vec::new()),
        complete_calls: Cell::new(0),
    });
    let gen = DocumentationGenerator {
        graph_builder: DependencyGraphBuilder::new(config.clone()),
        config,
        commit_id: None,
        backend: backend.clone(),
    };
    (gen, backend)
}

fn write_json(path: &Path, data: Value) {
    std::fs::write(path, serde_json::to_string(&data).unwrap()).expect("write");
}

fn run(gen: &DocumentationGenerator) {
    codewiki::rt::block_on(gen.generate_module_documentation(&IndexMap::new(), &[]))
        .unwrap_or_else(|e| panic!("generate_module_documentation: {e:?}"));
}

/// Clustered-repo case: first_module_tree.json knows only module_a, but the module_a agent later
/// delegated sub1/sub2 into module_tree.json. A change under sub1 invalidates sub1.md, module_a.md and
/// overview.md; all three must come back, and untouched sub2 must not be regenerated.
#[test]
fn test_update_regenerates_agent_inserted_nested_module() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tmp_path = tmp.path();
    write_json(
        &tmp_path.join("first_module_tree.json"),
        json!({"module_a": {"components": ["src/a.py::A"], "children": {}}}),
    );
    write_json(
        &tmp_path.join("module_tree.json"),
        json!({
            "module_a": {
                "components": ["src/a.py::A"],
                "children": {
                    "sub1": {"components": ["src/a.py::A.one"], "children": {}},
                    "sub2": {"components": ["src/a.py::A.two"], "children": {}},
                },
            }
        }),
    );
    std::fs::write(tmp_path.join("sub2.md"), "# sub2\n").unwrap();
    let (gen, backend) = generator(tmp_path);

    run(&gen);

    assert!(tmp_path.join("sub1.md").exists());
    assert!(tmp_path.join("module_a.md").exists());
    assert!(tmp_path.join("overview.md").exists());
    assert_eq!(
        *backend.module_agent_calls.borrow(),
        vec!["sub1".to_string()]
    );
    // module_a (parent) + repository overview
    assert_eq!(backend.complete_calls.get(), 2);
}

/// Issue #99: whole-repository mode leaves first_module_tree.json as {}, while the whole-repo agent
/// inserted module_a/module_b into module_tree.json. Invalidating module_a must regenerate it and the
/// overview, and skip module_b whose doc is still present.
#[test]
fn test_update_regenerates_module_in_whole_repo_mode() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tmp_path = tmp.path();
    write_json(&tmp_path.join("first_module_tree.json"), json!({}));
    write_json(
        &tmp_path.join("module_tree.json"),
        json!({
            "module_a": {"components": ["src/a.py::A"], "children": {}},
            "module_b": {"components": ["src/b.py::B"], "children": {}},
        }),
    );
    std::fs::write(tmp_path.join("module_b.md"), "# module_b\n").unwrap();
    let (gen, backend) = generator(tmp_path);

    run(&gen);

    assert!(tmp_path.join("module_a.md").exists());
    assert!(tmp_path.join("overview.md").exists());
    assert_eq!(
        *backend.module_agent_calls.borrow(),
        vec!["module_a".to_string()]
    );
    assert_eq!(backend.complete_calls.get(), 1);
}

/// Plain re-run with everything already on disk must make no LLM calls, even though the full
/// module_tree.json is now walked.
#[test]
fn test_complete_docs_are_not_regenerated() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tmp_path = tmp.path();
    write_json(&tmp_path.join("first_module_tree.json"), json!({}));
    write_json(
        &tmp_path.join("module_tree.json"),
        json!({
            "module_a": {
                "components": ["src/a.py::A"],
                "children": {"sub1": {"components": ["src/a.py::A.one"], "children": {}}},
            }
        }),
    );
    for name in ["sub1", "module_a", "overview"] {
        std::fs::write(tmp_path.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
    }
    let (gen, backend) = generator(tmp_path);

    run(&gen);

    assert_eq!(*backend.module_agent_calls.borrow(), Vec::<String>::new());
    assert_eq!(backend.complete_calls.get(), 0);
}
