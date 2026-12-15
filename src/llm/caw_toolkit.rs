//! CodeWiki's three tools as one caw tool server (source `caw_toolkit.py`).
//!
//! A new kit is made per agent session (top-level module or sub-module). Its state is the live
//! `CodeWikiDeps` of the session, behind a lock (caw calls tools from its server threads), and a
//! handle to the backend, so the sub-module tool can start a fresh agent session per child.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::Value;

use crate::analysis::models::Node;
use crate::deps::caw::{ParamKind, ParamSpec, ToolArgs, ToolCall, ToolContext, ToolDef, ToolKit};
use crate::docgen::doc_layout::{config_layout, module_doc_file};
use crate::docgen::module_naming::{plan_sub_module_specs, skipped_report, sub_module_report};
use crate::docgen::module_scope::{can_split_module, prepare_sized_submodule_partition};
use crate::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree};
use crate::llm::agent_tools::str_replace_editor::{
    check_write_allowed, mermaid_after_write, EditCall, EditTool,
};
use crate::llm::backend::Dict;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::fmt::{repr_str, repr_str_list};
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.caw_toolkit");

pub const HEARTBEAT_INTERVAL_SEC: u64 = 10;
pub const VALID_WORKING_DIRS: [&str; 2] = ["repo", "docs"];
pub const VALID_EDITOR_COMMANDS: [&str; 5] =
    ["view", "create", "str_replace", "insert", "undo_edit"];

const READ_CODE_COMPONENTS_DESCRIPTION: &str = "Read the source code of the given component ids. \
component_ids is a list of strings like \
['sweagent/types.py::AgentRunResult', 'auth/middleware.py::verify_token'] \
where the part before '::' is the file path and the part after is the component name.";

const STR_REPLACE_EDITOR_DESCRIPTION: &str = "Custom editing tool for viewing, creating and editing files.\n\
* If `path` is a file, `view` displays the result of applying `cat -n`. \
If `path` is a directory, `view` lists non-hidden files and directories (plus `.github`) up to 2 levels deep.\n\
* The `create` command cannot be used if the specified `path` already exists as a file.\n\
* If a `command` generates a long output, it will be truncated and marked with `<response clipped>`.\n\
* The `undo_edit` command will revert the last edit made to the file at `path`.\n\
* Only `view` command is allowed when `working_dir` is `repo`.";

const GENERATE_SUB_MODULE_DESCRIPTION: &str =
    "Delegate documentation generation of sub-modules to sub-agents. Each sub-module \
is documented separately.\n\
sub_module_specs: a dictionary mapping sub-module names to their core component IDs. \
Example: {'authentication': ['auth_handler.py::AuthHandler'], \
'database': ['db_client.py::DBClient']}\n\
Sub-module names must be unique across the whole wiki. A name already used by another \
module is prefixed with the current module name; a name that is already documented \
(plain or prefixed) is SKIPPED, not regenerated. The result reports the files actually \
saved and every skipped request. Children below the configured minimum code-token \
size are merged into a nearby sibling. Partitions with fewer than two viable \
children are rejected; document the module directly instead.";

/// `_heartbeat(ctx, work)`: until `done` gives true, every HEARTBEAT_INTERVAL_SEC seconds one
/// progress notification with n = 1.0, 2.0, ..; an error of the send is dropped (a broken heartbeat
/// must never abort real work). `done(wait)` waits up to `wait` and says whether the work is over.
pub fn heartbeat(ctx: &ToolContext, done: &dyn Fn(Duration) -> bool) {
    let mut progress: u64 = 0;
    while !done(Duration::from_secs(HEARTBEAT_INTERVAL_SEC)) {
        progress += 1;
        // progress reporting is best-effort
        let _ = ctx.report_progress(
            progress as f64,
            None,
            Some("sub-module generation in progress"),
        );
    }
}

