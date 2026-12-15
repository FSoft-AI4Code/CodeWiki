//! Port of `tests/test_module_scope.py`: regression tests for sizes and complete, disjoint source-file
//! ownership.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use codewiki::analysis::analysis::call_graph_analyzer::{AnalyzeFileFn, ANALYZE_PHP_FILE};
use codewiki::analysis::dependency_graphs_builder::DependencyGraphBuilder;
use codewiki::analysis::models::core::Node;
use codewiki::analysis::parse_timeout::AnalyzeError;
use codewiki::analysis::utils::file_selection::{is_skipped_source_file, CodeFile};
use codewiki::docgen::cluster_modules::{
    cluster_modules, get_clustering_input_token_count, ClusterArgs,
};
use codewiki::docgen::config::{Config, FromCliOptions};
use codewiki::docgen::doc_layout::module_doc_file;
use codewiki::docgen::module_scope::{
    complete_file_candidates, component_files, get_module_token_count, module_file_owners,
    normalize_module_partition, prepare_submodule_partition, validate_module_file_coverage,
};
use codewiki::docgen::utils::count_tokens;
use codewiki::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree, SharedDeps};
use codewiki::llm::agent_tools::doc_guard::{
    AgentFactory, AgentRun, AgentRunOptions, AgentSpec, DocAgent,
};
use codewiki::llm::agent_tools::generate_sub_module_documentations as tool;
use codewiki::llm::backend::{LLMBackend, LocalBoxFuture, UsageLedger};
use codewiki::llm::caw_backend::{
    self, CawAgentArgs, CawAgentFactory, CawAgentLike, CawBackend, CawRunResult,
};
use codewiki::llm::caw_toolkit::{CawToolKit, ModuleAgentRunner};
use codewiki::llm::pydantic_ai_backend::{self, PydanticAIBackend};
use codewiki::py::exceptions::{AnyError, BuiltinError};
use codewiki::py::patch::PatchGuard;

// ---------------------------------------------------------------------------------------------------
// Helpers of the source file
// ---------------------------------------------------------------------------------------------------

/// `_node(cid, source="code", kind="method")`.
fn node_with(cid: &str, source: &str, kind: &str) -> Node {
    let (path, name) = cid.split_once("::").expect("an id with ::");
    let mut n = Node::new(cid, name, kind, path, path);
    n.source_code = Some(source.to_string());
    n
}

fn node(cid: &str) -> Node {
    node_with(cid, "code", "method")
}

/// `_config(repo, out, threshold=36369)`.
fn config_for(repo: &Path, out: &Path, threshold: i64) -> Config {
    Config::from_cli(
        &repo.to_string_lossy(),
        &out.to_string_lossy(),
        "http://localhost",
        "test",
        "test",
        "test",
        FromCliOptions {
            max_token_per_module: threshold,
            artifacts_enabled: false,
            min_token_per_module: 1,
            max_token_per_leaf_module: 1,
            ..FromCliOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("Config.from_cli: {e}"))
}

fn config(repo: &Path, out: &Path) -> Config {
    config_for(repo, out, 36369)
}

fn tmp_dir() -> tempfile::TempDir {
    tempfile::TempDir::new().expect("temp dir")
}

fn ids_of(components: &IndexMap<String, Node>) -> Vec<String> {
    components.keys().cloned().collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn set_of(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn as_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not a JSON object: {other}"),
    }
}

/// Python's `repr()` of a list of texts.
fn repr_list(items: &[String]) -> String {
    codewiki::py::fmt::repr_str_list(items)
}

fn build(config: Config) -> (IndexMap<String, Node>, Vec<String>) {
    DependencyGraphBuilder::new(config)
        .build_dependency_graph()
        .unwrap_or_else(|e| panic!("build_dependency_graph: {}: {}", e.class_name(), e))
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).expect("write");
}

