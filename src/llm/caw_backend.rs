//! The subscription backend (source `caw_backend.py`).
//!
//! Routes every completion and agent run through the caw facade, which runs the official `claude` /
//! `codex` programs with the user's own login (no API key). `config.main_model` goes straight to caw;
//! `config.fallback_model` is not used (caw has no fallback chain). The two changes the source makes
//! inside caw at import (the codex tool timeout, claude's `--allowedTools`) are built into the facade.

use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::analysis::models::Node;
use crate::deps::caw::ToolGroup;
use crate::docgen::config::{Config, MODULE_TREE_FILENAME, OVERVIEW_FILENAME};
use crate::docgen::doc_layout::{config_layout, find_doc, module_doc_file};
use crate::docgen::file_manager::{load_json, save_json};
use crate::docgen::module_scope::{
    can_split_module, complete_file_candidates, validate_module_file_coverage,
};
use crate::docgen::overview_support::{reusable_overview, root_recovery_prompt};
use crate::docgen::prompt_template::{
    format_leaf_system_prompt, format_system_prompt, format_user_prompt,
};
use crate::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree};
use crate::llm::agent_tools::doc_guard::{doc_written, DocumentationWriteError};
use crate::llm::backend::{
    AgentReply, BackendBase, Dict, LLMBackend, LocalBoxFuture, UsageAttrs, UsageInput, UsageLedger,
};
use crate::llm::caw_toolkit::{CawToolKit, ModuleAgentRunner};
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::patch::Patch;

static LOGGER: Logger = Logger::new("codewiki.src.be.caw_backend");

/// `_CAW_PROVIDER_MAP`: CodeWiki's provider name -> caw's.
pub const CAW_PROVIDER_MAP: [(&str, &str); 2] =
    [("claude-code", "claude_code"), ("codex", "codex")];
/// `_CLI_BINARY`: CodeWiki's provider name -> the program that must be on PATH.
pub const CLI_BINARY: [(&str, &str); 2] = [("claude-code", "claude"), ("codex", "codex")];

/// `_AGENT_TOOL_GROUP`: READER | PARALLEL. WRITER is off so the agent must use CodeWiki's
/// str_replace_editor (and the Mermaid check runs); INTERACTION and WEB are off too.
pub fn agent_tool_group() -> ToolGroup {
    ToolGroup::READER | ToolGroup::PARALLEL
}

/// The group of an agent session: agent_tool_group(), plus EXEC for the caw provider "codex" (the
/// mode in which `codex exec` runs CodeWiki's MCP tools instead of cancelling them).
pub fn agent_tool_group_for_provider(provider: &str) -> ToolGroup {
    if provider == "codex" {
        agent_tool_group() | ToolGroup::EXEC
    } else {
        agent_tool_group()
    }
}

/// Err: ValueError("Unsupported caw provider '<p>'. Expected one of: ['claude-code', 'codex']").
pub fn resolve_caw_provider(provider: &str) -> Result<String, crate::py::exceptions::BuiltinError> {
    match CAW_PROVIDER_MAP.iter().find(|(name, _)| *name == provider) {
        Some((_, caw_name)) => Ok((*caw_name).to_string()),
        None => {
            let mut keys: Vec<String> = CAW_PROVIDER_MAP
                .iter()
                .map(|(k, _)| k.to_string())
                .collect();
            keys.sort();
            Err(BuiltinError::ValueError(format!(
                "Unsupported caw provider {}. Expected one of: {}",
                crate::py::fmt::repr_str(provider),
                crate::py::fmt::repr_str_list(&keys)
            )))
        }
    }
}

/// What the backend reads of a caw trajectory.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CawRunResult {
    pub result: Option<String>,
    pub total_usage: Option<UsageAttrs>,
    pub model: Option<String>,
    pub num_turns: i64,
    pub total_tool_calls: i64,
}

