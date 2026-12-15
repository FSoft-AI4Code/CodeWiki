//! Step 1: the component-level graph diff with rename pairing.
//! Port of `codewiki/src/be/updater/graph_diff.py`.
//!
//! Components are joined on id (`path::name`). For each pair a whitespace-normalised hash of the body
//! and the signature `(name, parameters, base_classes)` are compared. Deleted/added pairs whose bodies
//! are near-identical are paired as renames.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::updater::options::UpdateOptions;
use crate::py;
use crate::py::logging::Logger;
use crate::py::re::{self, Pattern};

static LOGGER: Logger = Logger::new("codewiki.src.be.updater.graph_diff");

pub const CLASS_ADDED: &str = "added";
pub const CLASS_DELETED: &str = "deleted";
pub const CLASS_IFACE: &str = "interface";
pub const CLASS_BODY: &str = "body";
pub const CLASS_EDGE: &str = "edge";
pub const CLASS_RENAMED: &str = "renamed";
pub const DIFF_TRUNCATED_MARKER: &str = "... [diff truncated] ...";

static WS_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"\s+", re::NONE));
static TOKEN_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"\w+|[^\w\s]", re::NONE));

/// strip, then every run of white space one " "; None is "".
pub fn normalize_body(text: Option<&str>) -> String {
    WS_RE.sub(" ", py::text::strip(text.unwrap_or("")), 0)
}

/// The code with its doc comment in front when not already in the code.
///
/// Languages like Rust keep doc comments (`///`) above the item, outside `source_code`. Without them,
/// a change that only documents behaviour would be invisible to the updater.
pub fn documented_source(node: &Node) -> String {
    let code = node.source_code.as_deref().unwrap_or("");
    let doc = py::text::strip(&node.docstring);
    if !doc.is_empty() && !code.contains(doc) {
        return format!("{doc}\n{code}");
    }
    code.to_string()
}

/// sha1 hex of normalize_body(documented_source) as UTF-8.
pub fn body_hash(node: &Node) -> String {
    py::hashlib::sha1_hex(normalize_body(Some(&documented_source(node))).as_bytes())
}

fn text_list(items: Option<&Vec<String>>) -> Value {
    Value::Array(
        items
            .into_iter()
            .flatten()
            .map(|s| Value::String(s.clone()))
            .collect(),
    )
}

/// `{"name", "parameters", "base_classes"}`; a None list is `[]`.
pub fn signature(node: &Node) -> Map<String, Value> {
    let mut sig = Map::new();
    sig.insert("name".to_string(), Value::String(node.name.clone()));
    sig.insert(
        "parameters".to_string(),
        text_list(node.parameters.as_ref()),
    );
    sig.insert(
        "base_classes".to_string(),
        text_list(node.base_classes.as_ref()),
    );
    sig
}

fn tokens(text: Option<&str>) -> Vec<String> {
    TOKEN_RE
        .findall(text.unwrap_or(""))
        .into_iter()
        .filter_map(|m| m.into_iter().next())
        .collect()
}

/// Token-level similarity in [0, 1] (`difflib` ratio over token lists, no autojunk).
pub fn body_similarity(a: Option<&str>, b: Option<&str>) -> f64 {
    let (ta, tb) = (tokens(a), tokens(b));
    if ta.is_empty() && tb.is_empty() {
        return 1.0;
    }
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    py::difflib::sequence_ratio(&ta, &tb)
}

/// Cheap estimate, good enough to cap a diff: about 4 characters per token.
fn approx_tokens(text: &str) -> i64 {
    py::text::char_len(text) as i64 / 4 + 1
}

/// The text cut to about `max_tokens` tokens, head and tail around the marker.
pub fn truncate_to_tokens(text: &str, max_tokens: i64) -> String {
    if max_tokens <= 0 || approx_tokens(text) <= max_tokens {
        return text.to_string();
    }
    let half = (max_tokens * 4).div_euclid(2);
    let head = py::text::slice(text, None, Some(half));
    let tail = py::text::slice(text, Some(-half), None);
    format!("{head}\n{DIFF_TRUNCATED_MARKER}\n{tail}")
}

