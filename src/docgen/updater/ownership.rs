//! Step 3a: an effective owner for changed components that no node tracks.
//! Port of `codewiki/src/be/updater/ownership.py`.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::updater::graph_diff::GraphDiff;
use crate::docgen::updater::options::UpdateOptions;
use crate::docgen::updater::tree::{self as T, Path};
use crate::docgen::updater::tree_repair::{
    route_by_rules, OrphanRouter, RepairResult, RoutingContext, RoutingDecision, RULE_AGENT,
};
use crate::py::exceptions::Raised;
use crate::py::fmt::repr_value;
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.ownership");

pub const PURPOSE_OWNERSHIP: &str = "ownership";

/// The effective owner of one changed component that no leaf tracks.
#[derive(Debug, Clone, PartialEq)]
pub struct Adoption {
    pub decision: RoutingDecision,
    /// true: the component is only in the old graph.
    pub deleted: bool,
}

impl Adoption {
    pub fn new(decision: RoutingDecision, deleted: bool) -> Adoption {
        Adoption { decision, deleted }
    }

    pub fn component_id(&self) -> &str {
        &self.decision.component_id
    }

    /// The decision's path; `&[]` when it has none (Python: an `assert`).
    pub fn leaf_path(&self) -> &[String] {
        self.decision.leaf_path.as_deref().unwrap_or(&[])
    }

    pub fn rule(&self) -> &str {
        &self.decision.rule
    }

    /// `{"component_id", "rule", "leaf_path", "detail", "deleted"}`.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert(
            "component_id".to_string(),
            Value::String(self.component_id().to_string()),
        );
        d.insert("rule".to_string(), Value::String(self.rule().to_string()));
        d.insert(
            "leaf_path".to_string(),
            Value::Array(
                self.leaf_path()
                    .iter()
                    .map(|s| Value::String(s.clone()))
                    .collect(),
            ),
        );
        d.insert(
            "detail".to_string(),
            Value::String(self.decision.detail.clone()),
        );
        d.insert("deleted".to_string(), Value::Bool(self.deleted));
        d
    }
}

/// Changed or deleted ids (sorted) with no owner in either tree, also not through their class, minus the
/// added components the repair step left untracked on purpose.
pub fn untracked_changed(
    diff: &GraphDiff,
    old_owner: &IndexMap<String, Path>,
    new_owner: &IndexMap<String, Path>,
    repair: Option<&RepairResult>,
) -> Vec<String> {
    let left_out: BTreeSet<&str> = repair
        .map(|r| {
            r.routing
                .iter()
                .filter(|d| d.leaf_path.is_none())
                .map(|d| d.component_id.as_str())
                .collect()
        })
        .unwrap_or_default();
    let mut ids = diff.changed_ids();
    ids.extend(diff.deleted.iter().cloned());
    ids.into_iter()
        .filter(|cid| !left_out.contains(cid.as_str()))
        .filter(|cid| {
            T::resolve_owner(new_owner, cid).is_none() && T::resolve_owner(old_owner, cid).is_none()
        })
        .collect()
}

/// id -> Adoption for every changed untracked component that rules 1 to 3 can place, then the router for
/// the rest (context purpose "ownership"). `{}` when `opts.use_ownership_closure` is off.
/// Logs `Ownership closure: ..`.
#[allow(clippy::too_many_arguments)]
pub fn close_ownership(
    diff: &GraphDiff,
    old_tree: &Map<String, Value>,
    new_tree: &Map<String, Value>,
    old_graph: &IndexMap<String, Node>,
    new_graph: &IndexMap<String, Node>,
    opts: &UpdateOptions,
    route_orphans: Option<OrphanRouter<'_>>,
    repair: Option<&RepairResult>,
) -> Result<IndexMap<String, Adoption>, Raised> {
    let mut adopted: IndexMap<String, Adoption> = IndexMap::new();
    if !opts.use_ownership_closure {
        return Ok(adopted);
    }
    let old_owner = T::owner_map(old_tree);
    let new_owner = T::owner_map(new_tree);
    let candidates = untracked_changed(diff, &old_owner, &new_owner, repair);
    if candidates.is_empty() {
        return Ok(adopted);
    }

    let mut unplaced: Vec<String> = Vec::new();
    for cid in &candidates {
        let deleted = !new_graph.contains_key(cid) && old_graph.contains_key(cid);
        let (graph, owner) = if deleted {
            (old_graph, &old_owner)
        } else {
            (new_graph, &new_owner)
        };
        let Some(node) = graph.get(cid) else {
            continue;
        };
        match route_by_rules(cid, node, owner, graph, opts) {
            Some(decision) => {
                adopted.insert(cid.clone(), Adoption::new(decision, deleted));
            }
            // No page can answer for a vanished untracked component.
            None if deleted => {}
            None => unplaced.push(cid.clone()),
        }
    }

    if let Some(router) = route_orphans.filter(|_| !unplaced.is_empty() && opts.use_routing_agent) {
        let context = RoutingContext {
            tree: new_tree,
            owner: &new_owner,
            graph: new_graph,
            purpose: Some(PURPOSE_OWNERSHIP),
        };
        for mut d in router(&unplaced, &context)? {
            if !unplaced.contains(&d.component_id) || adopted.contains_key(&d.component_id) {
                continue;
            }
            // Left untracked, or a new leaf: the tree is not changed here.
            let placed = match &d.leaf_path {
                Some(path) => !d.new_leaf && T::node_at(new_tree, path).is_some(),
                None => false,
            };
            if !placed {
                continue;
            }
            d.rule = RULE_AGENT.to_string();
            adopted.insert(d.component_id.clone(), Adoption::new(d, false));
        }
    }

    let mut by_rule: Map<String, Value> = Map::new();
    for a in adopted.values() {
        let n = by_rule.get(a.rule()).and_then(Value::as_i64).unwrap_or(0);
        by_rule.insert(a.rule().to_string(), Value::from(n + 1));
    }
    LOGGER.info(&format!(
        "Ownership closure: {} untracked changed, {} adopted {}, {} left as context",
        candidates.len(),
        adopted.len(),
        repr_value(&Value::Object(by_rule)),
        candidates.len() - adopted.len(),
    ));
    Ok(adopted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_adoption_to_dict_key_order() {
        let mut d = RoutingDecision::new(
            "a.py::f",
            RULE_AGENT,
            Some(vec!["core".into(), "auth".into()]),
        );
        d.detail = "1 tracked components in file".into();
        let a = Adoption::new(d, true);
        let dict = a.to_dict();
        let keys: Vec<String> = dict.keys().cloned().collect();
        assert_eq!(
            keys,
            ["component_id", "rule", "leaf_path", "detail", "deleted"]
        );
        assert_eq!(
            Value::Object(dict),
            json!({"component_id": "a.py::f", "rule": "4:routing_agent", "leaf_path": ["core", "auth"],
                   "detail": "1 tracked components in file", "deleted": true})
        );
        let none = Adoption::new(RoutingDecision::new("x", RULE_AGENT, None), false);
        assert_eq!(none.leaf_path(), &[] as &[String]);
        assert_eq!(none.to_dict()["leaf_path"], json!([]));
    }
}