impl From<crate::deps::caw::Trajectory> for CawRunResult {
    fn from(traj: crate::deps::caw::Trajectory) -> CawRunResult {
        let usage = traj.total_usage();
        let mut attrs = Dict::new();
        attrs.insert("input_tokens".to_string(), Value::from(usage.input_tokens));
        attrs.insert(
            "output_tokens".to_string(),
            Value::from(usage.output_tokens),
        );
        attrs.insert(
            "cache_read_tokens".to_string(),
            Value::from(usage.cache_read_tokens),
        );
        attrs.insert(
            "cache_write_tokens".to_string(),
            Value::from(usage.cache_write_tokens),
        );
        attrs.insert("cost_usd".to_string(), Value::from(usage.cost_usd));
        attrs.insert(
            "total_tokens".to_string(),
            Value::from(usage.total_tokens()),
        );
        CawRunResult {
            result: Some(traj.result().to_string()),
            total_usage: Some(UsageAttrs(attrs)),
            model: Some(traj.model.clone()),
            num_turns: i64::try_from(traj.num_turns()).unwrap_or(i64::MAX),
            total_tool_calls: i64::try_from(traj.total_tool_calls()).unwrap_or(i64::MAX),
        }
    }
}

/// The one call the backend makes on an agent. Blocking: called on a worker thread only.
pub trait CawAgentLike {
    fn completion(&self, prompt: &str) -> Result<CawRunResult, crate::py::exceptions::AnyError>;
}

/// The keyword arguments of `CawAgent(..)`.
#[derive(Clone)]
pub struct CawAgentArgs {
    pub provider: String,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub tools: ToolGroup,
    pub tool_servers: Vec<CawToolKit>,
}

pub type CawAgentFactory = std::sync::Arc<
    dyn Fn(CawAgentArgs) -> Result<Box<dyn CawAgentLike>, crate::py::exceptions::AnyError>
        + Send
        + Sync,
>;

/// The module's `CawAgent` name (tests put a fake there).
pub static CAW_AGENT: Patch<CawAgentFactory> = Patch::new("codewiki.src.be.caw_backend.CawAgent");

/// The facade's agent behind `CawAgentLike`.
struct FacadeAgent(crate::deps::caw::Agent);

impl CawAgentLike for FacadeAgent {
    fn completion(&self, prompt: &str) -> Result<CawRunResult, AnyError> {
        self.0
            .completion(prompt)
            .map(CawRunResult::from)
            .map_err(AnyError::from)
    }
}

/// CAW_AGENT when set, else the facade's `caw::Agent::new(..)`.
pub fn new_caw_agent(
    args: CawAgentArgs,
) -> Result<Box<dyn CawAgentLike>, crate::py::exceptions::AnyError> {
    if let Some(factory) = CAW_AGENT.get() {
        return factory(args);
    }
    let options = crate::deps::caw::AgentOptions {
        provider: args.provider,
        model: args.model,
        system_prompt: args.system_prompt,
        tools: Some(args.tools),
        tool_servers: args
            .tool_servers
            .iter()
            .map(CawToolKit::as_tool_kit)
            .collect(),
    };
    let agent = crate::deps::caw::Agent::new(options).map_err(AnyError::from)?;
    Ok(Box::new(FacadeAgent(agent)))
}

/// The subscription backend. `clone()` is the same backend.
#[derive(Clone)]
pub struct CawBackend {
    inner: std::sync::Arc<CawBackendInner>,
}

struct CawBackendInner {
    /// The config as it is now: `set_layout` puts a changed copy here.
    config: Mutex<Option<Arc<Config>>>,
    caw_provider: String,
    model: Option<String>,
    repo_root: String,
    base: BackendBase,
}

/// `os.path.isfile(path)`.
fn isfile(path: &str) -> bool {
    crate::py::env::absolute(&crate::py::path::from_text(path)).is_file()
}

