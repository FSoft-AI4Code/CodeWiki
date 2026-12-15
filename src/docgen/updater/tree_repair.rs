//! Step 2: the repaired copy of the module tree (renames, deletes, rules 1 to 4, deltas, growth flag).
//! Port of `codewiki/src/be/updater/tree_repair.py`.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::module_naming::{
    collect_module_tree_names, resolve_unique_name, sanitize_module_name,
};
use crate::docgen::updater::graph_diff::GraphDiff;
use crate::docgen::updater::options::UpdateOptions;
use crate::docgen::updater::tree::{self as T, Path};
use crate::py::exceptions::{BuiltinError, Raised};
use crate::py::fmt::{repr_str, round_half_even};
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.tree_repair");

pub const RULE_SAME_FILE: &str = "1:same_file";
pub const RULE_SAME_DIR: &str = "2:same_dir";
pub const RULE_NEIGHBOR: &str = "3:neighbor_majority";
pub const RULE_AGENT: &str = "4:routing_agent";
pub const RULE_UNTRACKED: &str = "untracked";

/// Where one added (or, in step 3a, changed) component goes.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutingDecision {
    pub component_id: String,
    pub rule: String,
    /// None = left untracked.
    pub leaf_path: Option<Path>,
    pub new_leaf: bool,
    pub detail: String,
}

impl RoutingDecision {
    /// `RoutingDecision(cid, rule, leaf_path)`: new_leaf false, detail "".
    pub fn new(component_id: &str, rule: &str, leaf_path: Option<Path>) -> RoutingDecision {
        RoutingDecision {
            component_id: component_id.to_string(),
            rule: rule.to_string(),
            leaf_path,
            new_leaf: false,
            detail: String::new(),
        }
    }

    /// The same, with its `detail` (`RoutingDecision(cid, rule, path, detail=..)`).
    fn with_detail(
        component_id: &str,
        rule: &str,
        leaf_path: Option<Path>,
        detail: String,
    ) -> RoutingDecision {
        RoutingDecision {
            detail,
            ..RoutingDecision::new(component_id, rule, leaf_path)
        }
    }

    /// asdict: component_id, rule, leaf_path, new_leaf, detail. `leaf_path` is a list, or `null` when it
    /// is None or empty.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert(
            "component_id".to_string(),
            Value::String(self.component_id.clone()),
        );
        d.insert("rule".to_string(), Value::String(self.rule.clone()));
        let leaf_path = match &self.leaf_path {
            Some(p) if !p.is_empty() => path_value(p),
            _ => Value::Null,
        };
        d.insert("leaf_path".to_string(), leaf_path);
        d.insert("new_leaf".to_string(), Value::Bool(self.new_leaf));
        d.insert("detail".to_string(), Value::String(self.detail.clone()));
        d
    }
}

/// `list(path)` as JSON.
fn path_value(path: &[String]) -> Value {
    Value::Array(path.iter().map(|s| Value::String(s.clone())).collect())
}

/// The repaired tree and every decision of step 2.
#[derive(Debug, Clone, PartialEq)]
pub struct RepairResult {
    pub tree: Map<String, Value>,
    pub renamed: IndexMap<String, String>,
    pub removed: Vec<(String, Path)>,
    pub routing: Vec<RoutingDecision>,
    pub orphans: Vec<String>,
    pub deleted_nodes: Vec<Path>,
    pub created_leaves: Vec<Path>,
    pub growth: IndexMap<Path, f64>,
    pub growth_flagged: Vec<Path>,
    pub entered: IndexMap<Path, Vec<String>>,
    pub left: IndexMap<Path, Vec<String>>,
}

impl RepairResult {
    /// Every other field empty.
    pub fn new(tree: Map<String, Value>) -> RepairResult {
        RepairResult {
            tree,
            renamed: IndexMap::new(),
            removed: Vec::new(),
            routing: Vec::new(),
            orphans: Vec::new(),
            deleted_nodes: Vec::new(),
            created_leaves: Vec::new(),
            growth: IndexMap::new(),
            growth_flagged: Vec::new(),
            entered: IndexMap::new(),
            left: IndexMap::new(),
        }
    }

