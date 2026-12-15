//! `codewiki/src/be/dependency_analyzer/topo_sort.py`: the dependency graph, its cycles (Tarjan), the
//! source's sorts and the leaf ids.
//!
//! The sets of the source are walked sorted (`BTreeSet`), one of the orders Python can give. Every
//! function that the source makes recursive (directly or by calling one that is) counts Python frames
//! through `py::recursion::frame`, so a deep graph fails where Python fails.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use indexmap::IndexMap;

use crate::analysis::leaf_selection::{
    compute_valid_leaf_types, filter_leaf_nodes, ARTIFACT_TYPE, LEAF_REDUCTION_THRESHOLD,
};
use crate::analysis::models::Node;
use crate::py::exceptions::AnyError;
use crate::py::logging::Logger;
use crate::py::recursion;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.topo_sort");

/// `dict[str, set[str]]`: a node and the nodes it depends on. Keys in insertion order, each set sorted
/// (Python walks the sets in hash order, Rust sorted).
pub type Graph = IndexMap<String, BTreeSet<String>>;

/// The state of Tarjan's algorithm (the closure variables of `detect_cycles`).
struct Tarjan<'g> {
    graph: &'g Graph,
    index_counter: usize,
    index: HashMap<String, usize>,
    lowlink: HashMap<String, usize>,
    onstack: HashSet<String>,
    stack: Vec<String>,
    result: Vec<Vec<String>>,
}

impl Tarjan<'_> {
    /// `strongconnect(node)`: one Python frame per call.
    fn strongconnect(&mut self, node: &str) -> Result<(), AnyError> {
        recursion::frame(|| {
            self.index.insert(node.to_string(), self.index_counter);
            self.lowlink.insert(node.to_string(), self.index_counter);
            self.index_counter += 1;
            self.stack.push(node.to_string());
            self.onstack.insert(node.to_string());

            let graph = self.graph;
            if let Some(successors) = graph.get(node) {
                for successor in successors {
                    if !self.index.contains_key(successor) {
                        self.strongconnect(successor)?;
                        let low = self.lowlink[node].min(self.lowlink[successor.as_str()]);
                        self.lowlink.insert(node.to_string(), low);
                    } else if self.onstack.contains(successor) {
                        let low = self.lowlink[node].min(self.index[successor.as_str()]);
                        self.lowlink.insert(node.to_string(), low);
                    }
                }
            }

            if self.lowlink[node] == self.index[node] {
                let mut scc = Vec::new();
                while let Some(successor) = self.stack.pop() {
                    self.onstack.remove(&successor);
                    let done = successor == node;
                    scc.push(successor);
                    if done {
                        break;
                    }
                }
                if scc.len() > 1 {
                    self.result.push(scc);
                }
            }
            Ok(())
        })
    }
}

/// Tarjan's strongly connected components with more than one node, each in stack-pop order, in the
/// order they close. Keys walked in map order, successors sorted; a successor that is not a key has
/// none. Counts one Python frame for itself and one per `strongconnect` level.
/// Err: `BuiltinError::RecursionError("maximum recursion depth exceeded")`.
pub fn detect_cycles(graph: &Graph) -> Result<Vec<Vec<String>>, AnyError> {
    recursion::frame(|| {
        let mut state = Tarjan {
            graph,
            index_counter: 0,
            index: HashMap::new(),
            lowlink: HashMap::new(),
            onstack: HashSet::new(),
            stack: Vec::new(),
            result: Vec::new(),
        };
        for node in graph.keys() {
            if !state.index.contains_key(node) {
                state.strongconnect(node)?;
            }
        }
        Ok(state.result)
    })
}

/// A copy of the graph where, for each cycle, the first pair `cycle[j] -> cycle[j+1]` that is an edge
/// is removed (none may be). With no cycle: the graph as it is (cloned). Debug log lines as the source.
/// One frame. Err: RecursionError from `detect_cycles`.
pub fn resolve_cycles(graph: &Graph) -> Result<Graph, AnyError> {
    recursion::frame(|| {
        let cycles = detect_cycles(graph)?;

        if cycles.is_empty() {
            LOGGER.debug("No cycles detected in the dependency graph");
            return Ok(graph.clone());
        }

        LOGGER.debug(&format!(
            "Detected {} cycles in the dependency graph",
            cycles.len()
        ));

        let mut new_graph = graph.clone();
        for (i, cycle) in cycles.iter().enumerate() {
            LOGGER.debug(&format!("Cycle {}: {}", i + 1, cycle.join(" -> ")));
            for pair in cycle.windows(2) {
                let (current, next_node) = (&pair[0], &pair[1]);
                if let Some(deps) = new_graph.get_mut(current) {
                    if deps.contains(next_node) {
                        LOGGER.debug(&format!(
                            "Breaking cycle by removing dependency: {current} -> {next_node}"
                        ));
                        deps.remove(next_node);
                        break;
                    }
                }
            }
        }
        Ok(new_graph)
    })
}

