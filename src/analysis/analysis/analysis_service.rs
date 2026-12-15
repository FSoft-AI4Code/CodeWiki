//! `codewiki/src/be/dependency_analyzer/analysis/analysis_service.py`: structure and call-graph
//! analysis of a repository.

use serde_json::{Map, Value};

use crate::analysis::analysis::call_graph_analyzer::{CallGraphAnalyzer, CallGraphResult};
use crate::analysis::analysis::cloning::{cleanup_repository, clone_repository, parse_github_url};
use crate::analysis::analysis::repo_analyzer::{RepoAnalyzer, StructureResult};
use crate::analysis::analyzers::artifact::{analyze_artifacts, ArtifactOptions};
use crate::analysis::models::{AnalysisResult, Repository};
use crate::analysis::utils::file_selection::{is_skipped_source_file, CodeFile};
use crate::analysis::utils::security::{assert_safe_path, safe_open_text};
use crate::py;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::recursion;

static LOGGER: Logger =
    Logger::new("codewiki.src.be.dependency_analyzer.analysis.analysis_service");

/// `_get_supported_languages()`, in its order.
const SUPPORTED_LANGUAGES: [&str; 17] = [
    "python",
    "javascript",
    "typescript",
    "java",
    "csharp",
    "c",
    "cpp",
    "php",
    "ruby",
    "kotlin",
    "scala",
    "rust",
    "dart",
    "go",
    "zig",
    "lean",
    "vue",
];

/// The README names `_read_readme_file` tries, in order.
const README_NAMES: [&str; 4] = ["README.md", "README", "readme.md", "README.txt"];

/// `_filter_supported_languages`: the files whose language is one of the 17, in order.
fn supported_files(code_files: &[CodeFile]) -> Vec<CodeFile> {
    code_files
        .iter()
        .filter(|f| SUPPORTED_LANGUAGES.contains(&f.language.as_str()))
        .cloned()
        .collect()
}

/// `%s` of an optional list of str: `None` or `['a', 'b']`.
fn repr_optional_list(items: Option<&[String]>) -> String {
    items.map_or_else(|| "None".to_string(), py::fmt::repr_str_list)
}

/// `Path(text).exists()`
fn exists(path: &str) -> bool {
    std::fs::metadata(py::env::absolute(&py::path::from_text(path))).is_ok()
}

/// `d[key]` of a JSON dict: the value, or `KeyError`.
fn item<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a Value, AnyError> {
    map.get(key)
        .ok_or_else(|| BuiltinError::KeyError(key.to_string()).into())
}

/// (fixed) `AnalysisService`: one `CallGraphAnalyzer` and the cloned folders still to remove.
pub struct AnalysisService {
    pub call_graph_analyzer: CallGraphAnalyzer,
    pub temp_directories: Vec<String>,
}

impl Default for AnalysisService {
    fn default() -> AnalysisService {
        AnalysisService::new()
    }
}

/// `__del__`: `cleanup_all()`.
impl Drop for AnalysisService {
    fn drop(&mut self) {
        self.cleanup_all();
    }
}

impl AnalysisService {
    pub fn new() -> AnalysisService {
        AnalysisService {
            call_graph_analyzer: CallGraphAnalyzer::new(),
            temp_directories: Vec::new(),
        }
    }

    /// (fixed) `_analyze_structure`.
    pub fn analyze_structure(
        &self,
        repo_dir: &str,
        include_patterns: Option<&[String]>,
        exclude_patterns: Option<&[String]>,
        use_gitignore: bool,
    ) -> Result<StructureResult, AnyError> {
        recursion::frame(|| {
            LOGGER.debug(&format!(
                "Initializing RepoAnalyzer with include: {}, exclude: {}, use_gitignore: {}",
                repr_optional_list(include_patterns),
                repr_optional_list(exclude_patterns),
                if use_gitignore { "True" } else { "False" }
            ));
            let mut repo_analyzer = RepoAnalyzer::new(
                include_patterns.map(<[String]>::to_vec),
                exclude_patterns.map(<[String]>::to_vec),
                use_gitignore,
            );
            repo_analyzer.analyze_repository_structure(repo_dir)
        })
    }

