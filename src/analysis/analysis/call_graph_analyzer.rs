//! `call_graph_analyzer.py`: runs one language analyzer per file and links the references.
//!
//! The source's `TimeoutError` and `timeout` (lines 37-71) are `crate::analysis::parse_timeout`. The
//! resolution part (indexes, the Dart / Go / Lean lookups, the external rules, the dedup) is the
//! private child module `resolution`.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::analysis::analyzers::dart_imports::DartDirective;
use crate::analysis::analyzers::go::GoPackageIndex;
use crate::analysis::analyzers::lean::{LeanFile, LeanScope};
use crate::analysis::analyzers::lean_resolution::LeanNameResolver;
use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult, FILE_TIMEOUT_SECONDS};
use crate::analysis::utils::external_symbols::CPP_STANDARD_HEADERS;
use crate::analysis::utils::file_selection::CodeFile;
use crate::analysis::utils::grammars::ensure_pack_grammars;
use crate::analysis::utils::patterns::CODE_EXTENSIONS;
use crate::analysis::utils::security::safe_open_text;
use crate::py;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::patch::Patch;

mod resolution;

static LOGGER: Logger =
    Logger::new("codewiki.src.be.dependency_analyzer.analysis.call_graph_analyzer");

/// The C++ signals of `_header_has_cpp_signal`.
static CPP_SIGNAL: LazyLock<py::re::Pattern> = LazyLock::new(|| {
    py::re::pattern(
        r"\b(?:namespace\s+[A-Za-z_{:]|class\s+[A-Za-z_]|template\s*<|typename\b|(?:public|private|protected)\s*:)",
        py::re::NONE,
    )
});

/// The extensions that make a repository C++ in `_route_contextual_headers`.
const CPP_EXTENSIONS: &[&str] = &[".cpp", ".cc", ".cxx", ".c++", ".hpp", ".hxx", ".h++"];

/// What `analyze_code_files` returns and `AnalysisService::analyze_call_graph` adds to.
#[derive(Debug, Clone, PartialEq)]
pub struct CallGraphResult {
    /// `"call_graph"`: free JSON.
    pub call_graph: Map<String, Value>,
    /// `"functions"`: every component, in the order found (then the artifact nodes).
    pub functions: Vec<Node>,
    /// `"relationships"`: resolved and unresolved references, without doubles.
    pub relationships: Vec<CallRelationship>,
    /// `"visualization"`.
    pub visualization: Map<String, Value>,
    /// `"source_files"`: set by `analyze_call_graph`; empty from `analyze_code_files`.
    pub source_files: Vec<CodeFile>,
    /// `"artifact_index"`: `None` when there was no artifact pass.
    pub artifact_index: Option<Map<String, Value>>,
}

/// `CallGraphAnalyzer`: runs one analyzer per file and links the references.
pub struct CallGraphAnalyzer {
    /// By id, in the order found; an id written again keeps its first place.
    pub functions: IndexMap<String, Node>,
    pub call_relationships: Vec<CallRelationship>,
    python_project_modules: BTreeSet<String>,
    python_external_import_roots: BTreeSet<String>,
    dart_directives: IndexMap<String, Vec<DartDirective>>,
    dart_visible: IndexMap<String, BTreeSet<String>>,
    dart_library_members: IndexMap<String, BTreeSet<String>>,
    dart_unscoped: bool,
    go_visible: IndexMap<String, BTreeSet<String>>,
    go_index: Option<GoPackageIndex>,
    lean_files: IndexMap<String, LeanFile>,
    lean_scopes: IndexMap<String, LeanScope>,
    lean_aliases: IndexMap<String, Vec<String>>,
    lean_private: BTreeSet<String>,
    lean_protected: BTreeSet<String>,
    lean_resolver: Option<LeanNameResolver>,
}

impl Default for CallGraphAnalyzer {
    fn default() -> CallGraphAnalyzer {
        CallGraphAnalyzer::new()
    }
}

/// Python's `type(v).__name__` of a JSON value.
fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `tree[key]` on a JSON value: `KeyError` for a missing key, `TypeError` for a value that is not a dict.
fn subscript<'a>(tree: &'a Value, key: &str) -> Result<&'a Value, AnyError> {
    match tree {
        Value::Object(map) => map
            .get(key)
            .ok_or_else(|| BuiltinError::KeyError(key.to_string()).into()),
        Value::Array(_) => Err(BuiltinError::TypeError(
            "list indices must be integers or slices, not str".to_string(),
        )
        .into()),
        Value::String(_) => Err(BuiltinError::TypeError(
            "string indices must be integers, not 'str'".to_string(),
        )
        .into()),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not subscriptable",
            py_type_name(other)
        ))
        .into()),
    }
}

/// `value.lower()`: `AttributeError` for a value that is not a str.
fn lower(value: &Value) -> Result<String, AnyError> {
    match value {
        Value::String(s) => Ok(s.to_lowercase()),
        other => Err(BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'lower'",
            py_type_name(other)
        ))
        .into()),
    }
}

/// The text a tree value stands for in a `CodeFile` field (`str(value)` for a value that is not a str).
fn field_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => py::fmt::str_value(other),
    }
}

/// `for child in value`: a list gives its items, a dict its keys, a str its characters.
fn py_iter(value: &Value) -> Result<Vec<Value>, AnyError> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::Object(map) => Ok(map.keys().map(|k| Value::String(k.clone())).collect()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not iterable",
            py_type_name(other)
        ))
        .into()),
    }
}

/// Python's truth test of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `Path(text).suffix.lower()`.
fn suffix_lower(text: &str) -> String {
    py::path::suffix(&py::path::from_text(text)).to_lowercase()
}

/// `CODE_EXTENSIONS.get(Path(file_path).suffix.lower())`.
fn language_of_path(file_path: &str) -> Option<String> {
    CODE_EXTENSIONS
        .get(suffix_lower(file_path).as_str())
        .map(|language| (*language).to_string())
}

