//! The adapter between the `generate` command and the docgen layer
//! (source `codewiki/cli/adapters/doc_generator.py`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::config::Config;
use crate::docgen::documentation_generator::{DocumentationGenerator, SaveMetadataFn};
use crate::docgen::generation_metadata::GenerationArtifacts;
use crate::docgen::updater::options::UpdateOptions;
use crate::docgen::updater::record::UpdateRecord;
use crate::interface::cli::models::job::{DocumentationJob, LLMConfig};
use crate::interface::cli::techdocs_generator::TechDocsResult;
use crate::interface::cli::utils::errors::CodeWikiError;
use crate::interface::cli::utils::progress::ProgressTracker;
use crate::llm::backend::UsageLedger;
use crate::py::exceptions::{downcast, AnyError, BuiltinError, OsError, Raised};
use crate::py::logging::Logger;
use crate::py::patch::Patch;
use crate::py::text::Errors;

/// `logging.getLogger(__name__)` of this module.
static LOGGER: Logger = Logger::new("codewiki.cli.adapters.doc_generator");
/// `logging.getLogger("codewiki.src.be")`: the parent of every backend logger.
static BACKEND_LOGGER: Logger = Logger::new("codewiki.src.be");

/// `str(path)` of a `Path`.
fn path_text(path: &Path) -> String {
    crate::py::path::pure(&crate::py::path::to_text(path))
}

/// `str(path.absolute())`.
fn absolute_text(path: &Path) -> String {
    path_text(&crate::py::env::absolute(path))
}

/// `os.path.exists(text)`.
fn exists_text(text: &str) -> bool {
    crate::py::env::absolute(&crate::py::path::from_text(text)).exists()
}

/// `type(v).__name__` of a value read from JSON.
fn type_name(v: &Value) -> &'static str {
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

/// Python's truth test of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `len(value)` of a value read from JSON: TypeError for a value that has no length.
fn py_len(v: &Value) -> Result<usize, BuiltinError> {
    match v {
        Value::Object(o) => Ok(o.len()),
        Value::Array(a) => Ok(a.len()),
        Value::String(s) => Ok(crate::py::text::char_len(s)),
        other => Err(BuiltinError::TypeError(format!(
            "object of type '{}' has no len()",
            type_name(other)
        ))),
    }
}

/// The AttributeError of `value.<attr>` on a JSON value that is no dict.
fn no_attribute(v: &Value, attr: &str) -> BuiltinError {
    BuiltinError::AttributeError(format!(
        "'{}' object has no attribute '{attr}'",
        type_name(v)
    ))
}

/// `int(x)` of a JSON number (a float is cut toward zero; a bool is 0 or 1).
fn py_int(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| u as i64))
            .unwrap_or_else(|| n.as_f64().map_or(0, |f| f.trunc() as i64)),
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    }
}

/// `except (OSError, ValueError)`: every OSError class, ValueError and its subclasses (UnicodeError,
/// json.JSONDecodeError).
fn is_os_or_value_error(e: &AnyError) -> bool {
    if downcast::<OsError>(e).is_some() || downcast::<crate::py::json::JSONDecodeError>(e).is_some()
    {
        return true;
    }
    matches!(
        downcast::<BuiltinError>(e),
        Some(
            BuiltinError::ValueError(_)
                | BuiltinError::UnicodeDecodeError(_)
                | BuiltinError::UnicodeEncodeError(_)
        )
    )
}

/// `_generated_files(working_dir)`: the sorted page paths, then the sorted `.json` file names.
pub fn generated_files(working_dir: &str) -> Result<Vec<String>, AnyError> {
    let mut pages: Vec<String> = crate::docgen::doc_layout::list_doc_files(working_dir, None)
        .into_values()
        .collect();
    pages.sort();
    let mut jsons: Vec<String> = crate::py::fs::listdir(&crate::py::path::from_text(working_dir))?
        .into_iter()
        .filter(|f| f.ends_with(".json"))
        .collect();
    jsons.sort();
    pages.extend(jsons);
    Ok(pages)
}

/// The `config: dict` that `generate` builds and `CLIDocumentationGenerator` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratorConfig {
    pub main_model: String,
    pub cluster_model: String,
    pub fallback_model: String,
    pub base_url: String,
    /// None: no stored key. Goes to `Config::from_cli` as "".
    pub api_key: Option<String>,
    pub provider: String,
    pub pricing: Map<String, Value>,
    pub aws_region: String,
    pub google_project: String,
    pub google_location: String,
    /// `AgentInstructions.to_dict()` of the merged instructions, or None.
    pub agent_instructions: Option<Map<String, Value>>,
    pub max_tokens: i64,
    pub min_token_per_module: i64,
    pub max_token_per_module: i64,
    pub max_token_per_leaf_module: i64,
    /// `generate` never sets it; the adapter reads it.
    pub max_leaf_nodes_per_cluster: i64,
    pub max_depth: i64,
    pub request_limit: i64,
    pub agent_retries: i64,
    pub use_gitignore: bool,
    pub prompt_caching: bool,
    pub artifacts_enabled: bool,
    pub artifact_token_budget: i64,
    pub with_prose: bool,
    pub layout: String,
    pub update: bool,
    /// `rung` and the overrides, as `generate` builds them.
    pub update_options: Map<String, Value>,
}

impl Default for GeneratorConfig {
    fn default() -> GeneratorConfig {
        GeneratorConfig {
            main_model: String::new(),
            cluster_model: String::new(),
            fallback_model: String::new(),
            base_url: String::new(),
            api_key: None,
            provider: "openai-compatible".to_string(),
            pricing: Map::new(),
            aws_region: "us-east-1".to_string(),
            google_project: String::new(),
            google_location: String::new(),
            agent_instructions: None,
            max_tokens: 32768,
            min_token_per_module: 1000,
            max_token_per_module: 36369,
            max_token_per_leaf_module: crate::docgen::config::DEFAULT_MAX_TOKEN_PER_LEAF_MODULE,
            max_leaf_nodes_per_cluster: 600,
            max_depth: 2,
            request_limit: 100,
            agent_retries: 3,
            use_gitignore: true,
            prompt_caching: true,
            artifacts_enabled: true,
            artifact_token_budget: 200_000,
            with_prose: false,
            layout: crate::docgen::config::DEFAULT_LAYOUT.to_string(),
            update: false,
            update_options: Map::new(),
        }
    }
}

/// The keyword arguments of `CLIDocumentationGenerator(..)` that have a default.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GeneratorOptions {
    pub verbose: bool,
    pub generate_html: bool,
    pub commit_id: Option<String>,
    pub techdocs_dir: Option<PathBuf>,
}

