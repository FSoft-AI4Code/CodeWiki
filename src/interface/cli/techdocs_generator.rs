//! The Backstage TechDocs export (`mkdocs.yml` and `docs/`). Source: `codewiki/cli/techdocs_generator.py`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::deps::git;
use crate::deps::yaml::{self, Yaml};
use crate::docgen::doc_layout::{
    list_doc_files, load_module_tree, rewrite_page_links, METADATA_FILENAME, OVERVIEW_STEM,
    TEMP_DIR,
};
use crate::docgen::module_naming::{extract_page_titles, first_h1};
use crate::py::exceptions::{AnyError, BuiltinError, OsError, OsErrorClass};
use crate::py::re::{self, Pattern};
use crate::py::text::{self as pytext, Errors};
use crate::py::{env, fs as pyfs, path as pypath, recursion, urlparse};

pub const INDEX_FILENAME: &str = "index.md";
pub const DOCS_SUBDIR: &str = "docs";
pub const MKDOCS_FILENAME: &str = "mkdocs.yml";
/// The marker file in `<out_dir>/docs` of an export.
pub const MARKER_FILENAME: &str = ".codewiki-techdocs";
/// The image suffixes that are copied (compared with `Path.suffix.lower()`).
pub const ASSET_EXTENSIONS: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp"];
pub const MAX_LISTED_COMPONENTS: usize = 50;
pub const MAX_DESCRIPTION_CHARS: usize = 160;
/// Source links per host, in the source's order (the first host that is a substring of the URL wins);
/// `{repo}`, `{ref}`, `{path}` are filled as `str.format` does.
pub const SOURCE_URL_TEMPLATES: [(&str, &str); 3] = [
    ("github", "{repo}/blob/{ref}/{path}"),
    ("gitlab", "{repo}/-/blob/{ref}/{path}"),
    ("bitbucket.org", "{repo}/src/{ref}/{path}"),
];
pub const COMMIT_URL_TEMPLATES: [(&str, &str); 3] = [
    ("github", "{repo}/commit/{ref}"),
    ("gitlab", "{repo}/-/commit/{ref}"),
    ("bitbucket.org", "{repo}/commits/{ref}"),
];
/// The text added after the YAML of `mkdocs.yml`, byte for byte.
pub const MERMAID_FENCES: &str = "markdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n";

/// `TechDocsResult`: what one TechDocs export wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct TechDocsResult {
    pub out_dir: PathBuf,
    pub pages: usize,
    pub commit: Option<String>,
}

static FENCE_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"^\s*(```|~~~)", re::NONE));
static LINK_TEXT_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"\[([^\]\n]+)\]\(\s*<?([^)\s<>#]+\.md)", re::NONE));
static MD_LINK_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"!?\[([^\]]*)\]\([^)]*\)", re::NONE));
/// Lines that are not prose: headings, tables, quotes, list items, images, HTML, rules.
static NON_PROSE_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^(#|\||>|[-*+]\s|\d+[.)]\s|!\[|<|---|\*\*\*|___)",
        re::NONE,
    )
});
static SCP_URL_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^[\w.-]+@([\w.-]+):(?!//)(.+)$", re::NONE));
static SSH_URL_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^ssh://(?:[^@/]+@)?([\w.-]+)(?::\d+)?/(.+)$", re::NONE));
static CREDENTIALS_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^https://[^@/]+@", re::NONE));
static GIT_SUFFIX_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"\.git$", re::NONE));

/// Python's truth test of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map_or(true, |x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `type(value).__name__` of a JSON value as Python loads it.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `str(Path(path))`.
fn path_str(path: &Path) -> String {
    pypath::pure(&pypath::to_text(path))
}

/// `title or fallback` for a title looked up in a map.
fn title_or<'a>(titles: &'a IndexMap<String, String>, key: &str) -> Option<&'a str> {
    titles
        .get(key)
        .map(String::as_str)
        .filter(|t| !t.is_empty())
}

/// A one-key dict of the nav: `{key: value}`.
fn nav_item(key: &str, value: Yaml) -> Yaml {
    Yaml::Map(vec![(Yaml::Str(key.to_string()), value)])
}

