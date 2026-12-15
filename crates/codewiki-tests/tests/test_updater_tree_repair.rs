//! Step 2 of the component-level updater: tree repair rules.
//! Translation of `tests/test_updater_tree_repair.py`.

mod updater_toy;

use std::collections::BTreeSet;

use codewiki::docgen::updater::graph_diff::diff_graphs;
use codewiki::docgen::updater::options::UpdateOptions;
use codewiki::docgen::updater::tree as T;
use codewiki::docgen::updater::tree::Path;
use codewiki::docgen::updater::tree_repair::{
    repair_tree, RoutingContext, RoutingDecision, RULE_AGENT, RULE_NEIGHBOR, RULE_SAME_DIR,
    RULE_SAME_FILE,
};
use codewiki::py::exceptions::Raised;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use updater_toy::{
    graph_r1, graph_r2, node, tracked_r2, tree_r1, HANDLE, OAUTH, PIPELINE, REFRESH, USER,
};

fn p(names: &[&str]) -> Path {
    names.iter().map(|s| s.to_string()).collect()
}

fn ids(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => panic!("not an object"),
    }
}

/// `x in value` for a JSON list.
fn has(list: &Value, item: &str) -> bool {
    list.as_array().expect("a list").iter().any(|v| v == item)
}

fn decisions(routing: &[RoutingDecision]) -> IndexMap<String, RoutingDecision> {
    routing
        .iter()
        .map(|x| (x.component_id.clone(), x.clone()))
        .collect()
}

#[test]
fn test_owner_map_uses_deepest_node_and_parents_keep_unions() {
    let owner = T::owner_map(&tree_r1());
    assert_eq!(owner[HANDLE], p(&["core", "api"]));
    assert_eq!(owner[USER], p(&["storage"]));
    assert_eq!(
        T::unit_paths(&tree_r1()),
        vec![
            p(&["core", "auth"]),
            p(&["core", "api"]),
            p(&["storage"]),
            p(&["pipeline"])
        ]
    );
}

#[test]
fn test_toy_repair() {
    let (old, new) = (graph_r1(), graph_r2());
    let d = diff_graphs(&old, &new, None);
    let r = repair_tree(
        &tree_r1(),
        &d,
        &new,
        &tracked_r2(),
        &UpdateOptions::default(),
        None,
    )
    .expect("repair");
    // storage lost its only component and is gone
    assert!(r.deleted_nodes.contains(&p(&["storage"])));
    assert!(!r.tree.contains_key("storage"));
    assert_eq!(r.removed, vec![(USER.to_string(), p(&["storage"]))]);
    // OAuthClient routed by rule 2 (same directory, one leaf) into auth and its ancestors
    let dec = decisions(&r.routing);
    assert_eq!(dec[OAUTH].rule, RULE_SAME_DIR);
    assert_eq!(dec[OAUTH].leaf_path, Some(p(&["core", "auth"])));
    assert!(has(
        &r.tree["core"]["children"]["auth"]["components"],
        OAUTH
    ));
    assert!(has(&r.tree["core"]["components"], OAUTH));
    assert_eq!(r.entered[&p(&["core", "auth"])], vec![OAUTH.to_string()]);
    // 1 of 4 is under the default third: not flagged
    assert_eq!(r.growth[&p(&["core", "auth"])], 0.25);
    assert_eq!(r.growth_flagged, Vec::<Path>::new());
    // source tree untouched
    assert!(tree_r1().contains_key("storage"));
}

#[test]
fn test_rule_1_same_file_wins() {
    let tree = tree_r1();
    let mut new = graph_r2();
    new.insert(
        "src/api/routes.py::other".to_string(),
        node(
            "src/api/routes.py::other",
            "function",
            "def other(): pass",
            &[],
            &[],
            &[],
        ),
    );
    let d = diff_graphs(&graph_r1(), &new, None);
    let mut tracked = tracked_r2();
    tracked.insert("src/api/routes.py::other".to_string());
    let r =
        repair_tree(&tree, &d, &new, &tracked, &UpdateOptions::default(), None).expect("repair");
    let dec = decisions(&r.routing);
    assert_eq!(dec["src/api/routes.py::other"].rule, RULE_SAME_FILE);
    assert_eq!(
        dec["src/api/routes.py::other"].leaf_path,
        Some(p(&["core", "api"]))
    );
}

