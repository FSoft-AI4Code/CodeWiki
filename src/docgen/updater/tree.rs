//! Helpers over the module tree (walks, owner maps, edits, lifted dependencies).
//! Port of `codewiki/src/be/updater/tree.py`.
//!
//! Shape: `{name: {"path"?: str, "components": [ids], "children": {...}}}`. A node is a leaf when
//! `children` is missing or empty. The owner of a component is the deepest node that lists it.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::py::exceptions::BuiltinError;
use crate::py::fmt::repr_str;

/// Names from the root: ["core", "auth"].
pub type Path = Vec<String>;

/// Python's `repr` of the tuple: `()`, `('core',)`, `('core', 'auth')`. For every message that prints a path.
pub fn path_repr(path: &[String]) -> String {
    match path {
        [] => "()".to_string(),
        [one] => format!("({},)", repr_str(one)),
        many => {
            let parts: Vec<String> = many.iter().map(|s| repr_str(s)).collect();
            format!("({})", parts.join(", "))
        }
    }
}

/// Python's truth test of a JSON value: false for null, false, 0, 0.0, "", [] and {}.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else {
                n.as_f64().is_some_and(|f| f != 0.0)
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `type(v).__name__` of a JSON value as Python loads it.
fn py_type_name(value: &Value) -> &'static str {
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

/// `children` missing or falsy.
pub fn is_leaf(info: &Map<String, Value>) -> bool {
    info.get("children").is_none_or(|c| !truthy(c))
}

/// The text items of `components` when it is a list, else [].
pub fn components_of(info: &Map<String, Value>) -> Vec<String> {
    match info.get("components") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// The children of a node when they are a non-empty object (the only ones the walks follow).
fn walked_children(info: &Map<String, Value>) -> Option<&Map<String, Value>> {
    match info.get("children") {
        Some(Value::Object(ch)) if !ch.is_empty() => Some(ch),
        _ => None,
    }
}

/// Pre-order walk: (path, info) of every node under `prefix` (`&[]` for the whole tree).
pub fn iter_nodes<'t>(
    tree: &'t Map<String, Value>,
    prefix: &[String],
) -> Vec<(Path, &'t Map<String, Value>)> {
    let mut out = Vec::new();
    // Each stack entry is a level still to walk, with its prefix; the levels are walked in order.
    let mut stack: Vec<(Path, serde_json::map::Iter<'t>)> = vec![(prefix.to_vec(), tree.iter())];
    while let Some((level_prefix, iter)) = stack.last_mut() {
        let Some((name, value)) = iter.next() else {
            stack.pop();
            continue;
        };
        let Value::Object(info) = value else {
            continue;
        };
        let mut path = level_prefix.clone();
        path.push(name.clone());
        out.push((path.clone(), info));
        if let Some(children) = walked_children(info) {
            stack.push((path, children.iter()));
        }
    }
    out
}

pub fn iter_leaves<'t>(tree: &'t Map<String, Value>) -> Vec<(Path, &'t Map<String, Value>)> {
    iter_nodes(tree, &[])
        .into_iter()
        .filter(|(_, info)| is_leaf(info))
        .collect()
}

pub fn leaf_paths(tree: &Map<String, Value>) -> Vec<Path> {
    iter_leaves(tree).into_iter().map(|(p, _)| p).collect()
}

pub fn preorder_paths(tree: &Map<String, Value>) -> Vec<Path> {
    iter_nodes(tree, &[]).into_iter().map(|(p, _)| p).collect()
}

/// The node at `path`; None for an empty path, a name that is not there, or a value that is no object.
pub fn node_at<'t>(
    tree: &'t Map<String, Value>,
    path: &[String],
) -> Option<&'t Map<String, Value>> {
    let (last, inner) = path.split_last()?;
    let mut level = tree;
    for name in inner {
        let info = level.get(name)?.as_object()?;
        match info.get("children") {
            None => return None, // `info.get("children", {})`: the next name is not in `{}`
            Some(Value::Object(ch)) => level = ch,
            Some(_) => return None,
        }
    }
    level.get(last)?.as_object()
}

/// The same node, to change it (Python changes the dict `node_at` returns).
pub fn node_at_mut<'t>(
    tree: &'t mut Map<String, Value>,
    path: &[String],
) -> Option<&'t mut Map<String, Value>> {
    let (last, inner) = path.split_last()?;
    let mut level = tree;
    for name in inner {
        let info = level.get_mut(name)?.as_object_mut()?;
        match info.get_mut("children") {
            Some(Value::Object(ch)) => level = ch,
            _ => return None,
        }
    }
    level.get_mut(last)?.as_object_mut()
}

