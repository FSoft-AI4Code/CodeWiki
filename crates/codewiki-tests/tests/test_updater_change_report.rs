//! Step 3/4: per-leaf change reports, active set, fallback ratios, ordering.
//! Translation of `tests/test_updater_change_report.py`.

mod updater_toy;

use std::cell::RefCell;
use std::collections::BTreeSet;

use codewiki::docgen::updater::change_report::{
    active_set, build_reports, fallback_ratios, order_active, LeafReport, MODE_DELETE, MODE_EDIT,
};
use codewiki::docgen::updater::graph_diff::{diff_graphs, GraphDiff};
use codewiki::docgen::updater::options::UpdateOptions;
use codewiki::docgen::updater::ownership::{close_ownership, Adoption};
use codewiki::docgen::updater::reference_index::build_reference_index;
use codewiki::docgen::updater::tree as T;
use codewiki::docgen::updater::tree::Path;
use codewiki::docgen::updater::tree_repair::{
    repair_tree, OrphanRouter, RepairResult, RoutingContext, RoutingDecision, RULE_AGENT,
};
use codewiki::py::exceptions::Raised;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use updater_toy::{
    graph_r1, graph_r2, node, tracked_r2, tree_r1, write_pages, Graph, HANDLE, OAUTH, REFRESH,
    USER, VALIDATE,
};

fn p(names: &[&str]) -> Path {
    names.iter().map(|s| s.to_string()).collect()
}

fn ids(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn set_of(items: &[String]) -> BTreeSet<String> {
    items.iter().cloned().collect()
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => panic!("not an object"),
    }
}

fn rung(r: &str) -> UpdateOptions {
    UpdateOptions::from_rung(r, &Map::new()).expect("valid rung")
}

fn _toy(
    tmp_path: &std::path::Path,
    opts: Option<UpdateOptions>,
) -> (GraphDiff, RepairResult, IndexMap<Path, LeafReport>, Graph) {
    let opts = opts.unwrap_or_default();
    let (old_g, new_g) = (graph_r1(), graph_r2());
    let old_t = tree_r1();
    let d = diff_graphs(&old_g, &new_g, Some(&opts));
    let r = repair_tree(&old_t, &d, &new_g, &tracked_r2(), &opts, None).expect("repair_tree");
    write_pages(tmp_path, None);
    let idx =
        build_reference_index(tmp_path.to_str().unwrap(), &old_g, Some(&old_t)).expect("index");
    let reports = build_reports(
        &d,
        &old_t,
        &r.tree,
        &old_g,
        &new_g,
        Some(&idx),
        &r,
        &opts,
        None,
        None,
    );
    (d, r, reports, new_g)
}

#[test]
fn test_toy_reports_match_part_7_table() {
    let tmp = tempfile::tempdir().unwrap();
    let (_d, _r, reports, _) = _toy(tmp.path(), None);
    let auth = &reports[&p(&["core", "auth"])];
    assert_eq!(set_of(&auth.own), ids(&[VALIDATE, REFRESH, OAUTH]));
    assert_eq!(auth.up, Vec::<String>::new());
    assert_eq!(auth.entered, strs(&[OAUTH]));
    assert_eq!(auth.mode, MODE_EDIT);
    let api = &reports[&p(&["core", "api"])];
    assert_eq!(api.own, Vec::<String>::new());
    assert_eq!(api.up, strs(&[REFRESH]));
    assert_eq!(api.mode, MODE_EDIT);
    // api's page names refresh by id and by name; its own Up already covers it,
    // but RefCh is about references, so it lists both forms.
    assert!(api.refch.contains(&REFRESH.to_string()));
    let pipeline = &reports[&p(&["pipeline"])];
    assert_eq!(pipeline.own, Vec::<String>::new());
    assert_eq!(pipeline.up, Vec::<String>::new());
    assert_eq!(pipeline.refch, strs(&["refresh"])); // names a component whose contract moved
    let storage = &reports[&p(&["storage"])];
    assert_eq!(storage.mode, MODE_DELETE);
    assert_eq!(storage.own, strs(&[USER]));
    // parents have no report
    assert!(!reports.contains_key(&p(&["core"])));
    let active = active_set(&reports);
    let active: BTreeSet<Path> = active.into_iter().collect();
    let expected: BTreeSet<Path> = [
        p(&["core", "auth"]),
        p(&["core", "api"]),
        p(&["pipeline"]),
        p(&["storage"]),
    ]
    .into_iter()
    .collect();
    assert_eq!(active, expected);
}

