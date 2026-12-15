//! Port of `codewiki/src/be/doc_layout.py`: where each module's page lives in the docs folder.
//!
//! Two layouts: `hierarchical` (pages mirror the module tree: `auth.md`, `auth/login.md`) and `flat`
//! (every page is `{module_name}.md` in the docs root). Lookups try the nested place, then the root,
//! so docs written in either layout still resolve. Paths are text (`py::path`), as Python's `str` paths.

use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::docgen::config::{self, Config};
use crate::py::env::absolute;
use crate::py::exceptions::AnyError;
use crate::py::logging::Logger;
use crate::py::path::{self, from_text, posix, to_text};
use crate::py::re::{self, Pattern};
use crate::py::text::{self, Errors};
use crate::py::{fs, json, urlparse};

/// `OVERVIEW_FILENAME[:-3]`.
pub const OVERVIEW_STEM: &str = "overview";
pub const METADATA_FILENAME: &str = "metadata.json";
/// Working files (dependency graphs, reference index) live in `docs/temp`.
pub const TEMP_DIR: &str = "temp";
/// `(LAYOUT_HIERARCHICAL, LAYOUT_FLAT)`.
pub const LAYOUTS: [&str; 2] = [config::LAYOUT_HIERARCHICAL, config::LAYOUT_FLAT];

/// `logging.getLogger(__name__)` of doc_layout.py.
static LOGGER: Logger = Logger::new("codewiki.src.be.doc_layout");

/// `[text](target.md#anchor "title")`: a target without scheme, spaces or '#'.
static LINK_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r#"(\[[^\]\n]*\]\(\s*<?)([^)\s<>#]+\.md)((?:#[^)\s>]*)?>?(?:\s+"[^"]*")?\s*\))"#,
        re::NONE,
    )
});
/// The start of a fenced code block.
static FENCE_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"^\s*(```|~~~)", re::NONE));

/// True when the text path names an existing regular file (`os.path.isfile`).
fn is_file(p: &str) -> bool {
    absolute(&from_text(p)).is_file()
}

/// The tree given, or the one of the folder when None.
fn tree_or_load<'a>(
    docs_dir: &str,
    module_tree: Option<&'a Map<String, Value>>,
    slot: &'a mut Option<Map<String, Value>>,
) -> &'a Map<String, Value> {
    match module_tree {
        Some(tree) => tree,
        None => slot.insert(load_module_tree(docs_dir)),
    }
}

/// Flat only for `Some("flat")`, else hierarchical.
pub fn normalize_layout(layout: Option<&str>) -> &'static str {
    if layout == Some(config::LAYOUT_FLAT) {
        config::LAYOUT_FLAT
    } else {
        config::LAYOUT_HIERARCHICAL
    }
}

/// `normalize_layout(Some(&config.layout))`.
pub fn config_layout(config: &Config) -> &'static str {
    normalize_layout(Some(&config.layout))
}

/// Page of the module at `module_path` (the module itself included); `[]` is `overview.md`.
pub fn module_doc_relpath(module_path: &[String], layout: Option<&str>) -> String {
    let Some((last, parents)) = module_path.split_last() else {
        return config::OVERVIEW_FILENAME.to_string();
    };
    let page = format!("{last}.md");
    if normalize_layout(layout) == config::LAYOUT_FLAT {
        return page;
    }
    match parents.split_first() {
        None => posix::join(&page, &[]),
        Some((first, rest)) => {
            let mut parts: Vec<&str> = rest.iter().map(String::as_str).collect();
            parts.push(&page);
            posix::join(first, &parts)
        }
    }
}

/// The file the agent of `module_name` writes: `{module_name}.md` when `module_path` is None or empty.
pub fn module_doc_file(
    module_name: &str,
    module_path: Option<&[String]>,
    layout: Option<&str>,
) -> String {
    match module_path {
        Some(p) if !p.is_empty() => module_doc_relpath(p, layout),
        _ => format!("{module_name}.md"),
    }
}

