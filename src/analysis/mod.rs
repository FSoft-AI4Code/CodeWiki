//! `codewiki.src.be.dependency_analyzer`: the code analysis pipeline.
//!
//! The wiring of the module (the package's `__init__.py`): module declarations and the names the
//! package exports.

pub mod analysis; // crate::analysis::analysis, the source's `analysis/` package
pub mod analyzers;
pub mod ast_parser;
pub mod dependency_graphs_builder;
pub mod leaf_selection;
pub mod models;
pub mod parse_timeout;
pub mod topo_sort;
pub mod utils;

pub use self::ast_parser::DependencyParser;
pub use self::dependency_graphs_builder::DependencyGraphBuilder;
pub use self::models::core::Node;
pub use self::topo_sort::{
    build_graph_from_components, dependency_first_dfs, get_leaf_nodes, resolve_cycles,
    topological_sort,
};