#[test]
fn test_body_only_change_does_not_reach_dependents() {
    let tmp = tempfile::tempdir().unwrap();
    // Only validate's body changes: login (same leaf) uses it; api does not.
    let (old_g, mut new_g) = (graph_r1(), graph_r1());
    let mut v = new_g[VALIDATE].clone();
    v.source_code = Some("def validate(user, pw):\n    return True\n".to_string());
    new_g.insert(VALIDATE.to_string(), v);
    let opts = UpdateOptions::default();
    let d = diff_graphs(&old_g, &new_g, Some(&opts));
    let mut tracked = tracked_r2();
    tracked.remove(OAUTH);
    let r = repair_tree(&tree_r1(), &d, &new_g, &tracked, &opts, None).expect("repair_tree");
    write_pages(tmp.path(), None);
    let idx = build_reference_index(tmp.path().to_str().unwrap(), &old_g, Some(&tree_r1()))
        .expect("index");
    let reports = build_reports(
        &d,
        &tree_r1(),
        &r.tree,
        &old_g,
        &new_g,
        Some(&idx),
        &r,
        &opts,
        None,
        None,
    );
    assert_eq!(active_set(&reports), vec![p(&["core", "auth"])]);
    assert_eq!(reports[&p(&["core", "auth"])].own, strs(&[VALIDATE]));
    assert!(reports[&p(&["core", "api"])].is_empty());
}

#[test]
fn test_up_disabled_at_rung_1() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, _, reports, _) = _toy(tmp.path(), Some(rung("1")));
    assert_eq!(reports[&p(&["core", "api"])].up, Vec::<String>::new());
}

#[test]
fn test_fallback_ratios_and_order() {
    let tmp = tempfile::tempdir().unwrap();
    let (_d, r, reports, new_g) = _toy(tmp.path(), None);
    let ratios = fallback_ratios(&reports, &r.tree, &r, None);
    assert_eq!(ratios["n_leaves"], json!(3));
    assert_eq!(ratios["n_active"], json!(4));
    assert!(
        ratios["r_leaf"].as_f64().expect("r_leaf is a number") >= UpdateOptions::default().tau_full
    );
    assert_eq!(ratios["n_structural"], json!(1)); // storage deleted
    let order = order_active(&active_set(&reports), &r.tree, &new_g);
    // api uses auth -> auth first; deleted storage (not in new tree) last
    let index = |path: &Path| order.iter().position(|x| x == path).expect("path in order");
    assert!(index(&p(&["core", "auth"])) < index(&p(&["core", "api"])));
    assert_eq!(order.last(), Some(&p(&["storage"])));
}

#[test]
fn test_whole_repo_mode_is_one_virtual_leaf() {
    let (old_g, new_g) = (graph_r1(), graph_r2());
    let tracked_old: BTreeSet<String> = old_g.keys().cloned().collect();
    let sorted: Vec<String> = tracked_old.into_iter().collect();
    let old_t = T::virtual_whole_repo_tree("repo", &sorted);
    let opts = UpdateOptions::default();
    let d = diff_graphs(&old_g, &new_g, Some(&opts));
    let r = repair_tree(&old_t, &d, &new_g, &tracked_r2(), &opts, None).expect("repair_tree");
    let reports = build_reports(
        &d, &old_t, &r.tree, &old_g, &new_g, None, &r, &opts, None, None,
    );
    assert_eq!(active_set(&reports), vec![p(&["repo"])]);
    assert_eq!(
        set_of(&reports[&p(&["repo"])].own),
        ids(&[VALIDATE, REFRESH, OAUTH, USER])
    );
}

