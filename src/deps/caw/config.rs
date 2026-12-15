//! `caw/config.py`, the used part: where caw keeps its state and the user's config.json.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::deps::caw::CawError;
use crate::py::exceptions::{downcast, OsError};
use crate::py::logging::{Logger, WARNING};
use crate::py::text::Errors;

static LOGGER: Logger = Logger::new("caw.config");

/// `$CAW_HOME` when it is set and not empty (with `~` expanded), else `<home>/.caw`.
pub fn caw_home() -> PathBuf {
    match crate::py::env::var("CAW_HOME").filter(|v| !v.is_empty()) {
        // `Path(override).expanduser()`: pathlib's own form of the text (doubled and final `/` dropped).
        Some(value) => {
            crate::py::path::from_text(&crate::py::path::pure(&crate::py::path::expanduser(&value)))
        }
        None => crate::py::path::home().join(".caw"),
    }
}

/// `caw_home()/config.json`.
pub fn config_path() -> PathBuf {
    caw_home().join("config.json")
}

/// "claude", "cc", "claudep" -> "claude_code"; any other name is itself.
pub fn canonical_provider(name: &str) -> String {
    match name {
        "claude" | "cc" | "claudep" => "claude_code".to_string(),
        other => other.to_string(),
    }
}

/// `_load_user_config`: the JSON object of config.json; `{}` when missing, malformed (one warning under
/// `caw.config`), unreadable or no object. Err: a file that is not UTF-8.
pub fn load_user_config() -> Result<Map<String, Value>, CawError> {
    let path = config_path();
    if !path_exists(&path)? {
        return Ok(Map::new());
    }
    let warn = |error: &dyn crate::py::exceptions::PyException| {
        let message = format!(
            "Ignoring malformed config at {}",
            crate::py::path::to_text(&path)
        );
        LOGGER.log_exc(WARNING, &message, error);
    };
    let text = match crate::py::fs::read_text(&path, Errors::Strict) {
        Ok(text) => text,
        // `except (OSError, json.JSONDecodeError)`: the UnicodeDecodeError of a file that is not UTF-8 is
        // not caught there and leaves the call.
        Err(error) => match downcast::<OsError>(&error) {
            Some(os_error) => {
                warn(os_error);
                return Ok(Map::new());
            }
            None => return Err(CawError::Other(error)),
        },
    };
    match crate::py::json::loads(&text) {
        Ok(Value::Object(data)) => Ok(data),
        Ok(_) => Ok(Map::new()),
        Err(error) => {
            warn(&error);
            Ok(Map::new())
        }
    }
}

/// `Path.exists()`: false for a path that is not there (also when a part of it is no folder, or a link
/// loops); any other error of the `stat` call is raised, as Python 3.12 does.
fn path_exists(path: &Path) -> Result<bool, CawError> {
    let absolute = crate::py::env::absolute(path);
    match std::fs::metadata(&absolute) {
        Ok(_) => Ok(true),
        Err(error) => {
            // ENOENT, ENOTDIR, EBADF, ELOOP: `pathlib._ignore_error`.
            let ignored = error.kind() == std::io::ErrorKind::NotFound
                || matches!(
                    error.raw_os_error(),
                    Some(2) | Some(20) | Some(9) | Some(40)
                );
            if ignored {
                Ok(false)
            } else {
                Err(OsError::from_io(&error, Some(path)).into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_caw_home_and_config_path() {
        let _env = crate::py::env::isolate();
        crate::py::env::set("HOME", "/home/someone");
        crate::py::env::set("CAW_HOME", "");
        assert_eq!(caw_home(), PathBuf::from("/home/someone/.caw"));
        crate::py::env::remove("CAW_HOME");
        assert_eq!(
            config_path(),
            PathBuf::from("/home/someone/.caw/config.json")
        );
        crate::py::env::set("CAW_HOME", "~/state//caw/");
        assert_eq!(caw_home(), PathBuf::from("/home/someone/state/caw"));
    }

    #[test]
    fn test_canonical_provider() {
        assert_eq!(canonical_provider("claude"), "claude_code");
        assert_eq!(canonical_provider("cc"), "claude_code");
        assert_eq!(canonical_provider("claudep"), "claude_code");
        assert_eq!(canonical_provider("codex"), "codex");
        assert_eq!(canonical_provider("Claude"), "Claude");
    }

    #[test]
    fn test_missing_config_and_no_object() {
        let _env = crate::py::env::isolate();
        let dir = crate::py::fs::mkdtemp("caw_config_test_").expect("a temp folder");
        crate::py::env::set("CAW_HOME", &crate::py::path::to_text(&dir));
        assert_eq!(load_user_config().unwrap(), Map::new());
        crate::py::fs::write_text(&dir.join("config.json"), "[1, 2]").unwrap();
        assert_eq!(load_user_config().unwrap(), Map::new());
        crate::py::fs::write_text(&dir.join("config.json"), "{\"pricing\": {}}").unwrap();
        assert!(load_user_config().unwrap().contains_key("pricing"));
        crate::py::fs::rmtree(&dir, true).ok();
    }
}