    /// (fixed) `_analyze_call_graph`.
    pub fn analyze_call_graph(
        &mut self,
        file_tree: &Value,
        repo_dir: &str,
        artifact_options: Option<&ArtifactOptions>,
    ) -> Result<CallGraphResult, AnyError> {
        recursion::frame(|| {
            LOGGER.debug("Extracting code files from file tree...");
            let code_files = self.call_graph_analyzer.extract_code_files(file_tree)?;
            LOGGER.debug(&format!(
                "Found {} total code files. Filtering for supported languages.",
                code_files.len()
            ));
            let supported = self.filter_supported_languages(&code_files);
            LOGGER.debug(&format!("Analyzing {} supported files.", supported.len()));

            let mut result = self
                .call_graph_analyzer
                .analyze_code_files(&supported, repo_dir)?;
            // Keep readable source files even when their analyzer emits no symbol; explicit
            // analyzer exclusions must not be resurrected as file nodes.
            result.source_files = supported
                .iter()
                .filter(|info| !is_skipped_source_file(info, repo_dir))
                .cloned()
                .collect();
            result.call_graph.insert(
                "supported_languages".into(),
                Value::from(self.get_supported_languages()),
            );
            let unsupported = code_files.len() as i64 - supported.len() as i64;
            result
                .call_graph
                .insert("unsupported_files".into(), Value::from(unsupported));

            if let Some(options) = artifact_options.filter(|o| o.enabled) {
                let artifacts =
                    analyze_artifacts(Some(file_tree), repo_dir, &result.functions, Some(options))?;
                let artifact_nodes = artifacts.nodes.len();
                result.functions.extend(artifacts.nodes);
                result.relationships.extend(artifacts.relationships);
                result.artifact_index = Some(artifacts.index);
                result
                    .call_graph
                    .insert("artifact_nodes".into(), Value::from(artifact_nodes));
            }
            Ok(result)
        })
    }

    /// `analyze_local_repository`.
    pub fn analyze_local_repository(
        &mut self,
        repo_path: &str,
        max_files: usize,
        languages: Option<&[String]>,
        use_gitignore: bool,
    ) -> Result<Map<String, Value>, AnyError> {
        self.local_repository(repo_path, max_files, languages, use_gitignore)
            .map_err(|e| {
                LOGGER.exception("Local repository analysis failed", &*e);
                BuiltinError::RuntimeError(format!("Analysis failed: {e}")).into()
            })
    }

    /// The `try` body of `analyze_local_repository`.
    fn local_repository(
        &mut self,
        repo_path: &str,
        max_files: usize,
        languages: Option<&[String]>,
        use_gitignore: bool,
    ) -> Result<Map<String, Value>, AnyError> {
        LOGGER.debug(&format!("Analyzing local repository at {repo_path}"));
        let mut repo_analyzer = RepoAnalyzer::new(None, None, use_gitignore);
        let structure_result = repo_analyzer.analyze_repository_structure(repo_path)?;
        let mut code_files = self
            .call_graph_analyzer
            .extract_code_files(&structure_result.file_tree)?;
        if let Some(languages) = languages.filter(|l| !l.is_empty()) {
            code_files.retain(|f| languages.contains(&f.language));
        }
        if code_files.len() > max_files {
            code_files.truncate(max_files);
            LOGGER.debug(&format!("Limited analysis to {max_files} files"));
        }
        LOGGER.debug(&format!("Analyzing {} files", code_files.len()));
        let result = self
            .call_graph_analyzer
            .analyze_code_files(&code_files, repo_path)?;

        let mut summary = Map::new();
        summary.insert("total_files".into(), Value::from(code_files.len()));
        summary.insert("total_nodes".into(), Value::from(result.functions.len()));
        summary.insert(
            "total_relationships".into(),
            Value::from(result.relationships.len()),
        );
        let mut out = Map::new();
        out.insert(
            "nodes".into(),
            Value::Array(result.functions.iter().map(|n| n.model_dump()).collect()),
        );
        out.insert(
            "relationships".into(),
            Value::Array(
                result
                    .relationships
                    .iter()
                    .map(|r| r.model_dump())
                    .collect(),
            ),
        );
        out.insert("summary".into(), Value::Object(summary));
        Ok(out)
    }

    /// Clone, analyse, read the README, remove the clone.
    pub fn analyze_repository_full(
        &mut self,
        github_url: &str,
        include_patterns: Option<&[String]>,
        exclude_patterns: Option<&[String]>,
        use_gitignore: bool,
    ) -> Result<AnalysisResult, AnyError> {
        let mut temp_dir: Option<String> = None;
        let outcome = self.repository_full(
            github_url,
            include_patterns,
            exclude_patterns,
            use_gitignore,
            &mut temp_dir,
        );
        outcome.map_err(|e| {
            LOGGER.exception("Analysis failed", &*e);
            match temp_dir {
                // `Path(None)` in the source's arm
                None => BuiltinError::TypeError(
                    "argument should be a str or an os.PathLike object where __fspath__ returns a str, not 'NoneType'"
                        .into(),
                )
                .into(),
                Some(dir) => {
                    if exists(&dir) {
                        self.cleanup_repository(&dir);
                    }
                    BuiltinError::RuntimeError(format!("Repository analysis failed: {e}")).into()
                }
            }
        })
    }

