//! Which pages, component ids and bare names each page mentions.
//! Port of `codewiki/src/be/updater/reference_index.py`.
//!
//! Built by parsing the markdown after each write. `inverse` answers "who refers to x" for pages,
//! component ids and bare component names.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::doc_layout::list_doc_files;
use crate::docgen::updater::tree;
use crate::py;
use crate::py::exceptions::{downcast, AnyError, BuiltinError, OsError};
use crate::py::json::DumpOptions;
use crate::py::re::{self, Pattern};
use crate::py::text::Errors;

pub const INDEX_FILENAME: &str = "reference_index.json";
pub const MIN_BARE_NAME_LEN: usize = 5;

/// page stem -> {"links", "ids", "names"}, each list sorted.
pub type ReferenceIndex = IndexMap<String, IndexMap<String, Vec<String>>>;

static LINK_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"\[[^\]]*\]\(\s*<?([^)\s>#]+\.md)(?:#[^)]*)?>?\s*\)",
        re::NONE,
    )
});
static BARE_MD_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"(?<![\w/])([A-Za-z0-9_\-]+)\.md\b", re::NONE));
static ID_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"[\w./\-]+::[\w.$<>-]+", re::NONE));
static CODE_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"`([^`\n]{2,120})`", re::NONE));
static WORD_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"[A-Za-z_][\w]*", re::NONE));

const KINDS: [&str; 3] = ["links", "ids", "names"];

/// `<docs_dir>/temp/reference_index.json`.
pub fn index_path(docs_dir: &str) -> String {
    py::path::join(docs_dir, &["temp", INDEX_FILENAME])
}

/// The three lists of one page text, keys in the order links, ids, names.
pub fn extract_references(
    text: &str,
    known_ids: &BTreeSet<String>,
    known_names: &IndexMap<String, BTreeSet<String>>,
    known_pages: &BTreeSet<String>,
) -> IndexMap<String, Vec<String>> {
    let mut links: BTreeSet<String> = BTreeSet::new();
    for m in LINK_RE.finditer(text) {
        if let Some(target) = m.group(1) {
            links.insert(py::path::splitext(&py::path::basename(target)).0);
        }
    }
    for m in BARE_MD_RE.finditer(text) {
        if let Some(stem) = m.group(1) {
            if known_pages.contains(stem) {
                links.insert(stem.to_string());
            }
        }
    }
    let ids: BTreeSet<String> = ID_RE
        .finditer(text)
        .iter()
        .map(|m| m.as_str())
        .filter(|id| known_ids.contains(*id))
        .map(str::to_string)
        .collect();
    let mut names: BTreeSet<String> = BTreeSet::new();
    for m in CODE_RE.finditer(text) {
        let Some(span) = m.group(1) else { continue };
        for w in WORD_RE.finditer(span) {
            if known_names.contains_key(w.as_str()) {
                names.insert(w.as_str().to_string());
            }
        }
    }
    let mut refs = IndexMap::new();
    refs.insert("links".to_string(), links.into_iter().collect());
    refs.insert("ids".to_string(), ids.into_iter().collect());
    refs.insert("names".to_string(), names.into_iter().collect());
    refs
}

/// The index of every page of the folder, pages in sorted order. A page that cannot be opened is left
/// out (OSError); a page that is not UTF-8 is an error (UnicodeDecodeError).
pub fn build_reference_index(
    docs_dir: &str,
    graph: &IndexMap<String, Node>,
    tree: Option<&Map<String, Value>>,
) -> Result<ReferenceIndex, AnyError> {
    let known_ids: BTreeSet<String> = graph.keys().cloned().collect();
    let mut known_names: IndexMap<String, BTreeSet<String>> = IndexMap::new();
    for (cid, node) in graph {
        let name = &node.name;
        if !name.is_empty() && py::text::char_len(name) >= 3 {
            known_names
                .entry(name.clone())
                .or_default()
                .insert(cid.clone());
        }
    }
    let pages = list_doc_files(docs_dir, tree);
    let mut known_pages: BTreeSet<String> = pages.keys().cloned().collect();
    if let Some(tree) = tree {
        for (path, _) in tree::iter_nodes(tree, &[]) {
            if let Some(last) = path.last() {
                known_pages.insert(last.clone());
            }
        }
    }
    let mut sorted_pages: Vec<(&String, &String)> = pages.iter().collect();
    sorted_pages.sort();
    let mut index = ReferenceIndex::new();
    for (stem, rel) in sorted_pages {
        let file = py::path::from_text(&py::path::join(docs_dir, &[rel.as_str()]));
        let text = match py::fs::read_text(&file, Errors::Strict) {
            Ok(text) => text,
            Err(e) if downcast::<OsError>(&e).is_some() => continue,
            Err(e) => return Err(e),
        };
        index.insert(
            stem.clone(),
            extract_references(&text, &known_ids, &known_names, &known_pages),
        );
    }
    Ok(index)
}