/// `traverse(tree)` of `extract_code_files`: one Python frame per level.
fn traverse(tree: &Value, code_files: &mut Vec<CodeFile>) -> Result<(), AnyError> {
    py::recursion::frame(|| {
        let kind = subscript(tree, "type")?;
        if *kind == "file" {
            let ext = match tree.get("extension") {
                None => String::new(),
                Some(value) => lower(value)?,
            };
            if let Some(language) = CODE_EXTENSIONS.get(ext.as_str()) {
                let name = subscript(tree, "name")?;
                // `name = tree["name"].lower()`: the source skips no name (`any(.. for skip in [])`).
                lower(name)?;
                let path = subscript(tree, "path")?;
                code_files.push(CodeFile {
                    path: field_text(path),
                    name: field_text(name),
                    extension: ext,
                    language: (*language).to_string(),
                });
            }
        } else if *kind == "directory" {
            if let Some(children) = tree.get("children").filter(|children| truthy(children)) {
                match children {
                    Value::Array(items) => {
                        for child in items {
                            traverse(child, code_files)?;
                        }
                    }
                    other => {
                        for child in py_iter(other)? {
                            traverse(&child, code_files)?;
                        }
                    }
                }
            }
        }
        Ok(())
    })
}

impl CallGraphAnalyzer {
    /// Empty state; logs debug `CallGraphAnalyzer initialized.`.
    pub fn new() -> CallGraphAnalyzer {
        let analyzer = CallGraphAnalyzer {
            functions: IndexMap::new(),
            call_relationships: Vec::new(),
            python_project_modules: BTreeSet::new(),
            python_external_import_roots: BTreeSet::new(),
            dart_directives: IndexMap::new(),
            dart_visible: IndexMap::new(),
            dart_library_members: IndexMap::new(),
            dart_unscoped: false,
            go_visible: IndexMap::new(),
            go_index: None,
            lean_files: IndexMap::new(),
            lean_scopes: IndexMap::new(),
            lean_aliases: IndexMap::new(),
            lean_private: BTreeSet::new(),
            lean_protected: BTreeSet::new(),
            lean_resolver: None,
        };
        LOGGER.debug("CallGraphAnalyzer initialized.");
        analyzer
    }

    /// The whole pass over the files.
    pub fn analyze_code_files(
        &mut self,
        code_files: &[CodeFile],
        base_dir: &str,
    ) -> Result<CallGraphResult, AnyError> {
        py::recursion::frame(|| self.analyze_code_files_body(code_files, base_dir))
    }

    fn analyze_code_files_body(
        &mut self,
        code_files: &[CodeFile],
        base_dir: &str,
    ) -> Result<CallGraphResult, AnyError> {
        let total = code_files.len();
        LOGGER.debug(&format!("Starting analysis of {total} files"));
        LOGGER.info(&format!(
            "📊 Parsing {total} source files (this may take a few minutes)..."
        ));

        self.functions = IndexMap::new();
        self.call_relationships = Vec::new();
        let code_files = self.route_contextual_headers(code_files, base_dir);
        // Fail once, with a clear message, when a pack grammar cannot be downloaded.
        ensure_pack_grammars(code_files.iter().map(|f| f.language.as_str()))?;
        self.python_project_modules = Self::collect_python_modules(&code_files);
        self.python_external_import_roots = BTreeSet::new();
        self.dart_directives = IndexMap::new();
        self.dart_visible = IndexMap::new();
        self.dart_library_members = IndexMap::new();
        self.dart_unscoped = false;
        self.go_visible = IndexMap::new();
        self.go_index = None;
        self.reset_lean_state();

        let mut files_analyzed = 0usize;
        let mut files_failed = 0usize;
        let start_time = py::datetime::time();
        let step = std::cmp::max(1, total / 10);

        for (index, file_info) in code_files.iter().enumerate() {
            let idx = index + 1;
            let file_path = &file_info.path;
            if idx % step == 0 || idx <= 5 {
                let elapsed = py::datetime::time() - start_time;
                let rate = if elapsed > 0.0 {
                    idx as f64 / elapsed
                } else {
                    0.0
                };
                let remaining = if rate > 0.0 {
                    (total - idx) as f64 / rate
                } else {
                    0.0
                };
                LOGGER.info(&format!(
                    "  [{idx}/{total}] {file_path} ({elapsed:.1}s elapsed, ~{remaining:.1}s remaining)"
                ));
            }

            let outcome = match ANALYZE_CODE_FILE.get() {
                Some(patched) => patched(self, base_dir, file_info),
                None => {
                    self.analyze_code_file(base_dir, file_info);
                    Ok(())
                }
            };
            match outcome {
                Ok(()) => files_analyzed += 1,
                Err(e) => {
                    files_failed += 1;
                    let text = e.to_string();
                    LOGGER.warning(&format!(
                        "  ⚠️  [{idx}/{total}] Failed to analyze {file_path}: {}",
                        py::text::slice(&text, None, Some(100))
                    ));
                }
            }
        }

        let elapsed_time = py::datetime::time() - start_time;
        LOGGER.info(&format!(
            "✓ Analysis complete: {files_analyzed}/{total} files analyzed, {files_failed} failed, {} functions, {} relationships ({elapsed_time:.1}s)",
            self.functions.len(),
            self.call_relationships.len()
        ));

        if !self.dart_directives.is_empty() {
            self.build_dart_scopes(base_dir)?;
        }

        LOGGER.debug("Resolving call relationships");
        self.resolve_call_relationships()?;
        self.deduplicate_relationships();
        let visualization = self.generate_visualization_data();

        let languages_found: BTreeSet<&str> =
            code_files.iter().map(|f| f.language.as_str()).collect();
        let mut call_graph = Map::new();
        call_graph.insert("total_functions".into(), Value::from(self.functions.len()));
        call_graph.insert(
            "total_calls".into(),
            Value::from(self.call_relationships.len()),
        );
        call_graph.insert(
            "languages_found".into(),
            Value::Array(languages_found.into_iter().map(Value::from).collect()),
        );
        call_graph.insert("files_analyzed".into(), Value::from(files_analyzed));
        call_graph.insert(
            "analysis_approach".into(),
            Value::from("complete_unlimited"),
        );

        Ok(CallGraphResult {
            call_graph,
            functions: self.functions.values().cloned().collect(),
            relationships: self.call_relationships.clone(),
            visualization,
            source_files: Vec::new(),
            artifact_index: None,
        })
    }

    /// The files of the tree whose extension is a key of `CODE_EXTENSIONS`, in tree order.
    pub fn extract_code_files(&self, file_tree: &Value) -> Result<Vec<CodeFile>, AnyError> {
        py::recursion::frame(|| {
            let mut code_files = Vec::new();
            traverse(file_tree, &mut code_files)?;
            Ok(code_files)
        })
    }

