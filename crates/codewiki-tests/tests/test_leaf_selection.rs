//! Translation of `tests/test_leaf_selection.py`: leaf-node identifier filtering.
//!
//! Covers filter_leaf_nodes: identifiers that merely contain a word like "invalid" must survive, while
//! strings that are not known component ids (error messages reaching leaf-node selection, malformed
//! entries) are dropped.

use std::collections::BTreeSet;

use codewiki::analysis::leaf_selection::filter_leaf_nodes;
use codewiki::analysis::models::core::Node;
use indexmap::IndexMap;

fn component(component_id: &str, component_type: &str) -> Node {
    let file_path = component_id.split("::").next().unwrap();
    Node::new(
        component_id,
        component_id.split("::").last().unwrap(),
        component_type,
        file_path,
        file_path,
    )
}

/// `_components(*ids)`: each a "function".
fn components(component_ids: &[&str]) -> IndexMap<String, Node> {
    component_ids
        .iter()
        .map(|cid| (cid.to_string(), component(cid, "function")))
        .collect()
}

fn function_only() -> BTreeSet<String> {
    ["function".to_string()].into_iter().collect()
}

#[test]
fn test_identifiers_containing_error_words_are_kept() {
    let components = components(&[
        "src/input.cpp::handleInvalidInput",
        "src/game.cpp::gameFailedCheck",
        "src/log.cpp::ErrorLog",
        "src/parser.cpp::parseExceptionTable",
    ]);

    let kept = filter_leaf_nodes(components.keys(), &components, &function_only());

    let kept: BTreeSet<String> = kept.into_iter().collect();
    let all: BTreeSet<String> = components.keys().cloned().collect();
    assert_eq!(kept, all);
}

#[test]
fn test_error_messages_are_dropped() {
    let components = components(&["src/player.cpp::playerMove"]);
    let candidates = [
        "src/player.cpp::playerMove",
        "Error: could not parse file",
        "invalid syntax at line 3",
        "Analysis failed for this component",
    ];

    let kept = filter_leaf_nodes(candidates, &components, &function_only());

    assert_eq!(kept, vec!["src/player.cpp::playerMove".to_string()]);
}

#[test]
fn test_unknown_and_malformed_entries_are_dropped() {
    let components = components(&["src/player.cpp::playerMove"]);
    // The source's list also holds `None`: a Rust list of texts has no place for a value that is not a
    // text (the signature takes `AsRef<str>` items), so that one entry is left out.
    let candidates = [
        "src/player.cpp::playerMove",
        "src/player.cpp::doesNotExist",
        "",
        "   ",
    ];

    let kept = filter_leaf_nodes(candidates, &components, &function_only());

    assert_eq!(kept, vec!["src/player.cpp::playerMove".to_string()]);
}

#[test]
fn test_components_of_other_types_are_dropped() {
    let mut components: IndexMap<String, Node> = IndexMap::new();
    components.insert(
        "src/game.cpp::runGame".into(),
        component("src/game.cpp::runGame", "function"),
    );
    components.insert(
        "src/game.h::GameState".into(),
        component("src/game.h::GameState", "struct"),
    );

    let kept = filter_leaf_nodes(components.keys(), &components, &function_only());

    assert_eq!(kept, vec!["src/game.cpp::runGame".to_string()]);
}
