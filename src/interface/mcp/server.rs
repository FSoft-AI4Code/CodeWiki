//! `codewiki/mcp/server.py`: the MCP server of CodeWiki.
//!
//! Two sets of tools:
//!
//! - eight session tools that need no model (`analyze_repo`, `read_code_components`, `write_doc_file`,
//!   `edit_doc_file`, `save_module_tree`, `get_processing_order`, `get_prompt`, `close_session`);
//! - two old tools that need the CodeWiki model config (`generate_docs`, `get_module_tree`).
//!
//! Big results are written to workspace files on disk; the answers hold paths and short summaries.
//! The protocol (JSON-RPC, the check of the arguments, stdio) is the facade `crate::deps::mcp`.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::{json, Map, Value};

use crate::deps::mcp as mcp_lib;
use crate::docgen::config::{set_cli_context, Config, FromCliOptions};
use crate::docgen::doc_layout::{docs_layout, list_doc_files, organize_docs};
use crate::docgen::documentation_generator::DocumentationGenerator;
use crate::interface::cli::config_manager::ConfigManager;
use crate::interface::cli::utils::repo_validator::get_git_commit_hash;
use crate::interface::mcp::pyvalue;
use crate::interface::mcp::session::{SessionHandle, SessionStore};
use crate::interface::mcp::tools::{analysis, code_reader, doc_writer, module_tree, prompt_server};
use crate::llm::backend::needs_api_key;
use crate::py;
use crate::py::exceptions::{AnyError, BaseError, BuiltinError, Raised};
use crate::py::json::{dumps, DumpOptions};
use crate::py::logging::Logger;
use crate::rt;

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

static LOGGER: Logger = Logger::new("codewiki.mcp.server");

/// `_store`: the one session store of the process.
pub static STORE: LazyLock<SessionStore> = LazyLock::new(SessionStore::new);

/// `_analyze_lock`: one `analyze_repo` at a time.
static ANALYZE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The two functions the source registers on `server`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodeWikiTools;

impl mcp_lib::ToolHandler for CodeWikiTools {
    fn list_tools(&self) -> Vec<mcp_lib::Tool> {
        list_tools()
    }

    fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        _ctx: mcp_lib::Context,
    ) -> impl std::future::Future<Output = Result<Vec<mcp_lib::TextContent>, String>> + Send {
        let name = name.to_string();
        async move {
            call_tool(&name, arguments)
                .await
                .map_err(|base| py::exceptions::format_exc_raised(&Raised::Base(base)))
        }
    }
}

/// `server = Server("codewiki")` with its two functions.
pub fn server() -> mcp_lib::Server<CodeWikiTools> {
    mcp_lib::Server::new("codewiki", CodeWikiTools)
}

// ===================================================================
//  Tool definitions
// ===================================================================