/// Proper ancestors, nearest first: ["a","b","c"] -> [["a","b"], ["a"]].
pub fn ancestors(path: &[String]) -> Vec<Path> {
    (1..path.len()).rev().map(|i| path[..i].to_vec()).collect()
}

/// Component id -> the deepest node that lists it (the first one in pre-order among equals).
pub fn owner_map(tree: &Map<String, Value>) -> IndexMap<String, Path> {
    let mut owner: IndexMap<String, Path> = IndexMap::new();
    for (path, info) in iter_nodes(tree, &[]) {
        for cid in components_of(info) {
            let deeper = owner.get(&cid).is_none_or(|prev| path.len() > prev.len());
            if deeper {
                owner.insert(cid, path.clone());
            }
        }
    }
    owner
}

/// The owner of `cid`, or of its enclosing class (`path::Cls.m` -> `path::Cls`, one dot at a time).
pub fn resolve_owner<'o>(owner: &'o IndexMap<String, Path>, cid: &str) -> Option<&'o Path> {
    if let Some(path) = owner.get(cid) {
        return Some(path);
    }
    let (file, mut name) = cid.split_once("::")?;
    while let Some((head, _)) = name.rsplit_once('.') {
        name = head;
        if let Some(path) = owner.get(&format!("{file}::{name}")) {
            return Some(path);
        }
    }
    None
}

/// Per node the components no descendant lists. Every leaf has an entry (maybe empty); a parent only
/// when it owns something. In pre-order.
pub fn owned_directly(tree: &Map<String, Value>) -> IndexMap<Path, Vec<String>> {
    let owner = owner_map(tree);
    let mut result: IndexMap<Path, Vec<String>> = IndexMap::new();
    for (path, info) in iter_nodes(tree, &[]) {
        let mine: Vec<String> = components_of(info)
            .into_iter()
            .filter(|cid| owner.get(cid) == Some(&path))
            .collect();
        if !mine.is_empty() || is_leaf(info) {
            result.insert(path, mine);
        }
    }
    result
}

/// The keys of owned_directly: the update units.
pub fn unit_paths(tree: &Map<String, Value>) -> Vec<Path> {
    owned_directly(tree).into_keys().collect()
}

pub fn tracked_ids(tree: &Map<String, Value>) -> BTreeSet<String> {
    owner_map(tree).into_keys().collect()
}

/// `cid not in comps` then `comps.append(cid)`, with Python's errors for a value that is no list.
fn append_if_missing(comps: &mut Value, cid: &str) -> Result<(), BuiltinError> {
    let present = match &*comps {
        Value::Array(items) => items.iter().any(|v| v.as_str() == Some(cid)),
        Value::String(s) => s.contains(cid),
        Value::Object(o) => o.contains_key(cid),
        other => {
            return Err(BuiltinError::TypeError(format!(
                "argument of type '{}' is not iterable",
                py_type_name(other)
            )))
        }
    };
    if present {
        return Ok(());
    }
    match comps {
        Value::Array(items) => {
            items.push(Value::String(cid.to_string()));
            Ok(())
        }
        other => Err(BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'append'",
            py_type_name(other)
        ))),
    }
}

/// Adds `cid` to the node at `path` and to every ancestor that has a `components` key.
/// Err: KeyError `no module at <path_repr>`; AttributeError for a `components` value that is no list.
pub fn add_component(
    tree: &mut Map<String, Value>,
    path: &[String],
    cid: &str,
) -> Result<(), BuiltinError> {
    let Some(info) = node_at_mut(tree, path) else {
        return Err(BuiltinError::KeyError(format!(
            "no module at {}",
            path_repr(path)
        )));
    };
    let comps = info
        .entry("components")
        .or_insert_with(|| Value::Array(Vec::new()));
    append_if_missing(comps, cid)?;
    for anc in ancestors(path) {
        let Some(anc_info) = node_at_mut(tree, &anc) else {
            continue;
        };
        let Some(comps) = anc_info.get_mut("components") else {
            continue;
        };
        append_if_missing(comps, cid)?;
    }
    Ok(())
}

