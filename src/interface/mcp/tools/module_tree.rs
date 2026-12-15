//! `codewiki/mcp/tools/module_tree.py`: the tools `save_module_tree` and `get_processing_order`.
//!
//! The IDE agent groups the components into modules with its own model; these tools keep that tree,
//! check its component ids against the analysis and compute the leaf-first order of the pages.

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use crate::docgen::config::{FIRST_MODULE_TREE_FILENAME, MODULE_TREE_FILENAME};
use crate::docgen::doc_layout::{docs_layout, module_doc_relpath};
use crate::interface::mcp::pyvalue::{self, dict, type_name};
use crate::interface::mcp::session::SessionStore;
use crate::py::env::absolute;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::fmt::{repr_str_list, repr_value};
use crate::py::json::{dump_to_file, dumps, DumpOptions};
use crate::py::logging::Logger;
use crate::py::path::{from_text, join, to_text};

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

static LOGGER: Logger = Logger::new("codewiki.mcp.tools.module_tree");

/// `_MAX_IDS_IN_RESPONSE`: the id lists of the answer are cut to this many.
const MAX_IDS_IN_RESPONSE: usize = 20;

/// The ending of a warning whose id list was cut.
const FULL_LIST_NOTE: &str = " ... (see module_tree_validation.json for the full list)";

/// `_cap(ids)`: (the first `MAX_IDS_IN_RESPONSE` ids, whether the list was cut).
fn cap<T: Clone>(ids: &[T]) -> (Vec<T>, bool) {
    if ids.len() <= MAX_IDS_IN_RESPONSE {
        (ids.to_vec(), false)
    } else {
        (ids[..MAX_IDS_IN_RESPONSE].to_vec(), true)
    }
}

/// `_get_processing_order(module_tree, parent_path, layout)`: every module, children before their
/// parent, in tree order, with the page path it gets in `layout`.
fn get_processing_order(
    module_tree: &Value,
    parent_path: &[String],
    layout: &str,
) -> Result<Vec<Value>, AnyError> {
    let mut order = Vec::new();
    collect_order(module_tree, parent_path, layout, &mut order)?;
    Ok(order)
}

fn collect_order(
    tree: &Value,
    path: &[String],
    layout: &str,
    order: &mut Vec<Value>,
) -> Result<(), AnyError> {
    crate::py::recursion::frame(|| {
        for (module_name, module_info) in dict(tree, "items")? {
            let mut current_path = path.to_vec();
            current_path.push(module_name.clone());
            let info = dict(module_info, "get")?;
            let components = info.get("components").cloned().unwrap_or_else(|| json!([]));
            match info.get("children") {
                Some(children @ Value::Object(map)) if !map.is_empty() => {
                    collect_order(children, &current_path, layout, order)?;
                    let names: Vec<&String> = map.keys().collect();
                    order.push(json!({
                        "module": module_name,
                        "path": current_path,
                        "is_leaf": false,
                        "doc_path": module_doc_relpath(&current_path, Some(layout)),
                        "children": names,
                        "components": components,
                    }));
                }
                _ => {
                    order.push(json!({
                        "module": module_name,
                        "path": current_path,
                        "is_leaf": true,
                        "doc_path": module_doc_relpath(&current_path, Some(layout)),
                        "components": components,
                    }));
                }
            }
        }
        Ok(())
    })
}

/// What `_collect_component_ids` gathers: Python's set of hashable ids, split in the str ids and
/// the others (int, float, bool, None), each kept once by Python's `==` (`1 == 1.0 == True`), the
/// first one seen staying.
#[derive(Default, Debug)]
struct CollectedIds {
    strs: BTreeSet<String>,
    others: Vec<Value>,
}

impl CollectedIds {
    fn insert(&mut self, id: Value) {
        match id {
            Value::String(s) => {
                self.strs.insert(s);
            }
            other => {
                if !self.others.iter().any(|seen| py_eq(seen, &other)) {
                    self.others.push(other);
                }
            }
        }
    }
}

/// A number of Python's tower (bool, int, float) as an exact int when it is one, else as a float.
enum Num {
    Int(i128),
    Float(f64),
}

fn as_num(value: &Value) -> Option<Num> {
    match value {
        Value::Bool(b) => Some(Num::Int(i128::from(*b))),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Num::Int(i128::from(i)))
            } else if let Some(u) = n.as_u64() {
                Some(Num::Int(i128::from(u)))
            } else {
                n.as_f64().map(Num::Float)
            }
        }
        _ => None,
    }
}

/// Python's `a < b` between two numbers (as an ordering; NaN is never less nor greater).
fn num_cmp(a: &Num, b: &Num) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => x.cmp(y),
        (Num::Int(x), Num::Float(y)) => (*x as f64).partial_cmp(y).unwrap_or(Ordering::Equal),
        (Num::Float(x), Num::Int(y)) => x.partial_cmp(&(*y as f64)).unwrap_or(Ordering::Equal),
        (Num::Float(x), Num::Float(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
    }
}

