//! The incremental updater's top (`codewiki/src/be/updater/orchestrator.py`): steps 0 to 6 in order, one
//! record for everything.

use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::cluster_batch_cache::{clustering_cache_scope, delete_clustering_batch_cache};
use crate::docgen::cluster_modules::{
    cluster_modules, get_clustering_input_token_count, ClusterArgs,
};
use crate::docgen::config::{Config, MODULE_TREE_FILENAME};
use crate::docgen::doc_layout::{organize_docs, read_layout};
use crate::docgen::documentation_generator::DocumentationGenerator;
use crate::docgen::file_manager;
use crate::docgen::module_scope::get_module_token_count;
use crate::docgen::updater::change_report::{
    active_set, build_reports, fallback_ratios, order_active, LeafReport, ReportView, MODE_DELETE,
};
use crate::docgen::updater::graph_diff::diff_graphs;
use crate::docgen::updater::graph_store::load_graph;
use crate::docgen::updater::leaf_agent::LeafAgentRunner;
use crate::docgen::updater::options::UpdateOptions;
use crate::docgen::updater::ownership::close_ownership;
use crate::docgen::updater::pages::{self as P, OVERVIEW_STEM};
use crate::docgen::updater::record::{
    CallCost, UpdateRecord, OUTCOME_DETECTOR_FAILURE, OUTCOME_FULL_FALLBACK, OUTCOME_INCREMENTAL,
    OUTCOME_NO_CHANGE, TIME_FORMAT,
};
use crate::docgen::updater::reference_index::{
    build_reference_index, inverse, load_reference_index, save_reference_index,
};
use crate::docgen::updater::routing::RoutingAgent;
use crate::docgen::updater::stale_scan::StaleScanner;
use crate::docgen::updater::tree::{self as T, Path};
use crate::docgen::updater::tree_repair::{
    repair_tree, OrphanRouter, RepairResult, RoutingContext, RoutingDecision, RULE_AGENT,
};
use crate::llm::backend::LLMBackend;
use crate::py;
use crate::py::exceptions::{
    downcast, format_exc, AnyError, BuiltinError, OsError, OsErrorClass, PyException, Raised,
};
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.orchestrator");

/// One incremental step over an existing docs folder: steps 0 to 6 in order, one record for everything.
///
/// `doc_generator` is the normal `DocumentationGenerator`; its `generate_module_documentation` writes
/// whatever page is still missing after the leaf agents ran (step 6.1).
pub struct IncrementalUpdater<'g> {
    pub config: Config,
    pub backend: Rc<dyn LLMBackend>,
    pub doc_generator: &'g mut DocumentationGenerator,
    pub opts: UpdateOptions,
    pub docs_dir: String,
    pub layout: String,
    pub repo_name: String,
    pub whole_repo: bool,
    pub record: UpdateRecord,
    deleted_nodes: Vec<Path>,
}

impl<'g> IncrementalUpdater<'g> {
    /// Reads the layout of the docs and builds the updater. Never fails.
    ///
    /// Updated pages keep the layout the docs were made in. Python shares one config object with the doc
    /// generator and the backend; here each copy is given the layout.
    pub fn new(
        config: &mut Config,
        backend: Rc<dyn LLMBackend>,
        doc_generator: &'g mut DocumentationGenerator,
        opts: UpdateOptions,
    ) -> IncrementalUpdater<'g> {
        let docs_dir = py::path::abspath(&config.docs_dir);
        let layout = read_layout(&docs_dir).to_string();
        if config.layout != layout {
            LOGGER.info(&format!(
                "Docs use the {layout} layout; updating them in place"
            ));
            config.layout = layout.clone();
        }
        doc_generator.config.layout = layout.clone();
        backend.set_layout(&layout);
        let repo_name = py::path::basename(&py::path::normpath(&config.repo_path));
        let record = UpdateRecord::new(opts.to_dict());
        IncrementalUpdater {
            config: config.clone(),
            backend,
            doc_generator,
            opts,
            docs_dir,
            layout,
            repo_name,
            whole_repo: false,
            record,
            deleted_nodes: Vec::new(),
        }
    }

    /// Runs the step and returns a copy of `self.record`; saves the record on every way out.
    pub async fn run(
        &mut self,
        old_graph_path: Option<&str>,
        new_graph: &IndexMap<String, Node>,
        leaf_nodes: &[String],
        revision: &Map<String, Value>,
    ) -> Result<UpdateRecord, Raised> {
        self.record.revision = revision.clone();
        let t0 = py::datetime::time();
        // The `finally:` of the source: the guard saves the record when the future is dropped too.
        let mut guard = Finish {
            upd: self,
            t0,
            armed: true,
        };
        let result = guard
            .upd
            .run_steps(old_graph_path, new_graph, leaf_nodes)
            .await;
        guard.finish()?;
        result.map(|()| guard.upd.record.clone())
    }
}