/// `_coerce_json_arg`: some MCP / CLI bridges send list or int arguments as JSON text
/// (`"[1, 50]"`); a string that is JSON becomes its value, all else is unchanged.
pub fn coerce_json_arg(value: Value) -> Value {
    if let Value::String(text) = &value {
        if let Ok(parsed) = crate::py::json::loads(text) {
            return parsed;
        }
    }
    value
}

/// `backend._run_module_agent_sync(..)` as the kit calls it: CawBackend, or a test's fake.
pub trait ModuleAgentRunner: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn run_module_agent_sync(
        &self,
        module_name: &str,
        components: std::sync::Arc<indexmap::IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        module_path: Vec<String>,
        working_dir: &str,
        start_depth: i64,
        module_tree: Option<ModuleTree>,
    ) -> Result<Dict, crate::py::exceptions::AnyError>;
}

/// The arguments of the kit's `str_replace_editor` tool.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CawEditorArgs {
    pub working_dir: String,
    pub command: String,
    pub path: Option<String>,
    pub file: Option<String>,
    pub file_text: Option<String>,
    pub view_range: Option<serde_json::Value>,
    pub old_str: Option<String>,
    pub new_str: Option<String>,
    pub insert_line: Option<serde_json::Value>,
}

/// CodeWiki's three tools as one caw tool server; one kit per agent session.
#[derive(Clone)]
pub struct CawToolKit {
    deps: std::sync::Arc<std::sync::Mutex<CodeWikiDeps>>,
    backend: Option<std::sync::Arc<dyn ModuleAgentRunner>>,
    allow_subagent: bool,
}

/// The deps under the kit's lock. A poisoned lock still gives the data: a panic elsewhere must not
/// turn every later tool call into a panic.
fn lock(deps: &Mutex<CodeWikiDeps>) -> MutexGuard<'_, CodeWikiDeps> {
    deps.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `value = value[key]["children"]` for each key of `path`, then `f` on the last value.
/// Err: KeyError(<name>) for a missing name, KeyError('children') for a node without children,
/// TypeError when a step is no dict.
fn with_children<T>(
    tree: &mut Dict,
    path: &[String],
    f: impl FnOnce(&mut Dict) -> T,
) -> Result<T, BuiltinError> {
    let mut value = tree;
    for key in path {
        let node = value
            .get_mut(key)
            .ok_or_else(|| BuiltinError::KeyError(key.clone()))?;
        let node = match node {
            Value::Object(map) => map,
            other => return Err(not_subscriptable(other)),
        };
        let children = node
            .get_mut("children")
            .ok_or_else(|| BuiltinError::KeyError("children".to_string()))?;
        value = match children {
            Value::Object(map) => map,
            other => return Err(not_subscriptable(other)),
        };
    }
    Ok(f(value))
}

/// Python's TypeError for `x[key]` on a value that is no dict.
fn not_subscriptable(value: &Value) -> BuiltinError {
    let type_name = match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => {
            return BuiltinError::TypeError(
                "string indices must be integers, not 'str'".to_string(),
            )
        }
        Value::Array(_) => {
            return BuiltinError::TypeError(
                "list indices must be integers or slices, not str".to_string(),
            )
        }
        Value::Object(_) => "dict",
    };
    BuiltinError::TypeError(format!("'{type_name}' object is not subscriptable"))
}

/// Tells the heartbeat that the work is over when dropped.
struct StopHeartbeat<'a>(&'a (Mutex<bool>, Condvar));

impl Drop for StopHeartbeat<'_> {
    fn drop(&mut self) {
        let (flag, signal) = self.0;
        *flag.lock().unwrap_or_else(|p| p.into_inner()) = true;
        signal.notify_all();
    }
}

/// A JSON value from the facade's checked arguments as text (None for a missing key or null).
fn arg_text(args: &ToolArgs, name: &str) -> Option<String> {
    args.get_str(name).map(str::to_string)
}

impl CawToolKit {
    pub const SERVER_NAME: &'static str = "codewiki_tools";
    pub const DISPLAY_NAME: &'static str = "CodeWiki Tools";

