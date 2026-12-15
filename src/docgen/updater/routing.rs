//! Rule 4: the routing agent (one model call for all orphans) and the tree outline it sends.
//! Port of `codewiki/src/be/updater/routing.py`.

use std::collections::BTreeSet;
use std::rc::Rc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::docgen::updater::pages;
use crate::docgen::updater::prompts::{
    format_routing_prompt, ROUTING_CODE_MAX_CHARS, ROUTING_SYSTEM_PROMPT,
};
use crate::docgen::updater::record::{CallCost, UpdateRecord};
use crate::docgen::updater::tree::{self as T, Path};
use crate::docgen::updater::tree_repair::{RoutingContext, RoutingDecision, RULE_AGENT};
use crate::docgen::updater::verdicts::parse_json_block;
use crate::llm::backend::LLMBackend;
use crate::py::exceptions::{AnyError, BuiltinError, Raised};
use crate::py::fmt::str_value;
use crate::py::logging::Logger;
use crate::py::text;

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.routing");

/// The first line of a page that is no heading, code fence or table row, cut to 160 code points.
fn first_sentence(text: Option<&str>) -> String {
    let Some(text) = text.filter(|t| !t.is_empty()) else {
        return String::new();
    };
    for line in text::splitlines(text, false) {
        let s = text::strip(line);
        if s.is_empty() || s.starts_with('#') || s.starts_with("```") || s.starts_with('|') {
            continue;
        }
        return text::slice(s, None, Some(160)).to_string();
    }
    String::new()
}

/// `len(components_of(info))`: every item of the list counts.
fn component_count(info: &Map<String, Value>) -> usize {
    match info.get("components") {
        Some(Value::Array(items)) => items.len(),
        _ => 0,
    }
}

/// One line per node: `<indent>- <name> [leaf|parent, N components] <first sentence of its page>`.
/// Err: a page that is not UTF-8 (`pages::read_page`).
pub fn tree_outline_with_summaries(
    tree: &Map<String, Value>,
    docs_dir: &str,
) -> Result<String, AnyError> {
    let mut lines: Vec<String> = Vec::new();
    for (path, info) in T::iter_nodes(tree, &[]) {
        let name = T::page_stem(&path);
        let kind = if T::is_leaf(info) { "leaf" } else { "parent" };
        let summary = first_sentence(pages::read_page(docs_dir, name)?.as_deref());
        let n = component_count(info);
        let indent = "  ".repeat(path.len() - 1);
        lines.push(format!(
            "{indent}- {name} [{kind}, {n} components] {summary}"
        ));
    }
    Ok(lines.join("\n"))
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

/// `value in mapping` for a dict keyed by text: the key when `value` is a text that is there; a list or
/// a dict cannot be hashed (TypeError); any other value is never a key.
fn lookup<'m>(
    mapping: &'m IndexMap<String, Path>,
    value: &Value,
) -> Result<Option<&'m Path>, BuiltinError> {
    match value {
        Value::String(s) => Ok(mapping.get(s)),
        Value::Array(_) | Value::Object(_) => Err(BuiltinError::TypeError(format!(
            "unhashable type: '{}'",
            py_type_name(value)
        ))),
        _ => Ok(None),
    }
}

/// The routing agent. Python keeps the record from the constructor on; here `call` borrows it.
#[derive(Clone)]
pub struct RoutingAgent {
    pub backend: Rc<dyn LLMBackend>,
    pub docs_dir: String,
    /// None: the backend's own model.
    pub model: Option<String>,
}

impl RoutingAgent {
    pub fn new(backend: Rc<dyn LLMBackend>, docs_dir: &str, model: Option<&str>) -> RoutingAgent {
        RoutingAgent {
            backend,
            docs_dir: docs_dir.to_string(),
            model: model.map(str::to_string),
        }
    }