/// The path (names from the top) of every module, in the source's order (a stack).
pub fn iter_tree_paths(module_tree: Option<&Map<String, Value>>) -> Vec<Vec<String>> {
    let empty = Map::new();
    let mut stack: Vec<(Vec<String>, &Map<String, Value>)> =
        vec![(Vec::new(), module_tree.unwrap_or(&empty))];
    let mut out = Vec::new();
    while let Some((prefix, level)) = stack.pop() {
        for (name, info) in level {
            let mut path = prefix.clone();
            path.push(name.clone());
            if let Some(children) = info
                .as_object()
                .and_then(|i| i.get("children"))
                .and_then(Value::as_object)
            {
                stack.push((path.clone(), children));
            }
            out.push(path);
        }
    }
    out
}

/// `{"overview": "overview.md"}` plus module name -> relative page path; the first path wins for a name.
pub fn doc_relpaths(
    module_tree: Option<&Map<String, Value>>,
    layout: Option<&str>,
) -> IndexMap<String, String> {
    let mut paths = IndexMap::new();
    paths.insert(
        OVERVIEW_STEM.to_string(),
        config::OVERVIEW_FILENAME.to_string(),
    );
    for path in iter_tree_paths(module_tree) {
        if let Some(name) = path.last() {
            if !paths.contains_key(name) {
                let rel = module_doc_relpath(&path, layout);
                paths.insert(name.clone(), rel);
            }
        }
    }
    paths
}

/// `_load_json`: the JSON value of the file, or None for any OSError or ValueError.
pub(crate) fn load_json_or_none(p: &str) -> Option<Value> {
    let content = fs::read_text(&from_text(p), Errors::Strict).ok()?;
    json::loads(&content).ok()
}

/// `module_tree.json` of the folder; `{}` when it is missing, unreadable, bad JSON or no object.
pub fn load_module_tree(docs_dir: &str) -> Map<String, Value> {
    match load_json_or_none(&path::join(docs_dir, &[config::MODULE_TREE_FILENAME])) {
        Some(Value::Object(tree)) => tree,
        _ => Map::new(),
    }
}

/// The layout recorded in metadata.json; without one: hierarchical when a nested page exists, else flat.
pub fn read_layout(docs_dir: &str) -> &'static str {
    let metadata = load_json_or_none(&path::join(docs_dir, &[METADATA_FILENAME]));
    let layout = metadata
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|m| m.get("generation_info"))
        .and_then(Value::as_object)
        .and_then(|info| info.get("layout"))
        .and_then(Value::as_str);
    if let Some(found) = layout.and_then(|l| LAYOUTS.iter().find(|known| **known == l)) {
        return found;
    }
    if list_doc_files(docs_dir, None)
        .values()
        .any(|rel| rel.contains('/'))
    {
        return config::LAYOUT_HIERARCHICAL;
    }
    config::LAYOUT_FLAT
}

/// `read_layout` when the folder has a metadata.json, else `config::DEFAULT_LAYOUT`.
pub fn docs_layout(docs_dir: &str) -> &'static str {
    if absolute(&from_text(&path::join(docs_dir, &[METADATA_FILENAME]))).exists() {
        return read_layout(docs_dir);
    }
    config::DEFAULT_LAYOUT
}

/// `_candidate_relpaths`: places a page named `name` may be: its nested path, then the root.
fn candidate_relpaths(name: &str, module_tree: Option<&Map<String, Value>>) -> Vec<String> {
    if name == OVERVIEW_STEM {
        return vec![config::OVERVIEW_FILENAME.to_string()];
    }
    let mut candidates = Vec::new();
    if let Some(found) = iter_tree_paths(module_tree)
        .into_iter()
        .find(|p| p.last().map(String::as_str) == Some(name))
    {
        candidates.push(module_doc_relpath(
            &found,
            Some(config::LAYOUT_HIERARCHICAL),
        ));
    }
    let flat = format!("{name}.md");
    if !candidates.contains(&flat) {
        candidates.push(flat);
    }
    candidates
}

