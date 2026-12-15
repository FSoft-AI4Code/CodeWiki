//! Port of `codewiki/src/be/documentation_generator.py`: the main documentation generation
//! orchestrator.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::analyzers::artifact::render_artifact_index;
use crate::analysis::dependency_graphs_builder::DependencyGraphBuilder;
use crate::analysis::models::core::Node;
use crate::docgen::cluster_batch_cache::delete_clustering_batch_cache;
use crate::docgen::cluster_modules::{
    cluster_modules, ensure_artifact_module, get_clustering_input_token_count, super_group_modules,
    ClusterArgs, ARTIFACT_MIN_SHARE,
};
use crate::docgen::config::{
    Config, FIRST_MODULE_TREE_FILENAME, MODULE_TREE_FILENAME, OVERVIEW_FILENAME,
};
use crate::docgen::doc_layout::{
    config_layout, list_doc_files, module_doc_relpath, organize_docs, relative_link,
};
use crate::docgen::file_manager;
use crate::docgen::generation_metadata::{save_metadata, GenerationArtifacts};
use crate::docgen::module_naming::{
    dedupe_module_tree_names, find_missing_module_docs, resolve_module_doc_path,
};
use crate::docgen::module_scope::{
    complete_file_candidates, get_module_token_count, validate_module_file_coverage,
};
use crate::docgen::overview_support::{
    bounded_overview_prompt, overview_content, overview_error, preserve_incomplete_overviews,
    reusable_overview, save_overview,
};
use crate::docgen::prompt_template::{
    format_overview_system_prompt, format_template, MODULE_OVERVIEW_PROMPT,
    REPO_OVERVIEW_ARTIFACT_ADDENDUM, REPO_OVERVIEW_PROMPT,
};
use crate::docgen::utils::validate_mermaid_content;
use crate::llm::backend::{get_backend, LLMBackend, LocalBoxFuture, UsageLedger};
use crate::py::exceptions::{
    format_exc, format_exc_raised, AnyError, BuiltinError, OsError, PyException, Raised,
};
use crate::py::json::DumpOptions;
use crate::py::logging::Logger;
use crate::py::patch::Patch;
use crate::py::path::{abspath, basename, from_text, join, normpath};

static LOGGER: Logger = Logger::new("codewiki.src.be.documentation_generator");

/// `class IncompleteDocumentationError(Exception)`: raised when generation finishes but some modules
/// have no doc file on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct IncompleteDocumentationError {
    pub missing_modules: Vec<String>,
}

impl IncompleteDocumentationError {
    pub fn new(missing_modules: Vec<String>) -> IncompleteDocumentationError {
        IncompleteDocumentationError { missing_modules }
    }
}

impl std::fmt::Display for IncompleteDocumentationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Documentation generation finished but {} module doc(s) are missing: {}",
            self.missing_modules.len(),
            self.missing_modules.join(", ")
        )
    }
}

impl std::error::Error for IncompleteDocumentationError {}

impl PyException for IncompleteDocumentationError {
    fn class_name(&self) -> &str {
        "IncompleteDocumentationError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// Python's `UnboundLocalError` of `_generate_modules_in_order`'s `except` arm.
#[derive(Debug, Clone, PartialEq)]
pub struct UnboundLocalError {
    pub name: String,
}

impl std::fmt::Display for UnboundLocalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot access local variable '{}' where it is not associated with a value",
            self.name
        )
    }
}

impl std::error::Error for UnboundLocalError {}

impl PyException for UnboundLocalError {
    fn class_name(&self) -> &str {
        "UnboundLocalError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

// ---- Python's view of a JSON value (the tree is a file that agents rewrite)

/// `type(v).__name__`
fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `v[key]` with a text key.
fn getitem<'v>(v: &'v Value, key: &str) -> Result<&'v Value, BuiltinError> {
    match v {
        Value::Object(map) => map
            .get(key)
            .ok_or_else(|| BuiltinError::KeyError(key.to_string())),
        other => Err(not_subscriptable(other)),
    }
}

/// `v[key]` with a text key, for a change.
fn getitem_mut<'v>(v: &'v mut Value, key: &str) -> Result<&'v mut Value, BuiltinError> {
    match v {
        Value::Object(map) => map
            .get_mut(key)
            .ok_or_else(|| BuiltinError::KeyError(key.to_string())),
        other => Err(not_subscriptable(other)),
    }
}

fn not_subscriptable(v: &Value) -> BuiltinError {
    BuiltinError::TypeError(match v {
        Value::Array(_) => "list indices must be integers or slices, not str".to_string(),
        Value::String(_) => "string indices must be integers, not 'str'".to_string(),
        other => format!("'{}' object is not subscriptable", py_type(other)),
    })
}

/// `v[key] = value` with a text key.
fn setitem(v: &mut Value, key: &str, value: Value) -> Result<(), BuiltinError> {
    match v {
        Value::Object(map) => {
            map.insert(key.to_string(), value);
            Ok(())
        }
        Value::Array(_) => Err(BuiltinError::TypeError(
            "list indices must be integers or slices, not str".to_string(),
        )),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object does not support item assignment",
            py_type(other)
        ))),
    }
}

fn no_attribute(v: &Value, method: &str) -> BuiltinError {
    BuiltinError::AttributeError(format!(
        "'{}' object has no attribute '{}'",
        py_type(v),
        method
    ))
}

/// The dict behind a call of one of its methods (`get`, `items`, `values`).
fn as_tree<'v>(v: &'v Value, method: &str) -> Result<&'v Map<String, Value>, BuiltinError> {
    v.as_object().ok_or_else(|| no_attribute(v, method))
}

