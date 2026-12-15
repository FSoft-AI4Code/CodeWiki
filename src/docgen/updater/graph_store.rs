//! The saved dependency graph (find, snapshot, prune, load, save).
//! Port of `codewiki/src/be/updater/graph_store.py`.
//!
//! `DependencyGraphBuilder.build_dependency_graph` writes the graph to
//! `<output>/temp/dependency_graphs/<repo>_dependency_graph.json` and overwrites it on every run. The
//! updater therefore copies the previous graph aside before the new graph is built, then loads that copy.

use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::py;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::json::DumpOptions;
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.graph_store");

pub const PREV_SUFFIX: &str = ".prev.json";

/// The name Python's `os.path` functions see, as a path on the disk (decision `seams`).
fn disk_path(text: &str) -> PathBuf {
    py::env::absolute(&py::path::from_text(text))
}

fn is_dir(text: &str) -> bool {
    std::fs::metadata(disk_path(text))
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

fn exists(text: &str) -> bool {
    std::fs::metadata(disk_path(text)).is_ok()
}

/// `os.path.getmtime` as Python's float; a file that cannot be read counts as the oldest.
fn mtime(text: &str) -> f64 {
    std::fs::metadata(disk_path(text))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => Some(d.as_secs_f64()),
            Err(e) => Some(-e.duration().as_secs_f64()),
        })
        .unwrap_or(f64::NEG_INFINITY)
}

