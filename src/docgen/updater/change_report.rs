//! Step 3 and the ratios of step 4: per-leaf change reports, the active set, the run order.
//! Port of `codewiki/src/be/updater/change_report.py`.

use std::collections::{BTreeSet, HashMap};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::updater::graph_diff::GraphDiff;
use crate::docgen::updater::options::UpdateOptions;
use crate::docgen::updater::ownership::Adoption;
use crate::docgen::updater::reference_index::{unique_names_of, ReferenceIndex};
use crate::docgen::updater::tree::{self, Path};
use crate::docgen::updater::tree_repair::RepairResult;
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.change_report");

pub const MODE_EDIT: &str = "edit";
pub const MODE_CREATE: &str = "create";
pub const MODE_DELETE: &str = "delete";

#[derive(Debug, Clone, PartialEq)]
pub struct LeafReport {
    pub leaf_path: Path,
    pub mode: String,
    /// Changed components of this unit.
    pub own: Vec<String>,
    /// Own entries this unit does not list: changed components no leaf tracks, given to this leaf as
    /// effective owner (step 3a). id -> placement rule.
    pub adopted: IndexMap<String, String>,
    /// Components used by this unit whose contract moved.
    pub up: Vec<String>,
    /// Untracked changes next to this unit.
    pub context: Vec<String>,
    /// Things the page refers to that changed or vanished.
    pub refch: Vec<String>,
    pub entered: Vec<String>,
    pub left: Vec<String>,
    pub children_added: Vec<String>,
    pub children_removed: Vec<String>,
    pub reclustered: bool,
}

fn texts(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| Value::String(s.clone())).collect())
}

impl LeafReport {
    /// `LeafReport(leaf_path=p)`: mode MODE_EDIT, every list empty, reclustered false.
    pub fn new(leaf_path: Path) -> LeafReport {
        LeafReport {
            leaf_path,
            mode: MODE_EDIT.to_string(),
            own: Vec::new(),
            adopted: IndexMap::new(),
            up: Vec::new(),
            context: Vec::new(),
            refch: Vec::new(),
            entered: Vec::new(),
            left: Vec::new(),
            children_added: Vec::new(),
            children_removed: Vec::new(),
            reclustered: false,
        }
    }

    pub fn page(&self) -> &str {
        tree::page_stem(&self.leaf_path)
    }

    /// True when nothing but `context` may be set: `context` (untracked changes next to this leaf) is
    /// information for an agent that runs anyway; on its own it never activates a leaf.
    pub fn is_empty(&self) -> bool {
        !(!self.own.is_empty()
            || !self.up.is_empty()
            || !self.refch.is_empty()
            || !self.entered.is_empty()
            || !self.left.is_empty()
            || !self.children_added.is_empty()
            || !self.children_removed.is_empty()
            || self.reclustered)
    }

    /// asdict (the 12 fields, in order), then `"page"` as the last key.
    pub fn to_dict(&self) -> Map<String, Value> {
        let adopted: Map<String, Value> = self
            .adopted
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let mut d = Map::new();
        d.insert("leaf_path".into(), texts(&self.leaf_path));
        d.insert("mode".into(), Value::String(self.mode.clone()));
        d.insert("own".into(), texts(&self.own));
        d.insert("adopted".into(), Value::Object(adopted));
        d.insert("up".into(), texts(&self.up));
        d.insert("context".into(), texts(&self.context));
        d.insert("refch".into(), texts(&self.refch));
        d.insert("entered".into(), texts(&self.entered));
        d.insert("left".into(), texts(&self.left));
        d.insert("children_added".into(), texts(&self.children_added));
        d.insert("children_removed".into(), texts(&self.children_removed));
        d.insert("reclustered".into(), Value::Bool(self.reclustered));
        d.insert("page".into(), Value::String(self.page().to_string()));
        d
    }
}

/// What the leaf agent reads of a report. Python passes a `LeafReport` or the orchestrator's proxy for
/// the whole-repository leaf, which answers `page` and `leaf_path` itself.
pub trait ReportView {
    fn page(&self) -> &str;
    fn leaf_path(&self) -> &[String];
    /// Every other attribute: the report itself.
    fn report(&self) -> &LeafReport;
}

impl ReportView for LeafReport {
    fn page(&self) -> &str {
        LeafReport::page(self)
    }

    fn leaf_path(&self) -> &[String] {
        &self.leaf_path
    }

    fn report(&self) -> &LeafReport {
        self
    }
}

fn out_edges(
    cid: &str,
    old: &IndexMap<String, Node>,
    new: &IndexMap<String, Node>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for graph in [old, new] {
        if let Some(node) = graph.get(cid) {
            out.extend(node.depends_on.iter().cloned());
        }
    }
    out
}