fn index_value(index: &ReferenceIndex) -> Value {
    let pages: Map<String, Value> = index
        .iter()
        .map(|(page, refs)| {
            let refs: Map<String, Value> = refs
                .iter()
                .map(|(kind, items)| {
                    (
                        kind.clone(),
                        Value::Array(items.iter().map(|s| Value::String(s.clone())).collect()),
                    )
                })
                .collect();
            (page.clone(), Value::Object(refs))
        })
        .collect();
    Value::Object(pages)
}

/// Writes the index (indent 2, ensure_ascii off, sort_keys) and returns its path.
pub fn save_reference_index(index: &ReferenceIndex, docs_dir: &str) -> Result<String, AnyError> {
    let path = index_path(docs_dir);
    py::fs::makedirs(&py::path::from_text(&py::path::dirname(&path)), true)?;
    py::json::dump_to_file(
        &py::path::from_text(&path),
        &index_value(index),
        &DumpOptions::indent(2).unicode().sorted(),
    )?;
    Ok(path)
}

/// The value of a saved index read back; `Err(what)` for a value of another shape.
fn index_from_value(value: &Value) -> Result<ReferenceIndex, String> {
    let Value::Object(pages) = value else {
        return Err("the top level is not an object".to_string());
    };
    let mut index = ReferenceIndex::new();
    for (page, refs) in pages {
        let Value::Object(refs) = refs else {
            return Err(format!(
                "the entry of page {} is not an object",
                py::fmt::repr_str(page)
            ));
        };
        let mut kinds = IndexMap::new();
        for (kind, items) in refs {
            let texts: Option<Vec<String>> = match items {
                Value::Array(items) => items
                    .iter()
                    .map(|i| i.as_str().map(str::to_string))
                    .collect(),
                _ => None,
            };
            let Some(texts) = texts else {
                return Err(format!(
                    "{} of page {} is not a list of strings",
                    py::fmt::repr_str(kind),
                    py::fmt::repr_str(page)
                ));
            };
            kinds.insert(kind.clone(), texts);
        }
        index.insert(page.clone(), kinds);
    }
    Ok(index)
}

/// Ok(None) when the file does not exist.
pub fn load_reference_index(docs_dir: &str) -> Result<Option<ReferenceIndex>, AnyError> {
    let path = index_path(docs_dir);
    let file = py::path::from_text(&path);
    if std::fs::metadata(py::env::absolute(&file)).is_err() {
        return Ok(None);
    }
    let value = py::json::load_file(&file)?;
    match index_from_value(&value) {
        Ok(index) => Ok(Some(index)),
        Err(what) => {
            Err(BuiltinError::ValueError(format!("invalid reference index {path}: {what}")).into())
        }
    }
}

/// Every referenced page stem / id / name -> the pages that mention it (map in first-seen order).
pub fn inverse(index: &ReferenceIndex) -> IndexMap<String, BTreeSet<String>> {
    let mut inv: IndexMap<String, BTreeSet<String>> = IndexMap::new();
    for (page, refs) in index {
        for kind in KINDS {
            for x in refs.get(kind).into_iter().flatten() {
                inv.entry(x.clone()).or_default().insert(page.clone());
            }
        }
    }
    inv
}

/// Bare names of `ids` that identify exactly one component of the graph and are long enough.
///
/// A mention like `update` could be any of several functions, so it is ignored; `update_all_packages`
/// names one thing and counts.
pub fn unique_names_of(graph: &IndexMap<String, Node>, ids: &BTreeSet<String>) -> BTreeSet<String> {
    let mut counts: IndexMap<&str, usize> = IndexMap::new();
    for node in graph.values() {
        if !node.name.is_empty() {
            *counts.entry(node.name.as_str()).or_default() += 1;
        }
    }
    ids.iter()
        .filter_map(|c| graph.get(c))
        .map(|node| &node.name)
        .filter(|name| {
            !name.is_empty()
                && py::text::char_len(name) >= MIN_BARE_NAME_LEN
                && counts.get(name.as_str()).copied().unwrap_or(0) == 1
        })
        .cloned()
        .collect()
}