/// The dict behind a call of one of its methods, for a change.
fn as_tree_mut<'v>(
    v: &'v mut Value,
    method: &str,
) -> Result<&'v mut Map<String, Value>, BuiltinError> {
    match v {
        Value::Object(map) => Ok(map),
        other => Err(no_attribute(other, method)),
    }
}

/// `len(v)`
fn py_len(v: &Value) -> Result<usize, BuiltinError> {
    match v {
        Value::Object(map) => Ok(map.len()),
        Value::Array(items) => Ok(items.len()),
        Value::String(text) => Ok(text.chars().count()),
        other => Err(BuiltinError::TypeError(format!(
            "object of type '{}' has no len()",
            py_type(other)
        ))),
    }
}

/// Python's truth of a value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// A module's `components` as the ids the agent gets.
fn component_ids(v: &Value) -> Result<Vec<String>, BuiltinError> {
    let not_iterable =
        |v: &Value| BuiltinError::TypeError(format!("'{}' object is not iterable", py_type(v)));
    match v {
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| not_iterable(item))
            })
            .collect(),
        other => Err(not_iterable(other)),
    }
}

/// `os.path.exists(path)`
fn path_exists(path: &str) -> bool {
    crate::py::env::absolute(&from_text(path)).exists()
}

/// `os.path.basename(os.path.normpath(repo_path))`
fn repo_name(repo_path: &str) -> String {
    basename(&normpath(repo_path))
}

/// Walks the tree, children before their parent (`collect_modules`).
fn collect_modules(
    tree: &Map<String, Value>,
    path: &[String],
    order: &mut Vec<(Vec<String>, String)>,
) -> Result<(), BuiltinError> {
    crate::py::recursion::frame(|| {
        for (module_name, module_info) in tree {
            let mut current_path = path.to_vec();
            current_path.push(module_name.clone());
            // If this module has children, process them first
            let info = as_tree(module_info, "get")?;
            if let Some(Value::Object(children)) = info.get("children") {
                if !children.is_empty() {
                    collect_modules(children, &current_path, order)?;
                }
            }
            order.push((current_path, module_name.clone()));
        }
        Ok(())
    })
}

/// `_strip_components`: drops the `components` lists at every depth.
fn strip_components(tree: &mut Map<String, Value>) -> Result<(), BuiltinError> {
    crate::py::recursion::frame(|| {
        for module_info in tree.values_mut() {
            let Value::Object(info) = module_info else {
                continue;
            };
            info.shift_remove("components");
            if let Some(Value::Object(children)) = info.get_mut("children") {
                strip_components(children)?;
            }
        }
        Ok(())
    })
}

/// The full build. Owns its config copy and its graph builder; holds the backend handle.
pub struct DocumentationGenerator {
    pub config: Config,
    pub commit_id: Option<String>,
    pub graph_builder: DependencyGraphBuilder,
    pub backend: Rc<dyn LLMBackend>,
}

impl DocumentationGenerator {
    /// `backend` None: `get_backend(&config)` (its error is this one's).
    pub fn new(
        config: Config,
        commit_id: Option<String>,
        backend: Option<Rc<dyn LLMBackend>>,
    ) -> Result<DocumentationGenerator, AnyError> {
        let graph_builder = DependencyGraphBuilder::new(config.clone());
        let backend = match backend {
            Some(backend) => backend,
            None => get_backend(&config)?,
        };
        Ok(DocumentationGenerator {
            config,
            commit_id,
            graph_builder,
            backend,
        })
    }

    /// The backend's usage ledger (a handle: the same ledger).
    pub fn usage_ledger(&self) -> UsageLedger {
        self.backend.usage_ledger()
    }

