//! Port of `codewiki/src/be/module_scope.py`.
//!
//! Language-independent module sizes, file coverage, and file ownership.
//!
//! Core components are entry points, not a size estimate. A module owns files; its size includes every
//! indexed component in those files, including methods which leaf selection intentionally omits. Parent
//! lists may aggregate children, but a file must have only one leaf owner.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::core::Node;
use crate::docgen::config::Config;
use crate::docgen::utils::count_tokens;
use crate::py::exceptions::BuiltinError;
use crate::py::fmt::{repr_str, repr_str_list};
use crate::py::logging::Logger;
use crate::py::path::posix;

static LOGGER: Logger = Logger::new("codewiki.src.be.module_scope");

// ---------------------------------------------------------------------------------------------------
// Reading an untrusted module tree as Python reads it.
// ---------------------------------------------------------------------------------------------------

/// `type(v).__name__` of a JSON value.
pub(crate) fn py_type_name(value: &Value) -> &'static str {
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

/// Python's truth value of a JSON value.
pub(crate) fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `info.get(key)`: AttributeError when `info` is not a dict.
pub(crate) fn info_get<'a>(info: &'a Value, key: &str) -> Result<Option<&'a Value>, BuiltinError> {
    match info {
        Value::Object(map) => Ok(map.get(key)),
        other => Err(BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'get'",
            py_type_name(other)
        ))),
    }
}

/// `level.items()`: AttributeError when `level` is not a dict.
pub(crate) fn level_items(level: &Value) -> Result<&Map<String, Value>, BuiltinError> {
    match level {
        Value::Object(map) => Ok(map),
        other => Err(BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'items'",
            py_type_name(other)
        ))),
    }
}

/// `info["components"]`: KeyError when missing, TypeError when `info` cannot be subscripted by a str.
pub(crate) fn info_components(info: &Value) -> Result<&Value, BuiltinError> {
    match info {
        Value::Object(map) => map
            .get("components")
            .ok_or_else(|| BuiltinError::KeyError("components".to_string())),
        other => Err(subscript_error(other)),
    }
}

/// The TypeError Python gives for `value["key"]` on a value that is not a dict.
pub(crate) fn subscript_error(value: &Value) -> BuiltinError {
    match value {
        Value::Array(_) => {
            BuiltinError::TypeError("list indices must be integers or slices, not str".to_string())
        }
        Value::String(_) => {
            BuiltinError::TypeError("string indices must be integers, not 'str'".to_string())
        }
        other => BuiltinError::TypeError(format!(
            "'{}' object is not subscriptable",
            py_type_name(other)
        )),
    }
}

/// Python's iteration over a `components` value whose items are then asked `in components` (or put in a
/// set): a list gives its items, a str its characters, a dict its keys; anything else is TypeError
/// `'<type>' object is not iterable`, and a list or dict item is TypeError `unhashable type`.
pub(crate) fn iter_components(value: &Value) -> Result<Vec<Value>, BuiltinError> {
    let items: Vec<Value> = match value {
        Value::Array(items) => items.clone(),
        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        Value::Object(map) => map.keys().map(|k| Value::String(k.clone())).collect(),
        other => {
            return Err(BuiltinError::TypeError(format!(
                "'{}' object is not iterable",
                py_type_name(other)
            )))
        }
    };
    for item in &items {
        if matches!(item, Value::Array(_) | Value::Object(_)) {
            return Err(BuiltinError::TypeError(format!(
                "unhashable type: '{}'",
                py_type_name(item)
            )));
        }
    }
    Ok(items)
}

/// `component_files(items, components)` over iterated items: the files of the str items that are known.
pub(crate) fn value_component_files(
    items: &[Value],
    components: &IndexMap<String, Node>,
) -> BTreeSet<String> {
    items
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|cid| components.get(cid))
        .map(|node| node.relative_path.clone())
        .collect()
}

/// `sorted(items)` of str items; TypeError when a str meets another type, as Python's `<` gives.
pub(crate) fn sorted_strings(items: Vec<Value>) -> Result<Vec<String>, BuiltinError> {
    let mut texts = Vec::with_capacity(items.len());
    let mut other: Option<&'static str> = None;
    for item in &items {
        match item {
            Value::String(s) => texts.push(s.clone()),
            v => other = other.or(Some(py_type_name(v))),
        }
    }
    if let Some(name) = other {
        if !texts.is_empty() {
            return Err(BuiltinError::TypeError(format!(
                "'<' not supported between instances of '{name}' and 'str'"
            )));
        }
        return Err(BuiltinError::TypeError(format!(
            "'<' not supported between instances of '{name}' and '{name}'"
        )));
    }
    texts.sort();
    Ok(texts)
}

