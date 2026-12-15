//! Component-level incremental updater (Contribution 3).
//!
//! Given the graph, module tree, and pages left behind by a previous build, and the fresh code graph of
//! the new revision, this module diffs the two graphs (`graph_diff`), repairs the module tree
//! (`tree_repair`), builds a change report per leaf module (`change_report`), decides whether an
//! incremental update is worth doing (`change_report::fallback_ratios`), runs one editing agent per
//! active leaf (`leaf_agent`), then generates missing pages, scans for stale names and records every
//! decision (`orchestrator`, `stale_scan`, `record`).
//!
//! Rung 0 (the file-level cache check) is not here: it is in the `generate` command.
pub mod change_report;
pub mod graph_diff;
pub mod graph_store;
pub mod leaf_agent;
pub mod options;
pub mod orchestrator;
pub mod ownership;
pub mod pages;
pub mod prompts;
pub mod record;
pub mod reference_index;
pub mod routing;
pub mod stale_scan;
pub mod tree;
pub mod tree_repair;
pub mod verdicts;

pub use options::UpdateOptions;