/// Unified diff of the two documented sources (2 lines of context).
pub fn unified_body_diff(old: Option<&Node>, new: Option<&Node>, label: &str) -> String {
    let old_text = old.map(documented_source).unwrap_or_default();
    let new_text = new.map(documented_source).unwrap_or_default();
    let old_lines = py::text::splitlines(&old_text, true);
    let new_lines = py::text::splitlines(&new_text, true);
    py::difflib::unified_diff(
        &old_lines,
        &new_lines,
        &format!("a/{label}"),
        &format!("b/{label}"),
        2,
    )
    .concat()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChangeRecord {
    /// The new id (the old id for a deletion).
    pub component_id: String,
    /// One of `CLASS_*`.
    pub change_class: String,
    pub old_id: Option<String>,
    pub new_id: Option<String>,
    pub relative_path: Option<String>,
    pub component_type: Option<String>,
    pub old_signature: Option<Map<String, Value>>,
    pub new_signature: Option<Map<String, Value>>,
    pub diff: String,
    /// Renames only, `round(sim, 4)`.
    pub similarity: Option<f64>,
    pub signature_changed: bool,
    /// Sorted.
    pub edges_added: Vec<String>,
    /// Sorted.
    pub edges_removed: Vec<String>,
}

fn opt_text(value: &Option<String>) -> Value {
    value
        .as_ref()
        .map_or(Value::Null, |s| Value::String(s.clone()))
}

fn opt_map(value: &Option<Map<String, Value>>) -> Value {
    value
        .as_ref()
        .map_or(Value::Null, |m| Value::Object(m.clone()))
}

fn texts<'a>(items: impl IntoIterator<Item = &'a String>) -> Value {
    Value::Array(
        items
            .into_iter()
            .map(|s| Value::String(s.clone()))
            .collect(),
    )
}

impl ChangeRecord {
    /// `ChangeRecord(component_id, change_class)`: every other field at its default.
    pub fn new(component_id: &str, change_class: &str) -> ChangeRecord {
        ChangeRecord {
            component_id: component_id.to_string(),
            change_class: change_class.to_string(),
            old_id: None,
            new_id: None,
            relative_path: None,
            component_type: None,
            old_signature: None,
            new_signature: None,
            diff: String::new(),
            similarity: None,
            signature_changed: false,
            edges_added: Vec::new(),
            edges_removed: Vec::new(),
        }
    }

    /// asdict: the 13 fields, in order; None is null, similarity a JSON float.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert(
            "component_id".into(),
            Value::String(self.component_id.clone()),
        );
        d.insert(
            "change_class".into(),
            Value::String(self.change_class.clone()),
        );
        d.insert("old_id".into(), opt_text(&self.old_id));
        d.insert("new_id".into(), opt_text(&self.new_id));
        d.insert("relative_path".into(), opt_text(&self.relative_path));
        d.insert("component_type".into(), opt_text(&self.component_type));
        d.insert("old_signature".into(), opt_map(&self.old_signature));
        d.insert("new_signature".into(), opt_map(&self.new_signature));
        d.insert("diff".into(), Value::String(self.diff.clone()));
        d.insert(
            "similarity".into(),
            self.similarity.map_or(Value::Null, Value::from),
        );
        d.insert(
            "signature_changed".into(),
            Value::Bool(self.signature_changed),
        );
        d.insert("edges_added".into(), texts(&self.edges_added));
        d.insert("edges_removed".into(), texts(&self.edges_removed));
        d
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GraphDiff {
    pub added: BTreeSet<String>,
    pub deleted: BTreeSet<String>,
    pub interface: BTreeSet<String>,
    pub body: BTreeSet<String>,
    pub edge: BTreeSet<String>,
    /// old id -> new id, in pairing order.
    pub renamed: IndexMap<String, String>,
    /// By component_id: common ids sorted, renames, added, deleted.
    pub records: IndexMap<String, ChangeRecord>,
}

impl GraphDiff {
    /// Every id of the change set, renames by their new id.
    pub fn changed_ids(&self) -> BTreeSet<String> {
        self.added
            .iter()
            .chain(&self.deleted)
            .chain(&self.interface)
            .chain(&self.body)
            .chain(&self.edge)
            .chain(self.renamed.values())
            .cloned()
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.changed_ids().is_empty()
    }