fn children_names(tree: &Map<String, Value>, path: &[String]) -> BTreeSet<String> {
    match tree::node_at(tree, path) {
        Some(info) if !info.is_empty() => match info.get("children") {
            Some(Value::Object(ch)) => ch.keys().cloned().collect(),
            _ => BTreeSet::new(),
        },
        _ => BTreeSet::new(),
    }
}

/// `resolve_owner(new) or resolve_owner(old)`: an owner path is never empty, so `or` is `Option::or`.
fn owner_in(
    new_owner: &IndexMap<String, Path>,
    old_owner: &IndexMap<String, Path>,
    cid: &str,
) -> Option<Path> {
    tree::resolve_owner(new_owner, cid)
        .or_else(|| tree::resolve_owner(old_owner, cid))
        .cloned()
}

/// One report per unit of the new tree, then one MODE_DELETE report per deleted unit.
///
/// `adopted` (step 3a, `ownership::close_ownership`) maps a changed component that no leaf tracks to
/// its effective owner; it enters that leaf's Own exactly like a tracked component.
#[allow(clippy::too_many_arguments)]
pub fn build_reports(
    diff: &GraphDiff,
    old_tree: &Map<String, Value>,
    new_tree: &Map<String, Value>,
    old_graph: &IndexMap<String, Node>,
    new_graph: &IndexMap<String, Node>,
    ref_index: Option<&ReferenceIndex>,
    repair: &RepairResult,
    opts: &UpdateOptions,
    reclustered: Option<&BTreeSet<Path>>,
    adopted: Option<&IndexMap<String, Adoption>>,
) -> IndexMap<Path, LeafReport> {
    let no_recluster = BTreeSet::new();
    let reclustered = reclustered.unwrap_or(&no_recluster);
    let no_adoption = IndexMap::new();
    let adopted = adopted.unwrap_or(&no_adoption);
    let old_owner = tree::owner_map(old_tree);
    let new_owner = tree::owner_map(new_tree);

    let owner_of = |cid: &str| -> Option<Path> {
        owner_in(&new_owner, &old_owner, cid)
            .or_else(|| adopted.get(cid).map(|a| a.leaf_path().to_vec()))
    };

    let old_units: BTreeSet<Path> = tree::unit_paths(old_tree).into_iter().collect();
    let new_units = tree::unit_paths(new_tree);
    let mut reports: IndexMap<Path, LeafReport> = new_units
        .into_iter()
        .map(|p| (p.clone(), LeafReport::new(p)))
        .collect();

    let changed_ids = diff.changed_ids();

    // Own: changed components in comp_t(l) ∪ comp_{t+1}(l). An untracked method counts as its class's
    // (see tree::resolve_owner).
    let own_candidates: BTreeSet<&String> = changed_ids.iter().chain(&diff.deleted).collect();
    for cid in own_candidates {
        let mut owners: BTreeSet<Path> = BTreeSet::new();
        for o in [
            tree::resolve_owner(&new_owner, cid),
            tree::resolve_owner(&old_owner, cid),
        ] {
            if let Some(o) = o {
                owners.insert(o.clone());
            }
        }
        if let Some(old_id) = diff.record_for(cid).and_then(|rec| rec.old_id.as_deref()) {
            if !old_id.is_empty() {
                if let Some(o) = tree::resolve_owner(&old_owner, old_id) {
                    owners.insert(o.clone());
                }
            }
        }
        if owners.is_empty() {
            if let Some(a) = adopted.get(cid) {
                owners.insert(a.leaf_path().to_vec());
            }
        }
        for p in owners {
            let Some(rep) = reports.get_mut(&p) else {
                continue;
            };
            if !rep.own.contains(cid) {
                rep.own.push(cid.clone());
                if let Some(a) = adopted.get(cid) {
                    rep.adopted.insert(cid.clone(), a.rule().to_string());
                }
            }
        }
    }

    // Up: interface / deleted / renamed components used by this leaf's code.
    let contract_moved: BTreeSet<&String> = diff
        .interface
        .iter()
        .chain(&diff.deleted)
        .chain(diff.renamed.values())
        .collect();
    if opts.use_up && !contract_moved.is_empty() {
        let rev_old = tree::reverse_edges(old_graph);
        let rev_new = tree::reverse_edges(new_graph);
        let old_ids_of_renames: HashMap<&str, &str> = diff
            .renamed
            .iter()
            .map(|(k, v)| (v.as_str(), k.as_str()))
            .collect();
        for cid in contract_moved {
            let mut frontier: BTreeSet<String> = BTreeSet::from([cid.clone()]);
            if let Some(old_id) = old_ids_of_renames.get(cid.as_str()) {
                frontier.insert(old_id.to_string());
            }
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for _ in 0..opts.k_hop.max(1) {
                let mut nxt: BTreeSet<String> = BTreeSet::new();
                for x in &frontier {
                    for rev in [&rev_old, &rev_new] {
                        if let Some(users) = rev.get(x) {
                            nxt.extend(users.iter().cloned());
                        }
                    }
                }
                let nxt: BTreeSet<String> = nxt.difference(&seen).cloned().collect();
                seen.extend(nxt.iter().cloned());
                frontier = nxt;
            }
            let own_leaf = owner_of(cid).or_else(|| {
                let old_id = old_ids_of_renames.get(cid.as_str()).copied().unwrap_or("");
                tree::resolve_owner(&old_owner, old_id).cloned()
            });
            for user in &seen {
                let Some(p) = owner_in(&new_owner, &old_owner, user) else {
                    continue;
                };
                if own_leaf.as_ref() == Some(&p) {
                    continue;
                }
                let Some(rep) = reports.get_mut(&p) else {
                    continue;
                };
                if !rep.up.contains(cid) {
                    rep.up.push(cid.clone());
                }
            }
        }
    }

    // Untracked changed components that the closure could not place either: context for the leaves
    // owning their neighbours.
    for cid in &changed_ids {
        if owner_of(cid).is_some() {
            continue;
        }
        let mut neighbours = out_edges(cid, old_graph, new_graph);
        for graph in [new_graph, old_graph] {
            for (other, node) in graph {
                if node.depends_on.contains(cid) {
                    neighbours.insert(other.clone());
                }
            }
        }
        for n in &neighbours {
            let Some(p) = owner_in(&new_owner, &old_owner, n) else {
                continue;
            };
            let Some(rep) = reports.get_mut(&p) else {
                continue;
            };
            if !rep.context.contains(cid) {
                rep.context.push(cid.clone());
            }
        }
    }

    // RefCh: things this leaf's page refers to that changed or vanished.
    if let Some(ref_index) = ref_index.filter(|index| !index.is_empty()) {
        let deleted_pages: BTreeSet<&String> = repair
            .deleted_nodes
            .iter()
            .filter_map(|p| p.last())
            .collect();
        // Bare-name mentions count only when the contract moved (interface, delete, rename); a
        // body-only change does not make a mention stale.
        let gone_old: BTreeSet<String> = diff
            .deleted
            .iter()
            .chain(diff.renamed.keys())
            .cloned()
            .collect();
        let gone_new: BTreeSet<String> = diff
            .interface
            .iter()
            .chain(diff.renamed.values())
            .cloned()
            .collect();
        let mut gone_names = unique_names_of(old_graph, &gone_old);
        gone_names.extend(unique_names_of(new_graph, &gone_new));
        let mut ref_changed = changed_ids.clone();
        ref_changed.extend(diff.deleted.iter().cloned());
        ref_changed.extend(diff.renamed.keys().cloned());
        for rep in reports.values_mut() {
            let Some(refs) = ref_index.get(rep.page()).filter(|refs| !refs.is_empty()) else {
                continue;
            };
            let items = |kind: &str| refs.get(kind).map(Vec::as_slice).unwrap_or(&[]);
            let mut hits: Vec<String> = Vec::new();
            hits.extend(
                items("ids")
                    .iter()
                    .filter(|x| ref_changed.contains(*x))
                    .cloned(),
            );
            hits.extend(
                items("links")
                    .iter()
                    .filter(|x| deleted_pages.contains(x))
                    .map(|x| format!("{x}.md")),
            );
            hits.extend(
                items("names")
                    .iter()
                    .filter(|x| gone_names.contains(*x))
                    .cloned(),
            );
            let own_set: BTreeSet<&String> = rep.own.iter().collect();
            let refch: BTreeSet<String> =
                hits.into_iter().filter(|h| !own_set.contains(h)).collect();
            rep.refch = refch.into_iter().collect();
        }
    }

    // Tree changes.
    for (p, rep) in reports.iter_mut() {
        rep.entered = repair.entered.get(p).cloned().unwrap_or_default();
        rep.left = repair.left.get(p).cloned().unwrap_or_default();
        let old_children = children_names(old_tree, p);
        let new_children = children_names(new_tree, p);
        rep.children_added = new_children.difference(&old_children).cloned().collect();
        rep.children_removed = old_children.difference(&new_children).cloned().collect();
        rep.reclustered = reclustered.contains(p);
        if repair.created_leaves.contains(p) {
            rep.mode = MODE_CREATE.to_string();
        } else if !old_units.contains(p) && !reclustered.contains(p) {
            // A parent that became a unit (all children removed) or a brand new node.
            let mode = if tree::node_at(old_tree, p).is_none() {
                MODE_CREATE
            } else {
                MODE_EDIT
            };
            rep.mode = mode.to_string();
        }
    }

    // Deleted leaves: report with mode delete, keyed by the old path.
    for p in &repair.deleted_nodes {
        if reports.contains_key(p) {
            continue;
        }
        let mut rep = LeafReport::new(p.clone());
        rep.mode = MODE_DELETE.to_string();
        rep.left = repair.left.get(p).cloned().unwrap_or_default();
        if let Some(old_info) = tree::node_at(old_tree, p) {
            rep.own = tree::components_of(old_info)
                .into_iter()
                .filter(|c| diff.deleted.contains(c))
                .collect();
        }
        reports.insert(p.clone(), rep);
    }

    let active = active_set(&reports);
    LOGGER.info(&format!(
        "Change reports: {} units, {} active",
        reports.len(),
        active.len()
    ));
    reports
}