/// `monkeypatch.setattr(CLIDocumentationGenerator, "_configure_backend_logging", fake)`.
pub type ConfigureBackendLoggingFn = Arc<dyn Fn(&CLIDocumentationGenerator) + Send + Sync>;
pub static CONFIGURE_BACKEND_LOGGING: Patch<ConfigureBackendLoggingFn> = Patch::new(
    "codewiki.cli.adapters.doc_generator.CLIDocumentationGenerator._configure_backend_logging",
);

/// `_run_backend_generation` replaced on the class or on one instance.
pub type RunBackendGenerationFn =
    Arc<dyn Fn(&mut CLIDocumentationGenerator, &mut Config) -> Result<(), Raised> + Send + Sync>;
pub static RUN_BACKEND_GENERATION: Patch<RunBackendGenerationFn> = Patch::new(
    "codewiki.cli.adapters.doc_generator.CLIDocumentationGenerator._run_backend_generation",
);

/// `monkeypatch.setattr(doc_generator, "save_metadata", fake)`: asked by `finish_usage`.
pub static SAVE_METADATA: Patch<SaveMetadataFn> =
    Patch::new("codewiki.cli.adapters.doc_generator.save_metadata");

/// `CLIDocumentationGenerator`: runs one generation for the CLI, with progress lines and the job record.
pub struct CLIDocumentationGenerator {
    pub repo_path: PathBuf,
    pub output_dir: PathBuf,
    pub config: GeneratorConfig,
    pub verbose: bool,
    pub generate_html: bool,
    pub techdocs_dir: Option<PathBuf>,
    /// None until a TechDocs export was written.
    pub techdocs_result: Option<TechDocsResult>,
    pub commit_id: Option<String>,
    /// `ProgressTracker(total_stages=5, verbose=verbose)`.
    pub progress_tracker: ProgressTracker,
    /// The record of this run.
    pub job: DocumentationJob,
    /// The backend's ledger once the backend exists.
    pub usage_ledger: Option<UsageLedger>,
    pub generation_artifacts: Option<GenerationArtifacts>,
    pub backend_config: Option<Config>,
    pub last_update_record: Option<UpdateRecord>,
    pub prior_update_history: Option<Vec<Value>>,
    pub preserved_docs_dir: Option<String>,
    /// `monkeypatch.setattr(instance, "_run_backend_generation", fake)`: asked first by `generate`.
    pub run_backend_generation_override: Option<RunBackendGenerationFn>,
}

impl CLIDocumentationGenerator {
    /// `__init__`: keeps the arguments, makes the progress tracker and the job, configures logging.
    pub fn new(
        repo_path: &Path,
        output_dir: &Path,
        config: GeneratorConfig,
        options: GeneratorOptions,
    ) -> CLIDocumentationGenerator {
        let mut job = DocumentationJob::new();
        job.repository_path = path_text(repo_path);
        job.repository_name = crate::py::path::name(repo_path);
        job.output_directory = path_text(output_dir);
        job.llm_config = Some(LLMConfig {
            main_model: config.main_model.clone(),
            cluster_model: config.cluster_model.clone(),
            base_url: config.base_url.clone(),
        });
        let generator = CLIDocumentationGenerator {
            repo_path: repo_path.to_path_buf(),
            output_dir: output_dir.to_path_buf(),
            config,
            verbose: options.verbose,
            generate_html: options.generate_html,
            techdocs_dir: options.techdocs_dir,
            techdocs_result: None,
            commit_id: options.commit_id,
            progress_tracker: ProgressTracker::new(5, options.verbose),
            job,
            usage_ledger: None,
            generation_artifacts: None,
            backend_config: None,
            last_update_record: None,
            prior_update_history: None,
            preserved_docs_dir: None,
            run_backend_generation_override: None,
        };
        match CONFIGURE_BACKEND_LOGGING.get() {
            Some(fake) => fake(&generator),
            None => generator.configure_backend_logging(),
        }
        generator
    }

    /// `_configure_backend_logging()`: the backend logger gets one colored console handler (INFO on
    /// stdout when verbose, else WARNING on stderr) and stops propagating.
    pub fn configure_backend_logging(&self) {
        use crate::py::logging::{Handler, Stream, INFO, WARNING};
        let (level, stream) = if self.verbose {
            (INFO, Stream::Stdout)
        } else {
            (WARNING, Stream::Stderr)
        };
        BACKEND_LOGGER.clear_handlers();
        BACKEND_LOGGER.set_level(level);
        let formatter = crate::analysis::utils::logging_config::ColoredFormatter::new();
        BACKEND_LOGGER.add_handler(
            Handler::stream(stream)
                .set_level(level)
                .set_formatter(Arc::new(formatter)),
        );
        BACKEND_LOGGER.set_propagate(false);
    }

    /// `generate()`: the whole run; Ok is a copy of the finished job. On an error the job is marked
    /// failed, the usage report of the unfinished run is written and the same error is returned.
    pub fn generate(&mut self) -> Result<DocumentationJob, Raised> {
        self.generation_artifacts = Some(GenerationArtifacts::new(&self.output_dir));
        self.job.start();
        match self.generate_stages() {
            Ok(()) => Ok(self.job.clone()),
            Err(e) => {
                let message = if e.base().is_some() {
                    "Generation interrupted".to_string()
                } else {
                    e.to_string()
                };
                self.job.fail(&message);
                // An error here replaces `e`, as a raise inside Python's `except` arm does.
                self.finish_usage(true)?;
                Err(e)
            }
        }
    }

