//! `codewiki/src/be/dependency_analyzer/ast_parser.py`: `DependencyParser`, from a folder to the
//! components of the dependency graph, and the graph's JSON file.

use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::analysis::analysis_service::AnalysisService;
use crate::analysis::analysis::call_graph_analyzer::CallGraphResult;
use crate::analysis::analyzers::artifact::ArtifactOptions;
use crate::analysis::models::Node;
use crate::analysis::utils::file_selection::CodeFile;
use crate::analysis::utils::security::safe_open_text;
use crate::py;
use crate::py::exceptions::AnyError;
use crate::py::json::DumpOptions;
use crate::py::logging::{Logger, DEBUG};

/// The module sets its logger to DEBUG at import.
static LOGGER: Logger = Logger::with_level("codewiki.src.be.dependency_analyzer.ast_parser", DEBUG);

/// `DependencyParser`: from a folder to the components of the graph.
pub struct DependencyParser {
    pub artifact_options: Option<ArtifactOptions>,
    /// Set by `parse_repository` (the call graph's `artifact_index`); None without the artifact pass.
    pub artifact_index: Option<Map<String, Value>>,
    /// `os.path.abspath(repo_path)` (`py::path::abspath`).
    pub repo_path: String,
    pub components: IndexMap<String, Node>,
    /// Module names seen (only their count is logged).
    pub modules: BTreeSet<String>,
    pub include_patterns: Option<Vec<String>>,
    pub exclude_patterns: Option<Vec<String>>,
    pub use_gitignore: bool,
    pub analysis_service: AnalysisService,
}

impl DependencyParser {
    /// Python's defaults are `None, None, true, None`.
    pub fn new(
        repo_path: &str,
        include_patterns: Option<Vec<String>>,
        exclude_patterns: Option<Vec<String>>,
        use_gitignore: bool,
        artifact_options: Option<ArtifactOptions>,
    ) -> DependencyParser {
        DependencyParser {
            artifact_options,
            artifact_index: None,
            repo_path: py::path::abspath(repo_path),
            components: IndexMap::new(),
            modules: BTreeSet::new(),
            include_patterns,
            exclude_patterns,
            use_gitignore,
            analysis_service: AnalysisService::new(),
        }
    }

    /// Structure, call graph, `build_components_from_analysis`, `retain_symbol_free_files`; returns
    /// `&self.components` (Python returns the same dict). `filtered_folders` is not read.
    /// One frame (18 under `generate`). Err: whatever the services return.
    pub fn parse_repository(
        &mut self,
        _filtered_folders: Option<&[String]>,
    ) -> Result<&IndexMap<String, Node>, AnyError> {
        py::recursion::frame(|| self.parse_repository_body())?;
        Ok(&self.components)
    }

    fn parse_repository_body(&mut self) -> Result<(), AnyError> {
        LOGGER.debug(&format!("Parsing repository at {}", self.repo_path));

        if let Some(patterns) = self.include_patterns.as_deref().filter(|p| !p.is_empty()) {
            LOGGER.info(&format!(
                "Using custom include patterns: {}",
                py::fmt::repr_str_list(patterns)
            ));
        }
        if let Some(patterns) = self.exclude_patterns.as_deref().filter(|p| !p.is_empty()) {
            LOGGER.info(&format!(
                "Using custom exclude patterns: {}",
                py::fmt::repr_str_list(patterns)
            ));
        }

        let structure_result = self.analysis_service.analyze_structure(
            &self.repo_path,
            self.include_patterns.as_deref(),
            self.exclude_patterns.as_deref(),
            self.use_gitignore,
        )?;

        let call_graph_result = self.analysis_service.analyze_call_graph(
            &structure_result.file_tree,
            &self.repo_path,
            self.artifact_options.as_ref(),
        )?;
        self.artifact_index = call_graph_result.artifact_index.clone();

        self.build_components_from_analysis(&call_graph_result);
        self.retain_symbol_free_files(&call_graph_result.source_files);

        LOGGER.debug(&format!(
            "Found {} components across {} modules",
            self.components.len(),
            self.modules.len()
        ));
        Ok(())
    }

