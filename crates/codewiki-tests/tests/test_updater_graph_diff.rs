//! Step 1 of the component-level updater: graph diff and rename pairing.
//! Translation of `tests/test_updater_graph_diff.py`.

mod updater_toy;

use std::collections::BTreeSet;

use codewiki::docgen::updater::graph_diff::{
    body_hash, diff_graphs, documented_source, CLASS_ADDED, CLASS_BODY, CLASS_DELETED, CLASS_IFACE,
    CLASS_RENAMED, DIFF_TRUNCATED_MARKER,
};
use codewiki::docgen::updater::options::UpdateOptions;
use indexmap::IndexMap;
use serde_json::json;
use updater_toy::{graph_r1, graph_r2, node, Graph, OAUTH, REFRESH, USER, VALIDATE};

fn ids(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn one(n: codewiki::analysis::models::core::Node) -> Graph {
    let mut g = Graph::new();
    g.insert(n.id.clone(), n);
    g
}

fn renamed(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn test_toy_change_classes() {
    let d = diff_graphs(&graph_r1(), &graph_r2(), Some(&UpdateOptions::default()));
    assert_eq!(d.body, ids(&[VALIDATE]));
    assert_eq!(d.interface, ids(&[REFRESH]));
    assert_eq!(d.added, ids(&[OAUTH]));
    assert_eq!(d.deleted, ids(&[USER]));
    assert_eq!(d.renamed, IndexMap::<String, String>::new());
    assert_eq!(d.records[VALIDATE].change_class, CLASS_BODY);
    assert!(d.records[VALIDATE].diff.contains("+    log('validate')"));
    assert_eq!(d.records[REFRESH].change_class, CLASS_IFACE);
    let old_sig = d.records[REFRESH]
        .old_signature
        .as_ref()
        .expect("old_signature is set");
    assert_eq!(old_sig["parameters"], json!(["self"]));
    let new_sig = d.records[REFRESH]
        .new_signature
        .as_ref()
        .expect("new_signature is set");
    assert_eq!(new_sig["parameters"], json!(["self", "force"]));
    assert_eq!(d.records[OAUTH].change_class, CLASS_ADDED);
    assert_eq!(d.records[USER].change_class, CLASS_DELETED);
    assert_eq!(d.counts()["body"], 1);
    assert_eq!(d.counts()["interface"], 1);
}

#[test]
fn test_unchanged_component_in_changed_file_is_absent() {
    // login.py changed (validate) but login itself kept its hash.
    let d = diff_graphs(&graph_r1(), &graph_r2(), None);
    assert!(!d.changed_ids().contains("src/auth/login.py::login"));
}

#[test]
fn test_whitespace_only_change_is_not_a_change() {
    let a = node(
        "f.py::g",
        "function",
        "def g():\n    return 1\n",
        &[],
        &[],
        &[],
    );
    let b = node(
        "f.py::g",
        "function",
        "def g():\n\n    return   1\n",
        &[],
        &[],
        &[],
    );
    assert_eq!(body_hash(&a), body_hash(&b));
    assert!(diff_graphs(&one(a), &one(b), None).is_empty());
}

#[test]
fn test_edge_only_change_is_classified_as_edge() {
    let a = node(
        "f.py::g",
        "function",
        "def g():\n    return h()\n",
        &[],
        &[],
        &[],
    );
    let b = node(
        "f.py::g",
        "function",
        "def g():\n    return h()\n",
        &[],
        &[],
        &["f.py::h"],
    );
    let d = diff_graphs(&one(a), &one(b), None);
    assert_eq!(d.edge, ids(&["f.py::g"]));
    assert_eq!(
        d.records["f.py::g"].edges_added,
        vec!["f.py::h".to_string()]
    );
}

#[test]
fn test_rename_pairing_respects_tau_ren() {
    let body = "class Store:\n    def get(self, k):\n        return self.d[k]\n    def put(self, k, v):\n        self.d[k] = v\n";
    let old = one(node("a.py::Store", "class", body, &[], &[], &[]));
    let new = one(node(
        "b.py::Store2",
        "class",
        &body.replace("Store", "Store2"),
        &[],
        &[],
        &[],
    ));
    let d = diff_graphs(
        &old,
        &new,
        Some(&UpdateOptions {
            tau_ren: 0.9,
            ..UpdateOptions::default()
        }),
    );
    assert_eq!(d.renamed, renamed(&[("a.py::Store", "b.py::Store2")]));
    assert!(d.added.is_empty());
    assert!(d.deleted.is_empty());
    assert_eq!(d.records["b.py::Store2"].change_class, CLASS_RENAMED);
    let strict = diff_graphs(
        &old,
        &new,
        Some(&UpdateOptions {
            tau_ren: 0.999,
            ..UpdateOptions::default()
        }),
    );
    assert_eq!(strict.renamed, IndexMap::<String, String>::new());
    assert_eq!(strict.added, ids(&["b.py::Store2"]));
    assert_eq!(strict.deleted, ids(&["a.py::Store"]));
}

#[test]
fn test_rename_with_signature_change_is_also_interface() {
    let old = one(node(
        "a.py::f",
        "function",
        "def f(x):\n    return x + 1\n",
        &["x"],
        &[],
        &[],
    ));
    let new = one(node(
        "a.py::g",
        "function",
        "def g(x, y=0):\n    return x + 1\n",
        &["x", "y"],
        &[],
        &[],
    ));
    let d = diff_graphs(
        &old,
        &new,
        Some(&UpdateOptions {
            tau_ren: 0.7,
            ..UpdateOptions::default()
        }),
    );
    assert_eq!(d.renamed, renamed(&[("a.py::f", "a.py::g")]));
    assert!(d.interface.contains("a.py::g"));
}

#[test]
fn test_diff_truncation() {
    let big_old: String = "def f():\n".to_string()
        + &(0..3000)
            .map(|i| format!("    x{i} = {i}\n"))
            .collect::<String>();
    let big_new: String = "def f():\n".to_string()
        + &(0..3000)
            .map(|i| format!("    x{i} = {}\n", i + 1))
            .collect::<String>();
    let old = one(node("a.py::f", "function", &big_old, &[], &[], &[]));
    let new = one(node("a.py::f", "function", &big_new, &[], &[], &[]));
    let d = diff_graphs(
        &old,
        &new,
        Some(&UpdateOptions {
            max_diff_tokens: 50,
            ..UpdateOptions::default()
        }),
    );
    assert!(d.records["a.py::f"].diff.contains(DIFF_TRUNCATED_MARKER));
}

#[test]
fn test_doc_comment_only_change_is_a_body_change() {
    // Rust keeps `///` doc comments above the item, outside source_code.
    let code = "pub fn summarize(m: &Module) -> String {\n    call(m)\n}\n";
    let a = node("src/llm.rs::summarize", "function", code, &[], &[], &[]);
    let mut b = node("src/llm.rs::summarize", "function", code, &[], &[], &[]);
    b.docstring =
        "/// Sends only names and imports, with temperature 0 and at most 120 tokens.".to_string();
    let a_id = a.id.clone();
    let d = diff_graphs(&one(a), &one(b), None);
    assert_eq!(d.body, ids(&[&a_id]));
    assert!(d.records[a_id.as_str()]
        .diff
        .contains("+/// Sends only names and imports, with temperature 0"));
}

#[test]
fn test_docstring_inside_source_is_not_counted_twice() {
    let code = "def g():\n    \"\"\"Return one.\"\"\"\n    return 1\n";
    let mut a = node("f.py::g", "function", code, &[], &[], &[]);
    a.docstring = "Return one.".to_string();
    assert_eq!(documented_source(&a), code);
}
