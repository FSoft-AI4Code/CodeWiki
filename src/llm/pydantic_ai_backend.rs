//! pydantic_ai_backend.py: the API-key backend.
//!
//! A thin adapter over `call_llm` and the pydantic_ai facade's agents, behind the `LLMBackend`
//! interface so that the rest of CodeWiki does not depend on the backend.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;

use crate::analysis::models::Node;
use crate::deps::pydantic_ai::{Model, RunUsage, UsageLimits};
use crate::docgen::config::{Config, MODULE_TREE_FILENAME, OVERVIEW_FILENAME};
use crate::docgen::doc_layout::{config_layout, find_doc};
use crate::docgen::file_manager::{load_json, save_json};
use crate::docgen::module_scope::{
    can_split_module, complete_file_candidates, validate_module_file_coverage,
};
use crate::docgen::overview_support::{reusable_overview, root_recovery_prompt};
use crate::docgen::prompt_template::{
    format_leaf_system_prompt, format_system_prompt, format_user_prompt,
};
use crate::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree, SharedDeps};
use crate::llm::agent_tools::doc_guard::{
    new_agent, run_until_doc_written, AgentFactory, AgentRun, AgentRunOptions, AgentSpec, DocAgent,
    RunUntilOptions,
};
use crate::llm::agent_tools::generate_sub_module_documentations::generate_sub_module_documentation_tool;
use crate::llm::agent_tools::read_code_components::read_code_components_tool;
use crate::llm::agent_tools::str_replace_editor::str_replace_editor_tool;
use crate::llm::api_usage::{record_response, track_usage, track_usage_sync, UsageContext};
use crate::llm::backend::{
    usage_to_dict, AgentReply, BackendBase, Dict, LLMBackend, LocalBoxFuture, UsageInput,
    UsageLedger, UsageObject,
};
use crate::llm::llm_services::{call_llm, create_fallback_models, pop_last_usage};
use crate::py::exceptions::{format_exc, AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::patch::Patch;

static LOGGER: Logger = Logger::new("codewiki.src.be.pydantic_ai_backend");

/// The module's `Agent` name (tests put a FakeAgent there).
pub static AGENT: Patch<AgentFactory> = Patch::new("codewiki.src.be.pydantic_ai_backend.Agent");

/// `Agent(..)` as this module calls it: the test's fake when one is set, else the facade's agent.
fn build_agent(spec: AgentSpec) -> Box<dyn DocAgent> {
    match AGENT.get() {
        Some(factory) => factory(spec),
        None => new_agent(spec),
    }
}

/// A pydantic_ai `RunUsage` as `getattr` reads it: its counts and the `total_tokens` property.
struct RunUsageAttrs<'a>(&'a RunUsage);
impl UsageObject for RunUsageAttrs<'_> {
    fn attr(&self, name: &str) -> Option<Value> {
        let usage = self.0;
        let value = match name {
            "requests" => usage.requests,
            "tool_calls" => usage.tool_calls,
            "input_tokens" => usage.input_tokens,
            "output_tokens" => usage.output_tokens,
            "cache_read_tokens" => usage.cache_read_tokens,
            "cache_write_tokens" => usage.cache_write_tokens,
            "total_tokens" => usage.total_tokens(),
            "details" => {
                return Some(Value::Object(
                    usage
                        .details
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::from(*v)))
                        .collect(),
                ))
            }
            _ => return None,
        };
        Some(Value::from(value))
    }
}

/// `_run_usage(result)`: the token usage of an agent run, None when there is none.
pub fn run_usage(result: &AgentRun) -> Option<Dict> {
    let usage = result.usage.as_ref()?;
    usage_to_dict(Some(UsageInput::Object(&RunUsageAttrs(usage))))
}

/// `UsageLimits(request_limit=config.request_limit)`.
fn request_limits(config: &Config) -> UsageLimits {
    UsageLimits::new(Some(
        u32::try_from(config.request_limit.max(0)).unwrap_or(u32::MAX),
    ))
}

