//! Port of `codewiki/src/utils.py`.

use serde_json::Value;

use crate::py::env;
use crate::py::exceptions::{AnyError, OsError, OsErrorClass};
use crate::py::fs;
use crate::py::json::{self, DumpOptions};
use crate::py::patch::Patch;
use crate::py::path::from_text;
use crate::py::text::Errors;

/// The class `FileManager` (static methods).
pub struct FileManager;

impl FileManager {
    /// os.makedirs(path, exist_ok=True).
    pub fn ensure_directory(path: &str) -> Result<(), AnyError> {
        if path.is_empty() {
            // os.makedirs("") fails in Python; `fs::makedirs` would take "" as the current folder.
            return Err(OsError {
                class: OsErrorClass::FileNotFoundError,
                errno: Some(2),
                strerror: "No such file or directory".to_string(),
                filename: Some(String::new()),
                filename2: None,
            }
            .into());
        }
        fs::makedirs(&from_text(path), true)?;
        Ok(())
    }
    /// json.dump(data, f, indent=4, ensure_ascii=False).
    pub fn save_json(data: &Value, filepath: &str) -> Result<(), AnyError> {
        json::dump_to_file(
            &from_text(filepath),
            data,
            &DumpOptions::indent(4).unicode(),
        )
    }
    /// Ok(None) when the file does not exist; else json.load of the UTF-8 file.
    pub fn load_json(filepath: &str) -> Result<Option<Value>, AnyError> {
        // os.path.exists("") is False; `env::absolute("")` would be the current folder.
        if filepath.is_empty() || !env::absolute(&from_text(filepath)).exists() {
            return Ok(None);
        }
        Ok(Some(json::load_file(&from_text(filepath))?))
    }
    /// open(filepath, "w", encoding="utf-8").write(content).
    pub fn save_text(content: &str, filepath: &str) -> Result<(), AnyError> {
        fs::write_text(&from_text(filepath), content)
    }
    /// open(filepath, encoding="utf-8").read().
    pub fn load_text(filepath: &str) -> Result<String, AnyError> {
        fs::read_text(&from_text(filepath), Errors::Strict)
    }
}

/// The function type of the `save_json` seam.
pub type SaveJsonFn = std::sync::Arc<dyn Fn(&Value, &str) -> Result<(), AnyError> + Send + Sync>;
/// The function type of the `load_json` seam.
pub type LoadJsonFn = std::sync::Arc<dyn Fn(&str) -> Result<Option<Value>, AnyError> + Send + Sync>;

/// `monkeypatch.setattr(file_manager, "save_json", f)`.
pub static SAVE_JSON: Patch<SaveJsonFn> = Patch::new("codewiki.src.utils.file_manager.save_json");
/// `monkeypatch.setattr(file_manager, "load_json", f)`.
pub static LOAD_JSON: Patch<LoadJsonFn> = Patch::new("codewiki.src.utils.file_manager.load_json");

