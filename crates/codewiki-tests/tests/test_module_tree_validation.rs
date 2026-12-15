//! Port of `tests/test_module_tree_validation.py`: save_module_tree validation of component ids.
//!
//! A module tree referencing unknown/stale component ids is surfaced in the response (unmatched_ids),
//! and clustering-candidate components (leaf nodes) left out of the tree are reported as an
//! informational coverage gap (leftover_component_ids), without breaking the save itself. Leftover ids
//! are computed against the leaf-node candidate set, never the full index.

use std::path::Path;

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use codewiki::analysis::models::core::Node;
use codewiki::interface::mcp::session::{SessionHandle, SessionStore};
use codewiki::interface::mcp::tools::module_tree::handle_save_module_tree;
use codewiki::interface::mcp::workspace::SessionWorkspace;

fn make_node(component_id: &str) -> Node {
    // component_id.partition("::")
    let (rel_path, name) = match component_id.split_once("::") {
        Some((path, name)) => (path, name),
        None => (component_id, ""),
    };
    let name = if name.is_empty() { component_id } else { name };
    Node::new(component_id, name, "class", rel_path, rel_path)
}

fn make_session(
    store: &SessionStore,
    tmp_path: &Path,
    component_ids: &[&str],
    leaf_nodes: Option<&[&str]>,
) -> SessionHandle {
    let components: IndexMap<String, Node> = component_ids
        .iter()
        .map(|cid| (cid.to_string(), make_node(cid)))
        .collect();
    let leaf_nodes: Vec<String> = leaf_nodes
        .unwrap_or(component_ids)
        .iter()
        .map(|s| s.to_string())
        .collect();
    let dir = tmp_path.to_string_lossy().to_string();
    let session = store.create(&dir, &dir, components, leaf_nodes, None);
    let session_id = session.session_id();
    session.lock().workspace =
        Some(SessionWorkspace::new(tmp_path, &session_id).expect("SessionWorkspace"));
    session
}

fn as_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not a JSON object: {other}"),
    }
}

fn save(tree: Value, session: &SessionHandle, store: &SessionStore) -> Value {
    let arguments = as_map(json!({"session_id": session.session_id(), "module_tree": tree}));
    let result = handle_save_module_tree(&arguments, store)
        .unwrap_or_else(|e| panic!("handle_save_module_tree: {}: {}", e.class_name(), e));
    serde_json::from_str(&result).expect("a JSON answer")
}

fn read_validation_file(session: &SessionHandle) -> Value {
    let root = session
        .lock()
        .workspace
        .as_ref()
        .expect("session.workspace is not None")
        .root
        .clone();
    let validation_path = root.join("module_tree_validation.json");
    assert!(
        validation_path.exists(),
        "module_tree_validation.json not written"
    );
    serde_json::from_str(&std::fs::read_to_string(validation_path).expect("read")).expect("json")
}

fn has_key(value: &Value, key: &str) -> bool {
    value.as_object().expect("a JSON object").contains_key(key)
}

/// `needle in value` for a text value (a missing key is a KeyError in the source).
fn text_contains(value: &Value, key: &str, needle: &str) -> bool {
    match value.get(key) {
        Some(Value::String(text)) => text.contains(needle),
        other => panic!("result[{key:?}] is not a str: {other:?}"),
    }
}

fn tmp_dir() -> tempfile::TempDir {
    tempfile::TempDir::new().expect("temp dir")
}

#[test]
fn test_valid_tree_no_gaps() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let ids = ["src/a.py::A", "src/b.py::B", "src/c.py::C"];
    let session = make_session(&store, tmp.path(), &ids, None);
    let tree = json!({
        "core": {"components": ["src/a.py::A"]},
        "utils": {"components": ["src/b.py::B", "src/c.py::C"]},
    });

    let result = save(tree, &session, &store);

    assert_eq!(result["status"], json!("saved"));
    assert_eq!(result["module_count"], json!(2));
    assert_eq!(result["validation"]["unmatched_ids"], json!([]));
    assert_eq!(result["validation"]["unmatched_count"], json!(0));
    assert_eq!(result["validation"]["unmatched_truncated"], json!(false));
    assert_eq!(result["validation"]["leftover_component_count"], json!(0));
    assert_eq!(result["validation"]["leftover_truncated"], json!(false));
    assert!(!has_key(&result, "warning"), "{result}");
    assert!(!has_key(&result, "note"), "{result}");

    let validation = read_validation_file(&session);
    assert_eq!(validation["unmatched_ids"], json!([]));
    assert_eq!(validation["leftover_component_ids"], json!([]));
}