/// The API-key backend: pydantic_ai agents on the fallback chain, one-shot calls through call_llm.
pub struct PydanticAIBackend {
    config: RefCell<Arc<Config>>,
    base: BackendBase,
    fallback_models: Option<Rc<dyn Model>>,
    custom_instructions: Option<String>,
}
impl PydanticAIBackend {
    /// PydanticAIBackend(config): a new ledger, the fallback chain, the prompt addition of the config.
    pub fn new(config: &Config) -> Result<PydanticAIBackend, AnyError> {
        let base = BackendBase::with_ledger(UsageLedger::new());
        let fallback_models: Rc<dyn Model> = Rc::new(create_fallback_models(config)?);
        Ok(PydanticAIBackend {
            config: RefCell::new(Arc::new(config.clone())),
            base,
            fallback_models: Some(fallback_models),
            custom_instructions: Some(config.get_prompt_addition()),
        })
    }
    /// What the tests build with `__new__` and assignments: no model is created.
    pub fn from_parts(
        config: &Config,
        fallback_models: Option<Rc<dyn Model>>,
        custom_instructions: Option<String>,
        usage_ledger: Option<UsageLedger>,
    ) -> PydanticAIBackend {
        PydanticAIBackend {
            config: RefCell::new(Arc::new(config.clone())),
            base: usage_ledger
                .map(BackendBase::with_ledger)
                .unwrap_or_default(),
            fallback_models,
            custom_instructions,
        }
    }
    /// The config as it is now (after a `set_layout`).
    pub fn config(&self) -> Arc<Config> {
        self.config.borrow().clone()
    }

    fn agent_spec(
        &self,
        name: String,
        tools: Vec<crate::deps::pydantic_ai::Tool<CodeWikiDeps>>,
        system_prompt: String,
    ) -> AgentSpec {
        AgentSpec {
            model: self.fallback_models.clone(),
            name,
            tools,
            system_prompt,
            retries: self.config().agent_retries,
        }
    }
}

/// The `finally: self.last_usage = tracked.totals()` of an agent run: also when the run's future is
/// dropped.
struct LastUsageOnExit<'a> {
    base: &'a BackendBase,
    tracked: UsageContext,
}
impl Drop for LastUsageOnExit<'_> {
    fn drop(&mut self) {
        self.base.set_last_usage(self.tracked.totals());
    }
}

/// The inner `finally` of `run_module_agent`: set `last_usage`, then save the tree, so that the
/// children an agent inserted stay resumable even when its own page is still missing. `run` does it
/// on the usual paths; the drop does it when the future is dropped (its save error can only be logged).
struct ModuleRunFinally<'a> {
    base: &'a BackendBase,
    tracked: UsageContext,
    tree: ModuleTree,
    tree_path: String,
    module_name: &'a str,
    armed: bool,
}
impl ModuleRunFinally<'_> {
    fn run(&mut self) -> Result<(), AnyError> {
        self.armed = false;
        self.base.set_last_usage(self.tracked.totals());
        save_json(&Value::Object(self.tree.snapshot()), &self.tree_path)
    }
}
impl Drop for ModuleRunFinally<'_> {
    fn drop(&mut self) {
        if self.armed {
            if let Err(error) = self.run() {
                LOGGER.error(&format!(
                    "Error processing module {}: {}",
                    self.module_name, error
                ));
            }
        }
    }
}