    /// `_route_contextual_headers`: a `.h` file is C++ when its own text shows C++, or when the
    /// repository has C++ files and no `.c` file.
    fn route_contextual_headers(&self, code_files: &[CodeFile], base_dir: &str) -> Vec<CodeFile> {
        let has_cpp_files = code_files.iter().any(|file_info| {
            CPP_EXTENSIONS.contains(&file_info.extension.to_lowercase().as_str())
                || file_info.language == "cpp"
        });
        let has_c_files = code_files
            .iter()
            .any(|file_info| file_info.extension.to_lowercase() == ".c");

        code_files
            .iter()
            .map(|file_info| {
                let mut routed = file_info.clone();
                if routed.extension.to_lowercase() == ".h"
                    && (self.header_has_cpp_signal(base_dir, &routed.path)
                        || has_cpp_files && !has_c_files)
                {
                    routed.language = "cpp".to_string();
                }
                routed
            })
            .collect()
    }

    /// `_header_has_cpp_signal`: an unreadable file has no signal.
    fn header_has_cpp_signal(&self, base_dir: &str, relative_path: &str) -> bool {
        let base = py::path::pure(base_dir);
        let target = py::path::pure(&py::path::join(base_dir, &[relative_path]));
        let Ok(content) = safe_open_text(&base, &target) else {
            return false;
        };
        if CPP_SIGNAL.search(&content).is_some() {
            return true;
        }
        if content.contains("::") {
            return true;
        }
        CPP_STANDARD_HEADERS
            .iter()
            .any(|header| content.contains(&format!("#include <{header}>")))
    }

    /// `_collect_python_modules`: the dotted module of every Python file.
    fn collect_python_modules(code_files: &[CodeFile]) -> BTreeSet<String> {
        let mut modules = BTreeSet::new();
        for file_info in code_files {
            if file_info.language != "python" {
                continue;
            }
            let mut path = file_info.path.as_str();
            for ext in [".py", ".pyx"] {
                if let Some(stripped) = path.strip_suffix(ext) {
                    path = stripped;
                    break;
                }
            }
            let module = path.replace(['/', '\\'], ".");
            let module = module.strip_suffix(".__init__").unwrap_or(&module);
            if !module.is_empty() {
                modules.insert(module.to_string());
            }
        }
        modules
    }

    /// `_analyze_code_file`: reads the file and runs its language's method. Never fails.
    pub fn analyze_code_file(&mut self, repo_dir: &str, file_info: &CodeFile) {
        let _depth = py::recursion::base(21);
        let base = py::path::pure(repo_dir);
        let file_path = py::path::pure(&py::path::join(repo_dir, &[file_info.path.as_str()]));

        let result = {
            // Add timeout protection (30 seconds per file max).
            let _limit = parse_timeout::enter(FILE_TIMEOUT_SECONDS);
            self.run_language_method(&base, &file_path, repo_dir, &file_info.language)
        };

        match except_exception(result) {
            Ok(Ok(())) => {}
            Err(timeout) => {
                LOGGER.warning(&format!("⏱️  Timeout analyzing {file_path}: {timeout}"))
            }
            Ok(Err(e)) => {
                LOGGER.debug(&format!("Error analyzing {file_path}: {e}"));
                LOGGER.debug(&format!("Traceback: {}", py::exceptions::format_exc(&*e)));
            }
        }
    }

    /// The body of `_analyze_code_file`'s `with timeout(30):`.
    fn run_language_method(
        &mut self,
        base: &str,
        file_path: &str,
        repo_dir: &str,
        language: &str,
    ) -> AnalyzeResult<()> {
        let content = safe_open_text(base, file_path)?;
        match language {
            "python" => self.analyze_python_file(file_path, &content, repo_dir),
            "javascript" => self.analyze_javascript_file(file_path, &content, repo_dir),
            "typescript" => self.analyze_typescript_file(file_path, &content, repo_dir),
            "java" => self.analyze_java_file(file_path, &content, repo_dir),
            "kotlin" => self.analyze_kotlin_file(file_path, &content, repo_dir),
            "csharp" => self.analyze_csharp_file(file_path, &content, repo_dir),
            "c" => self.analyze_c_file(file_path, &content, repo_dir),
            "cpp" => self.analyze_cpp_file(file_path, &content, repo_dir),
            "php" => self.analyze_php_file(file_path, &content, repo_dir),
            "ruby" => self.analyze_ruby_file(file_path, &content, repo_dir),
            "scala" => self.analyze_scala_file(file_path, &content, repo_dir),
            "rust" => self.analyze_rust_file(file_path, &content, repo_dir),
            "dart" => self.analyze_dart_file(file_path, &content, repo_dir),
            "go" => self.analyze_go_file(file_path, &content, repo_dir),
            "zig" => self.analyze_zig_file(file_path, &content, repo_dir),
            "lean" => self.analyze_lean_file(file_path, &content, repo_dir),
            "vue" => self.analyze_vue_file(file_path, &content, repo_dir),
            _ => Ok(()),
        }
    }

    /// `_reset_lean_state`.
    fn reset_lean_state(&mut self) {
        self.lean_files = IndexMap::new();
        self.lean_scopes = IndexMap::new();
        self.lean_aliases = IndexMap::new();
        self.lean_private = BTreeSet::new();
        self.lean_protected = BTreeSet::new();
        self.lean_resolver = None;
    }
}

// ---- per-language methods (`_analyze_<language>_file`).
impl CallGraphAnalyzer {
    /// `self.functions[func.id or f"{file_path}:{func.name}"] = func` for each node.
    fn add_nodes(&mut self, file_path: &str, nodes: Vec<Node>) {
        for func in nodes {
            let func_id = if func.id.is_empty() {
                format!("{file_path}:{}", func.name)
            } else {
                func.id.clone()
            };
            self.functions.insert(func_id, func);
        }
    }

