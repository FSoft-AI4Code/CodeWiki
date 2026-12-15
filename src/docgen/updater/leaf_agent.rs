//! Step 5: one editing agent per active unit, limited to a write set
//! (source `codewiki/src/be/updater/leaf_agent.py`).

use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::config::Config;
use crate::docgen::doc_layout;
use crate::docgen::updater::change_report::{
    LeafReport, ReportView, MODE_CREATE, MODE_DELETE, MODE_EDIT,
};
use crate::docgen::updater::graph_diff::GraphDiff;
use crate::docgen::updater::options::UpdateOptions;
use crate::docgen::updater::pages;
use crate::docgen::updater::prompts::{
    format_update_system_prompt, format_update_user_prompt, UpdateUserPrompt,
};
use crate::docgen::updater::record::{CallCost, PageVerdict, UpdateRecord};
use crate::docgen::updater::verdicts::{parse_verdicts, Verdict};
use crate::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree};
use crate::llm::backend::LLMBackend;
use crate::py;
use crate::py::exceptions::{AnyError, Raised};
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.leaf_agent");

/// The verdicts an editing agent may give.
const VALID_VERDICTS: [&str; 3] = ["no-op", "patch", "rewrite"];

/// Python keeps the record from the constructor on; here `run` borrows it.
pub struct LeafAgentRunner<'a> {
    pub config: &'a Config,
    pub backend: Rc<dyn LLMBackend>,
    pub docs_dir: String,
    /// The new graph: handed to every agent run as it is.
    pub graph: Arc<IndexMap<String, Node>>,
    /// The repaired tree.
    pub tree: &'a Map<String, Value>,
    pub diff: &'a GraphDiff,
    pub opts: &'a UpdateOptions,
    /// `config.get_prompt_addition()`.
    pub custom_instructions: String,
}