/// basename of the normalised path, every character that is not `str.isalnum` made `_`.
pub fn sanitize_repo_name(repo_path: &str) -> String {
    let repo_name = py::path::basename(&py::path::normpath(repo_path));
    repo_name
        .chars()
        .map(|c| {
            let mut buf = [0u8; 4];
            if py::text::is_alnum(c.encode_utf8(&mut buf)) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `<dir>/<repo>_dependency_graph.json` (os.path.join).
pub fn graph_file_path(dependency_graph_dir: &str, repo_path: &str) -> String {
    let file = format!("{}_dependency_graph.json", sanitize_repo_name(repo_path));
    py::path::join(dependency_graph_dir, &[&file])
}

/// graph_file_path without `.json`, plus PREV_SUFFIX.
pub fn prev_graph_path(dependency_graph_dir: &str, repo_path: &str) -> String {
    let path = graph_file_path(dependency_graph_dir, repo_path);
    let keep = py::text::char_len(&path) as i64 - ".json".len() as i64;
    format!(
        "{}{}",
        py::text::slice(&path, None, Some(keep)),
        PREV_SUFFIX
    )
}

/// The `*_dependency_graph.json` files of the folder (joined paths), sorted; `[]` when it is no folder
/// (and, a stated limit, when it cannot be listed). `.prev.json` is not one.
pub fn list_graph_files(dependency_graph_dir: &str) -> Vec<String> {
    if !is_dir(dependency_graph_dir) {
        return Vec::new();
    }
    let names = match py::fs::listdir(&py::path::from_text(dependency_graph_dir)) {
        Ok(names) => names,
        Err(_) => return Vec::new(),
    };
    let mut files: Vec<String> = names
        .iter()
        .filter(|f| f.ends_with("_dependency_graph.json"))
        .map(|f| py::path::join(dependency_graph_dir, &[f.as_str()]))
        .collect();
    files.sort();
    files
}

/// None when there is no graph file; the one file; with several the newest by mtime (the first of equals
/// in sorted order), with a warning that names the choice.
pub fn find_any_graph_file(dependency_graph_dir: &str) -> Option<String> {
    let candidates = list_graph_files(dependency_graph_dir);
    if candidates.len() <= 1 {
        return candidates.into_iter().next();
    }
    let mut newest = &candidates[0];
    let mut newest_time = mtime(newest);
    for candidate in &candidates[1..] {
        let time = mtime(candidate);
        if time > newest_time {
            newest = candidate;
            newest_time = time;
        }
    }
    let names: Vec<String> = candidates.iter().map(|c| py::path::basename(c)).collect();
    LOGGER.warning(&format!(
        "Several dependency graphs found in {}; using the newest ({}) as the previous graph. Candidates: {}",
        dependency_graph_dir,
        py::path::basename(newest),
        names.join(", "),
    ));
    Some(newest.clone())
}

/// Deletes the graph files other than `keep` (compared as abspath texts); returns the removed paths.
pub fn prune_superseded_graphs(
    dependency_graph_dir: &str,
    keep: &str,
) -> Result<Vec<String>, AnyError> {
    let mut removed = Vec::new();
    let keep_abs = py::path::abspath(keep);
    for path in list_graph_files(dependency_graph_dir) {
        if py::path::abspath(&path) != keep_abs {
            py::fs::remove(&py::path::from_text(&path))?;
            removed.push(path);
        }
    }
    if !removed.is_empty() {
        let names: Vec<String> = removed.iter().map(|r| py::path::basename(r)).collect();
        LOGGER.info(&format!(
            "Removed superseded dependency graph(s): {}",
            names.join(", ")
        ));
    }
    Ok(removed)
}

/// Copies the previous build's graph to `*.prev.json`; Ok(None) when there is none.
pub fn snapshot_old_graph(
    dependency_graph_dir: &str,
    repo_path: &str,
) -> Result<Option<String>, AnyError> {
    let mut src = Some(graph_file_path(dependency_graph_dir, repo_path));
    if !src.as_deref().is_some_and(exists) {
        src = find_any_graph_file(dependency_graph_dir);
    }
    let src = match src {
        Some(src) if exists(&src) => src,
        _ => return Ok(None),
    };
    let dst = prev_graph_path(dependency_graph_dir, repo_path);
    py::fs::copyfile(&py::path::from_text(&src), &py::path::from_text(&dst))?;
    LOGGER.info(&format!("Saved previous dependency graph to {dst}"));
    Ok(Some(dst))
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

/// Python's truth test of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `set(data.get("depends_on") or [])`, as the list pydantic then reads: a text gives its characters, an
/// object its keys; a number or a bool is not iterable and an item that is a list or an object is not
/// hashable (TypeError, as `set()` raises).
fn depends_on_items(value: Option<&Value>) -> Result<Value, BuiltinError> {
    let value = match value {
        Some(v) if truthy(v) => v,
        _ => return Ok(Value::Array(Vec::new())),
    };
    let items: Vec<Value> = match value {
        Value::Array(items) => items.clone(),
        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        Value::Object(map) => map.keys().map(|k| Value::String(k.clone())).collect(),
        other => {
            return Err(BuiltinError::TypeError(format!(
                "'{}' object is not iterable",
                type_name(other)
            )))
        }
    };
    let mut unique: Vec<Value> = Vec::new();
    for item in items {
        if matches!(item, Value::Array(_) | Value::Object(_)) {
            return Err(BuiltinError::TypeError(format!(
                "unhashable type: '{}'",
                type_name(&item)
            )));
        }
        if !unique.contains(&item) {
            unique.push(item);
        }
    }
    Ok(Value::Array(unique))
}

/// Reads a saved graph into Nodes by id, in file order.
pub fn load_graph(path: &str) -> Result<IndexMap<String, Node>, AnyError> {
    let raw = py::json::load_file(&py::path::from_text(path))?;
    let entries = match &raw {
        Value::Object(map) => map,
        other => {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'items'",
                type_name(other)
            ))
            .into())
        }
    };
    let mut graph = IndexMap::new();
    for (cid, data) in entries {
        let Value::Object(data) = data else { continue };
        let mut data: Map<String, Value> = data.clone();
        let deps = depends_on_items(data.get("depends_on"))?;
        data.insert("depends_on".to_string(), deps);
        if !data.contains_key("id") {
            data.insert("id".to_string(), Value::String(cid.clone()));
        }
        let node = Node::model_validate(&Value::Object(data))?;
        graph.insert(cid.clone(), node);
    }
    Ok(graph)
}

/// Writes the graph in the shape of the analysis's `save_dependency_graph`.
pub fn save_graph(graph: &IndexMap<String, Node>, path: &str) -> Result<(), AnyError> {
    let mut result = Map::new();
    for (cid, node) in graph {
        result.insert(cid.clone(), node.model_dump());
    }
    let dir = py::path::dirname(path);
    let dir = if dir.is_empty() { ".".to_string() } else { dir };
    py::fs::makedirs(&py::path::from_text(&dir), true)?;
    py::json::dump_to_file(
        &py::path::from_text(path),
        &Value::Object(result),
        &DumpOptions::indent(2).unicode(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// A fresh folder, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(py::fs::mkdtemp("graph_store_test_").expect("mkdtemp"))
        }
        fn text(&self) -> String {
            py::path::to_text(&self.0)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = py::fs::rmtree(&self.0, true);
        }
    }

    fn write_graph(d: &str, name: &str, payload: &str) -> String {
        let path = py::path::join(d, &[&format!("{name}_dependency_graph.json")]);
        std::fs::write(py::path::from_text(&path), payload).expect("write");
        path
    }

    fn read_json(path: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(py::path::from_text(path)).expect("read"))
            .expect("json")
    }

    #[test]
    fn test_graph_file_names_are_sanitized() {
        assert_eq!(sanitize_repo_name("/repos/rq3-svelte-w1/"), "rq3_svelte_w1");
        assert_eq!(sanitize_repo_name("/repos/café.app"), "café_app");
        assert_eq!(
            graph_file_path("/out/dg", "/repos/rq3-svelte-w1"),
            "/out/dg/rq3_svelte_w1_dependency_graph.json"
        );
        assert_eq!(
            prev_graph_path("/out/dg", "/repos/rq3-svelte-w1"),
            "/out/dg/rq3_svelte_w1_dependency_graph.prev.json"
        );
        assert_eq!(
            list_graph_files("/no/such/folder/at/all"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn test_single_candidate_is_used_whatever_its_name() {
        let tmp = TempDir::new();
        let d = tmp.text();
        let old = write_graph(&d, "rq3_svelte_anchor", r#"{"a": 1}"#);
        assert_eq!(find_any_graph_file(&d), Some(old));
        let prev = snapshot_old_graph(&d, "/repos/rq3-svelte-w1").expect("snapshot");
        let prev = prev.expect("a snapshot");
        assert!(prev.ends_with("rq3_svelte_w1_dependency_graph.prev.json"));
        assert_eq!(read_json(&prev), serde_json::json!({"a": 1}));
    }

    #[test]
    fn test_several_candidates_pick_newest_not_none() {
        let tmp = TempDir::new();
        let d = tmp.text();
        let older = write_graph(&d, "rq3_svelte_anchor", r#"{"rev": "anchor"}"#);
        let newer = write_graph(&d, "rq3_svelte_w1", r#"{"rev": "w1"}"#);
        let file = std::fs::File::options()
            .write(true)
            .open(py::path::from_text(&older))
            .expect("open");
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .expect("utime");
        drop(file);
        let capture = py::logging::capture();
        assert_eq!(find_any_graph_file(&d), Some(newer));
        assert!(capture.text().contains(
            "using the newest (rq3_svelte_w1_dependency_graph.json) as the previous graph. Candidates: \
             rq3_svelte_anchor_dependency_graph.json, rq3_svelte_w1_dependency_graph.json"
        ));
        let prev = snapshot_old_graph(&d, "/repos/rq3-svelte-w2")
            .expect("snapshot")
            .expect("a snapshot");
        assert_eq!(read_json(&prev), serde_json::json!({"rev": "w1"}));
    }

    #[test]
    fn test_prev_snapshots_are_not_candidates() {
        let tmp = TempDir::new();
        let d = tmp.text();
        write_graph(&d, "rq3_svelte_w1", r#"{"rev": "w1"}"#);
        let prev = py::path::join(&d, &["rq3_svelte_w1_dependency_graph.prev.json"]);
        std::fs::write(py::path::from_text(&prev), r#"{"rev": "anchor"}"#).expect("write");
        let found = find_any_graph_file(&d).expect("a graph");
        assert!(found.ends_with("rq3_svelte_w1_dependency_graph.json"));
    }

    #[test]
    fn test_prune_keeps_current_and_prev_only() {
        let tmp = TempDir::new();
        let d = tmp.text();
        write_graph(&d, "rq3_svelte_anchor", "{}");
        write_graph(&d, "rq3_svelte_w1", "{}");
        let current = write_graph(&d, "rq3_svelte_w2", "{}");
        let prev = py::path::join(&d, &["rq3_svelte_w2_dependency_graph.prev.json"]);
        std::fs::write(py::path::from_text(&prev), "{}").expect("write");
        let removed = prune_superseded_graphs(&d, &graph_file_path(&d, "/repos/rq3-svelte-w2"))
            .expect("prune");
        let mut names: Vec<String> = removed.iter().map(|r| py::path::basename(r)).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "rq3_svelte_anchor_dependency_graph.json",
                "rq3_svelte_w1_dependency_graph.json"
            ]
        );
        let mut left = py::fs::listdir(&tmp.0).expect("listdir");
        left.sort();
        assert_eq!(
            left,
            [
                "rq3_svelte_w2_dependency_graph.json",
                "rq3_svelte_w2_dependency_graph.prev.json"
            ]
        );
        assert!(exists(&current));
    }
    /// The text `save_graph` of the old code writes after `load_graph` of the same file.
    #[test]
    fn test_load_graph_then_save_graph_as_the_old_code() {
        let tmp = TempDir::new();
        let d = tmp.text();
        let src = py::path::join(&d, &["g.json"]);
        let payload = r#"{"x.py::a": {"name": "aé", "component_type": "function", "file_path": "/r/x.py", "relative_path": "x.py", "depends_on": "ba"}, "bad": 3, "x.py::b": {"id": "x.py::b", "name": "b", "component_type": "class", "file_path": "/r/x.py", "relative_path": "x.py", "depends_on": null}}"#;
        std::fs::write(py::path::from_text(&src), payload).expect("write");
        let graph = load_graph(&src).expect("load");
        assert_eq!(graph.keys().collect::<Vec<_>>(), ["x.py::a", "x.py::b"]);
        let out = py::path::join(&d, &["out", "g2.json"]);
        save_graph(&graph, &out).expect("save");
        let text = std::fs::read_to_string(py::path::from_text(&out)).expect("read");
        assert_eq!(text, EXPECTED_SAVED);
        for (bad, class, message) in [
            (
                "[1]",
                "AttributeError",
                "'list' object has no attribute 'items'",
            ),
            (
                r#"{"k": {"depends_on": 5}}"#,
                "TypeError",
                "'int' object is not iterable",
            ),
            (
                r#"{"k": {"depends_on": [[1]]}}"#,
                "TypeError",
                "unhashable type: 'list'",
            ),
        ] {
            std::fs::write(py::path::from_text(&src), bad).expect("write");
            let err = load_graph(&src).expect_err(bad);
            assert_eq!(
                (err.class_name(), err.to_string().as_str()),
                (class, message)
            );
        }
    }

    const EXPECTED_SAVED: &str = r#"{
  "x.py::a": {
    "id": "x.py::a",
    "name": "aé",
    "component_type": "function",
    "file_path": "/r/x.py",
    "relative_path": "x.py",
    "depends_on": [
      "a",
      "b"
    ],
    "source_code": null,
    "start_line": 0,
    "end_line": 0,
    "has_docstring": false,
    "docstring": "",
    "parameters": null,
    "node_type": null,
    "base_classes": null,
    "class_name": null,
    "display_name": null,
    "component_id": null,
    "language": null,
    "qualified_name": null,
    "artifact_class": null
  },
  "x.py::b": {
    "id": "x.py::b",
    "name": "b",
    "component_type": "class",
    "file_path": "/r/x.py",
    "relative_path": "x.py",
    "depends_on": [],
    "source_code": null,
    "start_line": 0,
    "end_line": 0,
    "has_docstring": false,
    "docstring": "",
    "parameters": null,
    "node_type": null,
    "base_classes": null,
    "class_name": null,
    "display_name": null,
    "component_id": null,
    "language": null,
    "qualified_name": null,
    "artifact_class": null
  }
}"#;
}