/// The usage of a run as `getattr(traj, "total_usage", None)` gives it.
fn usage_of(traj: &CawRunResult) -> Option<UsageInput<'_>> {
    traj.total_usage
        .as_ref()
        .map(|usage| UsageInput::Object(usage))
}

/// `getattr(traj, "model", None) or fallback`.
fn model_of<'a>(traj: &'a CawRunResult, fallback: Option<&'a str>) -> Option<&'a str> {
    traj.model.as_deref().filter(|m| !m.is_empty()).or(fallback)
}

/// The module tree read from `<working_dir>/module_tree.json`. Python keeps a missing file as None
/// and fails later in the prompt code; here that is the TypeError at once.
fn load_module_tree(path: &str) -> Result<Dict, AnyError> {
    match load_json(path)? {
        Some(Value::Object(tree)) => Ok(tree),
        Some(other) => Err(BuiltinError::TypeError(format!(
            "module tree must be a JSON object, not {}",
            crate::py::fmt::repr_value(&other)
        ))
        .into()),
        None => Err(
            BuiltinError::TypeError("'NoneType' object is not subscriptable".to_string()).into(),
        ),
    }
}

impl CawBackend {
    /// CawBackend(config). Err: ValueError of resolve_caw_provider; RuntimeError when the CLI is not
    /// on PATH (fail here rather than with a confusing caw error mid-run).
    pub fn new(config: &Config) -> Result<CawBackend, crate::py::exceptions::AnyError> {
        let caw_provider = resolve_caw_provider(&config.provider)?;
        let model = Some(config.main_model.clone()).filter(|m| !m.is_empty());
        // Taken once, before any agent run moves the current folder.
        let repo_root = crate::py::path::abspath(&config.repo_path);

        let cli = CLI_BINARY
            .iter()
            .find(|(name, _)| *name == config.provider)
            .map(|(_, cli)| *cli)
            .ok_or_else(|| BuiltinError::KeyError(config.provider.clone()))?;
        if crate::py::fs::which(cli).is_none() {
            return Err(BuiltinError::RuntimeError(format!(
                "Subscription mode requires the '{cli}' CLI on PATH. \
                 Install it and run '{cli} login', then try again."
            ))
            .into());
        }

        if caw_provider == "claude_code" {
            // Keep claude-code from cancelling a long sub-module recursion; a value the user set wins.
            if crate::py::env::var("MCP_TOOL_TIMEOUT").is_none() {
                crate::py::env::set("MCP_TOOL_TIMEOUT", "86400000");
            }
            if crate::py::env::var("MCP_TIMEOUT").is_none() {
                crate::py::env::set("MCP_TIMEOUT", "60000");
            }
            LOGGER.info(&format!(
                "claude-code MCP timeouts: MCP_TOOL_TIMEOUT={} MCP_TIMEOUT={}",
                crate::py::env::var("MCP_TOOL_TIMEOUT").unwrap_or_default(),
                crate::py::env::var("MCP_TIMEOUT").unwrap_or_default()
            ));
        }

        Ok(CawBackend {
            inner: Arc::new(CawBackendInner {
                config: Mutex::new(Some(Arc::new(config.clone()))),
                caw_provider,
                model,
                repo_root,
                base: BackendBase::new(),
            }),
        })
    }

    /// What the tests build with `object.__new__` and assignments (no PATH check, no environment).
    pub fn from_parts(
        config: Option<&Config>,
        caw_provider: &str,
        model: Option<&str>,
        repo_root: &str,
        usage_ledger: Option<UsageLedger>,
    ) -> CawBackend {
        CawBackend {
            inner: Arc::new(CawBackendInner {
                config: Mutex::new(config.map(|c| Arc::new(c.clone()))),
                caw_provider: caw_provider.to_string(),
                model: model.map(str::to_string),
                repo_root: repo_root.to_string(),
                base: match usage_ledger {
                    Some(ledger) => BackendBase::with_ledger(ledger),
                    None => BackendBase::new(),
                },
            }),
        }
    }