fn is_active(report: &LeafReport) -> bool {
    !report.is_empty() || report.mode != MODE_EDIT
}

/// The paths whose report is not empty or whose mode is not MODE_EDIT, in the map's order.
pub fn active_set(reports: &IndexMap<Path, LeafReport>) -> Vec<Path> {
    reports
        .iter()
        .filter(|(_, r)| is_active(r))
        .map(|(p, _)| p.clone())
        .collect()
}

/// `{"r_leaf", "r_tree", "n_active", "n_leaves", "n_structural"}` in this order.
pub fn fallback_ratios(
    reports: &IndexMap<Path, LeafReport>,
    new_tree: &Map<String, Value>,
    repair: &RepairResult,
    reclustered: Option<&BTreeSet<Path>>,
) -> Map<String, Value> {
    let n_leaves = tree::unit_paths(new_tree).len().max(1);
    let n_active = active_set(reports).len();
    let structural = repair.created_leaves.len()
        + repair.deleted_nodes.len()
        + reclustered.map_or(0, BTreeSet::len);
    let mut ratios = Map::new();
    ratios.insert(
        "r_leaf".into(),
        Value::from(n_active as f64 / n_leaves as f64),
    );
    ratios.insert(
        "r_tree".into(),
        Value::from(structural as f64 / n_leaves as f64),
    );
    ratios.insert("n_active".into(), Value::from(n_active));
    ratios.insert("n_leaves".into(), Value::from(n_leaves));
    ratios.insert("n_structural".into(), Value::from(structural));
    ratios
}