/// `os.path.join(docs_dir, rel)` of the existing page for `name` (nested place first, then the root).
pub fn find_doc(
    docs_dir: &str,
    name: &str,
    module_tree: Option<&Map<String, Value>>,
    search: bool,
) -> Option<String> {
    let mut slot = None;
    let tree = tree_or_load(docs_dir, module_tree, &mut slot);
    for rel in candidate_relpaths(name, Some(tree)) {
        let p = path::join(docs_dir, &[&rel]);
        if is_file(&p) {
            return Some(p);
        }
    }
    if search && name != OVERVIEW_STEM {
        let target = format!("{name}.md");
        let mut found: Option<String> = None;
        fs::walk(&from_text(docs_dir), false, &mut |root, dirs, files| {
            if found.is_some() {
                dirs.clear();
                return;
            }
            let mut kept: Vec<String> = dirs
                .iter()
                .filter(|d| !d.starts_with('.') && d.as_str() != TEMP_DIR)
                .cloned()
                .collect();
            kept.sort();
            *dirs = kept;
            if files.contains(&target) {
                found = Some(path::join(&to_text(root), &[&target]));
                dirs.clear();
            }
        });
        return found;
    }
    None
}

/// Page stem -> relative path: each `.md` file of the docs root, then the nested page of each module.
pub fn list_doc_files(
    docs_dir: &str,
    module_tree: Option<&Map<String, Value>>,
) -> IndexMap<String, String> {
    let mut pages = IndexMap::new();
    let entries = match fs::listdir(&from_text(docs_dir)) {
        Ok(entries) => entries,
        Err(_) => return IndexMap::new(),
    };
    for entry in entries {
        if entry.ends_with(".md")
            && !entry.starts_with('.')
            && is_file(&path::join(docs_dir, &[&entry]))
        {
            pages.insert(text::slice(&entry, None, Some(-3)).to_string(), entry);
        }
    }
    let mut slot = None;
    let tree = tree_or_load(docs_dir, module_tree, &mut slot);
    for p in iter_tree_paths(Some(tree)) {
        let rel = module_doc_relpath(&p, Some(config::LAYOUT_HIERARCHICAL));
        if rel.contains('/') && is_file(&path::join(docs_dir, &[&rel])) {
            if let Some(name) = p.last() {
                pages.insert(name.clone(), rel);
            }
        }
    }
    pages
}

/// For viewers: `doc_relpaths(tree, read_layout(dir))` updated with `list_doc_files`.
pub fn doc_path_map(
    docs_dir: &str,
    module_tree: Option<&Map<String, Value>>,
) -> IndexMap<String, String> {
    let mut slot = None;
    let tree = tree_or_load(docs_dir, module_tree, &mut slot);
    let mut paths = doc_relpaths(Some(tree), Some(read_layout(docs_dir)));
    for (stem, rel) in list_doc_files(docs_dir, Some(tree)) {
        paths.insert(stem, rel);
    }
    paths
}

/// `os.path.join(docs_dir, ..)` where the page for `name` should be written.
pub fn target_doc_path(
    docs_dir: &str,
    name: &str,
    layout: Option<&str>,
    module_tree: Option<&Map<String, Value>>,
) -> String {
    if name == OVERVIEW_STEM {
        return path::join(docs_dir, &[config::OVERVIEW_FILENAME]);
    }
    let mut slot = None;
    let tree = tree_or_load(docs_dir, module_tree, &mut slot);
    for p in iter_tree_paths(Some(tree)) {
        if p.last().map(String::as_str) == Some(name) {
            return path::join(docs_dir, &[&module_doc_relpath(&p, layout)]);
        }
    }
    path::join(docs_dir, &[&format!("{name}.md")])
}

/// `posixpath.relpath(to_rel, posixpath.dirname(from_rel) or ".")`.
pub fn relative_link(from_rel: &str, to_rel: &str) -> String {
    let dir = posix::dirname(from_rel);
    let start = if dir.is_empty() { "." } else { dir.as_str() };
    posix::relpath(to_rel, start)
}