/// Names of `ids` that are in the graph and have 3 code points or more.
pub fn names_of(graph: &IndexMap<String, Node>, ids: &BTreeSet<String>) -> BTreeSet<String> {
    ids.iter()
        .filter_map(|c| graph.get(c))
        .map(|node| &node.name)
        .filter(|name| !name.is_empty() && py::text::char_len(name) >= 3)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: &str = "src/auth/token.py::refresh";

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn known_names() -> IndexMap<String, BTreeSet<String>> {
        let mut names = IndexMap::new();
        names.insert("refresh".to_string(), set(&[REFRESH]));
        names.insert("login".to_string(), set(&["src/auth/login.py::login"]));
        names.insert("User".to_string(), set(&["src/db/models.py::User"]));
        names
    }

    fn refs(links: &[&str], ids: &[&str], names: &[&str]) -> IndexMap<String, Vec<String>> {
        let mut r = IndexMap::new();
        r.insert("links".to_string(), strings(links));
        r.insert("ids".to_string(), strings(ids));
        r.insert("names".to_string(), strings(names));
        r
    }

    #[test]
    fn test_extract_references_links_ids_names() {
        let ids = set(&[REFRESH, "src/auth/login.py::login"]);
        let pages = set(&["auth", "api", "core", "storage", "pipeline", "overview"]);
        let names = known_names();
        let api =
            "# api\n\nRoutes call `refresh` from [auth](auth.md) (`src/auth/token.py::refresh`).\n";
        let got = extract_references(api, &ids, &names, &pages);
        assert_eq!(got, refs(&["auth"], &[REFRESH], &["refresh"]));
        assert_eq!(got.keys().collect::<Vec<_>>(), ["links", "ids", "names"]);
        let overview =
            "# overview\n\n- [core](core.md)\n- [storage](storage.md)\n- [pipeline](pipeline.md)\n";
        assert_eq!(
            extract_references(overview, &ids, &names, &pages),
            refs(&["core", "pipeline", "storage"], &[], &[])
        );
        // Links keep the stem of any target; a bare `x.md` counts only for a known page and not after `/`.
        let text = "See [deep](<sub/dir/Other.md#part>) and api.md, unknown.md, docs/core.md, `User.save()`.";
        assert_eq!(
            extract_references(text, &ids, &names, &pages),
            refs(&["Other", "api"], &[], &["User"])
        );
        // A space inside `<..>` is no link. An id that is not known is no reference. A code span runs from
        // one backtick to the next, so after a one-character span the next span is the text between.
        let text = "See [deep](< sub/dir/Other.md#part >) and `x` src/other.py::nope and `login`";
        assert_eq!(
            extract_references(text, &ids, &names, &pages),
            refs(&[], &[], &[])
        );
    }

    #[test]
    fn test_inverse_maps_each_reference_to_its_pages() {
        let mut index = ReferenceIndex::new();
        index.insert("api".to_string(), refs(&["auth"], &[REFRESH], &["refresh"]));
        index.insert("core".to_string(), refs(&["api", "auth"], &[], &[]));
        let mut partial = IndexMap::new();
        partial.insert("names".to_string(), strings(&["User"]));
        index.insert("storage".to_string(), partial);
        index.insert("pipeline".to_string(), refs(&["auth"], &[], &["refresh"]));
        let inv = inverse(&index);
        assert_eq!(
            inv.keys().collect::<Vec<_>>(),
            ["auth", REFRESH, "refresh", "api", "User"]
        );
        assert_eq!(inv["auth"], set(&["api", "core", "pipeline"]));
        assert_eq!(inv[REFRESH], set(&["api"]));
        assert_eq!(inv["refresh"], set(&["api", "pipeline"]));
        assert_eq!(inv["User"], set(&["storage"]));
    }

    #[test]
    fn test_save_and_load_reference_index_round_trip() {
        let dir = py::fs::mkdtemp("reference_index_test_").expect("mkdtemp");
        let docs = py::path::to_text(&dir);
        assert_eq!(load_reference_index(&docs).expect("load"), None);
        let mut index = ReferenceIndex::new();
        index.insert("storage".to_string(), refs(&[], &[], &["Usér"]));
        index.insert("api".to_string(), refs(&["auth"], &[REFRESH], &["refresh"]));
        let path = save_reference_index(&index, &docs).expect("save");
        assert_eq!(path, index_path(&docs));
        assert!(path.ends_with("/temp/reference_index.json"));
        let text = std::fs::read_to_string(py::path::from_text(&path)).expect("read");
        assert!(text.starts_with(
            "{\n  \"api\": {\n    \"ids\": [\n      \"src/auth/token.py::refresh\"\n    ],"
        ));
        assert!(text.contains("\"Usér\""));
        let loaded = load_reference_index(&docs)
            .expect("load")
            .expect("an index");
        // json.dump(sort_keys=True) writes the pages and kinds sorted; the content is the same.
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded["api"]["ids"], strings(&[REFRESH]));
        assert_eq!(loaded["storage"]["names"], strings(&["Usér"]));
        let mut expected: Vec<(&String, Vec<(&String, &Vec<String>)>)> =
            index.iter().map(|(p, r)| (p, r.iter().collect())).collect();
        for (_, r) in expected.iter_mut() {
            r.sort();
        }
        expected.sort();
        let got: Vec<(&String, Vec<(&String, &Vec<String>)>)> = loaded
            .iter()
            .map(|(p, r)| (p, r.iter().collect()))
            .collect();
        assert_eq!(got, expected);
        std::fs::write(py::path::from_text(&path), "[1]").expect("write");
        let err = load_reference_index(&docs).expect_err("a bad shape");
        assert_eq!(err.class_name(), "ValueError");
        assert_eq!(
            err.to_string(),
            format!("invalid reference index {path}: the top level is not an object")
        );
        let _ = py::fs::rmtree(&dir, true);
    }
}