    /// CawToolKit(deps, backend, allow_subagent). `backend` None: a kit that never delegates.
    pub fn new(
        deps: CodeWikiDeps,
        backend: Option<std::sync::Arc<dyn ModuleAgentRunner>>,
        allow_subagent: bool,
    ) -> CawToolKit {
        CawToolKit {
            deps: Arc::new(Mutex::new(deps)),
            backend,
            allow_subagent,
        }
    }

    /// `kit._deps`: the live deps of the session.
    pub fn deps(&self) -> std::sync::Arc<std::sync::Mutex<CodeWikiDeps>> {
        Arc::clone(&self.deps)
    }

    pub fn allow_subagent(&self) -> bool {
        self.allow_subagent
    }

    /// Tool `read_code_components`. A component without source text gives the text of Python's
    /// AttributeError in its place (the tool itself fails with it: `try_read_code_components`).
    pub fn read_code_components(&self, component_ids: &[String]) -> String {
        self.try_read_code_components(component_ids)
            .unwrap_or_else(|error| error.to_string())
    }

    /// The tool body: per id `# Component <id> not found` or `# Component <id>:\n<source, stripped>\n\n`,
    /// joined by "\n". Err: AttributeError for a component whose `source_code` is None (Python's
    /// `None.strip()`).
    fn try_read_code_components(&self, component_ids: &[String]) -> Result<String, BuiltinError> {
        let components = Arc::clone(&lock(&self.deps).components);
        let mut results: Vec<String> = Vec::with_capacity(component_ids.len());
        for cid in component_ids {
            match components.get(cid) {
                None => results.push(format!("# Component {cid} not found")),
                Some(node) => {
                    let source = node.source_code.as_deref().ok_or_else(|| {
                        BuiltinError::AttributeError(
                            "'NoneType' object has no attribute 'strip'".to_string(),
                        )
                    })?;
                    results.push(format!(
                        "# Component {cid}:\n{}\n\n",
                        crate::py::text::strip(source)
                    ));
                }
            }
        }
        Ok(results.join("\n"))
    }

