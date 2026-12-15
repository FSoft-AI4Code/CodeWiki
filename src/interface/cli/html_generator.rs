//! `codewiki/cli/html_generator.py`: the one-file HTML viewer (`index.html`) and its icon, and the
//! repository's name, URL and GitHub Pages URL.
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::deps::git::Repo;
use crate::docgen::doc_layout::doc_path_map;
use crate::docgen::language::language_tag;
use crate::docgen::module_naming::extract_page_titles;
use crate::interface::cli::utils::errors::CodeWikiError;
use crate::interface::cli::utils::fs::{safe_read, safe_write};
use crate::py::datetime::DateTime;
use crate::py::exceptions::{AnyError, BuiltinError, OsError};
use crate::py::json::{dumps, loads, DumpOptions};
use crate::py::path::{from_text, name, posix, pure, resolve, to_text};

/// The viewer template built into the program (the package's `templates/github_pages/`).
const BUILTIN_TEMPLATE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/templates/github_pages/viewer_template.html"
));
/// The icon built into the program, written next to `index.html`.
const BUILTIN_ICON: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/templates/github_pages/codewiki-icon.png"
));

const TEMPLATE_NAME: &str = "viewer_template.html";
const ICON_NAME: &str = "codewiki-icon.png";
/// What `_build_info_content` puts between two rows.
const ROW_JOINER: &str = "\n                ";

/// What `detect_repository_info` returns (a dict with these three keys in Python).
#[derive(Debug, Clone, PartialEq)]
pub struct RepositoryInfo {
    /// The folder name of the repository.
    pub name: String,
    /// The origin URL, cleaned; None without a remote or a repository.
    pub url: Option<String>,
    /// `https://<owner>.github.io/<repo>/` for a github.com URL.
    pub github_pages_url: Option<String>,
}

/// The keyword arguments of `HTMLGenerator.generate` that have a default (all None).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HtmlGenerateOptions {
    pub module_tree: Option<Map<String, Value>>,
    pub repository_url: Option<String>,
    /// Taken and not used, as in the source.
    pub github_pages_url: Option<String>,
    pub config: Option<Map<String, Value>>,
    pub docs_dir: Option<PathBuf>,
    pub metadata: Option<Map<String, Value>>,
}

/// `HTMLGenerator`: writes the one-file HTML viewer (`index.html`) and its icon.
pub struct HTMLGenerator {
    /// None: the template built into the program.
    template_dir: Option<PathBuf>,
}

impl HTMLGenerator {
    /// `HTMLGenerator(template_dir=None)`: None is the built-in template; Some reads
    /// `viewer_template.html` (and `codewiki-icon.png`) from that folder.
    pub fn new(template_dir: Option<&Path>) -> HTMLGenerator {
        HTMLGenerator {
            template_dir: template_dir.map(|dir| from_text(&pure(&to_text(dir)))),
        }
    }

    /// `_escape_html(text)`: `&` `<` `>` `"` `'` -> `&amp;` `&lt;` `&gt;` `&quot;` `&#39;`.
    pub fn escape_html(&self, text: &str) -> String {
        escape_html(text)
    }

    /// `detect_repository_info(repo_path)`: never fails (every git error is swallowed).
    pub fn detect_repository_info(&self, repo_path: &Path) -> RepositoryInfo {
        let mut info = RepositoryInfo {
            name: name(repo_path),
            url: None,
            github_pages_url: None,
        };
        if let Some(raw) = origin_url(repo_path) {
            let (url, pages) = clean_remote_url(&raw);
            info.url = Some(url);
            info.github_pages_url = pages;
        }
        info
    }
}

/// The URL of the `origin` remote of the repository at `repo_path` (no search of parent folders);
/// None for no repository, no remote, no origin or an origin without a URL.
fn origin_url(repo_path: &Path) -> Option<String> {
    let repo = Repo::open(repo_path, false).ok()?;
    let remotes = repo.remotes().ok()?;
    if remotes.is_empty() {
        return None;
    }
    let origin = remotes.get("origin").ok()?;
    origin.url().ok().map(str::to_string)
}