/// `_fine_grained_tools()`: the zero-config, IDE-driven tool set.
pub fn fine_grained_tools() -> Vec<mcp_lib::Tool> {
    vec![
        mcp_lib::Tool::new(
            "analyze_repo",
            concat!(
                "Analyze a code repository's structure, dependencies, and components ",
                "using Tree-sitter AST parsing. No LLM required. ",
                "Writes the full component index, leaf nodes, and language stats to ",
                "workspace files on disk, and returns file paths plus a compact summary. ",
                "Read the workspace files for complete data. ",
                "This is the entry point for the wiki generation pipeline. ",
                "After calling this, use get_prompt('cluster') to learn clustering rules, ",
                "then save_module_tree to persist your grouping. ",
                "INCREMENTAL UPDATE: If docs already exist in output_dir (metadata.json + ",
                "module_tree.json), the response includes a 'changes' field showing which ",
                "files changed and which modules need updating."
            ),
            json!({
                "type": "object",
                "properties": {
                    "repo_path": {
                        "type": "string",
                        "description": "Absolute path to the repository to analyze",
                    },
                    "output_dir": {
                        "type": "string",
                        "description": "Output directory for generated docs (default: <repo>/docs)",
                    },
                    "include_patterns": {
                        "type": "string",
                        "description": "Comma-separated file patterns to include (e.g., '*.py,*.js')",
                    },
                    "exclude_patterns": {
                        "type": "string",
                        "description": "Comma-separated patterns to exclude (e.g., '*test*,*spec*')",
                    },
                    "use_gitignore": {
                        "type": "boolean",
                        "description": "Apply Git ignore rules before analysis (default: true)",
                        "default": true,
                    },
                },
                "required": ["repo_path"],
            }),
        ),
        mcp_lib::Tool::new(
            "read_code_components",
            concat!(
                "Write the source code for a list of component IDs to workspace files. ",
                "Component IDs have the form 'file_path::ComponentName'. ",
                "Each component's full source is written to an individual .src file ",
                "in the session's sources/ directory. Returns file paths — no truncation."
            ),
            json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID from analyze_repo",
                    },
                    "component_ids": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "List of component IDs to read",
                    },
                },
                "required": ["session_id", "component_ids"],
            }),
        ),
        mcp_lib::Tool::new(
            "write_doc_file",
            concat!(
                "Create a new markdown documentation file in the output directory. ",
                "Automatically validates Mermaid diagrams after writing."
            ),
            json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID from analyze_repo",
                    },
                    "filename": {
                        "type": "string",
                        "description": concat!(
                            "Path of the doc relative to the output dir: the module's ",
                            "doc_path from processing_order.json (e.g., 'auth.md' or ",
                            "'auth/login.md'; folders are created as needed)"
                        ),
                    },
                    "content": {
                        "type": "string",
                        "description": "Markdown content to write",
                    },
                },
                "required": ["session_id", "filename", "content"],
            }),
        ),
        mcp_lib::Tool::new(
            "edit_doc_file",
            concat!(
                "Edit an existing documentation file. Supports str_replace (find-and-replace), ",
                "insert (add text at a line), and undo (revert last edit). ",
                "Automatically validates Mermaid diagrams after editing."
            ),
            json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID from analyze_repo",
                    },
                    "filename": {
                        "type": "string",
                        "description": "Filename of the doc to edit",
                    },
                    "command": {
                        "type": "string",
                        "enum": ["str_replace", "insert", "undo"],
                        "description": "Edit command to run",
                    },
                    "old_str": {
                        "type": "string",
                        "description": "String to find (required for str_replace)",
                    },
                    "new_str": {
                        "type": "string",
                        "description": "Replacement string (for str_replace/insert)",
                    },
                    "insert_line": {
                        "type": "integer",
                        "description": "Line number for insert (0-indexed)",
                    },
                },
                "required": ["session_id", "filename", "command"],
            }),
        ),
        mcp_lib::Tool::new(
            "save_module_tree",
            concat!(
                "Save the IDE agent's module clustering result. ",
                "Accepts a JSON module tree and persists it to disk. ",
                "Computes the leaf-first processing order and writes it to a workspace file. ",
                "Returns the file path for the processing order. ",
                "Validates each component id against the analysis index and reports ",
                "orphaned (unmatched) ids as a 'warning' and unassigned leaf-node ",
                "candidates as an informational 'note' in the response; ID lists in ",
                "the response are capped at 20 and full lists go to ",
                "module_tree_validation.json."
            ),
            json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID from analyze_repo",
                    },
                    "module_tree": {
                        "type": "object",
                        "description": concat!(
                            "Module tree dict. Each key is a module name with value ",
                            "{'components': [component_ids], 'children': {nested modules}}"
                        ),
                    },
                },
                "required": ["session_id", "module_tree"],
            }),
        ),
        mcp_lib::Tool::new(
            "get_processing_order",
            concat!(
                "Compute and write the leaf-first processing order to a workspace file. ",
                "Returns the file path. Process leaf modules (is_leaf=true) before parent modules."
            ),
            json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID from analyze_repo",
                    },
                },
                "required": ["session_id"],
            }),
        ),
        mcp_lib::Tool::new(
            "get_prompt",
            concat!(
                "Retrieve CodeWiki's prompt templates for each pipeline stage. ",
                "Available types: cluster, system_complex, system_leaf, user, ",
                "overview_module, overview_repo. Optionally pass variables to ",
                "fill in template placeholders."
            ),
            json!({
                "type": "object",
                "properties": {
                    "prompt_type": {
                        "type": "string",
                        "enum": [
                            "cluster",
                            "system_complex",
                            "system_leaf",
                            "user",
                            "overview_module",
                            "overview_repo",
                        ],
                        "description": "Which prompt template to retrieve",
                    },
                    "variables": {
                        "type": "object",
                        "description": "Optional template variables to fill in",
                    },
                },
                "required": ["prompt_type"],
            }),
        ),
        mcp_lib::Tool::new(
            "close_session",
            "Close and clean up an analysis session to free memory.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID to close",
                    },
                },
                "required": ["session_id"],
            }),
        ),
    ]
}

