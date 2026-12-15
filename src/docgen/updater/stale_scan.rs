//! Step 6.2: pages not written this round are searched for old ids, old names and dead links
//! (source `codewiki/src/be/updater/stale_scan.py`).

use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::config::Config;
use crate::docgen::updater::graph_diff::GraphDiff;
use crate::docgen::updater::pages;
use crate::docgen::updater::prompts::{format_stale_fix_system_prompt, format_stale_prompt};
use crate::docgen::updater::record::{CallCost, PageVerdict, UpdateRecord};
use crate::docgen::updater::reference_index::unique_names_of;
use crate::docgen::updater::verdicts::parse_verdicts;
use crate::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree};
use crate::llm::backend::LLMBackend;
use crate::py;
use crate::py::exceptions::Raised;
use crate::py::logging::Logger;
use crate::py::re::{Pattern, NONE};

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.stale_scan");

/// `_LINK_RE`: a Markdown link to a `.md` page (an anchor after it is allowed).
static LINK_RE: LazyLock<Pattern> =
    LazyLock::new(|| py::re::pattern(r"\]\(\s*<?([^)\s>#]+\.md)(?:#[^)]*)?>?\s*\)", NONE));

/// One stale item: the keys in the source's order.
fn item(kind: &str, fields: &[(&str, Value)]) -> Map<String, Value> {
    let mut it = Map::new();
    it.insert("kind".into(), Value::String(kind.to_string()));
    for (k, v) in fields {
        it.insert((*k).to_string(), v.clone());
    }
    it
}

fn text_value(s: &str) -> Value {
    Value::String(s.to_string())
}

/// `re.search(rf"`{re.escape(name)}`", text)`: the name in backticks.
fn mentions_in_backticks(text: &str, name: &str) -> bool {
    text.contains(&format!("`{name}`"))
}

/// The stale things of one page text, without doubles (by kind and old), in this order: renames, deletions,
/// links. `{"kind": "renamed", "old", "new"}`, `{"kind": "deleted", "old"}`,
/// `{"kind": "deleted_page", "old", "replacement"}` (`null` when there is none).
pub fn find_stale_items(
    text: &str,
    diff: &GraphDiff,
    old_graph: &IndexMap<String, Node>,
    existing_pages: &BTreeSet<String>,
    removed_pages: &BTreeSet<String>,
    page_replacements: &IndexMap<String, Option<String>>,
) -> Vec<Map<String, Value>> {
    let mut items: Vec<Map<String, Value>> = Vec::new();
    let gone: BTreeSet<String> = diff
        .deleted
        .iter()
        .chain(diff.renamed.keys())
        .cloned()
        .collect();
    let unique_gone = unique_names_of(old_graph, &gone);
    for (old_id, new_id) in &diff.renamed {
        if text.contains(old_id.as_str()) {
            items.push(item(
                "renamed",
                &[("old", text_value(old_id)), ("new", text_value(new_id))],
            ));
        } else {
            let old_name = old_graph.get(old_id).map(|n| n.name.as_str()).unwrap_or("");
            let new_name = new_id
                .split_once("::")
                .map_or(new_id.as_str(), |(_, rest)| rest);
            if !old_name.is_empty()
                && unique_gone.contains(old_name)
                && old_name != new_name
                && mentions_in_backticks(text, old_name)
            {
                items.push(item(
                    "renamed",
                    &[("old", text_value(old_name)), ("new", text_value(new_name))],
                ));
            }
        }
    }
    for cid in &diff.deleted {
        if text.contains(cid.as_str()) {
            items.push(item("deleted", &[("old", text_value(cid))]));
        } else {
            let name = old_graph.get(cid).map(|n| n.name.as_str()).unwrap_or("");
            if !name.is_empty() && unique_gone.contains(name) && mentions_in_backticks(text, name) {
                items.push(item("deleted", &[("old", text_value(name))]));
            }
        }
    }
    for m in LINK_RE.finditer(text) {
        let target = m.group(1).unwrap_or("");
        let stem = py::path::splitext(&py::path::basename(target)).0;
        if removed_pages.contains(&stem)
            || (!existing_pages.contains(&stem) && !target.contains('/'))
        {
            let replacement = page_replacements
                .get(&stem)
                .cloned()
                .flatten()
                .map_or(Value::Null, Value::String);
            items.push(item(
                "deleted_page",
                &[("old", text_value(&stem)), ("replacement", replacement)],
            ));
        }
    }
    // dedupe
    let mut seen: HashSet<(String, String)> = HashSet::new();
    items
        .into_iter()
        .filter(|it| {
            let key = (
                it.get("kind").map(py::fmt::str_value).unwrap_or_default(),
                it.get("old").map(py::fmt::str_value).unwrap_or_default(),
            );
            seen.insert(key)
        })
        .collect()
}