/// The text part of `detect_repository_info`: the cleaned URL and, for github.com, the Pages URL.
fn clean_remote_url(raw: &str) -> (String, Option<String>) {
    let mut url = raw.to_string();
    if url.starts_with("git@github.com:") {
        url = url.replace("git@github.com:", "https://github.com/");
    }
    let url = url.trim_end_matches('/').replace(".git", "");
    let mut pages = None;
    if url.contains("github.com") {
        let parts: Vec<&str> = url.split('/').collect();
        if parts.len() >= 2 {
            let owner = parts[parts.len() - 2];
            let repo = parts[parts.len() - 1];
            pages = Some(format!("https://{owner}.github.io/{repo}/"));
        }
    }
    (url, pages)
}

/// `_escape_html`, `&` first.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// `type(v).__name__` of a value read from JSON.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_i64() || n.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python's truth test of a value read from JSON.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else {
                n.as_f64().is_some_and(|x| x != 0.0)
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `AttributeError: '<type>' object has no attribute '<attr>'`.
fn no_attribute(v: &Value, attr: &str) -> AnyError {
    BuiltinError::AttributeError(format!(
        "'{}' object has no attribute '{attr}'",
        type_name(v)
    ))
    .into()
}

/// `v.get(...)` on a value that must be a dict: the map, or Python's AttributeError.
fn as_dict<'a>(v: &'a Value) -> Result<&'a Map<String, Value>, AnyError> {
    v.as_object().ok_or_else(|| no_attribute(v, "get"))
}

/// `Path.exists()` of Python 3.12: false for ENOENT, ENOTDIR, EBADF and ELOOP, the OSError otherwise.
fn path_exists(p: &Path) -> Result<bool, OsError> {
    match std::fs::metadata(crate::py::env::absolute(p)) {
        Ok(_) => Ok(true),
        Err(e) => match e.raw_os_error() {
            Some(2) | Some(20) | Some(9) | Some(40) => Ok(false),
            None if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err(OsError::from_io(&e, Some(p))),
        },
    }
}

/// `f"{v:,}"` of a value read from JSON.
fn comma_format(v: &Value) -> Result<String, AnyError> {
    match v {
        Value::Bool(b) => Ok(if *b { "1" } else { "0" }.to_string()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(crate::py::fmt::int_commas(i))
            } else if let Some(u) = n.as_u64() {
                Ok(group_digits(&u.to_string()))
            } else {
                Ok(float_commas(n.as_f64().unwrap_or(f64::NAN)))
            }
        }
        Value::String(_) => {
            Err(BuiltinError::ValueError("Cannot specify ',' with 's'.".to_string()).into())
        }
        other => Err(BuiltinError::TypeError(format!(
            "unsupported format string passed to {}.__format__",
            type_name(other)
        ))
        .into()),
    }
}

/// `format(x, ",")` of a float: `repr(x)` with the digits before the `.` grouped (no exponent form).
fn float_commas(x: f64) -> String {
    let text = crate::py::fmt::float_repr(x);
    if text.contains('e') || !x.is_finite() {
        return text;
    }
    let (sign, body) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.as_str()),
    };
    match body.split_once('.') {
        Some((whole, fraction)) => format!("{sign}{}.{fraction}", group_digits(whole)),
        None => format!("{sign}{}", group_digits(body)),
    }
}

/// `1234567` -> `1,234,567` (ASCII digits only).
fn group_digits(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// One `info-row` div.
fn info_row(label: &str, value: &str) -> String {
    format!("<div class=\"info-row\"><strong>{label}:</strong> {value}</div>")
}

/// The `Commit` row's value: `info["commit_id"][:8]`.
fn commit_short(v: &Value) -> Result<String, AnyError> {
    match v {
        Value::String(s) => Ok(crate::py::text::slice(s, None, Some(8)).to_string()),
        Value::Array(items) => {
            let head: Vec<Value> = items.iter().take(8).cloned().collect();
            Ok(crate::py::fmt::repr_value(&Value::Array(head)))
        }
        Value::Object(_) => Err(BuiltinError::KeyError("slice(None, 8, None)".to_string()).into()),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not subscriptable",
            type_name(other)
        ))
        .into()),
    }
}