    /// The six counts, keys CLASS_ADDED .. CLASS_RENAMED.
    pub fn counts(&self) -> IndexMap<String, usize> {
        let mut counts = IndexMap::new();
        counts.insert(CLASS_ADDED.to_string(), self.added.len());
        counts.insert(CLASS_DELETED.to_string(), self.deleted.len());
        counts.insert(CLASS_IFACE.to_string(), self.interface.len());
        counts.insert(CLASS_BODY.to_string(), self.body.len());
        counts.insert(CLASS_EDGE.to_string(), self.edge.len());
        counts.insert(CLASS_RENAMED.to_string(), self.renamed.len());
        counts
    }

    pub fn record_for(&self, cid: &str) -> Option<&ChangeRecord> {
        self.records.get(cid)
    }

    fn counts_value(&self) -> Map<String, Value> {
        self.counts()
            .into_iter()
            .map(|(k, n)| (k, Value::from(n)))
            .collect()
    }

    /// `{"counts", "added", "deleted", "interface", "body", "edge", "renamed"}`.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert("counts".into(), Value::Object(self.counts_value()));
        d.insert("added".into(), texts(&self.added));
        d.insert("deleted".into(), texts(&self.deleted));
        d.insert("interface".into(), texts(&self.interface));
        d.insert("body".into(), texts(&self.body));
        d.insert("edge".into(), texts(&self.edge));
        let mut renamed: Vec<(&String, &String)> = self.renamed.iter().collect();
        renamed.sort();
        let renamed: Map<String, Value> = renamed
            .into_iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        d.insert("renamed".into(), Value::Object(renamed));
        d
    }
}

/// Greedy best-match pairing of deleted x added by body similarity: `(old_id, new_id, sim)`.
fn pair_renames(
    deleted: &BTreeSet<String>,
    added: &BTreeSet<String>,
    old: &IndexMap<String, Node>,
    new: &IndexMap<String, Node>,
    tau_ren: f64,
) -> Vec<(String, String, f64)> {
    if deleted.is_empty() || added.is_empty() {
        return Vec::new();
    }
    let mut added_by_type: IndexMap<&str, Vec<&String>> = IndexMap::new();
    for cid in added {
        if let Some(n) = new.get(cid) {
            added_by_type
                .entry(n.component_type.as_str())
                .or_default()
                .push(cid);
        }
    }
    let mut candidates: Vec<(f64, &String, &String)> = Vec::new();
    for old_id in deleted {
        let Some(o) = old.get(old_id) else { continue };
        let o_body = normalize_body(o.source_code.as_deref());
        if o_body.is_empty() {
            continue;
        }
        let o_len = py::text::char_len(&o_body) as f64;
        for &new_id in added_by_type
            .get(o.component_type.as_str())
            .into_iter()
            .flatten()
        {
            let Some(n) = new.get(new_id) else { continue };
            let n_body = normalize_body(n.source_code.as_deref());
            if n_body.is_empty() {
                continue;
            }
            let n_len = py::text::char_len(&n_body) as f64;
            let ratio = if n_len >= o_len {
                o_len / n_len
            } else {
                n_len / o_len
            };
            if ratio < tau_ren * 0.9 {
                continue; // lengths too different to reach tau_ren
            }
            let sim = body_similarity(o.source_code.as_deref(), n.source_code.as_deref());
            if sim >= tau_ren {
                candidates.push((sim, old_id, new_id));
            }
        }
    }
    // `candidates.sort(reverse=True)`: by similarity, then old id, then new id, all descending.
    candidates.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.1.cmp(a.1))
            .then_with(|| b.2.cmp(a.2))
    });
    let mut used_old: BTreeSet<&String> = BTreeSet::new();
    let mut used_new: BTreeSet<&String> = BTreeSet::new();
    let mut pairs = Vec::new();
    for (sim, old_id, new_id) in candidates {
        if used_old.contains(old_id) || used_new.contains(new_id) {
            continue;
        }
        used_old.insert(old_id);
        used_new.insert(new_id);
        pairs.push((old_id.clone(), new_id.clone(), sim));
    }
    pairs
}

fn deps_diff(from: &BTreeSet<String>, minus: &BTreeSet<String>) -> Vec<String> {
    from.difference(minus).cloned().collect()
}