/// Rewrites the `components` list of every node that holds `cid`; the touched paths in pre-order.
fn rewrite_components(
    tree: &mut Map<String, Value>,
    cid: &str,
    rewrite: impl Fn(Vec<Value>) -> Vec<Value>,
) -> Vec<Path> {
    let paths: Vec<Path> = iter_nodes(tree, &[])
        .into_iter()
        .filter(|(_, info)| {
            matches!(info.get("components"), Some(Value::Array(items))
                if items.iter().any(|v| v.as_str() == Some(cid)))
        })
        .map(|(p, _)| p)
        .collect();
    for path in &paths {
        if let Some(info) = node_at_mut(tree, path) {
            if let Some(Value::Array(items)) = info.get_mut("components") {
                let old = std::mem::take(items);
                *items = rewrite(old);
            }
        }
    }
    paths
}

/// Removes `cid` from every node that lists it; the touched paths in pre-order.
pub fn remove_component(tree: &mut Map<String, Value>, cid: &str) -> Vec<Path> {
    rewrite_components(tree, cid, |items| {
        items
            .into_iter()
            .filter(|v| v.as_str() != Some(cid))
            .collect()
    })
}

/// Rewrites `old_id` to `new_id` in every node that lists it; the touched paths in pre-order.
pub fn rename_component(tree: &mut Map<String, Value>, old_id: &str, new_id: &str) -> Vec<Path> {
    rewrite_components(tree, old_id, |items| {
        items
            .into_iter()
            .map(|v| {
                if v.as_str() == Some(old_id) {
                    Value::String(new_id.to_string())
                } else {
                    v
                }
            })
            .collect()
    })
}

/// The recursive part of `prune_empty` over one level.
fn prune_level(level: &mut Map<String, Value>, prefix: &[String], removed: &mut Vec<Path>) {
    let names: Vec<String> = level.keys().cloned().collect();
    for name in names {
        let Some(Value::Object(info)) = level.get_mut(&name) else {
            continue;
        };
        let mut path = prefix.to_vec();
        path.push(name.clone());
        if let Some(Value::Object(children)) = info.get_mut("children") {
            if !children.is_empty() {
                prune_level(children, &path, removed);
            }
        }
        let has_children =
            matches!(info.get("children"), Some(Value::Object(ch)) if !ch.is_empty());
        // `components_of(info)` is truthy: a list with any item.
        let has_components =
            matches!(info.get("components"), Some(Value::Array(items)) if !items.is_empty());
        if !has_children && !has_components {
            level.shift_remove(&name);
            removed.push(path);
        }
    }
}

/// Drops leaves with no components, then parents left with no children and no components. The removed
/// paths, deepest first. Keys are removed with `shift_remove` (the order of the rest stays).
pub fn prune_empty(tree: &mut Map<String, Value>) -> Vec<Path> {
    let mut removed = Vec::new();
    prune_level(tree, &[], &mut removed);
    removed
}

/// A new leaf `name` under `parent` (`&[]` = top level): `{"components", "children": {}}` and `"path"`
/// when `path_hint` is not empty. Err: KeyError `no module at <path_repr>` and
/// `module '<name>' already exists under <path_repr>`; TypeError for a `children` value that is no object.
pub fn insert_leaf(
    tree: &mut Map<String, Value>,
    parent: &[String],
    name: &str,
    components: &[String],
    path_hint: Option<&str>,
) -> Result<Path, BuiltinError> {
    let exists = || {
        BuiltinError::KeyError(format!(
            "module {} already exists under {}",
            repr_str(name),
            path_repr(parent)
        ))
    };
    let mut info: Map<String, Value> = Map::new();
    info.insert(
        "components".to_string(),
        Value::Array(
            components
                .iter()
                .map(|c| Value::String(c.clone()))
                .collect(),
        ),
    );
    info.insert("children".to_string(), Value::Object(Map::new()));
    if let Some(hint) = path_hint.filter(|h| !h.is_empty()) {
        info.insert("path".to_string(), Value::String(hint.to_string()));
    }

    let level: &mut Map<String, Value> = if parent.is_empty() {
        tree
    } else {
        let Some(parent_info) = node_at_mut(tree, parent) else {
            return Err(BuiltinError::KeyError(format!(
                "no module at {}",
                path_repr(parent)
            )));
        };
        let children = parent_info
            .entry("children")
            .or_insert_with(|| Value::Object(Map::new()));
        // `name in level`, then `level[name] = info`, as Python does them on a value that is no dict.
        match children {
            Value::Object(level) => level,
            Value::Array(items) => {
                if items.iter().any(|v| v.as_str() == Some(name)) {
                    return Err(exists());
                }
                return Err(BuiltinError::TypeError(
                    "list indices must be integers or slices, not str".to_string(),
                ));
            }
            Value::String(s) => {
                if s.contains(name) {
                    return Err(exists());
                }
                return Err(BuiltinError::TypeError(
                    "'str' object does not support item assignment".to_string(),
                ));
            }
            other => {
                return Err(BuiltinError::TypeError(format!(
                    "argument of type '{}' is not iterable",
                    py_type_name(other)
                )))
            }
        }
    };
    if level.contains_key(name) {
        return Err(exists());
    }
    level.insert(name.to_string(), Value::Object(info));
    let mut new_path = parent.to_vec();
    new_path.push(name.to_string());
    for cid in components {
        add_component(tree, &new_path, cid)?;
    }
    Ok(new_path)
}

