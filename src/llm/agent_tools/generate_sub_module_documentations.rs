//! Port of `codewiki/src/be/agent_tools/generate_sub_module_documentations.py`: the tool that hands
//! sub-modules to sub-agents.

use std::rc::Rc;

use indexmap::IndexMap;
use serde_json::{json, Value};

use crate::deps::pydantic_ai::{Model, RunContext, Tool, ToolError, UsageLimits};
use crate::docgen::config::Config;
use crate::docgen::doc_layout::{config_layout, module_doc_file};
use crate::docgen::module_naming::{plan_sub_module_specs, skipped_report, sub_module_report};
use crate::docgen::module_scope::{can_split_module, prepare_sized_submodule_partition};
use crate::docgen::prompt_template::{
    format_leaf_system_prompt, format_system_prompt, format_user_prompt,
};
use crate::llm::agent_tools::deps::{subscript_error, CodeWikiDeps, SharedDeps};
use crate::llm::agent_tools::doc_guard::{
    new_agent, AgentFactory, AgentSpec, DocAgent, RunUntilOptions,
};
use crate::llm::agent_tools::read_code_components::read_code_components_tool;
use crate::llm::agent_tools::str_replace_editor::str_replace_editor_tool;
use crate::llm::agent_tools::tool_args::ArgReader;
use crate::llm::backend::{Dict, LocalBoxFuture};
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::patch::Patch;

static LOGGER: Logger =
    Logger::new("codewiki.src.be.agent_tools.generate_sub_module_documentations");

/// The module's `Agent` name; not set: doc_guard::new_agent.
pub static AGENT: Patch<AgentFactory> =
    Patch::new("codewiki.src.be.agent_tools.generate_sub_module_documentations.Agent");

pub type FallbackModelsFn = std::sync::Arc<
    dyn Fn(
            &Config,
        ) -> Result<
            Option<std::rc::Rc<dyn crate::deps::pydantic_ai::Model>>,
            crate::py::exceptions::AnyError,
        > + Send
        + Sync,
>;
pub static CREATE_FALLBACK_MODELS: Patch<FallbackModelsFn> = Patch::new(
    "codewiki.src.be.agent_tools.generate_sub_module_documentations.create_fallback_models",
);

pub type RunUntilDocWrittenFn = std::sync::Arc<
    dyn Fn(
            &dyn DocAgent,
            &str,
            SharedDeps,
            RunUntilOptions,
        ) -> LocalBoxFuture<'static, Result<(), crate::py::exceptions::AnyError>>
        + Send
        + Sync,
>;
pub static RUN_UNTIL_DOC_WRITTEN: Patch<RunUntilDocWrittenFn> = Patch::new(
    "codewiki.src.be.agent_tools.generate_sub_module_documentations.run_until_doc_written",
);

const NAME: &str = "generate_sub_module_documentation";
const DESCRIPTION: &str = "Delegate documentation generation of sub-modules to sub-agents. Each sub-module will be documented separately.";
const SPECS_DESCRIPTION: &str = "A dictionary mapping sub-module names to their core component IDs.\nExample: {\"authentication\": [\"auth_handler.py::AuthHandler\", \"auth_middleware.py::verify_token\"], \"database\": [\"db_client.py::DBClient\", \"models.py::UserModel\"]}\nEach key is a descriptive sub-module name, and the value is a list of component IDs from the current module's core components that belong to that sub-module.\nSub-module names must be unique across the whole wiki. A name already used by another module is\nprefixed with the current module name; a name that is already documented (plain or prefixed)\nis SKIPPED, not regenerated. The tool result reports the final file names actually saved and\nevery skipped request. Children below the configured minimum code-token size are\nmerged into a nearby sibling. Partitions with fewer than two viable children are\nrejected; document the module directly instead.";
const CANNOT_DELEGATE: &str =
    "module cannot delegate: file count, token threshold or depth limit; write this module directly";

/// `value = tree; for key in path: value = value[key]["children"]`: the children dict of the module at
/// `path`. Err: KeyError of a missing name or `children`, TypeError of a value that is no dict.
fn children_at<'a>(tree: &'a mut Dict, path: &[String]) -> Result<&'a mut Dict, BuiltinError> {
    let mut level = tree;
    for key in path {
        let info = match level.get_mut(key) {
            Some(info) => info,
            None => return Err(BuiltinError::KeyError(key.clone())),
        };
        let info = match info {
            Value::Object(map) => map,
            other => return Err(subscript_error(other)),
        };
        level = match info.get_mut("children") {
            Some(Value::Object(children)) => children,
            Some(other) => return Err(subscript_error(other)),
            None => return Err(BuiltinError::KeyError("children".to_string())),
        };
    }
    Ok(level)
}

fn to_usize(n: i64) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// Puts back the four deps fields a child changed, when the child ends in any way (also when the
/// future is dropped): the source's `finally`.
struct RestoreFields {
    deps: SharedDeps,
    previous_name: String,
    previous_scope: Option<Option<Vec<String>>>,
}