    /// The body of a method with an `except Exception` arm around an entry that gives
    /// `(functions, relationships)`: the error is logged as `Failed to analyze {word} file {file_path}`.
    fn keep_or_log(
        &mut self,
        word: &str,
        file_path: &str,
        result: AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)>,
    ) -> AnalyzeResult<()> {
        match except_exception(result)? {
            Ok((functions, relationships)) => {
                self.add_nodes(file_path, functions);
                self.call_relationships.extend(relationships);
            }
            Err(e) => LOGGER.exception(&format!("Failed to analyze {word} file {file_path}"), &*e),
        }
        Ok(())
    }

    pub fn analyze_python_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::python::analyze_python_file;
        parse_timeout::frame(|| {
            let result = analyze_python_file(
                file_path,
                content,
                Some(repo_dir),
                Some(&self.python_project_modules),
            );
            match except_exception(result)? {
                Ok((functions, relationships, external_import_roots)) => {
                    self.add_nodes(file_path, functions);
                    self.call_relationships.extend(relationships);
                    self.python_external_import_roots
                        .extend(external_import_roots);
                }
                Err(e) => {
                    LOGGER.exception(&format!("Failed to analyze Python file {file_path}"), &*e)
                }
            }
            Ok(())
        })
    }

    pub fn analyze_javascript_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::javascript::analyze_javascript_file_treesitter;
        parse_timeout::frame(|| {
            if let Some(patched) = ANALYZE_JAVASCRIPT_FILE.get() {
                return patched(self, file_path, content, repo_dir);
            }
            let result = analyze_javascript_file_treesitter(file_path, content, Some(repo_dir));
            self.keep_or_log("JavaScript", file_path, result)
        })
    }

    pub fn analyze_typescript_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::typescript::analyze_typescript_file_treesitter;
        parse_timeout::frame(|| {
            let result = analyze_typescript_file_treesitter(file_path, content, Some(repo_dir));
            self.keep_or_log("TypeScript", file_path, result)
        })
    }

    /// No `except` arm in the source: an error goes up to `analyze_code_file`.
    pub fn analyze_c_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::c::analyze_c_file;
        parse_timeout::frame(|| {
            let (functions, relationships) = analyze_c_file(file_path, content, Some(repo_dir))?;
            self.add_nodes(file_path, functions);
            self.call_relationships.extend(relationships);
            Ok(())
        })
    }

    /// No `except` arm in the source: an error goes up to `analyze_code_file`.
    pub fn analyze_cpp_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::cpp::analyze_cpp_file;
        parse_timeout::frame(|| {
            let (functions, relationships) = analyze_cpp_file(file_path, content, Some(repo_dir))?;
            self.add_nodes(file_path, functions);
            self.call_relationships.extend(relationships);
            Ok(())
        })
    }

    pub fn analyze_java_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::java::analyze_java_file;
        parse_timeout::frame(|| {
            let result = analyze_java_file(file_path, content, Some(repo_dir));
            self.keep_or_log("Java", file_path, result)
        })
    }

    pub fn analyze_kotlin_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::kotlin::analyze_kotlin_file;
        parse_timeout::frame(|| {
            let result = analyze_kotlin_file(file_path, content, Some(repo_dir));
            self.keep_or_log("Kotlin", file_path, result)
        })
    }

    pub fn analyze_csharp_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::csharp::analyze_csharp_file;
        parse_timeout::frame(|| {
            let result = analyze_csharp_file(file_path, content, Some(repo_dir));
            self.keep_or_log("C#", file_path, result)
        })
    }

    pub fn analyze_php_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::php::analyze_php_file;
        parse_timeout::frame(|| {
            // The fake stands for the import of `analyzers.php`, which is outside the method's `try`.
            if let Some(patched) = ANALYZE_PHP_FILE.get() {
                return patched(self, file_path, content, repo_dir);
            }
            let result = analyze_php_file(file_path, content, Some(repo_dir));
            self.keep_or_log("PHP", file_path, result)
        })
    }

    pub fn analyze_ruby_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::ruby::analyze_ruby_file;
        parse_timeout::frame(|| {
            let result = analyze_ruby_file(file_path, content, Some(repo_dir));
            self.keep_or_log("Ruby", file_path, result)
        })
    }

    pub fn analyze_scala_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::scala::analyze_scala_file;
        parse_timeout::frame(|| {
            let result = analyze_scala_file(file_path, content, Some(repo_dir));
            self.keep_or_log("Scala", file_path, result)
        })
    }

    pub fn analyze_rust_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::rust::analyze_rust_file;
        parse_timeout::frame(|| {
            let result = analyze_rust_file(file_path, content, Some(repo_dir));
            self.keep_or_log("Rust", file_path, result)
        })
    }

    /// Also records the file's directives for the Dart scopes.
    pub fn analyze_dart_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::dart::TreeSitterDartAnalyzer;
        parse_timeout::frame(|| {
            match except_exception(TreeSitterDartAnalyzer::new(
                file_path,
                content,
                Some(repo_dir),
            ))? {
                Ok(analyzer) => {
                    self.add_nodes(file_path, analyzer.nodes);
                    self.call_relationships.extend(analyzer.call_relationships);
                    self.dart_directives
                        .insert(analyzer.relative_path, analyzer.directives);
                }
                Err(e) => {
                    LOGGER.exception(&format!("Failed to analyze Dart file {file_path}"), &*e)
                }
            }
            Ok(())
        })
    }

    pub fn analyze_zig_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::zig::analyze_zig_file;
        parse_timeout::frame(|| {
            let result = analyze_zig_file(file_path, content, Some(repo_dir));
            self.keep_or_log("Zig", file_path, result)
        })
    }

    pub fn analyze_vue_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::vue::analyze_vue_file;
        parse_timeout::frame(|| {
            let result = analyze_vue_file(file_path, content, Some(repo_dir));
            self.keep_or_log("Vue", file_path, result)
        })
    }

    /// Also records the file's scan, scopes, aliases and private / protected ids for Lean resolution.
    /// The nodes go in under their own id.
    pub fn analyze_lean_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::lean::TreeSitterLeanAnalyzer;
        parse_timeout::frame(|| {
            match except_exception(TreeSitterLeanAnalyzer::new(
                file_path,
                content,
                Some(repo_dir),
            ))? {
                Ok(analyzer) => {
                    for func in analyzer.nodes {
                        self.functions.insert(func.id.clone(), func);
                    }
                    self.call_relationships.extend(analyzer.call_relationships);
                    self.lean_files
                        .insert(analyzer.relative_path, analyzer.scan);
                    self.lean_scopes.extend(analyzer.scopes);
                    for (alias, node_id) in analyzer.aliases {
                        self.lean_aliases.entry(alias).or_default().push(node_id);
                    }
                    self.lean_private.extend(analyzer.private_ids);
                    self.lean_protected.extend(analyzer.protected_ids);
                }
                Err(e) => {
                    LOGGER.exception(&format!("Failed to analyze Lean file {file_path}"), &*e)
                }
            }
            Ok(())
        })
    }

    /// Also records the package folders the file can see for Go resolution.
    pub fn analyze_go_file(
        &mut self,
        file_path: &str,
        content: &str,
        repo_dir: &str,
    ) -> AnalyzeResult<()> {
        use crate::analysis::analyzers::go::TreeSitterGoAnalyzer;
        parse_timeout::frame(|| {
            match except_exception(TreeSitterGoAnalyzer::new(
                file_path,
                content,
                Some(repo_dir),
            ))? {
                Ok(analyzer) => {
                    self.add_nodes(file_path, analyzer.nodes);
                    self.call_relationships.extend(analyzer.call_relationships);
                    self.go_visible
                        .insert(analyzer.relative_path, analyzer.visible_dirs);
                }
                Err(e) => LOGGER.exception(&format!("Failed to analyze Go file {file_path}"), &*e),
            }
            Ok(())
        })
    }
}