impl LLMBackend for PydanticAIBackend {
    fn base(&self) -> &BackendBase {
        &self.base
    }
    fn class_name(&self) -> &str {
        "PydanticAIBackend"
    }
    fn provider(&self) -> String {
        self.config().provider.clone()
    }
    fn set_layout(&self, layout: &str) {
        let mut config = (*self.config()).clone();
        config.layout = layout.to_string();
        *self.config.borrow_mut() = Arc::new(config);
    }
    fn complete(
        &self,
        prompt: &str,
        model: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<Option<String>, AnyError> {
        let started = crate::py::datetime::monotonic();
        let config = self.config();
        let ledger = self.usage_ledger();
        track_usage_sync(&ledger, &config, "complete", "", |tracked| {
            let mut result = call_llm(prompt, &config, model, system_prompt);
            if let Err(error) = &result {
                if tracked.entries().is_empty() {
                    let requested = model
                        .filter(|m| !m.is_empty())
                        .unwrap_or(&config.main_model);
                    if let Err(record_error) =
                        record_response(None, requested, None, 0.0, Some(error.class_name()))
                    {
                        result = Err(record_error);
                    }
                }
            }
            let entries = tracked.entries();
            if entries.len() == 1 {
                let seconds =
                    crate::py::fmt::round_half_even(crate::py::datetime::monotonic() - started, 2);
                entries[0].set("seconds", Value::from(seconds));
            }
            self.base.set_last_usage(tracked.totals());
            pop_last_usage();
            result
        })
    }
    fn run_module_agent<'a>(
        &'a self,
        module_name: &'a str,
        components: Arc<IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        module_path: Vec<String>,
        working_dir: &'a str,
    ) -> LocalBoxFuture<'a, Result<Dict, AnyError>> {
        Box::pin(async move {
            let config = self.config();
            let module_tree_path = crate::py::path::join(working_dir, &[MODULE_TREE_FILENAME]);
            let module_tree = match load_json(&module_tree_path)? {
                Some(Value::Object(tree)) => tree,
                Some(_) => {
                    return Err(BuiltinError::TypeError(format!(
                        "module tree in {module_tree_path} is not a JSON object"
                    ))
                    .into())
                }
                None => {
                    return Err(BuiltinError::TypeError(
                        "'NoneType' object is not subscriptable".to_string(),
                    )
                    .into())
                }
            };

            // overview.md is the root module's own page, so it only proves the root is done: nested
            // modules are checked against their own page, or a resume after a partial run would skip
            // every missing one.
            if module_path.is_empty() {
                let overview_docs_path = crate::py::path::join(working_dir, &[OVERVIEW_FILENAME]);
                if reusable_overview(&overview_docs_path)? {
                    LOGGER.info(&format!(
                        "✓ Overview docs already exists at {overview_docs_path}"
                    ));
                    return Ok(module_tree);
                }
            }
            let docs_path = if module_path.is_empty() {
                None
            } else {
                find_doc(working_dir, module_name, Some(&module_tree), false)
            };
            let docs_path = docs_path.unwrap_or_else(|| {
                crate::py::path::join(working_dir, &[&format!("{module_name}.md")])
            });
            let is_file =
                crate::py::env::absolute(&crate::py::path::from_text(&docs_path)).is_file();
            if is_file && (!module_path.is_empty() || reusable_overview(&docs_path)?) {
                LOGGER.info(&format!("✓ Module docs already exists at {docs_path}"));
                return Ok(module_tree);
            }

            let core_component_ids = if module_path.is_empty() {
                complete_file_candidates(&core_component_ids, &components, None)
            } else {
                core_component_ids
            };
            let layout = config_layout(&config);
            let custom_instructions = self.custom_instructions.as_deref();
            let (tools, system_prompt) =
                if can_split_module(&components, &core_component_ids, &config, 1, None)? {
                    (
                        vec![
                            read_code_components_tool(),
                            str_replace_editor_tool(),
                            generate_sub_module_documentation_tool(),
                        ],
                        format_system_prompt(
                            module_name,
                            custom_instructions,
                            Some(&module_path),
                            Some(layout),
                        ),
                    )
                } else {
                    (
                        vec![read_code_components_tool(), str_replace_editor_tool()],
                        format_leaf_system_prompt(
                            module_name,
                            custom_instructions,
                            Some(&module_path),
                            Some(layout),
                        ),
                    )
                };
            let agent = build_agent(self.agent_spec(module_name.to_string(), tools, system_prompt));

            let module_tree = ModuleTree::new(module_tree);
            let deps = CodeWikiDeps {
                absolute_docs_path: working_dir.to_string(),
                absolute_repo_path: crate::py::path::abspath(&config.repo_path),
                registry: Dict::new(),
                components: components.clone(),
                path_to_current_module: module_path.clone(),
                current_module_name: module_name.to_string(),
                module_tree: module_tree.clone(),
                max_depth: config.max_depth,
                current_depth: 1,
                config: (*config).clone(),
                custom_instructions: self.custom_instructions.clone(),
                allowed_write_paths: None,
                scope_component_ids: Some(core_component_ids.clone()),
            };

            let user_prompt = format_user_prompt(
                module_name,
                &core_component_ids,
                &components,
                &module_tree.snapshot(),
                Some(&module_path),
                Some(layout),
            )?;
            let user_prompt = if module_path.is_empty() {
                root_recovery_prompt(&user_prompt, working_dir, module_name)?
            } else {
                user_prompt
            };

            let shared: SharedDeps = Rc::new(RefCell::new(deps));
            let options = RunUntilOptions {
                module_name: module_name.to_string(),
                module_path: module_path.clone(),
                layout: Some(layout.to_string()),
                usage_limits: Some(request_limits(&config)),
            };
            let ledger = self.usage_ledger();
            let agent_ref: &dyn DocAgent = agent.as_ref();
            let tree_for_finally = module_tree.clone();
            let path_for_finally = module_tree_path.clone();
            let outcome: Result<Dict, AnyError> = async {
                track_usage(
                    &ledger,
                    &config,
                    "module_agent",
                    module_name,
                    |tracked| async move {
                        let mut finally = ModuleRunFinally {
                            base: &self.base,
                            tracked,
                            tree: tree_for_finally,
                            tree_path: path_for_finally,
                            module_name,
                            armed: true,
                        };
                        let run =
                            run_until_doc_written(agent_ref, &user_prompt, &shared, &options).await;
                        finally.run()?;
                        run.map(|_| ())
                    },
                )
                .await?;
                let tree = module_tree.snapshot();
                validate_module_file_coverage(&tree, &components, None)?;
                save_json(&Value::Object(tree.clone()), &module_tree_path)?;
                Ok(tree)
            }
            .await;
            outcome.map_err(|error| {
                LOGGER.error(&format!(
                    "Error processing module {}: {}",
                    module_name, error
                ));
                LOGGER.error(&format!("Traceback: {}", format_exc(error.as_ref())));
                error
            })
        })
    }
    fn run_update_agent<'a>(
        &'a self,
        system_prompt: &'a str,
        user_prompt: &'a str,
        deps: CodeWikiDeps,
    ) -> LocalBoxFuture<'a, Result<AgentReply, AnyError>> {
        Box::pin(async move {
            let config = self.config();
            let module_name = deps.current_module_name.clone();
            let agent = build_agent(self.agent_spec(
                format!("update:{module_name}"),
                vec![read_code_components_tool(), str_replace_editor_tool()],
                system_prompt.to_string(),
            ));
            let started = crate::py::datetime::time();
            let shared: SharedDeps = Rc::new(RefCell::new(deps));
            let options = AgentRunOptions {
                usage_limits: Some(request_limits(&config)),
                message_history: None,
            };
            let ledger = self.usage_ledger();
            let agent_ref: &dyn DocAgent = agent.as_ref();
            let result = track_usage(
                &ledger,
                &config,
                "update_agent",
                &module_name,
                |tracked| async move {
                    let _finally = LastUsageOnExit {
                        base: &self.base,
                        tracked,
                    };
                    agent_ref.run(user_prompt, shared, options).await
                },
            )
            .await?;
            let seconds = crate::py::datetime::time() - started;
            Ok(AgentReply {
                text: result.output,
                usage: self.base.last_usage(),
                seconds,
                meta: Dict::new(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_run_usage_none_without_usage() {
        assert_eq!(run_usage(&AgentRun::default()), None);
    }
}