    /// `{"renamed", "removed", "routing", "orphans", "deleted_nodes", "created_leaves", "growth",
    /// "growth_flagged"}`: `renamed` sorted by old id, `removed` as `{"component_id", "leaf_path"}`,
    /// `orphans` sorted, `growth` as `"a/b" -> round(g, 4)`. `tree`, `entered` and `left` are not in it.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut renamed: Vec<(&String, &String)> = self.renamed.iter().collect();
        renamed.sort_by(|a, b| a.cmp(b));
        let renamed: Map<String, Value> = renamed
            .into_iter()
            .map(|(old, new)| (old.clone(), Value::String(new.clone())))
            .collect();
        let removed: Vec<Value> = self
            .removed
            .iter()
            .map(|(cid, path)| {
                let mut m = Map::new();
                m.insert("component_id".to_string(), Value::String(cid.clone()));
                m.insert("leaf_path".to_string(), path_value(path));
                Value::Object(m)
            })
            .collect();
        let mut orphans = self.orphans.clone();
        orphans.sort();
        let paths = |ps: &[Path]| Value::Array(ps.iter().map(|p| path_value(p)).collect());
        let mut growth = Map::new();
        for (path, g) in &self.growth {
            growth.insert(path.join("/"), Value::from(round_half_even(*g, 4)));
        }

        let mut d = Map::new();
        d.insert("renamed".to_string(), Value::Object(renamed));
        d.insert("removed".to_string(), Value::Array(removed));
        d.insert(
            "routing".to_string(),
            Value::Array(
                self.routing
                    .iter()
                    .map(|r| Value::Object(r.to_dict()))
                    .collect(),
            ),
        );
        d.insert(
            "orphans".to_string(),
            Value::Array(orphans.into_iter().map(Value::String).collect()),
        );
        d.insert("deleted_nodes".to_string(), paths(&self.deleted_nodes));
        d.insert("created_leaves".to_string(), paths(&self.created_leaves));
        d.insert("growth".to_string(), Value::Object(growth));
        d.insert("growth_flagged".to_string(), paths(&self.growth_flagged));
        d
    }
}

/// What the rule-4 callable gets (Python's `context` dict: "tree", "owner", "graph", maybe "purpose").
#[derive(Debug, Clone, Copy)]
pub struct RoutingContext<'a> {
    pub tree: &'a Map<String, Value>,
    pub owner: &'a IndexMap<String, Path>,
    pub graph: &'a IndexMap<String, Node>,
    /// `Some(ownership::PURPOSE_OWNERSHIP)` in step 3a; None in tree repair (`context.get("purpose")`).
    pub purpose: Option<&'a str>,
}

/// `Callable[[list[str], dict], list[RoutingDecision]]`: (orphan ids, context) -> decisions.
pub type OrphanRouter<'r> =
    &'r mut dyn FnMut(&[String], &RoutingContext<'_>) -> Result<Vec<RoutingDecision>, Raised>;

/// `os.path.dirname(rel.replace("\\", "/"))`.
fn dirname(rel: &str) -> String {
    crate::py::path::dirname(&rel.replace('\\', "/"))
}