    /// `__call__`: one model call for all orphans, then the answer's `decisions` read.
    /// Err: KeyError for an orphan that is not in the graph; a page that is not UTF-8; TypeError where
    /// Python fails on the answer's shape.
    pub fn call(
        &self,
        orphans: &[String],
        context: &RoutingContext<'_>,
        record: &mut UpdateRecord,
    ) -> Result<Vec<RoutingDecision>, Raised> {
        let tree = context.tree;
        let owner = context.owner;
        let graph = context.graph;
        // "ownership" (Step 3a): the components changed but no leaf lists them; the agent names the page
        // that answers for each one, or leaves it. No new leaves, since the tree is not changed then.
        let for_ownership = context.purpose == Some("ownership");
        let rev = T::reverse_edges(graph);
        let mut neighbours: IndexMap<String, Vec<String>> = IndexMap::new();
        for cid in orphans {
            let Some(node) = graph.get(cid) else {
                return Err(BuiltinError::KeyError(cid.clone()).into());
            };
            let mut nb: BTreeSet<&String> = node.depends_on.iter().collect();
            if let Some(users) = rev.get(cid) {
                nb.extend(users.iter());
            }
            let names: BTreeSet<String> = nb
                .into_iter()
                .filter_map(|c| T::resolve_owner(owner, c))
                .map(|p| T::page_stem(p).to_string())
                .collect();
            neighbours.insert(cid.clone(), names.into_iter().collect());
        }
        let outline = tree_outline_with_summaries(tree, &self.docs_dir)?;
        let prompt = format!(
            "{ROUTING_SYSTEM_PROMPT}\n\n{}",
            format_routing_prompt(
                &outline,
                orphans,
                graph,
                &neighbours,
                ROUTING_CODE_MAX_CHARS,
                !for_ownership
            )?
        );

        let started = crate::py::datetime::time();
        let mut err: Option<String> = None;
        let text = match self.backend.complete(&prompt, self.model.as_deref(), None) {
            Ok(answer) => answer.unwrap_or_default(),
            Err(e) => {
                err = Some(format!("{}: {}", e.class_name(), e));
                LOGGER.error(&format!("Routing agent failed: {e}"));
                String::new()
            }
        };
        let what = if for_ownership {
            "changed untracked"
        } else {
            "orphans"
        };
        record.add_call(CallCost::new(
            "routing",
            &format!("{} {what}", orphans.len()),
            crate::py::datetime::time() - started,
            self.backend.last_usage(),
            err,
        ));

        let data = parse_json_block(&text).unwrap_or_default();
        // `data.get("decisions", []) or []`, then Python iterates it.
        let items: &[Value] = match data.get("decisions") {
            Some(v) if T::truthy(v) => match v {
                Value::Array(items) => items,
                // keys or characters: none of them is a dict
                Value::Object(_) | Value::String(_) => &[],
                other => {
                    return Err(BuiltinError::TypeError(format!(
                        "'{}' object is not iterable",
                        py_type_name(other)
                    ))
                    .into())
                }
            },
            _ => &[],
        };

        let mut by_name: IndexMap<String, Path> = IndexMap::new();
        let mut parents: IndexMap<String, Path> = IndexMap::new();
        for (path, info) in T::iter_nodes(tree, &[]) {
            let name = T::page_stem(&path).to_string();
            if !T::is_leaf(info) {
                parents.insert(name.clone(), path.clone());
            }
            by_name.insert(name, path);
        }

        let mut decisions: Vec<RoutingDecision> = Vec::new();
        for item in items {
            let Value::Object(d) = item else {
                continue;
            };
            let Some(cid) = d.get("component_id").and_then(Value::as_str) else {
                continue;
            };
            if !orphans.iter().any(|o| o == cid) {
                continue;
            }
            let action = d
                .get("action")
                .map(str_value)
                .unwrap_or_default()
                .to_lowercase();
            let reason = d.get("reason").map(str_value).unwrap_or_default();
            let reason = text::slice(&reason, None, Some(200)).to_string();
            let decision = |leaf_path: Option<Path>, detail: String| RoutingDecision {
                detail,
                ..RoutingDecision::new(cid, RULE_AGENT, leaf_path)
            };

            let placed = if action == "place" {
                lookup(&by_name, d.get("leaf").unwrap_or(&Value::Null))?
            } else {
                None
            };
            let new_leaf = d.get("new_leaf").filter(|v| T::truthy(v));
            if let Some(path) = placed {
                if !T::node_at(tree, path).is_none_or(T::is_leaf) {
                    let leaf = d.get("leaf").map(str_value).unwrap_or_default();
                    decisions.push(decision(None, format!("{leaf} is not a leaf")));
                    continue;
                }
                decisions.push(decision(Some(path.clone()), reason));
            } else if action == "create" && new_leaf.is_some() && for_ownership {
                decisions.push(decision(
                    None,
                    "create not allowed for ownership; left".to_string(),
                ));
            } else if let (true, Some(new_leaf)) = (action == "create", new_leaf) {
                let mut parent: Path = Vec::new();
                if let Some(parent_name) = d.get("parent").filter(|v| T::truthy(v)) {
                    if let Some(path) = lookup(&parents, parent_name)? {
                        parent = path.clone();
                    } else if let Some(path) = lookup(&by_name, parent_name)? {
                        // a sibling of a leaf
                        parent = path[..path.len() - 1].to_vec();
                    }
                }
                parent.push(str_value(new_leaf));
                let mut created = decision(Some(parent), reason);
                created.new_leaf = true;
                decisions.push(created);
            } else {
                let detail = if reason.is_empty() {
                    "untracked by agent".to_string()
                } else {
                    reason
                };
                decisions.push(decision(None, detail));
            }
        }
        Ok(decisions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_first_sentence_skips_headings_fences_and_tables() {
        assert_eq!(first_sentence(None), "");
        assert_eq!(first_sentence(Some("")), "");
        let page = "# Title\n\n```python\n| a | b |\n   Handles the login flow.  \nMore.";
        assert_eq!(first_sentence(Some(page)), "Handles the login flow.");
        assert_eq!(first_sentence(Some("# only\n\n|x|")), "");
        let long = "é".repeat(200);
        assert_eq!(first_sentence(Some(&long)).chars().count(), 160);
        assert_eq!(first_sentence(Some("#h\r\nline two\r\n")), "line two");
    }
}