/// `_load_metadata(docs_dir)`: the object of metadata.json; `{}` when it cannot be read or is no object.
fn load_metadata(docs_dir: &Path) -> Map<String, Value> {
    let Ok(text) = pyfs::read_text(&docs_dir.join(METADATA_FILENAME), Errors::Strict) else {
        return Map::new();
    };
    match crate::py::json::loads(&text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn humanize(name: &str) -> String {
    name.replace('_', " ")
}

/// Page titles without inline code marks, for the navigation.
fn nav_titles(titles: &IndexMap<String, String>) -> IndexMap<String, String> {
    titles
        .iter()
        .map(|(stem, title)| (stem.clone(), title.replace('`', "")))
        .collect()
}

fn out_relpath(stem: &str, rel: &str) -> String {
    if stem == OVERVIEW_STEM {
        INDEX_FILENAME.to_string()
    } else {
        rel.to_string()
    }
}

/// `str.format(repo=.., ref=.., path=..)` of a URL template: `{{` / `}}` are braces, the three names
/// their values. Errors as Python's: KeyError of an unknown name, IndexError of a positional field,
/// ValueError of a single brace. A field with a conversion or format spec is a KeyError of its whole
/// text (stated limit: no template of the program has one).
fn format_url_template(
    template: &str,
    repo: &str,
    reference: &str,
    path: &str,
) -> Result<String, BuiltinError> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len() + repo.len() + path.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '}' {
            if chars.get(i + 1) == Some(&'}') {
                out.push('}');
                i += 2;
                continue;
            }
            return Err(BuiltinError::ValueError(
                "Single '}' encountered in format string".to_string(),
            ));
        }
        if c != '{' {
            out.push(c);
            i += 1;
            continue;
        }
        match chars.get(i + 1) {
            None => {
                return Err(BuiltinError::ValueError(
                    "Single '{' encountered in format string".to_string(),
                ))
            }
            Some('{') => {
                out.push('{');
                i += 2;
                continue;
            }
            Some(_) => {}
        }
        // The field runs to the matching '}' (nested braces counted, as Python does).
        let mut depth = 1;
        let mut j = i + 1;
        while j < chars.len() {
            match chars[j] {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        if j >= chars.len() {
            return Err(BuiltinError::ValueError(
                "expected '}' before end of string".to_string(),
            ));
        }
        let field: String = chars[i + 1..j].iter().collect();
        let name_end = field.find(['!', ':', '.', '[']).unwrap_or(field.len());
        let name = &field[..name_end];
        if name.is_empty() || name.chars().all(|d| d.is_ascii_digit()) {
            // The first field of the template fails: `{}` is automatic index 0, `{n}` index n.
            let index = name.trim_start_matches('0');
            let index = if index.is_empty() { "0" } else { index };
            return Err(BuiltinError::IndexError(format!(
                "Replacement index {index} out of range for positional args tuple"
            )));
        }
        let value = match name {
            "repo" => repo,
            "ref" => reference,
            "path" => path,
            _ => return Err(BuiltinError::KeyError(name.to_string())),
        };
        if name_end != field.len() {
            return Err(BuiltinError::KeyError(field));
        }
        out.push_str(value);
        i = j + 1;
    }
    Ok(out)
}

/// `normalize_repo_url(url)`: the https form of a git remote URL.
pub fn normalize_repo_url(url: Option<&str>) -> Option<String> {
    let url = url.filter(|u| !u.is_empty())?;
    let mut url = pytext::strip(url).to_string();
    // git@host:owner/repo.git -> https://host/owner/repo
    if let Some(m) = SCP_URL_RE.match_(&url) {
        let next = format!(
            "https://{}/{}",
            m.group(1).unwrap_or(""),
            m.group(2).unwrap_or("")
        );
        url = next;
    }
    // ssh://git@host[:port]/owner/repo.git -> https://host/owner/repo
    if let Some(m) = SSH_URL_RE.match_(&url) {
        let next = format!(
            "https://{}/{}",
            m.group(1).unwrap_or(""),
            m.group(2).unwrap_or("")
        );
        url = next;
    }
    if !url.starts_with("https://") {
        return None;
    }
    let url = CREDENTIALS_RE.sub("https://", &url, 0);
    Some(GIT_SUFFIX_RE.sub("", pytext::rstrip_chars(&url, "/"), 0))
}

/// `detect_repo_url(repo_path)`: the https URL of the `origin` remote of the repository.
pub fn detect_repo_url(repo_path: Option<&str>) -> Option<String> {
    let repo_path = repo_path.filter(|p| !p.is_empty())?;
    let path = pypath::from_text(repo_path);
    if !env::absolute(&path).is_dir() {
        return None;
    }
    // The remote URL is optional: any error of git gives None.
    let repo = git::Repo::open(&path, true).ok()?;
    let remotes = repo.remotes().ok()?;
    let url = remotes.get("origin").ok()?.url().ok()?.to_string();
    normalize_repo_url(Some(&url))
}

/// `_host_key(repo_url, templates)`: the template of the first host that is in the URL.
fn host_key(
    repo_url: Option<&str>,
    templates: &[(&'static str, &'static str)],
) -> Option<&'static str> {
    let repo_url = repo_url.filter(|u| !u.is_empty())?;
    templates
        .iter()
        .find(|(host, _)| repo_url.contains(host))
        .map(|(_, template)| *template)
}

/// `source_url_template(repo_url)`: the template of `SOURCE_URL_TEMPLATES` whose host is in the URL.
pub fn source_url_template(repo_url: Option<&str>) -> Option<&'static str> {
    host_key(repo_url, &SOURCE_URL_TEMPLATES)
}