/// The `Generated` row's date, or None when the text is no ISO date (the row is dropped).
fn generated_date(v: &Value) -> Option<String> {
    let text = v.as_str()?;
    let dt = DateTime::fromisoformat(&text.replace('Z', "+00:00")).ok()?;
    Some(dt.strftime("%Y-%m-%d"))
}

impl HTMLGenerator {
    /// `_build_info_content(metadata)`: the `info-row` divs (Model, Generated, Commit, Components,
    /// Max Depth) joined by "\n" + 16 spaces; "" for no or falsy metadata or generation_info.
    pub fn build_info_content(&self, metadata: Option<&Value>) -> Result<String, AnyError> {
        let metadata = match metadata {
            Some(m) if truthy(m) => as_dict(m)?,
            _ => return Ok(String::new()),
        };
        let info = match metadata.get("generation_info") {
            Some(info) if truthy(info) => as_dict(info)?,
            _ => return Ok(String::new()),
        };
        let empty = Value::Object(Map::new());
        let stats = metadata.get("statistics").unwrap_or(&empty);

        let mut rows: Vec<String> = Vec::new();

        if let Some(model) = info.get("main_model").filter(|v| truthy(v)) {
            let text = model
                .as_str()
                .ok_or_else(|| no_attribute(model, "replace"))?;
            rows.push(info_row("Model", &escape_html(text)));
        }

        if let Some(timestamp) = info.get("timestamp").filter(|v| truthy(v)) {
            if let Some(date) = generated_date(timestamp) {
                rows.push(info_row("Generated", &date));
            }
        }

        if let Some(commit_id) = info.get("commit_id").filter(|v| truthy(v)) {
            rows.push(info_row("Commit", &commit_short(commit_id)?));
        }

        let stats = as_dict(stats)?;
        if let Some(total) = stats.get("total_components").filter(|v| truthy(v)) {
            rows.push(info_row("Components", &comma_format(total)?));
        }

        if let Some(depth) = stats.get("max_depth").filter(|v| truthy(v)) {
            rows.push(info_row("Max Depth", &crate::py::fmt::str_value(depth)));
        }

        Ok(rows.join(ROW_JOINER))
    }
}

impl HTMLGenerator {
    /// `load_module_tree(docs_dir)`: the JSON value of `<docs_dir>/module_tree.json`, of any JSON type;
    /// the one-module fallback when the file is missing.
    pub fn load_module_tree(&self, docs_dir: &Path) -> Result<Value, AnyError> {
        let module_tree_path = docs_dir.join("module_tree.json");
        if !path_exists(&module_tree_path)? {
            let mut overview = Map::new();
            overview.insert(
                "description".to_string(),
                Value::String("Repository overview".to_string()),
            );
            overview.insert("components".to_string(), Value::Array(Vec::new()));
            overview.insert("children".to_string(), Value::Object(Map::new()));
            let mut tree = Map::new();
            tree.insert("Overview".to_string(), Value::Object(overview));
            return Ok(Value::Object(tree));
        }
        let fail = |e: &dyn std::fmt::Display| -> AnyError {
            CodeWikiError::FileSystem(format!("Failed to load module tree: {e}")).into()
        };
        let content = safe_read(&module_tree_path).map_err(|e| fail(&e))?;
        loads(&content).map_err(|e| fail(&e))
    }

    /// `load_metadata(docs_dir)`: the JSON value of `<docs_dir>/metadata.json` (any type but `null`);
    /// None when the file is missing, cannot be read or parsed, or holds `null`.
    pub fn load_metadata(&self, docs_dir: &Path) -> Result<Option<Value>, AnyError> {
        let metadata_path = docs_dir.join("metadata.json");
        if !path_exists(&metadata_path)? {
            return Ok(None);
        }
        let value = safe_read(&metadata_path)
            .ok()
            .and_then(|content| loads(&content).ok());
        Ok(value.filter(|v| !v.is_null()))
    }

