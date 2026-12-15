//! The `generate` command (`codewiki/cli/commands/generate.py`; `codewiki/cli/commands/__init__.py` holds
//! nothing to translate).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::deps::click::{self, ClickError, Color, Command, Opt, ParamType, Params, Style};
use crate::interface::cli::adapters::doc_generator::{
    CLIDocumentationGenerator, GeneratorConfig, GeneratorOptions,
};
use crate::interface::cli::utils::logging::CLILogger;
use crate::py;
use crate::py::exceptions::{downcast, AnyError, BuiltinError, OsError};
use crate::py::patch::Patch;
use crate::py::text::Errors;

/// The docstring of `generate_command`.
const GENERATE_HELP: &str = "
    Generate comprehensive documentation for a code repository.

    Analyzes the current repository and generates documentation using LLM-powered
    analysis. Documentation is output to ./docs/ by default.

    Examples:

    \u{8}
    # Basic generation
    $ codewiki generate

    \u{8}
    # With git branch creation and GitHub Pages
    $ codewiki generate --create-branch --github-pages

    \u{8}
    # Also export a Backstage TechDocs project to ./techdocs
    $ codewiki generate --techdocs

    \u{8}
    # Force full regeneration
    $ codewiki generate --no-cache

    \u{8}
    # Analyze ignored files as well
    $ codewiki generate --no-gitignore

    \u{8}
    # C# project: only .cs files, exclude tests
    $ codewiki generate --include \"*.cs\" --exclude \"*Tests*,*Specs*\"

    \u{8}
    # Focus on specific modules with architecture docs
    $ codewiki generate --focus \"src/core,src/api\" --doc-type architecture

    \u{8}
    # Custom instructions
    $ codewiki generate --instructions \"Focus on public APIs and include usage examples\"

    \u{8}
    # Override max tokens for this generation
    $ codewiki generate --max-tokens 16384

    \u{8}
    # Set all max token limits
    $ codewiki generate --max-tokens 32768 --max-token-per-module 40000 --max-token-per-leaf-module 20000

    \u{8}
    # Override max depth for hierarchical decomposition
    $ codewiki generate --max-depth 3

    \u{8}
    # Use other models for this generation
    $ codewiki generate --main-model claude-haiku-5-5 --cluster-model claude-haiku-5-5
    ";

/// The command `generate`.
pub fn generate_command() -> Command {
    Command::new("generate")
        .help(GENERATE_HELP)
        .param(
            Opt::new(&["--output", "-o"])
                .ty(ParamType::path())
                .default("docs")
                .help("Output directory for generated documentation (default: ./docs)"),
        )
        .param(Opt::new(&["--create-branch"]).flag().help("Create a new git branch for documentation changes"))
        .param(Opt::new(&["--github-pages"]).flag().help("Generate index.html for GitHub Pages deployment"))
        .param(
            Opt::new(&["--techdocs"])
                .flag()
                .help("Also export a Backstage TechDocs project (mkdocs.yml + docs/) to --techdocs-dir"),
        )
        .param(
            Opt::new(&["--techdocs-dir"])
                .ty(ParamType::Path { file_okay: false, dir_okay: true, as_path: false })
                .default("techdocs")
                .show_default()
                .help("Where --techdocs writes the TechDocs project (outside the --output directory)"),
        )
        .param(Opt::new(&["--no-cache"]).flag().help("Force full regeneration, ignoring cache"))
        .param(
            Opt::new(&["--include", "-i"])
                .ty(ParamType::String)
                .help("Comma-separated file patterns to include (e.g., '*.cs,*.py'). Overrides defaults."),
        )
        .param(
            Opt::new(&["--exclude", "-e"])
                .ty(ParamType::String)
                .help("Comma-separated patterns to exclude (e.g., '*Tests*,*Specs*,test_*')"),
        )
        .param(
            Opt::new(&["--focus", "-f"])
                .ty(ParamType::String)
                .help("Comma-separated modules/paths to focus on (e.g., 'src/core,src/api')"),
        )
        .param(
            Opt::new(&["--doc-type", "-t"])
                .ty(ParamType::choice(&["api", "architecture", "user-guide", "developer"], false))
                .help("Type of documentation to generate"),
        )
        .param(
            Opt::new(&["--instructions"])
                .ty(ParamType::String)
                .help("Custom instructions for the documentation agent"),
        )
        .param(Opt::new(&["--language", "-l"]).ty(ParamType::String).help(
            "Language of the generated documentation, as a code or name (e.g. 'ja', 'Japanese', 'vi'). \
             Filenames and module names stay ASCII. Default: English, or the language stored in \
             metadata.json when used with --update",
        ))
        .param(
            Opt::new(&["--use-gitignore/--no-gitignore"])
                .help("Apply Git ignore rules during analysis (default: enabled)"),
        )
        .param(Opt::new(&["--verbose", "-v"]).flag().help("Show detailed progress and debug information"))
        .param(
            Opt::new(&["--max-tokens"])
                .ty(ParamType::Int)
                .help("Maximum tokens for LLM response (overrides config)"),
        )
        .param(
            Opt::new(&["--min-token-per-module"])
                .ty(ParamType::int_range_min(1))
                .help("Minimum code tokens per standalone module (default: 1000)"),
        )
        .param(
            Opt::new(&["--max-token-per-module"])
                .ty(ParamType::Int)
                .help("Maximum tokens per module for clustering (overrides config)"),
        )
        .param(
            Opt::new(&["--max-token-per-leaf-module"])
                .ty(ParamType::Int)
                .help("Base code-token threshold to allow delegation (overrides config)"),
        )
        .param(
            Opt::new(&["--max-depth"])
                .ty(ParamType::Int)
                .help("Maximum depth for hierarchical decomposition (overrides config)"),
        )
        .param(
            Opt::new(&["--request-limit"])
                .ty(ParamType::int_range_min(1))
                .help("Maximum model requests per agent run (overrides config)"),
        )
        .param(
            Opt::new(&["--agent-retries"])
                .ty(ParamType::int_range_min(0))
                .help("Retries for a failing agent tool call (overrides config)"),
        )
        .param(Opt::new(&["--prompt-caching/--no-prompt-caching"]).help(
            "Add prompt-cache breakpoints to agentic LLM calls; auto-falls back to \
             normal calls if the provider rejects them (default: enabled)",
        ))
        .param(Opt::new(&["--main-model"]).help("Model for documentation agents (overrides config)"))
        .param(Opt::new(&["--cluster-model"]).help("Model for module clustering (overrides config)"))
        .param(Opt::new(&["--fallback-model"]).help("Model used when the main model fails (overrides config)"))
        .param(Opt::new(&["--artifacts/--no-artifacts"]).default(true).help(
            "Document build, CI, container, packaging, manifest, config, schema and \
             script files as part of the dependency graph (default: enabled)",
        ))
        .param(
            Opt::new(&["--artifact-token-budget"])
                .ty(ParamType::Int)
                .default(200_000i64)
                .show_default()
                .help("Total token budget for artifact file contents added to the graph"),
        )
        .param(
            Opt::new(&["--with-prose"])
                .flag()
                .help("Also read the root README and docs/ as a `prose` artifact class (off by default)"),
        )
        .param(Opt::new(&["--flat"]).flag().help(
            "Save every page in the output directory root instead of folders mirroring the \
             module tree (for small models that struggle with relative links). --update keeps the \
             layout the docs were generated with",
        ))
        .param(Opt::new(&["--artifact-exclude"]).ty(ParamType::String).help(
            "Comma-separated patterns skipped by artifact analysis (e.g. 'docker/data/*,config/generated/*')",
        ))
        .param(
            Opt::new(&["--update"])
                .flag()
                .help("Incremental update: only regenerate modules affected by changes since last generation"),
        )
        .param(
            Opt::new(&["--update-rung"])
                .ty(ParamType::choice(&["0", "1", "2", "3", "3b"], true))
                .default("3")
                .show_default()
                .help(
                    "Incremental updater variant used with --update. 0 = legacy file-level \
                     invalidation; 1-3 = component-level updater ablation rungs; 3b = rung 3 with 2 hops.",
                ),
        )
        .param(Opt::new(&["--tau-ren"]).ty(ParamType::Float).help("Rename similarity threshold (default 0.95)."))
        .param(
            Opt::new(&["--tau-nb"])
                .ty(ParamType::Float)
                .help("Neighbour-majority routing share (default 0.5)."),
        )
        .param(
            Opt::new(&["--tau-grow"])
                .ty(ParamType::Float)
                .help("Leaf growth share that re-clusters (default 0.33)."),
        )
        .param(
            Opt::new(&["--tau-full"])
                .ty(ParamType::Float)
                .help("Active-leaf share that forces a full build (default 0.5)."),
        )
        .param(
            Opt::new(&["--tau-tree"])
                .ty(ParamType::Float)
                .help("Structural-change share that forces a full build (default 0.3)."),
        )
        .param(Opt::new(&["--k-hop"]).ty(ParamType::Int).help("Dependency hops followed for Up (default 1)."))
        .param(
            Opt::new(&["--max-diff-tokens"])
                .ty(ParamType::Int)
                .help("Cap on one component diff in a report (default 8000)."),
        )
        .param(Opt::new(&["--no-ownership-closure"]).flag().default(false).help(
            "Do not give changed components that no module tracks an effective owner by the \
             placement rules; such changes then reach no page (default: give one).",
        ))
        .param(Opt::new(&["--compare-to"]).ty(ParamType::String).help(
            "Commit hash to compare against for incremental updates (overrides stored commit in metadata.json)",
        ))
        .callback(|_ctx, params| run_generate(&GenerateArgs::from_params(params)))
}

