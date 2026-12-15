//! `codewiki/cli/utils/validation.py`: checks of what a user types, and the language count.
use std::path::{Path, PathBuf};

use crate::interface::cli::utils::errors::CodeWikiError;
use crate::interface::cli::utils::fs::expand_and_resolve;
use crate::py::path::{from_text, to_text};
use crate::py::text;

/// The 19 characters whose NFKC form holds `/`, `?`, `#`, `@` or `:` (Unicode 15.0, as CPython 3.12
/// has it): a netloc holding one is refused by `urlsplit`'s `_checknetloc`.
const NFKC_BAD: [char; 19] = [
    '\u{2047}', '\u{2048}', '\u{2049}', '\u{2100}', '\u{2101}', '\u{2105}', '\u{2106}', '\u{2A74}',
    '\u{FE13}', '\u{FE16}', '\u{FE55}', '\u{FE56}', '\u{FE5F}', '\u{FE6B}', '\u{FF03}', '\u{FF0F}',
    '\u{FF1A}', '\u{FF1F}', '\u{FF20}',
];

/// `urlparse(url)` with every `ValueError` CPython 3.12 raises: the bracket checks of
/// `py::urlparse::try_urlparse`, then `_checknetloc` (NFKC), which that function leaves out.
fn urlparse_checked(url: &str) -> Result<crate::py::urlparse::ParseResult, String> {
    let parsed = crate::py::urlparse::try_urlparse(url).map_err(|e| e.to_string())?;
    let netloc = &parsed.netloc;
    if !netloc.is_empty() && !netloc.is_ascii() && netloc.chars().any(|c| NFKC_BAD.contains(&c)) {
        return Err(format!(
            "netloc '{netloc}' contains invalid characters under NFKC normalization"
        ));
    }
    Ok(parsed)
}

/// `validate_url(url, require_https, allow_localhost)`: the URL as given.
pub fn validate_url(
    url: &str,
    require_https: bool,
    allow_localhost: bool,
) -> Result<String, CodeWikiError> {
    let parsed = urlparse_checked(url).map_err(|e| {
        CodeWikiError::Configuration(format!("Invalid URL format: {url}\nError: {e}"))
    })?;

    // Check scheme
    if parsed.scheme.is_empty() {
        return Err(CodeWikiError::Configuration(format!(
            "Invalid URL (missing scheme): {url}"
        )));
    }

    let hostname = parsed.hostname();
    // Check HTTPS requirement (HTTP is allowed for localhost)
    if require_https && parsed.scheme != "https" {
        let local = matches!(hostname.as_deref(), Some("localhost" | "127.0.0.1" | "::1"));
        if !(allow_localhost && local) {
            return Err(CodeWikiError::Configuration(format!(
                "URL must use HTTPS: {url}\nHTTP is only allowed for localhost"
            )));
        }
    }

    // Check hostname
    if hostname.as_deref().is_none_or(str::is_empty) {
        return Err(CodeWikiError::Configuration(format!(
            "Invalid URL (missing hostname): {url}"
        )));
    }

    Ok(url.to_string())
}

/// `validate_api_key(api_key, min_length)`: the key without white space around it.
pub fn validate_api_key(api_key: &str, min_length: usize) -> Result<String, CodeWikiError> {
    let key = text::strip(api_key);
    if key.is_empty() {
        return Err(CodeWikiError::Configuration(
            "API key cannot be empty".to_string(),
        ));
    }
    if text::char_len(key) < min_length {
        return Err(CodeWikiError::Configuration(format!(
            "API key too short (minimum {min_length} characters)"
        )));
    }
    Ok(key.to_string())
}

/// `validate_model_name(model)`: the name without white space around it.
pub fn validate_model_name(model: &str) -> Result<String, CodeWikiError> {
    let name = text::strip(model);
    if name.is_empty() {
        return Err(CodeWikiError::Configuration(
            "Model name cannot be empty".to_string(),
        ));
    }
    Ok(name.to_string())
}