/// `_legacy_tools()`: the tools that need the CodeWiki model config.
pub fn legacy_tools() -> Vec<mcp_lib::Tool> {
    vec![
        mcp_lib::Tool::new(
            "generate_docs",
            concat!(
                "[LEGACY — requires 'codewiki config set' first] ",
                "Generate full documentation for a repository in one shot. ",
                "For IDE-driven generation, use the fine-grained tools instead."
            ),
            json!({
                "type": "object",
                "properties": {
                    "repo_path": {
                        "type": "string",
                        "description": "Absolute path to the repository to document",
                    },
                    "output_dir": {
                        "type": "string",
                        "description": "Output directory for generated docs (default: ./docs)",
                        "default": "docs",
                    },
                    "doc_type": {
                        "type": "string",
                        "enum": ["api", "architecture", "user-guide", "developer"],
                        "description": "Type of documentation to generate",
                    },
                    "language": {
                        "type": "string",
                        "description": concat!(
                            "Language of the generated docs, as a code or name ",
                            "(e.g. 'ja', 'Japanese'; default: English)"
                        ),
                    },
                    "include_patterns": {
                        "type": "string",
                        "description": "Comma-separated file patterns to include",
                    },
                    "exclude_patterns": {
                        "type": "string",
                        "description": "Comma-separated patterns to exclude",
                    },
                    "use_gitignore": {
                        "type": "boolean",
                        "description": "Apply Git ignore rules before analysis (default: true)",
                        "default": true,
                    },
                },
                "required": ["repo_path"],
            }),
        ),
        mcp_lib::Tool::new(
            "get_module_tree",
            "Get the existing module clustering tree for a repository.",
            json!({
                "type": "object",
                "properties": {
                    "repo_path": {
                        "type": "string",
                        "description": "Absolute path to the repository",
                    },
                    "output_dir": {
                        "type": "string",
                        "description": "Directory containing generated docs (default: ./docs)",
                        "default": "docs",
                    },
                },
                "required": ["repo_path"],
            }),
        ),
    ]
}

/// `list_tools()`: the eight session tools, then the two old ones.
pub fn list_tools() -> Vec<mcp_lib::Tool> {
    let mut tools = fine_grained_tools();
    tools.extend(legacy_tools());
    tools
}

// ===================================================================
//  Tool dispatch
// ===================================================================

/// `call_tool(name, arguments)`: runs one tool and answers with one text. An exception of a tool is
/// logged and answered as `{"error": "<str(e)>"}`; only an interrupt leaves as `Err`.
pub async fn call_tool(
    name: &str,
    arguments: Args,
) -> Result<Vec<mcp_lib::TextContent>, BaseError> {
    match dispatch(name, arguments).await {
        Ok(content) => Ok(content),
        Err(Raised::Exception(e)) => {
            LOGGER.log_exc(py::logging::ERROR, &format!("Tool {name} failed: {e}"), &*e);
            Ok(vec![text(pyvalue::error_json(&e.to_string()))])
        }
        Err(Raised::Base(b)) => Err(b),
    }
}

/// The body of the source's `try`: the handler of `name`. Sync handlers run on the blocking pool
/// (`asyncio.to_thread`), so the long work never holds up the stdio pump.
async fn dispatch(name: &str, arguments: Args) -> Result<Vec<mcp_lib::TextContent>, Raised> {
    match name {
        // --- Fine-grained tools (no LLM config needed) ---
        "analyze_repo" => {
            // One analysis at a time: the job is heavy and the parsers are not shared.
            let _guard = ANALYZE_LOCK.lock().await;
            let answer =
                rt::spawn_blocking(move || analysis::handle_analyze_repo(&arguments, &STORE))
                    .await?;
            Ok(vec![text(answer)])
        }
        "read_code_components" => {
            let answer = rt::spawn_blocking(move || {
                code_reader::handle_read_code_components(&arguments, &STORE)
            })
            .await?;
            Ok(vec![text(answer)])
        }
        "write_doc_file" => {
            let answer = doc_writer::handle_write_doc_file(&arguments, &STORE).await?;
            Ok(vec![text(answer)])
        }
        "edit_doc_file" => {
            let answer = doc_writer::handle_edit_doc_file(&arguments, &STORE).await?;
            Ok(vec![text(answer)])
        }
        "save_module_tree" => {
            let answer = rt::spawn_blocking(move || {
                module_tree::handle_save_module_tree(&arguments, &STORE)
            })
            .await?;
            Ok(vec![text(answer)])
        }
        "get_processing_order" => {
            let answer = rt::spawn_blocking(move || {
                module_tree::handle_get_processing_order(&arguments, &STORE)
            })
            .await?;
            Ok(vec![text(answer)])
        }
        "get_prompt" => {
            let answer =
                rt::spawn_blocking(move || prompt_server::handle_get_prompt(&arguments, &STORE))
                    .await?;
            Ok(vec![text(answer)])
        }
        "close_session" => Ok(vec![text(close_session(&arguments)?)]),

        // --- Legacy tools (require CodeWiki LLM config) ---
        "generate_docs" => legacy_generate_docs(arguments).await,
        "get_module_tree" => Ok(legacy_get_module_tree(&arguments)?),

        _ => Ok(vec![text(pyvalue::error_json(&format!(
            "Unknown tool: {name}"
        )))]),
    }
}

