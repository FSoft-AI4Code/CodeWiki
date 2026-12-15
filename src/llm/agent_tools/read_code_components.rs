//! Port of `codewiki/src/be/agent_tools/read_code_components.py`.

use serde_json::json;

use crate::deps::pydantic_ai::{RunContext, Tool, ToolError};
use crate::llm::agent_tools::deps::CodeWikiDeps;
use crate::llm::agent_tools::tool_args::ArgReader;
use crate::py::exceptions::BuiltinError;

const NAME: &str = "read_code_components";
const DESCRIPTION: &str = "Read the code of a given list of component ids";
const COMPONENT_IDS_DESCRIPTION: &str = "The ids of the components to read, e.g. [\"sweagent/types.py::AgentRunResult\", \"auth/middleware.py::verify_token\"] where the part before :: is the file path and the part after :: is the component name";

/// Per id `# Component <id> not found`, or `# Component <id>:\n<source_code, stripped>\n\n`; joined by
/// "\n". (The Python function is `async` but waits for nothing.) A component whose `source_code` is
/// None gives the text of Python's AttributeError in its place (the tool itself fails with it).
pub fn read_code_components(deps: &CodeWikiDeps, component_ids: &[String]) -> String {
    try_read_code_components(deps, component_ids).unwrap_or_else(|error| error.to_string())
}

/// The tool body. Err: AttributeError for a component without source code (Python's `None.strip()`).
fn try_read_code_components(
    deps: &CodeWikiDeps,
    component_ids: &[String],
) -> Result<String, BuiltinError> {
    let mut results: Vec<String> = Vec::with_capacity(component_ids.len());
    for component_id in component_ids {
        match deps.components.get(component_id) {
            None => results.push(format!("# Component {component_id} not found")),
            Some(node) => {
                let source = node.source_code.as_deref().ok_or_else(|| {
                    BuiltinError::AttributeError(
                        "'NoneType' object has no attribute 'strip'".to_string(),
                    )
                })?;
                results.push(format!(
                    "# Component {component_id}:\n{}\n\n",
                    crate::py::text::strip(source)
                ));
            }
        }
    }
    Ok(results.join("\n"))
}

/// The input schema pydantic-ai builds from the function's signature (probe tool_definitions.py).
fn parameters_json_schema() -> serde_json::Value {
    json!({
        "additionalProperties": false,
        "properties": {
            "component_ids": {
                "description": COMPONENT_IDS_DESCRIPTION,
                "items": {"type": "string"},
                "type": "array"
            }
        },
        "required": ["component_ids"],
        "type": "object"
    })
}

/// `read_code_components_tool`.
pub fn read_code_components_tool() -> Tool<CodeWikiDeps> {
    Tool::new(
        NAME,
        DESCRIPTION,
        parameters_json_schema(),
        |args| {
            let mut reader = ArgReader::new(args);
            let component_ids = reader.take_str_list("component_ids");
            reader.finish_details()?;
            Ok(component_ids.unwrap_or_default())
        },
        |ctx: RunContext<CodeWikiDeps>, component_ids: Vec<String>| async move {
            let result = try_read_code_components(&ctx.deps.borrow(), &component_ids);
            result.map_err(|error| ToolError::Other(Box::new(error)))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_keys_in_order() {
        let schema = parameters_json_schema();
        let keys: Vec<&String> = schema
            .as_object()
            .map(|m| m.keys().collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            ["additionalProperties", "properties", "required", "type"]
        );
        let prop = &schema["properties"]["component_ids"];
        let keys: Vec<&String> = prop
            .as_object()
            .map(|m| m.keys().collect())
            .unwrap_or_default();
        assert_eq!(keys, ["description", "items", "type"]);
    }
}