    /// Tool `str_replace_editor`: the checks of the source in its order, each an `Error: ..` text as
    /// the result; then EditTool, and for a written `.md` file the Mermaid check. No lock is held at
    /// an await. Err: what EditTool raises.
    pub async fn str_replace_editor(
        &self,
        args: CawEditorArgs,
    ) -> Result<String, crate::py::exceptions::AnyError> {
        let CawEditorArgs {
            working_dir,
            command,
            path,
            file,
            file_text,
            view_range,
            old_str,
            new_str,
            insert_line,
        } = args;

        // A bogus working_dir ("", ".") must not route writes to the repo root.
        if !VALID_WORKING_DIRS.contains(&working_dir.as_str()) {
            return Ok(format!(
                "Error: invalid `working_dir`={}. Allowed values: {}.",
                repr_str(&working_dir),
                repr_str_list(&VALID_WORKING_DIRS.map(String::from))
            ));
        }
        if !VALID_EDITOR_COMMANDS.contains(&command.as_str()) {
            return Ok(format!(
                "Error: invalid `command`={}. Allowed values: {}.",
                repr_str(&command),
                repr_str_list(&VALID_EDITOR_COMMANDS.map(String::from))
            ));
        }

        let path = match (path, file) {
            (Some(path), _) => path,
            (None, Some(file)) => file,
            (None, None) => {
                return Ok("Error: Either `path` or `file` parameter must be provided.".to_string())
            }
        };
        if command != "view" && working_dir == "repo" {
            return Ok(
                "The `view` command is the only allowed command when `working_dir` is `repo`."
                    .to_string(),
            );
        }

        // `Path(base) / "/abs/other"` is `/abs/other`: an absolute path would leave working_dir.
        if crate::py::path::isabs(&path) {
            return Ok(format!(
                "Error: `path` must be relative to `working_dir` ({}), got absolute path {}. \
                 Pass a relative path like 'module_name.md' (resolved under absolute_docs_path \
                 when working_dir='docs').",
                repr_str(&working_dir),
                repr_str(&path)
            ));
        }

        // `json.loads("null")` is None: the editor gets no value then.
        let view_range = view_range.map(coerce_json_arg).filter(|v| !v.is_null());
        let insert_line = insert_line.map(coerce_json_arg).filter(|v| !v.is_null());

        // The sync part under the lock: the checks that read the deps and the edit itself.
        let (result, did_write, absolute_path) = {
            let mut guard = lock(&self.deps);
            let deps = &mut *guard;
            let base_dir = if working_dir == "docs" {
                deps.absolute_docs_path.clone()
            } else {
                deps.absolute_repo_path.clone()
            };
            let absolute_path = crate::py::path::pure(&crate::py::path::join(&base_dir, &[&path]));

            // `..` segments could still escape base_dir: the resolved path must stay inside.
            let resolved = crate::py::path::resolve(&crate::py::path::from_text(&absolute_path));
            let base_resolved = crate::py::path::resolve(&crate::py::path::from_text(&base_dir));
            if crate::py::path::relative_to(&resolved, &base_resolved).is_err() {
                return Ok(format!(
                    "Error: resolved path {} escapes working_dir={} root {}. \
                     Pass a path that stays inside the working directory.",
                    repr_str(&absolute_path),
                    repr_str(&working_dir),
                    repr_str(&base_dir)
                ));
            }

            if command != "view" {
                if let Some(denied) =
                    check_write_allowed(&absolute_path, deps.allowed_write_paths.as_ref())
                {
                    return Ok(denied);
                }
            }

            let docs_path = deps.absolute_docs_path.clone();
            let mut edit_tool = EditTool::new(&mut deps.registry, Some(&docs_path));
            edit_tool.call(&EditCall {
                command: command.clone(),
                path: absolute_path.clone(),
                file_text,
                view_range,
                old_str,
                new_str,
                insert_line,
            })?;
            (
                edit_tool.logs.join("\n"),
                edit_tool.did_write,
                absolute_path,
            )
        };

        if did_write && path.ends_with(".md") {
            return mermaid_after_write(result, &command, &absolute_path, &path).await;
        }
        Ok(result)
    }

    /// Tool `generate_sub_module_documentation`. Not allowed for this module: the fixed text. Else
    /// `run_sub_modules` on the calling thread, with `heartbeat` on a thread next to it, so the CLI
    /// does not take the long tool call for a stalled one. Blocking (hours).
    pub fn generate_sub_module_documentation(
        &self,
        sub_module_specs: indexmap::IndexMap<String, Vec<String>>,
        ctx: &crate::deps::caw::ToolContext,
    ) -> Result<String, crate::py::exceptions::AnyError> {
        if !self.allow_subagent {
            let doc_file = {
                let deps = lock(&self.deps);
                module_doc_file(
                    &deps.current_module_name,
                    Some(&deps.path_to_current_module),
                    Some(config_layout(&deps.config)),
                )
            };
            return Ok(format!(
                "generate_sub_module_documentation is NOT available for this module \
                 (leaf module: single-file or below the token threshold, or max recursion \
                 depth reached). DO NOT call this tool again for this module. \
                 Instead, write the documentation directly with `str_replace_editor` \
                 (create command) as a single \
                 `{doc_file}` \
                 file covering the provided core components inline (architecture, \
                 components, diagrams, etc.) — no sub-module fan-out."
            ));
        }

        // `done` is set when the work ends; the heartbeat waits on it between two ticks.
        let finished = (Mutex::new(false), Condvar::new());
        let heartbeat_ctx = ctx.clone();
        let context = crate::rt::thread_context();
        std::thread::scope(|scope| {
            let finished = &finished;
            scope.spawn(move || {
                let _entered = context.enter();
                let done = |wait: Duration| -> bool {
                    let (flag, signal) = finished;
                    let guard = flag.lock().unwrap_or_else(|p| p.into_inner());
                    let (guard, _) = signal
                        .wait_timeout_while(guard, wait, |over| !*over)
                        .unwrap_or_else(|p| p.into_inner());
                    *guard
                };
                heartbeat(&heartbeat_ctx, &done);
            });
            // Set also when the work panics, so the heartbeat ends and the scope can join it.
            let _stop = StopHeartbeat(finished);
            self.run_sub_modules(sub_module_specs)
        })
    }