#[test]
fn test_rule_3_neighbor_majority_and_orphan() {
    let tree = tree_r1();
    let mut new = graph_r2();
    let nb = "src/util/helper.py::Helper";
    new.insert(
        nb.to_string(),
        node(
            nb,
            "class",
            "class Helper: pass",
            &[],
            &[],
            &[REFRESH, HANDLE, PIPELINE],
        ),
    );
    let orphan = "src/misc/lonely.py::Lonely";
    new.insert(
        orphan.to_string(),
        node(orphan, "class", "class Lonely: pass", &[], &[], &[]),
    );
    let d = diff_graphs(&graph_r1(), &new, None);
    let mut tracked = tracked_r2();
    tracked.extend([nb.to_string(), orphan.to_string()]);
    // neighbours: refresh (auth), handle (api), Pipeline (pipeline) -> 1/3 each < 0.5 -> orphan
    let opts = UpdateOptions {
        tau_nb: 0.5,
        use_routing_agent: false,
        ..UpdateOptions::default()
    };
    let r = repair_tree(&tree, &d, &new, &tracked, &opts, None).expect("repair");
    assert_eq!(
        r.orphans.iter().cloned().collect::<BTreeSet<String>>(),
        ids(&[nb, orphan])
    );
    let opts2 = UpdateOptions {
        tau_nb: 0.3,
        use_routing_agent: false,
        ..UpdateOptions::default()
    };
    let r2 = repair_tree(&tree, &d, &new, &tracked, &opts2, None).expect("repair");
    let dec = decisions(&r2.routing);
    assert_eq!(dec[nb].rule, RULE_NEIGHBOR);
    assert_eq!(r2.orphans, vec![orphan.to_string()]);
}

#[test]
fn test_routing_agent_can_create_a_leaf() {
    let tree = tree_r1();
    let mut new = graph_r2();
    let (a, b) = ("src/misc/lonely.py::Lonely", "src/misc/lonely.py::Lonelier");
    new.insert(
        a.to_string(),
        node(a, "class", "class Lonely: pass", &[], &[], &[]),
    );
    new.insert(
        b.to_string(),
        node(b, "class", "class Lonelier: pass", &[], &[], &[]),
    );
    let d = diff_graphs(&graph_r1(), &new, None);

    let mut router =
        |orphans: &[String], _ctx: &RoutingContext<'_>| -> Result<Vec<RoutingDecision>, Raised> {
            Ok(orphans
                .iter()
                .map(|cid| {
                    let mut dec = RoutingDecision::new(cid, RULE_AGENT, Some(p(&["core", "misc"])));
                    dec.new_leaf = true;
                    dec.detail = "new subsystem".to_string();
                    dec
                })
                .collect())
        };

    let mut tracked = tracked_r2();
    tracked.extend([a.to_string(), b.to_string()]);
    let r = repair_tree(
        &tree,
        &d,
        &new,
        &tracked,
        &UpdateOptions::default(),
        Some(&mut router),
    )
    .expect("repair");
    assert_eq!(r.created_leaves, vec![p(&["core", "misc"])]);
    let misc: BTreeSet<String> = r.tree["core"]["children"]["misc"]["components"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|v| v.as_str().expect("an id").to_string())
        .collect();
    assert_eq!(misc, ids(&[a, b]));
    assert!(has(&r.tree["core"]["components"], a));
    assert_eq!(r.orphans, Vec::<String>::new());
    assert!(!r.growth_flagged.contains(&p(&["core", "misc"]))); // created leaves are not growth-flagged
}

