//! Port of `codewiki/src/be/module_naming.py`.
//!
//! Utilities for keeping LLM-chosen module names unique and file-safe. Every module doc is saved as
//! `{module_name}.md` (in a folder mirroring the module tree, or in the docs root with `--flat`; see
//! `doc_layout`), and the module-tree key must stay equal to the filename stem. Names are kept unique across
//! the whole tree in both layouts.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::docgen::doc_layout::{
    find_doc, list_doc_files, module_doc_file, module_doc_relpath, relative_link, OVERVIEW_STEM,
};
use crate::py::logging::Logger;
use crate::py::text;

static LOGGER: Logger = Logger::new("codewiki.src.be.module_naming");

/// Filename stems CodeWiki uses itself; never a module name.
pub const RESERVED_STEMS: [&str; 5] = [
    "overview",
    "module_tree",
    "first_module_tree",
    "metadata",
    "index",
];

/// `&` is legal in filenames, but agents running shell tools escape it and write pages into a stray
/// folder; nested layouts make that common, so module names never contain it.
const UNSAFE_FILENAME_CHARS: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0', '&'];

/// Safe as a file stem: each of `/\:*?"<>|`, NUL and `&` -> `_`, then spaces -> `_`, then `strip("._")`
/// (after Python's `strip()`); "module" when nothing is left. No case change.
pub fn sanitize_module_name(name: &str) -> String {
    let cleaned: String = text::strip(name)
        .chars()
        .map(|c| {
            if UNSAFE_FILENAME_CHARS.contains(&c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.replace(' ', "_");
    let cleaned = text::strip_chars(&cleaned, "._");
    if cleaned.is_empty() {
        "module".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Every key of the tree at every depth (`children` followed only when it is an object).
pub fn collect_module_tree_names(module_tree: &Map<String, Value>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut stack: Vec<&Map<String, Value>> = vec![module_tree];
    while let Some(level) = stack.pop() {
        for (name, info) in level {
            names.insert(name.clone());
            if let Some(Value::Object(children)) = info.as_object().and_then(|i| i.get("children"))
            {
                stack.push(children);
            }
        }
    }
    names
}

/// `name` if free, else `<sanitized parent>_<name>` if free (parent non-empty), else `<prefixed>_<n>`, n = 2, 3, ..
pub fn resolve_unique_name(
    name: &str,
    parent_name: Option<&str>,
    taken: &BTreeSet<String>,
) -> String {
    if !taken.contains(name) {
        return name.to_string();
    }
    let prefixed = match parent_name.filter(|p| !p.is_empty()) {
        Some(parent) => {
            let prefixed = format!("{}_{}", sanitize_module_name(parent), name);
            if !taken.contains(&prefixed) {
                return prefixed;
            }
            prefixed
        }
        None => name.to_string(),
    };
    let mut n = 2u64;
    while taken.contains(&format!("{prefixed}_{n}")) {
        n += 1;
    }
    format!("{prefixed}_{n}")
}

/// The names a new page may not take: the tree's names, the page stems on disk and the reserved stems.
fn taken_names(module_tree: &Map<String, Value>, working_dir: &str) -> BTreeSet<String> {
    let mut taken = collect_module_tree_names(module_tree);
    taken.extend(list_doc_files(working_dir, None).into_keys());
    taken.extend(RESERVED_STEMS.iter().map(|s| s.to_string()));
    taken
}

/// Requested sub-module name -> final unique name; taken = tree names + page stems on disk + RESERVED_STEMS
/// + names given earlier in the batch. Only the keys of the specs are read, in their order.
pub fn normalize_sub_module_specs(
    sub_module_specs: &IndexMap<String, Vec<String>>,
    parent_name: Option<&str>,
    module_tree: &Map<String, Value>,
    working_dir: &str,
) -> IndexMap<String, String> {
    let mut taken = taken_names(module_tree, working_dir);
    let mut name_map = IndexMap::new();
    for requested_name in sub_module_specs.keys() {
        let final_name =
            resolve_unique_name(&sanitize_module_name(requested_name), parent_name, &taken);
        taken.insert(final_name.clone());
        if final_name != *requested_name {
            LOGGER.info(&format!(
                "Sub-module name '{requested_name}' collides with an existing module or file; renamed to '{final_name}'."
            ));
        }
        name_map.insert(requested_name.clone(), final_name);
    }
    name_map
}

/// `@dataclass SubModulePlan`: `name_map` requested -> final stem to generate; `skipped` requested -> reason.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SubModulePlan {
    pub name_map: IndexMap<String, String>,
    pub skipped: IndexMap<String, String>,
}

/// Like normalize_sub_module_specs, but a request whose plain AND prefixed names are taken is skipped
/// (`already documented as <x>.md; do not request it again`), never given a number.
pub fn plan_sub_module_specs(
    sub_module_specs: &IndexMap<String, Vec<String>>,
    parent_name: Option<&str>,
    module_tree: &Map<String, Value>,
    working_dir: &str,
) -> SubModulePlan {
    let mut taken = taken_names(module_tree, working_dir);
    let mut plan = SubModulePlan::default();
    for requested_name in sub_module_specs.keys() {
        let name = sanitize_module_name(requested_name);
        let final_name = if !taken.contains(&name) {
            name
        } else {
            let prefixed = match parent_name.filter(|p| !p.is_empty()) {
                Some(parent) => format!("{}_{}", sanitize_module_name(parent), name),
                None => name.clone(),
            };
            if taken.contains(&prefixed) {
                let existing = if taken.contains(&name) {
                    name
                } else {
                    prefixed
                };
                let reason =
                    format!("already documented as {existing}.md; do not request it again");
                plan.skipped.insert(requested_name.clone(), reason);
                LOGGER.info(&format!(
                    "Sub-module '{requested_name}' already documented as '{existing}'; skipping duplicate request."
                ));
                continue;
            }
            LOGGER.info(&format!(
                "Sub-module name '{requested_name}' collides with an existing module or file; renamed to '{prefixed}'."
            ));
            prefixed
        };
        taken.insert(final_name.clone());
        plan.name_map.insert(requested_name.clone(), final_name);
    }
    plan
}

/// The tool's answer to the parent agent: saved pages as links from the parent's page, MISSING ones (also a
/// warning in the log), then `skipped_report` when something was skipped.
pub fn sub_module_report(
    name_map: &IndexMap<String, String>,
    skipped: &IndexMap<String, String>,
    docs_dir: &str,
    module_tree: &Map<String, Value>,
    parent_name: &str,
    parent_path: &[String],
    layout: &str,
) -> String {
    let parent_doc = module_doc_file(parent_name, Some(parent_path), Some(layout));
    let mut saved: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for (requested_name, final_name) in name_map {
        let mut child_path = parent_path.to_vec();
        child_path.push(final_name.clone());
        let mut entry = relative_link(&parent_doc, &module_doc_relpath(&child_path, Some(layout)));
        if final_name != requested_name {
            entry.push_str(&format!(
                " (requested '{requested_name}', renamed to avoid a collision)"
            ));
        }
        if find_doc(docs_dir, final_name, Some(module_tree), false).is_some() {
            saved.push(entry);
        } else {
            missing.push(entry);
        }
    }

    let mut report = format!("Saved documentations (link them from `{parent_doc}` as): ");
    report.push_str(&format!(
        "{}.",
        if saved.is_empty() {
            "none".to_string()
        } else {
            saved.join(", ")
        }
    ));
    if !missing.is_empty() {
        report.push_str(&format!(
            " MISSING (generation did not produce these files): {}.",
            missing.join(", ")
        ));
        LOGGER.warning(&format!(
            "Sub-module documentation missing after generation: {}",
            missing.join(", ")
        ));
    }
    if !skipped.is_empty() {
        report.push(' ');
        report.push_str(&skipped_report(skipped, &parent_doc));
    }
    report
}

/// "No sub-modules were generated." for none, else the `Skipped sub-modules: ..` instruction text.
pub fn skipped_report(skipped: &IndexMap<String, String>, parent_doc: &str) -> String {
    if skipped.is_empty() {
        return "No sub-modules were generated.".to_string();
    }
    let items = skipped
        .iter()
        .map(|(name, reason)| format!("'{name}' ({reason})"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Skipped sub-modules: {items}. Do NOT call generate_sub_module_documentation again \
         for these. Link existing pages only when reported as already documented; \
         document undelegated files directly in `{parent_doc}`. \
         For merged requests, use the surviving module page reported above."
    )
}

/// Sanitizes and uniquifies every name of a freshly clustered tree (taken starts as RESERVED_STEMS; a child
/// level's parent is its final name). The infos are kept; a renamed key keeps its place.
pub fn dedupe_module_tree_names(module_tree: Map<String, Value>) -> Map<String, Value> {
    fn dedupe_level(
        level: Map<String, Value>,
        parent_name: Option<&str>,
        taken: &mut BTreeSet<String>,
    ) -> Map<String, Value> {
        let mut result = Map::new();
        for (name, mut info) in level {
            let final_name = resolve_unique_name(&sanitize_module_name(&name), parent_name, taken);
            taken.insert(final_name.clone());
            if final_name != name {
                LOGGER.info(&format!(
                    "Module name '{name}' collides; renamed to '{final_name}'."
                ));
            }
            if let Value::Object(map) = &mut info {
                if let Some(Value::Object(children)) = map.get_mut("children") {
                    let children = std::mem::take(children);
                    let deduped = dedupe_level(children, Some(&final_name), taken);
                    map.insert("children".to_string(), Value::Object(deduped));
                }
            }
            result.insert(final_name, info);
        }
        result
    }
    let mut taken: BTreeSet<String> = RESERVED_STEMS.iter().map(|s| s.to_string()).collect();
    dedupe_level(module_tree, None, &mut taken)
}

/// `os.path.exists(path)` of a path given as text.
fn path_exists(path: &str) -> bool {
    crate::py::env::absolute(&crate::py::path::from_text(path)).exists()
}

/// `doc_layout::find_doc(working_dir, name, tree, false)`, else the first of `<variant>.md` in the docs root
/// that exists (variants: as is, spaces -> `_`, -> `-`, removed; each also lower-cased; no repeats).
/// Python's default: `module_tree = None`.
pub fn resolve_module_doc_path(
    working_dir: &str,
    module_name: &str,
    module_tree: Option<&Map<String, Value>>,
) -> Option<String> {
    if let Some(found) = find_doc(working_dir, module_name, module_tree, false) {
        return Some(found);
    }
    let base_variants = [
        module_name.to_string(),
        module_name.replace(' ', "_"),
        module_name.replace(' ', "-"),
        module_name.replace(' ', ""),
    ];
    let mut candidates: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for variant in &base_variants {
        for cased in [variant.clone(), variant.to_lowercase()] {
            if seen.insert(cased.clone()) {
                candidates.push(format!("{cased}.md"));
            }
        }
    }
    candidates
        .into_iter()
        .map(|filename| crate::py::path::join(working_dir, &[&filename]))
        .find(|candidate| path_exists(candidate))
}

/// Sorted names of the tree with no page, then "overview" when required and `overview.md` is missing.
/// Python's default: `overview_required = true`.
pub fn find_missing_module_docs(
    module_tree: &Map<String, Value>,
    working_dir: &str,
    overview_required: bool,
) -> Vec<String> {
    let mut missing: Vec<String> = collect_module_tree_names(module_tree)
        .into_iter()
        .filter(|name| resolve_module_doc_path(working_dir, name, Some(module_tree)).is_none())
        .collect();
    if overview_required && !path_exists(&crate::py::path::join(working_dir, &["overview.md"])) {
        missing.push("overview".to_string());
    }
    missing
}

/// The reading of one line by `_first_h1`: `Some(answer)` ends the scan.
fn scan_line(line: &str, in_fence: &mut bool) -> Option<Option<String>> {
    let stripped = text::strip(line);
    if stripped.starts_with("```") || stripped.starts_with("~~~") {
        *in_fence = !*in_fence;
    } else if !*in_fence && stripped.starts_with("# ") {
        let title = text::strip(text::strip_chars(text::strip(&stripped[2..]), "#"));
        return Some(if title.is_empty() {
            None
        } else {
            Some(title.to_string())
        });
    }
    None
}

/// The byte length of the first line of `text` and of its end (`\n`, `\r\n` or `\r`), when the line is
/// complete. A `\r` at the very end is complete only at the end of the file (a `\n` may follow).
fn next_line(text: &str, at_eof: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let pos = bytes.iter().position(|&b| b == b'\n' || b == b'\r')?;
    if bytes[pos] == b'\n' {
        return Some(pos + 1);
    }
    match bytes.get(pos + 1) {
        Some(b'\n') => Some(pos + 2),
        Some(_) => Some(pos + 1),
        None if at_eof => Some(pos + 1),
        None => None,
    }
}

/// `_first_h1`: the first `# ` heading outside a code fence, stripped of spaces and `#`; None when there is
/// none, it is empty, or the file cannot be read / decoded up to it.
pub fn first_h1(path: &str) -> Option<String> {
    // Python reads the text file in 8192-byte chunks, decodes each with an incremental strict UTF-8
    // decoder and yields the complete lines; a bad byte after the heading is never decoded.
    const CHUNK: usize = 8192;
    let bytes = crate::py::fs::read_bytes(&crate::py::path::from_text(path)).ok()?;
    let mut in_fence = false;
    let mut pending: Vec<u8> = Vec::new();
    let mut decoded = String::new();
    for chunk in bytes.chunks(CHUNK) {
        pending.extend_from_slice(chunk);
        match std::str::from_utf8(&pending) {
            Ok(s) => {
                decoded.push_str(s);
                pending.clear();
            }
            Err(e) => {
                if e.error_len().is_some() {
                    return None;
                }
                // an incomplete sequence at the end waits for the next chunk
                let valid = e.valid_up_to();
                decoded.push_str(std::str::from_utf8(&pending[..valid]).ok()?);
                pending.drain(..valid);
            }
        }
        while let Some(end) = next_line(&decoded, false) {
            let line: String = decoded.drain(..end).collect();
            if let Some(answer) = scan_line(&line, &mut in_fence) {
                return answer;
            }
        }
    }
    // the final decode: bytes left over are an error
    if !pending.is_empty() {
        return None;
    }
    while let Some(end) = next_line(&decoded, true) {
        let line: String = decoded.drain(..end).collect();
        if let Some(answer) = scan_line(&line, &mut in_fence) {
            return answer;
        }
    }
    if !decoded.is_empty() {
        if let Some(answer) = scan_line(&decoded, &mut in_fence) {
            return answer;
        }
    }
    None
}

/// "overview" then the sorted tree names -> the first H1 of their page, for pages that exist and have one.
pub fn extract_page_titles(
    working_dir: &str,
    module_tree: &Map<String, Value>,
) -> IndexMap<String, String> {
    let mut titles = IndexMap::new();
    let names =
        std::iter::once(OVERVIEW_STEM.to_string()).chain(collect_module_tree_names(module_tree));
    for name in names {
        let path = resolve_module_doc_path(working_dir, &name, Some(module_tree));
        let title = match path {
            Some(path) if !path.is_empty() && path_exists(&path) => first_h1(&path),
            _ => None,
        };
        if let Some(title) = title {
            titles.insert(name, title);
        }
    }
    titles
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn taken(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn specs(names: &[&str]) -> IndexMap<String, Vec<String>> {
        names.iter().map(|n| (n.to_string(), Vec::new())).collect()
    }

    /// A fresh folder, removed when dropped.
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> TempDir {
            TempDir(crate::py::fs::mkdtemp("module-naming-").expect("temp dir"))
        }
        fn path(&self) -> String {
            crate::py::path::to_text(&self.0)
        }
        fn write(&self, name: &str, data: &[u8]) -> String {
            let path = self.0.join(name);
            std::fs::write(&path, data).expect("write");
            crate::py::path::to_text(&path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.0, true);
        }
    }

    #[test]
    fn test_sanitize_spaces_become_underscores() {
        assert_eq!(sanitize_module_name("text ui"), "text_ui");
        assert_eq!(sanitize_module_name("TextUI"), "TextUI");
    }

    #[test]
    fn test_sanitize_unsafe_chars_and_empty() {
        assert!(!sanitize_module_name("engine/search").contains('/'));
        assert!(!sanitize_module_name("engine\\search").contains('\\'));
        assert_eq!(sanitize_module_name("A & B: c?"), "A___B__c");
        assert_eq!(sanitize_module_name("  .hidden.  "), "hidden");
        assert_eq!(sanitize_module_name("   "), "module");
        assert_eq!(sanitize_module_name("._."), "module");
    }

    #[test]
    fn test_resolve_unique_name_prefix_then_suffix() {
        assert_eq!(
            resolve_unique_name("search", Some("engine"), &taken(&["evaluation"])),
            "search"
        );
        assert_eq!(
            resolve_unique_name("search", Some("engine"), &taken(&["search"])),
            "engine_search"
        );
        assert_eq!(
            resolve_unique_name(
                "search",
                Some("engine"),
                &taken(&["search", "engine_search"])
            ),
            "engine_search_2"
        );
        assert_eq!(
            resolve_unique_name("search", None, &taken(&["search"])),
            "search_2"
        );
        assert_eq!(
            resolve_unique_name("search", Some(""), &taken(&["search", "search_2"])),
            "search_3"
        );
        assert_eq!(
            resolve_unique_name("x", Some("a b"), &taken(&["x"])),
            "a_b_x"
        );
    }

    #[test]
    fn test_collect_module_tree_names_all_depths() {
        let t = tree(
            json!({"a": {"children": {"b": {"children": {"c": {"children": {}}}}}}, "d": "x"}),
        );
        assert_eq!(collect_module_tree_names(&t), taken(&["a", "b", "c", "d"]));
        let t = tree(json!({"a": {"children": ["not", "a", "dict"]}}));
        assert_eq!(collect_module_tree_names(&t), taken(&["a"]));
    }

    #[test]
    fn test_plan_sub_module_specs_prefixes_then_skips() {
        let dir = TempDir::new();
        dir.write("approval.md", b"round 1");
        dir.write("overview_approval.md", b"round 2");
        let plan = plan_sub_module_specs(
            &specs(&["approval"]),
            Some("overview"),
            &Map::new(),
            &dir.path(),
        );
        assert!(plan.name_map.is_empty());
        assert!(plan.skipped["approval"].contains("already documented as approval.md"));

        let empty = TempDir::new();
        let plan = plan_sub_module_specs(
            &specs(&["text ui", "text_ui", " text ui"]),
            Some("textui"),
            &Map::new(),
            &empty.path(),
        );
        let expected: IndexMap<String, String> =
            [("text ui", "text_ui"), ("text_ui", "textui_text_ui")]
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
        assert_eq!(plan.name_map, expected);
        assert_eq!(
            plan.skipped[" text ui"],
            "already documented as text_ui.md; do not request it again"
        );

        let module_tree = tree(json!({
            "search": {"components": [], "children": {}},
            "engine_search": {"components": [], "children": {}},
        }));
        let plan = plan_sub_module_specs(
            &specs(&["search", "ranking"]),
            Some("engine"),
            &module_tree,
            &empty.path(),
        );
        assert_eq!(
            plan.name_map.get("ranking").map(String::as_str),
            Some("ranking")
        );
        assert_eq!(plan.skipped.keys().collect::<Vec<_>>(), vec!["search"]);
        let normalized = normalize_sub_module_specs(
            &specs(&["search", "ranking"]),
            Some("engine"),
            &module_tree,
            &empty.path(),
        );
        assert_eq!(normalized["search"], "engine_search_2");
    }

    #[test]
    fn test_dedupe_module_tree_names_renames_collisions() {
        let t = tree(json!({
            "engine": {"components": [], "children": {"search": {"components": [], "children": {}}}},
            "search": {"components": [], "children": {}},
            "overview": {"components": ["x"]},
            "a/b": {"components": []},
        }));
        let deduped = dedupe_module_tree_names(t);
        assert_eq!(
            deduped.keys().cloned().collect::<Vec<_>>(),
            vec!["engine", "search_2", "overview_2", "a_b"]
        );
        assert!(deduped["engine"]["children"].get("search").is_some());
        assert_eq!(deduped["overview_2"], json!({"components": ["x"]}));

        let unchanged = tree(json!({
            "engine": {"components": ["a"], "children": {"engine_search": {"components": ["b"], "children": {}}}},
        }));
        assert_eq!(dedupe_module_tree_names(unchanged.clone()), unchanged);
    }

    #[test]
    fn test_first_h1_skips_fenced_code() {
        let dir = TempDir::new();
        let page = dir.write(
            "page.md",
            b"intro\n```\n# Not a title\n```\r\n~~~\n# Nor this\n~~~\n#  Title ## \nmore\n",
        );
        assert_eq!(first_h1(&page).as_deref(), Some("Title"));
        let empty_heading = dir.write("empty.md", b"# ##\n# Later\n");
        assert_eq!(first_h1(&empty_heading), None);
        let no_heading = dir.write("none.md", b"#NoSpace\ntext");
        assert_eq!(first_h1(&no_heading), None);
        let last_line = dir.write("last.md", b"text\r# End");
        assert_eq!(first_h1(&last_line).as_deref(), Some("End"));
        // A bad byte in a later chunk is never decoded; one before the heading makes the page unreadable.
        let mut late = b"# Early\n".to_vec();
        late.extend(vec![b'x'; 9000]);
        late.push(0xff);
        let late = dir.write("late.md", &late);
        assert_eq!(first_h1(&late).as_deref(), Some("Early"));
        let bad = dir.write("bad.md", b"\xff\n# Title\n");
        assert_eq!(first_h1(&bad), None);
        assert_eq!(first_h1(&dir.path()), None);
        assert_eq!(first_h1(&format!("{}/missing.md", dir.path())), None);
    }
}