    /// `generate(output_path, title, ..)`: fills the template and writes it to `output_path` (the parent
    /// folders are made), and the icon next to it.
    pub fn generate(
        &self,
        output_path: &Path,
        title: &str,
        options: HtmlGenerateOptions,
    ) -> Result<(), AnyError> {
        let HtmlGenerateOptions {
            module_tree,
            repository_url,
            github_pages_url: _,
            config,
            docs_dir,
            metadata,
        } = options;
        let mut module_tree: Option<Value> = module_tree.map(Value::Object);
        let mut metadata: Option<Value> = metadata.map(Value::Object);

        // Auto-load module_tree and metadata from docs_dir if not provided.
        if let Some(dir) = &docs_dir {
            if module_tree.is_none() {
                module_tree = Some(self.load_module_tree(dir)?);
            }
            if metadata.is_none() {
                metadata = self.load_metadata(dir)?;
            }
        }
        let module_tree = match module_tree {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(tree) => tree,
        };
        let config = Value::Object(config.unwrap_or_default());

        let template_content = self.read_template()?;

        let info_content = self.build_info_content(metadata.as_ref())?;
        let show_info = if info_content.is_empty() {
            "none"
        } else {
            "block"
        };

        let repo_link = match repository_url.as_deref().filter(|u| !u.is_empty()) {
            Some(url) => format!(
                "<a href=\"{url}\" class=\"repo-link\" target=\"_blank\">🔗 View Repository</a>"
            ),
            None => String::new(),
        };

        // pathlib's parent of the output, as text.
        let parent_text = pure(&posix::dirname(&pure(&to_text(output_path))));
        let docs_text = docs_dir.as_deref().map(|dir| pure(&to_text(dir)));
        let docs_base_path = match (&docs_dir, &docs_text) {
            (Some(dir), Some(text)) if *text != parent_text => pure(&name(dir)),
            _ => String::new(),
        };

        let config_json = dumps(&config, &DumpOptions::indent(2));
        let module_tree_json = dumps(&module_tree, &DumpOptions::indent(2));
        let metadata_json = match &metadata {
            Some(m) if truthy(m) => dumps(m, &DumpOptions::indent(2)),
            _ => "null".to_string(),
        };

        // `((metadata or {}).get("generation_info") or {}).get("language")`
        let language: Option<&Value> = metadata
            .as_ref()
            .filter(|m| truthy(m))
            .and_then(Value::as_object)
            .and_then(|m| m.get("generation_info"))
            .filter(|info| truthy(info))
            .and_then(Value::as_object)
            .and_then(|info| info.get("language"));
        let language_truthy = language.is_some_and(truthy);

        // The helpers skip a tree that is not a dict.
        let empty_tree = Map::new();
        let tree_map = module_tree.as_object().unwrap_or(&empty_tree);

        let mut page_titles = Map::new();
        if let (true, Some(text)) = (language_truthy, &docs_text) {
            for (key, title) in extract_page_titles(text, tree_map) {
                page_titles.insert(key, Value::String(title));
            }
        }
        let page_titles_json = embed_json(page_titles);

        let mut doc_paths = Map::new();
        if let Some(text) = &docs_text {
            for (key, path) in doc_path_map(text, Some(tree_map)) {
                doc_paths.insert(key, Value::String(path));
            }
        }
        let doc_paths_json = embed_json(doc_paths);

        let html_lang = match language {
            Some(Value::String(s)) if !s.is_empty() => language_tag(Some(s)),
            Some(v) if truthy(v) => return Err(no_attribute(v, "strip")),
            _ => language_tag(None),
        };

        let replacements: [(&str, String); 11] = [
            ("{{TITLE}}", escape_html(title)),
            ("{{HTML_LANG}}", html_lang),
            ("{{PAGE_TITLES_JSON}}", page_titles_json),
            ("{{DOC_PATHS_JSON}}", doc_paths_json),
            ("{{REPO_LINK}}", repo_link),
            ("{{SHOW_INFO}}", show_info.to_string()),
            ("{{INFO_CONTENT}}", info_content),
            ("{{CONFIG_JSON}}", config_json),
            ("{{MODULE_TREE_JSON}}", module_tree_json),
            ("{{METADATA_JSON}}", metadata_json),
            ("{{DOCS_BASE_PATH}}", docs_base_path),
        ];
        let mut html_content = template_content;
        for (placeholder, value) in &replacements {
            html_content = html_content.replace(placeholder, value);
        }

        // Write output.
        let parent = from_text(&parent_text);
        crate::py::fs::makedirs(&parent, true)?;
        safe_write(output_path, &html_content)?;

        // Keep the branded viewer self-contained when it is published elsewhere.
        let icon_output_path = parent.join(ICON_NAME);
        match &self.template_dir {
            None => crate::py::fs::write_bytes(&icon_output_path, BUILTIN_ICON)?,
            Some(dir) => {
                let icon_path = dir.join(ICON_NAME);
                if path_exists(&icon_path)? && resolve(&icon_path) != resolve(&icon_output_path) {
                    crate::py::fs::copyfile(&icon_path, &icon_output_path)?;
                }
            }
        }
        Ok(())
    }