/// The `close_session` branch: stamps `metadata.json` when the session wrote a page, removes the
/// workspace folder and drops the session.
fn close_session(arguments: &Args) -> Result<String, AnyError> {
    let sid = pyvalue::item(arguments, "session_id")?;
    if let Some(error) = pyvalue::unhashable(sid) {
        return Err(error.into());
    }
    let session = match sid {
        Value::String(s) => STORE.get(s),
        _ => None,
    };
    if let Some(session) = session {
        let (docs_written, workspace) = {
            let state = session.lock();
            (state.docs_written, state.workspace.clone())
        };
        // Only stamp the incremental-update baseline when this session produced docs: an aborted
        // session would otherwise make the next analyze_repo report "up to date" over missing docs.
        if docs_written > 0 {
            write_generation_metadata(&session);
        } else {
            LOGGER.info(&format!(
                "Session {} wrote no docs; skipping metadata.json baseline update",
                sid.as_str().unwrap_or_default()
            ));
        }
        if let Some(workspace) = workspace {
            workspace.cleanup();
        }
    }
    let removed = match sid {
        Value::String(s) => STORE.remove(s),
        _ => false,
    };
    let answer = json!({
        "status": if removed { "closed" } else { "not_found" },
        "session_id": sid,
    });
    Ok(dumps(&answer, &DumpOptions::default()))
}

// ===================================================================
//  Legacy tool handlers (require load_config)
// ===================================================================

/// `_load_config()`: the CodeWiki config of `~/.codewiki/config.json` and the keyring.
fn load_config() -> Result<ConfigManager, AnyError> {
    let mut manager = ConfigManager::new();
    if !manager.load()? {
        return Err(BuiltinError::RuntimeError(
            "CodeWiki not configured. Run 'codewiki config set' first.".to_string(),
        )
        .into());
    }
    Ok(manager)
}

/// `Path(v).expanduser().resolve()`: `Path("")` is the current folder.
fn resolve_arg(v: &Value) -> Result<PathBuf, BuiltinError> {
    let raw = pyvalue::path_text(v)?;
    let expanded = py::path::expanduser(raw);
    let expanded = if expanded.is_empty() {
        ".".to_string()
    } else {
        expanded
    };
    Ok(py::path::resolve(&py::path::from_text(&expanded)))
}

/// `[p.strip() for p in x.split(",")]` of a truthy argument.
fn comma_list(v: &Value) -> Result<Value, BuiltinError> {
    let raw = pyvalue::text(v, "split")?;
    Ok(Value::Array(
        raw.split(',')
            .map(|p| Value::String(py::text::strip(p).to_string()))
            .collect(),
    ))
}

/// `_legacy_generate_docs(arguments)`. The generation's future is not `Send` (one thread, as the CLI
/// runs it), so the whole tool runs on one blocking thread with an event loop of its own.
async fn legacy_generate_docs(arguments: Args) -> Result<Vec<mcp_lib::TextContent>, Raised> {
    rt::spawn_blocking(move || generate_docs_blocking(&arguments)).await
}