    /// The `try` body of `generate()`.
    fn generate_stages(&mut self) -> Result<(), Raised> {
        use crate::docgen::config::{set_cli_context, FromCliOptions};
        set_cli_context(true);

        let c = &self.config;
        let mut cfg = Config::from_cli(
            &path_text(&self.repo_path),
            &path_text(&self.output_dir),
            &c.base_url,
            c.api_key.as_deref().unwrap_or(""),
            &c.main_model,
            &c.cluster_model,
            FromCliOptions {
                fallback_model: c.fallback_model.clone(),
                provider: c.provider.clone(),
                aws_region: c.aws_region.clone(),
                google_project: c.google_project.clone(),
                google_location: c.google_location.clone(),
                max_tokens: c.max_tokens,
                min_token_per_module: c.min_token_per_module,
                max_token_per_module: c.max_token_per_module,
                max_token_per_leaf_module: c.max_token_per_leaf_module,
                max_leaf_nodes_per_cluster: c.max_leaf_nodes_per_cluster,
                max_depth: c.max_depth,
                request_limit: c.request_limit,
                agent_retries: c.agent_retries,
                agent_instructions: c.agent_instructions.clone(),
                use_gitignore: c.use_gitignore,
                prompt_caching: c.prompt_caching,
                pricing: Some(c.pricing.clone()),
                artifacts_enabled: c.artifacts_enabled,
                artifact_token_budget: c.artifact_token_budget,
                with_prose: c.with_prose,
                layout: c.layout.clone(),
                ..FromCliOptions::default()
            },
        )?;
        self.backend_config = Some(cfg.clone());

        // Instance patch, class patch, else the real coroutine under `asyncio.run`.
        let result = if let Some(fake) = self.run_backend_generation_override.clone() {
            fake(self, &mut cfg)
        } else if let Some(fake) = RUN_BACKEND_GENERATION.get() {
            fake(self, &mut cfg)
        } else {
            crate::rt::run(self.run_backend_generation(&mut cfg))
        };
        // Python shares the one Config object: keep what the run changed (the updater's layout).
        self.backend_config = Some(cfg);
        result?;

        crate::interrupt::check()?;
        self.record_usage_statistics();

        if self.generate_html {
            crate::interrupt::check()?;
            self.run_html_generation()?;
        }
        if self.techdocs_dir.is_some() {
            crate::interrupt::check()?;
            self.run_techdocs_generation()?;
        }

        crate::interrupt::check()?;
        self.finalize_job()?;
        self.finish_usage(false)?;
        self.job.complete();
        Ok(())
    }

    /// `_run_backend_generation(backend_config)`: stages 1 to 3.
    pub async fn run_backend_generation(
        &mut self,
        backend_config: &mut Config,
    ) -> Result<(), Raised> {
        use crate::docgen::updater::graph_store::{
            graph_file_path, prune_superseded_graphs, snapshot_old_graph,
        };

        // Stage 1: Dependency Analysis
        self.progress_tracker
            .start_stage(1, Some("Dependency Analysis"));
        if self.verbose {
            self.progress_tracker
                .update_stage(0.2, Some("Initializing dependency analyzer..."));
        }

        let mut doc_generator =
            DocumentationGenerator::new(backend_config.clone(), self.commit_id.clone(), None)?;
        self.usage_ledger = Some(doc_generator.usage_ledger());

        // Keep the previous graph before the builder overwrites it, so the updater can diff.
        let repo_text = path_text(&self.repo_path);
        let update_opts = self.update_options()?;
        let mut prev_graph_path = None;
        if update_opts.is_some() {
            prev_graph_path = snapshot_old_graph(&backend_config.dependency_graph_dir, &repo_text)?;
        }

        if self.verbose {
            self.progress_tracker
                .update_stage(0.5, Some("Parsing source files..."));
        }

        let (mut components, mut leaf_nodes) = match doc_generator
            .graph_builder
            .build_dependency_graph()
        {
            Ok(built) => built,
            Err(e) => {
                return Err(CodeWikiError::Api(format!("Dependency analysis failed: {e}")).into());
            }
        };
        self.job.statistics.total_files_analyzed = components.len() as i64;
        self.job.statistics.leaf_nodes = leaf_nodes.len() as i64;
        if self.verbose {
            self.progress_tracker.update_stage(
                0.8,
                Some(&format!(
                    "Analyzed {} files, found {} leaf nodes",
                    components.len(),
                    leaf_nodes.len()
                )),
            );
            let mut names: Vec<&String> = components.keys().collect();
            names.sort();
            for comp_name in names.iter().take(20) {
                self.progress_tracker
                    .update_stage(0.9, Some(&format!("  File: {comp_name}")));
            }
            if components.len() > 20 {
                self.progress_tracker.update_stage(
                    0.9,
                    Some(&format!("  ... and {} more files", components.len() - 20)),
                );
            }
        }
        self.progress_tracker.complete_stage(None);

        if let Some(opts) = update_opts {
            let outcome = self
                .run_incremental_update(
                    backend_config,
                    &mut doc_generator,
                    opts,
                    prev_graph_path,
                    &components,
                    &leaf_nodes,
                )
                .await?;
            if outcome == "incremental" || outcome == "no_change" {
                // Drop graphs left by earlier checkouts so the next update has exactly one to pick.
                let dir = &backend_config.dependency_graph_dir;
                prune_superseded_graphs(dir, &graph_file_path(dir, &repo_text))?;
                return Ok(());
            }
            // full_fallback / detector_failure: preserve the old docs, rebuild from scratch.
            self.move_docs_aside()?;
            let rebuilt = doc_generator.graph_builder.build_dependency_graph()?;
            components = rebuilt.0;
            leaf_nodes = rebuilt.1;
        }

        // Stage 2: Module Clustering
        self.progress_tracker
            .start_stage(2, Some("Module Clustering"));
        if self.verbose {
            self.progress_tracker
                .update_stage(0.5, Some("Clustering modules with LLM..."));
        }
        let working_dir = absolute_text(&self.output_dir);
        crate::docgen::file_manager::ensure_directory(&working_dir)?;
        let clustered = self.cluster_stage(
            backend_config,
            &doc_generator,
            &working_dir,
            &components,
            &leaf_nodes,
        );
        if let Err(raised) = clustered {
            let e = raised.exception()?;
            return Err(CodeWikiError::Api(format!("Module clustering failed: {e}")).into());
        }
        self.progress_tracker.complete_stage(None);

        // Stage 3: Documentation Generation
        self.progress_tracker
            .start_stage(3, Some("Documentation Generation"));
        if self.verbose {
            self.progress_tracker
                .update_stage(0.1, Some("Generating module documentation..."));
        }
        let generated: Result<(), Raised> = async {
            if self.verbose {
                let line = format!(
                    "Generating documentation for {} modules...",
                    self.job.module_count
                );
                self.progress_tracker.update_stage(0.2, Some(&line));
            }
            doc_generator
                .generate_module_documentation(&components, &leaf_nodes)
                .await?;
            if self.verbose {
                self.progress_tracker
                    .update_stage(0.9, Some("Creating repository overview..."));
            }
            doc_generator.create_documentation_metadata(
                &working_dir,
                &components,
                leaf_nodes.len(),
            )?;
            self.merge_update_summary(&working_dir, None)?;
            let files = generated_files(&working_dir)?;
            self.job.files_generated.extend(files);
            Ok(())
        }
        .await;
        if let Err(raised) = generated {
            let e = raised.exception()?;
            return Err(CodeWikiError::Api(format!("Documentation generation failed: {e}")).into());
        }

        // Outside the `try` above so that it is not reported as an API error.
        let missing_docs = doc_generator.validate_generated_docs(&working_dir)?;
        if !missing_docs.is_empty() {
            return Err(incomplete("Documentation generation finished", missing_docs).into());
        }
        self.progress_tracker.complete_stage(None);
        Ok(())
    }