/// Points every Markdown link to a known page at its right path relative to `page_rel`.
pub fn rewrite_page_links(
    text: &str,
    page_rel: &str,
    relpaths: &IndexMap<String, String>,
) -> String {
    let mut lower: HashMap<String, &str> = HashMap::new();
    for (k, v) in relpaths {
        lower.insert(k.to_lowercase(), v.as_str());
    }
    let mut fix = |m: &re::Match<'_>| -> String {
        let whole = m.as_str().to_string();
        let target = m.group(2).unwrap_or("");
        if target.contains("://") || target.starts_with('/') {
            return whole;
        }
        let base = posix::basename(&urlparse::unquote(target));
        let stem = text::slice(&base, None, Some(-3));
        // `relpaths.get(stem) or lower.get(stem.lower())`
        let dest = match relpaths.get(stem).filter(|d| !d.is_empty()) {
            Some(d) => Some(d.as_str()),
            None => lower.get(&stem.to_lowercase()).copied(),
        };
        match dest {
            None => whole,
            Some(dest) => format!(
                "{}{}{}",
                m.group(1).unwrap_or(""),
                relative_link(page_rel, dest),
                m.group(3).unwrap_or("")
            ),
        }
    };
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text::splitlines(text, true) {
        if FENCE_RE.match_(line).is_some() {
            in_fence = !in_fence;
            out.push_str(line);
        } else if in_fence || !line.contains(".md") {
            out.push_str(line);
        } else {
            out.push_str(&LINK_RE.sub_with(&mut fix, line, 0));
        }
    }
    out
}

/// Moves pages found in the other layout's place; returns the relative paths moved to.
pub fn relocate_docs(
    docs_dir: &str,
    module_tree: &Map<String, Value>,
    layout: Option<&str>,
) -> Result<Vec<String>, AnyError> {
    let mut moved = Vec::new();
    for p in iter_tree_paths(Some(module_tree)) {
        let target_rel = module_doc_relpath(&p, layout);
        let target = path::join(docs_dir, &[&target_rel]);
        if is_file(&target) {
            continue;
        }
        for rel in [
            module_doc_relpath(&p, Some(config::LAYOUT_HIERARCHICAL)),
            module_doc_relpath(&p, Some(config::LAYOUT_FLAT)),
        ] {
            let source = path::join(docs_dir, &[&rel]);
            if rel != target_rel && is_file(&source) {
                fs::makedirs(&from_text(&path::dirname(&target)), true)?;
                fs::replace(&from_text(&source), &from_text(&target))?;
                remove_empty_parents(docs_dir, &source);
                LOGGER.info(&format!("Moved {rel} to {target_rel}"));
                moved.push(target_rel.clone());
                break;
            }
        }
    }
    Ok(moved)
}

/// Puts every page where `layout` wants it and fixes the links between pages.
pub fn organize_docs(
    docs_dir: &str,
    layout: Option<&str>,
    module_tree: Option<&Map<String, Value>>,
) -> Result<(), AnyError> {
    let mut slot = None;
    let tree = tree_or_load(docs_dir, module_tree, &mut slot);
    relocate_docs(docs_dir, tree, layout)?;
    let mut relpaths = doc_relpaths(Some(tree), layout);
    for (stem, rel) in list_doc_files(docs_dir, Some(tree)) {
        relpaths.entry(stem).or_insert(rel);
    }
    let pages: BTreeSet<String> = list_doc_files(docs_dir, Some(tree)).into_values().collect();
    for rel in pages {
        let p = from_text(&path::join(docs_dir, &[&rel]));
        // OSError / UnicodeDecodeError: the page is skipped
        let Ok(content) = fs::read_text(&p, Errors::Strict) else {
            continue;
        };
        let fixed = rewrite_page_links(&content, &rel, &relpaths);
        if fixed != content {
            fs::write_text(&p, &fixed)?;
        }
    }
    Ok(())
}

