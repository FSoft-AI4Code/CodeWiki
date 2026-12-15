//! Port of `codewiki/src/be/generation_metadata.py`: the generation context must describe artifacts
//! produced by the current run.

use std::io::Write;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::docgen::config::{Config, MODULE_TREE_FILENAME};
use crate::docgen::doc_layout::{config_layout, list_doc_files};
use crate::py::exceptions::{OsErrorClass, Raised};
use crate::py::json::DumpOptions;
use crate::py::patch::Patch;

/// Remembers the pages of a docs folder before a run (sha256 per page, None for a page that cannot be
/// read, and whether module_tree.json was there), so that a failed run cannot relabel docs it did not
/// touch.
#[derive(Debug, Clone)]
pub struct GenerationArtifacts {
    docs_dir: PathBuf,
    pages: IndexMap<String, Option<[u8; 32]>>,
    had_tree: bool,
}

impl GenerationArtifacts {
    /// `GenerationArtifacts(docs_dir)`. Never fails.
    pub fn new(docs_dir: &Path) -> GenerationArtifacts {
        let docs_dir = docs_dir.to_path_buf();
        let pages = hash_pages(&docs_dir);
        let had_tree = tree_exists(&docs_dir);
        GenerationArtifacts {
            docs_dir,
            pages,
            had_tree,
        }
    }

    /// True when this run made something: a module_tree.json in a folder that had no page and no tree,
    /// or a page (readable now) that is new or whose hash changed.
    pub fn produced_artifacts(&self) -> bool {
        if self.pages.is_empty() && !self.had_tree && tree_exists(&self.docs_dir) {
            return true;
        }
        hash_pages(&self.docs_dir)
            .iter()
            .any(|(rel, digest)| match digest {
                None => false,
                Some(now) => match self.pages.get(rel) {
                    None => true,
                    Some(Some(before)) => before != now,
                    Some(None) => false,
                },
            })
    }

    /// When `produced_artifacts()`: `generation_info` (a new `{}` when missing or no object) gets
    /// `language` and `layout` where the KEY is missing; a recorded `null` stays.
    pub fn add_generation_info(&self, metadata: &mut Map<String, Value>, config: &Config) {
        if !self.produced_artifacts() {
            return;
        }
        let mut info = match metadata.get("generation_info") {
            Some(Value::Object(info)) => info.clone(),
            _ => Map::new(),
        };
        if !info.contains_key("language") {
            let language = config.language().map(Value::String).unwrap_or(Value::Null);
            info.insert("language".to_string(), language);
        }
        if !info.contains_key("layout") {
            info.insert(
                "layout".to_string(),
                Value::String(config_layout(config).to_string()),
            );
        }
        metadata.insert("generation_info".to_string(), Value::Object(info));
    }
}

/// `(docs_dir / MODULE_TREE_FILENAME).exists()`
fn tree_exists(docs_dir: &Path) -> bool {
    crate::py::env::absolute(&docs_dir.join(MODULE_TREE_FILENAME)).exists()
}

/// `_pages`: page -> sha256 of its bytes, None for a page that cannot be read.
fn hash_pages(docs_dir: &Path) -> IndexMap<String, Option<[u8; 32]>> {
    let mut pages = IndexMap::new();
    let listed = list_doc_files(&crate::py::path::to_text(docs_dir), None);
    for rel in listed.into_values() {
        let page = docs_dir.join(crate::py::path::from_text(&rel));
        // An unreadable page is not evidence of a write by this run.
        let digest = crate::py::fs::read_bytes(&page)
            .ok()
            .map(|bytes| crate::py::hashlib::sha256_digest(&bytes));
        pages.insert(rel, digest);
    }
    pages
}

/// Replace metadata atomically, retaining the previous file on write failure: json.dump(metadata,
/// indent=2, ensure_ascii=False) into a temp file `.metadata-XXXXXXXX` in the folder of `path`, then
/// `os.replace` onto `path`. The temp file is removed on every way out.
pub fn save_metadata(path: &Path, metadata: &Map<String, Value>) -> Result<(), Raised> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        Some(_) => PathBuf::from("."),
        None => path.to_path_buf(),
    };
    crate::py::fs::makedirs(&parent, true)?;
    let (stream, temporary) = crate::py::fs::named_temporary_file(Some(&parent), ".metadata-", "")?;
    let written = write_and_replace(stream, &temporary, path, metadata);
    // finally: temporary.unlink(missing_ok=True)
    match crate::py::fs::remove(&temporary) {
        Ok(()) => written,
        Err(e) if e.class == OsErrorClass::FileNotFoundError => written,
        Err(e) => Err(e.into()),
    }
}