/// `in(c)`: the components whose `depends_on` holds `c`.
pub fn reverse_edges(graph: &IndexMap<String, Node>) -> IndexMap<String, BTreeSet<String>> {
    let mut rev: IndexMap<String, BTreeSet<String>> = IndexMap::new();
    for (cid, node) in graph {
        for dep in &node.depends_on {
            rev.entry(dep.clone()).or_default().insert(cid.clone());
        }
    }
    rev
}

/// Unit -> the units whose code uses code of it. Every unit has an entry. `owner` None = `owner_map(tree)`.
pub fn leaf_dependents(
    tree: &Map<String, Value>,
    graph: &IndexMap<String, Node>,
    owner: Option<&IndexMap<String, Path>>,
) -> IndexMap<Path, BTreeSet<Path>> {
    let computed;
    let owner = match owner {
        Some(o) => o,
        None => {
            computed = owner_map(tree);
            &computed
        }
    };
    let mut dep: IndexMap<Path, BTreeSet<Path>> = unit_paths(tree)
        .into_iter()
        .map(|p| (p, BTreeSet::new()))
        .collect();
    for (user, node) in graph {
        let Some(user_leaf) = resolve_owner(owner, user) else {
            continue;
        };
        for used in &node.depends_on {
            if let Some(used_leaf) = resolve_owner(owner, used) {
                if used_leaf != user_leaf {
                    dep.entry(used_leaf.clone())
                        .or_default()
                        .insert(user_leaf.clone());
                }
            }
        }
    }
    dep
}

/// deepcopy
pub fn copy_tree(tree: &Map<String, Value>) -> Map<String, Value> {
    tree.clone()
}

/// The page file stem of a module: the last name. "" for an empty path.
pub fn page_stem(path: &[String]) -> &str {
    path.last().map(String::as_str).unwrap_or("")
}