/// Only classes are tracked in real trees; a method change must reach the
/// class's leaf as Own, and a method signature change must reach the leaves
/// whose methods call it as Up.
#[test]
fn test_untracked_method_attaches_to_its_class_leaf() {
    let store_cls = "src/db/store.py::Store";
    let store_get = "src/db/store.py::Store.get";
    let api_cls = "src/api/view.py::View";
    let api_show = "src/api/view.py::View.show";
    let mut old_g = Graph::new();
    old_g.insert(
        store_cls.to_string(),
        node(
            store_cls,
            "class",
            "class Store:\n    pass\n",
            &[],
            &[],
            &[],
        ),
    );
    old_g.insert(
        store_get.to_string(),
        node(
            store_get,
            "method",
            "def get(self, k):\n    return self.d[k]\n",
            &["self", "k"],
            &[],
            &[],
        ),
    );
    old_g.insert(
        api_cls.to_string(),
        node(api_cls, "class", "class View:\n    pass\n", &[], &[], &[]),
    );
    old_g.insert(
        api_show.to_string(),
        node(
            api_show,
            "method",
            "def show(self):\n    return store.get(1)\n",
            &["self"],
            &[],
            &[store_get],
        ),
    );
    let mut new_g: Graph = old_g.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    new_g.insert(
        store_get.to_string(),
        node(
            store_get,
            "method",
            "def get(self, k, default=None):\n    return self.d.get(k, default)\n",
            &["self", "k", "default"],
            &[],
            &[],
        ),
    );
    let tree = obj(json!({
        "db": {"components": [store_cls], "children": {}},
        "api": {"components": [api_cls], "children": {}},
    }));
    let owner = T::owner_map(&tree);
    assert_eq!(T::resolve_owner(&owner, store_get), Some(&p(&["db"])));
    assert_eq!(T::resolve_owner(&owner, "src/x.py::free_function"), None);
    let mut expected_dep: IndexMap<Path, BTreeSet<Path>> = IndexMap::new();
    expected_dep.insert(p(&["db"]), [p(&["api"])].into_iter().collect());
    expected_dep.insert(p(&["api"]), BTreeSet::new());
    assert_eq!(T::leaf_dependents(&tree, &new_g, None), expected_dep);

    let opts = UpdateOptions::default();
    let d = diff_graphs(&old_g, &new_g, Some(&opts));
    assert_eq!(d.interface, ids(&[store_get]));
    let r = repair_tree(&tree, &d, &new_g, &ids(&[store_cls, api_cls]), &opts, None)
        .expect("repair_tree");
    let reports = build_reports(
        &d, &tree, &r.tree, &old_g, &new_g, None, &r, &opts, None, None,
    );
    assert_eq!(reports[&p(&["db"])].own, strs(&[store_get]));
    assert_eq!(reports[&p(&["api"])].up, strs(&[store_get]));
    assert_eq!(reports[&p(&["api"])].context, Vec::<String>::new());
}

/// Toy graphs where only an untracked free function `helper` changes (body only).
fn _with_untracked_helper(
    helper: &str,
    deps_of_handle: &[&str],
    helper_deps: &[&str],
) -> (Graph, Graph) {
    let mut old_g = graph_r1();
    old_g.insert(
        helper.to_string(),
        node(
            helper,
            "function",
            "def helper():\n    return 1\n",
            &[],
            &[],
            helper_deps,
        ),
    );
    let mut h = old_g[HANDLE].clone();
    h.depends_on = deps_of_handle.iter().map(|s| s.to_string()).collect();
    old_g.insert(HANDLE.to_string(), h);
    let mut new_g: Graph = old_g.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    new_g.insert(
        helper.to_string(),
        node(
            helper,
            "function",
            "def helper():\n    return 2\n",
            &[],
            &[],
            helper_deps,
        ),
    );
    (old_g, new_g)
}

/// `_with_untracked_helper(helper)` with its defaults: `deps_of_handle=(REFRESH,)`, `helper_deps=()`.
fn _with_untracked_helper_default(helper: &str) -> (Graph, Graph) {
    _with_untracked_helper(helper, &[REFRESH], &[])
}