/// The change set between two graphs.
pub fn diff_graphs(
    old: &IndexMap<String, Node>,
    new: &IndexMap<String, Node>,
    opts: Option<&UpdateOptions>,
) -> GraphDiff {
    let defaults;
    let opts = match opts {
        Some(opts) => opts,
        None => {
            defaults = UpdateOptions::default();
            &defaults
        }
    };
    let mut result = GraphDiff::default();
    let old_ids: BTreeSet<&String> = old.keys().collect();
    let new_ids: BTreeSet<&String> = new.keys().collect();

    result.added = new_ids.difference(&old_ids).map(|s| (*s).clone()).collect();
    result.deleted = old_ids.difference(&new_ids).map(|s| (*s).clone()).collect();

    for cid in old_ids.intersection(&new_ids) {
        let (Some(o), Some(n)) = (old.get(*cid), new.get(*cid)) else {
            continue;
        };
        let cid: &str = cid;
        let (old_sig, new_sig) = (signature(o), signature(n));
        let sig_changed = old_sig != new_sig;
        let hash_changed = body_hash(o) != body_hash(n);
        let edges_changed = o.depends_on != n.depends_on;
        if !(sig_changed || hash_changed || edges_changed) {
            continue;
        }
        let klass = if sig_changed {
            result.interface.insert(cid.to_string());
            CLASS_IFACE
        } else if hash_changed {
            result.body.insert(cid.to_string());
            CLASS_BODY
        } else {
            result.edge.insert(cid.to_string());
            CLASS_EDGE
        };
        let mut rec = ChangeRecord::new(cid, klass);
        rec.old_id = Some(cid.to_string());
        rec.new_id = Some(cid.to_string());
        rec.relative_path = Some(n.relative_path.clone());
        rec.component_type = Some(n.component_type.clone());
        rec.old_signature = Some(old_sig);
        rec.new_signature = Some(new_sig);
        rec.signature_changed = sig_changed;
        rec.edges_added = deps_diff(&n.depends_on, &o.depends_on);
        rec.edges_removed = deps_diff(&o.depends_on, &n.depends_on);
        if hash_changed {
            rec.diff = truncate_to_tokens(
                &unified_body_diff(Some(o), Some(n), cid),
                opts.max_diff_tokens,
            );
        }
        result.records.insert(cid.to_string(), rec);
    }

    for (old_id, new_id, sim) in
        pair_renames(&result.deleted, &result.added, old, new, opts.tau_ren)
    {
        result.deleted.remove(&old_id);
        result.added.remove(&new_id);
        result.renamed.insert(old_id.clone(), new_id.clone());
        let (Some(o), Some(n)) = (old.get(&old_id), new.get(&new_id)) else {
            continue;
        };
        let (old_sig, new_sig) = (signature(o), signature(n));
        let sig_changed = old_sig != new_sig;
        let mut rec = ChangeRecord::new(&new_id, CLASS_RENAMED);
        rec.old_id = Some(old_id.clone());
        rec.new_id = Some(new_id.clone());
        rec.relative_path = Some(n.relative_path.clone());
        rec.component_type = Some(n.component_type.clone());
        rec.old_signature = Some(old_sig);
        rec.new_signature = Some(new_sig);
        rec.similarity = Some(py::fmt::round_half_even(sim, 4));
        rec.signature_changed = sig_changed;
        if body_hash(o) != body_hash(n) {
            rec.diff = truncate_to_tokens(
                &unified_body_diff(Some(o), Some(n), &new_id),
                opts.max_diff_tokens,
            );
        }
        result.records.insert(new_id.clone(), rec);
        if sig_changed {
            // A renamed component whose contract also moved counts as an interface change for its
            // dependents.
            result.interface.insert(new_id);
        }
    }

    for cid in &result.added {
        let Some(n) = new.get(cid) else { continue };
        let mut rec = ChangeRecord::new(cid, CLASS_ADDED);
        rec.new_id = Some(cid.clone());
        rec.relative_path = Some(n.relative_path.clone());
        rec.component_type = Some(n.component_type.clone());
        rec.new_signature = Some(signature(n));
        rec.diff = truncate_to_tokens(&unified_body_diff(None, Some(n), cid), opts.max_diff_tokens);
        result.records.insert(cid.clone(), rec);
    }
    for cid in &result.deleted {
        let Some(o) = old.get(cid) else { continue };
        let mut rec = ChangeRecord::new(cid, CLASS_DELETED);
        rec.old_id = Some(cid.clone());
        rec.relative_path = Some(o.relative_path.clone());
        rec.component_type = Some(o.component_type.clone());
        rec.old_signature = Some(signature(o));
        rec.diff = truncate_to_tokens(&unified_body_diff(Some(o), None, cid), opts.max_diff_tokens);
        result.records.insert(cid.clone(), rec);
    }

    LOGGER.info(&format!(
        "Graph diff: {}",
        py::fmt::repr_value(&Value::Object(result.counts_value()))
    ));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_whitespace_only_text_normalizes_equal() {
        let a = normalize_body(Some("def g():\n    return 1\n"));
        let b = normalize_body(Some("def g():\n\n    return   1\n"));
        assert_eq!(a, "def g(): return 1");
        assert_eq!(a, b);
        assert_eq!(normalize_body(None), "");
        assert_eq!(normalize_body(Some(" \t\u{3000}x\u{a0}\u{a0}y \n")), "x y");
        let hash = |text: &str| py::hashlib::sha1_hex(normalize_body(Some(text)).as_bytes());
        assert_eq!(
            hash("def g():\n    return 1\n"),
            hash("def g():\n\n    return   1\n")
        );
    }

    #[test]
    fn test_body_similarity_on_tokens() {
        assert_eq!(body_similarity(None, Some("")), 1.0);
        assert_eq!(body_similarity(Some("   "), Some("x")), 0.0);
        assert_eq!(
            body_similarity(Some("x = 1"), Some("y = 2")),
            0.3333333333333333
        );
        assert_eq!(
            body_similarity(
                Some("def f(a, b): return a + b"),
                Some("def g(a, b): return a + b")
            ),
            0.9166666666666666
        );
        assert_eq!(body_similarity(Some("a  +\n b"), Some("a+b")), 1.0);
    }

    #[test]
    fn test_truncate_to_tokens_keeps_head_marker_and_tail() {
        let text: String = (0..100)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        assert_eq!(truncate_to_tokens(&text, 0), text);
        assert_eq!(truncate_to_tokens(&text, 26), text);
        let cut = truncate_to_tokens(&text, 5);
        assert_eq!(
            cut,
            format!("{}\n{DIFF_TRUNCATED_MARKER}\n{}", &text[..10], &text[90..])
        );
        let wide = "é".repeat(40);
        assert_eq!(
            truncate_to_tokens(&wide, 2),
            format!("éééé\n{DIFF_TRUNCATED_MARKER}\néééé")
        );
    }
    fn node(cid: &str, ctype: &str, body: &str, params: &[&str], deps: &[&str]) -> Node {
        let (rel, name) = cid.split_once("::").expect("an id");
        Node::model_validate(&serde_json::json!({
            "id": cid, "name": name, "component_type": ctype, "file_path": format!("/repo/{rel}"),
            "relative_path": rel, "depends_on": deps, "source_code": body, "parameters": params,
            "base_classes": null, "node_type": ctype, "component_id": cid,
        }))
        .expect("a node")
    }

    fn options(tau_ren: f64) -> UpdateOptions {
        UpdateOptions {
            rung: "3".to_string(),
            tau_ren,
            max_diff_tokens: 8000,
            tau_nb: 0.5,
            tau_grow: 0.33,
            k_hop: 1,
            use_ownership_closure: true,
            tau_full: 0.5,
            tau_tree: 0.3,
            use_routing_agent: true,
            use_growth_recluster: true,
            use_up: true,
            agent_may_patch_leaf: true,
            agent_patches_related: true,
            use_stale_scan: true,
            extra: Map::new(),
        }
    }

    /// The records and the summary, as `json.dumps` of the old code writes them for the same graphs.
    #[test]
    fn test_diff_graphs_classes_renames_and_records() {
        let body = "class Store:\n    def get(self, k):\n        return self.d[k]\n    def put(self, k, v):\n        self.d[k] = v\n";
        let mut old = IndexMap::new();
        old.insert(
            "a.py::Store".to_string(),
            node("a.py::Store", "class", body, &[], &[]),
        );
        old.insert(
            "a.py::gone".to_string(),
            node("a.py::gone", "function", "def gone(): pass\n", &[], &[]),
        );
        old.insert(
            "a.py::f".to_string(),
            node(
                "a.py::f",
                "function",
                "def f():\n    return 1\n",
                &[],
                &["a.py::Store"],
            ),
        );
        let mut new = IndexMap::new();
        let body2 = body.replace("Store", "Store2");
        new.insert(
            "b.py::Store2".to_string(),
            node("b.py::Store2", "class", &body2, &[], &[]),
        );
        new.insert(
            "a.py::f".to_string(),
            node(
                "a.py::f",
                "function",
                "def f():\n    return 2\n",
                &["x"],
                &[],
            ),
        );
        new.insert(
            "a.py::new".to_string(),
            node("a.py::new", "function", "x = 1\n", &[], &[]),
        );
        let capture = py::logging::capture();
        capture.set_level(py::logging::INFO, "codewiki.src.be.updater.graph_diff");
        let d = diff_graphs(&old, &new, Some(&options(0.9)));
        assert!(capture.text().contains(
            "Graph diff: {'added': 1, 'deleted': 1, 'interface': 2, 'body': 0, 'edge': 0, 'renamed': 1}"
        ));
        let summary = r#"{"counts": {"added": 1, "deleted": 1, "interface": 2, "body": 0, "edge": 0, "renamed": 1}, "added": ["a.py::new"], "deleted": ["a.py::gone"], "interface": ["a.py::f", "b.py::Store2"], "body": [], "edge": [], "renamed": {"a.py::Store": "b.py::Store2"}}"#;
        let expected = [
            r#"{"component_id": "a.py::f", "change_class": "interface", "old_id": "a.py::f", "new_id": "a.py::f", "relative_path": "a.py", "component_type": "function", "old_signature": {"name": "f", "parameters": [], "base_classes": []}, "new_signature": {"name": "f", "parameters": ["x"], "base_classes": []}, "diff": "--- a/a.py::f\n+++ b/a.py::f\n@@ -1,2 +1,2 @@\n def f():\n-    return 1\n+    return 2\n", "similarity": null, "signature_changed": true, "edges_added": [], "edges_removed": ["a.py::Store"]}"#,
            r#"{"component_id": "b.py::Store2", "change_class": "renamed", "old_id": "a.py::Store", "new_id": "b.py::Store2", "relative_path": "b.py", "component_type": "class", "old_signature": {"name": "Store", "parameters": [], "base_classes": []}, "new_signature": {"name": "Store2", "parameters": [], "base_classes": []}, "diff": "--- a/b.py::Store2\n+++ b/b.py::Store2\n@@ -1,3 +1,3 @@\n-class Store:\n+class Store2:\n     def get(self, k):\n         return self.d[k]\n", "similarity": 0.9722, "signature_changed": true, "edges_added": [], "edges_removed": []}"#,
            r#"{"component_id": "a.py::new", "change_class": "added", "old_id": null, "new_id": "a.py::new", "relative_path": "a.py", "component_type": "function", "old_signature": null, "new_signature": {"name": "new", "parameters": [], "base_classes": []}, "diff": "--- a/a.py::new\n+++ b/a.py::new\n@@ -0,0 +1 @@\n+x = 1\n", "similarity": null, "signature_changed": false, "edges_added": [], "edges_removed": []}"#,
            r#"{"component_id": "a.py::gone", "change_class": "deleted", "old_id": "a.py::gone", "new_id": null, "relative_path": "a.py", "component_type": "function", "old_signature": {"name": "gone", "parameters": [], "base_classes": []}, "new_signature": null, "diff": "--- a/a.py::gone\n+++ b/a.py::gone\n@@ -1 +0,0 @@\n-def gone(): pass\n", "similarity": null, "signature_changed": false, "edges_added": [], "edges_removed": []}"#,
        ];
        let dumps = |m: Map<String, Value>| {
            py::json::dumps(&Value::Object(m), &py::json::DumpOptions::default())
        };
        assert_eq!(dumps(d.to_dict()), summary);
        let got: Vec<String> = d.records.values().map(|r| dumps(r.to_dict())).collect();
        assert_eq!(got, expected);
        assert_eq!(d.changed_ids().len(), 4);
        let strict = diff_graphs(&old, &new, Some(&options(0.999)));
        assert!(strict.renamed.is_empty());
        assert!(strict.added.contains("b.py::Store2") && strict.deleted.contains("a.py::Store"));
        let same = diff_graphs(&old, &old, Some(&options(0.9)));
        assert!(same.is_empty() && same.records.is_empty());
    }
}