#[test]
fn test_orphaned_id_reported_but_saved() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let ids = ["src/a.py::A", "src/b.py::B"];
    let session = make_session(&store, tmp.path(), &ids, None);
    let tree = json!({
        "core": {"components": ["src/a.py::A", "src/a.py::Typo"]},
        "utils": {"components": ["src/b.py::B"]},
    });

    let result = save(tree, &session, &store);

    assert_eq!(result["status"], json!("saved"));
    assert_eq!(
        result["validation"]["unmatched_ids"],
        json!(["src/a.py::Typo"])
    );
    assert_eq!(result["validation"]["unmatched_count"], json!(1));
    assert_eq!(result["validation"]["leftover_component_count"], json!(0));
    assert!(
        text_contains(&result, "warning", "src/a.py::Typo"),
        "{result}"
    );
    assert!(!has_key(&result, "note"), "{result}");

    let validation = read_validation_file(&session);
    assert_eq!(validation["unmatched_ids"], json!(["src/a.py::Typo"]));
    assert_eq!(validation["leftover_component_ids"], json!([]));
}

#[test]
fn test_unassigned_leaf_candidates_flagged_as_note() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let ids = ["src/a.py::A", "src/b.py::B"];
    let session = make_session(&store, tmp.path(), &ids, None);
    let tree = json!({
        "core": {"components": ["src/a.py::A"]},
    });

    let result = save(tree, &session, &store);

    assert_eq!(result["status"], json!("saved"));
    assert_eq!(result["validation"]["unmatched_ids"], json!([]));
    assert_eq!(result["validation"]["leftover_component_count"], json!(1));
    assert!(
        result["validation"]["leftover_component_ids"]
            .as_array()
            .expect("leftover_component_ids is a list")
            .contains(&json!("src/b.py::B")),
        "{result}"
    );
    assert!(!has_key(&result, "warning"), "{result}");
    assert!(text_contains(&result, "note", "src/b.py::B"), "{result}");

    let validation = read_validation_file(&session);
    assert_eq!(validation["leftover_component_ids"], json!(["src/b.py::B"]));
}

#[test]
fn test_nested_children_validated() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let ids = ["src/a.py::A", "src/b.py::B"];
    let session = make_session(&store, tmp.path(), &ids, None);
    let tree = json!({
        "root": {
            "components": ["src/a.py::A"],
            "children": {
                "child": {"components": ["src/b.py::B", "src/missing.py::X"]},
            },
        },
    });

    let result = save(tree, &session, &store);

    assert_eq!(result["status"], json!("saved"));
    assert_eq!(
        result["validation"]["unmatched_ids"],
        json!(["src/missing.py::X"])
    );
    assert_eq!(result["validation"]["unmatched_count"], json!(1));
    assert_eq!(result["validation"]["leftover_component_count"], json!(0));
    assert!(
        text_contains(&result, "warning", "src/missing.py::X"),
        "{result}"
    );
}

#[test]
fn test_non_leaf_component_not_flagged_as_leftover() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let ids = ["src/a.py::A", "src/b.py::B"];
    let session = make_session(&store, tmp.path(), &ids, Some(&["src/a.py::A"]));
    let tree = json!({
        "core": {"components": ["src/a.py::A"]},
    });

    let result = save(tree, &session, &store);

    assert_eq!(result["status"], json!("saved"));
    assert_eq!(result["validation"]["unmatched_ids"], json!([]));
    assert_eq!(result["validation"]["leftover_component_count"], json!(0));
    assert!(!has_key(&result, "warning"), "{result}");
    assert!(!has_key(&result, "note"), "{result}");
}