/// `pytest.raises(ValueError, match=needle)`.
fn assert_value_error(result: Result<(), BuiltinError>, needle: &str) {
    match result {
        Err(BuiltinError::ValueError(message)) => {
            assert!(
                message.contains(needle),
                "ValueError {message:?} does not match {needle:?}"
            )
        }
        other => panic!("expected ValueError matching {needle:?}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn test_go_method_heavy_package_splits_with_sparse_leaves() {
    let tmp = tmp_dir();
    let caplog = codewiki::py::logging::capture();
    caplog.set_level(codewiki::py::logging::INFO, "");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    write(
        &repo.join("go.mod"),
        "module example.org/engine\n\ngo 1.22\n",
    );
    for batch in 0..3 {
        let mut types = vec!["package engine\n".to_string()];
        let mut methods = vec!["package engine\n".to_string()];
        for i in batch * 135..(batch + 1) * 135 {
            let field = if i != 0 {
                format!("previous *S{}", i - 1)
            } else {
                "value int".to_string()
            };
            types.push(format!("type S{i} struct {{ {field} }}\n"));
            for name in ["Step", "Reset"] {
                methods.push(format!(
                    "func (s *S{i}) {name}() int {{ value := {i}; for n := 0; n < 8; n++ {{ value += n }}; return value }}\n"
                ));
            }
        }
        write(&repo.join(format!("types_{batch}.go")), &types.concat());
        write(&repo.join(format!("methods_{batch}.go")), &methods.concat());
    }
    write(
        &repo.join("entry.go"),
        "package engine\ntype Entry struct {}\n",
    );
    write(
        &repo.join("constants.go"),
        "package engine\nconst Capacity = 4096\n",
    );
    write(
        &repo.join("ignored_test.go"),
        "package engine\ntype TestOnly struct {}\n",
    );
    let config = config_for(&repo, &tmp.path().join("out"), 4000);
    let (components, leaves) = build(config.clone());
    let files = component_files(&ids_of(&components), &components);
    assert!(leaves.len() < 10, "{} leaves", leaves.len());
    assert!((component_files(&leaves, &components).len() as f64) / (files.len() as f64) < 0.5);
    assert!(
        (get_clustering_input_token_count(&leaves, &components).unwrap() as i64)
            < config.max_token_per_module
    );
    assert!(
        (get_module_token_count(&components, None).unwrap() as i64) > config.max_token_per_module
    );
    assert_eq!(components["constants.go::__file__"].component_type, "file");
    assert!(!files.contains("ignored_test.go"));
    let candidates = complete_file_candidates(&leaves, &components, None);
    let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let completer = |prompt: &str| {
        calls.borrow_mut().push(prompt.to_string());
        // Include omissions, a duplicate file assignment, an invalid ID, and
        // a method which was not a leaf. Reconciliation must retain all files.
        let first = candidates[0].clone();
        let other = candidates
            .iter()
            .find(|cid| components[*cid].component_type == "method")
            .expect("a method candidate")
            .clone();
        Ok(Some(format!(
            "<GROUPED_COMPONENTS>{{\"Core\": {{\"components\": {}}}, \"Execution\": {{\"components\": {}}}}}</GROUPED_COMPONENTS>",
            repr_list(&[first.clone(), "bad::id".to_string()]),
            repr_list(&[first, other])
        )))
    };
    let tree = cluster_modules(
        &leaves,
        &components,
        &config,
        ClusterArgs {
            completer: Some(&completer),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert!(!calls.borrow().is_empty());
    assert!(tree.len() >= 2, "{tree:?}");
    let owners = module_file_owners(&tree, &components).unwrap();
    let expected: BTreeSet<String> = std::fs::read_dir(&repo)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name.ends_with(".go") && !name.ends_with("_test.go"))
        .collect();
    let owner_files: BTreeSet<String> = owners.keys().cloned().collect();
    assert_eq!(owner_files, expected);
    assert!(owners.values().all(|owner| owner.len() == 1), "{owners:?}");
    validate_module_file_coverage(&tree, &components, None).unwrap();
    let text = caplog.text();
    assert!(
        text.contains(&format!(
            "code_tokens={}",
            get_module_token_count(&components, None).unwrap()
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "leaf_tokens={}",
            get_clustering_input_token_count(&leaves, &components).unwrap()
        )),
        "{text}"
    );
    assert!(text.contains("threshold=4000"), "{text}");
    assert!(
        text.contains(&format!("candidate_files={}/{}", files.len(), files.len())),
        "{text}"
    );
}

#[test]
fn test_small_repository_keeps_one_page_with_all_file_entry_points() {
    let tmp = tmp_dir();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    write(
        &repo.join("types.go"),
        "package tiny\ntype Buffer struct { value int }\n",
    );
    write(
        &repo.join("methods.go"),
        "package tiny\nfunc (b *Buffer) Read() int { return b.value }\n",
    );
    write(
        &repo.join("constants.go"),
        "package tiny\nconst Capacity = 16\n",
    );
    let config = config(&repo, &tmp.path().join("out"));
    let (components, leaves) = build(config.clone());
    assert!(
        (get_module_token_count(&components, None).unwrap() as i64) < config.max_token_per_module
    );
    assert_eq!(component_files(&leaves, &components).len(), 1);
    let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let completer = |prompt: &str| {
        calls.borrow_mut().push(prompt.to_string());
        Ok(None)
    };
    let tree = cluster_modules(
        &leaves,
        &components,
        &config,
        ClusterArgs {
            completer: Some(&completer),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert_eq!(tree, Map::new());
    assert!(calls.borrow().is_empty());
    assert_eq!(
        component_files(
            &complete_file_candidates(&leaves, &components, None),
            &components
        ),
        set_of(&["types.go", "methods.go", "constants.go"])
    );
}

#[test]
fn test_size_includes_non_leaf_components_in_same_and_other_files() {
    let extension = "go";
    let leaf = node_with(&format!("types.{extension}::T"), "type T {}", "struct");
    let method = node_with(
        &format!("types.{extension}::T.work"),
        &"work();\n".repeat(80),
        "method",
    );
    let other = node_with(
        &format!("methods.{extension}::T.read"),
        &"read();\n".repeat(100),
        "method",
    );
    let components: IndexMap<String, Node> = [leaf.clone(), method.clone(), other]
        .into_iter()
        .map(|n| (n.id.clone(), n))
        .collect();
    let total: usize = components
        .values()
        .map(|n| count_tokens(n.source_code.as_deref().unwrap()).unwrap())
        .sum();
    assert_eq!(get_module_token_count(&components, None).unwrap(), total);
    let scope = BTreeSet::from([leaf.relative_path.clone()]);
    assert_eq!(
        get_module_token_count(&components, Some(&scope)).unwrap(),
        count_tokens(leaf.source_code.as_deref().unwrap()).unwrap()
            + count_tokens(method.source_code.as_deref().unwrap()).unwrap()
    );
}

// ---------------------------------------------------------------------------------------------------
// test_files_without_architectural_symbols_survive_each_language_parser (parametrized)
// ---------------------------------------------------------------------------------------------------

fn files_without_architectural_symbols_survive_each_language_parser(extension: &str, source: &str) {
    let tmp = tmp_dir();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let path = format!("source.{extension}");
    write(&repo.join(&path), source);
    let (components, leaves) = build(config(&repo, &tmp.path().join("out")));
    assert_eq!(
        component_files(&ids_of(&components), &components),
        set_of(&[&path])
    );
    assert_eq!(
        component_files(
            &complete_file_candidates(&leaves, &components, None),
            &components
        ),
        set_of(&[&path])
    );
    assert!(get_module_token_count(&components, None).unwrap() > 0);
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_py() {
    files_without_architectural_symbols_survive_each_language_parser("py", "CAPACITY = 16\n");
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_js() {
    files_without_architectural_symbols_survive_each_language_parser(
        "js",
        "export const capacity = 16;\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_ts() {
    files_without_architectural_symbols_survive_each_language_parser(
        "ts",
        "export const capacity: number = 16;\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_java() {
    files_without_architectural_symbols_survive_each_language_parser("java", "package engine;\n");
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_c() {
    files_without_architectural_symbols_survive_each_language_parser("c", "#define CAPACITY 16\n");
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_cpp() {
    files_without_architectural_symbols_survive_each_language_parser(
        "cpp",
        "#pragma once\n#define CAPACITY 16\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_cs() {
    files_without_architectural_symbols_survive_each_language_parser("cs", "using System;\n");
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_go() {
    files_without_architectural_symbols_survive_each_language_parser(
        "go",
        "package engine\nconst Capacity = 16\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_rs() {
    files_without_architectural_symbols_survive_each_language_parser(
        "rs",
        "const CAPACITY: usize = 16;\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_rb() {
    files_without_architectural_symbols_survive_each_language_parser("rb", "CAPACITY = 16\n");
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_dart() {
    files_without_architectural_symbols_survive_each_language_parser(
        "dart",
        "const capacity = 16;\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_scala() {
    files_without_architectural_symbols_survive_each_language_parser(
        "scala",
        "package engine\nval capacity = 16\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_kt() {
    files_without_architectural_symbols_survive_each_language_parser(
        "kt",
        "package engine\nconst val CAPACITY = 16\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_php() {
    files_without_architectural_symbols_survive_each_language_parser(
        "php",
        "<?php\nconst CAPACITY = 16;\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_zig() {
    files_without_architectural_symbols_survive_each_language_parser(
        "zig",
        "const capacity: usize = 16;\n",
    );
}

#[test]
fn test_files_without_architectural_symbols_survive_each_language_parser_vue() {
    files_without_architectural_symbols_survive_each_language_parser(
        "vue",
        "<template><div>Engine</div></template>\n",
    );
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn test_capped_artifact_does_not_hide_symbol_free_source_code() {
    let tmp = tmp_dir();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    // "CAPACITY = " + repr("x" * 30000) + "\n"
    let source = format!("CAPACITY = '{}'\n", "x".repeat(30000));
    write(&repo.join("setup.py"), &source);
    let mut config = config(&repo, &tmp.path().join("out"));
    config.artifacts_enabled = true;
    let (components, leaves) = build(config);
    assert_eq!(
        components["setup.py::__file__"].source_code.as_deref(),
        Some(source.as_str())
    );
    let artifact_source = components["setup.py::setup.py"]
        .source_code
        .as_deref()
        .expect("artifact source");
    // Python's len() counts characters; the text is ASCII, so bytes = characters here.
    assert!(artifact_source.chars().count() < source.chars().count());
    assert!(complete_file_candidates(&leaves, &components, None)
        .contains(&"setup.py::__file__".to_string()));
    assert!(get_module_token_count(&components, None).unwrap() >= count_tokens(&source).unwrap());
}

// ---------------------------------------------------------------------------------------------------
// test_file_exclusions_do_not_import_parsers (parametrized)
// ---------------------------------------------------------------------------------------------------

/// The source blocks the import of the tree-sitter grammars and of the analyzers while it asks; a
/// compiled Rust program imports nothing at run time, so that half has no place in the target: the
/// two answers of `is_skipped_source_file` are checked as the source checks them.
fn file_exclusions_do_not_import_parsers(language: &str, included: &str, excluded: &str) {
    let info = |path: &str| CodeFile {
        language: language.to_string(),
        path: path.to_string(),
        ..CodeFile::default()
    };
    assert!(!is_skipped_source_file(&info(included), "/repo"));
    assert!(is_skipped_source_file(&info(excluded), "/repo"));
}

#[test]
fn test_file_exclusions_do_not_import_parsers_go() {
    file_exclusions_do_not_import_parsers("go", "source.go", "vendor/source.go");
}

#[test]
fn test_file_exclusions_do_not_import_parsers_zig() {
    file_exclusions_do_not_import_parsers("zig", "source.zig", "zig-out/source.zig");
}

#[test]
fn test_file_exclusions_do_not_import_parsers_php() {
    file_exclusions_do_not_import_parsers("php", "source.php", "templates/source.php");
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn test_symbol_free_file_survives_missing_php_grammar() {
    let tmp = tmp_dir();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let source = "<?php\nconst CAPACITY = 16;\n";
    write(&repo.join("source.php"), source);
    let templates = repo.join("templates");
    std::fs::create_dir(&templates).unwrap();
    write(&templates.join("view.php"), "<?php echo 'view';\n");
    // The import of `analyzers.php` (and so of `tree_sitter_php`) fails: the target's seam for it is
    // `CallGraphAnalyzer._analyze_php_file` raising ModuleNotFoundError (an ImportError; the target has
    // no subclass of its own for it).
    let without_php: AnalyzeFileFn = Arc::new(|_analyzer, _file, _content, _repo| {
        Err(AnalyzeError::from(BuiltinError::ImportError(
            "tree_sitter_php".to_string(),
        )))
    });
    let _php = ANALYZE_PHP_FILE.set(without_php);
    let (components, leaves) = build(config(&repo, &tmp.path().join("out")));
    assert_eq!(
        component_files(&ids_of(&components), &components),
        set_of(&["source.php"])
    );
    assert_eq!(
        components["source.php::__file__"].source_code.as_deref(),
        Some(source)
    );
    assert_eq!(
        complete_file_candidates(&leaves, &components, None),
        strings(&["source.php::__file__"])
    );
}

#[test]
fn test_recursive_size_uses_child_files_not_whole_graph() {
    let tmp = tmp_dir();
    let sources = [
        ("a.go::A", "small".to_string()),
        ("b.go::B", "small".to_string()),
        ("large.go::Large", "large();\n".repeat(1000)),
        ("large.go::Large.method", "method();\n".repeat(1000)),
    ];
    let components: IndexMap<String, Node> = sources
        .iter()
        .map(|(cid, source)| (cid.to_string(), node_with(cid, source, "method")))
        .collect();
    let config = config_for(tmp.path(), &tmp.path().join("out"), 100);
    let mut tree = as_map(json!({"Small": {"components": ["a.go::A", "b.go::B"], "children": {}}}));
    let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let completer = |prompt: &str| {
        calls.borrow_mut().push(prompt.to_string());
        Ok(None)
    };
    let path = strings(&["Small"]);
    let result = cluster_modules(
        &strings(&["a.go::A", "b.go::B"]),
        &components,
        &config,
        ClusterArgs {
            current_module_tree: Some(&mut tree),
            current_module_name: Some("Small"),
            current_module_path: Some(&path),
            completer: Some(&completer),
            scope_files: None,
        },
    )
    .expect("cluster_modules");
    assert!(
        result.is_empty() && calls.borrow().is_empty(),
        "{result:?} {}",
        calls.borrow().len()
    );
}

#[test]
fn test_indivisible_file_does_not_call_llm_or_recurse() {
    let tmp = tmp_dir();
    let nodes: Vec<Node> = (0..20)
        .map(|i| {
            node_with(
                &format!("one.go::T.m{i}"),
                &"work();\n".repeat(100),
                "method",
            )
        })
        .collect();
    let components: IndexMap<String, Node> =
        nodes.iter().map(|n| (n.id.clone(), n.clone())).collect();
    let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let completer = |prompt: &str| {
        calls.borrow_mut().push(prompt.to_string());
        Ok(None)
    };
    let result = cluster_modules(
        &[nodes[0].id.clone()],
        &components,
        &config_for(tmp.path(), &tmp.path().join("out"), 1),
        ClusterArgs {
            completer: Some(&completer),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert_eq!(result, Map::new());
    assert!(calls.borrow().is_empty());
}

#[test]
fn test_batches_respect_limits_and_reunite_a_file_split_across_batches() {
    let tmp = tmp_dir();
    let mut ids: Vec<String> = (0..8).map(|i| format!("one.go::S{i}")).collect();
    ids.push("two.go::T".to_string());
    let components: IndexMap<String, Node> =
        ids.iter().map(|cid| (cid.clone(), node(cid))).collect();
    let mut config = config_for(tmp.path(), &tmp.path().join("out"), 1);
    config.max_leaf_nodes_per_cluster = 3;
    let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
    let completer = |prompt: &str| {
        let section = prompt
            .split("<POTENTIAL_CORE_COMPONENTS>")
            .nth(1)
            .expect("the tag")
            .split("</POTENTIAL_CORE_COMPONENTS>")
            .next()
            .unwrap_or_default();
        // str.splitlines() / str.strip()
        let batch: Vec<String> = section
            .lines()
            .filter(|line| line.starts_with('\t'))
            .map(|line| line.trim().to_string())
            .collect();
        calls.borrow_mut().push(batch.clone());
        let n = calls.borrow().len();
        Ok(Some(format!(
            "<GROUPED_COMPONENTS>{{\"Group{n}\": {{\"components\": {}}}}}</GROUPED_COMPONENTS>",
            repr_list(&batch)
        )))
    };
    let tree = cluster_modules(
        &ids,
        &components,
        &config,
        ClusterArgs {
            completer: Some(&completer),
            ..ClusterArgs::default()
        },
    )
    .expect("cluster_modules");
    assert!(calls.borrow().len() > 1, "{:?}", calls.borrow());
    assert!(
        calls.borrow().iter().all(|batch| batch.len() <= 3),
        "{:?}",
        calls.borrow()
    );
    assert_eq!(tree.len(), 2, "{tree:?}");
    validate_module_file_coverage(&tree, &components, None).unwrap();
    assert!(module_file_owners(&tree, &components)
        .unwrap()
        .values()
        .all(|owners| owners.len() == 1));
}

#[test]
fn test_partition_restores_omissions_and_moves_whole_files() {
    let ids = strings(&[
        "src/a.py::A",
        "src/a.py::A.m",
        "src/b.py::B",
        "other/c.py::C",
    ]);
    let components: IndexMap<String, Node> =
        ids.iter().map(|cid| (cid.clone(), node(cid))).collect();
    let proposal = as_map(json!({
        "Zulu": {"components": [ids[0], ids[0], "unknown::bad"]},
        "Alpha": {"components": [ids[1]]},
        "Other": {"components": [ids[3]]},
        "Broken": null,
    }));
    let tree = normalize_module_partition(&proposal, &ids, &components).unwrap();
    assert_eq!(tree["Alpha"]["components"], json!(ids[..3]));
    assert!(!tree.contains_key("Zulu"));
    validate_module_file_coverage(&tree, &components, None).unwrap();
    assert_value_error(
        validate_module_file_coverage(
            &as_map(json!({"A": {"components": [ids[0]]}})),
            &components,
            None,
        ),
        "missing=",
    );
    assert_value_error(
        validate_module_file_coverage(
            &as_map(json!({"A": {"components": ids}, "B": {"components": [ids[1]]}})),
            &components,
            None,
        ),
        "duplicate_owners",
    );
}

#[test]
fn test_delegation_covers_parent_without_stealing_siblings() {
    let ids = strings(&["a.go::A", "a.go::A.m", "b.go::B.m", "sibling.go::S"]);
    let components: IndexMap<String, Node> =
        ids.iter().map(|cid| (cid.clone(), node(cid))).collect();
    let mut specs: IndexMap<String, Vec<String>> = IndexMap::new();
    specs.insert("First".to_string(), vec![ids[0].clone()]);
    specs.insert("Second".to_string(), vec![ids[1].clone(), ids[3].clone()]);
    let normalized =
        prepare_submodule_partition(&specs, &ids[..3], &components, &Map::new()).unwrap();
    let mut got: Vec<String> = normalized.values().flatten().cloned().collect();
    got.sort();
    let mut want = ids[..3].to_vec();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(normalized.len(), 1);
    assert_eq!(
        prepare_submodule_partition(
            &specs,
            &ids[..3],
            &components,
            &as_map(json!({"Existing": {"components": ids[..3]}}))
        )
        .unwrap(),
        IndexMap::<String, Vec<String>>::new()
    );
}

// ---------------------------------------------------------------------------------------------------
// test_whole_repo_agent_has_all_files_and_shared_delegate_gate
// (backend_kind x max_depth x file_tokens x leaf_budget)
// ---------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Backend {
    Pydantic,
    Caw,
}

#[derive(Default, Debug)]
struct Captured {
    can_delegate: Option<bool>,
    ids: Option<Vec<String>>,
}

/// pydantic_ai_backend's `FakeAgent`: `run` takes the scope and writes `out/tiny.md`.
struct WholeRepoAgent {
    captured: Arc<Mutex<Captured>>,
    out: PathBuf,
}

impl DocAgent for WholeRepoAgent {
    fn run<'a>(
        &'a self,
        _user_prompt: &'a str,
        deps: SharedDeps,
        _options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async move {
            let ids = deps.borrow().module_component_ids()?;
            self.captured.lock().unwrap().ids = Some(ids);
            write(&self.out.join("tiny.md"), "# Tiny\n\nModule documentation.");
            Ok(AgentRun {
                output: "ok".to_string(),
                ..AgentRun::default()
            })
        })
    }
}

/// caw_backend's `FakeCawAgent`: `completion` writes `out/tiny.md`.
struct FakeCawAgent {
    out: PathBuf,
}

impl CawAgentLike for FakeCawAgent {
    fn completion(&self, _prompt: &str) -> Result<CawRunResult, AnyError> {
        write(&self.out.join("tiny.md"), "# Tiny\n\nModule documentation.");
        Ok(CawRunResult {
            result: None,
            total_usage: None,
            model: Some("test".to_string()),
            num_turns: 1,
            total_tool_calls: 0,
        })
    }
}

fn whole_repo_agent_has_all_files_and_shared_delegate_gate(
    backend_kind: Backend,
    max_depth: i64,
    file_tokens: usize,
    leaf_budget: i64,
) {
    let tmp = tmp_dir();
    let repo = tmp.path().join("repo");
    let out = tmp.path().join("out");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&out).unwrap();
    let mut components: IndexMap<String, Node> = IndexMap::new();
    for (path, name) in [("types.go", "Buffer"), ("methods.go", "Buffer.Read")] {
        let file = repo.join(path);
        write(&file, "package tiny\n");
        let mut n = node_with(
            &format!("{path}::{name}"),
            &" x".repeat(file_tokens),
            "method",
        );
        n.file_path = file.to_string_lossy().to_string();
        components.insert(n.id.clone(), n);
    }
    write(&out.join("module_tree.json"), "{}");
    let mut config = config(&repo, &out);
    config.max_depth = max_depth;
    config.min_token_per_module = 1000;
    config.max_token_per_leaf_module = leaf_budget;
    let captured: Arc<Mutex<Captured>> = Arc::new(Mutex::new(Captured::default()));
    let out_str = out.to_string_lossy().to_string();
    let components = Arc::new(components);

    let _guard: PatchGuard;
    match backend_kind {
        Backend::Pydantic => {
            let (captured_in, out_in) = (captured.clone(), out.clone());
            let factory: AgentFactory = Arc::new(move |spec: AgentSpec| {
                captured_in.lock().unwrap().can_delegate = Some(
                    spec.tools
                        .iter()
                        .any(|tool| tool.name == "generate_sub_module_documentation"),
                );
                Box::new(WholeRepoAgent {
                    captured: captured_in.clone(),
                    out: out_in.clone(),
                }) as Box<dyn DocAgent>
            });
            _guard = pydantic_ai_backend::AGENT.set(factory);
            let backend = PydanticAIBackend::from_parts(
                &config,
                None,
                Some(String::new()),
                Some(UsageLedger::new()),
            );
            codewiki::rt::block_on(backend.run_module_agent(
                "tiny",
                components.clone(),
                strings(&["types.go::Buffer"]),
                Vec::new(),
                &out_str,
            ))
            .unwrap_or_else(|e| panic!("run_module_agent: {}: {}", e.class_name(), e));
        }
        Backend::Caw => {
            let (captured_in, out_in) = (captured.clone(), out.clone());
            let factory: CawAgentFactory = Arc::new(move |args: CawAgentArgs| {
                let toolkit = &args.tool_servers[0];
                let ids = toolkit.deps().lock().unwrap().module_component_ids()?;
                let mut c = captured_in.lock().unwrap();
                c.can_delegate = Some(toolkit.allow_subagent());
                c.ids = Some(ids);
                Ok(Box::new(FakeCawAgent {
                    out: out_in.clone(),
                }) as Box<dyn CawAgentLike>)
            });
            _guard = caw_backend::CAW_AGENT.set(factory);
            let backend = CawBackend::from_parts(
                Some(&config),
                "codex",
                Some("test"),
                &repo.to_string_lossy(),
                None,
            );
            codewiki::rt::block_on(backend.run_module_agent(
                "tiny",
                components.clone(),
                strings(&["types.go::Buffer"]),
                Vec::new(),
                &out_str,
            ))
            .unwrap_or_else(|e| panic!("run_module_agent: {}: {}", e.class_name(), e));
        }
    }
    let captured = captured.lock().unwrap();
    let file_tokens = file_tokens as i64;
    assert_eq!(
        captured.can_delegate.expect("captured['can_delegate']"),
        max_depth > 1 && 2 * file_tokens >= 2000.max(leaf_budget)
    );
    assert_eq!(
        component_files(captured.ids.as_ref().expect("captured['ids']"), &components),
        set_of(&["types.go", "methods.go"])
    );
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("module_tree.json")).unwrap())
            .unwrap();
    assert_eq!(saved, json!({}));
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth1_tokens1_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 1, 1, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth1_tokens1_budget4000()
{
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 1, 1, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth1_tokens1000_budget1()
{
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 1, 1000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth1_tokens1000_budget4000(
) {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 1, 1000, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth1_tokens2000_budget1()
{
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 1, 2000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth1_tokens2000_budget4000(
) {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 1, 2000, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth2_tokens1_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 2, 1, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth2_tokens1_budget4000()
{
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 2, 1, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth2_tokens1000_budget1()
{
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 2, 1000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth2_tokens1000_budget4000(
) {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 2, 1000, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth2_tokens2000_budget1()
{
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 2, 2000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_pydantic_depth2_tokens2000_budget4000(
) {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Pydantic, 2, 2000, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth1_tokens1_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 1, 1, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth1_tokens1_budget4000() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 1, 1, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth1_tokens1000_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 1, 1000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth1_tokens1000_budget4000() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 1, 1000, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth1_tokens2000_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 1, 2000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth1_tokens2000_budget4000() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 1, 2000, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth2_tokens1_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 2, 1, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth2_tokens1_budget4000() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 2, 1, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth2_tokens1000_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 2, 1000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth2_tokens1000_budget4000() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 2, 1000, 4000);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth2_tokens2000_budget1() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 2, 2000, 1);
}

#[test]
fn test_whole_repo_agent_has_all_files_and_shared_delegate_gate_caw_depth2_tokens2000_budget4000() {
    whole_repo_agent_has_all_files_and_shared_delegate_gate(Backend::Caw, 2, 2000, 4000);
}

// ---------------------------------------------------------------------------------------------------
// test_delegate_normalizes_files_before_running_subagents (backend_kind)
// ---------------------------------------------------------------------------------------------------

type Seen = Arc<Mutex<Vec<String>>>;

/// The tool's `FakeAgent`: `run` takes the scope and writes the module's page.
struct DelegateAgent {
    seen: Seen,
}

impl DocAgent for DelegateAgent {
    fn run<'a>(
        &'a self,
        _user_prompt: &'a str,
        deps: SharedDeps,
        _options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async move {
            let d = deps.borrow();
            self.seen.lock().unwrap().extend(d.module_component_ids()?);
            let name = module_doc_file(
                &d.current_module_name,
                Some(&d.path_to_current_module),
                Some(&d.config.layout),
            );
            let path = Path::new(&d.absolute_docs_path).join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            write(&path, "# Module\n\nModule documentation.");
            Ok(AgentRun {
                output: "ok".to_string(),
                ..AgentRun::default()
            })
        })
    }
}

/// The caw path's `Backend`: records the ids it is given.
struct SeenBackend {
    seen: Seen,
}

impl ModuleAgentRunner for SeenBackend {
    fn run_module_agent_sync(
        &self,
        _module_name: &str,
        _components: Arc<IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        _module_path: Vec<String>,
        _working_dir: &str,
        _start_depth: i64,
        _module_tree: Option<ModuleTree>,
    ) -> Result<Map<String, Value>, AnyError> {
        self.seen.lock().unwrap().extend(core_component_ids);
        // The source's fake returns None; the target's runner hands back a dict the kit drops.
        Ok(Map::new())
    }
}

fn delegate_normalizes_files_before_running_subagents(backend_kind: Backend) {
    let tmp = tmp_dir();
    let ids = strings(&["a.go::A", "a.go::A.work", "b.go::B.work", "other.go::Other"]);
    let components: IndexMap<String, Node> =
        ids.iter().map(|cid| (cid.clone(), node(cid))).collect();
    let config = config(tmp.path(), &tmp.path().join("out"));
    let tree = ModuleTree::new(as_map(json!({
        "Parent": {"components": ids[..3], "children": {}},
        "Sibling": {"components": ids[3..]},
    })));
    let dir = tmp.path().to_string_lossy().to_string();
    let deps = CodeWikiDeps {
        absolute_docs_path: dir.clone(),
        absolute_repo_path: dir,
        registry: Map::new(),
        components: Arc::new(components.clone()),
        path_to_current_module: strings(&["Parent"]),
        current_module_name: "Parent".to_string(),
        module_tree: tree.clone(),
        max_depth: 2,
        current_depth: 1,
        config,
        custom_instructions: Some(String::new()),
        allowed_write_paths: None,
        scope_component_ids: Some(ids[..3].to_vec()),
    };
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let mut specs: IndexMap<String, Vec<String>> = IndexMap::new();
    specs.insert("One".to_string(), vec![ids[0].clone()]);
    specs.insert(
        "Two".to_string(),
        vec![ids[1].clone(), ids[2].clone(), ids[3].clone()],
    );
    let deps = match backend_kind {
        Backend::Pydantic => {
            let seen_in = seen.clone();
            let factory: AgentFactory = Arc::new(move |_spec: AgentSpec| {
                Box::new(DelegateAgent {
                    seen: seen_in.clone(),
                }) as Box<dyn DocAgent>
            });
            let _agent = tool::AGENT.set(factory);
            let fallback: tool::FallbackModelsFn = Arc::new(|_config: &Config| Ok(None));
            let _fallback = tool::CREATE_FALLBACK_MODELS.set(fallback);
            let shared: SharedDeps = Rc::new(RefCell::new(deps));
            codewiki::rt::block_on(tool::generate_sub_module_documentation(&shared, specs))
                .unwrap_or_else(|e| {
                    panic!(
                        "generate_sub_module_documentation: {}: {}",
                        e.class_name(),
                        e
                    )
                });
            let deps = shared.borrow().clone();
            deps
        }
        Backend::Caw => {
            let kit = CawToolKit::new(
                deps,
                Some(Arc::new(SeenBackend { seen: seen.clone() })),
                true,
            );
            kit.run_sub_modules(specs)
                .unwrap_or_else(|e| panic!("_run_sub_modules: {}: {}", e.class_name(), e));
            let deps = kit.deps().lock().unwrap().clone();
            deps
        }
    };
    let mut got = seen.lock().unwrap().clone();
    got.sort();
    let mut want = ids[..3].to_vec();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(deps.scope_component_ids, Some(ids[..3].to_vec()));
    assert!(
        deps.current_module_name == "Parent" && deps.current_depth == 1,
        "{} {}",
        deps.current_module_name,
        deps.current_depth
    );
    validate_module_file_coverage(&tree.snapshot(), &components, None).unwrap();
}

#[test]
fn test_delegate_normalizes_files_before_running_subagents_pydantic() {
    delegate_normalizes_files_before_running_subagents(Backend::Pydantic);
}

#[test]
fn test_delegate_normalizes_files_before_running_subagents_caw() {
    delegate_normalizes_files_before_running_subagents(Backend::Caw);
}