/// The keyword arguments of `generate_command` that its body reads.
#[derive(Debug, Clone)]
struct GenerateArgs {
    output: String,
    create_branch: bool,
    github_pages: bool,
    techdocs: bool,
    techdocs_dir: String,
    // `--no-cache` is accepted and never read, as in the source.
    include: Option<String>,
    exclude: Option<String>,
    focus: Option<String>,
    doc_type: Option<String>,
    instructions: Option<String>,
    language: Option<String>,
    use_gitignore: Option<bool>,
    verbose: bool,
    max_tokens: Option<i64>,
    max_token_per_module: Option<i64>,
    max_token_per_leaf_module: Option<i64>,
    max_depth: Option<i64>,
    request_limit: Option<i64>,
    agent_retries: Option<i64>,
    prompt_caching: Option<bool>,
    min_token_per_module: Option<i64>,
    main_model: Option<String>,
    cluster_model: Option<String>,
    fallback_model: Option<String>,
    artifacts: bool,
    artifact_token_budget: i64,
    with_prose: bool,
    flat: bool,
    artifact_exclude: Option<String>,
    update: bool,
    compare_to: Option<String>,
    update_rung: String,
    tau_ren: Option<f64>,
    tau_nb: Option<f64>,
    tau_grow: Option<f64>,
    tau_full: Option<f64>,
    tau_tree: Option<f64>,
    k_hop: Option<i64>,
    max_diff_tokens: Option<i64>,
    no_ownership_closure: bool,
}