    /// The template's text: the built-in one, or `<template_dir>/viewer_template.html`.
    fn read_template(&self) -> Result<String, AnyError> {
        let Some(dir) = &self.template_dir else {
            return Ok(BUILTIN_TEMPLATE.to_string());
        };
        let template_path = dir.join(TEMPLATE_NAME);
        if !path_exists(&template_path)? {
            return Err(CodeWikiError::FileSystem(format!(
                "Template not found: {}",
                pure(&to_text(&template_path))
            ))
            .into());
        }
        Ok(safe_read(&template_path)?)
    }
}

/// `json.dumps(m, ensure_ascii=False).replace("</", "<\\/")`.
fn embed_json(map: Map<String, Value>) -> String {
    dumps(&Value::Object(map), &DumpOptions::default().unicode()).replace("</", "<\\/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn gen() -> HTMLGenerator {
        HTMLGenerator::new(None)
    }

    fn info(metadata: Value) -> Result<String, AnyError> {
        gen().build_info_content(Some(&metadata))
    }

    fn err_text(r: Result<String, AnyError>) -> String {
        match r {
            Ok(s) => panic!("expected an error, got {s:?}"),
            Err(e) => format!("{}: {}", e.class_name(), e),
        }
    }

    #[test]
    fn test_escape_html_replaces_the_five_characters() {
        let g = gen();
        assert_eq!(
            g.escape_html("a & b < c > d \" e ' f"),
            "a &amp; b &lt; c &gt; d &quot; e &#39; f"
        );
        assert_eq!(g.escape_html("&lt;"), "&amp;lt;");
        assert_eq!(g.escape_html("plain"), "plain");
    }

    #[test]
    fn test_build_info_content_rows_and_falsy_cases() {
        let g = gen();
        assert_eq!(g.build_info_content(None).unwrap(), "");
        assert_eq!(info(json!({})).unwrap(), "");
        assert_eq!(info(json!({"generation_info": {}})).unwrap(), "");
        assert_eq!(info(json!({"generation_info": null})).unwrap(), "");
        assert_eq!(info(json!(0)).unwrap(), "");
        assert_eq!(info(json!("")).unwrap(), "");

        let metadata = json!({
            "generation_info": {
                "main_model": "gpt<4>",
                "timestamp": "2024-01-02T03:04:05Z",
                "commit_id": "0123456789abcdef",
            },
            "statistics": {"total_components": 1234567, "max_depth": 3},
        });
        let expected = [
            "<div class=\"info-row\"><strong>Model:</strong> gpt&lt;4&gt;</div>",
            "<div class=\"info-row\"><strong>Generated:</strong> 2024-01-02</div>",
            "<div class=\"info-row\"><strong>Commit:</strong> 01234567</div>",
            "<div class=\"info-row\"><strong>Components:</strong> 1,234,567</div>",
            "<div class=\"info-row\"><strong>Max Depth:</strong> 3</div>",
        ]
        .join("\n                ");
        assert_eq!(info(metadata).unwrap(), expected);

        // A bad timestamp drops the row; a list commit id is its repr; statistics missing is {}.
        let metadata = json!({
            "generation_info": {"timestamp": "bad", "commit_id": [1, 2, "a"], "main_model": ""},
        });
        assert_eq!(
            info(metadata).unwrap(),
            "<div class=\"info-row\"><strong>Commit:</strong> [1, 2, 'a']</div>"
        );

        // Week dates and a non-string timestamp; max_depth as str() gives it.
        let metadata = json!({
            "generation_info": {"timestamp": "2024-W01-1"},
            "statistics": {"max_depth": {"a": 1.0}, "total_components": 0},
        });
        assert_eq!(
            info(metadata).unwrap(),
            "<div class=\"info-row\"><strong>Generated:</strong> 2024-01-01</div>\n                \
             <div class=\"info-row\"><strong>Max Depth:</strong> {'a': 1.0}</div>"
        );
        let metadata = json!({"generation_info": {"timestamp": 5}});
        assert_eq!(info(metadata).unwrap(), "");
    }

    #[test]
    fn test_build_info_content_type_errors() {
        assert_eq!(
            err_text(info(json!([1]))),
            "AttributeError: 'list' object has no attribute 'get'"
        );
        assert_eq!(
            err_text(info(json!({"generation_info": "x"}))),
            "AttributeError: 'str' object has no attribute 'get'"
        );
        assert_eq!(
            err_text(info(json!({"generation_info": {"main_model": 5}}))),
            "AttributeError: 'int' object has no attribute 'replace'"
        );
        assert_eq!(
            err_text(info(json!({"generation_info": {"commit_id": 5}}))),
            "TypeError: 'int' object is not subscriptable"
        );
        assert_eq!(
            err_text(info(json!({"generation_info": {"commit_id": {"a": 1}}}))),
            "KeyError: 'slice(None, 8, None)'"
        );
        assert_eq!(
            err_text(info(
                json!({"generation_info": {"x": 1}, "statistics": null})
            )),
            "AttributeError: 'NoneType' object has no attribute 'get'"
        );
        assert_eq!(
            err_text(info(
                json!({"generation_info": {"x": 1}, "statistics": {"total_components": "9"}})
            )),
            "ValueError: Cannot specify ',' with 's'."
        );
        assert_eq!(
            err_text(info(
                json!({"generation_info": {"x": 1}, "statistics": {"total_components": [1]}})
            )),
            "TypeError: unsupported format string passed to list.__format__"
        );
    }

    #[test]
    fn test_comma_format_of_numbers() {
        assert_eq!(comma_format(&json!(-1234)).unwrap(), "-1,234");
        assert_eq!(comma_format(&json!(999)).unwrap(), "999");
        assert_eq!(
            comma_format(&json!(u64::MAX)).unwrap(),
            "18,446,744,073,709,551,615"
        );
        assert_eq!(comma_format(&json!(true)).unwrap(), "1");
        assert_eq!(comma_format(&json!(1234.5)).unwrap(), "1,234.5");
        assert_eq!(comma_format(&json!(-1234567.25)).unwrap(), "-1,234,567.25");
        assert_eq!(comma_format(&json!(1e20)).unwrap(), "1e+20");
        assert_eq!(comma_format(&json!(0.5)).unwrap(), "0.5");
    }

    #[test]
    fn test_clean_remote_url_and_pages_url() {
        assert_eq!(
            clean_remote_url("git@github.com:own/rep.git"),
            (
                "https://github.com/own/rep".to_string(),
                Some("https://own.github.io/rep/".to_string())
            )
        );
        assert_eq!(
            clean_remote_url("ssh://git@github.com/o/r.git"),
            (
                "ssh://git@github.com/o/r".to_string(),
                Some("https://o.github.io/r/".to_string())
            )
        );
        assert_eq!(
            clean_remote_url("https://x.github.com/o/r"),
            ("https://xhub.com/o/r".to_string(), None)
        );
        assert_eq!(
            clean_remote_url("github.com"),
            ("github.com".to_string(), None)
        );
        assert_eq!(
            clean_remote_url("https://gitlab.com/o/r.git/"),
            ("https://gitlab.com/o/r".to_string(), None)
        );
    }
}