/// The source's Kahn variant, quirks kept: the nodes taken, reversed; when not every key was taken
/// (any node with a dependency that is a key), the warning
/// `Topological sort failed: graph has cycles that weren't resolved` and the keys in map order.
/// One frame. Err: RecursionError.
pub fn topological_sort(graph: &Graph) -> Result<Vec<String>, AnyError> {
    recursion::frame(|| {
        let acyclic_graph = resolve_cycles(graph)?;

        // The source counts, for each node, the nodes that depend on it.
        let mut in_degree: IndexMap<&str, i64> = acyclic_graph
            .keys()
            .map(|node| (node.as_str(), 0))
            .collect();
        for dependencies in acyclic_graph.values() {
            for dep in dependencies {
                if let Some(count) = in_degree.get_mut(dep.as_str()) {
                    *count += 1;
                }
            }
        }

        let mut queue: VecDeque<&str> = in_degree
            .iter()
            .filter(|(_, degree)| **degree == 0)
            .map(|(node, _)| *node)
            .collect();
        let mut result: Vec<String> = Vec::new();

        while let Some(node) = queue.pop_front() {
            result.push(node.to_string());
            for (dependent, deps) in &acyclic_graph {
                if deps.contains(node) {
                    if let Some(count) = in_degree.get_mut(dependent.as_str()) {
                        *count -= 1;
                        if *count == 0 {
                            queue.push_back(dependent.as_str());
                        }
                    }
                }
            }
        }

        if result.len() != acyclic_graph.len() {
            LOGGER.warning("Topological sort failed: graph has cycles that weren't resolved");
            return Ok(acyclic_graph.keys().cloned().collect());
        }

        result.reverse();
        Ok(result)
    })
}

/// The state of `dependency_first_dfs`'s inner `dfs`.
struct Dfs<'g> {
    graph: &'g Graph,
    visited: HashSet<String>,
    result: Vec<String>,
}

impl Dfs<'_> {
    /// `dfs(node)`: one Python frame per call, also for a node already visited.
    fn dfs(&mut self, node: &str) -> Result<(), AnyError> {
        recursion::frame(|| {
            if self.visited.contains(node) {
                return Ok(());
            }
            self.visited.insert(node.to_string());
            let graph = self.graph;
            if let Some(deps) = graph.get(node) {
                for dep in deps {
                    self.dfs(dep)?;
                }
            }
            self.result.push(node.to_string());
            Ok(())
        })
    }
}

/// Depth-first from the roots (keys no node depends on) in sorted order, dependencies first and sorted;
/// dependencies that are not keys are in the result too; then the unvisited keys, sorted. With no root:
/// a warning and the first key only as start. One frame, and one per `dfs` call.
/// Err: RecursionError.
pub fn dependency_first_dfs(graph: &Graph) -> Result<Vec<String>, AnyError> {
    recursion::frame(|| {
        let acyclic_graph = resolve_cycles(graph)?;

        let has_incoming_edge: HashSet<&str> = acyclic_graph
            .values()
            .flat_map(|deps| deps.iter().map(String::as_str))
            .collect();

        let mut root_nodes: Vec<&str> = acyclic_graph
            .keys()
            .map(String::as_str)
            .filter(|node| !has_incoming_edge.contains(node))
            .collect();

        if root_nodes.is_empty() {
            LOGGER.warning("No root nodes found in the graph, using arbitrary starting point");
            root_nodes = acyclic_graph.keys().take(1).map(String::as_str).collect();
        }

        let mut state = Dfs {
            graph: &acyclic_graph,
            visited: HashSet::new(),
            result: Vec::new(),
        };

        root_nodes.sort();
        for root in root_nodes {
            state.dfs(root)?;
        }

        if state.result.len() != acyclic_graph.len() {
            let mut rest: Vec<&str> = acyclic_graph.keys().map(String::as_str).collect();
            rest.sort();
            for node in rest {
                if !state.visited.contains(node) {
                    state.dfs(node)?;
                }
            }
        }

        Ok(state.result)
    })
}