/// The body of `save_metadata`'s `try`: the dump into the open temp file, then `os.replace`.
fn write_and_replace(
    stream: std::fs::File,
    temporary: &Path,
    path: &Path,
    metadata: &Map<String, Value>,
) -> Result<(), Raised> {
    let options = DumpOptions::indent(2).unicode();
    let value = Value::Object(metadata.clone());
    match JSON_DUMP.get() {
        Some(fake) => {
            let mut writer = std::io::BufWriter::new(stream);
            let dumped = fake(&value, &mut writer, &options);
            // `with` closes the stream whatever the dump did: what was written is in the file.
            let flushed = writer.flush();
            drop(writer);
            dumped?;
            flushed.map_err(|e| crate::py::exceptions::OsError::from_io(&e, Some(temporary)))?;
        }
        None => {
            drop(stream);
            crate::py::json::dump_to_file(temporary, &value, &options)?;
        }
    }
    crate::py::fs::replace(temporary, path)?;
    Ok(())
}

/// `monkeypatch.setattr(generation_metadata.json, "dump", fake)`: the fake gets the value, the open temp
/// file and the options of the call (indent 2, ensure_ascii off).
pub type JsonDumpFn = std::sync::Arc<
    dyn Fn(&Value, &mut dyn std::io::Write, &crate::py::json::DumpOptions) -> Result<(), Raised>
        + Send
        + Sync,
>;
pub static JSON_DUMP: Patch<JsonDumpFn> =
    Patch::new("codewiki.src.be.generation_metadata.json.dump");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::OsError;

    /// A fresh folder of the system's temp dir, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(crate::py::fs::mkdtemp("codewiki-metadata-test-").expect("a temp folder"))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.0, true);
        }
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names = crate::py::fs::listdir(dir).expect("the folder lists");
        names.sort();
        names
    }

    #[test]
    fn test_save_metadata_writes_indent_2_unicode() {
        let dir = TempDir::new();
        let path = dir.0.join("metadata.json");
        let mut metadata = Map::new();
        metadata.insert(
            "language".to_string(),
            Value::String("Español ☃".to_string()),
        );
        metadata.insert("usage".to_string(), serde_json::json!({"incomplete": true}));
        save_metadata(&path, &metadata).expect("the write works");
        let text = std::fs::read_to_string(&path).expect("the file is there");
        assert_eq!(
            text,
            "{\n  \"language\": \"Español ☃\",\n  \"usage\": {\n    \"incomplete\": true\n  }\n}"
        );
        assert_eq!(listing(&dir.0), vec!["metadata.json".to_string()]);
    }

    #[test]
    fn test_save_metadata_failed_dump_keeps_previous_file() {
        let dir = TempDir::new();
        let path = dir.0.join("metadata.json");
        std::fs::write(&path, b"{\"old\": 1}").expect("the old file is written");
        let fake: JsonDumpFn = std::sync::Arc::new(|_value, stream, options| {
            assert_eq!(options, &DumpOptions::indent(2).unicode());
            stream
                .write_all(b"{\"partial\":")
                .expect("the partial text is written");
            Err(OsError::with_message(OsErrorClass::OSError, "disk full").into())
        });
        let _patch = JSON_DUMP.set(fake);
        let mut metadata = Map::new();
        metadata.insert("new".to_string(), Value::from(2));
        let err = save_metadata(&path, &metadata).expect_err("the dump fails");
        assert_eq!(err.to_string(), "disk full");
        assert_eq!(err.class_name(), "OSError");
        assert_eq!(
            std::fs::read(&path).expect("the old file stays"),
            b"{\"old\": 1}"
        );
        assert_eq!(listing(&dir.0), vec!["metadata.json".to_string()]);
    }
}
