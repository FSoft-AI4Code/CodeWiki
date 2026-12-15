//! `codewiki/mcp/tools/code_reader.py`: the tool `read_code_components`.
//!
//! Writes the full source of the asked components to the session's workspace (one `.src` file each)
//! instead of sending it over stdio; the answer holds the file names.

use serde_json::{json, Map, Value};

use crate::interface::mcp::pyvalue;
use crate::interface::mcp::session::SessionStore;
use crate::py::exceptions::AnyError;
use crate::py::json::{dumps, DumpOptions};
use crate::py::path::{name, to_text};

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

/// The tool `read_code_components`.
pub fn handle_read_code_components(
    arguments: &Args,
    store: &SessionStore,
) -> Result<String, AnyError> {
    let session = match store.lookup(arguments)? {
        Ok(session) => session,
        Err(answer) => return Ok(answer),
    };

    let (components, workspace) = {
        let state = session.lock();
        (state.components.clone(), state.workspace.clone())
    };
    let Some(workspace) = workspace else {
        return Ok(pyvalue::error_json("Session workspace not initialized."));
    };

    let component_ids = pyvalue::iterate(pyvalue::item(arguments, "component_ids")?)?;

    let mut written_files = Map::new(); // file name -> component id
    let mut not_found: Vec<Value> = Vec::new();
    for cid in component_ids {
        if let Some(error) = pyvalue::unhashable(&cid) {
            return Err(error.into());
        }
        let node = cid.as_str().and_then(|id| components.get(id));
        let (Some(node), Value::String(id)) = (node, &cid) else {
            not_found.push(cid);
            continue;
        };
        // f"{lang}": None is written `None`.
        let lang = node.language.clone().unwrap_or_else(|| "None".to_string());
        let source = crate::py::text::strip(node.source_code.as_deref().unwrap_or(""));
        let file_path = workspace.write_component_source(id, source, &lang)?;
        written_files.insert(name(&file_path), Value::String(id.clone()));
    }

    let result = json!({
        "written": written_files.len(),
        "not_found_count": not_found.len(),
        "not_found": not_found,
        "source_dir": to_text(&workspace.root.join("sources")),
        "files": written_files,
    });
    Ok(dumps(&result, &DumpOptions::indent(2).unicode()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interface::mcp::workspace::SessionWorkspace;
    use indexmap::IndexMap;

    fn args(v: Value) -> Args {
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn test_unknown_ids_and_missing_workspace() {
        let store = SessionStore::new();
        let session = store.create("/repo", "/repo/docs", IndexMap::new(), Vec::new(), None);
        let sid = session.session_id();
        let call = json!({"session_id": sid, "component_ids": ["zz", 5]});
        assert_eq!(
            handle_read_code_components(&args(call.clone()), &store).expect("answer"),
            r#"{"error": "Session workspace not initialized."}"#
        );

        let repo = crate::py::fs::mkdtemp("mcp_reader_").expect("temp folder");
        let workspace = SessionWorkspace::new(&repo, &sid).expect("workspace");
        session.lock().workspace = Some(workspace.clone());
        let answer = handle_read_code_components(&args(call), &store).expect("answer");
        let expected = dumps(
            &json!({
                "written": 0,
                "not_found_count": 2,
                "not_found": ["zz", 5],
                "source_dir": to_text(&workspace.root.join("sources")),
                "files": {},
            }),
            &DumpOptions::indent(2).unicode(),
        );
        assert_eq!(answer, expected);

        let err = handle_read_code_components(&args(json!({"session_id": sid})), &store)
            .err()
            .expect("KeyError");
        assert_eq!(err.to_string(), "'component_ids'");
        let err = handle_read_code_components(
            &args(json!({"session_id": sid, "component_ids": [["a"]]})),
            &store,
        )
        .err()
        .expect("TypeError");
        assert_eq!(err.to_string(), "unhashable type: 'list'");
        let unknown = handle_read_code_components(
            &args(json!({"session_id": "nope", "component_ids": []})),
            &store,
        )
        .expect("answer");
        assert_eq!(
            unknown,
            r#"{"error": "Session nope not found or expired."}"#
        );
        let _ = crate::py::fs::rmtree(&repo, true);
    }
}