/// Each component (map order) and those ids of its `depends_on` that are keys of `components`.
pub fn build_graph_from_components(components: &IndexMap<String, Node>) -> Graph {
    let mut graph = Graph::new();
    for (comp_id, component) in components {
        let deps = graph.entry(comp_id.clone()).or_default();
        for dep_id in &component.depends_on {
            if components.contains_key(dep_id) {
                deps.insert(dep_id.clone());
            }
        }
    }
    graph
}

/// The leaf ids: every key, ids ending in `__init__` with each `.__init__` taken out, filtered by
/// `filter_leaf_nodes` with `compute_valid_leaf_types(components)`; at 400 or more, the dependencies
/// of every non-artifact node are taken out of the keys and the filter runs again. Sorted by code
/// point. `[]` with the warning `No leaf nodes found in the graph` when no key is left.
/// One frame (18 under `generate`). Err: RecursionError.
pub fn get_leaf_nodes(
    graph: &Graph,
    components: &IndexMap<String, Node>,
) -> Result<Vec<String>, AnyError> {
    recursion::frame(|| {
        let acyclic_graph = resolve_cycles(graph)?;

        let mut leaf_nodes: BTreeSet<String> = acyclic_graph.keys().cloned().collect();

        let valid_types = compute_valid_leaf_types(components);

        let concise_node = |leaf_nodes: &BTreeSet<String>| -> Vec<String> {
            let concise_leaf_nodes: BTreeSet<String> = leaf_nodes
                .iter()
                .map(|node| {
                    if node.ends_with("__init__") {
                        node.replace(".__init__", "")
                    } else {
                        node.clone()
                    }
                })
                .collect();
            filter_leaf_nodes(&concise_leaf_nodes, components, &valid_types)
        };

        let mut concise_leaf_nodes = concise_node(&leaf_nodes);
        if concise_leaf_nodes.len() >= LEAF_REDUCTION_THRESHOLD {
            let count_before = concise_leaf_nodes.len();
            LOGGER.info(&format!(
                "Leaf nodes are too many ({count_before} >= {LEAF_REDUCTION_THRESHOLD}); reducing to \
                 components that nothing else depends on."
            ));
            // Edges that start at an artifact node are references, not calls: they do not demote
            // the code component they point at.
            for (node, deps) in &acyclic_graph {
                if let Some(owner) = components.get(node) {
                    if owner.component_type == ARTIFACT_TYPE {
                        continue;
                    }
                }
                for dep in deps {
                    leaf_nodes.remove(dep);
                }
            }

            concise_leaf_nodes = concise_node(&leaf_nodes);
            LOGGER.info(&format!(
                "Reduced from {} to {} leaf nodes.",
                count_before,
                concise_leaf_nodes.len()
            ));
        }

        if leaf_nodes.is_empty() {
            LOGGER.warning("No leaf nodes found in the graph");
            return Ok(Vec::new());
        }

        Ok(concise_leaf_nodes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::logging;

    fn graph(edges: &[(&str, &[&str])]) -> Graph {
        edges
            .iter()
            .map(|(node, deps)| {
                (
                    node.to_string(),
                    deps.iter().map(|d| d.to_string()).collect(),
                )
            })
            .collect()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn chain(n: usize) -> Graph {
        (0..n)
            .map(|i| {
                let deps: BTreeSet<String> = if i + 1 < n {
                    [format!("n{}", i + 1)].into()
                } else {
                    BTreeSet::new()
                };
                (format!("n{i}"), deps)
            })
            .collect()
    }

    fn assert_recursion_error(err: AnyError) {
        assert_eq!(err.class_name(), "RecursionError");
        assert_eq!(err.to_string(), "maximum recursion depth exceeded");
    }

    #[test]
    fn test_detect_and_resolve_cycles_recorded_cases() {
        // a->{b,c}, b->{a}, c->{a,d}, d->{c}, e->{}
        let g = graph(&[
            ("a", &["b", "c"]),
            ("b", &["a"]),
            ("c", &["a", "d"]),
            ("d", &["c"]),
            ("e", &[]),
        ]);
        assert_eq!(
            detect_cycles(&g).unwrap(),
            vec![strings(&["d", "c", "b", "a"])]
        );
        let mut expected = g.clone();
        expected["d"].remove("c");
        assert_eq!(resolve_cycles(&g).unwrap(), expected);

        // a->{b,c}, b->{a}, c->{d}, d->{c}
        let g = graph(&[
            ("a", &["b", "c"]),
            ("b", &["a"]),
            ("c", &["d"]),
            ("d", &["c"]),
        ]);
        assert_eq!(
            detect_cycles(&g).unwrap(),
            vec![strings(&["d", "c"]), strings(&["b", "a"])]
        );
        let mut expected = g.clone();
        expected["d"].remove("c");
        expected["b"].remove("a");
        assert_eq!(resolve_cycles(&g).unwrap(), expected);

        // a->{b,c}, b->{c}, c->{d}, d->{a}: no pair of the cycle is an edge, nothing removed.
        let g = graph(&[
            ("a", &["b", "c"]),
            ("b", &["c"]),
            ("c", &["d"]),
            ("d", &["a"]),
        ]);
        assert_eq!(
            detect_cycles(&g).unwrap(),
            vec![strings(&["d", "c", "b", "a"])]
        );
        assert_eq!(resolve_cycles(&g).unwrap(), g);

        // a->b->c->a: the cycle in pop order, nothing removed.
        let g = graph(&[("a", &["b"]), ("b", &["c"]), ("c", &["a"])]);
        assert_eq!(detect_cycles(&g).unwrap(), vec![strings(&["c", "b", "a"])]);
        assert_eq!(resolve_cycles(&g).unwrap(), g);

        // a<->b: b -> a goes.
        let g = graph(&[("a", &["b"]), ("b", &["a"])]);
        assert_eq!(detect_cycles(&g).unwrap(), vec![strings(&["b", "a"])]);
        assert_eq!(
            resolve_cycles(&g).unwrap(),
            graph(&[("a", &["b"]), ("b", &[])])
        );

        // A self-loop is not a cycle.
        let g = graph(&[("a", &["a"])]);
        assert!(detect_cycles(&g).unwrap().is_empty());
        assert_eq!(resolve_cycles(&g).unwrap(), g);

        // The log lines.
        let caplog = logging::capture();
        caplog.set_level(logging::DEBUG, "");
        let g = graph(&[("a", &["b"]), ("b", &["a"])]);
        resolve_cycles(&g).unwrap();
        resolve_cycles(&graph(&[("x", &[])])).unwrap();
        assert_eq!(
            caplog.messages(),
            strings(&[
                "Detected 1 cycles in the dependency graph",
                "Cycle 1: b -> a",
                "Breaking cycle by removing dependency: b -> a",
                "No cycles detected in the dependency graph",
            ])
        );
    }

    #[test]
    fn test_topological_sort_quirks() {
        let caplog = logging::capture();
        let g = graph(&[("a", &["b"]), ("b", &[])]);
        assert_eq!(topological_sort(&g).unwrap(), strings(&["a", "b"]));
        assert_eq!(
            caplog.messages(),
            strings(&["Topological sort failed: graph has cycles that weren't resolved"])
        );
        caplog.clear();

        let g = graph(&[("a", &[]), ("b", &[]), ("c", &[])]);
        assert_eq!(topological_sort(&g).unwrap(), strings(&["c", "b", "a"]));
        let g = graph(&[("a", &["zz"])]);
        assert_eq!(topological_sort(&g).unwrap(), strings(&["a"]));
        assert_eq!(
            topological_sort(&Graph::new()).unwrap(),
            Vec::<String>::new()
        );
        assert!(caplog.messages().is_empty());
    }

    #[test]
    fn test_dependency_first_dfs_recorded_cases() {
        let g = graph(&[
            ("a", &["b", "c"]),
            ("b", &["a"]),
            ("c", &["a", "d"]),
            ("d", &["c"]),
            ("e", &[]),
        ]);
        assert_eq!(
            dependency_first_dfs(&g).unwrap(),
            strings(&["e", "b", "d", "c", "a"])
        );
        let g = graph(&[
            ("a", &["b", "c"]),
            ("b", &["a"]),
            ("c", &["d"]),
            ("d", &["c"]),
        ]);
        assert_eq!(
            dependency_first_dfs(&g).unwrap(),
            strings(&["b", "d", "c", "a"])
        );
        let g = graph(&[("a", &["zz"])]);
        assert_eq!(dependency_first_dfs(&g).unwrap(), strings(&["zz", "a"]));
        let g = graph(&[("a", &["b"]), ("b", &["a"])]);
        assert_eq!(dependency_first_dfs(&g).unwrap(), strings(&["b", "a"]));

        // No root: the warning and the first key as start.
        let caplog = logging::capture();
        let g = graph(&[("a", &["b"]), ("b", &["c"]), ("c", &["a"])]);
        assert_eq!(dependency_first_dfs(&g).unwrap(), strings(&["c", "b", "a"]));
        assert_eq!(
            dependency_first_dfs(&Graph::new()).unwrap(),
            Vec::<String>::new()
        );
        let warning = "No root nodes found in the graph, using arbitrary starting point";
        assert_eq!(caplog.messages(), strings(&[warning, warning]));
    }

    fn class(id: &str) -> Node {
        Node::new(id, id, "class", "a.py", "a.py")
    }

    #[test]
    fn test_get_leaf_nodes_folds_init_and_reduces() {
        // Every `.__init__` is taken out of an id that ends with `__init__`.
        let mut comps = IndexMap::new();
        comps.insert("pkg.B".to_string(), class("pkg.B"));
        let mut init = class("pkg.__init__.B.__init__");
        init.component_type = "method".to_string();
        comps.insert(init.id.clone(), init);
        comps.insert("lib.py::__init__".to_string(), class("lib.py::__init__"));
        let g = build_graph_from_components(&comps);
        assert_eq!(
            get_leaf_nodes(&g, &comps).unwrap(),
            strings(&["lib.py::__init__", "pkg.B"])
        );

        // 400 classes with C001 -> C000 and an artifact -> C002: 401 candidates, reduced to 400.
        let caplog = logging::capture();
        let mut comps = IndexMap::new();
        for i in 0..400 {
            let id = format!("C{i:03}");
            comps.insert(id.clone(), class(&id));
        }
        comps["C001"].depends_on.insert("C000".to_string());
        let mut artifact = Node::new(
            "Dockerfile",
            "Dockerfile",
            "artifact",
            "Dockerfile",
            "Dockerfile",
        );
        artifact.depends_on.insert("C002".to_string());
        comps.insert("Dockerfile".to_string(), artifact);
        let g = build_graph_from_components(&comps);
        let leaves = get_leaf_nodes(&g, &comps).unwrap();
        let mut expected: Vec<String> = (1..400).map(|i| format!("C{i:03}")).collect();
        expected.push("Dockerfile".to_string());
        assert_eq!(leaves, expected);
        caplog.set_level(logging::INFO, "");
        caplog.clear();
        get_leaf_nodes(&g, &comps).unwrap();
        assert_eq!(
            caplog.messages(),
            strings(&[
                "Leaf nodes are too many (401 >= 400); reducing to components that nothing else depends on.",
                "Reduced from 401 to 400 leaf nodes.",
            ])
        );
        caplog.clear();

        // A ring of 400: no edge of the cycle is removed, every node is a dependency: nothing left.
        let mut comps = IndexMap::new();
        for i in 0..400 {
            let id = format!("C{i:03}");
            let mut node = class(&id);
            node.depends_on.insert(format!("C{:03}", (i + 1) % 400));
            comps.insert(id, node);
        }
        let g = build_graph_from_components(&comps);
        assert_eq!(get_leaf_nodes(&g, &comps).unwrap(), Vec::<String>::new());
        assert_eq!(
            caplog.messages(),
            strings(&[
                "Leaf nodes are too many (400 >= 400); reducing to components that nothing else depends on.",
                "Reduced from 400 to 0 leaf nodes.",
                "No leaf nodes found in the graph",
            ])
        );
        caplog.clear();

        // An empty graph.
        assert_eq!(
            get_leaf_nodes(&Graph::new(), &IndexMap::new()).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            caplog.messages(),
            strings(&["No leaf nodes found in the graph"])
        );
    }

    #[test]
    fn test_recursion_limit_matches_python() {
        {
            // Called from a helper at module level: 2 frames above.
            let _base = recursion::base(2);
            assert!(detect_cycles(&chain(997)).is_ok());
            assert_recursion_error(detect_cycles(&chain(998)).unwrap_err());
            assert!(resolve_cycles(&chain(996)).is_ok());
            assert_recursion_error(resolve_cycles(&chain(997)).unwrap_err());
            assert!(topological_sort(&chain(995)).is_ok());
            assert_recursion_error(topological_sort(&chain(996)).unwrap_err());
            assert!(dependency_first_dfs(&chain(995)).is_ok());
            assert_recursion_error(dependency_first_dfs(&chain(996)).unwrap_err());
        }
        {
            // Called from module level: 1 frame above.
            let _base = recursion::base(1);
            let comps = IndexMap::new();
            assert!(get_leaf_nodes(&chain(996), &comps).is_ok());
            assert_recursion_error(get_leaf_nodes(&chain(997), &comps).unwrap_err());
        }
    }
}