impl GenerateArgs {
    fn from_params(p: &Params) -> GenerateArgs {
        let text = |name: &str| p.str(name).map(str::to_string);
        GenerateArgs {
            output: text("output").unwrap_or_else(|| "docs".to_string()),
            create_branch: p.flag("create_branch"),
            github_pages: p.flag("github_pages"),
            techdocs: p.flag("techdocs"),
            techdocs_dir: text("techdocs_dir").unwrap_or_else(|| "techdocs".to_string()),
            include: text("include"),
            exclude: text("exclude"),
            focus: text("focus"),
            doc_type: text("doc_type"),
            instructions: text("instructions"),
            language: text("language"),
            use_gitignore: p.bool("use_gitignore"),
            verbose: p.flag("verbose"),
            max_tokens: p.int("max_tokens"),
            max_token_per_module: p.int("max_token_per_module"),
            max_token_per_leaf_module: p.int("max_token_per_leaf_module"),
            max_depth: p.int("max_depth"),
            request_limit: p.int("request_limit"),
            agent_retries: p.int("agent_retries"),
            prompt_caching: p.bool("prompt_caching"),
            min_token_per_module: p.int("min_token_per_module"),
            main_model: text("main_model"),
            cluster_model: text("cluster_model"),
            fallback_model: text("fallback_model"),
            artifacts: p.bool("artifacts").unwrap_or(true),
            artifact_token_budget: p.int("artifact_token_budget").unwrap_or(200_000),
            with_prose: p.flag("with_prose"),
            flat: p.flag("flat"),
            artifact_exclude: text("artifact_exclude"),
            update: p.flag("update"),
            compare_to: text("compare_to"),
            update_rung: text("update_rung").unwrap_or_else(|| "3".to_string()),
            tau_ren: p.float("tau_ren"),
            tau_nb: p.float("tau_nb"),
            tau_grow: p.float("tau_grow"),
            tau_full: p.float("tau_full"),
            tau_tree: p.float("tau_tree"),
            k_hop: p.int("k_hop"),
            max_diff_tokens: p.int("max_diff_tokens"),
            no_ownership_closure: p.flag("no_ownership_closure"),
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Small helpers: Python's truth test, type names and texts

/// Python's truth test of an optional text: None and "" are false.
fn truthy_text(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|s| !s.is_empty())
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

/// `type(value).__name__` of a value read from JSON.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.is_f64() {
                "float"
            } else {
                "int"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `str(b)` of a bool.
fn py_bool(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}

/// `'<type>' object has no attribute '<attr>'`.
fn no_attribute(value: &Value, attr: &str) -> BuiltinError {
    BuiltinError::AttributeError(format!(
        "'{}' object has no attribute '{}'",
        type_name(value),
        attr
    ))
}

/// `Path(text).expanduser().resolve()`.
fn expand_resolve(text: &str) -> PathBuf {
    py::path::resolve(&py::path::from_text(&py::path::expanduser(text)))
}

/// `Path.read_text()` of a JSON file of the tool: `Ok(None)` for what the source catches (an OSError
/// of the read, a JSONDecodeError); a UnicodeDecodeError goes on as `Err`.
fn read_json_file(path: &Path) -> Result<Option<Value>, AnyError> {
    let text = match py::fs::read_text(path, Errors::Strict) {
        Ok(text) => text,
        Err(e) if downcast::<OsError>(&e).is_some() => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(py::json::loads(&text).ok())
}

// ---------------------------------------------------------------------------------------------------
// Public helpers

/// `parse_patterns(patterns_str)`: the comma-separated parts, stripped, empty parts dropped.
pub fn parse_patterns(patterns_str: &str) -> Vec<String> {
    if patterns_str.is_empty() {
        return Vec::new();
    }
    patterns_str
        .split(',')
        .map(py::text::strip)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// `_read_stored_language_state(output_dir)`.
pub fn read_stored_language_state(output_dir: &Path) -> (bool, Option<String>) {
    read_stored_language_state_checked(output_dir).unwrap_or((false, None))
}

/// `_read_stored_language(output_dir)`: the language recorded by the previous generation (None = English).
pub fn read_stored_language(output_dir: &Path) -> Option<String> {
    read_stored_language_state(output_dir).1
}

/// `_read_stored_language_state` with the errors Python lets through.
pub fn read_stored_language_state_checked(
    output_dir: &Path,
) -> Result<(bool, Option<String>), AnyError> {
    let metadata = match read_json_file(&output_dir.join("metadata.json"))? {
        Some(metadata) => metadata,
        None => return Ok((false, None)),
    };
    // `metadata.get(..)` on no object is an AttributeError, which the source catches.
    let info = match &metadata {
        Value::Object(map) => map.get("generation_info"),
        _ => return Ok((false, None)),
    };
    let language = match info {
        Some(Value::Object(info)) => match info.get("language") {
            Some(language) => language,
            None => return Ok((false, None)),
        },
        _ => return Ok((false, None)),
    };
    match language {
        Value::String(s) if !s.is_empty() => Ok((true, Some(s.clone()))),
        // `normalize_language` takes a falsy value as English.
        other if !truthy(other) => Ok((true, None)),
        // `language.strip()` on a value that is no text.
        other => Err(no_attribute(other, "strip").into()),
    }
}

/// `repr()` of `value[:8]` as an f-string shows it, or the TypeError / KeyError Python raises.
fn first_eight(value: &Value) -> Result<String, AnyError> {
    match value {
        Value::String(s) => Ok(py::text::slice(s, None, Some(8)).to_string()),
        Value::Array(items) => Ok(py::fmt::repr_value(&Value::Array(
            items.iter().take(8).cloned().collect(),
        ))),
        // Python 3.12: a slice is hashable, so `dict[:8]` is a KeyError of the slice.
        Value::Object(_) => Err(BuiltinError::KeyError("slice(None, 8, None)".to_string()).into()),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not subscriptable",
            type_name(other)
        ))
        .into()),
    }
}

/// `_detect_changed_files(repo_path, output_dir, logger, verbose, compare_to)`.
pub fn detect_changed_files(
    repo_path: &Path,
    output_dir: &Path,
    logger: &CLILogger,
    verbose: bool,
    compare_to: Option<&str>,
) -> Result<Option<Vec<String>>, AnyError> {
    let prev_commit: Value = match compare_to.filter(|c| !c.is_empty()) {
        Some(compare_to) => Value::String(compare_to.to_string()),
        None => {
            let metadata_path = output_dir.join("metadata.json");
            if !py::env::absolute(&metadata_path).exists() {
                if verbose {
                    logger.debug(
                        "No metadata.json found — cannot detect changes, running full generation.",
                    );
                }
                return Ok(None);
            }
            let metadata = match read_json_file(&metadata_path)? {
                Some(metadata) => metadata,
                None => return Ok(None),
            };
            let info = match &metadata {
                Value::Object(map) => map
                    .get("generation_info")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new())),
                other => return Err(no_attribute(other, "get").into()),
            };
            let commit = match &info {
                Value::Object(map) => map.get("commit_id").cloned().unwrap_or(Value::Null),
                other => return Err(no_attribute(other, "get").into()),
            };
            if !truthy(&commit) {
                if verbose {
                    logger.debug("No commit_id in metadata — running full generation.");
                }
                return Ok(None);
            }
            commit
        }
    };

    // Get current HEAD commit
    let repo = match crate::deps::git::Repo::open(repo_path, true) {
        Ok(repo) => repo,
        Err(_) => {
            if verbose {
                logger.debug("Cannot access git repo — running full generation.");
            }
            return Ok(None);
        }
    };
    let current_commit = match repo.head_commit() {
        Ok(commit) => commit.hexsha().to_string(),
        Err(_) => {
            if verbose {
                logger.debug("Cannot access git repo — running full generation.");
            }
            return Ok(None);
        }
    };

    if prev_commit.as_str() == Some(current_commit.as_str()) {
        if verbose {
            logger.debug(&format!(
                "HEAD is still at {} — no changes.",
                py::text::slice(&current_commit, None, Some(8))
            ));
        }
        return Ok(Some(Vec::new()));
    }

    // Determine subdirectory prefix relative to the git root
    let working_tree_dir = match repo.working_tree_dir() {
        Some(dir) => dir.to_path_buf(),
        None => {
            if verbose {
                logger.debug("Bare git repository — running full generation.");
            }
            return Ok(None);
        }
    };
    let git_root = py::path::resolve(&working_tree_dir);
    let repo_path_resolved = py::path::resolve(repo_path);
    let subpath_prefix = match py::path::relative_to(&repo_path_resolved, &git_root) {
        Ok(rel) => py::path::as_posix(&rel),
        Err(_) => {
            // repo_path is outside git root — shouldn't happen, but fall back to full generation
            if verbose {
                logger.debug("Repo path is outside git root — running full generation.");
            }
            return Ok(None);
        }
    };

    // Get changed files between previous and current commit
    let diff_result = (|| -> Result<Vec<String>, AnyError> {
        // GitPython's `repo.commit(rev)` reads `str(rev)`.
        let diff_index = repo
            .commit(&py::fmt::str_value(&prev_commit))?
            .diff(&current_commit)?;
        let mut changed: Vec<String> = Vec::new();
        for diff in &diff_index {
            if !diff.a_path.is_empty() {
                changed.push(diff.a_path.clone());
            }
            if !diff.b_path.is_empty() && diff.b_path != diff.a_path {
                changed.push(diff.b_path.clone());
            }
        }

        // Filter to files under the current subdirectory and strip the prefix
        // so paths align with module_tree.json component paths
        let filtered: Vec<String> = if subpath_prefix == "." {
            changed
        } else {
            let prefix = format!("{subpath_prefix}/");
            changed
                .into_iter()
                .filter(|path| path.starts_with(&prefix))
                .map(|path| path[prefix.len()..].to_string())
                .collect()
        };

        if verbose {
            logger.debug(&format!(
                "Changes between {} and {}:",
                first_eight(&prev_commit)?,
                py::text::slice(&current_commit, None, Some(8))
            ));
            if subpath_prefix != "." {
                logger.debug(&format!("  Scoped to subdirectory: {subpath_prefix}"));
            }
            for f in filtered.iter().take(10) {
                logger.debug(&format!("  {f}"));
            }
            if filtered.len() > 10 {
                logger.debug(&format!("  ... and {} more", filtered.len() - 10));
            }
        }
        Ok(filtered)
    })();