    pub fn caw_provider(&self) -> &str {
        &self.inner.caw_provider
    }

    pub fn model(&self) -> Option<&str> {
        self.inner.model.as_deref()
    }

    pub fn repo_root(&self) -> &str {
        &self.inner.repo_root
    }

    pub fn config(&self) -> Option<std::sync::Arc<Config>> {
        self.inner
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The config, or Python's AttributeError for a backend built without one.
    fn require_config(&self) -> Result<Arc<Config>, AnyError> {
        self.config().ok_or_else(|| {
            BuiltinError::AttributeError(
                "'CawBackend' object has no attribute '_config'".to_string(),
            )
            .into()
        })
    }

    /// The kit's handle on this backend, for the sub-module recursion.
    fn runner(&self) -> Arc<dyn ModuleAgentRunner> {
        Arc::new(self.clone())
    }

    /// `_run_update_agent_sync`: an editing agent (read tools + str_replace_editor, no delegation);
    /// its final message. Blocking.
    pub fn run_update_agent_sync(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        deps: CodeWikiDeps,
    ) -> Result<AgentReply, crate::py::exceptions::AnyError> {
        let module_name = deps.current_module_name.clone();
        let run_cwd = if self.caw_provider() == "codex" {
            deps.absolute_docs_path.clone()
        } else {
            self.repo_root().to_string()
        };
        let toolkit = CawToolKit::new(deps, Some(self.runner()), false);
        let agent = new_caw_agent(CawAgentArgs {
            provider: self.caw_provider().to_string(),
            model: self.inner.model.clone(),
            system_prompt: Some(system_prompt.to_string()),
            tools: agent_tool_group_for_provider(self.caw_provider()),
            tool_servers: vec![toolkit],
        })?;
        let original_cwd = crate::py::env::getcwd();
        let started = crate::py::datetime::time();
        let run = || -> Result<CawRunResult, AnyError> {
            crate::py::env::chdir(&crate::py::path::from_text(&run_cwd))?;
            let outcome = agent.completion(user_prompt);
            crate::py::env::chdir(&original_cwd)?;
            outcome
        };
        let traj = match run() {
            Ok(traj) => traj,
            Err(error) => {
                LOGGER.error(&format!(
                    "Update agent for {module_name} failed via caw: {error}"
                ));
                return Err(error);
            }
        };
        let seconds = crate::py::datetime::time() - started;
        let usage = self.record_usage(
            "update_agent",
            &module_name,
            usage_of(&traj),
            seconds,
            model_of(&traj, self.model()),
        );
        let mut meta = Dict::new();
        meta.insert("turns".to_string(), Value::from(traj.num_turns));
        meta.insert("tool_calls".to_string(), Value::from(traj.total_tool_calls));
        Ok(AgentReply {
            text: traj.result.clone().unwrap_or_default(),
            usage,
            seconds,
            meta,
        })
    }

    /// `_run_module_agent_sync`: the agent of one module page. Blocking; also called by the kit for
    /// each sub-module with the parent's depth (so max_depth holds across the recursion) and the
    /// parent's tree (`module_tree` Some: the SAME tree; the parent has staged new branches in memory
    /// that are not on disk yet). Returns the tree as it is at the end.
    #[allow(clippy::too_many_arguments)]
    pub fn run_module_agent_sync(
        &self,
        module_name: &str,
        components: std::sync::Arc<indexmap::IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        module_path: Vec<String>,
        working_dir: &str,
        start_depth: i64,
        module_tree: Option<ModuleTree>,
    ) -> Result<Dict, crate::py::exceptions::AnyError> {
        let config = self.require_config()?;
        let layout = config_layout(&config);
        let module_tree_path = crate::py::path::join(working_dir, &[MODULE_TREE_FILENAME]);
        let tree = match module_tree {
            Some(tree) => tree,
            None => ModuleTree::new(load_module_tree(&module_tree_path)?),
        };

        // overview.md only proves the root is done: nested modules are checked against their own
        // page, or a resume after a partial run would skip every missing one.
        if module_path.is_empty() {
            let overview_docs_path = crate::py::path::join(working_dir, &[OVERVIEW_FILENAME]);
            if reusable_overview(&overview_docs_path)? {
                LOGGER.info(&format!(
                    "✓ Overview docs already exists at {overview_docs_path}"
                ));
                return Ok(tree.snapshot());
            }
        }
        let found = if module_path.is_empty() {
            None
        } else {
            tree.with(|t| find_doc(working_dir, module_name, Some(t), false))
        };
        let docs_path = found
            .unwrap_or_else(|| crate::py::path::join(working_dir, &[&format!("{module_name}.md")]));
        if isfile(&docs_path) && (!module_path.is_empty() || reusable_overview(&docs_path)?) {
            LOGGER.info(&format!("✓ Module docs already exists at {docs_path}"));
            return Ok(tree.snapshot());
        }

        let custom_instructions = config.get_prompt_addition();
        let core_component_ids = if module_path.is_empty() {
            complete_file_candidates(&core_component_ids, &components, None)
        } else {
            core_component_ids
        };

        let can_delegate =
            can_split_module(&components, &core_component_ids, &config, start_depth, None)?;
        LOGGER.info(&format!(
            "Module {module_name} can delegate: {} (depth {start_depth})",
            if can_delegate { "True" } else { "False" }
        ));

        let system_prompt = if can_delegate {
            format_system_prompt(
                module_name,
                Some(&custom_instructions),
                Some(&module_path),
                Some(layout),
            )
        } else {
            format_leaf_system_prompt(
                module_name,
                Some(&custom_instructions),
                Some(&module_path),
                Some(layout),
            )
        };

        let deps = CodeWikiDeps {
            absolute_docs_path: working_dir.to_string(),
            absolute_repo_path: self.repo_root().to_string(),
            registry: Dict::new(),
            components: Arc::clone(&components),
            path_to_current_module: module_path.clone(),
            current_module_name: module_name.to_string(),
            module_tree: tree.clone(),
            max_depth: config.max_depth,
            current_depth: start_depth,
            config: (*config).clone(),
            custom_instructions: Some(custom_instructions),
            allowed_write_paths: None,
            scope_component_ids: Some(core_component_ids.clone()),
        };
        let toolkit = CawToolKit::new(deps, Some(self.runner()), can_delegate);
        let agent = new_caw_agent(CawAgentArgs {
            provider: self.caw_provider().to_string(),
            model: self.inner.model.clone(),
            system_prompt: Some(system_prompt),
            tools: agent_tool_group_for_provider(self.caw_provider()),
            tool_servers: vec![toolkit],
        })?;

        let user_prompt = tree.with(|t| {
            format_user_prompt(
                module_name,
                &core_component_ids,
                &components,
                t,
                Some(&module_path),
                Some(layout),
            )
        })?;
        let user_prompt = if module_path.is_empty() {
            root_recovery_prompt(&user_prompt, working_dir, module_name)?
        } else {
            user_prompt
        };

        // The child CLI inherits our current folder. Codex's own file_change tool resolves relative
        // paths against it, so codex runs in the docs folder. Claude writes through
        // str_replace_editor (absolute paths) but, when an org policy turns bypass mode into
        // acceptEdits, may only read inside its working folder: it runs in the repository root, which
        // holds both the sources and the docs folder.
        let original_cwd = crate::py::env::getcwd();
        let run_cwd = if self.caw_provider() == "codex" {
            working_dir.to_string()
        } else {
            self.repo_root().to_string()
        };
        let save_tree = |tree: &ModuleTree| -> Result<(), AnyError> {
            save_json(&Value::Object(tree.snapshot()), &module_tree_path)
        };
        let started = crate::py::datetime::time();
        let run = || -> Result<Dict, AnyError> {
            crate::py::env::chdir(&crate::py::path::from_text(&run_cwd))?;
            let outcome = agent.completion(&user_prompt);
            // finally: back to the old folder, then save the tree the tools changed
            crate::py::env::chdir(&original_cwd)?;
            save_tree(&tree)?;
            let traj = outcome?;

            // Nested sub-module agents record their own usage: this is this module's run only.
            let usage = self.record_usage(
                "module_agent",
                module_name,
                usage_of(&traj),
                crate::py::datetime::time() - started,
                model_of(&traj, self.model()),
            );
            let cost = usage
                .as_ref()
                .and_then(|u| u.get("cost_usd"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            LOGGER.info(&format!(
                "Module {module_name} completed via caw (turns={}, tool_calls={}, cost=${cost:.4})",
                traj.num_turns, traj.total_tool_calls
            ));

            let written =
                tree.with(|t| doc_written(working_dir, module_name, &module_path, Some(t)))?;
            if !written {
                let doc_file = module_doc_file(module_name, Some(&module_path), Some(layout));
                let answer =
                    crate::py::text::split_whitespace(traj.result.as_deref().unwrap_or(""))
                        .join(" ");
                let answer = crate::py::text::slice(&answer, None, Some(300));
                LOGGER.error(&format!(
                    "Agent for {module_name} finished without writing {doc_file} (turns={}, \
                     tool_calls={}). Final answer: {}",
                    traj.num_turns,
                    traj.total_tool_calls,
                    if answer.is_empty() { "<empty>" } else { answer }
                ));
                return Err(DocumentationWriteError(format!(
                    "Agent for {module_name} has not written {doc_file}"
                ))
                .into());
            }
            tree.with(|t| validate_module_file_coverage(t, &components, None))?;
            save_tree(&tree)?;
            Ok(tree.snapshot())
        };
        let outcome = run();
        if let Err(error) = &outcome {
            LOGGER.error(&format!(
                "Error processing module {module_name} via caw: {error}"
            ));
        }
        outcome
    }
}

impl LLMBackend for CawBackend {
    fn base(&self) -> &BackendBase {
        &self.inner.base
    }

    fn class_name(&self) -> &str {
        "CawBackend"
    }

    /// `config.provider`, and when there is none the caw provider written CodeWiki's way.
    fn provider(&self) -> String {
        if let Some(config) = self.config() {
            if !config.provider.is_empty() {
                return config.provider.clone();
            }
        }
        if self.caw_provider() == "claude_code" {
            "claude-code".to_string()
        } else {
            self.caw_provider().to_string()
        }
    }

    fn set_layout(&self, layout: &str) {
        let mut slot = self
            .inner
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(config) = slot.as_ref() {
            let mut changed = (**config).clone();
            changed.layout = layout.to_string();
            *slot = Some(Arc::new(changed));
        }
    }

    /// One prompt, one answer (clustering, parent and repository overviews): one READER agent.
    /// The CLI runs on a helper thread; the caller waits for it, as in Python.
    fn complete(
        &self,
        prompt: &str,
        model: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<Option<String>, crate::py::exceptions::AnyError> {
        let effective_model: Option<String> = model
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .or_else(|| self.inner.model.clone());
        let args = CawAgentArgs {
            provider: self.caw_provider().to_string(),
            model: effective_model.clone(),
            system_prompt: system_prompt.map(str::to_string),
            tools: ToolGroup::READER,
            tool_servers: Vec::new(),
        };
        let (traj, started) = crate::llm::llm_services::blocking_call(
            move || -> Result<(CawRunResult, f64), AnyError> {
                let agent = new_caw_agent(args)?;
                let started = crate::py::datetime::time();
                let traj = agent.completion(prompt)?;
                Ok((traj, started))
            },
        )?;
        self.record_usage(
            "complete",
            "",
            usage_of(&traj),
            crate::py::datetime::time() - started,
            model_of(&traj, effective_model.as_deref()),
        );
        Ok(traj.result)
    }

    fn run_module_agent<'a>(
        &'a self,
        module_name: &'a str,
        components: std::sync::Arc<indexmap::IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        module_path: Vec<String>,
        working_dir: &'a str,
    ) -> LocalBoxFuture<'a, Result<Dict, crate::py::exceptions::AnyError>> {
        Box::pin(async move {
            // The Mermaid check of the tool threads goes back to this loop.
            crate::docgen::utils::set_main_loop(tokio::runtime::Handle::current());
            let backend = self.clone();
            let module_name = module_name.to_string();
            let working_dir = working_dir.to_string();
            crate::rt::spawn_blocking(move || {
                backend.run_module_agent_sync(
                    &module_name,
                    components,
                    core_component_ids,
                    module_path,
                    &working_dir,
                    1,
                    None,
                )
            })
            .await
        })
    }

    fn run_update_agent<'a>(
        &'a self,
        system_prompt: &'a str,
        user_prompt: &'a str,
        deps: CodeWikiDeps,
    ) -> LocalBoxFuture<'a, Result<AgentReply, crate::py::exceptions::AnyError>> {
        Box::pin(async move {
            crate::docgen::utils::set_main_loop(tokio::runtime::Handle::current());
            let backend = self.clone();
            let system_prompt = system_prompt.to_string();
            let user_prompt = user_prompt.to_string();
            crate::rt::spawn_blocking(move || {
                backend.run_update_agent_sync(&system_prompt, &user_prompt, deps)
            })
            .await
        })
    }
}