// ---- output.
impl CallGraphAnalyzer {
    /// `_generate_visualization_data`: Cytoscape.js elements (nodes, then the resolved edges) and a summary.
    fn generate_visualization_data(&self) -> Map<String, Value> {
        let mut elements: Vec<Value> = Vec::new();

        for (func_id, func_info) in &self.functions {
            let mut node_classes: Vec<&str> = Vec::new();
            if func_info.node_type.as_deref() == Some("method") {
                node_classes.push("node-method");
            } else {
                node_classes.push("node-function");
            }

            let file_ext = suffix_lower(&func_info.file_path);
            let language: String = match func_info.language.as_deref().filter(|l| !l.is_empty()) {
                Some(language) => language.to_string(),
                None => CODE_EXTENSIONS
                    .get(file_ext.as_str())
                    .copied()
                    .unwrap_or("unknown")
                    .to_string(),
            };
            let ext = file_ext.as_str();
            let lang_class = if ext == ".py" {
                Some("lang-python")
            } else if ext == ".js" {
                Some("lang-javascript")
            } else if ext == ".ts" {
                Some("lang-typescript")
            } else if language == "c" {
                Some("lang-c")
            } else if language == "cpp" || CPP_EXTENSIONS.contains(&ext) {
                Some("lang-cpp")
            } else if [".kt", ".kts"].contains(&ext) {
                Some("lang-kotlin")
            } else if [".php", ".phtml", ".inc"].contains(&ext) {
                Some("lang-php")
            } else if ext == ".rb" {
                Some("lang-ruby")
            } else if [".scala", ".sc"].contains(&ext) {
                Some("lang-scala")
            } else if ext == ".rs" {
                Some("lang-rust")
            } else if ext == ".dart" {
                Some("lang-dart")
            } else if ext == ".go" {
                Some("lang-go")
            } else if ext == ".zig" {
                Some("lang-zig")
            } else if ext == ".lean" {
                Some("lang-lean")
            } else if ext == ".vue" {
                Some("lang-vue")
            } else {
                None
            };
            node_classes.extend(lang_class);

            let node_type = func_info
                .node_type
                .as_deref()
                .filter(|t| !t.is_empty())
                .unwrap_or("function");
            elements.push(json!({
                "data": {
                    "id": func_id,
                    "label": func_info.name,
                    "file": func_info.file_path,
                    "type": node_type,
                    "language": language,
                },
                "classes": node_classes.join(" "),
            }));
        }

        let resolved: Vec<&CallRelationship> = self
            .call_relationships
            .iter()
            .filter(|r| r.is_resolved)
            .collect();
        for rel in &resolved {
            elements.push(json!({
                "data": {
                    "id": format!("{}->{}", rel.caller, rel.callee),
                    "source": rel.caller,
                    "target": rel.callee,
                    "line": rel.call_line,
                },
                "classes": "edge-call",
            }));
        }

        let summary = json!({
            "total_nodes": self.functions.len(),
            "total_edges": resolved.len(),
            "unresolved_calls": self.call_relationships.len() - resolved.len(),
        });

        let mut visualization = Map::new();
        visualization.insert("cytoscape".into(), json!({ "elements": elements }));
        visualization.insert("summary".into(), summary);
        visualization
    }

    /// `generate_llm_format()`.
    pub fn generate_llm_format(&self) -> Value {
        let functions: Vec<Value> = self
            .functions
            .values()
            .map(|func| {
                let purpose = if func.docstring.is_empty() {
                    Value::Null
                } else {
                    Value::from(func.docstring.split('\n').next().unwrap_or(""))
                };
                let is_recursive = self
                    .call_relationships
                    .iter()
                    .filter(|rel| rel.caller.ends_with(func.name.as_str()))
                    .any(|rel| rel.callee == func.name);
                json!({
                    "name": func.name,
                    "file": py::path::name(&py::path::from_text(&func.file_path)),
                    "purpose": purpose,
                    "parameters": func.parameters,
                    "is_recursive": is_recursive,
                })
            })
            .collect();

        let mut relationships = Map::new();
        for func in self.functions.values() {
            let name = func.name.as_str();
            let calls: Vec<&str> = self
                .call_relationships
                .iter()
                .filter(|rel| rel.caller.ends_with(name) && rel.is_resolved)
                .map(|rel| rel.callee.rsplit(':').next().unwrap_or(""))
                .collect();
            let called_by: Vec<&str> = self
                .call_relationships
                .iter()
                .filter(|rel| rel.callee.ends_with(name) && rel.is_resolved)
                .map(|rel| rel.caller.rsplit(':').next().unwrap_or(""))
                .collect();
            // A later node of the same name replaces the value at the first place, as a dict does.
            relationships.insert(
                name.to_string(),
                json!({ "calls": calls, "called_by": called_by }),
            );
        }

        json!({ "functions": functions, "relationships": relationships })
    }

    /// `_select_most_connected_nodes(target_count)`.
    pub fn select_most_connected_nodes(&mut self, target_count: usize) {
        use std::collections::{HashMap, HashSet};

        if self.functions.len() <= target_count {
            return;
        }

        if self.call_relationships.is_empty() {
            LOGGER.warning("No call relationships found - keeping all functions by name");
            self.functions.truncate(target_count);
            return;
        }

        let mut graph: HashMap<&str, HashSet<&str>> = HashMap::new();
        for rel in &self.call_relationships {
            if self.functions.contains_key(&rel.caller) {
                graph.entry(rel.caller.as_str()).or_default();
            }
            if self.functions.contains_key(&rel.callee) {
                graph.entry(rel.callee.as_str()).or_default();
            }
            if graph.contains_key(rel.caller.as_str()) && graph.contains_key(rel.callee.as_str()) {
                graph
                    .entry(rel.caller.as_str())
                    .or_default()
                    .insert(rel.callee.as_str());
                graph
                    .entry(rel.callee.as_str())
                    .or_default()
                    .insert(rel.caller.as_str());
            }
        }

        let mut by_degree: Vec<(&str, usize)> = self
            .functions
            .keys()
            .map(|func_id| {
                (
                    func_id.as_str(),
                    graph.get(func_id.as_str()).map_or(0, HashSet::len),
                )
            })
            .collect();
        // `sorted(.., reverse=True)` is stable: equal degrees keep the map's order.
        by_degree.sort_by(|a, b| b.1.cmp(&a.1));
        let selected: HashSet<String> = by_degree
            .into_iter()
            .take(target_count)
            .map(|(func_id, _)| func_id.to_string())
            .collect();

        self.functions
            .retain(|func_id, _| selected.contains(func_id));
        self.call_relationships
            .retain(|rel| selected.contains(&rel.caller) && selected.contains(&rel.callee));
    }
}