    /// `_run_sub_modules`: plans the names, sizes the partition, puts the children into the shared
    /// tree, then runs one agent per child through the backend (depth + 1, the same tree) and returns
    /// the report. The deps lock is NOT held while a child agent runs.
    pub fn run_sub_modules(
        &self,
        sub_module_specs: indexmap::IndexMap<String, Vec<String>>,
    ) -> Result<String, crate::py::exceptions::AnyError> {
        let (
            previous_module_name,
            parent_path,
            layout,
            docs_path,
            components,
            tree,
            final_specs,
            name_map,
            skipped,
        ) = {
            let deps = lock(&self.deps);
            let previous_module_name = deps.current_module_name.clone();
            let parent_path = deps.path_to_current_module.clone();
            let layout = config_layout(&deps.config);
            let module_ids = deps.module_component_ids()?;
            if !can_split_module(
                &deps.components,
                &module_ids,
                &deps.config,
                deps.current_depth,
                Some(deps.max_depth),
            )? {
                let reasons: IndexMap<String, String> = sub_module_specs
                    .keys()
                    .map(|name| {
                        (
                            name.clone(),
                            "module cannot delegate: file count, token threshold or depth limit; \
                             write this module directly"
                                .to_string(),
                        )
                    })
                    .collect();
                return Ok(skipped_report(
                    &reasons,
                    &module_doc_file(&previous_module_name, Some(&parent_path), Some(layout)),
                ));
            }

            // Names are unique across the wiki (issue #76); an already documented request is
            // skipped, not renamed (issue #113).
            let mut plan = deps.module_tree.with(|tree| {
                plan_sub_module_specs(
                    &sub_module_specs,
                    Some(&previous_module_name),
                    tree,
                    &deps.absolute_docs_path,
                )
            });
            if plan.name_map.is_empty() {
                return Ok(skipped_report(
                    &plan.skipped,
                    &module_doc_file(&previous_module_name, Some(&parent_path), Some(layout)),
                ));
            }
            let mut final_specs: IndexMap<String, Vec<String>> = IndexMap::new();
            for (requested_name, core_ids) in &sub_module_specs {
                if let Some(final_name) = plan.name_map.get(requested_name) {
                    final_specs.insert(final_name.clone(), core_ids.clone());
                }
            }

            let min_tokens = usize::try_from(deps.config.min_token_per_module).unwrap_or(0);
            let max_tokens = usize::try_from(deps.config.max_token_per_module).unwrap_or(0);
            let (final_specs, rejected) = deps.module_tree.with(|tree| {
                with_children(tree, &parent_path, |children| {
                    prepare_sized_submodule_partition(
                        &final_specs,
                        &module_ids,
                        &deps.components,
                        children,
                        min_tokens,
                        Some(max_tokens),
                    )
                })
            })??;
            let requested: Vec<(String, String)> = plan
                .name_map
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (requested_name, final_name) in requested {
                if !final_specs.contains_key(&final_name) {
                    let reason = rejected
                        .get(&final_name)
                        .cloned()
                        .ok_or_else(|| BuiltinError::KeyError(final_name.clone()))?;
                    plan.skipped.insert(requested_name.clone(), reason);
                    plan.name_map.shift_remove(&requested_name);
                }
            }
            if final_specs.is_empty() {
                return Ok(skipped_report(
                    &plan.skipped,
                    &module_doc_file(&previous_module_name, Some(&parent_path), Some(layout)),
                ));
            }
            deps.module_tree.with(|tree| {
                with_children(tree, &parent_path, |children| {
                    for (sub_name, core_ids) in &final_specs {
                        let mut node = Dict::new();
                        node.insert(
                            "components".to_string(),
                            Value::Array(core_ids.iter().cloned().map(Value::String).collect()),
                        );
                        node.insert("children".to_string(), Value::Object(Dict::new()));
                        children.insert(sub_name.clone(), Value::Object(node));
                    }
                })
            })?;
            (
                previous_module_name,
                parent_path,
                layout,
                deps.absolute_docs_path.clone(),
                Arc::clone(&deps.components),
                deps.module_tree.clone(),
                final_specs,
                plan.name_map,
                plan.skipped,
            )
        };

        let run_children = || -> Result<(), AnyError> {
            for (sub_name, core_ids) in &final_specs {
                let (module_path, depth) = {
                    let mut deps = lock(&self.deps);
                    let indent = "  ".repeat(usize::try_from(deps.current_depth).unwrap_or(0));
                    let arrow = if deps.current_depth > 0 {
                        "└─"
                    } else {
                        "→"
                    };
                    LOGGER.info(&format!(
                        "{indent}{arrow} Generating documentation for sub-module: {sub_name}"
                    ));
                    deps.current_module_name = sub_name.clone();
                    deps.path_to_current_module.push(sub_name.clone());
                    deps.current_depth += 1;
                    (deps.path_to_current_module.clone(), deps.current_depth)
                };
                // A fresh caw session for the sub-module; we already run on a worker thread, so the
                // sync entry point is called directly. The depth carries the parent's max_depth guard.
                let outcome = match &self.backend {
                    Some(backend) => backend
                        .run_module_agent_sync(
                            sub_name,
                            Arc::clone(&components),
                            core_ids.clone(),
                            module_path,
                            &docs_path,
                            depth,
                            Some(tree.clone()),
                        )
                        .map(|_| ()),
                    None => Err(BuiltinError::AttributeError(
                        "'NoneType' object has no attribute '_run_module_agent_sync'".to_string(),
                    )
                    .into()),
                };
                {
                    let mut deps = lock(&self.deps);
                    deps.path_to_current_module.pop();
                    deps.current_depth -= 1;
                }
                outcome?;
            }
            Ok(())
        };
        let outcome = run_children();
        lock(&self.deps).current_module_name = previous_module_name.clone();
        outcome?;

        Ok(tree.with(|tree| {
            sub_module_report(
                &name_map,
                &skipped,
                &docs_path,
                tree,
                &previous_module_name,
                &parent_path,
                layout,
            )
        }))
    }