impl crate::llm::caw_toolkit::ModuleAgentRunner for CawBackend {
    fn run_module_agent_sync(
        &self,
        module_name: &str,
        components: std::sync::Arc<indexmap::IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        module_path: Vec<String>,
        working_dir: &str,
        start_depth: i64,
        module_tree: Option<ModuleTree>,
    ) -> Result<Dict, crate::py::exceptions::AnyError> {
        CawBackend::run_module_agent_sync(
            self,
            module_name,
            components,
            core_component_ids,
            module_path,
            working_dir,
            start_depth,
            module_tree,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_map_resolves() {
        assert_eq!(
            resolve_caw_provider("claude-code").ok().as_deref(),
            Some("claude_code")
        );
        assert_eq!(resolve_caw_provider("codex").ok().as_deref(), Some("codex"));
    }

    #[test]
    fn unknown_provider_is_value_error() {
        let error = resolve_caw_provider("openai").err();
        assert_eq!(
            error,
            Some(BuiltinError::ValueError(
                "Unsupported caw provider 'openai'. Expected one of: ['claude-code', 'codex']"
                    .to_string()
            ))
        );
    }

    #[test]
    fn provider_without_config_uses_cli_spelling() {
        let backend = CawBackend::from_parts(None, "claude_code", Some("m"), "/repo", None);
        assert_eq!(backend.provider(), "claude-code");
        assert_eq!(backend.class_name(), "CawBackend");
        assert_eq!(backend.model(), Some("m"));
        assert_eq!(backend.repo_root(), "/repo");
        let codex = CawBackend::from_parts(None, "codex", None, "/repo", None);
        assert_eq!(codex.provider(), "codex");
        assert!(codex.config().is_none());
    }

    #[test]
    fn run_model_falls_back_on_empty() {
        let traj = CawRunResult {
            model: Some(String::new()),
            ..CawRunResult::default()
        };
        assert_eq!(model_of(&traj, Some("main")), Some("main"));
        let traj = CawRunResult {
            model: Some("opus".to_string()),
            ..CawRunResult::default()
        };
        assert_eq!(model_of(&traj, Some("main")), Some("opus"));
    }
}