// ---- seams. `crate::analysis::parse_timeout::TIMEOUT` stands for `call_graph_analyzer.timeout`.

/// `CallGraphAnalyzer._analyze_code_file` (tests/test_pack_grammars.py).
pub type AnalyzeCodeFileFn = std::sync::Arc<
    dyn Fn(&mut CallGraphAnalyzer, &str, &CodeFile) -> Result<(), AnyError> + Send + Sync,
>;
pub static ANALYZE_CODE_FILE: Patch<AnalyzeCodeFileFn> = Patch::new(
    "codewiki.src.be.dependency_analyzer.analysis.call_graph_analyzer.CallGraphAnalyzer._analyze_code_file");

/// A per-language method: `(self, file_path, content, repo_dir)`.
pub type AnalyzeFileFn = std::sync::Arc<
    dyn Fn(&mut CallGraphAnalyzer, &str, &str, &str) -> AnalyzeResult<()> + Send + Sync,
>;
/// `CallGraphAnalyzer._analyze_javascript_file` (tests/test_parse_timeout.py).
pub static ANALYZE_JAVASCRIPT_FILE: Patch<AnalyzeFileFn> = Patch::new(
    "codewiki.src.be.dependency_analyzer.analysis.call_graph_analyzer.CallGraphAnalyzer._analyze_javascript_file");