    match diff_result {
        Ok(filtered) => Ok(Some(filtered)),
        Err(e) => {
            // fall back to regenerating everything
            if verbose {
                logger.debug(&format!("Git diff failed: {e} — running full generation."));
            }
            Ok(None)
        }
    }
}

/// `changed_file in comp`: Python's `in` on the value a component id holds.
fn comp_contains(comp: &Value, changed_file: &str) -> Result<bool, BuiltinError> {
    match comp {
        Value::String(s) => Ok(s.contains(changed_file)),
        Value::Array(items) => Ok(items.iter().any(|item| item.as_str() == Some(changed_file))),
        Value::Object(map) => Ok(map.contains_key(changed_file)),
        other => Err(BuiltinError::TypeError(format!(
            "argument of type '{}' is not iterable",
            type_name(other)
        ))),
    }
}

/// `comp in changed_file`.
fn comp_in(comp: &Value, changed_file: &str) -> Result<bool, BuiltinError> {
    match comp {
        Value::String(s) => Ok(changed_file.contains(s.as_str())),
        other => Err(BuiltinError::TypeError(format!(
            "'in <string>' requires string as left operand, not {}",
            type_name(other)
        ))),
    }
}

/// `for comp in components`: the items Python's iteration gives.
fn iterate(components: &Value) -> Result<Vec<Value>, BuiltinError> {
    match components {
        Value::Array(items) => Ok(items.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(map) => Ok(map.keys().map(|k| Value::String(k.clone())).collect()),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not iterable",
            type_name(other)
        ))),
    }
}

/// `_find_affected(tree, parent_names)` of `_invalidate_affected_modules`.
fn find_affected(
    tree: &Value,
    parent_names: &[String],
    changed: &[String],
    modules_to_invalidate: &mut BTreeSet<String>,
) -> Result<(), AnyError> {
    py::recursion::frame(|| {
        let map = match tree {
            Value::Object(map) => map,
            other => return Err(no_attribute(other, "items").into()),
        };
        for (mod_name, mod_info) in map {
            let info = match mod_info {
                Value::Object(info) => info,
                other => return Err(no_attribute(other, "get").into()),
            };
            let components = info
                .get("components")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            // Check if any component path overlaps with changed files
            for comp in iterate(&components)? {
                let mut hit = false;
                for changed_file in changed {
                    if comp_contains(&comp, changed_file)? || comp_in(&comp, changed_file)? {
                        hit = true;
                        break;
                    }
                }
                if hit {
                    modules_to_invalidate.insert(mod_name.clone());
                    // Also invalidate parent modules
                    for parent in parent_names {
                        modules_to_invalidate.insert(parent.clone());
                    }
                    break;
                }
            }

            if let Some(Value::Object(children)) = info.get("children") {
                if !children.is_empty() {
                    let mut names = parent_names.to_vec();
                    names.push(mod_name.clone());
                    find_affected(
                        &Value::Object(children.clone()),
                        &names,
                        changed,
                        modules_to_invalidate,
                    )?;
                }
            }
        }
        Ok(())
    })
}

