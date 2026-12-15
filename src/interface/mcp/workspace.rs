//! `codewiki/mcp/workspace.py`: the folder of one session on disk.
//!
//! The server writes big analysis results (component index, leaf nodes, source code) to
//! `<repo>/.codewiki/sessions/<session_id>/`, and the IDE agent reads them from there.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::py::env::absolute;
use crate::py::exceptions::{AnyError, BuiltinError, OsError};
use crate::py::json::{dumps, loads, DumpOptions};
use crate::py::logging::Logger;
use crate::py::path::{from_text, to_text};
use crate::py::text::Errors;

static LOGGER: Logger = Logger::new("codewiki.mcp.workspace");

/// `_WORKSPACE_REL`: the base folder under the repository.
const WORKSPACE_REL: [&str; 2] = [".codewiki", "sessions"];

/// `_safe_filename(component_id)`: `<sanitized>_<hash>.src`.
pub fn safe_filename(component_id: &str) -> Result<String, BuiltinError> {
    let replaced = crate::py::re::sub(r"[^\w\-.]", "__", component_id, 0, crate::py::re::NONE);
    let sanitized = crate::py::text::slice(&replaced, None, Some(180));
    let digest = crate::py::hashlib::sha1_hex(&crate::py::text::encode_utf8(component_id)?);
    let hash_suffix: String = digest.chars().take(8).collect();
    Ok(format!("{sanitized}_{hash_suffix}.src"))
}

/// `SessionWorkspace`: the folder `<repo>/.codewiki/sessions/<session_id>/` of one session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionWorkspace {
    pub root: PathBuf,
}

impl SessionWorkspace {
    /// Makes `root` (with parents) and `root/sources`.
    pub fn new(repo_path: &Path, session_id: &str) -> Result<SessionWorkspace, OsError> {
        let mut root = repo_path.to_path_buf();
        for part in WORKSPACE_REL {
            root.push(part);
        }
        root.push(from_text(session_id));
        crate::py::fs::makedirs(&root, true)?;
        crate::py::fs::makedirs(&root.join("sources"), true)?;
        LOGGER.debug(&format!("Workspace created at {}", to_text(&root)));
        Ok(SessionWorkspace { root })
    }

    /// `write_json(name, data)`: `json.dumps(data, indent=2, ensure_ascii=False)` to `root/name`.
    pub fn write_json(&self, name: &str, data: &Value) -> Result<PathBuf, AnyError> {
        let p = self.root.join(from_text(name));
        crate::py::fs::write_text(&p, &dumps(data, &DumpOptions::indent(2).unicode()))?;
        Ok(p)
    }

    /// `write_component_source(component_id, source, language)`.
    pub fn write_component_source(
        &self,
        component_id: &str,
        source: &str,
        language: &str,
    ) -> Result<PathBuf, AnyError> {
        let p = self
            .root
            .join("sources")
            .join(from_text(&safe_filename(component_id)?));
        let header = format!("// Component: {component_id}\n// Language: {language}\n");
        crate::py::fs::write_text(&p, &format!("{header}{source}"))?;
        Ok(p)
    }

    /// `read_json(name)`: `None` when the file is missing.
    pub fn read_json(&self, name: &str) -> Result<Option<Value>, AnyError> {
        let p = self.root.join(from_text(name));
        if !absolute(&p).exists() {
            return Ok(None);
        }
        let text = crate::py::fs::read_text(&p, Errors::Strict)?;
        Ok(Some(loads(&text)?))
    }

    /// `cleanup()`: removes the folder, then `.codewiki/sessions` and `.codewiki` when left empty.
    pub fn cleanup(&self) {
        if absolute(&self.root).exists() {
            let _ = crate::py::fs::rmtree(&self.root, true);
        }
        // `except OSError: pass`
        let _ = self.prune_empty_parents();
        LOGGER.debug(&format!("Workspace cleaned up: {}", to_text(&self.root)));
    }

    fn prune_empty_parents(&self) -> std::io::Result<()> {
        let Some(sessions_dir) = self.root.parent() else {
            return Ok(());
        };
        let sessions_abs = absolute(sessions_dir);
        if sessions_abs.exists() && is_empty_dir(&sessions_abs)? {
            std::fs::remove_dir(&sessions_abs)?;
            if let Some(base_dir) = sessions_dir.parent() {
                let base_abs = absolute(base_dir);
                if base_abs.exists() && is_empty_dir(&base_abs)? {
                    std::fs::remove_dir(&base_abs)?;
                }
            }
        }
        Ok(())
    }
}