/// The steps of `_legacy_generate_docs`, on a thread that drives no runtime.
fn generate_docs_blocking(arguments: &Args) -> Result<Vec<mcp_lib::TextContent>, Raised> {
    let repo_path = resolve_arg(pyvalue::item(arguments, "repo_path")?)?;
    let default_output = Value::String("docs".to_string());
    let output_dir = resolve_arg(arguments.get("output_dir").unwrap_or(&default_output))?;

    if !py::env::absolute(&repo_path).exists() {
        let message = format!("Repository not found: {}", py::path::to_text(&repo_path));
        return Ok(vec![text(pyvalue::error_json(&message))]);
    }

    let mut manager = load_config()?;
    let config = manager.get_config().cloned();
    let api_key = manager.get_api_key();

    let provider = config
        .as_ref()
        .map(|c| c.provider.clone())
        .unwrap_or_default();
    if api_key.as_deref().unwrap_or_default().is_empty() && needs_api_key(&provider) {
        return Ok(vec![text(pyvalue::error_json(
            "API key not configured. Run 'codewiki config set --api-key <key>'",
        ))]);
    }

    let mut agent_instructions = Map::new();
    if let Some(v) = arguments.get("doc_type").filter(|v| pyvalue::truthy(v)) {
        agent_instructions.insert("doc_type".to_string(), v.clone());
    }
    if let Some(v) = arguments.get("language").filter(|v| pyvalue::truthy(v)) {
        agent_instructions.insert("language".to_string(), v.clone());
    }
    if let Some(v) = arguments
        .get("include_patterns")
        .filter(|v| pyvalue::truthy(v))
    {
        agent_instructions.insert("include_patterns".to_string(), comma_list(v)?);
    }
    if let Some(v) = arguments
        .get("exclude_patterns")
        .filter(|v| pyvalue::truthy(v))
    {
        agent_instructions.insert("exclude_patterns".to_string(), comma_list(v)?);
    }

    set_cli_context(true);

    let Some(config) = config else {
        return Err(BuiltinError::AttributeError(
            "'NoneType' object has no attribute 'base_url'".to_string(),
        )
        .into());
    };
    let repo_text = py::path::to_text(&repo_path);
    let output_text = py::path::to_text(&output_dir);
    let use_gitignore = arguments.get("use_gitignore").map_or(true, pyvalue::truthy);
    let backend_config = Config::from_cli(
        &repo_text,
        &output_text,
        &config.base_url,
        api_key.as_deref().unwrap_or_default(),
        &config.main_model,
        &config.cluster_model,
        FromCliOptions {
            fallback_model: config.fallback_model.clone(),
            provider: config.provider.clone(),
            pricing: Some(config.pricing.clone()),
            aws_region: config.aws_region.clone(),
            google_project: config.google_project.clone(),
            google_location: config.google_location.clone(),
            max_tokens: config.max_tokens,
            agent_instructions: (!agent_instructions.is_empty()).then_some(agent_instructions),
            use_gitignore,
            layout: docs_layout(&output_text).to_string(),
            ..FromCliOptions::default()
        },
    )?;

    let commit_id = Some(get_git_commit_hash(&repo_path)).filter(|c| !c.is_empty());
    rt::block_on(async move {
        let mut doc_gen = DocumentationGenerator::new(backend_config, commit_id, None)?;
        doc_gen.run().await
    })?;

    let mut generated_files: Vec<String> =
        list_doc_files(&output_text, None).into_values().collect();
    generated_files.sort();
    for name in py::fs::listdir(&output_dir)? {
        let suffix = py::path::suffix(&output_dir.join(py::path::from_text(&name)));
        if suffix == ".json" || suffix == ".html" {
            generated_files.push(name);
        }
    }
    let file_count = generated_files.len();
    generated_files.sort();

    let result = json!({
        "status": "success",
        "output_dir": output_text,
        "files_generated": generated_files,
        "file_count": file_count,
    });
    Ok(vec![text(dumps(&result, &DumpOptions::indent(2)))])
}

/// `_legacy_get_module_tree(arguments)`: a summary of `module_tree.json` of the docs folder.
fn legacy_get_module_tree(arguments: &Args) -> Result<Vec<mcp_lib::TextContent>, AnyError> {
    let repo_path = resolve_arg(pyvalue::item(arguments, "repo_path")?)?;
    let output_dir = match arguments.get("output_dir").filter(|v| pyvalue::truthy(v)) {
        Some(v) => resolve_arg(v)?,
        // Default docs live next to the repo, not relative to the MCP process's folder.
        None => py::path::resolve(&repo_path.join("docs")),
    };

    let module_tree_path = output_dir.join("module_tree.json");
    if !py::env::absolute(&module_tree_path).exists() {
        let message = format!(
            "Module tree not found at {}. Run 'codewiki generate' first.",
            py::path::to_text(&module_tree_path)
        );
        return Ok(vec![text(pyvalue::error_json(&message))]);
    }

    let content = py::fs::read_text(&module_tree_path, py::text::Errors::Strict)?;
    let module_tree = py::json::loads(&content)?;

    let summary = summarize_tree(&module_tree, 0)?.join("\n");
    let result = json!({
        "status": "success",
        "module_tree_path": py::path::to_text(&module_tree_path),
        "total_modules": pyvalue::len(&module_tree)?,
        "tree_summary": summary,
    });
    Ok(vec![text(dumps(&result, &DumpOptions::indent(2)))])
}