/// `{repo_name: {"components": tracked, "children": {}}}`: whole-repository mode as one leaf.
pub fn virtual_whole_repo_tree(repo_name: &str, tracked: &[String]) -> Map<String, Value> {
    let mut info = Map::new();
    info.insert(
        "components".to_string(),
        Value::Array(tracked.iter().map(|c| Value::String(c.clone())).collect()),
    );
    info.insert("children".to_string(), Value::Object(Map::new()));
    let mut tree = Map::new();
    tree.insert(repo_name.to_string(), Value::Object(info));
    tree
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => panic!("not an object"),
        }
    }

    fn p(names: &[&str]) -> Path {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_path_repr_matches_python_tuple_repr() {
        assert_eq!(path_repr(&[]), "()");
        assert_eq!(path_repr(&p(&["core"])), "('core',)");
        assert_eq!(path_repr(&p(&["core", "auth"])), "('core', 'auth')");
        assert_eq!(path_repr(&p(&["it's"])), "(\"it's\",)");
    }

    #[test]
    fn test_owner_map_takes_deepest_then_first() {
        let tree = obj(json!({
            "a": {"components": ["x", "y"], "children": {
                "a1": {"components": ["x"], "children": {}},
                "a2": {"components": ["x", "y"], "children": {}}
            }},
            "b": {"components": ["z", "x"], "children": {}}
        }));
        let owner = owner_map(&tree);
        let keys: Vec<&String> = owner.keys().collect();
        assert_eq!(keys, vec!["x", "y", "z"]);
        assert_eq!(owner["x"], p(&["a", "a1"]));
        assert_eq!(owner["y"], p(&["a", "a2"]));
        assert_eq!(owner["z"], p(&["b"]));
        let direct = owned_directly(&tree);
        let units: Vec<&Path> = direct.keys().collect();
        assert_eq!(units, vec![&p(&["a", "a1"]), &p(&["a", "a2"]), &p(&["b"])]);
        assert_eq!(direct[&p(&["a", "a2"])], vec!["y".to_string()]);
    }

    #[test]
    fn test_resolve_owner_walks_up_enclosing_classes() {
        let mut owner: IndexMap<String, Path> = IndexMap::new();
        owner.insert("f.py::Outer".into(), p(&["m"]));
        owner.insert("f.py::Outer.Inner".into(), p(&["n"]));
        assert_eq!(
            resolve_owner(&owner, "f.py::Outer.Inner.m"),
            Some(&p(&["n"]))
        );
        assert_eq!(
            resolve_owner(&owner, "f.py::Outer.other.deep"),
            Some(&p(&["m"]))
        );
        assert_eq!(resolve_owner(&owner, "f.py::Outer"), Some(&p(&["m"])));
        assert_eq!(resolve_owner(&owner, "g.py::Outer.m"), None);
        assert_eq!(resolve_owner(&owner, "Outer.m"), None);
    }

    #[test]
    fn test_prune_empty_keeps_key_order_deepest_first() {
        let mut tree = obj(json!({
            "a": {"components": [], "children": {
                "a1": {"components": [], "children": {}},
                "a2": {"components": [], "children": {}}
            }},
            "b": {"components": ["x"], "children": {}},
            "c": {"components": [], "children": {}},
            "d": {"components": ["y"]}
        }));
        let removed = prune_empty(&mut tree);
        assert_eq!(
            removed,
            vec![p(&["a", "a1"]), p(&["a", "a2"]), p(&["a"]), p(&["c"])]
        );
        let keys: Vec<&String> = tree.keys().collect();
        assert_eq!(keys, vec!["b", "d"]);
    }

    #[test]
    fn test_insert_leaf_key_errors_have_python_text() {
        let mut tree = obj(json!({"a": {"components": ["x"], "children": {}}}));
        let err = insert_leaf(&mut tree, &p(&["zz"]), "n", &[], None).unwrap_err();
        assert_eq!(err.to_string(), "\"no module at ('zz',)\"");
        let err = insert_leaf(&mut tree, &[], "a", &[], None).unwrap_err();
        assert_eq!(err.to_string(), "\"module 'a' already exists under ()\"");
        let err = add_component(&mut tree, &p(&["a", "b"]), "y").unwrap_err();
        assert_eq!(err.to_string(), "\"no module at ('a', 'b')\"");

        let new = insert_leaf(&mut tree, &p(&["a"]), "n", &["y".to_string()], Some("src")).unwrap();
        assert_eq!(new, p(&["a", "n"]));
        assert_eq!(
            Value::Object(tree.clone()),
            json!({"a": {"components": ["x", "y"], "children": {
                "n": {"components": ["y"], "children": {}, "path": "src"}
            }}})
        );
        let err = insert_leaf(&mut tree, &p(&["a"]), "n", &[], None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "\"module 'n' already exists under ('a',)\""
        );
    }

    #[test]
    fn test_is_leaf_and_truthy_follow_python() {
        for v in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!truthy(&v), "{v}");
        }
        for v in [
            json!(true),
            json!(1),
            json!(-0.5),
            json!("x"),
            json!([0]),
            json!({"a": 1}),
        ] {
            assert!(truthy(&v), "{v}");
        }
        assert!(is_leaf(&obj(json!({}))));
        assert!(is_leaf(&obj(json!({"children": {}}))));
        assert!(is_leaf(&obj(json!({"children": null}))));
        assert!(!is_leaf(&obj(json!({"children": ["a"]}))));
        assert!(!is_leaf(&obj(json!({"children": {"a": {}}}))));
        // a non-empty list of children is no leaf, but the walk does not enter it
        let tree = obj(json!({"a": {"children": ["b"]}, "c": 3}));
        assert_eq!(preorder_paths(&tree), vec![p(&["a"])]);
        assert!(leaf_paths(&tree).is_empty());
    }

    #[test]
    fn test_remove_and_rename_keep_other_items() {
        let mut tree = obj(json!({
            "a": {"components": ["x", 1, "y"], "children": {
                "a1": {"components": ["x"], "children": {}}
            }},
            "b": {"components": ["y"], "children": {}}
        }));
        assert_eq!(
            rename_component(&mut tree, "x", "z"),
            vec![p(&["a"]), p(&["a", "a1"])]
        );
        assert_eq!(tree["a"]["components"], json!(["z", 1, "y"]));
        assert_eq!(remove_component(&mut tree, "y"), vec![p(&["a"]), p(&["b"])]);
        assert_eq!(tree["a"]["components"], json!(["z", 1]));
        assert_eq!(
            ancestors(&p(&["a", "b", "c"])),
            vec![p(&["a", "b"]), p(&["a"])]
        );
    }
}