/// The `finally:` of `IncrementalUpdater.run`: on the normal way out `finish` does the work; when the future
/// of `run` is dropped (an interrupt) the guard's `Drop` does it.
struct Finish<'u, 'g> {
    upd: &'u mut IncrementalUpdater<'g>,
    t0: f64,
    armed: bool,
}

impl Finish<'_, '_> {
    /// Sets `wall_seconds` and `finished_at` and saves the record. An OSError of the save is logged; any
    /// other error is returned (an exception raised in `finally` replaces the result).
    fn finish(&mut self) -> Result<(), AnyError> {
        self.armed = false;
        let upd = &mut *self.upd;
        upd.record.wall_seconds = Some(py::fmt::round_half_even(py::datetime::time() - self.t0, 2));
        upd.record.finished_at = Some(py::datetime::strftime(TIME_FORMAT));
        match upd.record.save(&upd.docs_dir) {
            Ok(_) => Ok(()),
            Err(e) if downcast::<OsError>(&e).is_some() => {
                LOGGER.error(&format!("Could not save update record: {e}"));
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

impl Drop for Finish<'_, '_> {
    fn drop(&mut self) {
        if self.armed {
            if let Err(e) = self.finish() {
                // Python would raise this in place of the interrupt; a drop can only log it.
                LOGGER.error(&format!("Could not save update record: {e}"));
            }
        }
    }
}

/// `_WholeRepoReport`: the report of the whole-repository leaf as the leaf agent must see it.
#[derive(Debug, Clone, Copy)]
pub struct WholeRepoReport<'r> {
    report: &'r LeafReport,
    page: &'r str,
}

impl<'r> WholeRepoReport<'r> {
    pub fn new(report: &'r LeafReport, page: &'r str) -> WholeRepoReport<'r> {
        WholeRepoReport { report, page }
    }
}

impl ReportView for WholeRepoReport<'_> {
    fn page(&self) -> &str {
        self.page
    }

    fn leaf_path(&self) -> &[String] {
        &[]
    }

    fn report(&self) -> &LeafReport {
        self.report
    }
}

/// Python's `type(v).__name__` of a JSON value.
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

/// `"/".join(path)`
fn joined(path: &[String]) -> String {
    path.join("/")
}

/// `f"{type(e).__name__}: {e}"`
fn class_and_text(e: &dyn PyException) -> String {
    format!("{}: {}", e.class_name(), e)
}

/// `_route_to_overview`: whole-repository mode sends every orphan to the single page, with no model call.
fn route_to_overview(orphans: &[String]) -> Vec<RoutingDecision> {
    orphans
        .iter()
        .map(|cid| RoutingDecision {
            detail: "whole-repository mode: single page".to_string(),
            ..RoutingDecision::new(cid, RULE_AGENT, Some(vec![OVERVIEW_STEM.to_string()]))
        })
        .collect()
}

/// Calls `f` with the router of this run: the overview router in whole-repository mode, the routing agent
/// (which writes its call into `record`) when there is one, else none.
fn with_router<T>(
    whole_repo: bool,
    agent: Option<&RoutingAgent>,
    record: &mut UpdateRecord,
    f: impl FnOnce(Option<OrphanRouter<'_>>) -> Result<T, Raised>,
) -> Result<T, Raised> {
    if whole_repo {
        let mut router =
            |orphans: &[String],
             _context: &RoutingContext<'_>|
             -> Result<Vec<RoutingDecision>, Raised> { Ok(route_to_overview(orphans)) };
        f(Some(&mut router))
    } else if let Some(agent) = agent {
        let mut router = |orphans: &[String],
                          context: &RoutingContext<'_>|
         -> Result<Vec<RoutingDecision>, Raised> {
            agent.call(orphans, context, record)
        };
        f(Some(&mut router))
    } else {
        f(None)
    }
}

/// `_write_roles`: page stem -> its roles in the leaf's write set (leaf, ancestor, dependent, referrer),
/// kept when the page exists (or is the leaf page of a report that is no delete) and is not the page of
/// another deleted node.
fn write_roles(
    report: &LeafReport,
    dep: &IndexMap<Path, BTreeSet<Path>>,
    inv: &IndexMap<String, BTreeSet<String>>,
    docs_dir: &str,
    deleted_nodes: &[Path],
) -> IndexMap<String, Vec<String>> {
    let stem = report.page().to_string();
    let not_delete = report.mode != MODE_DELETE;
    let mut roles: IndexMap<String, Vec<String>> = IndexMap::new();
    if not_delete {
        roles.insert(stem.clone(), vec!["leaf".to_string()]);
    }
    for anc in T::ancestors(&report.leaf_path) {
        if let Some(name) = anc.last() {
            roles
                .entry(name.clone())
                .or_default()
                .push("ancestor".to_string());
        }
    }
    if stem != OVERVIEW_STEM {
        roles
            .entry(OVERVIEW_STEM.to_string())
            .or_default()
            .push("ancestor".to_string());
    }
    if let Some(dependents) = dep.get(&report.leaf_path) {
        for d in dependents {
            if let Some(name) = d.last() {
                roles
                    .entry(name.clone())
                    .or_default()
                    .push("dependent".to_string());
            }
        }
    }
    if let Some(referrers) = inv.get(&stem) {
        for page in referrers {
            roles
                .entry(page.clone())
                .or_default()
                .push("referrer".to_string());
        }
    }
    let existing: HashSet<String> = P::list_pages(docs_dir).into_iter().collect();
    let doomed: HashSet<&String> = deleted_nodes
        .iter()
        .filter_map(|p| p.last())
        .filter(|name| **name != stem)
        .collect();
    roles
        .into_iter()
        .filter(|(p, _)| {
            (existing.contains(p) || (*p == stem && not_delete)) && !doomed.contains(p)
        })
        .collect()
}

/// The children of a tree node as an object (`info.get("children", {})`).
fn children_of(info: &Map<String, Value>) -> Option<&Map<String, Value>> {
    match info.get("children") {
        Some(Value::Object(children)) => Some(children),
        _ => None,
    }
}

/// The paths of every node under `info`'s children, `parent` as prefix.
fn child_paths(info: &Map<String, Value>, parent: &[String]) -> Vec<Path> {
    match children_of(info) {
        Some(children) => T::iter_nodes(children, parent)
            .into_iter()
            .map(|(p, _)| p)
            .collect(),
        None => Vec::new(),
    }
}

impl IncrementalUpdater<'_> {
    /// Step 0: the old graph and the module tree the previous build left behind. A tree that is empty
    /// turns on whole-repository mode (one virtual leaf). The tree is returned as read when it is a
    /// non-empty list or text (the caller fails on it after the step's arm, as Python fails later).
    fn load_state(
        &mut self,
        old_graph_path: Option<&str>,
    ) -> Result<(IndexMap<String, Node>, Value), AnyError> {
        let path = match old_graph_path {
            Some(p) if !p.is_empty() && py::env::absolute(&py::path::from_text(p)).exists() => p,
            _ => {
                return Err(OsError::with_message(
                    OsErrorClass::FileNotFoundError,
                    "previous dependency graph not found",
                )
                .into())
            }
        };
        let old_graph = load_graph(path)?;
        let tree_path = py::path::join(&self.docs_dir, &[MODULE_TREE_FILENAME]);
        let Some(tree) = file_manager::load_json(&tree_path)? else {
            return Err(OsError::with_message(
                OsErrorClass::FileNotFoundError,
                format!("{MODULE_TREE_FILENAME} missing in {}", self.docs_dir),
            )
            .into());
        };
        let is_empty = match &tree {
            Value::Object(m) => m.is_empty(),
            Value::Array(a) => a.is_empty(),
            Value::String(s) => s.is_empty(),
            other => {
                return Err(BuiltinError::TypeError(format!(
                    "object of type '{}' has no len()",
                    type_name(other)
                ))
                .into())
            }
        };
        if !is_empty {
            return Ok((old_graph, tree));
        }
        self.whole_repo = true;
        let mut ids: Vec<String> = old_graph.keys().cloned().collect();
        ids.sort();
        let tree = T::virtual_whole_repo_tree(OVERVIEW_STEM, &ids);
        self.record
            .detector_notes
            .push("whole-repository mode: one virtual leaf (overview)".to_string());
        Ok((old_graph, Value::Object(tree)))
    }

    /// `_nearest_page`: the best existing page for a dangling link to a removed page: none when a module
    /// of the new tree still has that name, else the removed module's nearest ancestor with a page, else
    /// the overview when it exists.
    fn nearest_page(&self, removed_stem: &str, new_tree: &Map<String, Value>) -> Option<String> {
        if T::iter_nodes(new_tree, &[])
            .iter()
            .any(|(p, _)| p.last().is_some_and(|s| s == removed_stem))
        {
            return None;
        }
        if let Some(Value::Array(deleted)) = self.record.repair.get("deleted_nodes") {
            for entry in deleted {
                let Some(names) = entry.as_array().filter(|a| !a.is_empty()) else {
                    continue;
                };
                if names.last().and_then(Value::as_str) != Some(removed_stem) {
                    continue;
                }
                for anc in names[..names.len() - 1].iter().rev() {
                    let name = py::fmt::str_value(anc);
                    if P::page_exists(&self.docs_dir, &name) {
                        return Some(name);
                    }
                }
            }
        }
        if P::page_exists(&self.docs_dir, OVERVIEW_STEM) {
            Some(OVERVIEW_STEM.to_string())
        } else {
            None
        }
    }
}

impl IncrementalUpdater<'_> {
    /// `_recluster`: re-clusters the parent subtree of every growth-flagged leaf, changing `tree` in place.
    /// Returns the unit paths whose pages must be written again and the page stems removed from disk.
    fn recluster(
        &mut self,
        tree: &mut Map<String, Value>,
        flagged: &[Path],
        new_graph: &IndexMap<String, Node>,
        tracked_new: &BTreeSet<String>,
    ) -> Result<(BTreeSet<Path>, BTreeSet<String>), Raised> {
        let mut reclustered: BTreeSet<Path> = BTreeSet::new();
        let mut removed_pages: BTreeSet<String> = BTreeSet::new();
        let parent_set: BTreeSet<Path> = flagged
            .iter()
            .filter(|p| p.len() > 1)
            .map(|p| p[..p.len() - 1].to_vec())
            .collect();
        let mut parents: Vec<Path> = parent_set.into_iter().collect();
        parents.sort_by_key(Vec::len);
        let mut done: Vec<Path> = Vec::new();
        let cluster_model: Option<String> =
            Some(self.config.cluster_model.clone()).filter(|m| !m.is_empty());
        for parent in &parents {
            if done.iter().any(|d| parent.starts_with(d)) {
                continue; // an ancestor was already re-clustered
            }
            let Some(info) = T::node_at(tree, parent) else {
                continue;
            };
            let comps: Vec<String> = T::components_of(info)
                .into_iter()
                .filter(|c| new_graph.contains_key(c) && tracked_new.contains(c))
                .collect();
            if comps.is_empty() {
                continue;
            }
            let old_units = child_paths(info, parent);
            let name = parent.last().cloned().unwrap_or_default();
            let target = joined(parent);
            let started = py::datetime::time();
            let mut err: Option<String> = None;
            if let Some(info) = T::node_at_mut(tree, parent) {
                info.insert("children".to_string(), Value::Object(Map::new()));
            }
            let backend = Rc::clone(&self.backend);
            let model = cluster_model.clone();
            let completer = move |prompt: &str| -> Result<Option<String>, Raised> {
                backend
                    .complete(prompt, model.as_deref(), None)
                    .map_err(Raised::from)
            };
            let outcome = cluster_modules(
                &comps,
                new_graph,
                &self.config,
                ClusterArgs {
                    current_module_tree: Some(&mut *tree),
                    current_module_name: Some(&name),
                    current_module_path: Some(parent),
                    completer: Some(&completer),
                    scope_files: None,
                },
            );
            match outcome {
                Ok(sub) => {
                    if sub.is_empty() {
                        if let Some(info) = T::node_at_mut(tree, parent) {
                            info.insert("children".to_string(), Value::Object(Map::new()));
                            info.insert(
                                "components".to_string(),
                                Value::Array(comps.iter().cloned().map(Value::from).collect()),
                            );
                        }
                    }
                }
                Err(raised) => {
                    let e = raised.exception()?;
                    let text = class_and_text(e.as_ref());
                    LOGGER.error(&format!("Re-clustering {target} failed: {e}"));
                    self.record
                        .errors
                        .push(format!("recluster {target}: {text}"));
                    err = Some(text);
                }
            }
            self.record.add_call(CallCost::new(
                "recluster",
                &target,
                py::datetime::time() - started,
                self.backend.last_usage(),
                err.clone(),
            ));
            if err.is_some() {
                continue;
            }
            done.push(parent.clone());
            for p in &old_units {
                let Some(stem) = p.last() else {
                    continue;
                };
                if P::remove_page(&self.docs_dir, stem)? {
                    removed_pages.insert(stem.clone());
                    self.record.pages_removed.push(stem.clone());
                }
            }
            if P::remove_page(&self.docs_dir, &name)? {
                removed_pages.insert(name.clone());
                self.record.pages_removed.push(name.clone());
            }
            let empty = Map::new();
            let new_info = T::node_at(tree, parent).unwrap_or(&empty);
            reclustered.extend(child_paths(new_info, parent));
            if T::is_leaf(new_info) {
                reclustered.insert(parent.clone());
            }
            self.record.reclustered.push(parent.clone());
        }
        Ok((reclustered, removed_pages))
    }
}