/// The ids of a list value (the str items), for trees this program built itself.
pub(crate) fn string_items(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------------------------------
// Sizes
// ---------------------------------------------------------------------------------------------------

/// `{components[cid].relative_path for cid in ids if cid in components}`.
pub fn component_files(ids: &[String], components: &IndexMap<String, Node>) -> BTreeSet<String> {
    ids.iter()
        .filter_map(|cid| components.get(cid))
        .map(|node| node.relative_path.clone())
        .collect()
}

/// Tokens of `source_code or ""` summed per relative_path, in first-seen order (overlap counted twice).
pub fn file_token_counts(
    components: &IndexMap<String, Node>,
) -> Result<IndexMap<String, usize>, BuiltinError> {
    let mut totals: IndexMap<String, usize> = IndexMap::new();
    for node in components.values() {
        let tokens = count_tokens(node.source_code.as_deref().unwrap_or(""))?;
        *totals.entry(node.relative_path.clone()).or_insert(0) += tokens;
    }
    Ok(totals)
}

/// The same sum over all components, or those whose file is in `scope_files`. Python's default: None.
pub fn get_module_token_count(
    components: &IndexMap<String, Node>,
    scope_files: Option<&BTreeSet<String>>,
) -> Result<usize, BuiltinError> {
    let mut total = 0usize;
    for node in components.values() {
        if scope_files.is_none_or(|scope| scope.contains(&node.relative_path)) {
            total += count_tokens(node.source_code.as_deref().unwrap_or(""))?;
        }
    }
    Ok(total)
}

/// The cost and depth gate of every documentation agent: more than one file, `depth < limit`, and at least
/// `max(2 * config.min_token_per_module, config.max_token_per_leaf_module * depth)` tokens; the count is made
/// only when the first two hold. `max_depth` None = `config.max_depth`.
pub fn can_split_module(
    components: &IndexMap<String, Node>,
    ids: &[String],
    config: &Config,
    depth: i64,
    max_depth: Option<i64>,
) -> Result<bool, BuiltinError> {
    let files = component_files(ids, components);
    let limit = max_depth.unwrap_or(config.max_depth);
    let minimum = config.min_token_per_module;
    if files.len() <= 1 || depth >= limit {
        return Ok(false);
    }
    let tokens = get_module_token_count(components, Some(&files))? as i64;
    Ok(tokens >= (2 * minimum).max(config.max_token_per_leaf_module * depth))
}

/// How many leading folders two relative paths share.
fn directory_proximity(left: &str, right: &str) -> usize {
    let left_parts: Vec<&str> = left.split('/').collect();
    let right_parts: Vec<&str> = right.split('/').collect();
    let left_dirs = &left_parts[..left_parts.len() - 1];
    let right_dirs = &right_parts[..right_parts.len() - 1];
    left_dirs
        .iter()
        .zip(right_dirs)
        .take_while(|(a, b)| a == b)
        .count()
}

/// The group with the smallest key (fits under `max_tokens` first, nearest folder, smallest load, name).
/// Python's defaults: `tokens = 0`, `max_tokens = None`. `groups` is not empty.
pub fn nearest_module(
    files: &BTreeSet<String>,
    groups: &IndexMap<String, BTreeSet<String>>,
    loads: &IndexMap<String, usize>,
    tokens: usize,
    max_tokens: Option<usize>,
) -> String {
    let key = |name: &String| {
        let load = loads.get(name).copied().unwrap_or(0);
        let over = max_tokens.is_some_and(|limit| load + tokens > limit);
        let proximity = files
            .iter()
            .flat_map(|left| {
                groups[name]
                    .iter()
                    .map(move |right| directory_proximity(left, right))
            })
            .max()
            .unwrap_or(0);
        (over, std::cmp::Reverse(proximity), load, name.clone())
    };
    let mut best: Option<(_, &String)> = None;
    for name in groups.keys() {
        let k = key(name);
        if best.as_ref().is_none_or(|(bk, _)| k < *bk) {
            best = Some((k, name));
        }
    }
    best.map(|(_, name)| name.clone()).unwrap_or_default()
}

/// `sorted(ids, key=lambda cid: (components[cid].relative_path, cid))` over a set of items: KeyError for an
/// id `components` does not hold.
fn sort_by_file(
    items: Vec<Value>,
    components: &IndexMap<String, Node>,
) -> Result<Vec<Value>, BuiltinError> {
    let mut keyed: Vec<(String, String)> = Vec::with_capacity(items.len());
    for item in items {
        let cid = match item {
            Value::String(s) => s,
            other => return Err(BuiltinError::KeyError(crate::py::fmt::str_value(&other))),
        };
        let node = components
            .get(&cid)
            .ok_or_else(|| BuiltinError::KeyError(cid.clone()))?;
        keyed.push((node.relative_path.clone(), cid));
    }
    keyed.sort();
    Ok(keyed
        .into_iter()
        .map(|(_, cid)| Value::String(cid))
        .collect())
}

/// Items of `a` then of `b`, each value once (`set(a) | set(b)`; the order is settled by a sort after).
fn union_items(a: &[Value], b: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(a.len() + b.len());
    for item in a.iter().chain(b) {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

/// Folds the smallest module under `min_tokens` into its nearest neighbour until none is left (or one
/// module); returns the new tree and donor -> reason.
pub fn coalesce_small_modules(
    tree: Map<String, Value>,
    components: &IndexMap<String, Node>,
    min_tokens: usize,
    max_tokens: Option<usize>,
) -> Result<(Map<String, Value>, IndexMap<String, String>), BuiltinError> {
    let mut result: Map<String, Value> = Map::new();
    for (name, info) in &tree {
        let mut copy = match info {
            Value::Object(map) => map.clone(),
            other => {
                return Err(BuiltinError::TypeError(format!(
                    "'{}' object is not a mapping",
                    py_type_name(other)
                )))
            }
        };
        let items = iter_components(info_components(info)?)?;
        copy.insert("components".to_string(), Value::Array(items));
        result.insert(name.clone(), Value::Object(copy));
    }
    let sizes = file_token_counts(components)?;
    let mut files: IndexMap<String, BTreeSet<String>> = IndexMap::new();
    for (name, info) in &result {
        let items = iter_components(info_components(info)?)?;
        files.insert(name.clone(), value_component_files(&items, components));
    }
    let mut loads: IndexMap<String, usize> = files
        .iter()
        .map(|(name, paths)| {
            (
                name.clone(),
                paths
                    .iter()
                    .map(|p| sizes.get(p).copied().unwrap_or(0))
                    .sum(),
            )
        })
        .collect();
    let mut merged: IndexMap<String, (usize, String)> = IndexMap::new();
    while result.len() > 1 {
        let donor = result
            .keys()
            .min_by(|a, b| (loads[*a], *a).cmp(&(loads[*b], *b)))
            .cloned()
            .unwrap_or_default();
        if loads[&donor] >= min_tokens {
            break;
        }
        let others: IndexMap<String, BTreeSet<String>> = files
            .iter()
            .filter(|(name, _)| **name != donor)
            .map(|(name, paths)| (name.clone(), paths.clone()))
            .collect();
        let target = nearest_module(&files[&donor], &others, &loads, loads[&donor], max_tokens);
        merged.insert(donor.clone(), (loads[&donor], target.clone()));
        let donor_files = files.shift_remove(&donor).unwrap_or_default();
        if let Some(target_files) = files.get_mut(&target) {
            target_files.extend(donor_files);
        }
        let donor_load = loads.shift_remove(&donor).unwrap_or(0);
        if let Some(load) = loads.get_mut(&target) {
            *load += donor_load;
        }
        let target_items = iter_components(info_components(&result[&target])?)?;
        let donor_info = result.shift_remove(&donor).unwrap_or(Value::Null);
        let donor_items = iter_components(info_components(&donor_info)?)?;
        let sorted = sort_by_file(union_items(&target_items, &donor_items), components)?;
        let target_paths: Vec<&str> = files[&target].iter().map(String::as_str).collect();
        let common = posix::commonpath(&target_paths)?;
        if let Some(Value::Object(info)) = result.get_mut(&target) {
            info.insert("components".to_string(), Value::Array(sorted));
            info.insert("path".to_string(), Value::String(common));
        }
        LOGGER.info(&format!(
            "Merged undersized module '{donor}' into '{target}' (minimum {min_tokens} tokens)"
        ));
    }
    let mut reasons: IndexMap<String, String> = IndexMap::new();
    for (donor, (tokens, target)) in &merged {
        let mut target = target.clone();
        while let Some((_, next)) = merged.get(&target) {
            target = next.clone();
        }
        reasons.insert(
            donor.clone(),
            format!("{tokens} code tokens below minimum {min_tokens}; merged into '{target}'"),
        );
    }
    Ok((result, reasons))
}

/// The known ids whose file is in scope, plus one representative per uncovered file (and every `file`
/// node of the scope); sorted by (relative_path, id). Scope None = every file of `components`.
pub fn complete_file_candidates(
    ids: &[String],
    components: &IndexMap<String, Node>,
    scope_files: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let all_files: BTreeSet<String>;
    let scope = match scope_files {
        Some(scope) => scope,
        None => {
            all_files = components
                .values()
                .map(|node| node.relative_path.clone())
                .collect();
            &all_files
        }
    };
    let mut selected: BTreeSet<String> = ids
        .iter()
        .filter(|cid| {
            components
                .get(*cid)
                .is_some_and(|node| scope.contains(&node.relative_path))
        })
        .cloned()
        .collect();
    let selected_ids: Vec<String> = selected.iter().cloned().collect();
    let mut covered = component_files(&selected_ids, components);
    let mut sorted_ids: Vec<&String> = components.keys().collect();
    sorted_ids.sort();
    for cid in sorted_ids {
        let node = &components[cid];
        let path = &node.relative_path;
        if scope.contains(path) && (!covered.contains(path) || node.component_type == "file") {
            selected.insert(cid.clone());
            covered.insert(path.clone());
        }
    }
    let mut out: Vec<String> = selected.into_iter().collect();
    out.sort_by(|a, b| (&components[a].relative_path, a).cmp(&(&components[b].relative_path, b)));
    out
}

/// A model's flat partition made complete and disjoint by file votes: `{name: {"path", "components",
/// "children": {}}}`; `{}` when no vote can be used (no count is made then).
pub fn normalize_module_partition(
    proposed: &Map<String, Value>,
    candidates: &[String],
    components: &IndexMap<String, Node>,
) -> Result<Map<String, Value>, BuiltinError> {
    let mut by_file: IndexMap<String, Vec<String>> = IndexMap::new();
    for cid in candidates {
        if let Some(node) = components.get(cid) {
            by_file
                .entry(node.relative_path.clone())
                .or_default()
                .push(cid.clone());
        }
    }
    // path -> group name -> distinct known ids voting for it
    let mut votes: IndexMap<String, IndexMap<String, usize>> = IndexMap::new();
    for (name, info) in proposed {
        let Value::Object(info) = info else { continue };
        let ids = match info.get("components") {
            None => continue, // the default `[]` gives no vote
            Some(Value::Array(ids)) => ids,
            Some(_) => continue,
        };
        let distinct: BTreeSet<&str> = ids.iter().filter_map(Value::as_str).collect();
        for cid in distinct {
            if let Some(node) = components.get(cid) {
                if by_file.contains_key(&node.relative_path) {
                    *votes
                        .entry(node.relative_path.clone())
                        .or_default()
                        .entry(name.clone())
                        .or_insert(0) += 1;
                }
            }
        }
    }
    if votes.is_empty() {
        return Ok(Map::new());
    }

    let missing_count = by_file
        .keys()
        .filter(|path| !votes.contains_key(*path))
        .count();
    let conflicting_count = votes.values().filter(|groups| groups.len() > 1).count();
    if missing_count > 0 || conflicting_count > 0 {
        LOGGER.warning(&format!(
            "Reconciling module file assignments: {missing_count} omitted files, {conflicting_count} files \
             assigned to multiple groups; restoring complete file ownership."
        ));
    }

    let mut assigned: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut voted_paths: Vec<&String> = votes.keys().collect();
    voted_paths.sort();
    for path in voted_paths {
        let groups = &votes[path];
        let winner = groups
            .iter()
            .min_by(|(a_name, a_count), (b_name, b_count)| {
                (std::cmp::Reverse(**a_count), *a_name)
                    .cmp(&(std::cmp::Reverse(**b_count), *b_name))
            })
            .map(|(name, _)| name.clone())
            .unwrap_or_default();
        assigned.entry(winner).or_default().push(path.clone());
    }
    let sizes = file_token_counts(components)?;
    let size_of = |path: &str| sizes.get(path).copied().unwrap_or(0);
    let mut loads: IndexMap<String, usize> = assigned
        .iter()
        .map(|(name, paths)| (name.clone(), paths.iter().map(|p| size_of(p)).sum()))
        .collect();

    let mut unvoted: Vec<&String> = by_file
        .keys()
        .filter(|path| !votes.contains_key(*path))
        .collect();
    unvoted.sort();
    for path in unvoted {
        let mut best: Option<((std::cmp::Reverse<usize>, usize, &String), String)> = None;
        for (name, paths) in &assigned {
            let proximity = paths
                .iter()
                .map(|other| directory_proximity(path, other))
                .max()
                .unwrap_or(0);
            let key = (std::cmp::Reverse(proximity), loads[name], name);
            if best.as_ref().is_none_or(|(bk, _)| key < *bk) {
                best = Some((key, name.clone()));
            }
        }
        let Some((_, winner)) = best else { break };
        assigned
            .entry(winner.clone())
            .or_default()
            .push(path.clone());
        *loads.entry(winner).or_insert(0) += size_of(path);
    }

    let mut result: Map<String, Value> = Map::new();
    for (name, paths) in &assigned {
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let common = posix::commonpath(&path_refs)?;
        let mut sorted_paths = paths.clone();
        sorted_paths.sort();
        let mut ids: Vec<Value> = Vec::new();
        for path in &sorted_paths {
            let distinct: BTreeSet<&String> = by_file[path].iter().collect();
            ids.extend(distinct.into_iter().map(|cid| Value::String(cid.clone())));
        }
        let mut info = Map::new();
        info.insert("path".to_string(), Value::String(common));
        info.insert("components".to_string(), Value::Array(ids));
        info.insert("children".to_string(), Value::Object(Map::new()));
        result.insert(name.clone(), Value::Object(info));
    }
    Ok(result)
}

/// File -> the paths (`A/B`) of the leaf modules that own it (a module with non-empty children is not a leaf).
pub fn module_file_owners(
    tree: &Map<String, Value>,
    components: &IndexMap<String, Node>,
) -> Result<IndexMap<String, Vec<String>>, BuiltinError> {
    fn walk(
        level: &Map<String, Value>,
        parent: &mut Vec<String>,
        components: &IndexMap<String, Node>,
        owners: &mut IndexMap<String, Vec<String>>,
    ) -> Result<(), BuiltinError> {
        for (name, info) in level {
            parent.push(name.clone());
            let children = info_get(info, "children")?;
            match children.filter(|c| py_truthy(c)) {
                Some(children) => walk(level_items(children)?, parent, components, owners)?,
                None => {
                    let items = match info_get(info, "components")? {
                        Some(value) => iter_components(value)?,
                        None => Vec::new(),
                    };
                    for file in value_component_files(&items, components) {
                        owners.entry(file).or_default().push(parent.join("/"));
                    }
                }
            }
            parent.pop();
        }
        Ok(())
    }
    let mut owners: IndexMap<String, Vec<String>> = IndexMap::new();
    walk(tree, &mut Vec::new(), components, &mut owners)?;
    Ok(owners)
}

/// `{}` passes (one-page mode). Err: ValueError `Invalid module file coverage: missing=[..],
/// duplicate_owners={..}, outside_scope=[..]` with Python's reprs; on success an info line in the log.
pub fn validate_module_file_coverage(
    tree: &Map<String, Value>,
    components: &IndexMap<String, Node>,
    scope_files: Option<&BTreeSet<String>>,
) -> Result<(), BuiltinError> {
    if tree.is_empty() {
        return Ok(());
    }
    let all_files: BTreeSet<String>;
    let expected = match scope_files {
        Some(scope) => scope,
        None => {
            let ids: Vec<String> = components.keys().cloned().collect();
            all_files = component_files(&ids, components);
            &all_files
        }
    };
    let owners = module_file_owners(tree, components)?;
    let missing: Vec<String> = expected
        .iter()
        .filter(|p| !owners.contains_key(*p))
        .cloned()
        .collect();
    let duplicates: Vec<(&String, &Vec<String>)> =
        owners.iter().filter(|(_, m)| m.len() > 1).collect();
    let outside: Vec<String> = {
        let set: BTreeSet<&String> = owners.keys().filter(|p| !expected.contains(*p)).collect();
        set.into_iter().cloned().collect()
    };
    if !missing.is_empty() || !duplicates.is_empty() || !outside.is_empty() {
        let duplicates_repr = format!(
            "{{{}}}",
            duplicates
                .iter()
                .map(|(path, modules)| format!("{}: {}", repr_str(path), repr_str_list(modules)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        return Err(BuiltinError::ValueError(format!(
            "Invalid module file coverage: missing={}, duplicate_owners={}, outside_scope={}",
            repr_str_list(&missing),
            duplicates_repr,
            repr_str_list(&outside)
        )));
    }
    LOGGER.info(&format!(
        "Module file coverage: {}/{} files owned, 0 missing, 0 duplicate owners",
        owners.len(),
        expected.len()
    ));
    Ok(())
}

/// `{name: {"components": ids}}` of a partition.
fn partition_tree(specs: &IndexMap<String, Vec<String>>) -> Map<String, Value> {
    specs
        .iter()
        .map(|(name, ids)| {
            let mut info = Map::new();
            info.insert(
                "components".to_string(),
                Value::Array(ids.iter().cloned().map(Value::String).collect()),
            );
            (name.clone(), Value::Object(info))
        })
        .collect()
}

/// `{name: info["components"] for name, info in tree.items()}` of a tree this module built.
fn tree_partition(tree: &Map<String, Value>) -> IndexMap<String, Vec<String>> {
    tree.iter()
        .map(|(name, info)| {
            let ids = info.get("components").map(string_items).unwrap_or_default();
            (name.clone(), ids)
        })
        .collect()
}

/// The parent's files minus those existing children own, partitioned by the specs' votes: name -> ids.
pub fn prepare_submodule_partition(
    specs: &IndexMap<String, Vec<String>>,
    parent_ids: &[String],
    components: &IndexMap<String, Node>,
    existing_children: &Map<String, Value>,
) -> Result<IndexMap<String, Vec<String>>, BuiltinError> {
    let locked: BTreeSet<String> = module_file_owners(existing_children, components)?
        .into_keys()
        .collect();
    let scope: BTreeSet<String> = component_files(parent_ids, components)
        .into_iter()
        .filter(|path| !locked.contains(path))
        .collect();
    let candidates = complete_file_candidates(parent_ids, components, Some(&scope));
    let normalized = normalize_module_partition(&partition_tree(specs), &candidates, components)?;
    Ok(tree_partition(&normalized))
}

/// The partition a sub-module tool call may create (after coalescing; `{}` when fewer than two children
/// stay) and name -> why a requested child was not kept. Python's default: `max_tokens = None`.
pub fn prepare_sized_submodule_partition(
    specs: &IndexMap<String, Vec<String>>,
    parent_ids: &[String],
    components: &IndexMap<String, Node>,
    existing_children: &Map<String, Value>,
    min_tokens: usize,
    max_tokens: Option<usize>,
) -> Result<(IndexMap<String, Vec<String>>, IndexMap<String, String>), BuiltinError> {
    let partition = prepare_submodule_partition(specs, parent_ids, components, existing_children)?;
    let (tree, mut reasons) = coalesce_small_modules(
        partition_tree(&partition),
        components,
        min_tokens,
        max_tokens,
    )?;
    for name in specs.keys() {
        if !partition.contains_key(name) {
            reasons.insert(
                name.clone(),
                "no unassigned files in the current module scope".to_string(),
            );
        }
    }
    if tree.len() < 2 {
        for (name, ids) in &partition {
            let tokens =
                get_module_token_count(components, Some(&component_files(ids, components)))?;
            let detail = if tokens < min_tokens {
                format!("{tokens} code tokens below minimum {min_tokens}; ")
            } else {
                String::new()
            };
            reasons.insert(
                name.clone(),
                format!(
                    "{detail}partition has fewer than two viable children after applying the \
                     {min_tokens}-token minimum; no child pages created, write these files directly in the parent"
                ),
            );
        }
        return Ok((IndexMap::new(), reasons));
    }
    Ok((tree_partition(&tree), reasons))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;
    use serde_json::json;

    fn node(cid: &str, source: &str, kind: &str) -> Node {
        let (path, name) = cid.split_once("::").expect("id with ::");
        let mut node = Node::new(cid, name, kind, path, path);
        node.source_code = Some(source.to_string());
        node
    }

    fn components(ids: &[&str]) -> IndexMap<String, Node> {
        ids.iter()
            .map(|cid| (cid.to_string(), node(cid, "code", "method")))
            .collect()
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn tree(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    #[test]
    fn test_complete_file_candidates_adds_file_representatives() {
        let mut comps = components(&["b.go::B.m", "b.go::B", "a.go::A", "c.go::C"]);
        comps.insert(
            "a.go::__file__".to_string(),
            node("a.go::__file__", "package a", "file"),
        );
        // a.go has a leaf and a file node; b.go has no leaf (one representative, the smallest id); c.go is
        // outside the scope.
        let scope: BTreeSet<String> = ["a.go", "b.go"].iter().map(|s| s.to_string()).collect();
        let out = complete_file_candidates(
            &strings(&["a.go::A", "c.go::C", "missing::X"]),
            &comps,
            Some(&scope),
        );
        assert_eq!(out, strings(&["a.go::A", "a.go::__file__", "b.go::B"]));
        let all = complete_file_candidates(&[], &comps, None);
        assert_eq!(
            all,
            strings(&["a.go::A", "a.go::__file__", "b.go::B", "c.go::C"])
        );
    }

    #[test]
    fn test_normalize_partition_reunites_split_file() {
        let ids = [
            "src/a.py::A",
            "src/a.py::A.m",
            "src/b.py::B",
            "other/c.py::C",
        ];
        let comps = components(&ids);
        let proposal = tree(json!({
            "Zulu": {"components": [ids[0], ids[0], "unknown::bad"]},
            "Alpha": {"components": [ids[1]]},
            "Other": {"components": [ids[3]]},
            "Broken": null,
        }));
        let result =
            normalize_module_partition(&proposal, &strings(&ids), &comps).expect("partition");
        assert_eq!(result["Alpha"]["components"], json!(ids[..3]));
        assert_eq!(result["Alpha"]["path"], json!("src"));
        assert_eq!(
            result["Other"],
            json!({"path": "other/c.py", "components": [ids[3]], "children": {}})
        );
        assert!(result.get("Zulu").is_none());
        validate_module_file_coverage(&result, &comps, None).expect("complete coverage");
        let owners = module_file_owners(&result, &comps).expect("owners");
        assert!(owners.values().all(|o| o.len() == 1));
    }

    #[test]
    fn test_normalize_partition_unusable_returns_empty() {
        let ids = ["a.py::A", "b.py::B"];
        let comps = components(&ids);
        let proposal = tree(json!({
            "Unknown": {"components": ["missing::ID"]},
            "Tuple": {"components": "a.py::A"},
            "None": null,
            "NoComponents": {"path": "a.py"},
        }));
        assert!(
            normalize_module_partition(&proposal, &strings(&ids), &comps)
                .expect("ok")
                .is_empty()
        );
        assert!(
            normalize_module_partition(&Map::new(), &strings(&ids), &comps)
                .expect("ok")
                .is_empty()
        );
    }

    #[test]
    fn test_coalesce_merges_small_module_into_nearest() {
        let mut comps = IndexMap::new();
        for (cid, source) in [
            ("pkg/a.py::A", "word ".repeat(50)),
            ("pkg/b.py::B", "word ".repeat(3)),
            ("other/c.py::C", "word ".repeat(60)),
        ] {
            comps.insert(cid.to_string(), node(cid, &source, "class"));
        }
        let input = tree(json!({
            "Big": {"path": "pkg/a.py", "components": ["pkg/a.py::A"], "children": {}},
            "Tiny": {"path": "pkg/b.py", "components": ["pkg/b.py::B"], "children": {}},
            "Far": {"path": "other/c.py", "components": ["other/c.py::C"], "children": {}},
        }));
        let (merged, reasons) =
            coalesce_small_modules(input.clone(), &comps, 10, None).expect("coalesce");
        assert_eq!(merged.keys().collect::<Vec<_>>(), vec!["Big", "Far"]);
        assert_eq!(
            merged["Big"]["components"],
            json!(["pkg/a.py::A", "pkg/b.py::B"])
        );
        assert_eq!(merged["Big"]["path"], json!("pkg"));
        let tiny_tokens = count_tokens(&"word ".repeat(3)).expect("count");
        assert_eq!(
            reasons["Tiny"],
            format!("{tiny_tokens} code tokens below minimum 10; merged into 'Big'")
        );
        // The input is not changed, and a minimum nobody reaches folds everything into one module.
        assert_eq!(input["Tiny"]["components"], json!(["pkg/b.py::B"]));
        let (single, reasons) =
            coalesce_small_modules(input, &comps, 1_000_000, None).expect("coalesce");
        assert_eq!(single.len(), 1);
        assert_eq!(reasons.len(), 2);
        let survivor = single.keys().next().expect("one module").clone();
        assert!(reasons
            .values()
            .all(|r| r.ends_with(&format!("merged into '{survivor}'"))));
    }

    #[test]
    fn test_validate_coverage_error_text() {
        let ids = [
            "src/a.py::A",
            "src/a.py::A.m",
            "src/b.py::B",
            "other/c.py::C",
        ];
        let comps = components(&ids);
        assert!(validate_module_file_coverage(&Map::new(), &comps, None).is_ok());
        let err = validate_module_file_coverage(
            &tree(json!({"A": {"components": [ids[0]]}})),
            &comps,
            None,
        )
        .expect_err("missing files");
        assert_eq!(
            err.to_string(),
            "Invalid module file coverage: missing=['other/c.py', 'src/b.py'], duplicate_owners={}, outside_scope=[]"
        );
        let scope: BTreeSet<String> = ["src/a.py".to_string()].into_iter().collect();
        let err = validate_module_file_coverage(
            &tree(json!({"A": {"components": ids}, "B": {"children": {"C": {"components": [ids[1]]}}}})),
            &comps,
            Some(&scope),
        )
        .expect_err("duplicates");
        assert_eq!(err.class_name(), "ValueError");
        assert_eq!(
            err.to_string(),
            "Invalid module file coverage: missing=[], duplicate_owners={'src/a.py': ['A', 'B/C']}, \
             outside_scope=['other/c.py', 'src/b.py']"
        );
        let err = module_file_owners(&tree(json!({"A": ["x"]})), &comps).expect_err("not a dict");
        assert_eq!(err.to_string(), "'list' object has no attribute 'get'");
        let err = module_file_owners(&tree(json!({"A": {"components": 5}})), &comps)
            .expect_err("not iterable");
        assert_eq!(err.to_string(), "'int' object is not iterable");
    }

    #[test]
    fn test_prepare_sized_partition_rejects_single_child() {
        let ids = ["a.go::A", "a.go::A.m", "b.go::B.m", "sibling.go::S"];
        let comps = components(&ids);
        let specs: IndexMap<String, Vec<String>> = [
            ("First".to_string(), strings(&[ids[0]])),
            ("Second".to_string(), strings(&[ids[1], ids[3]])),
            ("Third".to_string(), Vec::new()),
        ]
        .into_iter()
        .collect();
        let partition =
            prepare_submodule_partition(&specs, &strings(&ids[..3]), &comps, &Map::new())
                .expect("ok");
        assert_eq!(partition.len(), 1);
        let (sized, reasons) = prepare_sized_submodule_partition(
            &specs,
            &strings(&ids[..3]),
            &comps,
            &Map::new(),
            1,
            None,
        )
        .expect("ok");
        assert!(sized.is_empty());
        let survivor = partition.keys().next().expect("one group").clone();
        assert!(reasons[&survivor].starts_with(
            "partition has fewer than two viable children after applying the 1-token minimum"
        ));
        assert_eq!(
            reasons["Third"],
            "no unassigned files in the current module scope"
        );
        let locked = tree(json!({"Existing": {"components": ids[..3]}}));
        assert!(
            prepare_submodule_partition(&specs, &strings(&ids[..3]), &comps, &locked)
                .expect("ok")
                .is_empty()
        );
    }
}
