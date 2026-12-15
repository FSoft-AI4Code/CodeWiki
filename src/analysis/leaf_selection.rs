//! `codewiki/src/be/dependency_analyzer/leaf_selection.py`: which component types can be leaves, and
//! the filter of the leaf ids.

use std::collections::BTreeSet;

use indexmap::IndexMap;

use crate::analysis::models::Node;
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.leaf_selection");

/// Below this many class/interface/struct components a repository counts as barely OOP.
pub const MIN_OOP_COMPONENTS: usize = 20;
/// OOP components under this share of OOP + function components: functions carry the design.
pub const OOP_MINORITY_RATIO: f64 = 0.2;
/// From this many candidate leaf nodes on, `get_leaf_nodes` keeps only true graph leaves.
pub const LEAF_REDUCTION_THRESHOLD: usize = 400;
/// `OOP_TYPES` (a set in Python, only asked `in` and copied into the result).
pub const OOP_TYPES: &[&str] = &["class", "interface", "struct"];
/// The component type of build, CI, container, manifest and config files.
pub const ARTIFACT_TYPE: &str = "artifact";

/// The OOP types and "artifact" always; "function" when there is no OOP component, or fewer than 20
/// and more functions than them, or functions exist and OOP is under 20 % of OOP + functions (then an
/// info line when OOP > 0). Only `component_type == "function"` counts as a function.
pub fn compute_valid_leaf_types(components: &IndexMap<String, Node>) -> BTreeSet<String> {
    let mut n_oop: usize = 0;
    let mut n_func: usize = 0;
    for comp in components.values() {
        if OOP_TYPES.contains(&comp.component_type.as_str()) {
            n_oop += 1;
        } else if comp.component_type == "function" {
            n_func += 1;
        }
    }

    let mut valid_types: BTreeSet<String> = OOP_TYPES.iter().map(|t| t.to_string()).collect();
    valid_types.insert(ARTIFACT_TYPE.to_string());
    let include_functions = n_oop == 0
        || (n_oop < MIN_OOP_COMPONENTS && n_func > n_oop)
        || (n_func > 0 && (n_oop as f64) / ((n_oop + n_func) as f64) < OOP_MINORITY_RATIO);
    if include_functions {
        valid_types.insert("function".to_string());
        if n_oop > 0 {
            LOGGER.info(&format!(
                "Including function components as leaf candidates: {n_oop} class/interface/struct \
                 components vs {n_func} functions \u{2014} functions carry most of this codebase."
            ));
        }
    }
    valid_types
}

/// The candidates that are ids of `components` with a type in `valid_types`, in the candidates' order.
/// Every other candidate gives the debug line `Skipping unknown leaf node identifier: '{id}'`.
/// (Python's list may also hold a value that is not a string; a Rust list cannot.)
pub fn filter_leaf_nodes<I, S>(
    leaf_nodes: I,
    components: &IndexMap<String, Node>,
    valid_types: &BTreeSet<String>,
) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut keep_leaf_nodes = Vec::new();
    for leaf_node in leaf_nodes {
        let leaf_node = leaf_node.as_ref();
        let Some(component) = components.get(leaf_node) else {
            LOGGER.debug(&format!(
                "Skipping unknown leaf node identifier: '{leaf_node}'"
            ));
            continue;
        };
        if valid_types.contains(&component.component_type) {
            keep_leaf_nodes.push(leaf_node.to_string());
        }
    }
    keep_leaf_nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component(component_id: &str, component_type: &str) -> Node {
        let file_path = component_id.split("::").next().unwrap_or("");
        let name = component_id.split("::").last().unwrap_or("");
        Node::new(component_id, name, component_type, file_path, file_path)
    }

    fn components(ids: &[&str]) -> IndexMap<String, Node> {
        ids.iter()
            .map(|id| (id.to_string(), component(id, "function")))
            .collect()
    }

    fn types(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_identifiers_containing_error_words_are_kept() {
        let comps = components(&[
            "src/input.cpp::handleInvalidInput",
            "src/game.cpp::gameFailedCheck",
            "src/log.cpp::ErrorLog",
            "src/parser.cpp::parseExceptionTable",
        ]);
        let kept = filter_leaf_nodes(comps.keys(), &comps, &types(&["function"]));
        let kept: BTreeSet<String> = kept.into_iter().collect();
        let all: BTreeSet<String> = comps.keys().cloned().collect();
        assert_eq!(kept, all);
    }

    #[test]
    fn test_error_messages_are_dropped() {
        let comps = components(&["src/player.cpp::playerMove"]);
        let candidates = [
            "src/player.cpp::playerMove",
            "Error: could not parse file",
            "invalid syntax at line 3",
            "Analysis failed for this component",
        ];
        let kept = filter_leaf_nodes(candidates, &comps, &types(&["function"]));
        assert_eq!(kept, vec!["src/player.cpp::playerMove".to_string()]);
    }

    #[test]
    fn test_unknown_and_malformed_entries_are_dropped() {
        let comps = components(&["src/player.cpp::playerMove"]);
        // Python's list also holds `None`; a Rust list of text cannot, the other four stay.
        let candidates = [
            "src/player.cpp::playerMove",
            "src/player.cpp::doesNotExist",
            "",
            "   ",
        ];
        let kept = filter_leaf_nodes(candidates, &comps, &types(&["function"]));
        assert_eq!(kept, vec!["src/player.cpp::playerMove".to_string()]);
    }

    #[test]
    fn test_components_of_other_types_are_dropped() {
        let mut comps = IndexMap::new();
        comps.insert(
            "src/game.cpp::runGame".to_string(),
            component("src/game.cpp::runGame", "function"),
        );
        comps.insert(
            "src/game.h::GameState".to_string(),
            component("src/game.h::GameState", "struct"),
        );
        let kept = filter_leaf_nodes(comps.keys(), &comps, &types(&["function"]));
        assert_eq!(kept, vec!["src/game.cpp::runGame".to_string()]);
    }

    #[test]
    fn test_compute_valid_leaf_types_thresholds() {
        // (classes, functions, "function" in the set): recorded on the old code.
        let cases: &[(usize, usize, bool)] = &[
            (0, 0, true),
            (1, 1, false),
            (1, 2, true),
            (19, 20, true),
            (19, 19, false),
            (20, 80, false),
            (20, 81, true),
            (25, 100, false),
            (25, 101, true),
            (5, 0, false),
        ];
        for &(n_oop, n_func, with_functions) in cases {
            let mut comps = IndexMap::new();
            for i in 0..n_oop {
                let id = format!("a.py::C{i}");
                comps.insert(id.clone(), component(&id, "class"));
            }
            for i in 0..n_func {
                let id = format!("a.py::f{i}");
                comps.insert(id.clone(), component(&id, "function"));
            }
            // A method does not count as a function.
            comps.insert("a.py::C.m".to_string(), component("a.py::C.m", "method"));
            let valid = compute_valid_leaf_types(&comps);
            let mut expected = types(&["class", "interface", "struct", "artifact"]);
            if with_functions {
                expected.insert("function".to_string());
            }
            assert_eq!(valid, expected, "case ({n_oop}, {n_func})");
        }
    }
}