/// Deletes a page and the folders that this leaves empty (up to the docs root).
pub fn remove_doc(docs_dir: &str, path: &str) -> Result<(), AnyError> {
    fs::remove(&from_text(path))?;
    remove_empty_parents(docs_dir, path);
    Ok(())
}

/// `_remove_empty_parents`: removes the empty folders above `p`, up to (not including) the docs root.
pub(crate) fn remove_empty_parents(docs_dir: &str, p: &str) {
    let root = path::abspath(docs_dir);
    let mut parent = path::dirname(&path::abspath(p));
    let prefix = format!("{root}{}", path::SEP);
    while parent != root && parent.starts_with(&prefix) {
        if std::fs::remove_dir(absolute(&from_text(&parent))).is_err() {
            break;
        }
        parent = path::dirname(&parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> Map<String, Value> {
        let v = json!({
            "auth": {
                "components": ["a.py::A"],
                "children": {
                    "login": {"components": ["a.py::login"], "children": {}},
                    "session": {
                        "components": ["a.py::S"],
                        "children": {"store": {"components": ["a.py::store"], "children": {}}},
                    },
                },
            },
            "billing": {"components": ["b.py::B"], "children": {}},
        });
        v.as_object().cloned().unwrap_or_default()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_module_doc_relpath_per_layout() {
        assert_eq!(module_doc_relpath(&[], Some("hierarchical")), "overview.md");
        assert_eq!(
            module_doc_relpath(&strings(&["auth"]), Some("hierarchical")),
            "auth.md"
        );
        assert_eq!(
            module_doc_relpath(
                &strings(&["auth", "session", "store"]),
                Some("hierarchical")
            ),
            "auth/session/store.md"
        );
        assert_eq!(
            module_doc_relpath(&strings(&["auth", "session", "store"]), Some("flat")),
            "store.md"
        );
    }

    #[test]
    fn test_doc_relpaths_cover_tree_and_overview() {
        let t = tree();
        let paths = doc_relpaths(Some(&t), Some("hierarchical"));
        let mut expected = IndexMap::new();
        for (k, v) in [
            ("overview", "overview.md"),
            ("auth", "auth.md"),
            ("login", "auth/login.md"),
            ("session", "auth/session.md"),
            ("store", "auth/session/store.md"),
            ("billing", "billing.md"),
        ] {
            expected.insert(k.to_string(), v.to_string());
        }
        // dict equality in Python ignores order
        assert_eq!(paths.len(), expected.len());
        for (k, v) in &expected {
            assert_eq!(paths.get(k), Some(v));
        }
        assert_eq!(doc_relpaths(Some(&t), Some("flat"))["store"], "store.md");
    }

    #[test]
    fn test_iter_tree_paths_is_a_stack() {
        let t = tree();
        let paths = iter_tree_paths(Some(&t));
        let expected: Vec<Vec<String>> = vec![
            strings(&["auth"]),
            strings(&["billing"]),
            strings(&["auth", "login"]),
            strings(&["auth", "session"]),
            strings(&["auth", "session", "store"]),
        ];
        assert_eq!(paths, expected);
    }

    #[test]
    fn test_rewrite_page_links_fixes_relative_paths() {
        let t = tree();
        let paths = doc_relpaths(Some(&t), Some("hierarchical"));
        let text = concat!(
            "See [billing](billing.md), [store](store.md#api), [login](./login.md), ",
            "[wrong](../../billing.md \"Billing\"), [web](https://x.io/a.md), ",
            "[unknown](nope.md) and [overview](overview.md).\n",
            "```\n[in code](billing.md)\n```\n"
        );
        let out = rewrite_page_links(text, "auth/session.md", &paths);
        assert!(out.contains("[billing](../billing.md)"));
        assert!(out.contains("[store](session/store.md#api)"));
        assert!(out.contains("[login](login.md)"));
        assert!(out.contains("[wrong](../billing.md \"Billing\")"));
        assert!(out.contains("[web](https://x.io/a.md)"));
        assert!(out.contains("[unknown](nope.md)"));
        assert!(out.contains("[overview](../overview.md)"));
        assert!(out.contains("[in code](billing.md)"));
    }

    #[test]
    fn test_rewrite_page_links_is_identity_for_flat_layout() {
        let t = tree();
        let paths = doc_relpaths(Some(&t), Some("flat"));
        let text = "[a](auth.md) [s](store.md#x) [o](overview.md)\n";
        assert_eq!(rewrite_page_links(text, "login.md", &paths), text);
    }

    fn write(docs: &std::path::Path, rel: &str, content: &str) {
        let p = docs.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    fn setup() -> (std::path::PathBuf, String) {
        let docs = fs::mkdtemp("doc_layout").unwrap();
        let tree_text = json::dumps(&Value::Object(tree()), &json::DumpOptions::default());
        write(&docs, "module_tree.json", &tree_text);
        write(
            &docs,
            "metadata.json",
            r#"{"generation_info": {"layout": "hierarchical"}}"#,
        );
        let text = to_text(&docs);
        (docs, text)
    }

    #[test]
    fn test_organize_docs_moves_misplaced_pages_and_fixes_links() {
        let (docs, dir) = setup();
        write(&docs, "overview.md", "[auth](auth.md) [store](store.md)\n");
        write(&docs, "auth.md", "[login](login.md)\n");
        write(
            &docs,
            "login.md",
            "[billing](billing.md) [store](store.md)\n",
        );
        write(&docs, "auth/session.md", "# page\n");
        write(&docs, "store.md", "# page\n");
        write(&docs, "billing.md", "# page\n");
        organize_docs(&dir, Some("hierarchical"), None).unwrap();
        assert!(!docs.join("login.md").exists());
        assert!(!docs.join("store.md").exists());
        let read = |rel: &str| std::fs::read_to_string(docs.join(rel)).unwrap();
        assert_eq!(
            read("auth/login.md"),
            "[billing](../billing.md) [store](session/store.md)\n"
        );
        assert!(docs.join("auth/session/store.md").exists());
        assert_eq!(read("auth.md"), "[login](auth/login.md)\n");
        assert_eq!(
            read("overview.md"),
            "[auth](auth.md) [store](auth/session/store.md)\n"
        );
        assert_eq!(read_layout(&dir), "hierarchical");
        assert_eq!(
            find_doc(&dir, "store", None, false),
            Some(format!("{dir}/auth/session/store.md"))
        );
        let _ = std::fs::remove_dir_all(&docs);
    }

    #[test]
    fn test_organize_docs_flattens_nested_pages_and_search() {
        let (docs, dir) = setup();
        write(&docs, "auth.md", "[s](auth/session.md)\n");
        write(&docs, "auth/session.md", "[a](../auth.md)\n");
        organize_docs(&dir, Some("flat"), None).unwrap();
        assert!(docs.join("session.md").exists());
        assert!(!docs.join("auth").exists());
        assert_eq!(
            std::fs::read_to_string(docs.join("auth.md")).unwrap(),
            "[s](session.md)\n"
        );
        assert_eq!(
            std::fs::read_to_string(docs.join("session.md")).unwrap(),
            "[a](auth.md)\n"
        );
        write(&docs, "x/.hidden/gone.md", "");
        write(&docs, "x/y/gone.md", "");
        write(&docs, "temp/gone2.md", "");
        assert_eq!(
            find_doc(&dir, "gone", None, true),
            Some(format!("{dir}/x/y/gone.md"))
        );
        assert_eq!(find_doc(&dir, "gone2", None, true), None);
        assert_eq!(find_doc(&dir, "gone", None, false), None);
        remove_doc(&dir, &format!("{dir}/x/y/gone.md")).unwrap();
        assert!(!docs.join("x/y").exists());
        assert!(docs.join("x").exists());
        let _ = std::fs::remove_dir_all(&docs);
    }
}