/// `file_manager.ensure_directory(path)`.
pub fn ensure_directory(path: &str) -> Result<(), AnyError> {
    FileManager::ensure_directory(path)
}
/// `file_manager.save_json(data, filepath)`.
pub fn save_json(data: &Value, filepath: &str) -> Result<(), AnyError> {
    match SAVE_JSON.get() {
        Some(fake) => fake(data, filepath),
        None => FileManager::save_json(data, filepath),
    }
}
/// `file_manager.load_json(filepath)`.
pub fn load_json(filepath: &str) -> Result<Option<Value>, AnyError> {
    match LOAD_JSON.get() {
        Some(fake) => fake(filepath),
        None => FileManager::load_json(filepath),
    }
}
/// `file_manager.save_text(content, filepath)`.
pub fn save_text(content: &str, filepath: &str) -> Result<(), AnyError> {
    FileManager::save_text(content, filepath)
}
/// `file_manager.load_text(filepath)`.
pub fn load_text(filepath: &str) -> Result<String, AnyError> {
    FileManager::load_text(filepath)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::path::{join, to_text};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// A fresh folder, removed when dropped.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(fs::mkdtemp("fm_test_").unwrap())
        }
        fn file(&self, name: &str) -> String {
            join(&to_text(&self.0), &[name])
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::rmtree(&self.0, true);
        }
    }

    #[test]
    fn test_save_json_writes_indent_4_unicode() {
        let dir = TempDir::new();
        let file = dir.file("data.json");
        let data =
            json!({"name": "café ☃", "items": [1, 2.5, null, true], "empty": {}, "list": []});
        save_json(&data, &file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text,
            "{\n    \"name\": \"café ☃\",\n    \"items\": [\n        1,\n        2.5,\n        null,\n        true\n    ],\n    \"empty\": {},\n    \"list\": []\n}"
        );
        // "w" empties the file first
        save_json(&json!([]), &file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");
    }

    #[test]
    fn test_load_json_missing_file_is_none() {
        let dir = TempDir::new();
        assert!(load_json(&dir.file("missing.json")).unwrap().is_none());
        assert!(FileManager::load_json("").unwrap().is_none());
        // a folder exists: Python's open() fails on it
        let err = FileManager::load_json(&to_text(&dir.0)).unwrap_err();
        assert_eq!(err.class_name(), "IsADirectoryError");
        // ensure_directory("") is os.makedirs("")
        let err = ensure_directory("").unwrap_err();
        assert_eq!(err.class_name(), "FileNotFoundError");
        assert_eq!(err.to_string(), "[Errno 2] No such file or directory: ''");
    }

    #[test]
    fn test_load_json_reads_any_json_value() {
        let dir = TempDir::new();
        let file = dir.file("v.json");
        for value in [
            json!({"b": 1, "a": [true]}),
            json!([1, "x"]),
            json!("text"),
            json!(3),
            json!(null),
        ] {
            save_json(&value, &file).unwrap();
            assert_eq!(load_json(&file).unwrap(), Some(value));
        }
        save_text("{not json", &file).unwrap();
        let err = load_json(&file).unwrap_err();
        assert_eq!(err.class_name(), "JSONDecodeError");
        assert_eq!(
            err.to_string(),
            "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
        );
        // key order of the file is kept
        save_text("{\"z\": 1, \"a\": 2}", &file).unwrap();
        let loaded = load_json(&file).unwrap().unwrap();
        let keys: Vec<&String> = loaded.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["z", "a"]);
    }

    #[test]
    fn test_save_text_and_load_text_round_trip() {
        let dir = TempDir::new();
        let nested = dir.file("a/b/c");
        ensure_directory(&nested).unwrap();
        ensure_directory(&nested).unwrap();
        assert!(std::path::Path::new(&nested).is_dir());
        let file = join(&nested, &["page.md"]);
        save_text("# Title\nline ☃\n", &file).unwrap();
        assert_eq!(load_text(&file).unwrap(), "# Title\nline ☃\n");
        // universal newlines on read
        std::fs::write(&file, b"a\r\nb\rc").unwrap();
        assert_eq!(load_text(&file).unwrap(), "a\nb\nc");
        // strict UTF-8
        std::fs::write(&file, b"bad \xff byte").unwrap();
        assert_eq!(
            load_text(&file).unwrap_err().class_name(),
            "UnicodeDecodeError"
        );
        assert_eq!(
            load_text(&dir.file("missing.md")).unwrap_err().class_name(),
            "FileNotFoundError"
        );
    }

    #[test]
    fn test_module_functions_use_the_patch() {
        let dir = TempDir::new();
        let file = dir.file("patched.json");
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let seen_in_fake = Arc::clone(&seen);
            let fake: SaveJsonFn = Arc::new(move |data: &Value, path: &str| {
                seen_in_fake.lock().unwrap().push(path.to_string());
                FileManager::save_json(data, path)
            });
            let _save = SAVE_JSON.set(fake);
            let fake_load: LoadJsonFn = Arc::new(|_path: &str| Ok(Some(json!({"fake": true}))));
            let _load = LOAD_JSON.set(fake_load);

            save_json(&json!({"x": 1}), &file).unwrap();
            assert_eq!(*seen.lock().unwrap(), vec![file.clone()]);
            assert_eq!(load_json(&file).unwrap(), Some(json!({"fake": true})));
        }
        // the guards are gone: the real functions again
        assert_eq!(load_json(&file).unwrap(), Some(json!({"x": 1})));
        save_json(&json!({"y": 2}), &file).unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(load_json(&file).unwrap(), Some(json!({"y": 2})));
    }
}