    /// The clustering `try` block of stage 2: the module tree (cached or new), `job.module_count`, and
    /// the verbose lines. Every error of it becomes the caller's APIError.
    fn cluster_stage(
        &mut self,
        cfg: &Config,
        doc_generator: &DocumentationGenerator,
        working_dir: &str,
        components: &IndexMap<String, Node>,
        leaf_nodes: &[String],
    ) -> Result<(), Raised> {
        use crate::docgen::cluster_modules::{
            cluster_modules, ensure_artifact_module, get_clustering_input_token_count,
            super_group_modules, ClusterArgs, ARTIFACT_MIN_SHARE,
        };
        use crate::docgen::config::{FIRST_MODULE_TREE_FILENAME, MODULE_TREE_FILENAME};
        use crate::docgen::file_manager::{load_json, save_json};
        use crate::docgen::module_scope::{get_module_token_count, validate_module_file_coverage};

        let first_module_tree_path =
            crate::py::path::join(working_dir, &[FIRST_MODULE_TREE_FILENAME]);
        let module_tree_path = crate::py::path::join(working_dir, &[MODULE_TREE_FILENAME]);

        let module_tree: Value = if exists_text(&first_module_tree_path) {
            let tree = load_json(&first_module_tree_path)?.unwrap_or(Value::Null);
            // Never clobber an existing module_tree.json with the cached first tree.
            if !exists_text(&module_tree_path) {
                save_json(&tree, &module_tree_path)?;
            }
            if self.verbose {
                self.progress_tracker
                    .update_stage(0.5, Some("Loaded cached module tree"));
            }
            tree
        } else {
            if self.verbose {
                let clustering_tokens = get_module_token_count(components, None)?;
                let leaf_tokens = get_clustering_input_token_count(leaf_nodes, components)?;
                let line = format!(
                    "Preparing {} leaf nodes for clustering (code_tokens={clustering_tokens}, leaf_tokens={leaf_tokens}, threshold {})",
                    leaf_nodes.len(),
                    cfg.max_token_per_module
                );
                self.progress_tracker.update_stage(0.3, Some(&line));
                if (clustering_tokens as i64) <= cfg.max_token_per_module {
                    self.progress_tracker.update_stage(
                        0.4,
                        Some("Skipping LLM clustering; code size fits within the module token threshold"),
                    );
                } else {
                    self.progress_tracker
                        .update_stage(0.4, Some("Clustering modules with LLM..."));
                }
            }
            let cluster_model = Some(cfg.cluster_model.clone()).filter(|m| !m.is_empty());
            let backend = doc_generator.backend.clone();
            let completer = |p: &str| -> Result<Option<String>, Raised> {
                backend
                    .complete(p, cluster_model.as_deref(), None)
                    .map_err(Raised::from)
            };
            let ledger = doc_generator.usage_ledger();
            let mut tree = {
                let _phase = ledger.in_phase("clustering", "");
                let tree = cluster_modules(
                    leaf_nodes,
                    components,
                    cfg,
                    ClusterArgs {
                        completer: Some(&completer),
                        ..Default::default()
                    },
                )?;
                if tree.is_empty() {
                    tree
                } else {
                    super_group_modules(tree, cfg, Some(&completer))?
                }
            };
            // Artifact nodes the clustering LLM dropped get a fixed module.
            if cfg.artifacts_enabled {
                tree = ensure_artifact_module(
                    tree,
                    leaf_nodes,
                    components,
                    ARTIFACT_MIN_SHARE,
                    cfg.min_token_per_module.max(0) as usize,
                )?;
            }
            // Only freshly clustered trees are deduped.
            let tree = crate::docgen::module_naming::dedupe_module_tree_names(tree);
            validate_module_file_coverage(&tree, components, None)?;
            let tree = Value::Object(tree);
            save_json(&tree, &first_module_tree_path)?;
            save_json(&tree, &module_tree_path)?;
            crate::docgen::cluster_batch_cache::delete_clustering_batch_cache(working_dir, None);
            tree
        };

        let count = py_len(&module_tree)?;
        self.job.module_count = count as i64;

        if self.verbose {
            if count == 0 {
                self.progress_tracker.update_stage(
                    1.0,
                    Some("Created 0 modules; continuing in whole-repository documentation mode"),
                );
            } else {
                self.progress_tracker
                    .update_stage(1.0, Some(&format!("Created {count} modules")));
            }
            let tree = module_tree
                .as_object()
                .ok_or_else(|| no_attribute(&module_tree, "keys"))?;
            let mut names: Vec<&String> = tree.keys().collect();
            names.sort();
            for mod_name in names {
                let file_count = match &tree[mod_name] {
                    Value::Array(items) => items.len().to_string(),
                    _ => "?".to_string(),
                };
                self.progress_tracker.update_stage(
                    1.0,
                    Some(&format!("  Module: {mod_name} ({file_count} files)")),
                );
            }
        }
        Ok(())
    }

    /// `_update_options()`: `UpdateOptions` when this run is a component-level update, else None.
    pub fn update_options(&self) -> Result<Option<UpdateOptions>, BuiltinError> {
        if !self.config.update {
            return Ok(None);
        }
        let mut raw = self.config.update_options.clone();
        // `str(raw.pop("rung", "3") or "3")`
        let rung = match raw.shift_remove("rung") {
            Some(v) if truthy(&v) => crate::py::fmt::str_value(&v),
            _ => "3".to_string(),
        };
        if rung == "0" {
            return Ok(None); // the legacy path, handled in generate
        }
        if !crate::py::env::absolute(&self.output_dir.join("module_tree.json")).exists() {
            return Ok(None); // nothing to update against: a normal generation
        }
        UpdateOptions::from_rung(&rung, &raw).map(Some)
    }