/// `not any(path.iterdir())`.
fn is_empty_dir(path: &Path) -> std::io::Result<bool> {
    match std::fs::read_dir(path)?.next() {
        None => Ok(true),
        Some(Ok(_)) => Ok(false),
        Some(Err(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_repo() -> PathBuf {
        crate::py::fs::mkdtemp("mcp_workspace_").expect("temp folder")
    }

    #[test]
    fn test_safe_filename() {
        assert_eq!(
            safe_filename("src/main.py::MyClass").as_deref(),
            Ok("src__main.py____MyClass_7d39a68c.src")
        );
        assert_eq!(
            safe_filename("src/é ü.py::K").as_deref(),
            Ok("src__é__ü.py____K_91356aab.src")
        );
        let long = "a/".repeat(200);
        let name = safe_filename(&long).expect("name");
        assert_eq!(name.chars().count(), 193);
        assert!(name.starts_with("a__a__"));
        assert!(name.ends_with(".src"));
    }

    #[test]
    fn test_write_json_and_read_json() {
        let repo = temp_repo();
        let ws = SessionWorkspace::new(&repo, "abc123").expect("workspace");
        assert_eq!(
            ws.root,
            repo.join(".codewiki").join("sessions").join("abc123")
        );
        assert!(ws.root.join("sources").is_dir());
        let p = ws
            .write_json("x.json", &json!({"é": [1, 2.0, null], "b": {}}))
            .expect("write");
        assert_eq!(p, ws.root.join("x.json"));
        let written = std::fs::read_to_string(&p).expect("read");
        assert_eq!(
            written,
            "{\n  \"é\": [\n    1,\n    2.0,\n    null\n  ],\n  \"b\": {}\n}"
        );
        assert_eq!(
            ws.read_json("x.json").expect("read"),
            Some(json!({"é": [1, 2.0, null], "b": {}}))
        );
        assert_eq!(ws.read_json("missing.json").expect("no error"), None);
        std::fs::write(ws.root.join("bad.json"), "{").expect("write");
        let err = ws.read_json("bad.json").err().expect("JSONDecodeError");
        assert_eq!(err.class_name(), "JSONDecodeError");
        assert_eq!(
            err.to_string(),
            "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
        );
        let _ = crate::py::fs::rmtree(&repo, true);
    }

    #[test]
    fn test_write_component_source_header() {
        let repo = temp_repo();
        let ws = SessionWorkspace::new(&repo, "s1").expect("workspace");
        let p = ws
            .write_component_source("src/main.py::MyClass", "class MyClass:\n    pass", "python")
            .expect("write");
        assert_eq!(
            p,
            ws.root
                .join("sources")
                .join("src__main.py____MyClass_7d39a68c.src")
        );
        assert_eq!(
            std::fs::read_to_string(&p).expect("read"),
            "// Component: src/main.py::MyClass\n// Language: python\nclass MyClass:\n    pass"
        );
        let _ = crate::py::fs::rmtree(&repo, true);
    }

    #[test]
    fn test_cleanup_prunes_empty_parents() {
        let repo = temp_repo();
        let first = SessionWorkspace::new(&repo, "one").expect("workspace");
        let second = SessionWorkspace::new(&repo, "two").expect("workspace");
        first.write_json("a.json", &json!([1])).expect("write");
        first.cleanup();
        assert!(!first.root.exists());
        assert!(
            repo.join(".codewiki").join("sessions").is_dir(),
            "sessions/ stays"
        );
        second.cleanup();
        assert!(!repo.join(".codewiki").exists(), ".codewiki is gone");
        second.cleanup();

        let third = SessionWorkspace::new(&repo, "three").expect("workspace");
        std::fs::write(repo.join(".codewiki").join("keep.txt"), "x").expect("write");
        third.cleanup();
        assert!(
            repo.join(".codewiki").is_dir(),
            "a .codewiki with another file stays"
        );
        assert!(!repo.join(".codewiki").join("sessions").exists());
        let _ = crate::py::fs::rmtree(&repo, true);
    }
}