impl<'a> LeafAgentRunner<'a> {
    pub fn new(
        config: &'a Config,
        backend: Rc<dyn LLMBackend>,
        docs_dir: &str,
        graph: Arc<IndexMap<String, Node>>,
        tree: &'a Map<String, Value>,
        diff: &'a GraphDiff,
        opts: &'a UpdateOptions,
    ) -> LeafAgentRunner<'a> {
        LeafAgentRunner {
            config,
            backend,
            docs_dir: docs_dir.to_string(),
            graph,
            tree,
            diff,
            opts,
            custom_instructions: config.get_prompt_addition(),
        }
    }

    // ------------------------------------------------------------------ utils

    fn deps(
        &self,
        leaf_name: &str,
        module_path: &[String],
        allowed: HashSet<String>,
    ) -> CodeWikiDeps {
        CodeWikiDeps {
            absolute_docs_path: self.docs_dir.clone(),
            absolute_repo_path: py::path::abspath(&self.config.repo_path),
            registry: Map::new(),
            components: Arc::clone(&self.graph),
            path_to_current_module: module_path.to_vec(),
            current_module_name: leaf_name.to_string(),
            module_tree: ModuleTree::new(self.tree.clone()),
            max_depth: self.config.max_depth,
            current_depth: 1,
            config: self.config.clone(),
            custom_instructions: Some(self.custom_instructions.clone()),
            allowed_write_paths: Some(allowed),
            scope_component_ids: None,
        }
    }

    /// Docs-relative path of every page in the write set and the tree.
    fn page_paths(&self, roles: &IndexMap<String, Vec<String>>) -> IndexMap<String, String> {
        let mut paths = doc_layout::doc_relpaths(
            Some(self.tree),
            Some(doc_layout::read_layout(&self.docs_dir)),
        );
        paths.extend(doc_layout::list_doc_files(&self.docs_dir, None));
        for stem in roles.keys() {
            paths.insert(stem.clone(), pages::page_rel(&self.docs_dir, stem));
        }
        paths
    }

    fn remove_page(
        &self,
        stem: &str,
        by_leaf: &str,
        reason: &str,
        record: &mut UpdateRecord,
    ) -> Result<(), AnyError> {
        if pages::remove_page(&self.docs_dir, stem)? {
            record.pages_removed.push(stem.to_string());
            record.add_verdict(PageVerdict::new(
                stem,
                "delete",
                reason,
                by_leaf,
                Some(true),
            ));
        }
        Ok(())
    }

    /// Delete the page (if any) and let the normal module agent write it anew.
    async fn regenerate_leaf(
        &self,
        leaf_name: &str,
        module_path: &[String],
        component_ids: &[String],
        why: &str,
        record: &mut UpdateRecord,
    ) -> Result<(), Raised> {
        let existed = pages::remove_page(&self.docs_dir, leaf_name)?;
        let started = py::datetime::time();
        let mut err = None;
        let result = self
            .backend
            .run_module_agent(
                leaf_name,
                Arc::clone(&self.graph),
                component_ids.to_vec(),
                module_path.to_vec(),
                &self.docs_dir,
            )
            .await;
        if let Err(e) = result {
            // recorded, the run continues
            err = Some(format!("{}: {}", e.class_name(), e));
            LOGGER.error(&format!("Regenerating {leaf_name} failed: {e}"));
        }
        let kind = if existed { "rewrite" } else { "create" };
        record.add_call(CallCost::new(
            kind,
            leaf_name,
            py::datetime::time() - started,
            self.backend.last_usage(),
            err,
        ));
        let written = pages::page_exists(&self.docs_dir, leaf_name);
        record.add_verdict(PageVerdict::new(
            leaf_name,
            kind,
            why,
            leaf_name,
            Some(written),
        ));
        if written {
            record.pages_written.push(leaf_name.to_string());
        }
        Ok(())
    }

    /// Run the update agent over `roles` (page -> roles). Returns verdicts.
    #[allow(clippy::too_many_arguments)]
    async fn run_editing_agent(
        &self,
        leaf_name: &str,
        module_path: &[String],
        mode: &str,
        roles: &IndexMap<String, Vec<String>>,
        report: &LeafReport,
        component_ids: &[String],
        record: &mut UpdateRecord,
    ) -> Result<IndexMap<String, Verdict>, Raised> {
        const KIND: &str = "leaf_agent";
        if roles.is_empty() {
            return Ok(IndexMap::new());
        }
        let allowed: HashSet<String> = roles
            .keys()
            .map(|stem| pages::page_path(&self.docs_dir, stem))
            .collect();
        let deps = self.deps(leaf_name, module_path, allowed);
        let system_prompt = format_update_system_prompt(leaf_name, Some(&self.custom_instructions));
        let leaf_page_text = if roles.contains_key(leaf_name) {
            pages::read_page(&self.docs_dir, leaf_name)?
        } else {
            None
        };
        let page_paths = self.page_paths(roles);
        let user_prompt = format_update_user_prompt(&UpdateUserPrompt {
            leaf_name,
            mode,
            roles,
            report,
            diff: self.diff,
            tree: self.tree,
            component_ids,
            graph: &self.graph,
            leaf_page_text: leaf_page_text.as_deref(),
            page_paths: Some(&page_paths),
        })?;
        let before = pages::page_hashes(&self.docs_dir);
        let started = py::datetime::time();
        let mut err = None;
        let mut text = String::new();
        let mut usage = None;
        match self
            .backend
            .run_update_agent(&system_prompt, &user_prompt, deps)
            .await
        {
            Ok(reply) => {
                text = reply.text;
                usage = reply.usage;
            }
            Err(e) => {
                // recorded, the run continues
                err = Some(format!("{}: {}", e.class_name(), e));
                LOGGER.error(&format!("Update agent for {leaf_name} failed: {e}"));
            }
        }
        let seconds = py::datetime::time() - started;
        record.add_call(CallCost::new(KIND, leaf_name, seconds, usage, err));
        let after = pages::page_hashes(&self.docs_dir);
        let changed = pages::changed_pages(&before, &after);
        let (mut verdicts, notes) = parse_verdicts(&text);
        if !notes.is_empty() {
            record.detector_notes.push(format!(
                "[{leaf_name}] agent notes: {}",
                py::text::slice(&notes, None, Some(500))
            ));
        }
        for stem in roles.keys() {
            let on_disk = changed.contains(stem);
            let (verdict, reason) = match verdicts.get(stem) {
                None => {
                    let verdict = if on_disk { "patch" } else { "no-op" };
                    let reason = format!(
                        "no verdict returned by agent{}",
                        if on_disk {
                            " (page changed on disk)"
                        } else {
                            ""
                        }
                    );
                    (verdict.to_string(), reason)
                }
                Some(v) => {
                    let mut verdict = v.verdict.clone();
                    let mut reason = v.reason.clone();
                    if !VALID_VERDICTS.contains(&verdict.as_str()) {
                        verdict = if on_disk { "patch" } else { "no-op" }.to_string();
                    }
                    if verdict == "no-op" && on_disk {
                        verdict = "patch".to_string();
                        reason = py::text::strip(&format!("{reason} [page changed on disk]"))
                            .to_string();
                    }
                    if verdict == "patch" && !on_disk {
                        reason =
                            py::text::strip(&format!("{reason} [no change on disk]")).to_string();
                    }
                    (verdict, reason)
                }
            };
            record.add_verdict(PageVerdict::new(
                stem,
                &verdict,
                &reason,
                leaf_name,
                Some(on_disk),
            ));
            if on_disk {
                record.pages_written.push(stem.clone());
            }
            verdicts.insert(stem.clone(), Verdict { verdict, reason });
        }
        let role_stems: BTreeSet<String> = roles.keys().cloned().collect();
        for stem in changed.difference(&role_stems) {
            let mut violation = Map::new();
            violation.insert("leaf".into(), Value::String(leaf_name.to_string()));
            violation.insert("page".into(), Value::String(stem.clone()));
            violation.insert(
                "note".into(),
                Value::String("changed outside the write set".into()),
            );
            record.write_set_violations.push(Value::Object(violation));
            LOGGER.error(&format!(
                "Write-set violation: {stem} changed while updating {leaf_name}"
            ));
        }
        Ok(verdicts)
    }

    // ------------------------------------------------------------------- main

    /// `write_roles`: page stem -> roles ("leaf", "ancestor", "dependent", "referrer"), only pages that
    /// exist (plus the leaf page itself). By mode: delete removes the page; create, a missing page and
    /// `!opts.agent_may_patch_leaf` let the module agent write it anew (`backend.run_module_agent`); edit
    /// runs the update agent (`backend.run_update_agent`) over the write set and rewrites when its verdict
    /// says so. Related pages are patched by the update agent (`opts.agent_patches_related`), or else
    /// ancestors are deleted (rung 1). Writes into the record: write_sets, calls, verdicts, pages_written,
    /// pages_removed, detector_notes, write_set_violations. A failed agent call is recorded and the run
    /// goes on. Err: a page delete's OSError, a page that is not UTF-8.
    pub async fn run(
        &self,
        report: &dyn ReportView,
        write_roles: &IndexMap<String, Vec<String>>,
        component_ids: &[String],
        record: &mut UpdateRecord,
    ) -> Result<(), Raised> {
        let leaf_name = report.page().to_string();
        let module_path = report.leaf_path().to_vec();
        let leaf_report = report.report();
        let related: IndexMap<String, Vec<String>> = write_roles
            .iter()
            .filter(|(p, _)| **p != leaf_name)
            .map(|(p, r)| (p.clone(), r.clone()))
            .collect();
        let mut write_set: Vec<String> = write_roles.keys().cloned().collect();
        write_set.sort();
        record.write_sets.insert(leaf_name.clone(), write_set);

        // The three branches that let the module agent (or nobody) write the leaf page: then the related
        // pages are patched in `related_mode`, or rung 1 invalidates the ancestors.
        let related_mode = if leaf_report.mode == MODE_DELETE {
            self.remove_page(
                &leaf_name,
                &leaf_name,
                "module removed from the tree",
                record,
            )?;
            MODE_DELETE
        } else if leaf_report.mode == MODE_CREATE || !pages::page_exists(&self.docs_dir, &leaf_name)
        {
            self.regenerate_leaf(
                &leaf_name,
                &module_path,
                component_ids,
                "new module page",
                record,
            )
            .await?;
            MODE_CREATE
        } else if !self.opts.agent_may_patch_leaf {
            self.regenerate_leaf(
                &leaf_name,
                &module_path,
                component_ids,
                "rewrite_always (ablation rung)",
                record,
            )
            .await?;
            "related_only"
        } else {
            // edit mode
            let mut roles: IndexMap<String, Vec<String>> = IndexMap::new();
            roles.insert(leaf_name.clone(), vec!["leaf".to_string()]);
            roles.extend(related);
            let verdicts = self
                .run_editing_agent(
                    &leaf_name,
                    &module_path,
                    MODE_EDIT,
                    &roles,
                    leaf_report,
                    component_ids,
                    record,
                )
                .await?;
            if let Some(own) = verdicts.get(&leaf_name) {
                if own.verdict == "rewrite" {
                    self.regenerate_leaf(
                        &leaf_name,
                        &module_path,
                        component_ids,
                        &own.reason,
                        record,
                    )
                    .await?;
                }
            }
            return Ok(());
        };

        if !related.is_empty() && self.opts.agent_patches_related {
            self.run_editing_agent(
                &leaf_name,
                &module_path,
                related_mode,
                &related,
                leaf_report,
                component_ids,
                record,
            )
            .await?;
        } else if !related.is_empty() {
            self.legacy_invalidate(&related, &leaf_name, record)?;
        }
        Ok(())
    }

    /// Rung 1 behaviour: ancestors are deleted and regenerated later; other related pages are left alone.
    fn legacy_invalidate(
        &self,
        related: &IndexMap<String, Vec<String>>,
        by_leaf: &str,
        record: &mut UpdateRecord,
    ) -> Result<(), AnyError> {
        for (stem, roles) in related {
            if roles.iter().any(|r| r == "ancestor") {
                self.remove_page(stem, by_leaf, "ancestor invalidated (rung 1)", record)?;
            }
        }
        Ok(())
    }
}