/// Python's `a == b` of two ids that are no str.
fn py_eq(a: &Value, b: &Value) -> bool {
    match (as_num(a), as_num(b)) {
        (Some(x), Some(y)) => num_cmp(&x, &y) == std::cmp::Ordering::Equal,
        _ => a.is_null() && b.is_null(),
    }
}

/// `_collect_component_ids(module_tree)`: every component id of the tree, nested children too.
fn collect_component_ids(module_tree: &Value) -> Result<CollectedIds, AnyError> {
    let mut collected = CollectedIds::default();
    walk_ids(module_tree, &mut collected)?;
    Ok(collected)
}

fn walk_ids(tree: &Value, collected: &mut CollectedIds) -> Result<(), AnyError> {
    crate::py::recursion::frame(|| {
        for module_info in dict(tree, "values")?.values() {
            let info = dict(module_info, "get")?;
            // ids.update(module_info.get("components", []) or [])
            if let Some(components) = info.get("components").filter(|v| pyvalue::truthy(v)) {
                for id in pyvalue::iterate(components)? {
                    if let Some(error) = pyvalue::unhashable(&id) {
                        return Err(error.into());
                    }
                    collected.insert(id);
                }
            }
            if let Some(children @ Value::Object(_)) = info.get("children") {
                walk_ids(children, collected)?;
            }
        }
        Ok(())
    })
}

/// `TypeError` of `sorted()` on two ids that cannot be compared.
fn not_comparable(a: &str, b: &str) -> AnyError {
    BuiltinError::TypeError(format!(
        "'<' not supported between instances of '{a}' and '{b}'"
    ))
    .into()
}

/// `sorted(assigned - known_ids)`: the str ids the analysis does not know and every id that is no
/// str (a str never equals one). A mix of str and no-str ids, or None next to another id, cannot
/// be sorted (TypeError); numbers sort by value.
fn sorted_unmatched(
    assigned: &CollectedIds,
    known_ids: &BTreeSet<String>,
) -> Result<Vec<Value>, AnyError> {
    let strs: Vec<Value> = assigned
        .strs
        .difference(known_ids)
        .map(|id| Value::String(id.clone()))
        .collect();
    let others = &assigned.others;
    if let Some(other) = others.first() {
        if !strs.is_empty() {
            return Err(not_comparable("str", type_name(other)));
        }
    } else {
        return Ok(strs);
    }
    if others.len() > 1 {
        if let Some(pos) = others.iter().position(Value::is_null) {
            let next = &others[if pos == 0 { 1 } else { 0 }];
            return Err(not_comparable(type_name(next), "NoneType"));
        }
    }
    let mut sorted = others.clone();
    sorted.sort_by(|a, b| match (as_num(a), as_num(b)) {
        (Some(x), Some(y)) => num_cmp(&x, &y),
        _ => std::cmp::Ordering::Equal,
    });
    Ok(sorted)
}

/// `_validate_module_tree(module_tree, known_ids, candidate_ids)`: (ids of the tree that the
/// analysis does not know, candidate ids that no module holds), both sorted.
fn validate_module_tree(
    module_tree: &Value,
    known_ids: &BTreeSet<String>,
    candidate_ids: &BTreeSet<String>,
) -> Result<(Vec<Value>, Vec<String>), AnyError> {
    let assigned = collect_component_ids(module_tree)?;
    let unmatched = sorted_unmatched(&assigned, known_ids)?;
    let leftover = candidate_ids.difference(&assigned.strs).cloned().collect();
    Ok((unmatched, leftover))
}

