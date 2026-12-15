//! `codewiki/mcp/tools/prompt_server.py`: the tool `get_prompt`.
//!
//! Serves CodeWiki's prompt templates to the IDE agent, with the variables it gives filled in, so the
//! agent follows the same method as the CLI.

use serde_json::{json, Map, Value};

use crate::docgen::config::DEFAULT_LAYOUT;
use crate::docgen::prompt_template::{
    format_cluster_prompt, format_leaf_system_prompt, format_links_note, format_system_prompt,
    format_template, MODULE_OVERVIEW_PROMPT, REPO_OVERVIEW_PROMPT, USER_PROMPT,
};
use crate::interface::mcp::pyvalue::{self, dict, truthy, type_name};
use crate::interface::mcp::session::SessionStore;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::fmt::str_value;
use crate::py::json::{dumps, DumpOptions};

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

/// `_PROMPT_CATALOG`: (prompt type, description, usage hint), in the source's order.
static PROMPT_CATALOG: [(&str, &str, &str); 6] = [
    (
        "cluster",
        "Prompt for grouping components into modules. The LLM receives a component list and returns a JSON module tree.",
        "Use this prompt to cluster components into logical modules. \
         The response should contain <GROUPED_COMPONENTS> JSON. \
         Pass the component list from analyze_repo's component_index.",
    ),
    (
        "system_complex",
        "System prompt for documenting a complex (multi-file, parent) module. Includes sub-module delegation instructions.",
        "Use as the system prompt when generating docs for a parent module. \
         The agent should create the module's page at its doc_path (from \
         processing_order.json) with architecture overview and cross-references to \
         sub-module docs. Pass variables module_name and module_path.",
    ),
    (
        "system_leaf",
        "System prompt for documenting a leaf (single-file or simple) module.",
        "Use as the system prompt when generating docs for a leaf module. \
         The agent should create the module's page at its doc_path (from \
         processing_order.json) with detailed documentation including Mermaid diagrams. \
         Pass variables module_name and module_path.",
    ),
    (
        "user",
        "User prompt template that provides the module tree and core component source code.",
        "Use as the user/assistant prompt alongside system_leaf or system_complex. \
         It provides the module tree context and the actual source code of core components.",
    ),
    (
        "overview_module",
        "Prompt for generating a parent module overview from its children's documentation.",
        "Use this after all child modules are documented. \
         Provide the module tree with children's docs embedded. \
         The response should be wrapped in <OVERVIEW> tags.",
    ),
    (
        "overview_repo",
        "Prompt for generating the final repository overview.",
        "Use this as the LAST step after all modules are documented. \
         Provide the full module tree with child docs. \
         Save the result as overview.md.",
    ),
];

/// The tool `get_prompt`. `store` is not used (the source takes it too).
pub fn handle_get_prompt(arguments: &Args, store: &SessionStore) -> Result<String, AnyError> {
    let _ = store;
    let prompt_type = pyvalue::item(arguments, "prompt_type")?;
    let variables = arguments
        .get("variables")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if let Some(error) = pyvalue::unhashable(prompt_type) {
        return Err(error.into());
    }
    let entry = prompt_type
        .as_str()
        .and_then(|t| PROMPT_CATALOG.iter().find(|(name, _, _)| *name == t));
    let Some((name, description, usage_hint)) = entry else {
        let available: Vec<&str> = PROMPT_CATALOG.iter().map(|(name, _, _)| *name).collect();
        let answer = json!({
            "error": format!("Unknown prompt_type: {}", str_value(prompt_type)),
            "available_types": available,
        });
        return Ok(dumps(&answer, &DumpOptions::default()));
    };

    let content = resolve_prompt(name, &variables)?;
    let result = json!({
        "prompt_type": name,
        "description": description,
        "usage_hint": usage_hint,
        "content": content,
    });
    Ok(dumps(&result, &DumpOptions::indent(2).unicode()))
}

/// `variables.get(key, default)` as text (`str()` of the value); a null is `None`.
fn text_var(variables: &Map<String, Value>, key: &str, default: &str) -> String {
    match variables.get(key) {
        Some(v) => str_value(v),
        None => default.to_string(),
    }
}

/// `_page_location(variables, module_name)`: the module's path in the tree and the docs layout.
fn page_location(
    variables: &Map<String, Value>,
    module_name: &str,
) -> Result<(Vec<String>, String), AnyError> {
    let module_path = match variables.get("module_path").filter(|v| truthy(v)) {
        None => vec![module_name.to_string()],
        Some(Value::String(s)) => s
            .split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect(),
        Some(other) => pyvalue::iterate(other)?.iter().map(str_value).collect(),
    };
    let layout = match variables.get("layout").filter(|v| truthy(v)) {
        Some(v) => str_value(v),
        None => DEFAULT_LAYOUT.to_string(),
    };
    Ok((module_path, layout))
}

/// `repo_structure if isinstance(repo_structure, str) else json.dumps(repo_structure, indent=4)`.
fn repo_structure(variables: &Map<String, Value>) -> String {
    match variables.get("repo_structure") {
        None => "<REPO_STRUCTURE placeholder>".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => dumps(other, &DumpOptions::indent(4)),
    }
}