    /// Create a metadata file with documentation generation information.
    pub fn create_documentation_metadata(
        &self,
        working_dir: &str,
        components: &IndexMap<String, Node>,
        num_leaf_nodes: usize,
    ) -> Result<(), AnyError> {
        let text_or_null = |v: Option<String>| v.map(Value::String).unwrap_or(Value::Null);
        let mut generation_info = Map::new();
        generation_info.insert(
            "timestamp".to_string(),
            Value::String(crate::py::datetime::DateTime::now_utc().isoformat()),
        );
        generation_info.insert(
            "provider".to_string(),
            Value::String(self.config.provider.clone()),
        );
        generation_info.insert(
            "main_model".to_string(),
            Value::String(self.config.main_model.clone()),
        );
        generation_info.insert(
            "generator_version".to_string(),
            Value::String(crate::interface::cli::main::VERSION.to_string()),
        );
        generation_info.insert(
            "repo_path".to_string(),
            Value::String(self.config.repo_path.clone()),
        );
        generation_info.insert(
            "commit_id".to_string(),
            text_or_null(self.commit_id.clone()),
        );
        // Read back by `--update` so updated pages keep this language
        generation_info.insert("language".to_string(), text_or_null(self.config.language()));
        // Read back by `--update` and the viewers to locate pages
        generation_info.insert(
            "layout".to_string(),
            Value::String(config_layout(&self.config).to_string()),
        );

        let mut statistics = Map::new();
        statistics.insert(
            "total_components".to_string(),
            Value::from(components.len()),
        );
        statistics.insert("leaf_nodes".to_string(), Value::from(num_leaf_nodes));
        statistics.insert("max_depth".to_string(), Value::from(self.config.max_depth));

        let mut files_generated: Vec<String> =
            ["overview.md", "module_tree.json", "first_module_tree.json"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        // Add generated markdown files (docs-relative paths) to the metadata
        let mut pages: Vec<String> = list_doc_files(working_dir, None).into_values().collect();
        pages.sort();
        for file_path in pages {
            if !files_generated.contains(&file_path) {
                files_generated.push(file_path);
            }
        }

        let mut metadata = Map::new();
        metadata.insert(
            "generation_info".to_string(),
            Value::Object(generation_info),
        );
        metadata.insert("statistics".to_string(), Value::Object(statistics));
        metadata.insert(
            "files_generated".to_string(),
            Value::Array(files_generated.into_iter().map(Value::String).collect()),
        );
        // Tokens and cost of every LLM call in this run (see UsageLedger)
        metadata.insert(
            "usage".to_string(),
            Value::Object(self.usage_ledger().summary()),
        );

        let metadata_path = join(working_dir, &["metadata.json"]);
        file_manager::save_json(&Value::Object(metadata), &metadata_path)
    }

    /// Get the processing order using topological sort (leaf modules first): (path, name) of every
    /// module, children before their parent, in tree order.
    pub fn get_processing_order(
        module_tree: &Map<String, Value>,
        parent_path: Option<&[String]>,
    ) -> Result<Vec<(Vec<String>, String)>, BuiltinError> {
        let parent_path = parent_path.unwrap_or(&[]);
        let mut processing_order = Vec::new();
        collect_modules(module_tree, parent_path, &mut processing_order)?;
        Ok(processing_order)
    }

    /// Check if a module is a leaf module (has no children or empty children).
    pub fn is_leaf_module(module_info: &Value) -> Result<bool, BuiltinError> {
        let info = as_tree(module_info, "get")?;
        Ok(match info.get("children") {
            None => true,
            Some(children) => !truthy(children),
        })
    }

    /// Build structure for overview generation with 1-depth children doc paths and target indicator.
    ///
    /// Children docs are referenced by absolute file path (`docs_path`) rather than inlined, and
    /// `components` lists are stripped.
    pub fn build_overview_structure(
        &self,
        module_tree: &Map<String, Value>,
        module_path: &[String],
        working_dir: &str,
    ) -> Result<Map<String, Value>, AnyError> {
        let mut processed = module_tree.clone();
        strip_components(&mut processed)?;
        let mut root = Value::Object(processed);
        self.annotate_overview_target(&mut root, module_tree, module_path, working_dir)?;
        Ok(match root {
            Value::Object(map) => map,
            _ => Map::new(),
        })
    }

    /// The walk of `build_overview_structure` on the copy: marks the target and links its children.
    fn annotate_overview_target(
        &self,
        root: &mut Value,
        module_tree: &Map<String, Value>,
        module_path: &[String],
        working_dir: &str,
    ) -> Result<(), AnyError> {
        let last = module_path.last();
        let mut module_info: &mut Value = root;
        for (index, path_part) in module_path.iter().enumerate() {
            module_info = getitem_mut(module_info, path_part)?;
            // The source compares names, not positions.
            if Some(path_part) != last {
                let has_children = as_tree_mut(module_info, "get")?.contains_key("children");
                if !has_children {
                    // `.get("children", {})` gives a new empty dict: the next lookup in it fails.
                    return match module_path.get(index + 1) {
                        Some(next) => Err(BuiltinError::KeyError(next.clone()).into()),
                        None => Ok(()),
                    };
                }
                module_info = getitem_mut(module_info, "children")?;
            } else {
                setitem(
                    module_info,
                    "is_target_for_overview_generation",
                    Value::Bool(true),
                )?;
            }
        }

        // `if "children" in module_info` (for an empty path: a test on the whole tree).
        if matches!(&*module_info, Value::Object(info) if info.contains_key("children")) {
            module_info = getitem_mut(module_info, "children")?;
        }

        let layout = config_layout(&self.config);
        let page_rel = module_doc_relpath(module_path, Some(layout));
        let children = as_tree_mut(module_info, "items")?;
        let child_names: Vec<String> = children.keys().cloned().collect();
        for child_name in child_names {
            let mut child_path = module_path.to_vec();
            child_path.push(child_name.clone());
            let child_rel = module_doc_relpath(&child_path, Some(layout));
            let child_docs_path =
                resolve_module_doc_path(working_dir, &child_name, Some(module_tree));
            let Some(child_info) = children.get_mut(&child_name) else {
                continue;
            };
            setitem(
                child_info,
                "link",
                Value::String(relative_link(&page_rel, &child_rel)),
            )?;
            match child_docs_path {
                Some(path) => setitem(child_info, "docs_path", Value::String(path))?,
                None => {
                    LOGGER.warning(&format!(
                        "Module docs not found at {}",
                        join(working_dir, &[&child_rel])
                    ));
                    setitem(child_info, "docs_path", Value::Null)?;
                }
            }
        }
        Ok(())
    }

    /// Check the final module tree against the docs on disk: the names of modules whose .md file is
    /// missing (plus "overview" if overview.md was never written).
    pub fn validate_generated_docs(&self, working_dir: &str) -> Result<Vec<String>, AnyError> {
        let module_tree_path = join(working_dir, &[MODULE_TREE_FILENAME]);
        if !path_exists(&module_tree_path) {
            return Ok(Vec::new());
        }
        let module_tree = file_manager::load_json(&module_tree_path)?;
        let empty = Map::new();
        // A tree that is no dict has no module names.
        let tree = match &module_tree {
            Some(Value::Object(map)) => map,
            _ => &empty,
        };
        Ok(find_missing_module_docs(tree, working_dir, true))
    }

    /// Generate documentation for all modules using dynamic programming approach: every missing page
    /// (leaves first, then the parents, then the overview; or the whole-repository agent when the tree
    /// is `{}`). Returns the absolute docs folder.
    pub async fn generate_module_documentation(
        &self,
        components: &IndexMap<String, Node>,
        leaf_nodes: &[String],
    ) -> Result<String, Raised> {
        if let Some(fake) = GENERATE_MODULE_DOCUMENTATION.get() {
            return fake(components, leaf_nodes).await;
        }
        // Prepare output directory
        let working_dir = abspath(&self.config.docs_dir);
        file_manager::ensure_directory(&working_dir)?;

        let module_tree_path = join(&working_dir, &[MODULE_TREE_FILENAME]);
        let module_tree = file_manager::load_json(&module_tree_path)?.unwrap_or(Value::Null);

        // The order comes from module_tree.json (it also carries the sub-modules agents inserted);
        // modules whose page exists return early in the agent or the parent step.
        let processing_order = Self::get_processing_order(as_tree(&module_tree, "items")?, None)?;
        let _phase = self.usage_ledger().in_phase("modules", "");
        self.generate_modules_in_order(
            components,
            leaf_nodes,
            &working_dir,
            &module_tree_path,
            &module_tree,
            &processing_order,
        )
        .await
    }

    /// `_generate_modules_in_order`
    async fn generate_modules_in_order(
        &self,
        components: &IndexMap<String, Node>,
        leaf_nodes: &[String],
        working_dir: &str,
        module_tree_path: &str,
        module_tree: &Value,
        processing_order: &[(Vec<String>, String)],
    ) -> Result<String, Raised> {
        // One copy of the components for every agent call.
        let shared_components = Arc::new(components.clone());
        let mut processed_modules: HashSet<String> = HashSet::new();
        let mut failures: Vec<String> = Vec::new();
        // Python's `module_key` keeps the value of the last iteration that set it.
        let mut module_key: Option<String> = None;

        if py_len(module_tree)? > 0 {
            for (module_path, module_name) in processing_order {
                let step = self
                    .process_module(
                        module_path,
                        module_name,
                        &shared_components,
                        working_dir,
                        module_tree_path,
                        &mut module_key,
                        &mut processed_modules,
                    )
                    .await;
                let Err(raised) = step else {
                    continue;
                };
                // one failed module must not abort the run
                let e = raised.exception()?;
                let Some(key) = module_key.clone() else {
                    return Err(UnboundLocalError {
                        name: "module_key".to_string(),
                    }
                    .into());
                };
                failures.push(format!("{key}: {e}"));
                LOGGER.error(&format!("Failed to process module {key}: {e}"));
                LOGGER.error(&format!("Traceback: {}", format_exc(e.as_ref())));
            }

            // Generate repo overview
            LOGGER.info("📚 Generating repository overview");
            self.generate_parent_module_docs(&[], working_dir, Some(components))
                .await?;
        } else {
            LOGGER.info("Processing whole repo because repo can fit in the context window");
            let repo_name = repo_name(&self.config.repo_path);
            let repo_overview_path = join(working_dir, &[&format!("{repo_name}.md")]);
            let overview_path = join(working_dir, &[OVERVIEW_FILENAME]);
            let paths = [repo_overview_path.clone(), overview_path.clone()];
            preserve_incomplete_overviews(&paths, async {
                let final_module_tree = self
                    .backend
                    .run_module_agent(
                        &repo_name,
                        shared_components.clone(),
                        complete_file_candidates(leaf_nodes, components, None),
                        Vec::new(),
                        working_dir,
                    )
                    .await?;
                validate_module_file_coverage(&final_module_tree, components, None)?;
                file_manager::save_json(&Value::Object(final_module_tree), module_tree_path)?;
                if path_exists(&repo_overview_path) {
                    crate::py::fs::replace(
                        &from_text(&repo_overview_path),
                        &from_text(&overview_path),
                    )?;
                }
                Ok(())
            })
            .await?;
        }

        // Also check resumed trees whose agents returned early because their pages already existed.
        match file_manager::load_json(module_tree_path)? {
            Some(tree) if truthy(&tree) => {
                validate_module_file_coverage(as_tree(&tree, "items")?, components, None)?;
            }
            _ => {}
        }

        // Move pages an agent saved in the wrong folder and fix links between pages
        organize_docs(working_dir, Some(config_layout(&self.config)), None)?;

        if !failures.is_empty() {
            return Err(BuiltinError::RuntimeError(format!(
                "Documentation failed for modules: {}",
                failures.join("; ")
            ))
            .into());
        }
        Ok(working_dir.to_string())
    }

    /// The body of the loop's `try` for one module.
    #[allow(clippy::too_many_arguments)]
    async fn process_module(
        &self,
        module_path: &[String],
        module_name: &str,
        components: &Arc<IndexMap<String, Node>>,
        working_dir: &str,
        module_tree_path: &str,
        module_key: &mut Option<String>,
        processed_modules: &mut HashSet<String>,
    ) -> Result<(), Raised> {
        // Reload module tree to get latest hierarchical structure from sub-agent modifications
        let module_tree = file_manager::load_json(module_tree_path)?.unwrap_or(Value::Null);

        // Get the module info from the tree
        let fresh = Value::Object(Map::new());
        let last = module_path.last();
        let mut module_info = &module_tree;
        for path_part in module_path {
            module_info = getitem(module_info, path_part)?;
            if Some(path_part) != last {
                module_info = as_tree(module_info, "get")?
                    .get("children")
                    .unwrap_or(&fresh);
            }
        }

        // Skip if already processed
        let key = module_path.join("/");
        *module_key = Some(key.clone());
        if processed_modules.contains(&key) {
            return Ok(());
        }

        // Process the module
        if Self::is_leaf_module(module_info)? {
            LOGGER.info(&format!("📄 Processing leaf module: {key}"));
            let core_component_ids = component_ids(getitem(module_info, "components")?)?;
            self.backend
                .run_module_agent(
                    module_name,
                    components.clone(),
                    core_component_ids,
                    module_path.to_vec(),
                    working_dir,
                )
                .await?;
        } else {
            LOGGER.info(&format!("📁 Processing parent module: {key}"));
            self.generate_parent_module_docs(module_path, working_dir, None)
                .await?;
        }

        processed_modules.insert(key);
        Ok(())
    }

    /// Generate documentation for a parent module based on its children's documentation; for the
    /// repository overview (`module_path == []`) `components` gives the artifact index of the prompt.
    /// Returns the tree as read from module_tree.json (`{}` when the file holds no dict).
    pub async fn generate_parent_module_docs(
        &self,
        module_path: &[String],
        working_dir: &str,
        components: Option<&IndexMap<String, Node>>,
    ) -> Result<Map<String, Value>, Raised> {
        let module_name = match module_path.last() {
            Some(name) => name.clone(),
            None => repo_name(&self.config.repo_path),
        };
        LOGGER.info(&format!(
            "Generating parent documentation for: {module_name}"
        ));

        // Load module tree
        let module_tree_path = join(working_dir, &[MODULE_TREE_FILENAME]);
        let module_tree = file_manager::load_json(&module_tree_path)?.unwrap_or(Value::Null);
        let tree = module_tree.as_object();
        let returned = || tree.cloned().unwrap_or_default();

        // Check if parent docs already exists (for the root module the path below is overview.md).
        let existing_docs_path = if module_path.is_empty() {
            None
        } else {
            resolve_module_doc_path(working_dir, &module_name, tree)
        };
        if let Some(existing) = &existing_docs_path {
            if reusable_overview(existing)? {
                LOGGER.info(&format!("✓ Parent docs already exists at {existing}"));
                return Ok(returned());
            }
        }
        let parent_docs_path = match existing_docs_path.as_deref().filter(|p| !p.is_empty()) {
            Some(existing) => existing.to_string(),
            None => join(
                working_dir,
                &[&module_doc_relpath(
                    module_path,
                    Some(config_layout(&self.config)),
                )],
            ),
        };
        if existing_docs_path.is_none() && reusable_overview(&parent_docs_path)? {
            LOGGER.info(&format!(
                "✓ Parent docs already exists at {parent_docs_path}"
            ));
            return Ok(returned());
        }

        // Create repo structure with 1-depth children doc paths and target indicator
        let repo_structure = self.build_overview_structure(
            as_tree(&module_tree, "values")?,
            module_path,
            working_dir,
        )?;
        let repo_structure = Value::Object(repo_structure);
        let structure_text = crate::py::json::dumps(&repo_structure, &DumpOptions::indent(2));

        let mut prompt = if module_path.is_empty() {
            format_template(
                REPO_OVERVIEW_PROMPT,
                &[
                    ("repo_name", module_name.as_str()),
                    ("repo_structure", structure_text.as_str()),
                ],
            )
        } else {
            format_template(
                MODULE_OVERVIEW_PROMPT,
                &[
                    ("module_name", module_name.as_str()),
                    ("repo_structure", structure_text.as_str()),
                ],
            )
        };
        if module_path.is_empty() {
            if let Some(components) = components.filter(|c| !c.is_empty()) {
                let artifact_index = render_artifact_index(components, 40);
                if !artifact_index.is_empty() {
                    prompt.push_str("\n\n");
                    prompt.push_str(&format_template(
                        REPO_OVERVIEW_ARTIFACT_ADDENDUM,
                        &[("artifact_index", artifact_index.as_str())],
                    ));
                }
            }
        }
        LOGGER.debug(&format!(
            "Overview prompt for {}: {} chars",
            module_name,
            prompt.chars().count()
        ));

        let children = read_child_docs(&repo_structure, module_path)?;
        let system_prompt = format_overview_system_prompt(Some(&self.config.get_prompt_addition()));

        let phase = if module_path.is_empty() {
            "overview"
        } else {
            "parent_modules"
        };
        let written = self
            .write_overview(
                &module_name,
                &parent_docs_path,
                &prompt,
                &children,
                system_prompt.as_deref(),
                phase,
            )
            .await;
        match written {
            Ok(()) => {
                LOGGER.debug(&format!(
                    "Successfully generated parent documentation for: {module_name}"
                ));
                Ok(returned())
            }
            Err(raised) => {
                let e = raised.exception()?;
                LOGGER.error(&format!(
                    "Error generating parent documentation for {module_name}: {e}"
                ));
                LOGGER.error(&format!("Traceback: {}", format_exc(e.as_ref())));
                Err(e.into())
            }
        }
    }

    /// The model call of a parent page, with one correction attempt.
    async fn write_overview(
        &self,
        module_name: &str,
        parent_docs_path: &str,
        prompt: &str,
        children: &IndexMap<String, String>,
        system_prompt: Option<&str>,
        phase: &str,
    ) -> Result<(), Raised> {
        let mut correction = String::new();
        let mut previous = String::new();
        for attempt in 0..2 {
            let request =
                bounded_overview_prompt(prompt, children, system_prompt, &correction, &previous)?;
            let parent_docs = {
                let _phase = self.usage_ledger().in_phase(phase, module_name);
                self.backend.complete(&request, None, system_prompt)?
            };
            let parent_content = overview_content(parent_docs.as_deref());
            let error = overview_error(&parent_content);
            match error {
                Some(reason) => {
                    correction = reason;
                    previous = parent_content;
                }
                None => {
                    let report = validate_mermaid_content(&parent_content, true).await;
                    if report.errors.is_empty() {
                        if !report.unavailable.is_empty() {
                            LOGGER.warning(&report.format(parent_docs_path));
                        } else if !report.repairs.is_empty() {
                            LOGGER.info(&report.format(parent_docs_path));
                        }
                        save_overview(&report.content, parent_docs_path)?;
                        return Ok(());
                    }
                    correction = report.format(parent_docs_path);
                    previous = report.content;
                }
            }
            if attempt == 1 {
                return Err(BuiltinError::RuntimeError(format!(
                    "Invalid documentation for {module_name} at {parent_docs_path} after one correction attempt: {correction}"
                ))
                .into());
            }
            LOGGER.warning(&format!(
                "Retrying documentation for {module_name}: {correction}"
            ));
        }
        Ok(())
    }

    /// Run the complete documentation generation process using dynamic programming. On ANY `Err` (an
    /// interrupt too) it logs two error lines, marks the ledger incomplete and writes the usage of the
    /// unfinished run into `<docs_dir>/metadata.json`, then returns the same `Err`.
    pub async fn run(&mut self) -> Result<(), Raised> {
        let artifacts = GenerationArtifacts::new(&from_text(&self.config.docs_dir));
        let Err(error) = crate::interrupt::catch(self.run_body()).await else {
            return Ok(());
        };
        LOGGER.error(&format!("Documentation generation failed: {error}"));
        LOGGER.error(&format!("Traceback: {}", format_exc_raised(&error)));
        self.usage_ledger().set_incomplete(true);
        match self.save_incomplete_report(&artifacts) {
            Ok(()) => {}
            Err(Raised::Exception(_)) => {
                LOGGER.warning("Could not save the incomplete run usage report")
            }
            Err(base @ Raised::Base(_)) => return Err(base),
        }
        Err(error)
    }

    /// The usage report of a failed or interrupted run, in `<docs_dir>/metadata.json`.
    fn save_incomplete_report(&self, artifacts: &GenerationArtifacts) -> Result<(), Raised> {
        let path = join(&self.config.docs_dir, &["metadata.json"]);
        let loaded = if path_exists(&path) {
            file_manager::load_json(&path)?
        } else {
            Some(Value::Object(Map::new()))
        };
        let mut metadata = match loaded {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        artifacts.add_generation_info(&mut metadata, &self.config);
        metadata.insert(
            "usage".to_string(),
            Value::Object(self.usage_ledger().summary()),
        );
        file_manager::ensure_directory(&self.config.docs_dir)?;
        match SAVE_METADATA.get() {
            Some(fake) => fake(&from_text(&path), &metadata),
            None => save_metadata(&from_text(&path), &metadata),
        }
    }

    /// The body of `run`'s `try`.
    async fn run_body(&mut self) -> Result<(), Raised> {
        // Build dependency graph
        let (components, leaf_nodes) = match BUILD_DEPENDENCY_GRAPH.get() {
            Some(fake) => fake(&mut self.config)?,
            None => self.graph_builder.build_dependency_graph()?,
        };
        LOGGER.debug(&format!("Found {} leaf nodes", leaf_nodes.len()));

        // Cluster modules
        let working_dir = abspath(&self.config.docs_dir);
        file_manager::ensure_directory(&working_dir)?;
        let first_module_tree_path = join(&working_dir, &[FIRST_MODULE_TREE_FILENAME]);
        let module_tree_path = join(&working_dir, &[MODULE_TREE_FILENAME]);

        let module_tree: Value = if path_exists(&first_module_tree_path) {
            LOGGER.debug(&format!("Module tree found at {first_module_tree_path}"));
            let module_tree =
                file_manager::load_json(&first_module_tree_path)?.unwrap_or(Value::Null);
            // Never clobber an existing module_tree.json with the cached first tree.
            if !path_exists(&module_tree_path) {
                file_manager::save_json(&module_tree, &module_tree_path)?;
            }
            module_tree
        } else {
            LOGGER.debug(&format!(
                "Module tree not found at {module_tree_path}, clustering modules"
            ));
            let tree = self.cluster(&components, &leaf_nodes)?;
            let tree = Value::Object(tree);
            file_manager::save_json(&tree, &first_module_tree_path)?;
            file_manager::save_json(&tree, &module_tree_path)?;
            delete_clustering_batch_cache(&working_dir, None);
            tree
        };

        let top_level = py_len(&module_tree)?;
        if top_level == 0 {
            LOGGER.info(
                "Module clustering produced no top-level modules; continuing in whole-repository documentation mode",
            );
        } else {
            LOGGER.info(&format!(
                "Grouped components into {top_level} top-level modules"
            ));
        }

        // Generate module documentation: leaf modules first, then parent modules
        let working_dir = self
            .generate_module_documentation(&components, &leaf_nodes)
            .await?;

        // Create documentation metadata
        self.create_documentation_metadata(&working_dir, &components, leaf_nodes.len())?;

        // Reconcile the final module tree against the docs on disk
        let missing_docs = self.validate_generated_docs(&working_dir)?;
        if !missing_docs.is_empty() {
            for module_name in &missing_docs {
                LOGGER.error(&format!(
                    "Module doc missing after generation: {module_name}.md"
                ));
            }
            return Err(IncompleteDocumentationError::new(missing_docs).into());
        }

        LOGGER.debug("Documentation generation completed successfully using dynamic programming!");
        LOGGER.debug("Processing order: leaf modules → parent modules → repository overview");
        LOGGER.debug(&format!("Documentation saved to: {working_dir}"));
        Ok(())
    }

    /// The clustering step of `run` for a folder with no first tree: the checked, deduped tree.
    fn cluster(
        &self,
        components: &IndexMap<String, Node>,
        leaf_nodes: &[String],
    ) -> Result<Map<String, Value>, Raised> {
        let clustering_tokens = get_module_token_count(components, None)?;
        let leaf_tokens = get_clustering_input_token_count(leaf_nodes, components)?;
        LOGGER.info(&format!(
            "Preparing {} leaf nodes for module clustering (code_tokens={}, leaf_tokens={}, threshold={})",
            leaf_nodes.len(),
            clustering_tokens,
            leaf_tokens,
            self.config.max_token_per_module
        ));
        // The configured clustering model (separate from main_model) when one is set.
        let cluster_model = Some(self.config.cluster_model.as_str()).filter(|m| !m.is_empty());
        let completer = |prompt: &str| {
            self.backend
                .complete(prompt, cluster_model, None)
                .map_err(Raised::from)
        };
        let mut module_tree = {
            let _phase = self.usage_ledger().in_phase("clustering", "");
            let args = ClusterArgs {
                completer: Some(&completer),
                ..Default::default()
            };
            let tree = match CLUSTER_MODULES.get() {
                Some(fake) => fake(leaf_nodes, components, &self.config, args)?,
                None => cluster_modules(leaf_nodes, components, &self.config, args)?,
            };
            if tree.is_empty() {
                tree
            } else {
                super_group_modules(tree, &self.config, Some(&completer))?
            }
        };
        // Artifact nodes the clustering LLM dropped get a fixed module.
        if self.config.artifacts_enabled {
            let min_tokens =
                usize::try_from(self.config.min_token_per_module.max(0)).unwrap_or(usize::MAX);
            module_tree = ensure_artifact_module(
                module_tree,
                leaf_nodes,
                components,
                ARTIFACT_MIN_SHARE,
                min_tokens,
            )?;
        }
        // Only freshly clustered trees are deduped.
        let module_tree = dedupe_module_tree_names(module_tree);
        validate_module_file_coverage(&module_tree, components, None)?;
        Ok(module_tree)
    }
}

/// The texts of the target's children pages, in tree order (a page that cannot be read is left out).
fn read_child_docs(
    repo_structure: &Value,
    module_path: &[String],
) -> Result<IndexMap<String, String>, AnyError> {
    let mut child_info = repo_structure;
    for part in module_path {
        child_info = getitem(getitem(child_info, part)?, "children")?;
    }
    let mut children = IndexMap::new();
    for (name, info) in as_tree(child_info, "items")? {
        let path = as_tree(info, "get")?
            .get("docs_path")
            .unwrap_or(&Value::Null);
        if !truthy(path) {
            continue;
        }
        let Value::String(path) = path else {
            return Err(BuiltinError::TypeError(format!(
                "expected str, bytes or os.PathLike object, not {}",
                py_type(path)
            ))
            .into());
        };
        let file = crate::py::env::absolute(&from_text(path));
        match crate::py::fs::read_text(&file, crate::py::text::Errors::Strict) {
            Ok(text) => {
                children.insert(name.clone(), text);
            }
            Err(exc) if is_os_or_unicode_error(&exc) => {
                LOGGER.warning(&format!("Cannot read child documentation {path}: {exc}"));
            }
            Err(exc) => return Err(exc),
        }
    }
    Ok(children)
}

/// `except (OSError, UnicodeError)`
fn is_os_or_unicode_error(e: &AnyError) -> bool {
    crate::py::exceptions::downcast::<OsError>(e).is_some()
        || matches!(
            crate::py::exceptions::downcast::<BuiltinError>(e),
            Some(BuiltinError::UnicodeDecodeError(_) | BuiltinError::UnicodeEncodeError(_))
        )
}

/// `monkeypatch.setattr(documentation_generator, "cluster_modules", fake)`.
pub type ClusterModulesFn = Arc<
    dyn for<'a> Fn(
            &'a [String],
            &'a IndexMap<String, Node>,
            &'a Config,
            ClusterArgs<'a>,
        ) -> Result<Map<String, Value>, Raised>
        + Send
        + Sync,
>;
pub static CLUSTER_MODULES: Patch<ClusterModulesFn> =
    Patch::new("codewiki.src.be.documentation_generator.cluster_modules");

/// `monkeypatch.setattr(documentation_generator, "save_metadata", fake)`.
pub type SaveMetadataFn =
    Arc<dyn Fn(&std::path::Path, &Map<String, Value>) -> Result<(), Raised> + Send + Sync>;
pub static SAVE_METADATA: Patch<SaveMetadataFn> =
    Patch::new("codewiki.src.be.documentation_generator.save_metadata");

/// `generator.graph_builder.build_dependency_graph = fake`. The fake gets the generator's own
/// config (Python's fake closes over `generator.config`, the one shared object), so it can change
/// the effective config the failure report records.
pub type BuildGraphFn =
    Arc<dyn Fn(&mut Config) -> Result<(IndexMap<String, Node>, Vec<String>), Raised> + Send + Sync>;
pub static BUILD_DEPENDENCY_GRAPH: Patch<BuildGraphFn> = Patch::new(
    "codewiki.src.be.documentation_generator.DocumentationGenerator.graph_builder.build_dependency_graph",
);

/// `monkeypatch.setattr(generator, "generate_module_documentation", fake)`.
pub type GenerateModuleDocumentationFn = Arc<
    dyn for<'a> Fn(
            &'a IndexMap<String, Node>,
            &'a [String],
        ) -> LocalBoxFuture<'a, Result<String, Raised>>
        + Send
        + Sync,