impl IncrementalUpdater<'_> {
    /// `_run`: steps 0 to 6. The outcome is written into the record.
    async fn run_steps(
        &mut self,
        old_graph_path: Option<&str>,
        new_graph: &IndexMap<String, Node>,
        leaf_nodes: &[String],
    ) -> Result<(), Raised> {
        // ---- Step 0: load what the previous build left behind
        let (old_graph, old_tree) = match self.load_state(old_graph_path) {
            Ok(state) => state,
            Err(e) => {
                // A detector failure is an outcome, not a crash.
                self.record.outcome = OUTCOME_DETECTOR_FAILURE.to_string();
                self.record.errors.push(format!(
                    "load previous state: {}",
                    class_and_text(e.as_ref())
                ));
                LOGGER.warning(&format!(
                    "Incremental update impossible ({e}); falling back to a full build"
                ));
                return Ok(());
            }
        };
        let old_tree = match old_tree {
            Value::Object(tree) => tree,
            other => {
                return Err(BuiltinError::AttributeError(format!(
                    "'{}' object has no attribute 'items'",
                    type_name(&other)
                ))
                .into())
            }
        };
        let whole_repo = self.whole_repo;

        let ref_index = match load_reference_index(&self.docs_dir)? {
            Some(index) => index,
            None => {
                let tree = if whole_repo { None } else { Some(&old_tree) };
                let index = build_reference_index(&self.docs_dir, &old_graph, tree)?;
                self.record.detector_notes.push(
                    "reference index rebuilt from pages (none saved by previous build)".to_string(),
                );
                index
            }
        };

        // ---- Step 1: diff
        let diff = diff_graphs(&old_graph, new_graph, Some(&self.opts));
        self.record.diff = diff.to_dict();
        if diff.is_empty() {
            self.record.outcome = OUTCOME_NO_CHANGE.to_string();
            LOGGER.info("No component-level change detected; documentation is up to date");
            return Ok(());
        }

        // ---- Step 2: repair
        let mut tracked_new: BTreeSet<String> = leaf_nodes.iter().cloned().collect();
        tracked_new.extend(
            T::tracked_ids(&old_tree)
                .into_iter()
                .filter(|c| new_graph.contains_key(c)),
        );
        let cluster_model: Option<String> =
            Some(self.config.cluster_model.clone()).filter(|m| !m.is_empty());
        // Whole-repository mode: orphans go to the virtual leaf with no model call and no new leaf
        // (each new leaf would map back onto the overview page and rewrite it once more in step 5).
        let agent = if self.opts.use_routing_agent && !whole_repo {
            Some(RoutingAgent::new(
                Rc::clone(&self.backend),
                &self.docs_dir,
                cluster_model.as_deref(),
            ))
        } else {
            None
        };
        let mut repair = with_router(whole_repo, agent.as_ref(), &mut self.record, |router| {
            repair_tree(
                &old_tree,
                &diff,
                new_graph,
                &tracked_new,
                &self.opts,
                router,
            )
        })?;
        let mut reclustered: BTreeSet<Path> = BTreeSet::new();
        let mut removed_pages: BTreeSet<String> = BTreeSet::new();
        if self.opts.use_growth_recluster && !repair.growth_flagged.is_empty() && !whole_repo {
            let flagged = repair.growth_flagged.clone();
            (reclustered, removed_pages) =
                self.recluster(&mut repair.tree, &flagged, new_graph, &tracked_new)?;
        }
        self.record.repair = repair.to_dict();
        self.deleted_nodes = repair.deleted_nodes.clone();

        // ---- Step 3a: effective owners for changed components no leaf tracks
        let mut adopted = IndexMap::new();
        if !whole_repo {
            adopted = with_router(whole_repo, agent.as_ref(), &mut self.record, |router| {
                close_ownership(
                    &diff,
                    &old_tree,
                    &repair.tree,
                    &old_graph,
                    new_graph,
                    &self.opts,
                    router,
                    Some(&repair),
                )
            })?;
            self.record.ownership = adopted
                .values()
                .map(|a| Value::Object(a.to_dict()))
                .collect();
        }

        // ---- Step 3: reports
        let mut reports = build_reports(
            &diff,
            &old_tree,
            &repair.tree,
            &old_graph,
            new_graph,
            Some(&ref_index),
            &repair,
            &self.opts,
            Some(&reclustered),
            Some(&adopted),
        );
        let active = active_set(&reports);
        let active_lookup: HashSet<&Path> = active.iter().collect();
        self.record.reports = reports
            .iter()
            .filter(|(p, _)| active_lookup.contains(p))
            .map(|(p, r)| (joined(p), Value::Object(r.to_dict())))
            .collect();

        // ---- Step 4: fallback check
        if !self.fallback_check(&reports, &repair, &reclustered, new_graph, leaf_nodes)? {
            return Ok(());
        }

        // Persist the repaired tree so the normal pipeline and the agents see it.
        if !whole_repo {
            let tree_path = py::path::join(&self.docs_dir, &[MODULE_TREE_FILENAME]);
            file_manager::save_json(&Value::Object(repair.tree.clone()), &tree_path)?;
            let scopes: Vec<String> = self
                .record
                .reclustered
                .iter()
                .map(|p| clustering_cache_scope(p))
                .collect();
            delete_clustering_batch_cache(&self.docs_dir, Some(&scopes));
        }

        // ---- Step 5: one leaf agent after the other
        let mut order = order_active(&active, &repair.tree, new_graph);
        if whole_repo && order.len() > 1 {
            // Every active unit is the same overview page: write it once.
            let overview_path: Path = vec![OVERVIEW_STEM.to_string()];
            let only = if reports.contains_key(&overview_path) {
                overview_path
            } else {
                order[0].clone()
            };
            order = vec![only];
            self.record.detector_notes.push(format!(
                "whole-repository mode: {} active units collapsed into one overview run",
                active.len()
            ));
        }
        let dep = T::leaf_dependents(&repair.tree, new_graph, None);
        let inv = inverse(&ref_index);
        let mut active_rows = Vec::with_capacity(order.len());
        for (i, path) in order.iter().enumerate() {
            let report = report_at(&reports, path)?;
            let mut row = Map::new();
            row.insert("leaf".to_string(), Value::from(joined(path)));
            row.insert("page".to_string(), Value::from(report.page()));
            row.insert("mode".to_string(), Value::from(report.mode.clone()));
            row.insert("order".to_string(), Value::from(i));
            active_rows.push(Value::Object(row));
        }
        self.record.active = active_rows;
        let graph = Arc::new(new_graph.clone());
        {
            let runner = LeafAgentRunner::new(
                &self.config,
                Rc::clone(&self.backend),
                &self.docs_dir,
                Arc::clone(&graph),
                &repair.tree,
                &diff,
                &self.opts,
            );
            for path in &order {
                let roles = write_roles(
                    report_at(&reports, path)?,
                    &dep,
                    &inv,
                    &self.docs_dir,
                    &self.deleted_nodes,
                );
                let component_ids: Vec<String> = if whole_repo {
                    leaf_nodes
                        .iter()
                        .filter(|c| new_graph.contains_key(*c))
                        .cloned()
                        .collect()
                } else {
                    T::node_at(&repair.tree, path)
                        .map(T::components_of)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|c| new_graph.contains_key(c))
                        .collect()
                };
                if let Some(report) = reports.get_mut(path) {
                    report.leaf_path = path.clone();
                }
                let report = report_at(&reports, path)?;
                let mut roles_sorted: Vec<String> = roles.keys().cloned().collect();
                roles_sorted.sort();
                LOGGER.info(&format!(
                    "Updating leaf {} (mode={}, write set={})",
                    joined(path),
                    report.mode,
                    py::fmt::repr_str_list(&roles_sorted)
                ));
                let outcome = if whole_repo {
                    // The virtual leaf is the overview page with an empty module path.
                    let view = WholeRepoReport::new(report, OVERVIEW_STEM);
                    runner
                        .run(&view, &roles, &component_ids, &mut self.record)
                        .await
                } else {
                    runner
                        .run(report, &roles, &component_ids, &mut self.record)
                        .await
                };
                if let Err(raised) = outcome {
                    // One failed leaf must not stop the update.
                    let e = raised.exception()?;
                    self.record.errors.push(format!(
                        "leaf {}: {}",
                        joined(path),
                        class_and_text(e.as_ref())
                    ));
                    LOGGER.error(&format!(
                        "Leaf {} failed: {}\n{}",
                        joined(path),
                        e,
                        format_exc(e.as_ref())
                    ));
                }
            }
        }

        // ---- Step 6.1: write every page still missing (new parents, re-clustered subtrees, the root)
        let before = P::page_hashes(&self.docs_dir);
        let started = py::datetime::time();
        let mut err: Option<String> = None;
        if let Err(raised) = self
            .doc_generator
            .generate_module_documentation(new_graph, leaf_nodes)
            .await
        {
            let e = raised.exception()?;
            let text = class_and_text(e.as_ref());
            self.record.errors.push(format!("missing pages: {text}"));
            LOGGER.error(&format!("Generating missing pages failed: {e}"));
            err = Some(text);
        }
        let created: Vec<String> = P::changed_pages(&before, &P::page_hashes(&self.docs_dir))
            .into_iter()
            .collect();
        let target = if created.is_empty() {
            "-".to_string()
        } else {
            created.join(",")
        };
        self.record.add_call(CallCost::new(
            "missing_pages",
            &target,
            py::datetime::time() - started,
            None,
            err,
        ));
        self.record.pages_written.extend(created);

        // ---- Step 6.2: stale-name scan over the pages not written this round
        let mut removed_all: BTreeSet<String> = self.record.pages_removed.iter().cloned().collect();
        removed_all.extend(removed_pages);
        if self.opts.use_stale_scan {
            let replacements: IndexMap<String, Option<String>> = removed_all
                .iter()
                .map(|stem| (stem.clone(), self.nearest_page(stem, &repair.tree)))
                .collect();
            let skip: BTreeSet<String> = self.record.pages_written.iter().cloned().collect();
            let scanner = StaleScanner::new(
                &self.config,
                Rc::clone(&self.backend),
                &self.docs_dir,
                Arc::clone(&graph),
                &repair.tree,
            );
            let scan = scanner
                .run(
                    &diff,
                    &old_graph,
                    &skip,
                    &removed_all,
                    &replacements,
                    &mut self.record,
                )
                .await?;
            self.record.stale_scan = scan;
        }

        // ---- Step 6.3: move misplaced pages, fix links, rebuild the reference index
        if !whole_repo {
            organize_docs(&self.docs_dir, Some(&self.layout), None)?;
        }
        let tree = if whole_repo { None } else { Some(&repair.tree) };
        let new_index = build_reference_index(&self.docs_dir, new_graph, tree)?;
        save_reference_index(&new_index, &self.docs_dir)?;
        self.record.outcome = OUTCOME_INCREMENTAL.to_string();
        Ok(())
    }

    /// Step 4: the fallback ratios into `record.fallback`. Ok(false) when the fallback fired (the outcome
    /// is then `full_fallback`), Ok(true) when the update goes on.
    fn fallback_check(
        &mut self,
        reports: &IndexMap<Path, LeafReport>,
        repair: &RepairResult,
        reclustered: &BTreeSet<Path>,
        new_graph: &IndexMap<String, Node>,
        leaf_nodes: &[String],
    ) -> Result<bool, Raised> {
        let tau_full = self.opts.tau_full;
        let tau_tree = self.opts.tau_tree;
        let mut ratios = fallback_ratios(reports, &repair.tree, repair, Some(reclustered));
        let r_leaf = ratios.get("r_leaf").and_then(Value::as_f64).unwrap_or(0.0);
        let r_tree = ratios.get("r_tree").and_then(Value::as_f64).unwrap_or(0.0);
        ratios.insert("tau_full".to_string(), Value::from(tau_full));
        ratios.insert("tau_tree".to_string(), Value::from(tau_tree));
        let mut fired = r_leaf >= tau_full || r_tree >= tau_tree;
        ratios.insert("fired".to_string(), Value::from(fired));
        if self.whole_repo {
            // One virtual leaf: any change is 100% active, so r_leaf says nothing. What matters is whether
            // the current scope still fits one page under the threshold a fresh build uses to skip
            // clustering.
            let scope: Vec<String> = leaf_nodes
                .iter()
                .filter(|c| new_graph.contains_key(*c))
                .cloned()
                .collect();
            let tokens = get_module_token_count(new_graph, None)?;
            let leaf_tokens = get_clustering_input_token_count(&scope, new_graph)?;
            let threshold = self.config.max_token_per_module;
            ratios.insert("clustering_tokens".to_string(), Value::from(tokens));
            ratios.insert("leaf_tokens".to_string(), Value::from(leaf_tokens));
            ratios.insert("tau_cluster".to_string(), Value::from(threshold));
            let fits = i128::try_from(tokens).unwrap_or(i128::MAX) <= i128::from(threshold);
            if fits {
                fired = false;
                ratios.insert("fired".to_string(), Value::from(false));
                ratios.insert(
                    "note".to_string(),
                    Value::from("whole-repository mode: scope still fits one page; fallback rule not applied"),
                );
                LOGGER.info(&format!(
                    "Whole-repository mode: current scope is {tokens} clustering tokens (threshold {threshold}, \
                     {} leaf nodes); updating the single page in place",
                    scope.len()
                ));
            } else {
                fired = true;
                let note = "whole-repository baseline but current scope exceeds the clustering threshold; \
                            a fresh build would cluster, so fall back to a full build";
                ratios.insert("fired".to_string(), Value::from(true));
                ratios.insert("note".to_string(), Value::from(note));
                self.record.detector_notes.push(note.to_string());
                LOGGER.warning(&format!(
                    "Whole-repository baseline cannot be updated in place: current scope is {tokens} clustering \
                     tokens (threshold {threshold}, {} leaf nodes); falling back to a full build",
                    scope.len()
                ));
            }
        }
        self.record.fallback = ratios;
        if fired {
            self.record.outcome = OUTCOME_FULL_FALLBACK.to_string();
            LOGGER.warning(&format!(
                "Fallback to full build: r_leaf={r_leaf:.2} (tau {tau_full:.2}), r_tree={r_tree:.2} (tau {tau_tree:.2})"
            ));
            return Ok(false);
        }
        Ok(true)
    }
}

/// `reports[path]`: KeyError when the path has no report.
fn report_at<'r>(
    reports: &'r IndexMap<Path, LeafReport>,
    path: &[String],
) -> Result<&'r LeafReport, BuiltinError> {
    reports
        .get(path)
        .ok_or_else(|| BuiltinError::KeyError(T::path_repr(path)))
}