/// `_resolve_prompt(prompt_type, variables)`: the prompt text with the variables filled in.
pub fn resolve_prompt(prompt_type: &str, variables: &Value) -> Result<String, AnyError> {
    match prompt_type {
        "cluster" => {
            let vars = dict(variables, "get")?;
            let pcc = text_var(
                vars,
                "potential_core_components",
                "<POTENTIAL_CORE_COMPONENTS placeholder>",
            );
            let module_tree = match vars.get("module_tree") {
                None | Some(Value::Null) => None,
                Some(Value::Object(map)) => Some(map),
                Some(other) => {
                    return Err(BuiltinError::AttributeError(format!(
                        "'{}' object has no attribute 'items'",
                        type_name(other)
                    ))
                    .into())
                }
            };
            let module_name = match vars.get("module_name") {
                None | Some(Value::Null) => None,
                Some(v) => Some(str_value(v)),
            };
            Ok(format_cluster_prompt(
                &pcc,
                module_tree,
                module_name.as_deref(),
            )?)
        }
        "system_complex" | "system_leaf" => {
            let vars = dict(variables, "get")?;
            let module_name = text_var(vars, "module_name", "MODULE_NAME");
            let custom_instructions = vars
                .get("custom_instructions")
                .filter(|v| truthy(v))
                .map(str_value);
            let (module_path, layout) = page_location(vars, &module_name)?;
            let format = if prompt_type == "system_complex" {
                format_system_prompt
            } else {
                format_leaf_system_prompt
            };
            Ok(format(
                &module_name,
                custom_instructions.as_deref(),
                Some(module_path.as_slice()),
                Some(layout.as_str()),
            ))
        }
        "user" => {
            let vars = dict(variables, "get")?;
            let module_name = text_var(vars, "module_name", "MODULE_NAME");
            let module_tree = match vars.get("module_tree").filter(|v| truthy(v)) {
                Some(tree) => dumps(tree, &DumpOptions::indent(2)),
                None => "<MODULE_TREE placeholder>".to_string(),
            };
            let (module_path, layout) = page_location(vars, &module_name)?;
            let codes = text_var(
                vars,
                "formatted_core_component_codes",
                "<CORE_COMPONENT_CODES placeholder — use read_code_components to get source code>",
            );
            let prompt = format_template(
                USER_PROMPT,
                &[
                    ("module_name", &module_name),
                    ("module_tree", &module_tree),
                    ("formatted_core_component_codes", &codes),
                ],
            );
            Ok(format!(
                "{prompt}\n\n{}",
                format_links_note(
                    &module_name,
                    Some(module_path.as_slice()),
                    Some(layout.as_str())
                )
            ))
        }
        "overview_module" => {
            let vars = dict(variables, "get")?;
            let module_name = text_var(vars, "module_name", "MODULE_NAME");
            let structure = repo_structure(vars);
            Ok(format_template(
                MODULE_OVERVIEW_PROMPT,
                &[
                    ("module_name", &module_name),
                    ("repo_structure", &structure),
                ],
            ))
        }
        "overview_repo" => {
            let vars = dict(variables, "get")?;
            let repo_name = text_var(vars, "repo_name", "REPO_NAME");
            let structure = repo_structure(vars);
            Ok(format_template(
                REPO_OVERVIEW_PROMPT,
                &[("repo_name", &repo_name), ("repo_structure", &structure)],
            ))
        }
        other => Ok(format!("Unknown prompt type: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: Value) -> Args {
        v.as_object().cloned().unwrap_or_default()
    }

    fn vars(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn test_unknown_prompt_type_lists_the_six_types() {
        let store = SessionStore::new();
        let expected = r#"{"error": "Unknown prompt_type: zzz", "available_types": ["cluster", "system_complex", "system_leaf", "user", "overview_module", "overview_repo"]}"#;
        assert_eq!(
            handle_get_prompt(&args(json!({"prompt_type": "zzz"})), &store).expect("answer"),
            expected
        );
        let answer =
            handle_get_prompt(&args(json!({"prompt_type": null})), &store).expect("answer");
        assert!(answer.starts_with(r#"{"error": "Unknown prompt_type: None", "#));
        let answer = handle_get_prompt(&args(json!({"prompt_type": 5})), &store).expect("answer");
        assert!(answer.starts_with(r#"{"error": "Unknown prompt_type: 5", "#));
        let err = handle_get_prompt(&args(json!({})), &store)
            .err()
            .expect("KeyError");
        assert_eq!(err.to_string(), "'prompt_type'");
        let err = handle_get_prompt(&args(json!({"prompt_type": ["user"]})), &store)
            .err()
            .expect("TypeError");
        assert_eq!(err.to_string(), "unhashable type: 'list'");
        assert_eq!(
            resolve_prompt("zzz", &json!(null)).expect("text"),
            "Unknown prompt type: zzz"
        );
        let err = resolve_prompt("user", &json!(null))
            .err()
            .expect("AttributeError");
        assert_eq!(err.to_string(), "'NoneType' object has no attribute 'get'");
    }

    #[test]
    fn test_page_location() {
        let flat = |extra: Value| {
            let mut v = vars(extra);
            v.insert("layout".into(), json!("flat"));
            page_location(&v, "M").map_err(|e| e.to_string())
        };
        let strings = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(flat(json!({})), Ok((strings(&["M"]), "flat".to_string())));
        assert_eq!(
            flat(json!({"module_path": ""})),
            Ok((strings(&["M"]), "flat".to_string()))
        );
        assert_eq!(
            flat(json!({"module_path": "a/b//c/"})),
            Ok((strings(&["a", "b", "c"]), "flat".to_string()))
        );
        assert_eq!(
            flat(json!({"module_path": ["x", "y"]})),
            Ok((strings(&["x", "y"]), "flat".to_string()))
        );
        assert_eq!(
            flat(json!({"module_path": {"k": 1, "l": 2}})),
            Ok((strings(&["k", "l"]), "flat".to_string()))
        );
        assert_eq!(
            flat(json!({"module_path": 5})),
            Err("'int' object is not iterable".to_string())
        );
        assert_eq!(
            page_location(&vars(json!({})), "M").map_err(|e| e.to_string()),
            Ok((strings(&["M"]), DEFAULT_LAYOUT.to_string()))
        );
    }
}