    /// The `try` body of `analyze_repository_full`; `temp_dir` is set once the clone is made.
    fn repository_full(
        &mut self,
        github_url: &str,
        include_patterns: Option<&[String]>,
        exclude_patterns: Option<&[String]>,
        use_gitignore: bool,
        temp_dir: &mut Option<String>,
    ) -> Result<AnalysisResult, AnyError> {
        LOGGER.debug(&format!("Starting full analysis of {github_url}"));
        let dir = self.clone_repository(github_url)?;
        *temp_dir = Some(dir.clone());
        let repo_info = parse_github_url(github_url);

        LOGGER.debug("Analyzing repository file structure...");
        let structure_result =
            self.analyze_structure(&dir, include_patterns, exclude_patterns, use_gitignore)?;
        LOGGER.debug(&format!(
            "Found {} files to analyze.",
            py::fmt::str_value(item(&structure_result.summary, "total_files")?)
        ));

        LOGGER.debug("Starting call graph analysis...");
        let call_graph_result = self.analyze_call_graph(&structure_result.file_tree, &dir, None)?;
        LOGGER.debug(&format!(
            "Call graph analysis complete. Found {} functions.",
            py::fmt::str_value(item(&call_graph_result.call_graph, "total_functions")?)
        ));

        let readme_content = self.read_readme_file(&dir);

        let text = |key: &str| -> Result<String, AnyError> {
            Ok(py::fmt::str_value(item(&repo_info, key)?))
        };
        let mut summary = structure_result.summary.clone();
        for (key, value) in &call_graph_result.call_graph {
            summary.insert(key.clone(), value.clone());
        }
        summary.insert("analysis_type".into(), Value::from("full"));
        let languages_found = item(&call_graph_result.call_graph, "languages_found")?.clone();
        summary.insert("languages_analyzed".into(), languages_found);
        let file_tree = match structure_result.file_tree {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let analysis_result = AnalysisResult {
            repository: Repository {
                url: text("url")?,
                name: text("name")?,
                clone_path: dir.clone(),
                analysis_id: format!("{}-{}", text("owner")?, text("name")?),
            },
            functions: call_graph_result.functions,
            relationships: call_graph_result.relationships,
            file_tree,
            summary,
            visualization: call_graph_result.visualization,
            readme_content,
        };

        LOGGER.debug(&format!(
            "Cleaning up temporary repository directory: {dir}"
        ));
        self.cleanup_repository(&dir);
        LOGGER.debug(&format!(
            "Analysis completed: {} functions found",
            py::fmt::str_value(item(&analysis_result.summary, "total_functions")?)
        ));
        Ok(analysis_result)
    }

    /// `analyze_repository_structure_only`.
    pub fn analyze_repository_structure_only(
        &mut self,
        github_url: &str,
        include_patterns: Option<&[String]>,
        exclude_patterns: Option<&[String]>,
        use_gitignore: bool,
    ) -> Result<Map<String, Value>, AnyError> {
        let mut temp_dir: Option<String> = None;
        let outcome = self.structure_only(
            github_url,
            include_patterns,
            exclude_patterns,
            use_gitignore,
            &mut temp_dir,
        );
        outcome.map_err(|e| {
            if let Some(dir) = temp_dir.filter(|d| !d.is_empty()) {
                self.cleanup_repository(&dir);
            }
            LOGGER.error(&format!("Structure analysis failed for {github_url}: {e}"));
            LOGGER.error(&format!("Traceback: {}", py::exceptions::format_exc(&*e)));
            BuiltinError::RuntimeError(format!("Structure analysis failed: {e}")).into()
        })
    }

    /// The `try` body of `analyze_repository_structure_only`.
    fn structure_only(
        &mut self,
        github_url: &str,
        include_patterns: Option<&[String]>,
        exclude_patterns: Option<&[String]>,
        use_gitignore: bool,
        temp_dir: &mut Option<String>,
    ) -> Result<Map<String, Value>, AnyError> {
        LOGGER.debug(&format!("Starting structure analysis of {github_url}"));
        let dir = self.clone_repository(github_url)?;
        *temp_dir = Some(dir.clone());
        let repo_info = parse_github_url(github_url);

        let structure_result =
            self.analyze_structure(&dir, include_patterns, exclude_patterns, use_gitignore)?;
        let mut file_summary = structure_result.summary;
        file_summary.insert("analysis_type".into(), Value::from("structure_only"));
        let mut result = Map::new();
        result.insert("repository".into(), Value::Object(repo_info));
        result.insert("file_tree".into(), structure_result.file_tree);
        result.insert("file_summary".into(), Value::Object(file_summary));

        self.cleanup_repository(&dir);
        let total_files = result
            .get("file_summary")
            .and_then(|s| s.get("total_files"))
            .ok_or_else(|| AnyError::from(BuiltinError::KeyError("total_files".into())))?;
        LOGGER.debug(&format!(
            "Structure analysis completed: {} files found",
            py::fmt::str_value(total_files)
        ));
        Ok(result)
    }

    /// `_clone_repository`: clone and remember the folder.
    fn clone_repository(&mut self, github_url: &str) -> Result<String, AnyError> {
        LOGGER.debug(&format!("Cloning {github_url}..."));
        let temp_dir = clone_repository(github_url)?;
        LOGGER.debug(&format!("Repository cloned to {temp_dir}"));
        self.temp_directories.push(temp_dir.clone());
        Ok(temp_dir)
    }

    /// `_read_readme_file`.
    pub fn read_readme_file(&self, repo_dir: &str) -> Option<String> {
        let base = py::path::pure(repo_dir);
        for name in README_NAMES {
            let p = py::path::pure(&py::path::join(&base, &[name]));
            if !exists(&p) {
                continue;
            }
            let read = assert_safe_path(&base, &p).and_then(|_| {
                LOGGER.debug(&format!("Found README file at {p}"));
                safe_open_text(&base, &p)
            });
            return match read {
                Ok(text) => Some(text),
                Err(e) => {
                    LOGGER.warning(&format!("Skipping unsafe/ unreadable README at {p}: {e}"));
                    None
                }
            };
        }
        LOGGER.debug("No README file found in repository root.");
        None
    }

    /// `_filter_supported_languages`.
    pub fn filter_supported_languages(&self, code_files: &[CodeFile]) -> Vec<CodeFile> {
        supported_files(code_files)
    }

    /// `_get_supported_languages`.
    pub fn get_supported_languages(&self) -> Vec<String> {
        SUPPORTED_LANGUAGES.iter().map(|l| l.to_string()).collect()
    }

    /// `_cleanup_repository`: remove the folder and forget it.
    fn cleanup_repository(&mut self, temp_dir: &str) {
        LOGGER.debug(&format!("Attempting to clean up {temp_dir}"));
        cleanup_repository(temp_dir);
        if let Some(i) = self.temp_directories.iter().position(|d| d == temp_dir) {
            self.temp_directories.remove(i);
        }
    }

    /// `cleanup_all()`.
    pub fn cleanup_all(&mut self) {
        for temp_dir in self.temp_directories.clone() {
            self.cleanup_repository(&temp_dir);
        }
    }
}

/// (inside) A new service, one `analyze_repository_full` call.
pub fn analyze_repository(
    github_url: &str,
    include_patterns: Option<&[String]>,
    exclude_patterns: Option<&[String]>,
    use_gitignore: bool,
) -> Result<AnalysisResult, AnyError> {
    let mut service = AnalysisService::new();
    service.analyze_repository_full(
        github_url,
        include_patterns,
        exclude_patterns,
        use_gitignore,
    )
}

/// (inside) A new service, one `analyze_repository_structure_only` call.
pub fn analyze_repository_structure_only(
    github_url: &str,
    include_patterns: Option<&[String]>,
    exclude_patterns: Option<&[String]>,
    use_gitignore: bool,
) -> Result<Map<String, Value>, AnyError> {
    let mut service = AnalysisService::new();
    service.analyze_repository_structure_only(
        github_url,
        include_patterns,
        exclude_patterns,
        use_gitignore,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, language: &str) -> CodeFile {
        CodeFile {
            path: path.to_string(),
            name: py::path::basename(path),
            extension: py::path::splitext(path).1,
            language: language.to_string(),
        }
    }

    #[test]
    fn test_filter_supported_languages_keeps_order() {
        let files = vec![
            file("b.py", "python"),
            file("a.md", "markdown"),
            file("c.vue", "vue"),
            file("d.lean", "lean"),
            file("e.swift", "swift"),
            file("f.h", "c"),
            file("g.rs", "rust"),
        ];
        let kept: Vec<String> = supported_files(&files)
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(kept, ["b.py", "c.vue", "d.lean", "f.h", "g.rs"]);
        assert!(supported_files(&[]).is_empty());
    }

    #[test]
    fn test_supported_language_list_order() {
        assert_eq!(
            SUPPORTED_LANGUAGES.join(","),
            "python,javascript,typescript,java,csharp,c,cpp,php,ruby,kotlin,scala,rust,dart,go,zig,lean,vue"
        );
    }
}