/// `_summarize_tree(tree, depth)`: one line per module, its children's lines after it.
fn summarize_tree(tree: &Value, depth: usize) -> Result<Vec<String>, AnyError> {
    py::recursion::frame(|| {
        let mut lines = Vec::new();
        let empty_list = Value::Array(Vec::new());
        let empty_dict = Value::Object(Map::new());
        for (name, info) in pyvalue::dict(tree, "items")? {
            let info = pyvalue::dict(info, "get")?;
            let indent = "  ".repeat(depth);
            let comp_count = pyvalue::len(info.get("components").unwrap_or(&empty_list))?;
            let children = info.get("children").unwrap_or(&empty_dict);
            let child_count = children.as_object().map_or(0, Map::len);
            lines.push(format!(
                "{indent}- {name} ({comp_count} components, {child_count} children)"
            ));
            if child_count > 0 {
                lines.extend(summarize_tree(children, depth + 1)?);
            }
        }
        Ok(lines)
    })
}

// ===================================================================
//  Helpers
// ===================================================================

/// `_text(content)`: `TextContent(type="text", text=content)`.
fn text(content: String) -> mcp_lib::TextContent {
    mcp_lib::TextContent::new(content)
}

/// `_write_generation_metadata(session)`: stamps `metadata.json` of the session's output folder with
/// the analysed commit, the time and the layout, keeping what the file held. Never fails: an error is
/// logged as a warning.
fn write_generation_metadata(session: &SessionHandle) {
    if let Err(e) = try_write_generation_metadata(session) {
        LOGGER.warning(&format!("Failed to write metadata.json: {e}"));
    }
}