fn _reports_with_closure(
    old_g: &Graph,
    new_g: &Graph,
    opts: &UpdateOptions,
    router: Option<OrphanRouter<'_>>,
) -> (IndexMap<String, Adoption>, IndexMap<Path, LeafReport>) {
    let d = diff_graphs(old_g, new_g, Some(opts));
    let mut tracked = tracked_r2();
    tracked.remove(OAUTH);
    let r = repair_tree(&tree_r1(), &d, new_g, &tracked, opts, None).expect("repair_tree");
    let adopted = close_ownership(
        &d,
        &tree_r1(),
        &r.tree,
        old_g,
        new_g,
        opts,
        router,
        Some(&r),
    )
    .expect("close_ownership");
    let reports = build_reports(
        &d,
        &tree_r1(),
        &r.tree,
        old_g,
        new_g,
        None,
        &r,
        opts,
        None,
        Some(&adopted),
    );
    (adopted, reports)
}

/// Without the closure an untracked free function next to a leaf is context
/// only. With it (default) rule 2, same directory with one leaf, adopts it into
/// core/api's Own and the leaf is active.
#[test]
fn test_context_alone_does_not_activate() {
    let helper = "src/api/util.py::helper";
    let (old_g, new_g) = _with_untracked_helper(helper, &[REFRESH, helper], &[]);

    let off = UpdateOptions {
        use_ownership_closure: false,
        ..UpdateOptions::default()
    };
    let (adopted, reports) = _reports_with_closure(&old_g, &new_g, &off, None);
    assert_eq!(adopted, IndexMap::new());
    assert_eq!(reports[&p(&["core", "api"])].context, strs(&[helper]));
    assert_eq!(reports[&p(&["core", "api"])].own, Vec::<String>::new());
    assert_eq!(active_set(&reports), Vec::<Path>::new());

    let on = UpdateOptions::default();
    let (adopted, reports) = _reports_with_closure(&old_g, &new_g, &on, None);
    assert_eq!(
        adopted.keys().cloned().collect::<BTreeSet<String>>(),
        ids(&[helper])
    );
    assert_eq!(adopted[helper].rule(), "2:same_dir");
    assert_eq!(adopted[helper].leaf_path(), p(&["core", "api"]).as_slice());
    assert!(!adopted[helper].deleted);
    let rep = &reports[&p(&["core", "api"])];
    assert_eq!(rep.own, strs(&[helper]));
    let mut expected_adopted: IndexMap<String, String> = IndexMap::new();
    expected_adopted.insert(helper.to_string(), "2:same_dir".to_string());
    assert_eq!(rep.adopted, expected_adopted);
    assert_eq!(rep.context, Vec::<String>::new()); // adopted ids are owned now, not context
    assert_eq!(active_set(&reports), vec![p(&["core", "api"])]);
    assert_eq!(rep.to_dict()["adopted"], json!({ helper: "2:same_dir" }));
}

#[test]
fn test_closure_rule_1_same_file() {
    let helper = "src/api/routes.py::helper"; // same file as HANDLE
    let (old_g, new_g) = _with_untracked_helper_default(helper);
    let (adopted, reports) = _reports_with_closure(&old_g, &new_g, &UpdateOptions::default(), None);
    assert_eq!(adopted[helper].rule(), "1:same_file");
    assert_eq!(adopted[helper].leaf_path(), p(&["core", "api"]).as_slice());
    assert_eq!(reports[&p(&["core", "api"])].own, strs(&[helper]));
}

#[test]
fn test_closure_rule_3_neighbour_majority() {
    let helper = "src/misc/util.py::helper"; // fresh dir, only neighbour is HANDLE
    let (old_g, new_g) = _with_untracked_helper(helper, &[REFRESH, helper], &[]);
    let (adopted, reports) = _reports_with_closure(&old_g, &new_g, &UpdateOptions::default(), None);
    assert_eq!(adopted[helper].rule(), "3:neighbor_majority");
    assert_eq!(adopted[helper].leaf_path(), p(&["core", "api"]).as_slice());
    assert_eq!(active_set(&reports), vec![p(&["core", "api"])]);
}