/// `_invalidate_affected_modules(output_dir, changed_files, logger, verbose)`.
pub fn invalidate_affected_modules(
    output_dir: &Path,
    changed_files: &[String],
    logger: &CLILogger,
    verbose: bool,
) -> Result<(), AnyError> {
    let module_tree_path = output_dir.join("module_tree.json");
    if !py::env::absolute(&module_tree_path).exists() {
        return Ok(());
    }
    let module_tree = match read_json_file(&module_tree_path)? {
        Some(tree) => tree,
        None => return Ok(()),
    };

    // `set(changed_files)`: each path once.
    let mut changed: Vec<String> = Vec::new();
    for file in changed_files {
        if !changed.contains(file) {
            changed.push(file.clone());
        }
    }
    let mut modules_to_invalidate: BTreeSet<String> = BTreeSet::new();
    find_affected(&module_tree, &[], &changed, &mut modules_to_invalidate)?;

    // Also remove overview.md since it depends on child docs
    if !modules_to_invalidate.is_empty() {
        modules_to_invalidate.insert("overview".to_string());
    }

    // Delete affected module docs (wherever the docs layout put them)
    let docs_dir = py::path::to_text(output_dir);
    for mod_name in &modules_to_invalidate {
        let doc_path = crate::docgen::doc_layout::find_doc(
            &docs_dir,
            mod_name,
            module_tree.as_object(),
            false,
        );
        if let Some(doc_path) = doc_path {
            crate::docgen::doc_layout::remove_doc(&docs_dir, &doc_path)?;
            if verbose {
                logger.debug(&format!(
                    "Invalidated: {}",
                    py::path::relpath(&doc_path, Some(&docs_dir))
                ));
            }
        }
    }

    if verbose {
        logger.debug(&format!(
            "Invalidated {} modules for regeneration.",
            modules_to_invalidate.len()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// The two names of this module that the tests replace (decision `seams`)

/// What `generate` asks of a config manager.
pub trait GenerateConfigSource {
    fn load(&mut self) -> Result<bool, AnyError>;
    fn is_configured(&mut self) -> bool;
    fn get_config(&self) -> Option<crate::interface::cli::models::config::Configuration>;
    fn get_api_key(&mut self) -> Option<String>;
}

/// Each method calls the manager's own method of the same name (`get_config` clones). The impl sits in
/// a module of its own, where the trait is not in scope, so a call can only reach the manager's method.
mod config_manager_source {
    use crate::interface::cli::config_manager::ConfigManager;
    use crate::interface::cli::models::config::Configuration;
    use crate::py::exceptions::AnyError;

    impl super::GenerateConfigSource for ConfigManager {
        fn load(&mut self) -> Result<bool, AnyError> {
            ConfigManager::load(self)
        }
        fn is_configured(&mut self) -> bool {
            ConfigManager::is_configured(self)
        }
        fn get_config(&self) -> Option<Configuration> {
            ConfigManager::get_config(self).cloned()
        }
        fn get_api_key(&mut self) -> Option<String> {
            ConfigManager::get_api_key(self)
        }
    }
}

/// `ConfigManager()` as `generate` calls it.
pub type ConfigManagerFactory = Arc<dyn Fn() -> Box<dyn GenerateConfigSource> + Send + Sync>;
pub static CONFIG_MANAGER: Patch<ConfigManagerFactory> =
    Patch::new("codewiki.cli.commands.generate.ConfigManager");

/// `CLIDocumentationGenerator(...)` as `generate` calls it.
pub type GeneratorFactory = Arc<
    dyn Fn(
            &Path,
            &Path,
            GeneratorConfig,
            GeneratorOptions,
        ) -> Result<CLIDocumentationGenerator, AnyError>
        + Send
        + Sync,
>;
pub static CLI_DOCUMENTATION_GENERATOR: Patch<GeneratorFactory> =
    Patch::new("codewiki.cli.commands.generate.CLIDocumentationGenerator");

// ---------------------------------------------------------------------------------------------------
// The callback

use crate::interface::cli::models::config::{AgentInstructions, Configuration};
use crate::interface::cli::utils::errors::{handle_error, CodeWikiError, EXIT_SUCCESS};
use crate::py::exceptions::BaseError;

/// `ConfigurationError(message)` / `RepositoryError(message)` raised in the body.
fn raise(error: CodeWikiError) -> ClickError {
    ClickError::other(error)
}

/// The configuration as the body reads its attributes: `None` (only a broken fake gives it) fails at the
/// first attribute read, as Python does.
fn attr<'c>(
    config: &'c Option<Configuration>,
    name: &str,
) -> Result<&'c Configuration, ClickError> {
    config.as_ref().ok_or_else(|| {
        ClickError::other(BuiltinError::AttributeError(format!(
            "'NoneType' object has no attribute '{name}'"
        )))
    })
}

/// A float of `update_options`: a non-finite value cannot be a JSON number and is written as null.
fn float_value(value: Option<f64>) -> Value {
    value
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn int_value(value: Option<i64>) -> Value {
    value.map(Value::from).unwrap_or(Value::Null)
}

/// The callback of `generate`: the work before the `try`, the body, then the `except` arms.
fn run_generate(args: &GenerateArgs) -> Result<(), ClickError> {
    crate::interface::cli::utils::branding::print_banner(None, false);
    let logger = crate::interface::cli::utils::logging::create_logger(args.verbose);
    let start_time = py::datetime::time();

    // Suppress httpx INFO logs
    py::logging::Logger::new("httpx").set_level(py::logging::WARNING);

    let _scope = crate::interrupt::cooperative();
    let _handler = crate::interrupt::enter(Arc::new(|| {
        click::echo("\n\nInterrupted by user");
        130
    }));

    match generate_body(args, &logger, start_time) {
        Ok(()) => Ok(()),
        Err(e) => handle_body_error(e, &logger, args.verbose),
    }
}

/// The `except` arms of the source, in its order.
fn handle_body_error(
    error: ClickError,
    logger: &CLILogger,
    verbose: bool,
) -> Result<(), ClickError> {
    let error = match error {
        // SystemExit passes every arm.
        ClickError::Exit(code) => return Err(ClickError::Exit(code)),
        ClickError::Base(BaseError::KeyboardInterrupt(_)) => {
            click::echo("\n\nInterrupted by user");
            return Err(ClickError::Exit(130));
        }
        other => other.into_exception()?,
    };
    if let Some(cw) = downcast::<CodeWikiError>(&error) {
        match cw {
            CodeWikiError::Configuration(_)
            | CodeWikiError::Repository(_)
            | CodeWikiError::Api(_) => {
                logger.error(cw.message());
                logger.error(&format!(
                    "Traceback: {}\n",
                    py::exceptions::format_exc(&*error)
                ));
                return Err(ClickError::Exit(cw.exit_code()));
            }
            CodeWikiError::IncompleteGeneration {
                message,
                missing_modules,
            } => {
                click::secho_err(&format!("\n✗ {message}"), Style::fg(Color::Red));
                for module_name in missing_modules {
                    click::secho_err(&format!("  - {module_name}.md"), Style::fg(Color::Red));
                }
                click::echo_err(
                    "Re-run the same command to resume generation for the missing modules.",
                );
                return Err(ClickError::Exit(cw.exit_code()));
            }
            _ => {}
        }
    }
    Err(ClickError::Exit(handle_error(&*error, verbose)))
}

/// The `try` body of `generate_command`.
fn generate_body(
    args: &GenerateArgs,
    logger: &CLILogger,
    start_time: f64,
) -> Result<(), ClickError> {
    use crate::docgen::config::{DEFAULT_LAYOUT, LAYOUT_FLAT};
    use crate::docgen::doc_layout::{list_doc_files, read_layout};
    use crate::interface::cli::utils::repo_validator::{
        check_writable_output, is_git_repository, validate_repository,
    };

    let verbose = args.verbose;

    // Pre-generation checks
    logger.step("Validating configuration...", Some(1), Some(4));

    // Load configuration
    let mut config_manager: Box<dyn GenerateConfigSource> = match CONFIG_MANAGER.get() {
        Some(factory) => factory(),
        None => Box::new(crate::interface::cli::config_manager::ConfigManager::new()),
    };
    if !config_manager.load()? {
        return Err(raise(CodeWikiError::Configuration(
            "Configuration not found or invalid.\n\n\
             Please run 'codewiki config set' to configure your LLM API credentials:\n  \
             codewiki config set --api-key <your-api-key> --base-url <api-url> \\\n    \
             --main-model <model> --cluster-model <model>\n\n\
             For more help: codewiki config --help"
                .to_string(),
        )));
    }

    if !config_manager.is_configured() {
        return Err(raise(CodeWikiError::Configuration(
            "Configuration is incomplete. Please run 'codewiki config validate'".to_string(),
        )));
    }

    let config = config_manager.get_config();
    let api_key = config_manager.get_api_key();

    logger.success("Configuration valid");

    // Validate repository
    logger.step("Validating repository...", Some(2), Some(4));

    let repo_path = py::env::getcwd();
    let (repo_path, languages) = validate_repository(&repo_path).map_err(raise)?;

    logger.success(&format!("Repository valid: {}", py::path::name(&repo_path)));
    if verbose {
        let detected: Vec<String> = languages
            .iter()
            .map(|(lang, count)| format!("{lang} ({count} files)"))
            .collect();
        logger.debug(&format!("Detected languages: {}", detected.join(", ")));
    }

    // Check git repository
    if !is_git_repository(&repo_path) {
        if args.create_branch {
            return Err(raise(CodeWikiError::Repository(
                "Not a git repository.\n\n\
                 The --create-branch flag requires a git repository.\n\n\
                 To initialize a git repository: git init"
                    .to_string(),
            )));
        }
        logger.warning("Not a git repository. Git features unavailable.");
    }

    // Validate output directory
    let output_dir = expand_resolve(&args.output);
    // `Path.parent` of the root is the root.
    let output_parent = output_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| output_dir.clone());
    check_writable_output(&output_parent).map_err(raise)?;
    let mut techdocs_out: Option<PathBuf> = None;
    if args.techdocs {
        let out = expand_resolve(&args.techdocs_dir);
        // Fail before the LLM run, not after it
        match crate::interface::cli::techdocs_generator::check_output_dir(&out, &output_dir) {
            Ok(()) => {}
            Err(
                e @ (BuiltinError::ValueError(_)
                | BuiltinError::UnicodeDecodeError(_)
                | BuiltinError::UnicodeEncodeError(_)),
            ) => {
                return Err(raise(CodeWikiError::Configuration(format!(
                    "--techdocs-dir: {e}"
                ))));
            }
            Err(e) => return Err(ClickError::other(e)),
        }
        techdocs_out = Some(out);
    }

    logger.success(&format!(
        "Output directory: {}",
        py::path::to_text(&output_dir)
    ));

    // If a base commit is specified to compare against, implicitly enable update
    let update = args.update || truthy_text(&args.compare_to);

    // Incremental update: detect changed files and selectively regenerate
    let mut update_language: Option<String> = None;
    let mut stored_language_known = false;
    let updating_existing_docs = update && output_dir.join("metadata.json").exists();
    if updating_existing_docs {
        // Keep updated pages in the language of the existing docs
        let (known, stored_language) = read_stored_language_state_checked(&output_dir)?;
        stored_language_known = known;
        update_language = match crate::docgen::language::resolve_update_language(
            stored_language.as_deref(),
            args.language.as_deref(),
            stored_language_known,
        ) {
            Ok(language) => language,
            Err(BuiltinError::ValueError(message)) => {
                return Err(raise(CodeWikiError::Configuration(message)));
            }
            Err(e) => return Err(ClickError::other(e)),
        };
    }
    let mut layout: String = if args.flat {
        LAYOUT_FLAT
    } else {
        DEFAULT_LAYOUT
    }
    .to_string();
    if updating_existing_docs {
        // Keep updated pages where the existing docs put them
        let stored_layout = read_layout(&py::path::to_text(&output_dir));
        if args.flat && stored_layout != LAYOUT_FLAT {
            logger.warning(&format!(
                "These docs use the {stored_layout} layout; --flat is ignored by --update. \
                 Rerun without --update to regenerate them flat."
            ));
        }
        layout = stored_layout.to_string();
    }
    if update && output_dir.exists() {
        let changed_files = detect_changed_files(
            &repo_path,
            &output_dir,
            logger,
            verbose,
            args.compare_to.as_deref(),
        )?;
        if changed_files.as_ref().is_some_and(|files| files.is_empty()) {
            logger.info("No committed changes detected; checking documentation state.");
        }
        match &changed_files {
            Some(files) if args.update_rung == "0" => {
                logger.info(&format!(
                    "  Detected {} changed files — regenerating affected modules.",
                    files.len()
                ));
                // Remove cached module docs for affected files so they get regenerated
                invalidate_affected_modules(&output_dir, files, logger, verbose)?;
            }
            _ if args.update_rung != "0" => match &changed_files {
                Some(files) => logger.info(&format!(
                    "  Detected {} changed files — running the component-level updater (rung {}).",
                    files.len(),
                    args.update_rung
                )),
                None => logger.info(&format!(
                    "  Git diff unavailable — the component-level updater (rung {}) \
                     will compare the saved dependency graph instead.",
                    args.update_rung
                )),
            },
            _ => {}
        }
    }

    // Check for existing documentation
    if !update
        && output_dir.exists()
        && !list_doc_files(&py::path::to_text(&output_dir), None).is_empty()
        && !click::confirm(
            &format!(
                "\n{} already contains documentation. Overwrite?",
                py::path::to_text(&output_dir)
            ),
            true,
        )?
    {
        logger.info("Generation cancelled by user.");
        return Err(ClickError::Exit(EXIT_SUCCESS));
    }

    // Git branch creation (if requested)
    let mut branch_name: Option<String> = None;
    if args.create_branch {
        logger.step("Creating git branch...", Some(3), Some(4));

        let git_manager = crate::interface::cli::git_manager::GitManager::new(&repo_path)?;

        // Check clean working directory
        let (is_clean, status_msg) = git_manager.check_clean_working_directory()?;
        if !is_clean {
            return Err(raise(CodeWikiError::Repository(format!(
                "Working directory has uncommitted changes.\n\n\
                 {status_msg}\n\n\
                 Cannot create documentation branch with uncommitted changes.\n\
                 Please commit or stash your changes first:\n  \
                 git add -A && git commit -m \"Your message\"\n  \
                 # or\n  \
                 git stash"
            ))));
        }

        // Create branch
        let name = git_manager.create_documentation_branch(false)?;
        logger.success(&format!("Created branch: {name}"));
        branch_name = Some(name);
    }

    // Generate documentation
    logger.step("Generating documentation...", Some(4), Some(4));
    click::echo_nl();

    generate_and_report(
        args,
        logger,
        start_time,
        GenerationInputs {
            config,
            api_key,
            repo_path,
            output_dir,
            techdocs_out,
            update,
            updating_existing_docs,
            stored_language_known,
            update_language,
            layout,
            branch_name,
        },
    )
}

/// What the first half of the body hands to the second.
struct GenerationInputs {
    config: Option<Configuration>,
    api_key: Option<String>,
    repo_path: PathBuf,
    output_dir: PathBuf,
    techdocs_out: Option<PathBuf>,
    update: bool,
    updating_existing_docs: bool,
    stored_language_known: bool,
    update_language: Option<String>,
    layout: String,
    branch_name: Option<String>,
}

/// `AgentInstructions(..)` from the CLI options, when any of them is given (Python's truth test).
fn runtime_instructions(args: &GenerateArgs, logger: &CLILogger) -> Option<AgentInstructions> {
    let given = [
        &args.include,
        &args.exclude,
        &args.focus,
        &args.doc_type,
        &args.instructions,
        &args.artifact_exclude,
        &args.language,
    ];
    if !given.iter().any(|value| truthy_text(value)) {
        return None;
    }
    let patterns = |value: &Option<String>| {
        if truthy_text(value) {
            value.as_deref().map(parse_patterns)
        } else {
            None
        }
    };
    let instructions = AgentInstructions {
        include_patterns: patterns(&args.include),
        exclude_patterns: patterns(&args.exclude),
        focus_modules: patterns(&args.focus),
        doc_type: args.doc_type.clone(),
        custom_instructions: args.instructions.clone(),
        artifact_exclude: patterns(&args.artifact_exclude),
        language: args.language.clone(),
    };

    if args.verbose {
        let list = |value: &Option<String>| {
            py::fmt::repr_str_list(&parse_patterns(value.as_deref().unwrap_or("")))
        };
        if truthy_text(&args.include) {
            logger.debug(&format!("Include patterns: {}", list(&args.include)));
        }
        if truthy_text(&args.exclude) {
            logger.debug(&format!("Exclude patterns: {}", list(&args.exclude)));
        }
        if truthy_text(&args.focus) {
            logger.debug(&format!("Focus modules: {}", list(&args.focus)));
        }
        if let Some(doc_type) = args.doc_type.as_deref().filter(|s| !s.is_empty()) {
            logger.debug(&format!("Doc type: {doc_type}"));
        }
        if let Some(instructions) = args.instructions.as_deref().filter(|s| !s.is_empty()) {
            logger.debug(&format!("Custom instructions: {instructions}"));
        }
        if truthy_text(&args.artifact_exclude) {
            logger.debug(&format!(
                "Artifact exclude patterns: {}",
                list(&args.artifact_exclude)
            ));
        }
        if let Some(language) = args.language.as_deref().filter(|s| !s.is_empty()) {
            logger.debug(&format!("Output language: {language}"));
        }
    }
    Some(instructions)
}

/// `x if x is not None else config.<name>`: the config is read only when the option is None.
fn or_config<T>(
    value: Option<T>,
    config: &Option<Configuration>,
    name: &str,
    read: impl FnOnce(&Configuration) -> T,
) -> Result<T, ClickError> {
    match value {
        Some(value) => Ok(value),
        None => Ok(read(attr(config, name)?)),
    }
}

/// `x or config.<name>` for a model name.
fn model_or_config(
    value: &Option<String>,
    config: &Option<Configuration>,
    name: &str,
    read: impl FnOnce(&Configuration) -> String,
) -> Result<String, ClickError> {
    match value.as_deref().filter(|s| !s.is_empty()) {
        Some(value) => Ok(value.to_string()),
        None => Ok(read(attr(config, name)?)),
    }
}

/// The second half of the body: instructions, the generator, the run and the report.
fn generate_and_report(
    args: &GenerateArgs,
    logger: &CLILogger,
    start_time: f64,
    inputs: GenerationInputs,
) -> Result<(), ClickError> {
    use crate::interface::cli::utils::instructions::{
        display_post_generation_instructions, PostGenerationOptions,
    };
    use crate::interface::cli::utils::repo_validator::{get_git_commit_hash, is_git_repository};

    let verbose = args.verbose;
    let config = &inputs.config;

    // Create runtime agent instructions from CLI options
    let runtime = runtime_instructions(args, logger);

    // Log max token settings if verbose
    if verbose {
        let effective_max_tokens =
            or_config(args.max_tokens, config, "max_tokens", |c| c.max_tokens)?;
        let effective_max_token_per_module = or_config(
            args.max_token_per_module,
            config,
            "max_token_per_module",
            |c| c.max_token_per_module,
        )?;
        let effective_max_token_per_leaf = or_config(
            args.max_token_per_leaf_module,
            config,
            "max_token_per_leaf_module",
            |c| c.max_token_per_leaf_module,
        )?;
        let effective_max_depth = or_config(args.max_depth, config, "max_depth", |c| c.max_depth)?;
        let effective_use_gitignore =
            or_config(args.use_gitignore, config, "use_gitignore", |c| {
                c.use_gitignore
            })?;
        let effective_prompt_caching =
            or_config(args.prompt_caching, config, "prompt_caching", |c| {
                c.prompt_caching
            })?;
        let main_model = model_or_config(&args.main_model, config, "main_model", |c| {
            c.main_model.clone()
        })?;
        logger.debug(&format!("Main model: {main_model}"));
        let cluster_model = model_or_config(&args.cluster_model, config, "cluster_model", |c| {
            c.cluster_model.clone()
        })?;
        logger.debug(&format!("Cluster model: {cluster_model}"));
        // `getattr(config, 'min_token_per_module', 1000)`
        let min_token = args.min_token_per_module.unwrap_or_else(|| {
            config
                .as_ref()
                .map(|c| c.min_token_per_module)
                .unwrap_or(1000)
        });
        logger.debug(&format!("Min token/module: {min_token}"));
        logger.debug(&format!("Max tokens: {effective_max_tokens}"));
        logger.debug(&format!(
            "Max token/module: {effective_max_token_per_module}"
        ));
        logger.debug(&format!(
            "Max token/leaf module: {effective_max_token_per_leaf}"
        ));
        logger.debug(&format!("Max depth: {effective_max_depth}"));
        logger.debug(&format!(
            "Use gitignore: {}",
            py_bool(effective_use_gitignore)
        ));
        logger.debug(&format!(
            "Prompt caching: {}",
            py_bool(effective_prompt_caching)
        ));
        logger.debug(&format!(
            "Artifacts: {} (token budget {}, prose {})",
            py_bool(args.artifacts),
            args.artifact_token_budget,
            py_bool(args.with_prose)
        ));
    }

    // Get agent instructions (merge runtime with persistent)
    let mut agent_instructions_dict: Option<Map<String, Value>> =
        match runtime.as_ref().filter(|r| !r.is_empty()) {
            Some(runtime) => {
                // Merge with persistent settings
                let persistent = &attr(config, "agent_instructions")?.agent_instructions;
                Some(runtime.merged_with(Some(persistent)).to_dict())
            }
            None => {
                let persistent = &attr(config, "agent_instructions")?.agent_instructions;
                if !persistent.is_empty() {
                    Some(persistent.to_dict())
                } else {
                    None
                }
            }
        };

    if inputs.updating_existing_docs
        && (inputs.stored_language_known || inputs.update_language.is_some())
    {
        // The stored language (or explicit --language when metadata has none)
        // overrides the saved `config agent --language` default
        let mut dict = agent_instructions_dict.unwrap_or_default();
        dict.shift_remove("language");
        if let Some(language) = inputs.update_language.as_deref().filter(|s| !s.is_empty()) {
            dict.insert("language".to_string(), Value::String(language.to_string()));
        }
        agent_instructions_dict = Some(dict);
        if verbose {
            let source = if inputs.stored_language_known {
                "metadata.json"
            } else {
                "--language"
            };
            let language = inputs
                .update_language
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("English");
            logger.debug(&format!("Output language (from {source}): {language}"));
        }
    }

    // Create generator
    // Get commit_id early so it can be stored in metadata.json for --update support
    let commit_id = get_git_commit_hash(&inputs.repo_path);
    let generator_config = build_generator_config(args, &inputs, agent_instructions_dict)?;
    let options = GeneratorOptions {
        verbose,
        generate_html: args.github_pages,
        commit_id: Some(commit_id),
        techdocs_dir: inputs.techdocs_out.clone(),
    };
    let mut generator = match CLI_DOCUMENTATION_GENERATOR.get() {
        Some(factory) => factory(
            &inputs.repo_path,
            &inputs.output_dir,
            generator_config,
            options,
        )?,
        None => CLIDocumentationGenerator::new(
            &inputs.repo_path,
            &inputs.output_dir,
            generator_config,
            options,
        ),
    };

    // Run generation
    let job = generator.generate()?;

    // Post-generation
    let generation_time = py::datetime::time() - start_time;

    // Get repository info
    let mut repo_url: Option<String> = None;
    if is_git_repository(&inputs.repo_path) {
        // the remote URL is optional: every git error leaves it None
        if let Ok(repo) = crate::deps::git::Repo::open(&inputs.repo_path, false) {
            if let Ok(remotes) = repo.remotes() {
                if !remotes.is_empty() {
                    if let Ok(url) = remotes.get("origin").and_then(|origin| origin.url()) {
                        repo_url = Some(url.to_string());
                    }
                }
            }
        }
    }

    // Display instructions
    let provider = config
        .as_ref()
        .map(|c| c.provider.clone())
        .unwrap_or_else(|| "openai-compatible".to_string());
    let mut statistics: Map<String, Value> = Map::new();
    statistics.insert("module_count".to_string(), Value::from(job.module_count));
    statistics.insert(
        "total_files_analyzed".to_string(),
        Value::from(job.statistics.total_files_analyzed),
    );
    statistics.insert(
        "generation_time".to_string(),
        float_value(Some(generation_time)),
    );
    statistics.insert(
        "total_tokens_used".to_string(),
        Value::from(job.statistics.total_tokens_used),
    );
    statistics.insert(
        "usage_report".to_string(),
        Value::Object(job.statistics.usage_report.clone()),
    );
    statistics.insert(
        "usage_totals".to_string(),
        Value::Object(job.statistics.usage_totals.clone()),
    );
    statistics.insert(
        "total_cost_usd".to_string(),
        job.statistics
            .total_cost_usd
            .clone()
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    statistics.insert(
        "unpriced_models".to_string(),
        Value::Array(
            job.statistics
                .unpriced_models
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    statistics.insert("provider".to_string(), Value::String(provider));

    display_post_generation_instructions(
        &inputs.output_dir,
        &py::path::name(&inputs.repo_path),
        &PostGenerationOptions {
            repo_url: repo_url.as_deref(),
            branch_name: inputs.branch_name.as_deref(),
            github_pages: args.github_pages,
            files_generated: &job.files_generated,
            statistics: Some(&statistics),
            techdocs: generator.techdocs_result.as_ref(),
        },
    )
    .map_err(ClickError::other)?;
    Ok(())
}

/// The `config={..}` dict of the source, field by field.
fn build_generator_config(
    args: &GenerateArgs,
    inputs: &GenerationInputs,
    agent_instructions: Option<Map<String, Value>>,
) -> Result<GeneratorConfig, ClickError> {
    let config = &inputs.config;
    // Models (runtime overrides take precedence)
    let main_model = model_or_config(&args.main_model, config, "main_model", |c| {
        c.main_model.clone()
    })?;
    let cluster_model = model_or_config(&args.cluster_model, config, "cluster_model", |c| {
        c.cluster_model.clone()
    })?;
    let fallback_model = model_or_config(&args.fallback_model, config, "fallback_model", |c| {
        c.fallback_model.clone()
    })?;
    let c = attr(config, "base_url")?;

    let mut update_options: Map<String, Value> = Map::new();
    update_options.insert("rung".to_string(), Value::String(args.update_rung.clone()));
    update_options.insert("tau_ren".to_string(), float_value(args.tau_ren));
    update_options.insert("tau_nb".to_string(), float_value(args.tau_nb));
    update_options.insert("tau_grow".to_string(), float_value(args.tau_grow));
    update_options.insert("tau_full".to_string(), float_value(args.tau_full));
    update_options.insert("tau_tree".to_string(), float_value(args.tau_tree));
    update_options.insert("k_hop".to_string(), int_value(args.k_hop));
    update_options.insert(
        "max_diff_tokens".to_string(),
        int_value(args.max_diff_tokens),
    );
    update_options.insert(
        "use_ownership_closure".to_string(),
        if args.no_ownership_closure {
            Value::Bool(false)
        } else {
            Value::Null
        },
    );

    Ok(GeneratorConfig {
        main_model,
        cluster_model,
        fallback_model,
        base_url: c.base_url.clone(),
        api_key: inputs.api_key.clone(),
        provider: c.provider.clone(),
        pricing: c.pricing.clone(),
        aws_region: c.aws_region.clone(),
        google_project: c.google_project.clone(),
        google_location: c.google_location.clone(),
        agent_instructions,
        // Max token settings (runtime overrides take precedence)
        max_tokens: args.max_tokens.unwrap_or(c.max_tokens),
        min_token_per_module: args.min_token_per_module.unwrap_or(c.min_token_per_module),
        max_token_per_module: args.max_token_per_module.unwrap_or(c.max_token_per_module),
        max_token_per_leaf_module: args
            .max_token_per_leaf_module
            .unwrap_or(c.max_token_per_leaf_module),
        // `generate` does not set it: the adapter's default
        max_leaf_nodes_per_cluster: GeneratorConfig::default().max_leaf_nodes_per_cluster,
        // Max depth setting (runtime override takes precedence)
        max_depth: args.max_depth.unwrap_or(c.max_depth),
        // Agent run limits (runtime override takes precedence)
        request_limit: args.request_limit.unwrap_or(c.request_limit),
        agent_retries: args.agent_retries.unwrap_or(c.agent_retries),
        // Gitignore setting (runtime override takes precedence)
        use_gitignore: args.use_gitignore.unwrap_or(c.use_gitignore),
        // Prompt caching setting (runtime override takes precedence)
        prompt_caching: args.prompt_caching.unwrap_or(c.prompt_caching),
        // Artifact-aware generation (runtime-only flags)
        artifacts_enabled: args.artifacts,
        artifact_token_budget: args.artifact_token_budget,
        with_prose: args.with_prose,
        // Docs layout (runtime-only; --update keeps the stored one)
        layout: inputs.layout.clone(),
        // Incremental updater (runtime-only)
        update: inputs.update,
        update_options,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the system's temp folder, named after the test.
    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("codewiki_generate_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the test folder");
        dir
    }

    fn write_metadata(dir: &Path, text: &str) {
        std::fs::write(dir.join("metadata.json"), text).expect("write metadata.json");
    }

    #[test]
    fn test_parse_patterns_splits_strips_and_drops_empty_parts() {
        assert_eq!(
            parse_patterns("a, b,,c "),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert_eq!(parse_patterns(""), Vec::<String>::new());
        assert_eq!(parse_patterns(" , "), Vec::<String>::new());
        assert_eq!(parse_patterns("*.cs"), vec!["*.cs".to_string()]);
    }

    #[test]
    fn test_read_stored_language_state_distinguishes_recorded_vs_missing() {
        let dir = temp_dir("language_state");

        // no metadata.json
        assert_eq!(read_stored_language_state(&dir), (false, None));

        // no generation_info
        write_metadata(&dir, r#"{"statistics": {}}"#);
        assert_eq!(read_stored_language_state(&dir), (false, None));

        // generation_info without a language key
        write_metadata(&dir, r#"{"generation_info": {"commit_id": "abc"}}"#);
        assert_eq!(read_stored_language_state(&dir), (false, None));

        // language recorded as null: known, English
        write_metadata(&dir, r#"{"generation_info": {"language": null}}"#);
        assert_eq!(read_stored_language_state(&dir), (true, None));

        // language recorded
        write_metadata(&dir, r#"{"generation_info": {"language": "Spanish"}}"#);
        assert_eq!(
            read_stored_language_state(&dir),
            (true, Some("Spanish".to_string()))
        );
        assert_eq!(read_stored_language(&dir), Some("Spanish".to_string()));

        // not JSON
        write_metadata(&dir, "{not json");
        assert_eq!(read_stored_language_state(&dir), (false, None));

        // metadata that is no object
        write_metadata(&dir, "[1, 2]");
        assert_eq!(read_stored_language_state(&dir), (false, None));

        // a truthy value that is no text: Python fails later at `.strip()`
        write_metadata(&dir, r#"{"generation_info": {"language": 5}}"#);
        let err = read_stored_language_state_checked(&dir).expect_err("an int language");
        assert_eq!(err.to_string(), "'int' object has no attribute 'strip'");
        assert_eq!(read_stored_language_state(&dir), (false, None));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_read_stored_language_without_metadata() {
        let dir = temp_dir("language_none");
        assert_eq!(read_stored_language(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