/// The body of the source's `try` in `_write_generation_metadata`.
fn try_write_generation_metadata(session: &SessionHandle) -> Result<(), AnyError> {
    let (output_text, repo_text, analyzed_commit) = {
        let state = session.lock();
        (
            state.output_dir.clone(),
            state.repo_path.clone(),
            state.analyzed_commit.clone(),
        )
    };
    let output_dir = py::path::from_text(&output_text);
    let repo_path = py::path::from_text(&repo_text);

    // Baseline on the commit analyze_repo saw, NOT the current HEAD: commits made mid-session were
    // never analysed and would be left out of the next incremental run.
    let commit_id = match analyzed_commit.filter(|c| !c.is_empty()) {
        Some(commit) => Some(commit),
        None => Some(get_git_commit_hash(&repo_path)).filter(|c| !c.is_empty()),
    };

    let metadata_path = output_dir.join("metadata.json");
    let mut existing = Value::Object(Map::new());
    if py::env::absolute(&metadata_path).exists() {
        match read_metadata(&metadata_path) {
            Ok(Some(value)) => existing = value,
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }

    // Keep the layout of existing docs; new docs get the default. Move misplaced pages and fix the
    // links between pages before stamping it.
    let docs_dir = py::path::to_text(&output_dir);
    let layout = docs_layout(&docs_dir);
    organize_docs(&docs_dir, Some(layout), None)?;

    let old_info = pyvalue::dict(&existing, "get")?
        .get("generation_info")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut info = match old_info {
        Value::Object(map) => map,
        other => {
            return Err(BuiltinError::TypeError(format!(
                "'{}' object is not a mapping",
                pyvalue::type_name(&other)
            ))
            .into())
        }
    };
    info.insert(
        "commit_id".to_string(),
        commit_id.map_or(Value::Null, Value::String),
    );
    info.insert(
        "timestamp".to_string(),
        Value::String(py::datetime::DateTime::now().isoformat()),
    );
    info.insert("layout".to_string(), Value::String(layout.to_string()));
    if let Value::Object(map) = &mut existing {
        map.insert("generation_info".to_string(), Value::Object(info));
    }

    py::fs::write_text(
        &metadata_path,
        &dumps(&existing, &DumpOptions::indent(2).unicode()),
    )
}

/// `json.loads(metadata_path.read_text(encoding="utf-8"))` with `except (JSONDecodeError, OSError)`:
/// `None` for those two, any other error (a bad UTF-8 byte) goes on.
fn read_metadata(path: &Path) -> Result<Option<Value>, AnyError> {
    let content = match py::fs::read_text(path, py::text::Errors::Strict) {
        Ok(content) => content,
        Err(e) if py::exceptions::downcast::<py::exceptions::OsError>(&e).is_some() => {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    Ok(py::json::loads(&content).ok())
}

// ===================================================================
//  Entry point
// ===================================================================

/// `async def main()`: serves MCP on stdin / stdout until stdin ends.
pub async fn main() -> Result<(), AnyError> {
    mcp_lib::run_stdio(server()).await
}

/// `asyncio.run(main())`: `main()` to its end on a multi-thread runtime.
pub fn run() -> Result<(), AnyError> {
    mcp_lib::block_on(main())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    use crate::interface::mcp::workspace::SessionWorkspace;

    fn args(value: Value) -> Args {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn call(name: &str, arguments: Value) -> String {
        let content = rt::block_on(call_tool(name, args(arguments))).expect("no interrupt");
        assert_eq!(content.len(), 1);
        content[0].text.clone()
    }

    fn temp_dir() -> PathBuf {
        py::fs::mkdtemp("codewiki-mcp-server-").expect("a temp folder")
    }

    #[test]
    fn test_list_tools_names_in_order() {
        let names: Vec<String> = list_tools().into_iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                "analyze_repo",
                "read_code_components",
                "write_doc_file",
                "edit_doc_file",
                "save_module_tree",
                "get_processing_order",
                "get_prompt",
                "close_session",
                "generate_docs",
                "get_module_tree",
            ]
        );
        assert_eq!(fine_grained_tools().len(), 8);
        assert_eq!(legacy_tools().len(), 2);
    }

    #[test]
    fn test_tool_definitions_match_the_python_server() {
        let expected = [
            (
                "analyze_repo",
                1361,
                "38707260ec4e43098c1c4e4d2f893ba959f871808511a0bf1a0e547c7df18a65",
            ),
            (
                "read_code_components",
                606,
                "498bc3d88ad72572b96fa4a5213b03938be73d0c1aaf180c12030755e0301364",
            ),
            (
                "write_doc_file",
                635,
                "d2079a580b6aff7e759b0ac42ca7419ba7bbc986134dae36760d33c0fa259bf3",
            ),
            (
                "edit_doc_file",
                881,
                "d33abfda3bd75c87cbef00423e87ce2ef0db424e62ac7b5c861cfdd977239832",
            ),
            (
                "save_module_tree",
                893,
                "efb18005b167e5b5506896fdad0fbcb53f6870d437e36993a40bc755fd324be4",
            ),
            (
                "get_processing_order",
                363,
                "5228972b08c7d50fcd1244320abec5a24c1e2c75b45468f38bb8ab2bc9b9a58f",
            ),
            (
                "get_prompt",
                610,
                "e7ab4d51fe1d32234df336cebb93ebdc69e34c3221561edd66ee7aeb1373f8cf",
            ),
            (
                "close_session",
                249,
                "c87b30e85cd4fe2979ed4fa87e3d1bf68e1953f70009c29e41192266fca1be42",
            ),
            (
                "generate_docs",
                1117,
                "71cd75d8a83e4631b235b2c559a25c86eb6d3bbcbc5fe44f71249dc79b4459ae",
            ),
            (
                "get_module_tree",
                389,
                "47404972da70235cf5bc89cca98314fde00b1c0232826a99220b38e540aec266",
            ),
        ];
        let tools = list_tools();
        assert_eq!(tools.len(), expected.len());
        for (tool, (name, chars, sha)) in tools.iter().zip(expected) {
            assert_eq!(tool.name, name);
            let definition = json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": Value::Object(tool.input_schema.clone()),
            });
            let text = dumps(&definition, &DumpOptions::default().unicode());
            let got = py::hashlib::sha256_hex(text.as_bytes());
            assert_eq!(
                got,
                sha,
                "tool {name}: {} characters (Python: {chars}): {text}",
                text.chars().count()
            );
        }
    }

    #[test]
    fn test_gitignore_schema_of_the_analysis_tools() {
        let expected = json!({
            "type": "boolean",
            "description": "Apply Git ignore rules before analysis (default: true)",
            "default": true,
        });
        for tool in list_tools() {
            if tool.name == "analyze_repo" || tool.name == "generate_docs" {
                let properties = tool.input_schema.get("properties").expect("properties");
                assert_eq!(
                    properties.get("use_gitignore"),
                    Some(&expected),
                    "{}",
                    tool.name
                );
            }
        }
    }

    #[test]
    fn test_unknown_tool_answer() {
        assert_eq!(
            call("nope", json!({})),
            r#"{"error": "Unknown tool: nope"}"#
        );
    }

    #[test]
    fn test_arguments_are_checked_against_the_schema() {
        let result =
            rt::block_on(server().call_tool("close_session", None, mcp_lib::Context::detached()));
        assert!(result.is_error);
        assert_eq!(result.content.len(), 1);
        assert_eq!(
            result.content[0].text,
            "Input validation error: 'session_id' is a required property"
        );
    }

    #[test]
    fn test_close_session_answers() {
        assert_eq!(
            call("close_session", json!({"session_id": "abc"})),
            r#"{"status": "not_found", "session_id": "abc"}"#
        );
        assert_eq!(
            call("close_session", json!({})),
            r#"{"error": "'session_id'"}"#
        );
        assert_eq!(
            call("close_session", json!({"session_id": ["x"]})),
            r#"{"error": "unhashable type: 'list'"}"#
        );

        let repo = temp_dir();
        let out = repo.join("docs");
        let repo_text = py::path::to_text(&repo);
        let out_text = py::path::to_text(&out);
        let session = STORE.create(&repo_text, &out_text, IndexMap::new(), Vec::new(), None);
        let sid = session.session_id();
        let workspace = SessionWorkspace::new(&repo, &sid).expect("a workspace");
        let root = workspace.root.clone();
        session.lock().workspace = Some(workspace);
        assert!(root.exists());

        assert_eq!(
            call("close_session", json!({"session_id": sid})),
            format!(r#"{{"status": "closed", "session_id": "{sid}"}}"#)
        );
        assert!(!root.exists());
        assert!(!repo.join(".codewiki").exists());
        assert!(!out.join("metadata.json").exists());
        assert_eq!(
            call("close_session", json!({"session_id": sid})),
            format!(r#"{{"status": "not_found", "session_id": "{sid}"}}"#)
        );
        let _ = py::fs::rmtree(&repo, true);
    }

    #[test]
    fn test_get_module_tree_answers() {
        let repo = temp_dir();
        let out = repo.join("out");
        py::fs::makedirs(&out, true).expect("a folder");
        let out_text = py::path::to_text(&out);
        let repo_text = py::path::to_text(&repo);
        let tree_path = py::path::resolve(&out).join("module_tree.json");
        let tree_text = py::path::to_text(&tree_path);
        let arguments = json!({"repo_path": repo_text, "output_dir": out_text});

        assert_eq!(
            call("get_module_tree", arguments.clone()),
            pyvalue::error_json(&format!(
                "Module tree not found at {tree_text}. Run 'codewiki generate' first."
            ))
        );

        let tree = r#"{"a": {"components": ["x", "y"], "children": {"b": {"components": []}, "c": {"children": []}}}, "d": {}}"#;
        py::fs::write_text(&tree_path, tree).expect("written");
        let expected = format!(
            "{{\n  \"status\": \"success\",\n  \"module_tree_path\": \"{tree_text}\",\n  \"total_modules\": 2,\n  \"tree_summary\": \"- a (2 components, 2 children)\\n  - b (0 components, 0 children)\\n  - c (0 components, 0 children)\\n- d (0 components, 0 children)\"\n}}"
        );
        assert_eq!(call("get_module_tree", arguments.clone()), expected);

        // An empty output_dir is the default `<repo>/docs`.
        let docs = repo.join("docs");
        py::fs::makedirs(&docs, true).expect("a folder");
        py::fs::write_text(&docs.join("module_tree.json"), tree).expect("written");
        let answer = call(
            "get_module_tree",
            json!({"repo_path": repo_text, "output_dir": ""}),
        );
        assert!(answer.contains("\"total_modules\": 2"), "{answer}");

        py::fs::write_text(&tree_path, "[1]").expect("written");
        assert_eq!(
            call("get_module_tree", arguments.clone()),
            r#"{"error": "'list' object has no attribute 'items'"}"#
        );
        py::fs::write_text(&tree_path, r#"{"a": {"components": null}}"#).expect("written");
        assert_eq!(
            call("get_module_tree", arguments.clone()),
            r#"{"error": "object of type 'NoneType' has no len()"}"#
        );
        py::fs::write_text(&tree_path, "{bad").expect("written");
        assert_eq!(
            call("get_module_tree", arguments),
            r#"{"error": "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"}"#
        );
        let _ = py::fs::rmtree(&repo, true);
    }

    #[test]
    fn test_blocking_thread_can_run_its_own_loop() {
        let value =
            mcp_lib::block_on(async { rt::spawn_blocking(|| rt::block_on(async { 7 })).await })
                .expect("a runtime");
        assert_eq!(value, 7);
    }

    #[test]
    fn test_call_tool_future_is_send() {
        fn assert_send<T: Send>(_: &T) {}
        let future = call_tool("nope", Map::new());
        assert_send(&future);
    }
}