/// `validate_output_directory(path)`: the resolved path.
pub fn validate_output_directory(path: &str) -> Result<PathBuf, CodeWikiError> {
    if text::strip(path).is_empty() {
        return Err(CodeWikiError::Configuration(
            "Output directory cannot be empty".to_string(),
        ));
    }
    let resolved_path = expand_and_resolve(&from_text(path));
    if resolved_path.exists() && !resolved_path.is_dir() {
        // The source raises inside its own `try` and wraps the error.
        let inner = format!("Output path exists but is not a directory: {path}");
        return Err(CodeWikiError::Configuration(format!(
            "Invalid output directory path: {path}\nError: {inner}"
        )));
    }
    Ok(resolved_path)
}

/// `validate_repository_path(path)`: the resolved path of an existing folder.
pub fn validate_repository_path(path: &Path) -> Result<PathBuf, CodeWikiError> {
    let path = expand_and_resolve(path);
    if !path.exists() {
        return Err(CodeWikiError::Repository(format!(
            "Repository path does not exist: {}",
            to_text(&path)
        )));
    }
    if !path.is_dir() {
        return Err(CodeWikiError::Repository(format!(
            "Repository path is not a directory: {}",
            to_text(&path)
        )));
    }
    Ok(path)
}

/// The languages and their file endings, in the source's order.
pub const LANGUAGE_EXTENSIONS: [(&str, &[&str]); 17] = [
    ("Python", &[".py"]),
    ("Java", &[".java"]),
    ("JavaScript", &[".js", ".jsx"]),
    ("TypeScript", &[".ts", ".tsx"]),
    ("C", &[".c", ".h"]),
    ("C++", &[".cpp", ".hpp", ".cc", ".hh", ".cxx", ".hxx"]),
    ("C#", &[".cs"]),
    ("PHP", &[".php", ".phtml", ".inc"]),
    ("Kotlin", &[".kt", ".kts"]),
    ("Ruby", &[".rb"]),
    ("Scala", &[".scala", ".sc"]),
    ("Rust", &[".rs"]),
    ("Dart", &[".dart"]),
    ("Go", &[".go"]),
    ("Zig", &[".zig"]),
    ("Lean", &[".lean"]),
    ("Vue", &[".vue"]),
];

/// Folders whose files are not counted (`*.egg-info` is compared as that literal name).
const EXCLUDED_DIRS: [&str; 25] = [
    "node_modules",
    "__pycache__",
    ".git",
    "build",
    "dist",
    ".venv",
    "venv",
    "env",
    ".env",
    "target",
    "bin",
    "obj",
    ".pytest_cache",
    ".mypy_cache",
    ".tox",
    "coverage",
    "htmlcov",
    ".eggs",
    "*.egg-info",
    "vendor",
    "bower_components",
    ".idea",
    ".vscode",
    ".gradle",
    ".mvn",
];