/// `CallGraphAnalyzer._analyze_php_file`: stands for the failed import of `analyzers.php`.
pub static ANALYZE_PHP_FILE: Patch<AnalyzeFileFn> = Patch::new(
    "codewiki.src.be.dependency_analyzer.analysis.call_graph_analyzer.CallGraphAnalyzer._analyze_php_file");

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::analysis::parse_timeout::{AnalyzeError, TimeoutFn};
    use crate::analysis::utils::grammars::{get_pack_parser_cache_clear, GetParserFn, GET_PARSER};
    use crate::deps::ts_pack::DownloadError;

    /// A temporary folder removed at the drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(py::fs::mkdtemp("cga_test_").expect("a temporary folder"))
        }
        fn text(&self) -> String {
            py::path::to_text(&self.0)
        }
        fn write(&self, name: &str, text: &str) {
            py::fs::write_text(&self.0.join(name), text).expect("the file is written");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = py::fs::rmtree(&self.0, true);
        }
    }

    fn code_file(path: &str, language: &str) -> CodeFile {
        CodeFile {
            path: path.to_string(),
            name: py::path::name(Path::new(path)),
            extension: py::path::suffix(Path::new(path)),
            language: language.to_string(),
        }
    }

    fn node(id: &str, name: &str, file_path: &str, language: Option<&str>) -> Node {
        let mut node = Node::new(id, name, "function", file_path, file_path);
        node.language = language.map(str::to_string);
        node
    }

    fn rel(caller: &str, callee: &str, resolved: bool, line: Option<i64>) -> CallRelationship {
        let mut rel = CallRelationship::new(caller, callee);
        rel.is_resolved = resolved;
        rel.call_line = line;
        rel
    }

    #[test]
    fn test_timeout_escapes_except_exception() {
        if !cfg!(unix) {
            return;
        }
        let dir = TempDir::new();
        dir.write("slow.js", "f();\n");
        let _main = crate::rt::as_main_thread();
        let capture = py::logging::capture();

        // A language analyzer that guards each small step with `except Exception` and loops for long.
        let swallowing: AnalyzeFileFn = Arc::new(|_analyzer, _file_path, _content, _repo_dir| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                let step = || -> AnalyzeResult<()> {
                    parse_timeout::check()?;
                    std::thread::sleep(Duration::from_millis(10));
                    Ok(())
                };
                // `except Exception: pass` cannot take the time-out.
                let _swallowed = except_exception(step())?;
            }
            Ok(())
        });
        let _js = ANALYZE_JAVASCRIPT_FILE.set(swallowing);
        let one_second: TimeoutFn = Arc::new(|_seconds| parse_timeout::timeout(1));
        let _timeout = parse_timeout::TIMEOUT.set(one_second);

        let started = Instant::now();
        CallGraphAnalyzer::new()
            .analyze_code_file(&dir.text(), &code_file("slow.js", "javascript"));
        assert!(started.elapsed() < Duration::from_secs(10));

        let file_path = py::path::pure(&py::path::join(&dir.text(), &["slow.js"]));
        let expected =
            format!("⏱️  Timeout analyzing {file_path}: File parsing exceeded 1s timeout");
        let records = capture.records();
        assert!(
            records
                .iter()
                .any(|r| r.levelname == "WARNING" && r.message == expected),
            "{:?}",
            capture.messages()
        );
        // The limit is gone after the file.
        assert_eq!(parse_timeout::check(), Ok(()));
    }

    #[test]
    fn test_analysis_stops_before_the_first_file() {
        let dir = TempDir::new();
        dir.write("main.go", "package main\n\nfunc main() {}\n");
        get_pack_parser_cache_clear();
        let fail: GetParserFn = Arc::new(|name: &str| {
            Err(DownloadError(format!(
                "Failed to fetch manifest for {name}: Connection refused"
            )))
        });
        let _offline = GET_PARSER.set(fail);
        let analyzed: Arc<Mutex<Vec<CodeFile>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = analyzed.clone();
        let record: AnalyzeCodeFileFn = Arc::new(move |_analyzer, _base, info| {
            seen.lock().expect("lock").push(info.clone());
            Ok(())
        });
        let _patch = ANALYZE_CODE_FILE.set(record);

        let result =
            CallGraphAnalyzer::new().analyze_code_files(&[code_file("main.go", "go")], &dir.text());
        let error = match result {
            Err(e) => e,
            Ok(_) => panic!("the grammar load must fail"),
        };
        assert_eq!(error.class_name(), "GrammarUnavailableError");
        assert!(error.to_string().contains("'go'"));
        assert!(analyzed.lock().expect("lock").is_empty());
        get_pack_parser_cache_clear();
    }

    #[test]
    fn test_analysis_counts_files_and_reports_failures() {
        let dir = TempDir::new();
        let calls = Arc::new(Mutex::new(0usize));
        let seen = calls.clone();
        let flaky: AnalyzeCodeFileFn = Arc::new(move |_analyzer, _base, info| {
            *seen.lock().expect("lock") += 1;
            if info.path == "bad.py" {
                Err(BuiltinError::ValueError("x".repeat(150)).into())
            } else {
                Ok(())
            }
        });
        let _patch = ANALYZE_CODE_FILE.set(flaky);
        let capture = py::logging::capture();
        let files = [
            code_file("ok.py", "python"),
            code_file("bad.py", "python"),
            code_file("lib.rs", "rust"),
        ];
        let result = CallGraphAnalyzer::new()
            .analyze_code_files(&files, &dir.text())
            .expect("the analysis runs");
        assert_eq!(*calls.lock().expect("lock"), 3);
        assert_eq!(result.call_graph["files_analyzed"], json!(2));
        assert_eq!(
            result.call_graph["languages_found"],
            json!(["python", "rust"])
        );
        assert_eq!(
            result.call_graph["analysis_approach"],
            json!("complete_unlimited")
        );
        let keys: Vec<&String> = result.call_graph.keys().collect();
        assert_eq!(
            keys,
            [
                "total_functions",
                "total_calls",
                "languages_found",
                "files_analyzed",
                "analysis_approach"
            ]
        );
        let warning = format!("  ⚠️  [2/3] Failed to analyze bad.py: {}", "x".repeat(100));
        assert!(
            capture.messages().contains(&warning),
            "{:?}",
            capture.messages()
        );
    }

    #[test]
    fn test_extract_code_files_keeps_tree_order() {
        let tree = json!({
            "type": "directory", "name": ".", "path": ".",
            "children": [
                {"type": "file", "name": "b.py", "path": "b.py", "extension": ".py"},
                {"type": "directory", "name": "src", "path": "src", "children": [
                    {"type": "file", "name": "App.JS", "path": "src/App.JS", "extension": ".JS"},
                    {"type": "file", "name": "README.md", "path": "src/README.md", "extension": ".md"},
                    {"type": "directory", "name": "empty", "path": "src/empty", "children": []},
                    {"type": "file", "name": "x.h", "path": "src/x.h", "extension": ".h"},
                ]},
                {"type": "file", "name": "noext", "path": "noext"},
                {"type": "file", "name": "a.go", "path": "a.go", "extension": ".go"},
            ]
        });
        let files = CallGraphAnalyzer::new()
            .extract_code_files(&tree)
            .expect("a valid tree");
        let got: Vec<(&str, &str, &str, &str)> = files
            .iter()
            .map(|f| {
                (
                    f.path.as_str(),
                    f.name.as_str(),
                    f.extension.as_str(),
                    f.language.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("b.py", "b.py", ".py", "python"),
                ("src/App.JS", "App.JS", ".js", "javascript"),
                ("src/x.h", "x.h", ".h", "c"),
                ("a.go", "a.go", ".go", "go"),
            ]
        );

        let analyzer = CallGraphAnalyzer::new();
        let missing_type = analyzer
            .extract_code_files(&json!({"name": "x"}))
            .expect_err("no type");
        assert_eq!(missing_type.class_name(), "KeyError");
        assert_eq!(missing_type.to_string(), "'type'");
        let not_a_dict = analyzer
            .extract_code_files(&json!({"type": "directory", "children": [["x"]]}))
            .expect_err("a list node");
        assert_eq!(not_a_dict.class_name(), "TypeError");
        let no_path = analyzer
            .extract_code_files(&json!({"type": "file", "name": "a.py", "extension": ".py"}))
            .expect_err("no path");
        assert_eq!(no_path.to_string(), "'path'");
    }

    #[test]
    fn test_route_contextual_headers() {
        let dir = TempDir::new();
        dir.write("cpp_signal.h", "namespace foo {\nint f();\n}\n");
        dir.write("plain.h", "int f(void);\n");
        dir.write("stdlib.h", "#include <vector>\n");
        dir.write("main.c", "int main(void) { return 0; }\n");
        let analyzer = CallGraphAnalyzer::new();

        // A mixed C / C++ repository: only a header with a C++ signal becomes C++.
        let mixed = [
            code_file("cpp_signal.h", "c"),
            code_file("plain.h", "c"),
            code_file("stdlib.h", "c"),
            code_file("missing.h", "c"),
            code_file("main.c", "c"),
            code_file("lib.cpp", "cpp"),
        ];
        let routed = analyzer.route_contextual_headers(&mixed, &dir.text());
        let languages: Vec<&str> = routed.iter().map(|f| f.language.as_str()).collect();
        assert_eq!(languages, vec!["cpp", "c", "cpp", "c", "c", "cpp"]);

        // A C++-only repository: every header is C++.
        let cpp_only = [
            code_file("plain.h", "c"),
            code_file("missing.h", "c"),
            code_file("lib.CC", "cpp"),
        ];
        let routed = analyzer.route_contextual_headers(&cpp_only, &dir.text());
        let languages: Vec<&str> = routed.iter().map(|f| f.language.as_str()).collect();
        assert_eq!(languages, vec!["cpp", "cpp", "cpp"]);

        // A C-only repository keeps plain headers as C.
        let c_only = [code_file("plain.h", "c"), code_file("main.c", "c")];
        let routed = analyzer.route_contextual_headers(&c_only, &dir.text());
        assert_eq!(routed[0].language, "c");

        let modules = CallGraphAnalyzer::collect_python_modules(&[
            code_file("pkg/__init__.py", "python"),
            code_file("pkg/mod.pyx", "python"),
            code_file("__init__.py", "python"),
            code_file("main.go", "go"),
        ]);
        assert_eq!(
            modules.into_iter().collect::<Vec<_>>(),
            vec![
                "__init__".to_string(),
                "pkg".to_string(),
                "pkg.mod".to_string()
            ]
        );
    }

    #[test]
    fn test_visualization_classes_and_summary() {
        let mut analyzer = CallGraphAnalyzer::new();
        let mut method = node("a.py:A.m", "m", "/r/a.py", Some("python"));
        method.node_type = Some("method".to_string());
        analyzer.functions.insert(method.id.clone(), method);
        let header = node("x.h:f", "f", "/r/x.h", Some("cpp"));
        analyzer.functions.insert(header.id.clone(), header);
        let js = node("w.js:g", "g", "/r/w.js", Some("typescript"));
        analyzer.functions.insert(js.id.clone(), js);
        let unknown = node("q.xyz:h", "h", "/r/q.xyz", None);
        analyzer.functions.insert(unknown.id.clone(), unknown);
        let kotlin = node("k.KT:k", "k", "/r/k.KT", Some(""));
        analyzer.functions.insert(kotlin.id.clone(), kotlin);
        analyzer.call_relationships = vec![
            rel("a.py:A.m", "x.h:f", true, Some(3)),
            rel("x.h:f", "nothing", false, None),
        ];

        let viz = analyzer.generate_visualization_data();
        let elements = viz["cytoscape"]["elements"]
            .as_array()
            .expect("elements")
            .clone();
        assert_eq!(elements.len(), 6);
        assert_eq!(
            elements[0],
            json!({"data": {"id": "a.py:A.m", "label": "m", "file": "/r/a.py", "type": "method", "language": "python"},
                   "classes": "node-method lang-python"})
        );
        assert_eq!(elements[1]["classes"], json!("node-function lang-cpp"));
        assert_eq!(elements[1]["data"]["type"], json!("function"));
        assert_eq!(
            elements[2]["classes"],
            json!("node-function lang-javascript")
        );
        assert_eq!(elements[2]["data"]["language"], json!("typescript"));
        assert_eq!(elements[3]["classes"], json!("node-function"));
        assert_eq!(elements[3]["data"]["language"], json!("unknown"));
        assert_eq!(elements[4]["classes"], json!("node-function lang-kotlin"));
        assert_eq!(elements[4]["data"]["language"], json!("kotlin"));
        assert_eq!(
            elements[5],
            json!({"data": {"id": "a.py:A.m->x.h:f", "source": "a.py:A.m", "target": "x.h:f", "line": 3},
                   "classes": "edge-call"})
        );
        assert_eq!(
            viz["summary"],
            json!({"total_nodes": 5, "total_edges": 1, "unresolved_calls": 1})
        );
        let keys: Vec<&String> = viz.keys().collect();
        assert_eq!(keys, ["cytoscape", "summary"]);
    }

    #[test]
    fn test_generate_llm_format() {
        let mut analyzer = CallGraphAnalyzer::new();
        let mut foo = node("a.py:foo", "foo", "/repo/pkg/a.py", Some("python"));
        foo.docstring = "Does foo.\nMore words.".to_string();
        foo.parameters = Some(vec!["x".to_string()]);
        analyzer.functions.insert(foo.id.clone(), foo);
        let bar = node("a.py:bar", "bar", "/repo/pkg/a.py", Some("python"));
        analyzer.functions.insert(bar.id.clone(), bar);
        let other_foo = node("b.py:foo", "foo", "/repo/b.py", Some("python"));
        analyzer.functions.insert(other_foo.id.clone(), other_foo);
        analyzer.call_relationships = vec![
            rel("a.py:foo", "a.py:bar", true, Some(2)),
            rel("a.py:foo", "foo", false, Some(4)),
        ];

        let out = analyzer.generate_llm_format();
        assert_eq!(
            out["functions"],
            json!([
                {"name": "foo", "file": "a.py", "purpose": "Does foo.", "parameters": ["x"], "is_recursive": true},
                {"name": "bar", "file": "a.py", "purpose": null, "parameters": null, "is_recursive": false},
                {"name": "foo", "file": "b.py", "purpose": null, "parameters": null, "is_recursive": true},
            ])
        );
        assert_eq!(
            out["relationships"],
            json!({
                "foo": {"calls": ["bar"], "called_by": []},
                "bar": {"calls": [], "called_by": ["foo"]},
            })
        );
        let names: Vec<&String> = out["relationships"]
            .as_object()
            .expect("a map")
            .keys()
            .collect();
        assert_eq!(names, ["foo", "bar"]);
    }

    #[test]
    fn test_select_most_connected_nodes() {
        let mut analyzer = CallGraphAnalyzer::new();
        for id in ["a", "b", "c", "d"] {
            analyzer
                .functions
                .insert(id.to_string(), node(id, id, "/r/x.py", Some("python")));
        }
        analyzer.call_relationships = vec![
            rel("c", "d", true, None),
            rel("b", "d", true, None),
            rel("a", "zz", false, None),
        ];
        analyzer.select_most_connected_nodes(2);
        let kept: Vec<&String> = analyzer.functions.keys().collect();
        assert_eq!(kept, ["b", "d"]);
        assert_eq!(analyzer.call_relationships, vec![rel("b", "d", true, None)]);

        let mut lonely = CallGraphAnalyzer::new();
        for id in ["a", "b", "c"] {
            lonely
                .functions
                .insert(id.to_string(), node(id, id, "/r/x.py", None));
        }
        lonely.select_most_connected_nodes(2);
        assert_eq!(lonely.functions.keys().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn test_unknown_language_and_unreadable_file() {
        let dir = TempDir::new();
        dir.write("x.swift", "func f() {}\n");
        let mut analyzer = CallGraphAnalyzer::new();
        let capture = py::logging::capture();
        capture.set_level(py::logging::DEBUG, "");
        analyzer.analyze_code_file(&dir.text(), &code_file("x.swift", "swift"));
        analyzer.analyze_code_file(&dir.text(), &code_file("gone.py", "python"));
        assert!(analyzer.functions.is_empty());
        let file_path = py::path::pure(&py::path::join(&dir.text(), &["gone.py"]));
        let messages = capture.messages();
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with(&format!("Error analyzing {file_path}: "))),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("Traceback: FileNotFoundError")),
            "{messages:?}"
        );
        // The PHP seam's error goes up to `analyze_code_file`.
        dir.write("p.php", "<?php\n");
        let failing: AnalyzeFileFn = Arc::new(|_a, _f, _c, _r| {
            Err(AnalyzeError::from(BuiltinError::ImportError(
                "No module named 'php'".to_string(),
            )))
        });
        let _php = ANALYZE_PHP_FILE.set(failing);
        analyzer.analyze_code_file(&dir.text(), &code_file("p.php", "php"));
        assert!(capture
            .messages()
            .iter()
            .any(|m| m == "Traceback: ImportError: No module named 'php'"));
    }
}