    /// `_run_incremental_update(..)`: runs the `IncrementalUpdater`; returns its outcome text.
    pub async fn run_incremental_update(
        &mut self,
        backend_config: &mut Config,
        doc_generator: &mut DocumentationGenerator,
        update_opts: UpdateOptions,
        prev_graph_path: Option<String>,
        components: &IndexMap<String, Node>,
        leaf_nodes: &[String],
    ) -> Result<String, Raised> {
        use crate::docgen::updater::orchestrator::IncrementalUpdater;

        self.progress_tracker
            .start_stage(2, Some("Incremental Update"));
        let prev_commit = self.previous_commit()?;
        let mut revision = Map::new();
        revision.insert("old_commit".into(), prev_commit);
        revision.insert(
            "new_commit".into(),
            self.commit_id.clone().map_or(Value::Null, Value::String),
        );
        revision.insert(
            "repo_path".into(),
            Value::String(path_text(&self.repo_path)),
        );

        let ledger = doc_generator.usage_ledger();
        let backend = doc_generator.backend.clone();
        let record = {
            let mut updater =
                IncrementalUpdater::new(backend_config, backend, doc_generator, update_opts);
            self.last_update_record = Some(updater.record.clone());
            let result = {
                let _phase = ledger.in_phase("update", "");
                updater
                    .run(
                        prev_graph_path.as_deref(),
                        components,
                        leaf_nodes,
                        &revision,
                    )
                    .await
            };
            // Python's attribute IS the updater's record: keep it as the run left it, also on an error.
            self.last_update_record = Some(updater.record.clone());
            result?
        };
        self.last_update_record = Some(record.clone());

        if self.verbose {
            let summary = record.summary();
            let field = |k: &str| -> Result<String, BuiltinError> {
                summary
                    .get(k)
                    .map(crate::py::fmt::str_value)
                    .ok_or_else(|| BuiltinError::KeyError(k.to_string()))
            };
            let line = format!(
                "Update outcome: {} (diff {}, {} active leaves, {} LLM calls)",
                record.outcome,
                field("diff_counts")?,
                field("n_active")?,
                field("n_calls")?
            );
            self.progress_tracker.update_stage(0.9, Some(&line));
        }

        let working_dir = absolute_text(&self.output_dir);
        if record.outcome == "incremental" || record.outcome == "no_change" {
            // create_documentation_metadata rewrites metadata.json: keep the history of earlier updates.
            let prior_history = Self::read_update_history(&working_dir)?;
            doc_generator.create_documentation_metadata(
                &working_dir,
                components,
                leaf_nodes.len(),
            )?;
            self.merge_update_summary(&working_dir, Some(&prior_history))?;
            let files = generated_files(&working_dir)?;
            self.job.files_generated.extend(files);
            let tree_path = crate::py::path::join(&working_dir, &["module_tree.json"]);
            if exists_text(&tree_path) {
                let text = crate::py::fs::read_text(
                    &crate::py::path::from_text(&tree_path),
                    Errors::Strict,
                )?;
                let tree = crate::py::json::loads(&text)?;
                self.job.module_count = py_len(&tree)? as i64;
            }
            let missing_docs = doc_generator.validate_generated_docs(&working_dir)?;
            if !missing_docs.is_empty() {
                return Err(incomplete("Incremental update finished", missing_docs).into());
            }
        }
        self.progress_tracker.complete_stage(None);
        Ok(record.outcome)
    }

    /// `generation_info.commit_id` of `<output_dir>/metadata.json`, null when it cannot be read
    /// (`except (OSError, json.JSONDecodeError, AttributeError)`); a UnicodeDecodeError passes.
    fn previous_commit(&self) -> Result<Value, AnyError> {
        let path = self.output_dir.join("metadata.json");
        let text = match crate::py::fs::read_text(&path, Errors::Strict) {
            Ok(text) => text,
            Err(e) if downcast::<OsError>(&e).is_some() => return Ok(Value::Null),
            Err(e) => return Err(e),
        };
        let Ok(Value::Object(metadata)) = crate::py::json::loads(&text) else {
            return Ok(Value::Null);
        };
        match metadata.get("generation_info") {
            Some(Value::Object(info)) => Ok(info.get("commit_id").cloned().unwrap_or(Value::Null)),
            // `(x or {}).get(..)`: a falsy value gives None, a truthy non-dict an AttributeError.
            _ => Ok(Value::Null),
        }
    }

    /// `_move_docs_aside()`: keeps the previous docs (and the failed attempt's record) next to the
    /// output folder and starts again in an empty one.
    pub fn move_docs_aside(&mut self) -> Result<(), AnyError> {
        self.prior_update_history = Some(Self::read_update_history(&path_text(&self.output_dir))?);

        let commit = self
            .commit_id
            .as_deref()
            .filter(|c| !c.is_empty())
            .unwrap_or("unknown");
        let suffix = crate::py::text::slice(commit, None, Some(8));
        let name = crate::py::path::name(&self.output_dir);
        let parent = self
            .output_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let mut target = parent.join(format!("{name}.prev-{suffix}"));
        let mut n = 2;
        while crate::py::env::absolute(&target).exists() {
            target = parent.join(format!("{name}.prev-{suffix}-{n}"));
            n += 1;
        }
        crate::py::fs::replace(&self.output_dir, &target)?;
        crate::py::fs::makedirs(&self.output_dir, true)?;
        self.generation_artifacts = Some(GenerationArtifacts::new(&self.output_dir));
        let target_text = path_text(&target);
        self.preserved_docs_dir = Some(target_text.clone());
        if let Some(record) = self.last_update_record.as_mut() {
            record
                .detector_notes
                .push(format!("previous docs moved to {target_text}"));
        }
        if self.verbose {
            self.progress_tracker.update_stage(
                0.1,
                Some(&format!("Previous docs preserved at {target_text}")),
            );
        }
        Ok(())
    }

    /// `_read_update_history(working_dir)` (a static method): `update_history` of the folder's
    /// metadata.json when it is a list, else `[]`.
    pub fn read_update_history(working_dir: &str) -> Result<Vec<Value>, AnyError> {
        let path = crate::py::path::join(working_dir, &["metadata.json"]);
        let text =
            match crate::py::fs::read_text(&crate::py::path::from_text(&path), Errors::Strict) {
                Ok(text) => text,
                Err(e) if downcast::<OsError>(&e).is_some() => return Ok(Vec::new()),
                Err(e) => return Err(e),
            };
        let Ok(data) = crate::py::json::loads(&text) else {
            return Ok(Vec::new());
        };
        // `(json.load(f) or {}).get("update_history")`
        let history = match &data {
            Value::Object(map) => map.get("update_history"),
            other if !truthy(other) => None,
            other => return Err(no_attribute(other, "get").into()),
        };
        match history {
            Some(Value::Array(items)) => Ok(items.clone()),
            _ => Ok(Vec::new()),
        }
    }

    /// `_merge_update_summary(working_dir, prior_history=None)`.
    pub fn merge_update_summary(
        &mut self,
        working_dir: &str,
        prior_history: Option<&[Value]>,
    ) -> Result<(), AnyError> {
        let Some(record) = self.last_update_record.as_mut() else {
            return Ok(());
        };
        if let Some(ledger) = &self.usage_ledger {
            record.usage_report = Some(ledger.summary());
        }
        let mut summary = record.summary();
        if let Some(preserved) = self.preserved_docs_dir.as_deref().filter(|p| !p.is_empty()) {
            summary.insert("previous_docs".into(), Value::String(preserved.to_string()));
        }
        // `prior_history or self._prior_update_history`
        let prior = prior_history
            .filter(|h| !h.is_empty())
            .or(self.prior_update_history.as_deref());
        crate::docgen::updater::record::merge_into_metadata(working_dir, &summary, prior)?;
        match record.save(working_dir) {
            Err(e) if downcast::<OsError>(&e).is_none() => Err(e),
            _ => Ok(()),
        }
    }