    /// The kit as the facade serves it: the three tools in name order with the descriptions of the
    /// source; the facade builds the schemas from the parameter kinds and checks the arguments
    /// before it calls a body. A body's Err is the text the CLI gets after `Error executing tool`.
    pub fn as_tool_kit(&self) -> crate::deps::caw::ToolKit {
        let kit = self.clone();
        let generate: ToolCall = Arc::new(move |args: ToolArgs, ctx: ToolContext| {
            let specs = str_list_map(args.get("sub_module_specs"));
            kit.generate_sub_module_documentation(specs, &ctx)
                .map_err(|error| error.to_string())
        });
        let kit = self.clone();
        let read: ToolCall = Arc::new(move |args: ToolArgs, _ctx: ToolContext| {
            let ids = str_list(args.get("component_ids"));
            kit.try_read_code_components(&ids)
                .map_err(|error| error.to_string())
        });
        let kit = self.clone();
        let edit: ToolCall = Arc::new(move |args: ToolArgs, _ctx: ToolContext| {
            let editor_args = CawEditorArgs {
                working_dir: arg_text(&args, "working_dir").unwrap_or_default(),
                command: arg_text(&args, "command").unwrap_or_default(),
                path: arg_text(&args, "path"),
                file: arg_text(&args, "file"),
                file_text: arg_text(&args, "file_text"),
                view_range: args.get("view_range").cloned(),
                old_str: arg_text(&args, "old_str"),
                new_str: arg_text(&args, "new_str"),
                insert_line: args.get("insert_line").cloned(),
            };
            // The facade calls a body on a blocking thread of its server: no runtime runs here.
            crate::rt::block_on(kit.str_replace_editor(editor_args))
                .map_err(|error| error.to_string())
        });

        let tools = vec![
            ToolDef::new(
                "generate_sub_module_documentation",
                GENERATE_SUB_MODULE_DESCRIPTION,
                vec![ParamSpec::new("sub_module_specs", ParamKind::StrListMap)],
                generate,
            ),
            ToolDef::new(
                "read_code_components",
                READ_CODE_COMPONENTS_DESCRIPTION,
                vec![ParamSpec::new("component_ids", ParamKind::StrList)],
                read,
            ),
            ToolDef::new(
                "str_replace_editor",
                STR_REPLACE_EDITOR_DESCRIPTION,
                vec![
                    ParamSpec::new("working_dir", ParamKind::Str),
                    ParamSpec::new("command", ParamKind::Str),
                    ParamSpec::new("path", ParamKind::OptStr),
                    ParamSpec::new("file", ParamKind::OptStr),
                    ParamSpec::new("file_text", ParamKind::OptStr),
                    ParamSpec::new("view_range", ParamKind::OptIntListOrStr),
                    ParamSpec::new("old_str", ParamKind::OptStr),
                    ParamSpec::new("new_str", ParamKind::OptStr),
                    ParamSpec::new("insert_line", ParamKind::OptIntOrStr),
                ],
                edit,
            ),
        ];
        ToolKit::new(Self::SERVER_NAME, Self::DISPLAY_NAME, tools)
    }
}