    /// Inside (`_retain_symbol_free_files`): a `{path}::__file__` component of type "file" for each
    /// source file that no non-artifact component covers; a file `safe_open_text` refuses is a warning.
    pub fn retain_symbol_free_files(&mut self, source_files: &[CodeFile]) {
        // An artifact head (e.g. setup.py) may be capped: it does not stand in for the full source of
        // a supported code file without symbols.
        let mut covered: HashSet<String> = self
            .components
            .values()
            .filter(|node| node.component_type != "artifact")
            .map(|node| node.relative_path.clone())
            .collect();
        for info in source_files {
            let relative = &info.path;
            if covered.contains(relative) {
                continue;
            }
            // str(Path(repo_path) / relative)
            let full_path = py::path::pure(&py::path::join(&self.repo_path, &[relative]));
            let source = match safe_open_text(&self.repo_path, &full_path) {
                Ok(source) => source,
                Err(exc) => {
                    LOGGER.warning(&format!("Cannot retain source file {relative}: {exc}"));
                    continue;
                }
            };
            let cid = format!("{relative}::__file__");
            let end_line = py::text::splitlines(&source, false).len() as i64;
            let mut node = Node::new(cid.clone(), "__file__", "file", full_path, relative.clone());
            node.source_code = Some(source);
            node.start_line = 1;
            node.end_line = end_line;
            node.language = Some(info.language.clone());
            self.components.insert(cid, node);
            self.modules.insert(relative.clone());
            covered.insert(relative.clone());
            LOGGER.info(&format!(
                "Retained source file without indexed symbols: {relative}"
            ));
        }
    }

    /// Inside (`_build_components_from_analysis`): a NEW node per function of `result.functions`
    /// (copy rules of the parent's plan, note 1), the modules, then one `depends_on` edge per
    /// relationship whose caller and callee are found (callee by id map, else by first name match).
    pub fn build_components_from_analysis(&mut self, result: &CallGraphResult) {
        let mut component_id_mapping: HashMap<String, String> = HashMap::new();

        for func in &result.functions {
            let component_id = &func.id;
            if component_id.is_empty() {
                continue;
            }

            let node = Node {
                id: component_id.clone(),
                name: func.name.clone(),
                component_type: func.component_type.clone(),
                file_path: func.file_path.clone(),
                relative_path: func.relative_path.clone(),
                depends_on: BTreeSet::new(),
                source_code: func.source_code.clone(),
                start_line: func.start_line,
                end_line: func.end_line,
                has_docstring: func.has_docstring,
                docstring: func.docstring.clone(),
                parameters: func.parameters.clone(),
                node_type: func.node_type.clone(),
                base_classes: func.base_classes.clone(),
                class_name: func.class_name.clone(),
                display_name: func.display_name.clone(),
                component_id: Some(component_id.clone()),
                language: func.language.clone(),
                qualified_name: None,
                artifact_class: func.artifact_class.clone(),
            };
            self.components.insert(component_id.clone(), node);

            component_id_mapping.insert(component_id.clone(), component_id.clone());
            let legacy_id = format!("{}:{}", func.file_path, func.name);
            if legacy_id != *component_id {
                component_id_mapping.insert(legacy_id, component_id.clone());
            }

            if let Some((file_path_part, _)) = component_id.split_once("::") {
                if !file_path_part.is_empty() {
                    self.modules.insert(file_path_part.to_string());
                }
            } else if let Some((module_path, _)) = component_id.rsplit_once('.') {
                if !module_path.is_empty() {
                    self.modules.insert(module_path.to_string());
                }
            }
        }

        // The first component (map order) of each name: the source's scan by name, done once.
        let mut first_by_name: HashMap<&str, &str> = HashMap::new();
        for (comp_id, comp_node) in &self.components {
            first_by_name
                .entry(comp_node.name.as_str())
                .or_insert(comp_id.as_str());
        }

        let mut edges: Vec<(String, String)> = Vec::new();
        for rel in &result.relationships {
            let caller_component_id = component_id_mapping.get(&rel.caller);
            let callee_component_id = component_id_mapping
                .get(&rel.callee)
                .map(String::as_str)
                .or_else(|| first_by_name.get(rel.callee.as_str()).copied());

            if let (Some(caller), Some(callee)) = (caller_component_id, callee_component_id) {
                if self.components.contains_key(caller) {
                    edges.push((caller.clone(), callee.to_string()));
                }
            }
        }

        for (caller, callee) in edges {
            if let Some(node) = self.components.get_mut(&caller) {
                node.depends_on.insert(callee);
            }
        }
    }

    /// The components as one JSON object (id -> `Node::model_dump()`), written with
    /// `json.dump(.., indent=2, ensure_ascii=False)` into a UTF-8 file after making its folder.
    /// Returns the object. Err: `OsError`, or `UnicodeEncodeError` for a name that is not UTF-8.
    pub fn save_dependency_graph(&self, output_path: &str) -> Result<Value, AnyError> {
        let mut result = Map::new();
        for (component_id, component) in &self.components {
            result.insert(component_id.clone(), component.model_dump());
        }
        let result = Value::Object(result);

        let dir_name = py::path::dirname(output_path);
        if !dir_name.is_empty() {
            py::fs::makedirs(&py::path::from_text(&dir_name), true)?;
        }

        py::json::dump_to_file(
            &py::path::from_text(output_path),
            &result,
            &DumpOptions::indent(2).unicode(),
        )?;

        LOGGER.debug(&format!(
            "Saved {} components to {}",
            self.components.len(),
            output_path
        ));
        Ok(result)
    }
}