    /// `_run_html_generation()`: stage 4, `index.html`.
    pub fn run_html_generation(&mut self) -> Result<(), AnyError> {
        use crate::interface::cli::html_generator::{HTMLGenerator, HtmlGenerateOptions};
        self.progress_tracker
            .start_stage(4, Some("HTML Generation"));
        let html_generator = HTMLGenerator::new(None);
        if self.verbose {
            self.progress_tracker
                .update_stage(0.3, Some("Loading module tree and metadata..."));
        }
        let repo_info = html_generator.detect_repository_info(&self.repo_path);
        let output_path = self.output_dir.join("index.html");
        html_generator.generate(
            &output_path,
            &repo_info.name,
            HtmlGenerateOptions {
                repository_url: repo_info.url.clone(),
                github_pages_url: repo_info.github_pages_url.clone(),
                docs_dir: Some(self.output_dir.clone()),
                ..Default::default()
            },
        )?;
        self.job.files_generated.push("index.html".to_string());
        if self.verbose {
            self.progress_tracker
                .update_stage(1.0, Some("Generated index.html"));
        }
        self.progress_tracker.complete_stage(None);
        Ok(())
    }

    /// `_run_techdocs_generation()`: stage 4, the TechDocs export. An OSError or ValueError of the export
    /// is a yellow warning: the docs are already written, a failed export does not fail the run.
    pub fn run_techdocs_generation(&mut self) -> Result<(), AnyError> {
        use crate::deps::click::{secho_err, Color, Style};
        use crate::interface::cli::techdocs_generator::{detect_repo_url, generate_techdocs};

        self.progress_tracker
            .start_stage(4, Some("TechDocs Export"));
        let Some(techdocs_dir) = self.techdocs_dir.clone() else {
            return Err(BuiltinError::TypeError(
                "expected str, bytes or os.PathLike object, not NoneType".to_string(),
            )
            .into());
        };
        let repo_url = detect_repo_url(Some(&path_text(&self.repo_path)));
        let site_name = crate::py::path::name(&self.repo_path);
        match generate_techdocs(
            &self.output_dir,
            &techdocs_dir,
            Some(&site_name),
            repo_url.as_deref(),
            None,
        ) {
            Ok(result) => self.techdocs_result = Some(result),
            Err(e) if is_os_or_value_error(&e) => {
                secho_err(
                    &format!(
                        "⚠ TechDocs export failed: {e}\n  Retry with: codewiki techdocs {} {}",
                        path_text(&self.output_dir),
                        path_text(&techdocs_dir)
                    ),
                    Style::fg(Color::Yellow),
                );
                self.progress_tracker.complete_stage(None);
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        if self.verbose {
            let pages = self.techdocs_result.as_ref().map_or(0, |r| r.pages);
            let line = format!("Wrote {pages} pages to {}", path_text(&techdocs_dir));
            self.progress_tracker.update_stage(1.0, Some(&line));
        }
        self.progress_tracker.complete_stage(None);
        Ok(())
    }

    /// `_record_usage_statistics()`: copies the run's token and cost totals from the ledger into the job.
    pub fn record_usage_statistics(&mut self) {
        let Some(ledger) = &self.usage_ledger else {
            return;
        };
        let summary = ledger.summary();
        let totals = summary
            .get("totals")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let zero = Value::from(0);
        // `int(sum(totals.get(k, 0) for k in (..)) or totals.get("total_tokens", 0))`
        let mut sum = Value::from(0);
        for key in ["input_tokens", "output_tokens"] {
            sum = crate::llm::backend::add_numbers(&sum, totals.get(key).unwrap_or(&zero));
        }
        let tokens = if truthy(&sum) {
            sum
        } else {
            totals.get("total_tokens").cloned().unwrap_or(zero)
        };
        let unpriced: Vec<String> = summary
            .get("unpriced_models")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|m| m.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let stats = &mut self.job.statistics;
        stats.total_tokens_used = py_int(&tokens);
        stats.total_cost_usd = match totals.get("cost_usd") {
            Some(Value::Number(n)) => Some(n.clone()),
            _ => None,
        };
        stats.usage_totals = totals;
        stats.usage_report = summary;
        stats.unpriced_models = unpriced;
    }

    /// `_finish_usage(incomplete=False)`: persists the final report, also when a stage failed. A failure
    /// to save it is a warning in the log and never hides the original error.
    pub fn finish_usage(&mut self, incomplete: bool) -> Result<(), Raised> {
        let Some(ledger) = self.usage_ledger.clone() else {
            return Ok(());
        };
        ledger.set_incomplete(incomplete);
        self.record_usage_statistics();
        let report = self.job.statistics.usage_report.clone();
        if let Err(raised) = self.save_usage_report(&report) {
            // `except Exception`: an interrupt passes on.
            let _ = raised.exception()?;
            LOGGER.warning("Could not save the run usage report");
        }
        if incomplete {
            let mut statistics = Map::new();
            statistics.insert("usage_report".into(), Value::Object(report));
            statistics.insert(
                "provider".into(),
                Value::String(self.config.provider.clone()),
            );
            crate::interface::cli::utils::instructions::echo_usage(&statistics)?;
        }
        Ok(())
    }

    /// The `try` block of `_finish_usage`: the report into metadata.json (and the update record).
    fn save_usage_report(&mut self, report: &Map<String, Value>) -> Result<(), Raised> {
        crate::py::fs::makedirs(&self.output_dir, true)?;
        let path = self.output_dir.join("metadata.json");
        // `except (OSError, ValueError)` and `if not isinstance(metadata, dict)`: {}
        let mut metadata = crate::py::fs::read_text(&path, Errors::Strict)
            .ok()
            .and_then(|text| crate::py::json::loads(&text).ok())
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        if let (Some(artifacts), Some(cfg)) = (&self.generation_artifacts, &self.backend_config) {
            artifacts.add_generation_info(&mut metadata, cfg);
        }
        metadata.insert("usage".into(), Value::Object(report.clone()));
        if let Some(record) = self.last_update_record.as_mut() {
            record.usage_report = Some(report.clone());
            record.save(&path_text(&self.output_dir))?;
            let mut summary = record.summary();
            if let Some(preserved) = self.preserved_docs_dir.as_deref().filter(|p| !p.is_empty()) {
                summary.insert("previous_docs".into(), Value::String(preserved.to_string()));
            }
            let mut history = match metadata.get("update_history") {
                Some(Value::Array(items)) => items.clone(),
                _ => Vec::new(),
            };
            let same_run = match history.last() {
                None => false,
                Some(Value::Object(last)) => {
                    last.get("run_id") == Some(&Value::String(record.run_id.clone()))
                }
                Some(other) => return Err(no_attribute(other, "get").into()),
            };
            if same_run {
                if let Some(last) = history.last_mut() {
                    *last = Value::Object(summary.clone());
                }
            } else {
                history.push(Value::Object(summary.clone()));
            }
            metadata.insert("last_update".into(), Value::Object(summary));
            metadata.insert("update_history".into(), Value::Array(history));
        }
        match SAVE_METADATA.get() {
            Some(fake) => fake(&path, &metadata),
            None => crate::docgen::generation_metadata::save_metadata(&path, &metadata),
        }
    }

    /// `_finalize_job()`: writes `job.to_json()` to `<output_dir>/metadata.json` when there is none.
    pub fn finalize_job(&self) -> Result<(), AnyError> {
        let metadata_path = self.output_dir.join("metadata.json");
        if !crate::py::env::absolute(&metadata_path).exists() {
            crate::py::fs::write_text(&metadata_path, &self.job.to_json())?;
        }
        Ok(())
    }
}

/// `IncompleteGenerationError("<what> but these module docs are missing: a.md, b.md", missing)`.
fn incomplete(what: &str, missing_docs: Vec<String>) -> CodeWikiError {
    let names: Vec<String> = missing_docs
        .iter()
        .map(|name| format!("{name}.md"))
        .collect();
    CodeWikiError::IncompleteGeneration {
        message: format!(
            "{what} but these module docs are missing: {}",
            names.join(", ")
        ),
        missing_modules: missing_docs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    fn quiet() -> crate::py::patch::PatchGuard {
        CONFIGURE_BACKEND_LOGGING.set(Arc::new(|_: &CLIDocumentationGenerator| {}))
    }

    fn temp_dir() -> PathBuf {
        crate::py::fs::mkdtemp("codewiki-adapter-").unwrap()
    }

    #[test]
    fn test_generator_config_default_matches_the_get_defaults() {
        let c = GeneratorConfig::default();
        assert_eq!(c.main_model, "");
        assert_eq!(c.cluster_model, "");
        assert_eq!(c.fallback_model, "");
        assert_eq!(c.base_url, "");
        assert_eq!(c.api_key, None);
        assert_eq!(c.provider, "openai-compatible");
        assert!(c.pricing.is_empty());
        assert_eq!(c.aws_region, "us-east-1");
        assert_eq!(c.google_project, "");
        assert_eq!(c.google_location, "");
        assert_eq!(c.agent_instructions, None);
        assert_eq!(c.max_tokens, 32768);
        assert_eq!(c.min_token_per_module, 1000);
        assert_eq!(c.max_token_per_module, 36369);
        assert_eq!(
            c.max_token_per_leaf_module,
            crate::docgen::config::DEFAULT_MAX_TOKEN_PER_LEAF_MODULE
        );
        assert_eq!(c.max_leaf_nodes_per_cluster, 600);
        assert_eq!(c.max_depth, 2);
        assert_eq!(c.request_limit, 100);
        assert_eq!(c.agent_retries, 3);
        assert!(c.use_gitignore);
        assert!(c.prompt_caching);
        assert!(c.artifacts_enabled);
        assert_eq!(c.artifact_token_budget, 200_000);
        assert!(!c.with_prose);
        assert_eq!(c.layout, crate::docgen::config::DEFAULT_LAYOUT);
        assert!(!c.update);
        assert!(c.update_options.is_empty());
        assert_eq!(
            GeneratorOptions::default(),
            GeneratorOptions {
                verbose: false,
                generate_html: false,
                commit_id: None,
                techdocs_dir: None
            }
        );
    }

    #[test]
    fn test_new_sets_job_paths_and_llm_config() {
        let _quiet = quiet();
        let config = GeneratorConfig {
            main_model: "main".into(),
            cluster_model: "cluster".into(),
            base_url: "http://llm".into(),
            ..Default::default()
        };
        let generator = CLIDocumentationGenerator::new(
            Path::new("/work/my-repo/"),
            Path::new("docs/./out"),
            config,
            GeneratorOptions {
                verbose: true,
                commit_id: Some("abc".into()),
                ..Default::default()
            },
        );
        assert_eq!(generator.job.repository_path, "/work/my-repo");
        assert_eq!(generator.job.repository_name, "my-repo");
        assert_eq!(generator.job.output_directory, "docs/out");
        assert_eq!(
            generator.job.llm_config,
            Some(LLMConfig {
                main_model: "main".into(),
                cluster_model: "cluster".into(),
                base_url: "http://llm".into(),
            })
        );
        assert_eq!(
            generator.job.status,
            crate::interface::cli::models::job::JobStatus::Pending
        );
        assert!(generator.verbose);
        assert!(!generator.generate_html);
        assert_eq!(generator.commit_id.as_deref(), Some("abc"));
        assert!(generator.usage_ledger.is_none());
        assert!(generator.techdocs_result.is_none());
        assert!(generator.last_update_record.is_none());
        assert!(generator.run_backend_generation_override.is_none());

        // The class patch is what `__init__` calls.
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let _patch =
            CONFIGURE_BACKEND_LOGGING.set(Arc::new(move |g: &CLIDocumentationGenerator| {
                seen.lock().unwrap().push(g.job.repository_name.clone());
            }));
        let _ = CLIDocumentationGenerator::new(
            Path::new("repo"),
            Path::new("out"),
            GeneratorConfig::default(),
            GeneratorOptions::default(),
        );
        assert_eq!(*calls.lock().unwrap(), vec!["repo".to_string()]);
    }

    #[test]
    fn test_record_usage_statistics_sums_input_and_output() {
        use crate::llm::backend::AddOptions;
        let _quiet = quiet();
        let mut generator = CLIDocumentationGenerator::new(
            Path::new("repo"),
            Path::new("out"),
            GeneratorConfig::default(),
            GeneratorOptions::default(),
        );
        // No ledger: nothing changes.
        generator.record_usage_statistics();
        assert_eq!(generator.job.statistics, Default::default());

        let ledger = UsageLedger::new();
        generator.usage_ledger = Some(ledger.clone());
        generator.record_usage_statistics();
        assert_eq!(generator.job.statistics.total_tokens_used, 0);
        assert_eq!(
            generator
                .job
                .statistics
                .total_cost_usd
                .as_ref()
                .and_then(|n| n.as_f64()),
            Some(0.0)
        );

        let usage = json!({
            "input_tokens": 100, "output_tokens": 20, "cache_read_tokens": 40,
            "cache_write_tokens": 10, "cost_usd": 0.001
        });
        ledger.add(
            "request",
            "",
            usage.as_object(),
            AddOptions {
                model: Some("main".into()),
                ..Default::default()
            },
        );
        generator.record_usage_statistics();
        let stats = &generator.job.statistics;
        assert_eq!(stats.total_tokens_used, 120);
        assert_eq!(
            stats.total_cost_usd.as_ref().and_then(|n| n.as_f64()),
            Some(0.001)
        );
        assert!(stats.usage_report.contains_key("totals"));
        assert_eq!(stats.usage_totals.get("input_tokens"), Some(&json!(100)));
    }

    #[test]
    fn test_read_update_history_cases() {
        let dir = temp_dir();
        let wd = crate::py::path::to_text(&dir);
        let metadata = dir.join("metadata.json");
        // No file: [].
        assert!(CLIDocumentationGenerator::read_update_history(&wd)
            .unwrap()
            .is_empty());
        // Not JSON: [].
        crate::py::fs::write_text(&metadata, "{nope").unwrap();
        assert!(CLIDocumentationGenerator::read_update_history(&wd)
            .unwrap()
            .is_empty());
        // Falsy JSON: [].
        crate::py::fs::write_text(&metadata, "[]").unwrap();
        assert!(CLIDocumentationGenerator::read_update_history(&wd)
            .unwrap()
            .is_empty());
        // Truthy JSON that is no dict: AttributeError.
        crate::py::fs::write_text(&metadata, "[1]").unwrap();
        let err = CLIDocumentationGenerator::read_update_history(&wd).unwrap_err();
        assert_eq!(err.class_name(), "AttributeError");
        assert_eq!(err.to_string(), "'list' object has no attribute 'get'");
        // A history that is no list: [].
        crate::py::fs::write_text(&metadata, r#"{"update_history": {"a": 1}}"#).unwrap();
        assert!(CLIDocumentationGenerator::read_update_history(&wd)
            .unwrap()
            .is_empty());
        crate::py::fs::write_text(&metadata, r#"{"update_history": [{"run_id": "x"}, 2]}"#)
            .unwrap();
        assert_eq!(
            CLIDocumentationGenerator::read_update_history(&wd).unwrap(),
            vec![json!({"run_id": "x"}), json!(2)]
        );
        // Not UTF-8: the UnicodeDecodeError passes.
        crate::py::fs::write_bytes(&metadata, b"{\"a\": \"\xff\"}").unwrap();
        let err = CLIDocumentationGenerator::read_update_history(&wd).unwrap_err();
        assert_eq!(err.class_name(), "UnicodeDecodeError");
        crate::py::fs::rmtree(&dir, true).unwrap();
    }

    #[test]
    fn test_update_options_none_cases_and_finalize_job() {
        let _quiet = quiet();
        let dir = temp_dir();
        let mut generator = CLIDocumentationGenerator::new(
            &dir,
            &dir,
            GeneratorConfig::default(),
            GeneratorOptions::default(),
        );
        assert!(generator.update_options().unwrap().is_none());
        generator.config.update = true;
        generator.config.update_options = json!({"rung": 0, "k_hop": null})
            .as_object()
            .cloned()
            .unwrap();
        assert!(generator.update_options().unwrap().is_none());
        generator.config.update_options = json!({"rung": "2"}).as_object().cloned().unwrap();
        // No module_tree.json: a normal generation.
        assert!(generator.update_options().unwrap().is_none());

        generator.finalize_job().unwrap();
        let text = crate::py::fs::read_text(&dir.join("metadata.json"), Errors::Strict).unwrap();
        assert_eq!(text, generator.job.to_json());
        // An existing file is left alone.
        crate::py::fs::write_text(&dir.join("metadata.json"), "{}").unwrap();
        generator.finalize_job().unwrap();
        let text = crate::py::fs::read_text(&dir.join("metadata.json"), Errors::Strict).unwrap();
        assert_eq!(text, "{}");
        crate::py::fs::rmtree(&dir, true).unwrap();
    }

    #[test]
    fn test_finish_usage_writes_report_through_save_metadata() {
        use crate::py::exceptions::BaseError;
        let _quiet = quiet();
        let dir = temp_dir();
        let saved: Arc<Mutex<Vec<Map<String, Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = saved.clone();
        let _save = SAVE_METADATA.set(Arc::new(
            move |_path: &Path, metadata: &Map<String, Value>| {
                sink.lock().unwrap().push(metadata.clone());
                Ok(())
            },
        ));
        let mut generator = CLIDocumentationGenerator::new(
            &dir,
            &dir,
            GeneratorConfig::default(),
            GeneratorOptions::default(),
        );
        // No ledger: nothing is written.
        generator.finish_usage(false).unwrap();
        assert!(saved.lock().unwrap().is_empty());

        crate::py::fs::write_text(
            &dir.join("metadata.json"),
            r#"{"generation_info": {"commit_id": "old"}}"#,
        )
        .unwrap();
        generator.usage_ledger = Some(UsageLedger::new());
        generator.finish_usage(false).unwrap();
        {
            let saved = saved.lock().unwrap();
            assert_eq!(saved.len(), 1);
            let keys: Vec<&str> = saved[0].keys().map(String::as_str).collect();
            assert_eq!(keys, ["generation_info", "usage"]);
            assert_eq!(saved[0]["generation_info"], json!({"commit_id": "old"}));
            assert_eq!(
                saved[0]["usage"],
                Value::Object(generator.job.statistics.usage_report.clone())
            );
        }

        // A failing save is a warning; an interrupt from it passes.
        let _fail = SAVE_METADATA.set(Arc::new(|_: &Path, _: &Map<String, Value>| {
            Err(Raised::from(BuiltinError::RuntimeError("disk".into())))
        }));
        let capture = crate::py::logging::capture();
        generator.finish_usage(false).unwrap();
        assert!(capture
            .messages()
            .contains(&"Could not save the run usage report".to_string()));
        let _interrupt = SAVE_METADATA.set(Arc::new(|_: &Path, _: &Map<String, Value>| {
            Err(Raised::Base(BaseError::KeyboardInterrupt(String::new())))
        }));
        let err = generator.finish_usage(false).unwrap_err();
        assert!(err.is_keyboard_interrupt());
        crate::py::fs::rmtree(&dir, true).unwrap();
    }
}