/// A checked `list[str]` argument (the facade has validated its kind).
fn str_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// A checked `dict[str, list[str]]` argument, keys in the order sent.
fn str_list_map(value: Option<&Value>) -> IndexMap<String, Vec<String>> {
    match value {
        Some(Value::Object(map)) => map
            .iter()
            .map(|(name, ids)| (name.clone(), str_list(Some(ids))))
            .collect(),
        _ => IndexMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coerce_reads_json_text_only() {
        assert_eq!(coerce_json_arg(json!("[1, 50]")), json!([1, 50]));
        assert_eq!(coerce_json_arg(json!("7")), json!(7));
        assert_eq!(coerce_json_arg(json!("not json")), json!("not json"));
        assert_eq!(coerce_json_arg(json!([1, 2])), json!([1, 2]));
        assert_eq!(coerce_json_arg(json!(3)), json!(3));
    }

    #[test]
    fn children_walk_errors() {
        let mut tree = match json!({"a": {"children": {"b": {"components": []}}}}) {
            Value::Object(map) => map,
            _ => Dict::new(),
        };
        let names = with_children(&mut tree, &["a".to_string()], |c| {
            c.keys().cloned().collect::<Vec<_>>()
        });
        assert_eq!(names, Ok(vec!["b".to_string()]));
        let missing = with_children(&mut tree, &["x".to_string()], |_| ());
        assert_eq!(missing, Err(BuiltinError::KeyError("x".to_string())));
        let no_children = with_children(&mut tree, &["a".to_string(), "b".to_string()], |_| ());
        assert_eq!(
            no_children,
            Err(BuiltinError::KeyError("children".to_string()))
        );
    }

    #[test]
    fn str_list_map_keeps_order() {
        let value = json!({"z": ["a.py::A"], "a": ["b.py::B", "c.py::C"]});
        let map = str_list_map(Some(&value));
        assert_eq!(map.keys().cloned().collect::<Vec<_>>(), vec!["z", "a"]);
        assert_eq!(map["a"], vec!["b.py::B".to_string(), "c.py::C".to_string()]);
    }
}
