//! Reference index extraction and inverse lookup.
//! Translation of `tests/test_updater_reference_index.py`.

mod updater_toy;

use std::collections::BTreeSet;

use codewiki::docgen::updater::reference_index::{
    build_reference_index, inverse, load_reference_index, save_reference_index,
};
use updater_toy::{graph_r1, tree_r1, write_pages, REFRESH};

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn ids(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn test_links_ids_names() {
    let tmp = tempfile::tempdir().unwrap();
    write_pages(tmp.path(), None);
    let idx = build_reference_index(tmp.path().to_str().unwrap(), &graph_r1(), Some(&tree_r1()))
        .expect("index");
    assert_eq!(idx["api"]["links"], strs(&["auth"]));
    assert_eq!(idx["api"]["ids"], strs(&[REFRESH]));
    assert!(idx["api"]["names"].contains(&"refresh".to_string()));
    assert_eq!(idx["pipeline"]["links"], strs(&["auth"]));
    assert!(idx["pipeline"]["names"].contains(&"refresh".to_string()));
    assert_eq!(
        idx["overview"]["links"],
        strs(&["core", "pipeline", "storage"])
    );
    let inv = inverse(&idx);
    assert_eq!(inv["auth"], ids(&["api", "core", "pipeline"]));
    assert_eq!(inv[REFRESH], ids(&["api"]));
    assert!(inv.contains_key("User"));
    assert_eq!(inv["User"], ids(&["storage"]));
}

#[test]
fn test_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    write_pages(tmp.path(), None);
    let dir = tmp.path().to_str().unwrap();
    let idx = build_reference_index(dir, &graph_r1(), None).expect("index");
    save_reference_index(&idx, dir).expect("save");
    assert_eq!(load_reference_index(dir).expect("load"), Some(idx));
}