/// The tool `save_module_tree`.
pub fn handle_save_module_tree(arguments: &Args, store: &SessionStore) -> Result<String, AnyError> {
    let session = match store.lookup(arguments)? {
        Ok(session) => session,
        Err(answer) => return Ok(answer),
    };
    let module_tree = pyvalue::item(arguments, "module_tree")?;
    let (session_id, output_dir, components, leaf_nodes, workspace) = {
        let state = session.lock();
        (
            state.session_id.clone(),
            state.output_dir.clone(),
            state.components.clone(),
            state.leaf_nodes.clone(),
            state.workspace.clone(),
        )
    };
    let known_ids: BTreeSet<String> = components.keys().cloned().collect();
    let candidate_ids: BTreeSet<String> = leaf_nodes.into_iter().collect();

    let first_path = join(&output_dir, &[FIRST_MODULE_TREE_FILENAME]);
    let working_path = join(&output_dir, &[MODULE_TREE_FILENAME]);

    crate::py::fs::makedirs(&from_text(&output_dir), true)?;
    let options = DumpOptions::indent(2).unicode();
    dump_to_file(&from_text(&first_path), module_tree, &options)?;
    dump_to_file(&from_text(&working_path), module_tree, &options)?;

    // The session's field is an object: a tree of another shape (an error just below) leaves it empty.
    session.lock().module_tree = module_tree.as_object().cloned().unwrap_or_default();

    let (unmatched_ids, leftover_ids) =
        validate_module_tree(module_tree, &known_ids, &candidate_ids)?;
    if let Some(workspace) = &workspace {
        let full_validation = json!({
            "unmatched_ids": unmatched_ids,
            "unmatched_count": unmatched_ids.len(),
            "leftover_component_ids": leftover_ids,
            "leftover_component_count": leftover_ids.len(),
        });
        workspace.write_json("module_tree_validation.json", &full_validation)?;
    }

    let (unmatched_capped, unmatched_truncated) = cap(&unmatched_ids);
    let (leftover_capped, leftover_truncated) = cap(&leftover_ids);
    let validation = json!({
        "unmatched_ids": unmatched_capped,
        "unmatched_count": unmatched_ids.len(),
        "unmatched_truncated": unmatched_truncated,
        "leftover_component_ids": leftover_capped,
        "leftover_component_count": leftover_ids.len(),
        "leftover_truncated": leftover_truncated,
    });

    let mut warning = String::new();
    if !unmatched_ids.is_empty() {
        warning = format!(
            "{} component id(s) in the module tree do not exist in the analysis index and will be \
             omitted from docs: {}",
            unmatched_ids.len(),
            repr_value(&Value::Array(unmatched_capped.clone()))
        );
        if unmatched_truncated {
            warning.push_str(FULL_LIST_NOTE);
        }
        LOGGER.warning(&format!(
            "save_module_tree for session {session_id}: {warning}"
        ));
    }

    let mut note = String::new();
    if !leftover_ids.is_empty() {
        note = format!(
            "{} clustering candidate component(s) are not assigned to any module and will receive \
             no documentation: {}",
            leftover_ids.len(),
            repr_str_list(&leftover_capped)
        );
        if leftover_truncated {
            note.push_str(FULL_LIST_NOTE);
        }
        LOGGER.info(&format!(
            "save_module_tree for session {session_id}: {note}"
        ));
    }

    let order = get_processing_order(module_tree, &[], docs_layout(&output_dir))?;
    let order_file = match &workspace {
        Some(workspace) => Some(to_text(
            &workspace.write_json("processing_order.json", &Value::Array(order))?,
        )),
        None => None,
    };

    let mut result = Map::new();
    result.insert("status".into(), json!("saved"));
    result.insert("module_count".into(), json!(pyvalue::len(module_tree)?));
    result.insert("tree_path".into(), json!(working_path));
    result.insert("first_tree_path".into(), json!(first_path));
    result.insert("processing_order_file".into(), json!(order_file));
    result.insert("validation".into(), validation);
    result.insert(
        "hint".into(),
        json!(
            "Read the processing_order.json file for the leaf-first generation order. \
             Process leaf modules first (is_leaf=true), then parent modules. \
             For each leaf module: get_prompt('system_leaf') + read_code_components + write_doc_file. \
             For each parent module: get_prompt('overview_module') + write_doc_file. \
             Save each module's page at its doc_path (sub-folders are created automatically) \
             and link pages with paths relative to the linking page."
        ),
    );
    if !warning.is_empty() {
        result.insert("warning".into(), json!(warning));
    }
    if !note.is_empty() {
        result.insert("note".into(), json!(note));
    }
    Ok(dumps(
        &Value::Object(result),
        &DumpOptions::indent(2).unicode(),
    ))
}