>;
pub static GENERATE_MODULE_DOCUMENTATION: Patch<GenerateModuleDocumentationFn> = Patch::new(
    "codewiki.src.be.documentation_generator.DocumentationGenerator.generate_module_documentation",
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("a tree is a JSON object"),
        }
    }

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_processing_order_children_first() {
        let flat = tree(json!({
            "module_a": {"components": ["src/a.py::A"], "children": {}},
            "module_b": {"components": ["src/b.py::B"], "children": {}},
        }));
        assert_eq!(
            DocumentationGenerator::get_processing_order(&flat, None).unwrap(),
            vec![
                (path(&["module_a"]), "module_a".to_string()),
                (path(&["module_b"]), "module_b".to_string())
            ]
        );

        let nested = tree(json!({
            "parent": {
                "components": [],
                "children": {"child": {"components": ["src/c.py::C"], "children": {}}},
            },
        }));
        assert_eq!(
            DocumentationGenerator::get_processing_order(&nested, None).unwrap(),
            vec![
                (path(&["parent", "child"]), "child".to_string()),
                (path(&["parent"]), "parent".to_string())
            ]
        );

        assert_eq!(
            DocumentationGenerator::get_processing_order(&Map::new(), None).unwrap(),
            vec![]
        );

        let prefixed = tree(json!({"x": {"children": [1]}}));
        assert_eq!(
            DocumentationGenerator::get_processing_order(&prefixed, Some(&path(&["root"])))
                .unwrap(),
            vec![(path(&["root", "x"]), "x".to_string())]
        );

        let broken = tree(json!({"x": ["not", "a", "dict"]}));
        let err = DocumentationGenerator::get_processing_order(&broken, None).unwrap_err();
        assert_eq!(
            err,
            BuiltinError::AttributeError("'list' object has no attribute 'get'".to_string())
        );
    }

    #[test]
    fn test_is_leaf_module() {
        assert!(DocumentationGenerator::is_leaf_module(&json!({"components": []})).unwrap());
        assert!(DocumentationGenerator::is_leaf_module(&json!({"children": {}})).unwrap());
        assert!(DocumentationGenerator::is_leaf_module(&json!({"children": null})).unwrap());
        assert!(DocumentationGenerator::is_leaf_module(&json!({"children": []})).unwrap());
        assert!(!DocumentationGenerator::is_leaf_module(&json!({"children": {"a": {}}})).unwrap());
        assert!(!DocumentationGenerator::is_leaf_module(&json!({"children": [1]})).unwrap());
        assert!(!DocumentationGenerator::is_leaf_module(&json!({"children": "x"})).unwrap());
        assert_eq!(
            DocumentationGenerator::is_leaf_module(&json!("text")).unwrap_err(),
            BuiltinError::AttributeError("'str' object has no attribute 'get'".to_string())
        );
        assert_eq!(
            DocumentationGenerator::is_leaf_module(&Value::Null).unwrap_err(),
            BuiltinError::AttributeError("'NoneType' object has no attribute 'get'".to_string())
        );
    }

    #[test]
    fn test_incomplete_documentation_error_text() {
        let err =
            IncompleteDocumentationError::new(vec!["alpha".to_string(), "overview".to_string()]);
        assert_eq!(
            err.to_string(),
            "Documentation generation finished but 2 module doc(s) are missing: alpha, overview"
        );
        assert_eq!(err.class_name(), "IncompleteDocumentationError");
        let any: AnyError = err.clone().into();
        assert_eq!(
            crate::py::exceptions::downcast::<IncompleteDocumentationError>(&any),
            Some(&err)
        );

        let unbound = UnboundLocalError {
            name: "module_key".to_string(),
        };
        assert_eq!(
            unbound.to_string(),
            "cannot access local variable 'module_key' where it is not associated with a value"
        );
        assert_eq!(unbound.class_name(), "UnboundLocalError");
    }

    #[test]
    fn test_python_value_helpers() {
        assert_eq!(
            getitem(&json!({"a": 1}), "b").unwrap_err().to_string(),
            "'b'"
        );
        assert_eq!(
            getitem(&json!([1]), "b").unwrap_err().to_string(),
            "list indices must be integers or slices, not str"
        );
        assert_eq!(
            getitem(&json!("s"), "b").unwrap_err().to_string(),
            "string indices must be integers, not 'str'"
        );
        assert_eq!(
            getitem(&json!(1.5), "b").unwrap_err().to_string(),
            "'float' object is not subscriptable"
        );
        assert_eq!(py_len(&json!("héllo")).unwrap(), 5);
        assert_eq!(
            py_len(&Value::Null).unwrap_err().to_string(),
            "object of type 'NoneType' has no len()"
        );
        assert!(
            !truthy(&json!(0))
                && !truthy(&json!(0.0))
                && !truthy(&json!(""))
                && truthy(&json!([0]))
        );
        let mut target = json!(true);
        assert_eq!(
            setitem(&mut target, "k", Value::Null)
                .unwrap_err()
                .to_string(),
            "'bool' object does not support item assignment"
        );
    }

    #[test]
    fn test_strip_components_keeps_order() {
        let mut t = tree(json!({
            "a": {"components": ["x"], "path": "p", "children": {"b": {"components": [], "children": {}}}},
            "c": 3,
        }));
        strip_components(&mut t).unwrap();
        assert_eq!(
            crate::py::json::dumps(&Value::Object(t), &DumpOptions::default()),
            r#"{"a": {"path": "p", "children": {"b": {"children": {}}}}, "c": 3}"#
        );
    }
}