impl Drop for RestoreFields {
    fn drop(&mut self) {
        if let Ok(mut d) = self.deps.try_borrow_mut() {
            d.path_to_current_module.pop();
            d.current_depth -= 1;
            d.current_module_name = std::mem::take(&mut self.previous_name);
            if let Some(scope) = self.previous_scope.take() {
                d.scope_component_ids = scope;
            }
        }
    }
}

/// The tool body (`ctx.deps` is `deps`): delegate documentation of sub-modules to sub-agents.
pub async fn generate_sub_module_documentation(
    deps: &SharedDeps,
    sub_module_specs: IndexMap<String, Vec<String>>,
) -> Result<String, AnyError> {
    let (
        previous_module_name,
        parent_path,
        components,
        config,
        current_depth,
        max_depth,
        docs_path,
        tree,
        custom,
    ) = {
        let d = deps.borrow();
        (
            d.current_module_name.clone(),
            d.path_to_current_module.clone(),
            d.components.clone(),
            d.config.clone(),
            d.current_depth,
            d.max_depth,
            d.absolute_docs_path.clone(),
            d.module_tree.clone(),
            d.custom_instructions.clone(),
        )
    };
    let module_ids = deps.borrow().module_component_ids()?;
    let layout = config_layout(&config);

    if !can_split_module(
        &components,
        &module_ids,
        &config,
        current_depth,
        Some(max_depth),
    )? {
        let skipped: IndexMap<String, String> = sub_module_specs
            .keys()
            .map(|name| (name.clone(), CANNOT_DELEGATE.to_string()))
            .collect();
        return Ok(skipped_report(
            &skipped,
            &module_doc_file(&previous_module_name, Some(&parent_path), Some(layout)),
        ));
    }

    // Resolve name collisions against the module tree and files already on disk before touching the
    // tree: names are unique across the wiki. A request that is already documented is skipped.
    let mut plan = plan_sub_module_specs(
        &sub_module_specs,
        Some(&previous_module_name),
        &tree.snapshot(),
        &docs_path,
    );
    let parent_doc = module_doc_file(&previous_module_name, Some(&parent_path), Some(layout));
    if plan.name_map.is_empty() {
        return Ok(skipped_report(&plan.skipped, &parent_doc));
    }
    let mut final_specs: IndexMap<String, Vec<String>> = IndexMap::new();
    for (requested_name, core_component_ids) in &sub_module_specs {
        if let Some(final_name) = plan.name_map.get(requested_name) {
            final_specs.insert(final_name.clone(), core_component_ids.clone());
        }
    }

    let existing_children = tree.with(|t| children_at(t, &parent_path).map(|c| c.clone()))?;
    let (sized_specs, rejected) = prepare_sized_submodule_partition(
        &final_specs,
        &module_ids,
        &components,
        &existing_children,
        to_usize(config.min_token_per_module),
        Some(to_usize(config.max_token_per_module)),
    )?;
    let final_specs = sized_specs;
    for (requested, final_name) in plan.name_map.clone() {
        if !final_specs.contains_key(&final_name) {
            let reason = match rejected.get(&final_name) {
                Some(reason) => reason.clone(),
                None => return Err(Box::new(BuiltinError::KeyError(final_name))),
            };
            plan.skipped.insert(requested.clone(), reason);
            plan.name_map.shift_remove(&requested);
        }
    }
    if final_specs.is_empty() {
        return Ok(skipped_report(&plan.skipped, &parent_doc));
    }

    let fallback_models: Option<Rc<dyn Model>> = match CREATE_FALLBACK_MODELS.get() {
        Some(create) => create(&config)?,
        None => Some(Rc::new(crate::llm::llm_services::create_fallback_models(
            &config,
        )?)),
    };

    // Reserve every child's complete file scope before running any agent.
    tree.with(|t| -> Result<(), BuiltinError> {
        let children = children_at(t, &parent_path)?;
        for (sub_module_name, core_component_ids) in &final_specs {
            children.insert(
                sub_module_name.clone(),
                json!({"components": core_component_ids, "children": {}}),
            );
        }
        Ok(())
    })?;

    for (sub_module_name, core_component_ids) in &final_specs {
        let depth = deps.borrow().current_depth;
        // Visual indentation for nested modules.
        let indent = "  ".repeat(to_usize(depth));
        let arrow = if depth > 0 { "└─" } else { "→" };
        LOGGER.info(&format!(
            "{indent}{arrow} Generating documentation for sub-module: {sub_module_name}"
        ));

        let child_depth = depth + 1;
        let mut child_path = parent_path.clone();
        child_path.push(sub_module_name.clone());
        let can_split = can_split_module(
            &components,
            core_component_ids,
            &config,
            child_depth,
            Some(max_depth),
        )?;
        let (system_prompt, tools) = if can_split {
            (
                format_system_prompt(
                    sub_module_name,
                    custom.as_deref(),
                    Some(&child_path),
                    Some(layout),
                ),
                vec![
                    read_code_components_tool(),
                    str_replace_editor_tool(),
                    generate_sub_module_documentation_tool(),
                ],
            )
        } else {
            (
                format_leaf_system_prompt(
                    sub_module_name,
                    custom.as_deref(),
                    Some(&child_path),
                    Some(layout),
                ),
                vec![read_code_components_tool(), str_replace_editor_tool()],
            )
        };
        let spec = AgentSpec {
            model: fallback_models.clone(),
            name: sub_module_name.clone(),
            tools,
            system_prompt,
            retries: config.agent_retries,
        };
        let sub_agent = match AGENT.get() {
            Some(factory) => factory(spec),
            None => new_agent(spec),
        };

        let previous_scope = {
            let mut d = deps.borrow_mut();
            let previous_scope = d.scope_component_ids.replace(core_component_ids.clone());
            d.current_module_name = sub_module_name.clone();
            d.path_to_current_module.push(sub_module_name.clone());
            d.current_depth += 1;
            previous_scope
        };
        let _restore = RestoreFields {
            deps: deps.clone(),
            previous_name: previous_module_name.clone(),
            previous_scope: Some(previous_scope),
        };

        crate::llm::api_usage::usage_target(sub_module_name, async {
            let (module_name, module_path) = {
                let d = deps.borrow();
                (
                    d.current_module_name.clone(),
                    d.path_to_current_module.clone(),
                )
            };
            let user_prompt = format_user_prompt(
                &module_name,
                core_component_ids,
                &components,
                &tree.snapshot(),
                Some(&module_path),
                Some(layout),
            )?;
            let options = RunUntilOptions {
                module_name: sub_module_name.clone(),
                module_path,
                layout: Some(layout.to_string()),
                usage_limits: Some(UsageLimits::new(Some(
                    u32::try_from(config.request_limit.max(0)).unwrap_or(u32::MAX),
                ))),
            };
            match RUN_UNTIL_DOC_WRITTEN.get() {
                Some(run) => run(sub_agent.as_ref(), &user_prompt, deps.clone(), options).await,
                None => crate::llm::agent_tools::doc_guard::run_until_doc_written(
                    sub_agent.as_ref(),
                    &user_prompt,
                    deps,
                    &options,
                )
                .await
                .map(|_| ()),
            }
        })
        .await?;
    }

    // Restore the previous module name.
    deps.borrow_mut().current_module_name = previous_module_name.clone();

    Ok(sub_module_report(
        &plan.name_map,
        &plan.skipped,
        &docs_path,
        &tree.snapshot(),
        &previous_module_name,
        &parent_path,
        layout,
    ))
}