/// `build_nav(level, pages, titles)`: the MkDocs nav of one level of the module tree.
///
/// A module with children becomes a section whose first entry is the module's own page, so `auth.md`
/// and `auth/` show up as one item.
pub fn build_nav(
    level: &Map<String, Value>,
    pages: &IndexMap<String, String>,
    titles: &IndexMap<String, String>,
) -> Result<Vec<Yaml>, BuiltinError> {
    recursion::frame(|| {
        let mut nav = Vec::new();
        for (name, info) in level {
            let title = title_or(titles, name)
                .map(str::to_string)
                .unwrap_or_else(|| humanize(name));
            let rel = pages.get(name).filter(|r| !r.is_empty());
            let child_nav = match info.get("children") {
                Some(Value::Object(children)) => build_nav(children, pages, titles)?,
                _ => Vec::new(),
            };
            if !child_nav.is_empty() {
                let mut section = Vec::with_capacity(child_nav.len() + 1);
                if let Some(rel) = rel {
                    section.push(nav_item(&title, Yaml::Str(rel.clone())));
                }
                section.extend(child_nav);
                nav.push(nav_item(&title, Yaml::Seq(section)));
            } else if let Some(rel) = rel {
                nav.push(nav_item(&title, Yaml::Str(rel.clone())));
            }
        }
        Ok(nav)
    })
}

/// `_nav_pages(nav)`: every page path a nav names.
fn nav_pages(nav: &Yaml, found: &mut HashSet<String>) {
    match nav {
        Yaml::Str(text) => {
            found.insert(text.clone());
        }
        Yaml::Seq(items) => items.iter().for_each(|item| nav_pages(item, found)),
        Yaml::Map(pairs) => pairs.iter().for_each(|(_, value)| nav_pages(value, found)),
        _ => {}
    }
}

/// `_module_components(module_tree)`: the component ids of every module, walked with a stack as the
/// source walks it (the last level pushed comes first).
fn module_components(
    module_tree: &Map<String, Value>,
) -> Result<IndexMap<String, Vec<String>>, BuiltinError> {
    let mut components: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut stack = vec![module_tree];
    while let Some(level) = stack.pop() {
        for (name, info) in level {
            let Value::Object(info) = info else { continue };
            // `info.get("components") or []`, iterated as Python iterates it.
            let ids = match info.get("components") {
                Some(value) if truthy(value) => match value {
                    Value::Array(items) => items
                        .iter()
                        .filter_map(|c| c.as_str().map(str::to_string))
                        .collect(),
                    Value::String(text) => text.chars().map(String::from).collect(),
                    Value::Object(map) => map.keys().cloned().collect(),
                    other => {
                        return Err(BuiltinError::TypeError(format!(
                            "'{}' object is not iterable",
                            type_name(other)
                        )))
                    }
                },
                _ => Vec::new(),
            };
            components.insert(name.clone(), ids);
            if let Some(Value::Object(children)) = info.get("children") {
                stack.push(children);
            }
        }
    }
    Ok(components)
}

/// `_titled_link_text(text, titles)`: page titles instead of module names in links (`[CLI_Utilities](..)`),
/// outside fenced blocks.
fn titled_link_text(text: &str, titles: &IndexMap<String, String>) -> String {
    let mut fix = |m: &re::Match<'_>| -> String {
        let whole = m.as_str();
        let link_text = m.group(1).unwrap_or("");
        let base = pypath::basename(m.group(2).unwrap_or(""));
        let stem = pytext::slice(&base, None, Some(-3));
        let label = pytext::strip_chars(link_text, "` ");
        if label == stem || label == format!("{stem}.md") {
            if let Some(title) = titles.get(stem) {
                return whole.replacen(&format!("[{link_text}]"), &format!("[{title}]"), 1);
            }
        }
        whole.to_string()
    };
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in pytext::splitlines(text, true) {
        if FENCE_RE.match_(line).is_some() {
            in_fence = !in_fence;
        }
        if in_fence {
            out.push_str(line);
        } else {
            out.push_str(&LINK_TEXT_RE.sub_with(&mut fix, line, 0));
        }
    }
    out
}