#[test]
fn test_leftover_counts_only_leaf_candidates() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let ids = ["src/a.py::A", "src/b.py::B", "src/c.py::C"];
    let session = make_session(
        &store,
        tmp.path(),
        &ids,
        Some(&["src/a.py::A", "src/b.py::B"]),
    );
    let tree = json!({
        "core": {"components": ["src/a.py::A"]},
    });

    let result = save(tree, &session, &store);

    assert_eq!(result["validation"]["leftover_component_count"], json!(1));
    assert_eq!(
        result["validation"]["leftover_component_ids"],
        json!(["src/b.py::B"])
    );
    assert!(text_contains(&result, "note", "src/b.py::B"), "{result}");
}

#[test]
fn test_multiple_unmatched_and_leftover() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let ids = ["src/a.py::A", "src/b.py::B", "src/c.py::C"];
    let session = make_session(&store, tmp.path(), &ids, None);
    let tree = json!({
        "core": {"components": ["src/a.py::A", "src/typo.py::T1", "src/typo.py::T2"]},
    });

    let result = save(tree, &session, &store);

    assert_eq!(result["status"], json!("saved"));
    assert_eq!(
        result["validation"]["unmatched_ids"],
        json!(["src/typo.py::T1", "src/typo.py::T2"])
    );
    assert_eq!(result["validation"]["unmatched_count"], json!(2));
    assert_eq!(result["validation"]["leftover_component_count"], json!(2));
    assert_eq!(
        result["validation"]["leftover_component_ids"],
        json!(["src/b.py::B", "src/c.py::C"])
    );
    assert!(
        text_contains(&result, "warning", "src/typo.py::T1"),
        "{result}"
    );
    assert!(text_contains(&result, "note", "src/b.py::B"), "{result}");
}

#[test]
fn test_id_lists_capped_in_response() {
    let tmp = tmp_dir();
    let store = SessionStore::new();
    let leaf_ids: Vec<String> = (0..25).map(|i| format!("src/l{i}.py::L{i}")).collect();
    let leaf_refs: Vec<&str> = leaf_ids.iter().map(String::as_str).collect();
    let session = make_session(&store, tmp.path(), &leaf_refs, None);
    let typo_ids: Vec<String> = (0..25).map(|i| format!("src/x{i}.py::X{i}")).collect();
    let tree = json!({
        "mod": {"components": typo_ids},
    });

    let result = save(tree, &session, &store);

    let validation = &result["validation"];
    assert_eq!(validation["unmatched_count"], json!(25));
    assert_eq!(
        validation["unmatched_ids"]
            .as_array()
            .expect("a list")
            .len(),
        20
    );
    assert_eq!(validation["unmatched_truncated"], json!(true));
    assert_eq!(validation["leftover_component_count"], json!(25));
    assert_eq!(
        validation["leftover_component_ids"]
            .as_array()
            .expect("a list")
            .len(),
        20
    );
    assert_eq!(validation["leftover_truncated"], json!(true));
    assert!(
        text_contains(&result, "warning", "module_tree_validation.json"),
        "{result}"
    );
    assert!(
        text_contains(&result, "note", "module_tree_validation.json"),
        "{result}"
    );

    let full = read_validation_file(&session);
    assert_eq!(full["unmatched_ids"].as_array().expect("a list").len(), 25);
    assert_eq!(
        full["leftover_component_ids"]
            .as_array()
            .expect("a list")
            .len(),
        25
    );
}

#[test]
fn test_missing_session_errors() {
    let store = SessionStore::new();
    let arguments = as_map(json!({"session_id": "nope", "module_tree": {}}));
    let result: Value = serde_json::from_str(
        &handle_save_module_tree(&arguments, &store)
            .unwrap_or_else(|e| panic!("handle_save_module_tree: {}: {}", e.class_name(), e)),
    )
    .expect("a JSON answer");
    assert!(has_key(&result, "error"), "{result}");
}