/// pathlib matches names without regard to case on Windows.
fn match_name(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

/// `detect_supported_languages(directory)`: (language, number of files), most files first.
pub fn detect_supported_languages(directory: &Path) -> Vec<(&'static str, usize)> {
    let mut counts = [0usize; LANGUAGE_EXTENSIONS.len()];
    crate::py::fs::walk(directory, false, &mut |dir, dirs, files| {
        dirs.retain(|d| !EXCLUDED_DIRS.iter().any(|x| match_name(d) == match_name(x)));
        for name in files {
            let matched = match_name(name);
            let mut is_file: Option<bool> = None;
            for (i, (_, exts)) in LANGUAGE_EXTENSIONS.iter().enumerate() {
                for ext in exts.iter() {
                    if !matched.ends_with(ext) {
                        continue;
                    }
                    let file_ok = *is_file.get_or_insert_with(|| {
                        crate::py::env::absolute(&dir.join(from_text(name))).is_file()
                    });
                    if file_ok {
                        counts[i] += 1;
                    }
                }
            }
        }
    });
    let mut languages: Vec<(&'static str, usize)> = LANGUAGE_EXTENSIONS
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .map(|((lang, _), n)| (*lang, n))
        .collect();
    // Sort by count descending (stable: equal counts keep the table's order)
    languages.sort_by(|a, b| b.1.cmp(&a.1));
    languages
}

/// `is_top_tier_model(model)`
pub fn is_top_tier_model(model: &str) -> bool {
    const TOP_TIER_MODELS: [&str; 6] = [
        "claude-opus",
        "claude-sonnet",
        "gpt-4",
        "gpt-5",
        "gemini-2.5",
        "gemini-3",
    ];
    let model_lower = model.to_lowercase();
    TOP_TIER_MODELS
        .iter()
        .any(|tier| model_lower.contains(tier))
}

/// `mask_api_key(api_key, visible_chars)`
pub fn mask_api_key(api_key: &str, visible_chars: usize) -> String {
    if api_key.is_empty() {
        return "Not set".to_string();
    }
    if text::char_len(api_key) <= visible_chars * 2 {
        // Key too short, mask everything except edges
        return format!(
            "{}...{}",
            text::slice(api_key, None, Some(2)),
            text::slice(api_key, Some(-2), None)
        );
    }
    let n = visible_chars as i64;
    format!(
        "{}...{}",
        text::slice(api_key, None, Some(n)),
        text::slice(api_key, Some(-n), None)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url_err(url: &str, require_https: bool) -> String {
        match validate_url(url, require_https, true) {
            Err(e) => {
                assert!(matches!(e, CodeWikiError::Configuration(_)));
                e.to_string()
            }
            Ok(u) => format!("OK {u}"),
        }
    }

    #[test]
    fn test_validate_url_messages() {
        assert_eq!(
            url_err("https://api.example.com/v1", true),
            "OK https://api.example.com/v1"
        );
        assert_eq!(
            url_err("localhost:8080", false),
            "Invalid URL (missing hostname): localhost:8080"
        );
        assert_eq!(
            url_err("//host/x", false),
            "Invalid URL (missing scheme): //host/x"
        );
        assert_eq!(
            url_err("HTTP://LocalHost:80", true),
            "OK HTTP://LocalHost:80"
        );
        assert_eq!(
            url_err("http://127.0.0.1:8000", true),
            "OK http://127.0.0.1:8000"
        );
        assert_eq!(
            url_err("http://example.com", true),
            "URL must use HTTPS: http://example.com\nHTTP is only allowed for localhost"
        );
        assert_eq!(
            validate_url("http://localhost", true, false).map_err(|e| e.to_string()),
            Err(
                "URL must use HTTPS: http://localhost\nHTTP is only allowed for localhost"
                    .to_string()
            )
        );
        assert_eq!(url_err("http://[v1.x]/", false), "OK http://[v1.x]/");
        assert_eq!(
            url_err("http://[::1", false),
            "Invalid URL format: http://[::1\nError: Invalid IPv6 URL"
        );
        assert_eq!(
            url_err("http://[foo]/", false),
            "Invalid URL format: http://[foo]/\nError: 'foo' does not appear to be an IPv4 or IPv6 address"
        );
        assert_eq!(
            url_err("http://[1.2.3.4]/", false),
            "Invalid URL format: http://[1.2.3.4]/\nError: An IPv4 address cannot be in brackets"
        );
        assert_eq!(
            url_err("http://[vz]/", false),
            "Invalid URL format: http://[vz]/\nError: IPvFuture address is invalid"
        );
        assert_eq!(
            url_err("http://exa\u{2100}mple.com", false),
            "Invalid URL format: http://exa\u{2100}mple.com\nError: netloc 'exa\u{2100}mple.com' contains invalid characters under NFKC normalization"
        );
        assert_eq!(
            url_err("http://exämple.com", false),
            "OK http://exämple.com"
        );
        assert_eq!(url_err("", false), "Invalid URL (missing scheme): ");
    }

    #[test]
    fn test_validate_api_key_and_model_name() {
        assert_eq!(
            validate_api_key("  sk-1234567890  ", 10),
            Ok("sk-1234567890".to_string())
        );
        assert_eq!(
            validate_api_key("   ", 10).map_err(|e| e.to_string()),
            Err("API key cannot be empty".to_string())
        );
        assert_eq!(
            validate_api_key("", 10).map_err(|e| e.to_string()),
            Err("API key cannot be empty".to_string())
        );
        assert_eq!(
            validate_api_key("short", 10).map_err(|e| e.to_string()),
            Err("API key too short (minimum 10 characters)".to_string())
        );
        // characters, not bytes
        assert!(validate_api_key("ééééé", 6).is_err());
        assert_eq!(validate_model_name(" gpt-4o \n"), Ok("gpt-4o".to_string()));
        assert_eq!(
            validate_model_name(" \t").map_err(|e| e.to_string()),
            Err("Model name cannot be empty".to_string())
        );
    }

    #[test]
    fn test_mask_api_key() {
        assert_eq!(mask_api_key("", 4), "Not set");
        assert_eq!(mask_api_key("abcdefgh", 4), "ab...gh");
        assert_eq!(mask_api_key("abcdefghi", 4), "abcd...fghi");
        assert_eq!(mask_api_key("sk-1234567890", 4), "sk-1...7890");
        assert_eq!(mask_api_key("a", 4), "a...a");
    }

    #[test]
    fn test_is_top_tier_model() {
        assert!(is_top_tier_model("Claude-Opus-4"));
        assert!(is_top_tier_model("anthropic/claude-sonnet-4-5"));
        assert!(is_top_tier_model("gpt-4o"));
        assert!(is_top_tier_model("GPT-5-mini"));
        assert!(is_top_tier_model("gemini-2.5-pro"));
        assert!(is_top_tier_model("gemini-3-flash"));
        assert!(!is_top_tier_model("claude-haiku"));
        assert!(!is_top_tier_model("gpt-3.5-turbo"));
        assert!(!is_top_tier_model("gemini-1.5"));
    }

    #[test]
    fn test_detect_supported_languages_counts_files_outside_excluded_dirs() {
        let tmp = crate::py::fs::mkdtemp("cwlang").expect("temp folder");
        let root = crate::py::path::resolve(&tmp);
        let mk = |rel: &str| {
            let p = root.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(&p, b"x").expect("write");
        };
        for f in [
            "a.py",
            "b.py",
            ".py",
            "dir.py/y.py",
            "src/c.js",
            "src/d.ts",
            "src/e.tsx",
            "build/z.py",
            "node_modules/m.js",
            "pkg/venv/v.py",
            "x.h",
            "x.hh",
            "notes.txt",
        ] {
            mk(f);
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("a.py"), root.join("link.py")).expect("link");
            std::os::unix::fs::symlink(root.join("missing.py"), root.join("broken.py"))
                .expect("link");
            std::fs::create_dir(root.join("other")).expect("mkdir");
            std::fs::write(root.join("other").join("o.go"), b"x").expect("write");
            std::os::unix::fs::symlink(root.join("other"), root.join("linkdir")).expect("link");
        }
        let langs = detect_supported_languages(&root);
        let py = if cfg!(unix) { 5 } else { 4 };
        let mut expected = vec![
            ("Python", py),
            ("TypeScript", 2),
            ("JavaScript", 1),
            ("C", 1),
            ("C++", 1),
        ];
        if cfg!(unix) {
            expected.push(("Go", 1));
        }
        assert_eq!(langs, expected);
        assert!(detect_supported_languages(&root.join("missing")).is_empty());
        let _ = crate::py::fs::rmtree(&root, true);
    }

    #[test]
    fn test_validate_paths() {
        let tmp = crate::py::fs::mkdtemp("cwval").expect("temp folder");
        let root = crate::py::path::resolve(&tmp);
        let file = root.join("f.txt");
        std::fs::write(&file, b"x").expect("write");
        let ft = to_text(&file);
        assert_eq!(
            validate_output_directory(&ft).map_err(|e| e.to_string()),
            Err(format!(
                "Invalid output directory path: {ft}\nError: Output path exists but is not a directory: {ft}"
            ))
        );
        assert_eq!(validate_output_directory(&to_text(&root)), Ok(root.clone()));
        assert_eq!(
            validate_output_directory("  ").map_err(|e| e.to_string()),
            Err("Output directory cannot be empty".to_string())
        );
        assert_eq!(validate_repository_path(&root), Ok(root.clone()));
        let missing = root.join("nope");
        assert_eq!(
            validate_repository_path(&missing),
            Err(CodeWikiError::Repository(format!(
                "Repository path does not exist: {}",
                to_text(&missing)
            )))
        );
        assert_eq!(
            validate_repository_path(&file),
            Err(CodeWikiError::Repository(format!(
                "Repository path is not a directory: {ft}"
            )))
        );
        let _ = crate::py::fs::rmtree(&root, true);
    }
}