/// `_description(text)`: the first prose paragraph after the H1, as plain text.
fn description(text: &str) -> Option<String> {
    let mut seen_h1 = false;
    let mut in_fence = false;
    let mut paragraph: Vec<&str> = Vec::new();
    for line in pytext::splitlines(text, false) {
        let stripped = pytext::strip(line);
        if FENCE_RE.match_(line).is_some() {
            in_fence = !in_fence;
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        if in_fence {
            continue;
        }
        if !seen_h1 {
            seen_h1 = stripped.starts_with("# ");
            continue;
        }
        if stripped.is_empty() {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        if NON_PROSE_RE.match_(stripped).is_some() {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        paragraph.push(stripped);
    }
    if paragraph.is_empty() {
        return None;
    }
    let plain = MD_LINK_RE.sub(r"\1", &paragraph.join(" "), 0);
    let mut plain: String = plain
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`'))
        .collect();
    if pytext::char_len(&plain) > MAX_DESCRIPTION_CHARS {
        let cut = pytext::slice(&plain, None, Some(MAX_DESCRIPTION_CHARS as i64 - 1));
        plain = format!("{}…", pytext::rsplit(cut, " ", Some(1))[0]);
    }
    Some(plain)
}

/// `_banner(info, repo_url)`: the provenance note put under the H1 of every page.
fn banner(info: &Map<String, Value>, repo_url: Option<&str>) -> Result<String, BuiltinError> {
    let commit = info.get("commit_id");
    let date = match info.get("timestamp") {
        Some(value) if truthy(value) => {
            pytext::slice(&crate::py::fmt::str_value(value), None, Some(10)).to_string()
        }
        _ => String::new(),
    };
    let model = info.get("main_model").filter(|v| truthy(v));
    let mut parts = vec!["This page was written by CodeWiki from the source code".to_string()];
    if let Some(commit) = commit.filter(|v| truthy(v)) {
        let Value::String(commit) = commit else {
            return Err(BuiltinError::TypeError(format!(
                "'{}' object is not subscriptable",
                type_name(commit)
            )));
        };
        let mut short = format!("`{}`", pytext::slice(commit, None, Some(8)));
        if let (Some(template), Some(repo)) = (host_key(repo_url, &COMMIT_URL_TEMPLATES), repo_url)
        {
            short = format!(
                "[{short}]({})",
                format_url_template(template, repo, commit, "")?
            );
        }
        parts.push(format!("at commit {short}"));
    }
    if !date.is_empty() {
        parts.push(format!("on {date}"));
    }
    if let Some(model) = model {
        parts.push(format!("with `{}`", crate::py::fmt::str_value(model)));
    }
    Ok(format!(
        "!!! info \"Generated documentation\"\n    {}. Check the code before relying on details.\n",
        parts.join(" ")
    ))
}

/// `_components_block(components, template, repo_url, commit)`: the collapsible list of the components a
/// page documents, linked to the source when the template, the URL and the commit are known.
fn components_block(
    components: &[String],
    template: Option<&str>,
    repo_url: Option<&str>,
    commit: Option<&str>,
) -> Result<String, BuiltinError> {
    if components.is_empty() {
        return Ok(String::new());
    }
    let link = match (template, repo_url, commit) {
        (Some(t), Some(r), Some(c)) if !t.is_empty() && !r.is_empty() && !c.is_empty() => {
            Some((t, r, c))
        }
        _ => None,
    };
    let mut lines = vec![format!(
        "??? abstract \"Documented components ({})\"",
        components.len()
    )];
    for component_id in components.iter().take(MAX_LISTED_COMPONENTS) {
        let (path, symbol) = component_id
            .split_once("::")
            .unwrap_or((component_id.as_str(), ""));
        let label = if symbol.is_empty() {
            format!("`{}`", pypath::basename(path))
        } else {
            format!("`{symbol}`")
        };
        match link {
            Some((template, repo, commit)) => {
                let url = format_url_template(template, repo, commit, &urlparse::quote(path, "/"))?;
                lines.push(format!("    - [{label}]({url}) — `{path}`"));
            }
            None => lines.push(format!("    - {label} — `{path}`")),
        }
    }
    if components.len() > MAX_LISTED_COMPONENTS {
        lines.push(format!(
            "    - … and {} more",
            components.len() - MAX_LISTED_COMPONENTS
        ));
    }
    Ok(format!("\n\n{}\n", lines.join("\n")))
}

/// `_insert_after_h1(text, block)`: `block` after the first H1 outside a fence, else before the text.
fn insert_after_h1(text: &str, block: &str) -> String {
    let lines = pytext::splitlines(text, true);
    let mut in_fence = false;
    for (i, line) in lines.iter().enumerate() {
        if FENCE_RE.match_(line).is_some() {
            in_fence = !in_fence;
        } else if !in_fence && line.starts_with("# ") {
            return format!(
                "{}\n{}{}",
                lines[..=i].concat(),
                block,
                lines[i + 1..].concat()
            );
        }
    }
    format!("{block}\n{text}")
}

/// `_front_matter(title, description)`: the YAML front matter of a page.
fn front_matter(title: &str, description: Option<&str>) -> String {
    let mut data = vec![(Yaml::from("title"), Yaml::from(title))];
    if let Some(description) = description.filter(|d| !d.is_empty()) {
        data.push((Yaml::from("description"), Yaml::from(description)));
    }
    format!("---\n{}---\n\n", yaml::safe_dump(&Yaml::Map(data)))
}

/// `check_output_dir(out_dir, docs_dir)`: Ok when an export to `out_dir` is safe; changes nothing.
///
/// The output must not overlap the CodeWiki docs, and an existing `<out_dir>/docs` must carry the marker
/// of a previous export.
pub fn check_output_dir(out_dir: &Path, docs_dir: &Path) -> Result<(), BuiltinError> {
    let out = pypath::resolve(out_dir);
    let source = pypath::resolve(docs_dir);
    if pypath::is_relative_to(&out, &source) || pypath::is_relative_to(&source, &out) {
        return Err(BuiltinError::ValueError(format!(
            "TechDocs output {} must be outside the CodeWiki docs {} (and must not contain them)",
            path_str(out_dir),
            path_str(docs_dir)
        )));
    }
    let out_docs = out_dir.join(DOCS_SUBDIR);
    if env::absolute(&out_docs).exists() && !env::absolute(&out_docs.join(MARKER_FILENAME)).exists()
    {
        return Err(BuiltinError::ValueError(format!(
            "{} exists and was not generated by CodeWiki; refusing to replace it",
            path_str(&out_docs)
        )));
    }
    Ok(())
}

/// `_prepare_out_docs(out_dir, docs_dir)`: an empty `<out_dir>/docs` with the marker, after the checks.
fn prepare_out_docs(out_dir: &Path, docs_dir: &Path) -> Result<PathBuf, AnyError> {
    check_output_dir(out_dir, docs_dir)?;
    let out_docs = out_dir.join(DOCS_SUBDIR);
    if env::absolute(&out_docs).exists() {
        pyfs::rmtree(&out_docs, false)?;
    }
    pyfs::makedirs(&out_docs, false)?;
    pyfs::write_text(
        &out_docs.join(MARKER_FILENAME),
        "Generated by codewiki; replaced on every run.\n",
    )?;
    Ok(out_docs)
}

/// Copies the images of `docs_dir` (outside `temp/` and hidden folders) to the same place under `out_docs`.
fn copy_assets(docs_dir: &Path, out_docs: &Path) -> Result<(), AnyError> {
    let mut failure: Option<AnyError> = None;
    pyfs::walk(docs_dir, false, &mut |root, dirs, files| {
        if failure.is_some() {
            dirs.clear();
            return;
        }
        dirs.retain(|d| d != TEMP_DIR && !d.starts_with('.'));
        for name in files {
            let suffix = pypath::suffix(&pypath::from_text(name)).to_lowercase();
            if !ASSET_EXTENSIONS.contains(&suffix.as_str()) {
                continue;
            }
            let source = root.join(pypath::from_text(name));
            let copied = pypath::relative_to(&source, docs_dir)
                .map_err(AnyError::from)
                .and_then(|rel| {
                    let target = out_docs.join(rel);
                    if let Some(parent) = target.parent() {
                        pyfs::makedirs(parent, true)?;
                    }
                    pyfs::copyfile(&source, &target)?;
                    Ok(())
                });
            if let Err(e) = copied {
                failure = Some(e);
                dirs.clear();
                return;
            }
        }
    });
    failure.map_or(Ok(()), Err)
}

/// `generate_techdocs(docs_dir, out_dir, site_name=None, repo_url=None, source_template=None)`.
pub fn generate_techdocs(
    docs_dir: &Path,
    out_dir: &Path,
    site_name: Option<&str>,
    repo_url: Option<&str>,
    source_template: Option<&str>,
) -> Result<TechDocsResult, AnyError> {
    let docs_text = path_str(docs_dir);
    let module_tree = load_module_tree(&docs_text);
    let pages = list_doc_files(&docs_text, Some(&module_tree));
    if pages.is_empty() {
        return Err(OsError::with_message(
            OsErrorClass::FileNotFoundError,
            format!("No CodeWiki pages found in {docs_text}"),
        )
        .into());
    }

    let metadata = load_metadata(docs_dir);
    let info = match metadata.get("generation_info") {
        Some(Value::Object(map)) => map.clone(),
        Some(value) if truthy(value) => {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'get'",
                type_name(value)
            ))
            .into())
        }
        _ => Map::new(),
    };
    let commit = info
        .get("commit_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let info_repo_path = info.get("repo_path").and_then(Value::as_str);
    let given_url = repo_url.filter(|u| !u.is_empty());
    let repo_url = normalize_repo_url(given_url)
        .filter(|u| !u.is_empty())
        .or_else(|| given_url.map(str::to_string))
        .or_else(|| detect_repo_url(info_repo_path))
        // docs checked in to the repository
        .or_else(|| detect_repo_url(Some(&docs_text)));
    let repo_url = repo_url.as_deref();
    let source_template = source_template
        .filter(|t| !t.is_empty())
        .or_else(|| source_url_template(repo_url));
    let site_name = match site_name.filter(|n| !n.is_empty()) {
        Some(name) => name.to_string(),
        None => {
            // `str(info.get("repo_path") or "")`
            let repo_path = match info.get("repo_path") {
                Some(value) if truthy(value) => crate::py::fmt::str_value(value),
                _ => String::new(),
            };
            let base = pypath::basename(pytext::rstrip_chars(&repo_path, "/"));
            if base.is_empty() {
                "Code Wiki".to_string()
            } else {
                base
            }
        }
    };

    let out_pages: IndexMap<String, String> = pages
        .iter()
        .map(|(stem, rel)| (stem.clone(), out_relpath(stem, rel)))
        .collect();
    let mut titles = extract_page_titles(&docs_text, &module_tree);
    for (stem, rel) in &pages {
        // pages outside the module tree
        if !titles.contains_key(stem) {
            if let Some(title) = first_h1(&path_str(&docs_dir.join(pypath::from_text(rel))))
                .filter(|t| !t.is_empty())
            {
                titles.insert(stem.clone(), title);
            }
        }
    }
    let components = module_components(&module_tree)?;
    let banner = banner(&info, repo_url)?;

    let out_docs = prepare_out_docs(out_dir, docs_dir)?;

    let mut overview_description = None;
    for (stem, rel) in &pages {
        let out_rel = &out_pages[stem];
        let text = pyfs::read_text(&docs_dir.join(pypath::from_text(rel)), Errors::Strict)?;
        let text = titled_link_text(&text, &titles);
        let text = rewrite_page_links(&text, out_rel, &out_pages);
        let page_description = description(&text);
        if stem == OVERVIEW_STEM {
            overview_description = page_description.clone();
        }
        let text = insert_after_h1(&text, &banner);
        let block = components_block(
            components.get(stem).map(Vec::as_slice).unwrap_or(&[]),
            source_template,
            repo_url,
            commit.as_deref(),
        )?;
        let text = format!("{}{}", pytext::rstrip_chars(&text, "\n"), block);
        let title = title_or(&titles, stem)
            .map(str::to_string)
            .unwrap_or_else(|| humanize(stem));
        let target = out_docs.join(pypath::from_text(out_rel));
        if let Some(parent) = target.parent() {
            pyfs::makedirs(parent, true)?;
        }
        pyfs::write_text(
            &target,
            &format!(
                "{}{}\n",
                front_matter(&title, page_description.as_deref()),
                text
            ),
        )?;
    }

    copy_assets(docs_dir, &out_docs)?;

    let nav_titles = nav_titles(&titles);
    let mut nav: Vec<Yaml> = Vec::new();
    if out_pages.contains_key(OVERVIEW_STEM) {
        nav.push(nav_item(
            title_or(&nav_titles, OVERVIEW_STEM).unwrap_or("Overview"),
            Yaml::from(INDEX_FILENAME),
        ));
    }
    nav.extend(build_nav(&module_tree, &out_pages, &nav_titles)?);
    let mut in_nav = HashSet::new();
    nav.iter().for_each(|item| nav_pages(item, &mut in_nav));
    let mut sorted_pages: Vec<(&String, &String)> = out_pages.iter().collect();
    sorted_pages.sort_by(|a, b| a.cmp(b));
    for (stem, rel) in sorted_pages {
        if !in_nav.contains(rel) {
            let title = title_or(&nav_titles, stem)
                .map(str::to_string)
                .unwrap_or_else(|| humanize(stem));
            nav.push(nav_item(&title, Yaml::Str(rel.clone())));
        }
    }

    let mut config: Vec<(Yaml, Yaml)> = vec![(Yaml::from("site_name"), Yaml::Str(site_name))];
    if let Some(description) = overview_description.filter(|d| !d.is_empty()) {
        config.push((Yaml::from("site_description"), Yaml::Str(description)));
    }
    if let Some(url) = repo_url.filter(|u| !u.is_empty()) {
        config.push((Yaml::from("repo_url"), Yaml::from(url)));
    }
    // generated pages are not edited by hand
    config.push((Yaml::from("edit_uri"), Yaml::from("")));
    config.push((Yaml::from("docs_dir"), Yaml::from(DOCS_SUBDIR)));
    config.push((Yaml::from("nav"), Yaml::Seq(nav)));
    config.push((
        Yaml::from("plugins"),
        Yaml::Seq(vec![Yaml::from("techdocs-core")]),
    ));
    let mkdocs_yml = yaml::safe_dump(&Yaml::Map(config));
    pyfs::write_text(
        &out_dir.join(MKDOCS_FILENAME),
        &format!("{mkdocs_yml}{MERMAID_FENCES}"),
    )?;

    Ok(TechDocsResult {
        out_dir: out_dir.to_path_buf(),
        pages: pages.len(),
        commit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const REPO: &str = "https://github.com/acme/shop";

    fn titles(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => unreachable!("the test gives an object"),
        }
    }

    #[test]
    fn test_normalize_repo_url() {
        let cases: [(Option<&str>, Option<&str>); 7] = [
            (
                Some("git@github.com:acme/shop.git"),
                Some("https://github.com/acme/shop"),
            ),
            (
                Some("ssh://git@gitlab.example.com:2222/team/shop.git"),
                Some("https://gitlab.example.com/team/shop"),
            ),
            (
                Some("https://user:token@github.com/acme/shop.git"),
                Some("https://github.com/acme/shop"),
            ),
            (
                Some("https://github.com/acme/shop/"),
                Some("https://github.com/acme/shop"),
            ),
            (Some("/srv/git/shop.git"), None),
            (None, None),
            (Some(""), None),
        ];
        for (url, expected) in cases {
            assert_eq!(normalize_repo_url(url).as_deref(), expected, "case {url:?}");
        }
    }

    #[test]
    fn test_description_takes_the_first_prose_paragraph() {
        assert_eq!(
            description(
                "# Authentication\n\n- a bullet\n\nHandles users. Sub-page: [Login](auth/login.md).\nBack to [Shop](index.md).\n"
            )
            .as_deref(),
            Some("Handles users. Sub-page: Login. Back to Shop.")
        );
        assert_eq!(
            description(
                "# Shop\n\n**Shop** sells things. See [Authentication](auth.md) and [Billing](billing.md).\n\n```mermaid\ngraph TD\n```\n"
            )
            .as_deref(),
            Some("Shop sells things. See Authentication and Billing.")
        );
        // A heading inside a fence is not the H1; a long paragraph is cut at a space.
        let long = format!(
            "intro\n```\n# not h1\n```\n# Title\n| a | b |\n\n{}\n\nnext",
            "word_x ".repeat(40)
        );
        assert_eq!(
            description(&long),
            Some(format!("{}…", vec!["wordx"; 26].join(" ")))
        );
        assert_eq!(description("# T\n\n```py\ncode\n```\n"), None);
        assert_eq!(
            description("# T\n\nfirst `line`\n```\nx\n```\n").as_deref(),
            Some("first line")
        );
        assert_eq!(description("no heading\n\ntext\n"), None);
    }

    #[test]
    fn test_titled_link_text_skips_fences() {
        let titles = titles(&[("auth", "Authentication"), ("billing", "Billing `x`")]);
        let text = "See [auth](auth.md) and [`billing.md`](../billing.md#x) and [other](other.md).\n```\n[auth](auth.md)\n```\n[auth](auth.md)\n";
        assert_eq!(
            titled_link_text(text, &titles),
            "See [Authentication](auth.md) and [Billing `x`](../billing.md#x) and [other](other.md).\n```\n[auth](auth.md)\n```\n[Authentication](auth.md)\n"
        );
    }

    #[test]
    fn test_banner_and_components_block_text() {
        let info = object(serde_json::json!({
            "timestamp": "2026-11-01T10:00:00+00:00",
            "main_model": "test-model",
            "commit_id": COMMIT,
        }));
        assert_eq!(
            banner(&info, Some(REPO)).unwrap(),
            format!(
                "!!! info \"Generated documentation\"\n    This page was written by CodeWiki from the source code at commit [`01234567`]({REPO}/commit/{COMMIT}) on 2026-11-01 with `test-model`. Check the code before relying on details.\n"
            )
        );
        let info = object(serde_json::json!({"timestamp": 20261101, "commit_id": "abc"}));
        assert_eq!(
            banner(&info, Some("https://example.org/x")).unwrap(),
            "!!! info \"Generated documentation\"\n    This page was written by CodeWiki from the source code at commit `abc` on 20261101. Check the code before relying on details.\n"
        );
        assert_eq!(
            banner(&Map::new(), None).unwrap(),
            "!!! info \"Generated documentation\"\n    This page was written by CodeWiki from the source code. Check the code before relying on details.\n"
        );
        let err = banner(&object(serde_json::json!({"commit_id": 5})), None).unwrap_err();
        assert_eq!(
            err,
            BuiltinError::TypeError("'int' object is not subscriptable".to_string())
        );

        let ids: Vec<String> = ["src/auth.py::Auth", "src/a b.py", "x::"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            components_block(&ids, source_url_template(Some("https://gitlab.com/a/b")), Some("https://gitlab.com/a/b"), Some("c0ffee"))
                .unwrap(),
            "\n\n??? abstract \"Documented components (3)\"\n    - [`Auth`](https://gitlab.com/a/b/-/blob/c0ffee/src/auth.py) — `src/auth.py`\n    - [`a b.py`](https://gitlab.com/a/b/-/blob/c0ffee/src/a%20b.py) — `src/a b.py`\n    - [`x`](https://gitlab.com/a/b/-/blob/c0ffee/x) — `x`\n"
        );
        assert_eq!(
            components_block(&ids[..1], None, None, None).unwrap(),
            "\n\n??? abstract \"Documented components (1)\"\n    - `Auth` — `src/auth.py`\n"
        );
        let many: Vec<String> = (0..52).map(|i| format!("f{i}.py")).collect();
        assert!(components_block(&many, None, None, None)
            .unwrap()
            .ends_with("    - `f49.py` — `f49.py`\n    - … and 2 more\n"));
        assert_eq!(components_block(&[], None, None, None).unwrap(), "");

        assert_eq!(
            insert_after_h1("```\n# no\n```\n# Yes\nbody\n", "B\n"),
            "```\n# no\n```\n# Yes\n\nB\nbody\n"
        );
        assert_eq!(insert_after_h1("no heading\n", "B\n"), "B\n\nno heading\n");
    }

    #[test]
    fn test_format_url_template_errors() {
        let format = |t: &str| format_url_template(t, "R", "F", "P");
        assert_eq!(format("{repo}/blob/{ref}/{path}").unwrap(), "R/blob/F/P");
        assert_eq!(format("{{x}}/{path}").unwrap(), "{x}/P");
        assert_eq!(
            format("{repo}/{bogus}").unwrap_err(),
            BuiltinError::KeyError("bogus".to_string())
        );
        assert_eq!(format("{repo}/{bogus}").unwrap_err().to_string(), "'bogus'");
        assert_eq!(
            format("{foo.bar}").unwrap_err(),
            BuiltinError::KeyError("foo".to_string())
        );
        let value_error = |m: &str| BuiltinError::ValueError(m.to_string());
        assert_eq!(
            format("{repo}}").unwrap_err(),
            value_error("Single '}' encountered in format string")
        );
        assert_eq!(
            format("{repo}{").unwrap_err(),
            value_error("Single '{' encountered in format string")
        );
        assert_eq!(
            format("{repo").unwrap_err(),
            value_error("expected '}' before end of string")
        );
        let index_error = |m: &str| BuiltinError::IndexError(m.to_string());
        assert_eq!(
            format("{}").unwrap_err(),
            index_error("Replacement index 0 out of range for positional args tuple")
        );
        assert_eq!(
            format("{3}").unwrap_err(),
            index_error("Replacement index 3 out of range for positional args tuple")
        );
    }

    #[test]
    fn test_build_nav_sections_and_module_components() {
        let tree = object(serde_json::json!({
            "auth": {"components": ["src/auth.py::Auth"], "children": {
                "login": {"components": ["src/login.py::LoginForm"], "children": {}}
            }},
            "billing": {"components": "ab", "children": {}},
            "empty": {"children": {}},
        }));
        let pages = titles(&[
            ("auth", "auth.md"),
            ("login", "auth/login.md"),
            ("billing", "billing.md"),
        ]);
        let nav = build_nav(&tree, &pages, &titles(&[("auth", "Authentication")])).unwrap();
        let item = |k: &str, v: Yaml| nav_item(k, v);
        assert_eq!(
            nav,
            vec![
                item(
                    "Authentication",
                    Yaml::Seq(vec![
                        item("Authentication", Yaml::from("auth.md")),
                        item("login", Yaml::from("auth/login.md"))
                    ])
                ),
                item("billing", Yaml::from("billing.md")),
            ]
        );
        let components = module_components(&tree).unwrap();
        let names: Vec<&str> = components.keys().map(String::as_str).collect();
        assert_eq!(names, ["auth", "billing", "empty", "login"]);
        assert_eq!(components["billing"], ["a", "b"]);
        let bad = object(serde_json::json!({"m": {"components": 3}}));
        assert_eq!(
            module_components(&bad).unwrap_err(),
            BuiltinError::TypeError("'int' object is not iterable".to_string())
        );
    }
}
