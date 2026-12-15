//! `codewiki/src/be/dependency_analyzer/dependency_graphs_builder.py`: `DependencyGraphBuilder`, the one
//! call the documentation generator and the MCP tool make to analyse a repository.

use indexmap::IndexMap;
use serde_json::Value;

use crate::analysis::analyzers::artifact::ArtifactOptions;
use crate::analysis::ast_parser::DependencyParser;
use crate::analysis::leaf_selection::{compute_valid_leaf_types, filter_leaf_nodes, ARTIFACT_TYPE};
use crate::analysis::models::Node;
use crate::analysis::topo_sort::{build_graph_from_components, get_leaf_nodes};
use crate::docgen::config::Config;
use crate::docgen::file_manager;
use crate::py;
use crate::py::exceptions::AnyError;
use crate::py::logging::Logger;

static LOGGER: Logger =
    Logger::new("codewiki.src.be.dependency_analyzer.dependency_graphs_builder");

/// The Python frames above `build_dependency_graph`'s body under `codewiki generate` (measured).
const BASE_FRAMES: usize = 17;

/// `DependencyGraphBuilder(config)`: keeps its own copy of the config and only reads it.
pub struct DependencyGraphBuilder {
    pub config: Config,
}

/// `os.path.basename(os.path.normpath(repo_path))` with each char that is not `str.isalnum` turned
/// into `_`.
fn sanitized_repo_name(repo_path: &str) -> String {
    let repo_name = py::path::basename(&py::path::normpath(repo_path));
    let mut buf = [0u8; 4];
    repo_name
        .chars()
        .map(|c| {
            if py::text::is_alnum(c.encode_utf8(&mut buf)) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `<dependency_graph_dir>/<name>_dependency_graph.json`.
fn dependency_graph_path(dependency_graph_dir: &str, repo_path: &str) -> String {
    let file_name = format!("{}_dependency_graph.json", sanitized_repo_name(repo_path));
    py::path::join(dependency_graph_dir, &[&file_name])
}

impl DependencyGraphBuilder {
    pub fn new(config: Config) -> DependencyGraphBuilder {
        DependencyGraphBuilder { config }
    }

    /// `(components, leaf_nodes)`: makes `dependency_graph_dir`, parses the repository with the
    /// config's patterns (an empty list counts as none), `use_gitignore` and artifact options,
    /// writes `<dependency_graph_dir>/<name>_dependency_graph.json` (`<name>`: the last part of
    /// `normpath(repo_path)`, each char that is not `str.isalnum` turned into `_`), with artifacts on
    /// writes `<output_dir>/artifact_index.json` when there is an index and logs the artifact count,
    /// then the leaf ids (`get_leaf_nodes`, filtered again by type), sorted.
    /// Holds `py::recursion::base(17)`. Err: the file manager's, the parser's, RecursionError.
    pub fn build_dependency_graph(
        &self,
    ) -> Result<(IndexMap<String, Node>, Vec<String>), AnyError> {
        let _base = py::recursion::base(BASE_FRAMES);
        let config = &self.config;

        file_manager::ensure_directory(&config.dependency_graph_dir)?;

        let graph_path = dependency_graph_path(&config.dependency_graph_dir, &config.repo_path);
        let include_patterns = config.include_patterns().filter(|v| !v.is_empty());
        let exclude_patterns = config.exclude_patterns().filter(|v| !v.is_empty());

        let artifact_options = ArtifactOptions {
            enabled: config.artifacts_enabled,
            token_budget: config.artifact_token_budget,
            with_prose: config.with_prose,
            exclude_patterns: config.artifact_exclude().unwrap_or_default(),
            ..Default::default()
        };
        let artifacts_enabled = artifact_options.enabled;

        let mut parser = DependencyParser::new(
            &config.repo_path,
            include_patterns,
            exclude_patterns,
            config.use_gitignore,
            Some(artifact_options),
        );

        parser.parse_repository(None)?;

        parser.save_dependency_graph(&graph_path)?;

        if artifacts_enabled {
            if let Some(index) = &parser.artifact_index {
                file_manager::save_json(
                    &Value::Object(index.clone()),
                    &py::path::join(&config.output_dir, &["artifact_index.json"]),
                )?;
            }
            let n_artifacts = parser
                .components
                .values()
                .filter(|c| c.component_type == ARTIFACT_TYPE)
                .count();
            if n_artifacts == 0 {
                LOGGER.warning(
                    "Artifact analysis is enabled but found no artifact files. If you passed \
                     --include, add artifact names (Dockerfile, Makefile, *.yml, pyproject.toml, \
                     ...) to the include patterns.",
                );
            } else {
                LOGGER.info(&format!(
                    "Artifact nodes in dependency graph: {n_artifacts}"
                ));
            }
        }

        let components = std::mem::take(&mut parser.components);

        let graph = build_graph_from_components(&components);

        let leaf_nodes = get_leaf_nodes(&graph, &components)?;

        // Keep only leaf ids that are components of a valid type (computed a second time, as the
        // source does: its info line can appear twice).
        let valid_types = compute_valid_leaf_types(&components);
        let keep_leaf_nodes = filter_leaf_nodes(&leaf_nodes, &components, &valid_types);

        Ok((components, keep_leaf_nodes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitized_repo_name() {
        // Recorded on the old code.
        let cases = [
            ("/x/my-repo.v2", "my_repo_v2"),
            ("/x/my repo/", "my_repo"),
            ("/x/caf\u{e9}\u{b2}", "caf\u{e9}\u{b2}"),
            ("/x/x\u{301}y", "x_y"),
            ("", "_"),
            ("/", ""),
        ];
        for (repo_path, expected) in cases {
            assert_eq!(
                sanitized_repo_name(repo_path),
                expected,
                "case {repo_path:?}"
            );
        }
        assert_eq!(
            dependency_graph_path("out/temp", "/x/my-repo.v2"),
            "out/temp/my_repo_v2_dependency_graph.json"
        );
    }
}