/// Python keeps the record from the constructor on; here `run` borrows it.
pub struct StaleScanner<'a> {
    pub config: &'a Config,
    pub backend: Rc<dyn LLMBackend>,
    pub docs_dir: String,
    pub graph: Arc<IndexMap<String, Node>>,
    pub tree: &'a Map<String, Value>,
}

impl<'a> StaleScanner<'a> {
    pub fn new(
        config: &'a Config,
        backend: Rc<dyn LLMBackend>,
        docs_dir: &str,
        graph: Arc<IndexMap<String, Node>>,
        tree: &'a Map<String, Value>,
    ) -> StaleScanner<'a> {
        StaleScanner {
            config,
            backend,
            docs_dir: docs_dir.to_string(),
            graph,
            tree,
        }
    }

    /// Scans every page but `skip_pages`, in sorted order, and runs one update agent ("stale_fix") per
    /// page with hits. Returns `{"scanned": n, "pages_with_hits": {stem: [items]}, "fixed": [stems]}`.
    /// Logs `Stale scan: N pages scanned, M with hits`. Err: a page that is not UTF-8.
    pub async fn run(
        &self,
        diff: &GraphDiff,
        old_graph: &IndexMap<String, Node>,
        skip_pages: &BTreeSet<String>,
        removed_pages: &BTreeSet<String>,
        page_replacements: &IndexMap<String, Option<String>>,
        record: &mut UpdateRecord,
    ) -> Result<Map<String, Value>, Raised> {
        let existing: BTreeSet<String> = pages::list_pages(&self.docs_dir).into_iter().collect();
        let mut scanned: u64 = 0;
        let mut hits: Map<String, Value> = Map::new();
        let mut fixed: Vec<Value> = Vec::new();
        for stem in existing.difference(skip_pages) {
            let text = pages::read_page(&self.docs_dir, stem)?.unwrap_or_default();
            scanned += 1;
            let items = find_stale_items(
                &text,
                diff,
                old_graph,
                &existing,
                removed_pages,
                page_replacements,
            );
            if items.is_empty() {
                continue;
            }
            hits.insert(
                stem.clone(),
                Value::Array(items.iter().cloned().map(Value::Object).collect()),
            );
            self.fix(stem, &items, record).await;
            fixed.push(Value::String(stem.clone()));
        }
        LOGGER.info(&format!(
            "Stale scan: {scanned} pages scanned, {} with hits",
            hits.len()
        ));
        let mut summary = Map::new();
        summary.insert("scanned".into(), Value::from(scanned));
        summary.insert("pages_with_hits".into(), Value::Object(hits));
        summary.insert("fixed".into(), Value::Array(fixed));
        Ok(summary)
    }

    async fn fix(&self, stem: &str, items: &[Map<String, Value>], record: &mut UpdateRecord) {
        let allowed: HashSet<String> =
            std::iter::once(pages::page_path(&self.docs_dir, stem)).collect();
        let deps = CodeWikiDeps {
            absolute_docs_path: self.docs_dir.clone(),
            absolute_repo_path: py::path::abspath(&self.config.repo_path),
            registry: Map::new(),
            components: Arc::clone(&self.graph),
            path_to_current_module: Vec::new(),
            current_module_name: stem.to_string(),
            module_tree: ModuleTree::new(self.tree.clone()),
            max_depth: self.config.max_depth,
            current_depth: 1,
            config: self.config.clone(),
            custom_instructions: Some(self.config.get_prompt_addition()),
            allowed_write_paths: Some(allowed),
            scope_component_ids: None,
        };
        let before = pages::page_hashes(&self.docs_dir);
        let started = py::datetime::time();
        let mut err = None;
        let mut text = String::new();
        let mut usage = None;
        let system_prompt = format_stale_fix_system_prompt(deps.custom_instructions.as_deref());
        let user_prompt =
            format_stale_prompt(stem, items, Some(&pages::page_rel(&self.docs_dir, stem)));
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
                // recorded; page stays as is
                err = Some(format!("{}: {}", e.class_name(), e));
                LOGGER.error(&format!("Stale fix for {stem} failed: {e}"));
            }
        }
        record.add_call(CallCost::new(
            "stale_fix",
            stem,
            py::datetime::time() - started,
            usage,
            err,
        ));
        let changed =
            pages::changed_pages(&before, &pages::page_hashes(&self.docs_dir)).contains(stem);
        let (verdicts, _) = parse_verdicts(&text);
        let v = verdicts.get(stem);
        let verdict = if changed {
            "patch".to_string()
        } else {
            v.map_or_else(|| "no-op".to_string(), |v| v.verdict.clone())
        };
        let reason = v.map_or_else(|| "stale-name scan".to_string(), |v| v.reason.clone());
        record.add_verdict(PageVerdict::new(
            stem,
            &verdict,
            &reason,
            "stale_scan",
            Some(changed),
        ));
        if changed {
            record.pages_written.push(stem.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, name: &str) -> Node {
        let file = id.split("::").next().unwrap_or("").to_string();
        Node {
            id: id.to_string(),
            name: name.to_string(),
            component_type: "function".to_string(),
            file_path: format!("/r/{file}"),
            relative_path: file,
            depends_on: BTreeSet::new(),
            source_code: None,
            start_line: 0,
            end_line: 0,
            has_docstring: false,
            docstring: String::new(),
            parameters: None,
            node_type: None,
            base_classes: None,
            class_name: None,
            display_name: None,
            component_id: None,
            language: None,
            qualified_name: None,
            artifact_class: None,
        }
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_find_stale_items_renames_deletions_links_deduped() {
        let graph: IndexMap<String, Node> = [
            ("a.py::OldThing", "OldThing"),
            ("b.py::FooHelper", "FooHelper"),
            ("c.py::Gone", "Gone"),
            ("d.py::Vanished", "Vanished"),
            ("e.py::Vanished", "Vanished"),
            ("f.py::Removed", "Removed"),
            ("g.py::Short", "abc"),
        ]
        .iter()
        .map(|(id, name)| (id.to_string(), node(id, name)))
        .collect();
        let mut diff = GraphDiff::default();
        for (old, new) in [
            ("a.py::OldThing", "a.py::NewThing"),
            ("b.py::FooHelper", "b.py::BarHelper"),
            ("g.py::Short", "g.py::x"),
        ] {
            diff.renamed.insert(old.to_string(), new.to_string());
        }
        diff.deleted = set(&["c.py::Gone", "d.py::Vanished", "f.py::Removed"]);
        let text = "Uses a.py::OldThing and `FooHelper` and `abc`. c.py::Gone was here. `Vanished` and `Removed`.\n\
                    See [x](removed.md), [again](removed.md#top), [y]( <missing.md#a> ), [z](sub/missing2.md), \
                    [w](existing.md), [o](../old.md).\nAlso a.py::OldThing again.";
        let mut replacements: IndexMap<String, Option<String>> = IndexMap::new();
        replacements.insert("removed".into(), Some("newpage".into()));
        replacements.insert("missing".into(), None);
        let got = find_stale_items(
            text,
            &diff,
            &graph,
            &set(&["existing", "removed"]),
            &set(&["removed", "old"]),
            &replacements,
        );
        let got: Vec<String> = got
            .into_iter()
            .map(|m| py::json::dumps(&Value::Object(m), &py::json::DumpOptions::default()))
            .collect();
        // Python walks the deleted set in its own order; the Rust code walks it sorted.
        assert_eq!(
            got,
            vec![
                r#"{"kind": "renamed", "old": "a.py::OldThing", "new": "a.py::NewThing"}"#,
                r#"{"kind": "renamed", "old": "FooHelper", "new": "BarHelper"}"#,
                r#"{"kind": "deleted", "old": "c.py::Gone"}"#,
                r#"{"kind": "deleted", "old": "Removed"}"#,
                r#"{"kind": "deleted_page", "old": "removed", "replacement": "newpage"}"#,
                r#"{"kind": "deleted_page", "old": "missing", "replacement": null}"#,
                r#"{"kind": "deleted_page", "old": "old", "replacement": null}"#,
            ]
        );
    }
}