/// Fresh dir, no tracked neighbour, no routing agent: nothing adopts it and
/// no leaf is active; the change is recorded nowhere but the diff.
#[test]
fn test_closure_unplaced_stays_context() {
    let helper = "src/misc/util.py::helper";
    let (old_g, new_g) = _with_untracked_helper_default(helper);
    let (adopted, reports) = _reports_with_closure(&old_g, &new_g, &UpdateOptions::default(), None);
    assert_eq!(adopted, IndexMap::new());
    assert_eq!(active_set(&reports), Vec::<Path>::new());
    assert!(reports.values().all(|r| r.context.is_empty()));
}

/// The routing callable is asked for what rules 1-3 cannot place, with
/// purpose=ownership; a placed decision adopts, create/untracked do not.
#[test]
fn test_closure_rule_4_via_router() {
    let helper = "src/misc/util.py::helper";
    let other = "src/misc/other.py::other";
    let (mut old_g, mut new_g) = _with_untracked_helper_default(helper);

    old_g.insert(
        other.to_string(),
        node(
            other,
            "function",
            "def other():\n    return 1\n",
            &[],
            &[],
            &[],
        ),
    );
    new_g.insert(
        other.to_string(),
        node(
            other,
            "function",
            "def other():\n    return 2\n",
            &[],
            &[],
            &[],
        ),
    );
    // seen["orphans"], seen["purpose"]: missing until the router is called.
    let seen_orphans: RefCell<Option<Vec<String>>> = RefCell::new(None);
    let seen_purpose: RefCell<Option<Option<String>>> = RefCell::new(None);

    let mut router = |orphans: &[String],
                      context: &RoutingContext<'_>|
     -> Result<Vec<RoutingDecision>, Raised> {
        *seen_orphans.borrow_mut() = Some(orphans.to_vec());
        *seen_purpose.borrow_mut() = Some(context.purpose.map(str::to_string));
        let mut first = RoutingDecision::new(helper, RULE_AGENT, Some(p(&["core", "auth"])));
        first.detail = "auth page covers it".to_string();
        let mut second = RoutingDecision::new(other, RULE_AGENT, Some(p(&["brand", "new"])));
        second.new_leaf = true;
        Ok(vec![first, second])
    };

    let (adopted, reports) = _reports_with_closure(
        &old_g,
        &new_g,
        &UpdateOptions::default(),
        Some(&mut router as OrphanRouter<'_>),
    );
    let orphans = seen_orphans
        .borrow()
        .clone()
        .expect("the router was called");
    assert_eq!(set_of(&orphans), ids(&[helper, other]));
    assert_eq!(
        seen_purpose
            .borrow()
            .clone()
            .expect("the router was called"),
        Some("ownership".to_string())
    );
    assert_eq!(
        adopted.keys().cloned().collect::<BTreeSet<String>>(),
        ids(&[helper])
    );
    assert_eq!(adopted[helper].rule(), RULE_AGENT);
    assert_eq!(reports[&p(&["core", "auth"])].own, strs(&[helper]));
    let mut expected_adopted: IndexMap<String, String> = IndexMap::new();
    expected_adopted.insert(helper.to_string(), RULE_AGENT.to_string());
    assert_eq!(reports[&p(&["core", "auth"])].adopted, expected_adopted);
    assert_eq!(active_set(&reports), vec![p(&["core", "auth"])]);
    // rung 1 never asks
    let (adopted, reports) = _reports_with_closure(
        &old_g,
        &new_g,
        &rung("1"),
        Some(&mut router as OrphanRouter<'_>),
    );
    assert_eq!(adopted, IndexMap::new());
    assert_eq!(active_set(&reports), Vec::<Path>::new());
}

#[test]
fn test_closure_deleted_untracked_uses_old_graph() {
    let helper = "src/api/routes.py::helper";
    let mut old_g = graph_r1();
    old_g.insert(
        helper.to_string(),
        node(
            helper,
            "function",
            "def helper():\n    return 1\n",
            &[],
            &[],
            &[],
        ),
    );
    let new_g = graph_r1();
    let (adopted, reports) = _reports_with_closure(&old_g, &new_g, &UpdateOptions::default(), None);
    assert!(adopted[helper].deleted);
    assert_eq!(adopted[helper].rule(), "1:same_file");
    assert_eq!(reports[&p(&["core", "api"])].own, strs(&[helper]));
    assert_eq!(adopted[helper].to_dict()["deleted"], json!(true));
}