/// Used units before their users (the lifted dependency: if A uses B, B runs first). Cycles and ties
/// are broken by the tree's pre-order, then by path; deleted leaves (not in the new tree) go last.
pub fn order_active(
    active: &[Path],
    new_tree: &Map<String, Value>,
    new_graph: &IndexMap<String, Node>,
) -> Vec<Path> {
    const NOT_IN_TREE: usize = 1_000_000_000;
    let pre: HashMap<Path, usize> = tree::preorder_paths(new_tree)
        .into_iter()
        .enumerate()
        .map(|(i, p)| (p, i))
        .collect();
    let key = |p: &Path| pre.get(p).copied().unwrap_or(NOT_IN_TREE);
    let dep = tree::leaf_dependents(new_tree, new_graph, None);
    let active_set_: BTreeSet<&Path> = active.iter().collect();
    // edges: used -> user (used first)
    let mut indeg: HashMap<&Path, usize> = active.iter().map(|p| (p, 0)).collect();
    let mut users_of: HashMap<&Path, BTreeSet<&Path>> =
        active.iter().map(|p| (p, BTreeSet::new())).collect();
    for (used, users) in &dep {
        let Some(&used) = active_set_.get(used) else {
            continue;
        };
        for user in users {
            if let Some(&user) = active_set_.get(user) {
                if user != used {
                    users_of.entry(used).or_default().insert(user);
                }
            }
        }
    }
    for users in users_of.values() {
        for user in users {
            *indeg.entry(user).or_default() += 1;
        }
    }
    let mut order: Vec<Path> = Vec::new();
    let mut remaining: BTreeSet<&Path> = active_set_.clone();
    while !remaining.is_empty() {
        // `sorted(ready, key=pre)` is stable over the sorted `remaining`: the first ready path with the
        // smallest key; with none ready (a cycle), the first path with the smallest key.
        let ready = remaining
            .iter()
            .filter(|p| indeg.get(*p).copied().unwrap_or(0) == 0)
            .min_by_key(|p| key(p));
        let Some(&p) = ready.or_else(|| remaining.iter().min_by_key(|p| key(p))) else {
            break;
        };
        order.push(p.clone());
        remaining.remove(p);
        if let Some(users) = users_of.get(p) {
            for user in users {
                if remaining.contains(user) {
                    if let Some(d) = indeg.get_mut(user) {
                        *d = d.saturating_sub(1);
                    }
                }
            }
        }
    }
    order
}
