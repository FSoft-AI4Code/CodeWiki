//! Page stem <-> file in either docs layout (source `codewiki/src/be/updater/pages.py`).
//!
//! Pages are addressed by stem (the module name). Where the file lives depends on the docs layout
//! recorded in `metadata.json` (see `doc_layout`): an existing page is found in either layout, a new one
//! is placed where the recorded layout expects it.

use std::collections::BTreeSet;

use indexmap::IndexMap;

use crate::docgen::doc_layout;
use crate::py;
use crate::py::exceptions::{AnyError, OsError};
use crate::py::text::Errors;

/// OVERVIEW_FILENAME without ".md".
pub const OVERVIEW_STEM: &str = "overview";

/// The existing page of `stem` in either layout (`find_doc` with search), else where the recorded layout
/// wants it (`target_doc_path`). Absolute when `docs_dir` is.
pub fn page_path(docs_dir: &str, stem: &str) -> String {
    let tree = doc_layout::load_module_tree(docs_dir);
    if let Some(found) = doc_layout::find_doc(docs_dir, stem, Some(&tree), true) {
        return found;
    }
    doc_layout::target_doc_path(
        docs_dir,
        stem,
        Some(doc_layout::read_layout(docs_dir)),
        Some(&tree),
    )
}

/// The page's path relative to the docs folder, with `/` (what agents give the editor).
pub fn page_rel(docs_dir: &str, stem: &str) -> String {
    py::path::relpath(&page_path(docs_dir, stem), Some(docs_dir)).replace(py::path::SEP, "/")
}

/// `os.path.isfile(page_path(..))`.
pub fn page_exists(docs_dir: &str, stem: &str) -> bool {
    is_file(&page_path(docs_dir, stem))
}

/// `os.path.isfile(path)`, relative paths taken from `py::env::getcwd()`.
fn is_file(path: &str) -> bool {
    py::env::absolute(&py::path::from_text(path)).is_file()
}

/// The page text (strict UTF-8, universal newlines). Ok(None) when the page cannot be opened (OSError).
/// Err: UnicodeDecodeError for a page that is not UTF-8.
pub fn read_page(docs_dir: &str, stem: &str) -> Result<Option<String>, AnyError> {
    let path = page_path(docs_dir, stem);
    match py::fs::read_text(&py::path::from_text(&path), Errors::Strict) {
        Ok(text) => Ok(Some(text)),
        Err(e) if py::exceptions::downcast::<OsError>(&e).is_some() => Ok(None),
        Err(e) => Err(e),
    }
}

/// The sorted stems of `list_doc_files(docs_dir, None)`.
pub fn list_pages(docs_dir: &str) -> Vec<String> {
    let mut stems: Vec<String> = doc_layout::list_doc_files(docs_dir, None)
        .into_keys()
        .collect();
    stems.sort();
    stems
}

/// stem -> sha1 hex of the file's bytes, in `list_doc_files` order; a file that cannot be read is left out.
pub fn page_hashes(docs_dir: &str) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    for (stem, rel) in doc_layout::list_doc_files(docs_dir, None) {
        let path = py::path::join(docs_dir, &[rel.as_str()]);
        if let Ok(data) = py::fs::read_bytes(&py::path::from_text(&path)) {
            out.insert(stem, py::hashlib::sha1_hex(&data));
        }
    }
    out
}

/// Deletes the page and any folder left empty; Ok(false) when there was no such file.
/// Err: the delete's OSError.
pub fn remove_page(docs_dir: &str, stem: &str) -> Result<bool, AnyError> {
    let path = page_path(docs_dir, stem);
    if !is_file(&path) {
        return Ok(false);
    }
    doc_layout::remove_doc(docs_dir, &path)?;
    Ok(true)
}

/// Pages created, removed, or with other bytes.
pub fn changed_pages(
    before: &IndexMap<String, String>,
    after: &IndexMap<String, String>,
) -> BTreeSet<String> {
    before
        .keys()
        .chain(after.keys())
        .filter(|s| before.get(*s) != after.get(*s))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(items: &[(&str, &str)]) -> IndexMap<String, String> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn test_changed_pages_created_removed_and_changed() {
        let before = map(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let after = map(&[("a", "1"), ("b", "9"), ("d", "4")]);
        let got: Vec<String> = changed_pages(&before, &after).into_iter().collect();
        assert_eq!(got, vec!["b".to_string(), "c".to_string(), "d".to_string()]);
    }
}