/// The input schema pydantic-ai builds from the function's signature (probe tool_definitions.py).
fn parameters_json_schema() -> Value {
    json!({
        "additionalProperties": false,
        "properties": {
            "sub_module_specs": {
                "additionalProperties": {"items": {"type": "string"}, "type": "array"},
                "description": SPECS_DESCRIPTION,
                "type": "object"
            }
        },
        "required": ["sub_module_specs"],
        "type": "object"
    })
}

/// `generate_sub_module_documentation_tool`.
pub fn generate_sub_module_documentation_tool() -> Tool<CodeWikiDeps> {
    Tool::new(
        NAME,
        DESCRIPTION,
        parameters_json_schema(),
        |args| {
            let mut reader = ArgReader::new(args);
            let specs = reader.take_str_list_map("sub_module_specs");
            reader.finish_details()?;
            Ok(specs.unwrap_or_default())
        },
        |ctx: RunContext<CodeWikiDeps>, specs: IndexMap<String, Vec<String>>| async move {
            generate_sub_module_documentation(&ctx.deps, specs)
                .await
                .map_err(ToolError::Other)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_walk() {
        let mut tree = match json!({"a": {"components": [], "children": {"b": {"children": {}}}}}) {
            Value::Object(m) => m,
            _ => Dict::new(),
        };
        assert!(
            children_at(&mut tree, &["a".to_string(), "b".to_string()]).is_ok_and(|c| c.is_empty())
        );
        assert_eq!(
            children_at(&mut tree, &["x".to_string()]).err(),
            Some(BuiltinError::KeyError("x".to_string()))
        );
        let mut tree = match json!({"a": {"components": []}}) {
            Value::Object(m) => m,
            _ => Dict::new(),
        };
        assert_eq!(
            children_at(&mut tree, &["a".to_string()]).err(),
            Some(BuiltinError::KeyError("children".to_string()))
        );
    }

    #[test]
    fn schema_matches_probe() {
        let schema = parameters_json_schema();
        let text = crate::py::json::dumps(&schema, &crate::py::json::DumpOptions::default());
        assert!(text.starts_with("{\"additionalProperties\": false, \"properties\": {\"sub_module_specs\": {\"additionalProperties\": {\"items\": {\"type\": \"string\"}, \"type\": \"array\"}, \"description\": \"A dictionary mapping"));
        assert!(text.ends_with("document the module directly instead.\", \"type\": \"object\"}}, \"required\": [\"sub_module_specs\"], \"type\": \"object\"}"));
    }
}