#[test]
fn test_untracked_added_components_are_not_routed() {
    let new = graph_r2();
    let d = diff_graphs(&graph_r1(), &new, None);
    let mut tracked = tracked_r2();
    tracked.remove(OAUTH);
    let r = repair_tree(
        &tree_r1(),
        &d,
        &new,
        &tracked,
        &UpdateOptions::default(),
        None,
    )
    .expect("repair");
    let dec = decisions(&r.routing);
    assert_eq!(dec[OAUTH].leaf_path, None);
    assert_eq!(dec[OAUTH].rule, "untracked");
    assert!(!T::tracked_ids(&r.tree).contains(OAUTH));
}

#[test]
fn test_rename_rewrites_all_levels_and_agent_inserted_nodes_survive() {
    let mut tree = tree_r1();
    tree["core"]["children"]["auth"]["children"] = json!({
        "auth_tokens": {"components": [REFRESH], "children": {}}  // agent-inserted: no path
    });
    let old = graph_r1();
    let mut new = graph_r2();
    let moved = "src/auth/tokens.py::refresh";
    let body = old[REFRESH].source_code.clone().expect("source_code");
    new.insert(
        moved.to_string(),
        node(moved, "function", &body, &["self"], &[], &[]),
    ); // pure move
    new.shift_remove(REFRESH);
    let d = diff_graphs(
        &old,
        &new,
        Some(&UpdateOptions {
            tau_ren: 0.9,
            ..UpdateOptions::default()
        }),
    );
    let expected: IndexMap<String, String> = [(REFRESH.to_string(), moved.to_string())]
        .into_iter()
        .collect();
    assert_eq!(d.renamed, expected);
    let mut tracked = tracked_r2();
    tracked.remove(REFRESH);
    tracked.insert(moved.to_string());
    let r =
        repair_tree(&tree, &d, &new, &tracked, &UpdateOptions::default(), None).expect("repair");
    assert!(has(&r.tree["core"]["components"], moved));
    assert!(has(
        &r.tree["core"]["children"]["auth"]["components"],
        moved
    ));
    assert_eq!(
        r.tree["core"]["children"]["auth"]["children"]["auth_tokens"]["components"],
        json!([moved])
    );
    assert!(
        r.tree["core"]["children"]["auth"]["children"]["auth_tokens"]
            .get("path")
            .is_none()
    );
}

#[test]
fn test_prune_removes_parent_when_all_children_go() {
    let mut tree = obj(json!({
        "p": {
            "components": ["a.py::A"],
            "children": {"c": {"components": ["a.py::A"], "children": {}}},
        }
    }));
    T::remove_component(&mut tree, "a.py::A");
    let removed = T::prune_empty(&mut tree);
    assert_eq!(removed, vec![p(&["p", "c"]), p(&["p"])]);
    assert_eq!(tree, Map::new());
}

#[test]
fn test_growth_flag() {
    let tree = tree_r1();
    let mut new = graph_r2();
    let extra: Vec<String> = (0..3)
        .map(|i| format!("src/api/more{i}.py::M{i}"))
        .collect();
    for cid in &extra {
        let name = cid.split_once("::").unwrap().1;
        new.insert(
            cid.clone(),
            node(
                cid,
                "class",
                &format!("class {name}: pass"),
                &[],
                &[],
                &[HANDLE],
            ),
        );
    }
    let d = diff_graphs(&graph_r1(), &new, None);
    let mut tracked = tracked_r2();
    tracked.extend(extra.iter().cloned());
    let opts = UpdateOptions {
        tau_grow: 0.33,
        ..UpdateOptions::default()
    };
    let r = repair_tree(&tree, &d, &new, &tracked, &opts, None).expect("repair");
    assert!(r.growth_flagged.contains(&p(&["core", "api"])));
    assert_eq!(r.growth[&p(&["core", "api"])], 0.75);
}