/// The tool `get_processing_order`.
pub fn handle_get_processing_order(
    arguments: &Args,
    store: &SessionStore,
) -> Result<String, AnyError> {
    let session = match store.lookup(arguments)? {
        Ok(session) => session,
        Err(answer) => return Ok(answer),
    };
    let (session_id, output_dir, cached_tree, workspace) = {
        let state = session.lock();
        (
            state.session_id.clone(),
            state.output_dir.clone(),
            state.module_tree.clone(),
            state.workspace.clone(),
        )
    };

    let module_tree = if !cached_tree.is_empty() {
        Value::Object(cached_tree)
    } else {
        let tree_path = from_text(&join(&output_dir, &[MODULE_TREE_FILENAME]));
        if !absolute(&tree_path).exists() {
            return Ok(pyvalue::error_json(
                "Module tree not found. Call save_module_tree first.",
            ));
        }
        let loaded = crate::py::json::load_file(&tree_path)?;
        if let Value::Object(map) = &loaded {
            session.lock().module_tree = map.clone();
        }
        loaded
    };

    let order = get_processing_order(&module_tree, &[], docs_layout(&output_dir))?;
    let order_file = match &workspace {
        Some(workspace) => Some(to_text(
            &workspace.write_json("processing_order.json", &Value::Array(order))?,
        )),
        None => None,
    };

    let result = json!({
        "session_id": session_id,
        "module_count": pyvalue::len(&module_tree)?,
        "processing_order_file": order_file,
        "hint": "Read the processing_order.json file for the full leaf-first order.",
    });
    Ok(dumps(&result, &DumpOptions::indent(2).unicode()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_cap() {
        let twenty: Vec<String> = (0..20).map(|i| format!("id{i}")).collect();
        assert_eq!(cap(&twenty), (twenty.clone(), false));
        let twenty_five: Vec<String> = (0..25).map(|i| format!("id{i}")).collect();
        assert_eq!(cap(&twenty_five), (twenty_five[..20].to_vec(), true));
    }

    #[test]
    fn test_validate_module_tree() {
        let tree = json!({
            "a": {"components": ["z.py::Z", "x.py::X"], "children": {
                "b": {"components": ["ghost::G", "y.py::Y"]},
            }},
            "c": {"components": ["another_ghost::A"]},
        });
        let known = set(&["x.py::X", "y.py::Y", "z.py::Z", "w.py::W", "v.py::V"]);
        let candidates = set(&["x.py::X", "w.py::W", "v.py::V"]);
        let (unmatched, leftover) =
            validate_module_tree(&tree, &known, &candidates).expect("no error");
        assert_eq!(
            unmatched,
            vec![json!("another_ghost::A"), json!("ghost::G")]
        );
        // y.py::Y and z.py::Z are known but no candidates: never leftover.
        assert_eq!(leftover, ids(&["v.py::V", "w.py::W"]));

        let (unmatched, leftover) =
            validate_module_tree(&json!({}), &known, &BTreeSet::new()).expect("no error");
        assert!(unmatched.is_empty() && leftover.is_empty());
    }

    #[test]
    fn test_collect_component_ids_shapes() {
        assert_eq!(
            collect_component_ids(&json!({"m": {"components": null}}))
                .expect("ok")
                .strs,
            set(&[])
        );
        assert_eq!(
            collect_component_ids(&json!({"m": {}})).expect("ok").strs,
            set(&[])
        );
        assert_eq!(
            collect_component_ids(&json!({"m": {"components": "ab"}}))
                .expect("ok")
                .strs,
            set(&["a", "b"])
        );
        assert_eq!(
            collect_component_ids(&json!({"m": {"components": 5}}))
                .err()
                .map(|e| e.to_string()),
            Some("'int' object is not iterable".to_string())
        );
        assert_eq!(
            collect_component_ids(&json!({"m": []}))
                .err()
                .map(|e| e.to_string()),
            Some("'list' object has no attribute 'get'".to_string())
        );
        assert_eq!(
            collect_component_ids(&json!([]))
                .err()
                .map(|e| e.to_string()),
            Some("'list' object has no attribute 'values'".to_string())
        );
        assert_eq!(
            collect_component_ids(&json!({"m": {"components": ["a"], "children": ["x"]}}))
                .expect("ok")
                .strs,
            set(&["a"])
        );
        assert_eq!(
            collect_component_ids(
                &json!({"m": {"components": ["a"], "children": {"n": {"components": ["b"]}}}})
            )
            .expect("ok")
            .strs,
            set(&["a", "b"])
        );
        assert_eq!(
            collect_component_ids(&json!({"m": {"components": [["a"]]}}))
                .err()
                .map(|e| e.to_string()),
            Some("unhashable type: 'list'".to_string())
        );
        // ids that are no str are kept (once by `==`); only sorting a mix with str ids fails
        let mixed = collect_component_ids(
            &json!({"m": {"components": ["a", 3, 3.0, true, 1, null, null]}}),
        )
        .expect("ok");
        assert_eq!(mixed.strs, set(&["a"]));
        assert_eq!(mixed.others, vec![json!(3), json!(true), Value::Null]);
        let none = BTreeSet::new();
        assert_eq!(
            validate_module_tree(&json!({"m": {"components": ["a", 3]}}), &none, &none)
                .err()
                .map(|e| e.to_string()),
            Some("'<' not supported between instances of 'str' and 'int'".to_string())
        );
        let known = set(&["a"]);
        let (unmatched, leftover) = validate_module_tree(
            &json!({"m": {"components": ["a", 7, 5, 2.5, 7]}}),
            &known,
            &set(&["a", "b"]),
        )
        .expect("no error");
        assert_eq!(unmatched, vec![json!(2.5), json!(5), json!(7)]);
        assert_eq!(leftover, ids(&["b"]));
        let (unmatched, _) =
            validate_module_tree(&json!({"m": {"components": [null]}}), &known, &none)
                .expect("no error");
        assert_eq!(unmatched, vec![Value::Null]);
    }
}