/// `Counter(items).most_common(1)[0]`: the highest count, the first counted key among equals.
fn most_common<'p>(items: impl IntoIterator<Item = &'p Path>) -> Option<(&'p Path, usize)> {
    let mut counts: IndexMap<&'p Path, usize> = IndexMap::new();
    for item in items {
        *counts.entry(item).or_insert(0) += 1;
    }
    let mut best: Option<(&'p Path, usize)> = None;
    for (path, n) in counts {
        if best.is_none_or(|(_, m)| n > m) {
            best = Some((path, n));
        }
    }
    best
}

/// Rules 1 to 3 for one component. None when no rule places it. A tie goes to the node counted first.
pub fn route_by_rules(
    cid: &str,
    node: &Node,
    owner: &IndexMap<String, Path>,
    new_graph: &IndexMap<String, Node>,
    opts: &UpdateOptions,
) -> Option<RoutingDecision> {
    // Rule 1: same file already tracked.
    let same_file = owner.iter().filter_map(|(c, path)| {
        let other = new_graph.get(c)?;
        (other.relative_path == node.relative_path).then_some(path)
    });
    if let Some((leaf, n)) = most_common(same_file) {
        return Some(RoutingDecision::with_detail(
            cid,
            RULE_SAME_FILE,
            Some(leaf.clone()),
            format!("{n} tracked components in file"),
        ));
    }
    // Rule 2: same directory, single leaf.
    let d = dirname(&node.relative_path);
    let mut same_dir: Vec<&Path> = Vec::new();
    for (c, path) in owner {
        let Some(other) = new_graph.get(c) else {
            continue;
        };
        if dirname(&other.relative_path) == d && !same_dir.contains(&path) {
            same_dir.push(path);
            if same_dir.len() > 1 {
                break; // two leaves: rule 2 does not place it
            }
        }
    }
    if let [only] = same_dir.as_slice() {
        return Some(RoutingDecision::with_detail(
            cid,
            RULE_SAME_DIR,
            Some((*only).clone()),
            format!("dir {}", repr_str(&d)),
        ));
    }
    // Rule 3: neighbour majority.
    let mut neighbours: BTreeSet<&str> = node.depends_on.iter().map(String::as_str).collect();
    for (c, other) in new_graph {
        if other.depends_on.contains(cid) {
            neighbours.insert(c.as_str());
        }
    }
    let owners: Vec<&Path> = neighbours
        .iter()
        .filter_map(|c| T::resolve_owner(owner, c))
        .collect();
    if let Some((leaf, n)) = most_common(owners.iter().copied()) {
        let total = owners.len();
        let share = n as f64 / total as f64;
        if share >= opts.tau_nb {
            return Some(RoutingDecision::with_detail(
                cid,
                RULE_NEIGHBOR,
                Some(leaf.clone()),
                format!("{n}/{total} neighbours ({share:.2})"),
            ));
        }
    }
    None
}

/// A name for a new leaf that no module of the tree has (`sanitize_module_name`, `resolve_unique_name`).
pub fn unique_leaf_name(tree: &Map<String, Value>, requested: &str, parent: &[String]) -> String {
    let taken = collect_module_tree_names(tree);
    let parent_name = parent.last().map(String::as_str);
    resolve_unique_name(&sanitize_module_name(requested), parent_name, &taken)
}

/// `{path: set(components_of(info))}` of every node, in pre-order.
fn component_sets(tree: &Map<String, Value>) -> IndexMap<Path, BTreeSet<String>> {
    T::iter_nodes(tree, &[])
        .into_iter()
        .map(|(p, info)| (p, T::components_of(info).into_iter().collect()))
        .collect()
}

/// A repaired COPY of `tree` and every decision taken. `tracked_new`: the ids the new build selected.
/// Err: the router's error, a KeyError of the tree edits, IndexError for a router's new leaf with an
/// empty path. Logs `Tree repair: N renamed, ..`.
pub fn repair_tree(
    tree: &Map<String, Value>,
    diff: &GraphDiff,
    new_graph: &IndexMap<String, Node>,
    tracked_new: &BTreeSet<String>,
    opts: &UpdateOptions,
    route_orphans: Option<OrphanRouter<'_>>,
) -> Result<RepairResult, Raised> {
    let mut tree = T::copy_tree(tree);
    let before = component_sets(&tree);
    let mut result = RepairResult::new(Map::new());

    // Rename: rewrite ids in place.
    for (old_id, new_id) in &diff.renamed {
        if !T::rename_component(&mut tree, old_id, new_id).is_empty() {
            result.renamed.insert(old_id.clone(), new_id.clone());
        }
    }

    // Delete: remove, then drop empty nodes.
    let owner_before = T::owner_map(&tree);
    for cid in &diff.deleted {
        if let Some(path) = owner_before.get(cid) {
            T::remove_component(&mut tree, cid);
            result.removed.push((cid.clone(), path.clone()));
        }
    }
    result.deleted_nodes = T::prune_empty(&mut tree);

    // Add: route every added component that the new build selected as tracked.
    let mut owner = T::owner_map(&tree);
    let mut orphans: Vec<String> = Vec::new();
    for cid in diff.added.iter().filter(|c| tracked_new.contains(*c)) {
        let Some(node) = new_graph.get(cid) else {
            continue;
        };
        let Some(decision) = route_by_rules(cid, node, &owner, new_graph, opts) else {
            orphans.push(cid.clone());
            continue;
        };
        let path = decision.leaf_path.clone().unwrap_or_default();
        T::add_component(&mut tree, &path, cid)?;
        owner.insert(cid.clone(), path);
        result.routing.push(decision);
    }
    for cid in diff.added.iter().filter(|c| !tracked_new.contains(*c)) {
        result.routing.push(RoutingDecision::with_detail(
            cid,
            RULE_UNTRACKED,
            None,
            "not a selected leaf node".to_string(),
        ));
    }

    // Rule 4: orphans.
    match route_orphans {
        Some(router) if !orphans.is_empty() && opts.use_routing_agent => {
            let decisions = {
                let context = RoutingContext {
                    tree: &tree,
                    owner: &owner,
                    graph: new_graph,
                    purpose: None,
                };
                router(&orphans, &context)?
            };
            let mut decided: IndexMap<String, RoutingDecision> = IndexMap::new();
            for d in decisions {
                decided.insert(d.component_id.clone(), d);
            }
            for cid in &orphans {
                let mut d = match decided.shift_remove(cid) {
                    None => {
                        result.routing.push(RoutingDecision::with_detail(
                            cid,
                            RULE_AGENT,
                            None,
                            "agent left untracked".to_string(),
                        ));
                        result.orphans.push(cid.clone());
                        continue;
                    }
                    Some(d) => d,
                };
                let Some(leaf_path) = d.leaf_path.clone() else {
                    result.routing.push(d);
                    result.orphans.push(cid.clone());
                    continue;
                };
                let leaf_path = if d.new_leaf && T::node_at(&tree, &leaf_path).is_none() {
                    let Some((name, parent)) = leaf_path.split_last() else {
                        return Err(BuiltinError::IndexError(
                            "tuple index out of range".to_string(),
                        )
                        .into());
                    };
                    if !parent.is_empty() && T::node_at(&tree, parent).is_none() {
                        result.routing.push(RoutingDecision::with_detail(
                            cid,
                            RULE_AGENT,
                            None,
                            format!("unknown parent {}", T::path_repr(parent)),
                        ));
                        result.orphans.push(cid.clone());
                        continue;
                    }
                    let name = unique_leaf_name(&tree, name, parent);
                    let rel = new_graph
                        .get(cid)
                        .map(|n| n.relative_path.as_str())
                        .unwrap_or("");
                    let hint = dirname(rel);
                    let hint = if hint.is_empty() {
                        ".".to_string()
                    } else {
                        hint
                    };
                    let new_path = T::insert_leaf(&mut tree, parent, &name, &[], Some(&hint))?;
                    result.created_leaves.push(new_path.clone());
                    new_path
                } else if T::node_at(&tree, &leaf_path).is_none() {
                    result.routing.push(RoutingDecision::with_detail(
                        cid,
                        RULE_AGENT,
                        None,
                        format!("unknown leaf {}", T::path_repr(&leaf_path)),
                    ));
                    result.orphans.push(cid.clone());
                    continue;
                } else {
                    leaf_path
                };
                T::add_component(&mut tree, &leaf_path, cid)?;
                owner.insert(cid.clone(), leaf_path.clone());
                d.leaf_path = Some(leaf_path);
                d.rule = RULE_AGENT.to_string();
                result.routing.push(d);
            }
        }
        _ => {
            for cid in &orphans {
                result.routing.push(RoutingDecision::with_detail(
                    cid,
                    RULE_AGENT,
                    None,
                    "no routing agent".to_string(),
                ));
            }
            result.orphans.extend(orphans);
        }
    }

    // Tree deltas and growth check per unit.
    let after = component_sets(&tree);
    let empty = BTreeSet::new();
    for (path, now) in &after {
        let was = before.get(path).unwrap_or(&empty);
        let entered: Vec<String> = now.difference(was).cloned().collect();
        let left: Vec<String> = was.difference(now).cloned().collect();
        let is_leaf = T::node_at(&tree, path).is_none_or(T::is_leaf);
        if is_leaf && !entered.is_empty() && !now.is_empty() {
            let g = entered.len() as f64 / now.len() as f64;
            result.growth.insert(path.clone(), g);
            if !result.created_leaves.contains(path) && g >= opts.tau_grow {
                result.growth_flagged.push(path.clone());
            }
        }
        if !entered.is_empty() {
            result.entered.insert(path.clone(), entered);
        }
        if !left.is_empty() {
            result.left.insert(path.clone(), left);
        }
    }
    for (path, was) in &before {
        if !after.contains_key(path) && !was.is_empty() {
            result
                .left
                .insert(path.clone(), was.iter().cloned().collect());
        }
    }

    LOGGER.info(&format!(
        "Tree repair: {} renamed, {} removed, {} routed, {} orphans, {} nodes deleted, \
         {} leaves created, {} growth-flagged",
        result.renamed.len(),
        result.removed.len(),
        result
            .routing
            .iter()
            .filter(|r| r.leaf_path.is_some())
            .count(),
        result.orphans.len(),
        result.deleted_nodes.len(),
        result.created_leaves.len(),
        result.growth_flagged.len(),
    ));
    result.tree = tree;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(names: &[&str]) -> Path {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_routing_decision_to_dict_empty_path_is_null() {
        let d = RoutingDecision::new("a::f", RULE_AGENT, Some(Vec::new()));
        assert_eq!(
            Value::Object(d.to_dict()),
            json!({"component_id": "a::f", "rule": "4:routing_agent", "leaf_path": null,
                   "new_leaf": false, "detail": ""})
        );
        let none = RoutingDecision::new("a::f", RULE_UNTRACKED, None);
        assert_eq!(none.to_dict()["leaf_path"], Value::Null);
        let mut placed = RoutingDecision::new("a::f", RULE_SAME_FILE, Some(p(&["core", "auth"])));
        placed.new_leaf = true;
        placed.detail = "x".into();
        let keys: Vec<String> = placed.to_dict().keys().cloned().collect();
        assert_eq!(
            keys,
            ["component_id", "rule", "leaf_path", "new_leaf", "detail"]
        );
        assert_eq!(placed.to_dict()["leaf_path"], json!(["core", "auth"]));
    }

    #[test]
    fn test_repair_result_to_dict_sorted_and_rounded() {
        let mut r = RepairResult::new(Map::new());
        r.renamed.insert("z".into(), "z2".into());
        r.renamed.insert("a".into(), "a2".into());
        r.removed.push(("gone".into(), p(&["m", "n"])));
        r.orphans = vec!["o2".into(), "o1".into()];
        r.deleted_nodes.push(p(&["m"]));
        r.created_leaves.push(p(&["new"]));
        r.growth.insert(p(&["core", "auth"]), 2.0 / 3.0);
        r.growth.insert(p(&["new"]), 1.0);
        r.growth_flagged.push(p(&["core", "auth"]));
        r.entered.insert(p(&["x"]), vec!["y".into()]);
        let d = r.to_dict();
        let keys: Vec<String> = d.keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "renamed",
                "removed",
                "routing",
                "orphans",
                "deleted_nodes",
                "created_leaves",
                "growth",
                "growth_flagged"
            ]
        );
        let renamed: Vec<&String> = d["renamed"].as_object().unwrap().keys().collect();
        assert_eq!(renamed, ["a", "z"]);
        assert_eq!(
            d["removed"],
            json!([{"component_id": "gone", "leaf_path": ["m", "n"]}])
        );
        assert_eq!(d["orphans"], json!(["o1", "o2"]));
        assert_eq!(d["deleted_nodes"], json!([["m"]]));
        assert_eq!(d["created_leaves"], json!([["new"]]));
        assert_eq!(d["growth"]["core/auth"].as_f64(), Some(0.6667));
        assert!(d["growth"]["new"].is_f64());
        assert_eq!(d["growth"]["new"].as_f64(), Some(1.0));
        assert_eq!(d["growth_flagged"], json!([["core", "auth"]]));
    }

    fn node(id: &str, rel: &str, deps: &[&str]) -> (String, Node) {
        let v = json!({"id": id, "name": id, "component_type": "function", "file_path": format!("/r/{rel}"),
                       "relative_path": rel, "depends_on": deps});
        (id.to_string(), serde_json::from_value(v).expect("node"))
    }

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    /// The same case run on the Python version (its output is pasted below).
    #[test]
    fn test_repair_tree_rules_router_and_deltas_match_python() {
        let tree = match json!({
            "core": {"components": ["a/x.py::A", "a/y.py::B", "b/z.py::C"], "children": {
                "auth": {"components": ["a/x.py::A", "a/y.py::B"], "children": {}},
                "zed": {"components": ["b/z.py::C"], "children": {}}}},
            "misc": {"components": ["c/q.py::Q", "c/old.py::D"], "children": {}},
            "gone": {"components": ["c/old.py::E"], "children": {}}
        }) {
            Value::Object(m) => m,
            _ => unreachable!(),
        };
        let graph: IndexMap<String, Node> = [
            node("a/x.py::A", "a/x.py", &[]),
            node("a/y.py::B", "a/y.py", &[]),
            node("b/z.py::C", "b/z.py", &[]),
            node("c/q.py::Q", "c/q.py", &[]),
            node("a/x.py::A2", "a/x.py", &[]),
            node("a/w.py::W", "a/w.py", &[]),
            node(
                "d/n.py::N1",
                "d/n.py",
                &["b/z.py::C", "a/x.py::A", "a/y.py::B"],
            ),
            node("e/o.py::O1", "e/o.py", &[]),
            node("e/o.py::O2", "e/o.py", &[]),
            node("e/o.py::O3", "e/o.py", &[]),
            node("u.py::U", "u.py", &[]),
        ]
        .into_iter()
        .collect();
        let mut diff = GraphDiff::default();
        diff.added = set(&[
            "a/x.py::A2",
            "a/w.py::W",
            "d/n.py::N1",
            "e/o.py::O1",
            "e/o.py::O2",
            "e/o.py::O3",
            "u.py::U",
        ]);
        diff.deleted = set(&["c/old.py::E", "c/old.py::D"]);
        diff.renamed.insert("c/q.py::Q0".into(), "c/q.py::Q".into());
        diff.renamed.insert("nothing".into(), "x".into());
        let mut tracked = diff.added.clone();
        tracked.remove("u.py::U");
        let mut calls = 0;
        let mut router = |orphans: &[String],
                          ctx: &RoutingContext<'_>|
         -> Result<Vec<RoutingDecision>, Raised> {
            calls += 1;
            assert_eq!(orphans, ["e/o.py::O1", "e/o.py::O2", "e/o.py::O3"]);
            assert!(ctx.purpose.is_none());
            let mk = |cid: &str, path: Option<&[&str]>, detail: &str| RoutingDecision {
                detail: detail.into(),
                ..RoutingDecision::new(
                    cid,
                    "x",
                    path.map(|p| p.iter().map(|s| s.to_string()).collect()),
                )
            };
            Ok(vec![
                mk("e/o.py::O1", Some(&["misc"]), "r1"),
                mk("e/o.py::O2", Some(&["core", "nope"]), "r2"),
                mk("e/o.py::O3", None, "r3"),
                mk("e/o.py::O1", Some(&["core", "zed"]), "r1b"),
            ])
        };
        let r = repair_tree(
            &tree,
            &diff,
            &graph,
            &tracked,
            &UpdateOptions::default(),
            Some(&mut router),
        )
        .unwrap();
        assert_eq!(calls, 1);
        let expected: Value = serde_json::from_str(r#"{"renamed": {}, "removed": [{"component_id": "c/old.py::D", "leaf_path": ["misc"]}, {"component_id": "c/old.py::E", "leaf_path": ["gone"]}], "routing": [{"component_id": "a/w.py::W", "rule": "2:same_dir", "leaf_path": ["core", "auth"], "new_leaf": false, "detail": "dir 'a'"}, {"component_id": "a/x.py::A2", "rule": "1:same_file", "leaf_path": ["core", "auth"], "new_leaf": false, "detail": "1 tracked components in file"}, {"component_id": "d/n.py::N1", "rule": "3:neighbor_majority", "leaf_path": ["core", "auth"], "new_leaf": false, "detail": "2/3 neighbours (0.67)"}, {"component_id": "u.py::U", "rule": "untracked", "leaf_path": null, "new_leaf": false, "detail": "not a selected leaf node"}, {"component_id": "e/o.py::O1", "rule": "4:routing_agent", "leaf_path": ["core", "zed"], "new_leaf": false, "detail": "r1b"}, {"component_id": "e/o.py::O2", "rule": "4:routing_agent", "leaf_path": null, "new_leaf": false, "detail": "unknown leaf ('core', 'nope')"}, {"component_id": "e/o.py::O3", "rule": "x", "leaf_path": null, "new_leaf": false, "detail": "r3"}], "orphans": ["e/o.py::O2", "e/o.py::O3"], "deleted_nodes": [["gone"]], "created_leaves": [], "growth": {"core/auth": 0.6, "core/zed": 0.5}, "growth_flagged": [["core", "auth"], ["core", "zed"]]}"#).unwrap();
        assert_eq!(Value::Object(r.to_dict()), expected);
        let expected_tree: Value = serde_json::from_str(r#"{"core": {"components": ["a/x.py::A", "a/y.py::B", "b/z.py::C", "a/w.py::W", "a/x.py::A2", "d/n.py::N1", "e/o.py::O1"], "children": {"auth": {"components": ["a/x.py::A", "a/y.py::B", "a/w.py::W", "a/x.py::A2", "d/n.py::N1"], "children": {}}, "zed": {"components": ["b/z.py::C", "e/o.py::O1"], "children": {}}}}, "misc": {"components": ["c/q.py::Q"], "children": {}}}"#).unwrap();
        assert_eq!(Value::Object(r.tree.clone()), expected_tree);
        let tree_keys: Vec<&String> = r.tree.keys().collect();
        assert_eq!(tree_keys, ["core", "misc"]);
        let entered: Vec<(String, Vec<String>)> = r
            .entered
            .iter()
            .map(|(k, v)| (k.join("/"), v.clone()))
            .collect();
        assert_eq!(
            entered,
            vec![
                (
                    "core".to_string(),
                    vec![
                        "a/w.py::W".to_string(),
                        "a/x.py::A2".into(),
                        "d/n.py::N1".into(),
                        "e/o.py::O1".into()
                    ]
                ),
                (
                    "core/auth".to_string(),
                    vec![
                        "a/w.py::W".to_string(),
                        "a/x.py::A2".into(),
                        "d/n.py::N1".into()
                    ]
                ),
                ("core/zed".to_string(), vec!["e/o.py::O1".to_string()]),
            ]
        );
        let left: Vec<(String, Vec<String>)> = r
            .left
            .iter()
            .map(|(k, v)| (k.join("/"), v.clone()))
            .collect();
        assert_eq!(
            left,
            vec![
                ("misc".to_string(), vec!["c/old.py::D".to_string()]),
                ("gone".to_string(), vec!["c/old.py::E".to_string()]),
            ]
        );
    }
}
