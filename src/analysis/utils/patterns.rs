//! `utils/patterns.py`: ignore and include patterns, the extension-to-language table, and the
//! entry-point helpers.
use std::collections::BTreeSet;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::utils::file_selection::CodeFile;

pub static DEFAULT_IGNORE_PATTERNS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "*.a",
        "*.bak",
        "*.chopper.dart",
        "*.class",
        "*.dll",
        "*.dylib",
        "*.ear",
        "*.egg",
        "*.egg-info",
        "*.exe",
        "*.freezed.dart",
        "*.g.dart",
        "*.gen.dart",
        "*.gif",
        "*.gr.dart",
        "*.gradle",
        "*.ico",
        "*.ini",
        "*.jar",
        "*.jpeg",
        "*.jpg",
        "*.lib",
        "*.log",
        "*.map",
        "*.min.css",
        "*.min.js",
        "*.mocks.dart",
        "*.mov",
        "*.mp3",
        "*.mp4",
        "*.nar",
        "*.nupkg",
        "*.o",
        "*.obj",
        "*.out",
        "*.pb.dart",
        "*.pbenum.dart",
        "*.pbgrpc.dart",
        "*.pbjson.dart",
        "*.pdb",
        "*.pdf",
        "*.png",
        "*.pyc",
        "*.pyd",
        "*.pyo",
        "*.sln.docstates",
        "*.so",
        "*.sublime-*",
        "*.suo",
        "*.svg",
        "*.swn",
        "*.swo",
        "*.swp",
        "*.temp",
        "*.tfstate*",
        "*.tmp",
        "*.user",
        "*.userosscache",
        "*.war",
        "*.wav",
        "*.whl",
        ".DS_Store",
        ".cache",
        ".classpath",
        ".coverage",
        ".dart_tool",
        ".dart_tool/",
        ".docusaurus",
        ".env",
        ".git",
        ".gitattributes",
        ".github",
        ".gitignore",
        ".gitmodules",
        ".gradle/",
        ".hg",
        ".hypothesis",
        ".idea",
        ".lake",
        ".lake/",
        ".mypy_cache",
        ".next/",
        ".nox",
        ".npm",
        ".nuxt/",
        ".pnpm-store",
        ".project",
        ".pytest_cache",
        ".ruff_cache",
        ".sass-cache",
        ".settings/",
        ".svn",
        ".terraform",
        ".tox",
        ".turbo/",
        ".venv",
        ".vs",
        ".vscode",
        ".yarn",
        ".zig-cache",
        ".zig-cache/",
        "Examples",
        "Pipfile.lock",
        "Test",
        "Tests",
        "Thumbs.db",
        "__pycache__",
        "bin/",
        "bun.lock",
        "bun.lockb",
        "desktop.ini",
        "digest.txt",
        "env",
        "examples",
        "gradle-app.setting",
        "lake-packages",
        "lake-packages/",
        "node_modules",
        "node_modules/",
        "package-lock.json",
        "poetry.lock",
        "test",
        "tests",
        "venv",
        "virtualenv",
        "yarn.lock",
        "zig-cache",
        "zig-cache/",
        "zig-out",
        "zig-out/",
    ])
});

pub const DEFAULT_INCLUDE_PATTERNS: &[&str] = &[
    "*.py",
    "*.js",
    "*.ts",
    "*.jsx",
    "*.tsx",
    "*.java",
    "*.cpp",
    "*.cc",
    "*.cxx",
    "*.c++",
    "*.c",
    "*.h",
    "*.hpp",
    "*.hxx",
    "*.h++",
    "*.cs",
    "*.go",
    "*.rs",
    "*.php",
    "*.rb",
    "*.swift",
    "*.kt",
    "*.kts",
    "*.scala",
    "*.sc",
    "*.dart",
    "*.zig",
    "*.lean",
    "*.vue",
    "*.clj",
    "*.hs",
    "*.ml",
    "*.html",
    "*.css",
    "*.scss",
    "*.sass",
    "*.json",
    "*.yaml",
    "*.yml",
    "*.xml",
    "*.md",
    "*.txt",
    "*.toml",
    "*.cfg",
    "*.ini",
    "Dockerfile*",
    "*.dockerfile",
    "docker-compose*",
    "compose.yml",
    "compose.yaml",
    "Makefile",
    "GNUmakefile",
    "makefile",
    "*.mk",
    "Makefile.am",
    "*.am",
    "configure.ac",
    "configure.in",
    "*.m4",
    "CMakeLists.txt",
    "*.cmake",
    "*.gradle",
    "*.gn",
    "*.gni",
    "DEPS",
    "BUILD",
    "BUILD.*",
    "WORKSPACE",
    "*.bzl",
    "*.rake",
    "Rakefile",
    "Gemfile",
    "*.gemspec",
    "Jenkinsfile",
    "*.sh",
    "*.bash",
    "*.ps1",
    "*.spec",
    "*.service",
    "*.conf",
    "*.options",
    "*.properties",
    "*.proto",
    "*.fbs",
    "*.avsc",
    "*.thrift",
    "*.graphql",
    "*.tf",
    "Procfile",
    "go.mod",
    "build.zig.zon",
    "lakefile.toml",
    "lake-manifest.json",
    "lean-toolchain",
    ".editorconfig",
    ".pre-commit-config.yaml",
    ".eslintrc*",
    ".prettierrc*",
    ".nvmrc",
];

pub const ARTIFACT_WHITELIST: &[&str] = &[
    ".github/workflows/*",
    ".github/actions/*",
    ".github/actions/*/*",
    ".github/dependabot.yml",
    "*.ini",
    "bin/*.sh",
    "bin/*.bash",
    "*.gradle",
    "settings.gradle*",
    "gradle.properties",
];

pub static ARTIFACT_LOCKFILES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "Cargo.lock",
        "Gemfile.lock",
        "Pipfile.lock",
        "bun.lock",
        "bun.lockb",
        "composer.lock",
        "flake.lock",
        "go.sum",
        "npm-shrinkwrap.json",
        "package-lock.json",
        "pdm.lock",
        "pnpm-lock.yaml",
        "poetry.lock",
        "uv.lock",
        "yarn.lock",
    ])
});

/// File extension to language name, in the source's order.
pub static CODE_EXTENSIONS: LazyLock<IndexMap<&'static str, &'static str>> = LazyLock::new(|| {
    IndexMap::from([
        (".py", "python"),
        (".js", "javascript"),
        (".ts", "typescript"),
        (".jsx", "javascript"),
        (".tsx", "typescript"),
        (".java", "java"),
        (".cpp", "cpp"),
        (".cc", "cpp"),
        (".cxx", "cpp"),
        (".c++", "cpp"),
        (".c", "c"),
        (".h", "c"),
        (".hpp", "cpp"),
        (".hxx", "cpp"),
        (".h++", "cpp"),
        (".rs", "rust"),
        (".go", "go"),
        (".php", "php"),
        (".rb", "ruby"),
        (".swift", "swift"),
        (".kt", "kotlin"),
        (".scala", "scala"),
        (".sc", "scala"),
        (".dart", "dart"),
        (".cs", "csharp"),
        (".zig", "zig"),
        (".lean", "lean"),
        (".vue", "vue"),
    ])
});

pub static ENTRY_POINT_PATTERNS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "Rakefile",
        "__main__.py",
        "app.c",
        "app.cpp",
        "app.go",
        "app.js",
        "app.php",
        "app.py",
        "app.rb",
        "app.rs",
        "app.ts",
        "application.rb",
        "artisan",
        "asgi.py",
        "bin.rs",
        "bootstrap.js",
        "bootstrap.php",
        "bootstrap.ts",
        "cmd.go",
        "config.ru",
        "console",
        "entry.c",
        "entry.cpp",
        "entry.js",
        "entry.ts",
        "gunicorn.py",
        "index.js",
        "index.php",
        "index.ts",
        "lib.rs",
        "main.c",
        "main.cc",
        "main.cpp",
        "main.cxx",
        "main.dart",
        "main.go",
        "main.js",
        "main.py",
        "main.rb",
        "main.rs",
        "main.ts",
        "manage.py",
        "root.go",
        "run.py",
        "server.go",
        "server.js",
        "server.php",
        "server.py",
        "server.rs",
        "server.ts",
        "start.c",
        "start.cpp",
        "start.go",
        "start.js",
        "start.php",
        "start.py",
        "start.rs",
        "start.ts",
        "wsgi.py",
    ])
});

pub const ENTRY_POINT_PATH_PATTERNS: &[&str] = &[
    "cmd/main",
    "cmd/root",
    "cmd/server",
    "src/main",
    "src/app",
    "src/server",
    "bin/main",
    "bin/app",
    "bin/server",
    "app/main",
    "app/server",
    "app/start",
    "scripts/start",
    "scripts/run",
];

pub const ENTRY_POINT_NAME_PATTERNS: &[&str] = &[
    "main",
    "app",
    "server",
    "start",
    "run",
    "entry",
    "bootstrap",
    "init",
    "cmd",
    "cli",
    "daemon",
    "service",
    "worker",
    "launcher",
];

pub static HIGH_CONNECTIVITY_PATTERNS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "actix",
        "api",
        "base",
        "buffer",
        "cache",
        "client",
        "color",
        "common",
        "config",
        "console",
        "constants",
        "controller",
        "convert",
        "core",
        "database",
        "db",
        "display",
        "draw",
        "engine",
        "entity",
        "express",
        "fastapi",
        "file",
        "format",
        "gin",
        "global",
        "graphic",
        "grid",
        "handler",
        "helper",
        "helpers",
        "index",
        "interfaces",
        "io",
        "layout",
        "lib",
        "list",
        "main",
        "manager",
        "middleware",
        "mod",
        "model",
        "module",
        "package",
        "paint",
        "parse",
        "parser",
        "pkg",
        "process",
        "processor",
        "render",
        "repo",
        "repository",
        "rocket",
        "router",
        "service",
        "settings",
        "shared",
        "store",
        "stream",
        "style",
        "table",
        "text",
        "theme",
        "transform",
        "tree",
        "types",
        "util",
        "utils",
        "visual",
        "widget",
    ])
});

pub const SOURCE_DIRECTORY_PATTERNS: &[&str] = &[
    "src/",
    "lib/",
    "core/",
    "pkg/",
    "cmd/",
    "internal/",
    "crates/",
    "modules/",
    "include/",
    "source/",
    "components/",
    "services/",
    "utils/",
];

/// Language to its definition patterns, the source's order.
pub static FUNCTION_DEFINITION_PATTERNS: LazyLock<IndexMap<&'static str, &'static [&'static str]>> =
    LazyLock::new(|| {
        IndexMap::from([
            ("python", &["def {name}"] as &[&str]),
            (
                "javascript",
                &["function {name}", "const {name}", "export {name}"] as &[&str],
            ),
            (
                "typescript",
                &["function {name}", "const {name}", "export {name}"] as &[&str],
            ),
            (
                "go",
                &[
                    "func {name}",
                    "type {name} struct",
                    "type {name} interface",
                    "type {name}",
                ] as &[&str],
            ),
            (
                "rust",
                &[
                    "fn {name}",
                    "pub fn {name}",
                    "pub(crate) fn {name}",
                    "async fn {name}",
                    "pub async fn {name}",
                    "struct {name}",
                    "enum {name}",
                    "trait {name}",
                ] as &[&str],
            ),
            (
                "zig",
                &[
                    "fn {name}",
                    "pub fn {name}",
                    "const {name} = struct",
                    "const {name} = enum",
                    "const {name} = union",
                ] as &[&str],
            ),
            (
                "lean",
                &[
                    "def {name}",
                    "theorem {name}",
                    "lemma {name}",
                    "abbrev {name}",
                    "structure {name}",
                    "class {name}",
                    "inductive {name}",
                ] as &[&str],
            ),
            ("c", &["void {name}", "int {name}", "{name}("] as &[&str]),
            ("cpp", &["void {name}", "int {name}", "{name}("] as &[&str]),
            (
                "php",
                &[
                    "function {name}",
                    "public function {name}",
                    "private function {name}",
                    "protected function {name}",
                ] as &[&str],
            ),
            (
                "kotlin",
                &[
                    "fun {name}",
                    "private fun {name}",
                    "public fun {name}",
                    "internal fun {name}",
                    "protected fun {name}",
                ] as &[&str],
            ),
            ("ruby", &["def {name}", "def self.{name}"] as &[&str]),
            (
                "scala",
                &[
                    "def {name}",
                    "private def {name}",
                    "protected def {name}",
                    "class {name}",
                    "trait {name}",
                    "object {name}",
                ] as &[&str],
            ),
            (
                "dart",
                &[
                    "class {name}",
                    "mixin {name}",
                    "extension {name}",
                    "enum {name}",
                    "void {name}(",
                    "Widget {name}(",
                    "Future<void> {name}(",
                ] as &[&str],
            ),
            ("general", &["{name}("] as &[&str]),
        ])
    });

pub static CRITICAL_FUNCTION_NAMES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "app", "index", "init", "main", "new", "run", "server", "start",
    ])
});

pub const EXPORT_PATTERNS: &[&str] = &[
    "export default",
    "module.exports =",
    "exports.",
    "pub fn main",
    "pub fn new",
    "pub fn",
    "func main",
    "func new",
    "int main",
    "void main",
    "public static void main",
    "if __name__ == \"__main__\"",
];

/// Mixed values (lists of text and one `true`), keys in the source's order.
pub static FALLBACK_PATTERNS: LazyLock<serde_json::Map<String, serde_json::Value>> =
    LazyLock::new(|| {
        let mut map = serde_json::Map::new();
        map.insert("any_main_file".to_string(), serde_json::json!(["main"]));
        map.insert("any_app_file".to_string(), serde_json::json!(["app"]));
        map.insert(
            "any_server_file".to_string(),
            serde_json::json!(["server", "srv"]),
        );
        map.insert(
            "any_index_file".to_string(),
            serde_json::json!(["index", "idx"]),
        );
        map.insert("largest_files".to_string(), serde_json::json!(true));
        map
    });

/// The extensions the entry-point and connectivity helpers take for source files.
const SOURCE_EXTENSIONS: &[&str] = &[".py", ".js", ".ts", ".go", ".rs", ".c", ".cpp"];

/// The patterns of `language.lower()`, or those of `general`.
pub fn get_function_patterns_for_language(language: &str) -> &'static [&'static str] {
    let patterns = &*FUNCTION_DEFINITION_PATTERNS;
    patterns
        .get(language.to_lowercase().as_str())
        .or_else(|| patterns.get("general"))
        .copied()
        .unwrap_or(&[])
}

/// The lower-case name is in `ENTRY_POINT_PATTERNS`, or holds a name pattern and one of
/// `.py .js .ts .go .rs .c .cpp`.
pub fn is_entry_point_file(filename: &str) -> bool {
    let filename_lower = filename.to_lowercase();
    if ENTRY_POINT_PATTERNS.contains(filename_lower.as_str()) {
        return true;
    }
    ENTRY_POINT_NAME_PATTERNS.iter().any(|pattern| {
        filename_lower.contains(pattern)
            && SOURCE_EXTENSIONS
                .iter()
                .any(|ext| filename_lower.contains(ext))
    })
}

/// The lower-case path holds one of `ENTRY_POINT_PATH_PATTERNS`.
pub fn is_entry_point_path(filepath: &str) -> bool {
    let filepath_lower = filepath.to_lowercase();
    ENTRY_POINT_PATH_PATTERNS
        .iter()
        .any(|pattern| filepath_lower.contains(pattern))
}

/// The lower-case name or path holds a `HIGH_CONNECTIVITY_PATTERNS` entry, or the path a
/// `SOURCE_DIRECTORY_PATTERNS` entry.
pub fn has_high_connectivity_potential(filename: &str, filepath: &str) -> bool {
    let filename_lower = filename.to_lowercase();
    let filepath_lower = filepath.to_lowercase();
    HIGH_CONNECTIVITY_PATTERNS
        .iter()
        .any(|pattern| filename_lower.contains(pattern))
        || HIGH_CONNECTIVITY_PATTERNS
            .iter()
            .any(|pattern| filepath_lower.contains(pattern))
        || SOURCE_DIRECTORY_PATTERNS
            .iter()
            .any(|pattern| filepath_lower.contains(pattern))
}

/// The lower-case name is in `CRITICAL_FUNCTION_NAMES`, or a non-empty snippet (lower case) holds an
/// `EXPORT_PATTERNS` entry. Python's default `code_snippet=None` is `None`.
pub fn is_critical_function(func_name: &str, code_snippet: Option<&str>) -> bool {
    if CRITICAL_FUNCTION_NAMES.contains(func_name.to_lowercase().as_str()) {
        return true;
    }
    match code_snippet.filter(|snippet| !snippet.is_empty()) {
        Some(snippet) => {
            let snippet_lower = snippet.to_lowercase();
            EXPORT_PATTERNS
                .iter()
                .any(|pattern| snippet_lower.contains(pattern))
        }
        None => false,
    }
}

/// The source's `fallback_priority`: lower is likelier (shorter paths, common names and extensions).
fn fallback_priority(file_info: &CodeFile) -> i64 {
    let path = file_info.path.to_lowercase();
    let name = file_info.name.to_lowercase();
    let mut score: i64 = 0;
    score -= path.matches('/').count() as i64;
    if ["main", "app", "index"]
        .iter()
        .any(|pattern| name.contains(pattern))
    {
        score -= 10;
    }
    if [".py", ".js", ".go", ".rs"]
        .iter()
        .any(|ext| name.contains(ext))
    {
        score -= 5;
    }
    score
}

/// Up to `max_files` (Python's default 5) likely entry files, sorted by the source's score (stable).
pub fn find_fallback_entry_points(code_files: &[CodeFile], max_files: usize) -> Vec<CodeFile> {
    let mut fallback_files: Vec<CodeFile> = code_files
        .iter()
        .filter(|file_info| {
            let filename = file_info.name.to_lowercase();
            let filepath = file_info.path.to_lowercase();
            ["main", "app", "server", "start", "index"]
                .iter()
                .any(|pattern| filename.contains(pattern))
                || is_entry_point_path(&filepath)
        })
        .cloned()
        .collect();

    // Nothing found: files in the root folder or one folder below it.
    if fallback_files.is_empty() {
        fallback_files = code_files
            .iter()
            .filter(|file_info| file_info.path.matches('/').count() <= 1)
            .cloned()
            .collect();
    }

    fallback_files.sort_by_key(fallback_priority);
    fallback_files.truncate(max_files);
    fallback_files
}

/// Up to `max_files` (Python's default 10) files under common source folders, then other source files
/// that are not tests, in the order found.
pub fn find_fallback_connectivity_files(
    code_files: &[CodeFile],
    max_files: usize,
) -> Vec<CodeFile> {
    let mut fallback_files: Vec<CodeFile> = code_files
        .iter()
        .filter(|file_info| {
            let filepath = file_info.path.to_lowercase();
            ["src/", "lib/", "app/", "pkg/", "core/"]
                .iter()
                .any(|pattern| filepath.contains(pattern))
        })
        .cloned()
        .collect();

    if fallback_files.len() < max_files {
        for file_info in code_files {
            if fallback_files.contains(file_info) {
                continue;
            }
            let name = file_info.name.to_lowercase();
            if SOURCE_EXTENSIONS.iter().any(|ext| name.contains(ext))
                && !["test", "spec", "_test"]
                    .iter()
                    .any(|pattern| name.contains(pattern))
            {
                fallback_files.push(file_info.clone());
            }
        }
    }

    fallback_files.truncate(max_files);
    fallback_files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> CodeFile {
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let extension = match name.rfind('.') {
            Some(i) => name[i..].to_string(),
            None => String::new(),
        };
        CodeFile {
            path: path.to_string(),
            name,
            extension,
            language: "python".to_string(),
        }
    }

    fn files(paths: &[&str]) -> Vec<CodeFile> {
        paths.iter().map(|p| file(p)).collect()
    }

    fn paths(found: &[CodeFile]) -> Vec<&str> {
        found.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn test_code_extensions_order() {
        let keys: Vec<&str> = CODE_EXTENSIONS.keys().copied().collect();
        assert_eq!(
            keys,
            [
                ".py", ".js", ".ts", ".jsx", ".tsx", ".java", ".cpp", ".cc", ".cxx", ".c++", ".c",
                ".h", ".hpp", ".hxx", ".h++", ".rs", ".go", ".php", ".rb", ".swift", ".kt",
                ".scala", ".sc", ".dart", ".cs", ".zig", ".lean", ".vue",
            ]
        );
        assert_eq!(CODE_EXTENSIONS[".h"], "c");
        assert_eq!(DEFAULT_IGNORE_PATTERNS.len(), 130);
        assert_eq!(DEFAULT_INCLUDE_PATTERNS.len(), 99);
        assert_eq!(ARTIFACT_WHITELIST.len(), 10);
        assert_eq!(ARTIFACT_LOCKFILES.len(), 15);
        assert_eq!(ENTRY_POINT_PATTERNS.len(), 59);
        assert_eq!(ENTRY_POINT_PATH_PATTERNS.len(), 14);
        assert_eq!(ENTRY_POINT_NAME_PATTERNS.len(), 14);
        assert_eq!(HIGH_CONNECTIVITY_PATTERNS.len(), 71);
        assert_eq!(SOURCE_DIRECTORY_PATTERNS.len(), 13);
        assert_eq!(CRITICAL_FUNCTION_NAMES.len(), 8);
        assert_eq!(EXPORT_PATTERNS.len(), 12);
        let fallback_keys: Vec<&str> = FALLBACK_PATTERNS.keys().map(String::as_str).collect();
        assert_eq!(
            fallback_keys,
            [
                "any_main_file",
                "any_app_file",
                "any_server_file",
                "any_index_file",
                "largest_files"
            ]
        );
        assert_eq!(
            serde_json::Value::Object(FALLBACK_PATTERNS.clone()).to_string(),
            r#"{"any_main_file":["main"],"any_app_file":["app"],"any_server_file":["server","srv"],"any_index_file":["index","idx"],"largest_files":true}"#
        );
    }

    /// Cases run on the old code (CPython 3.12).
    #[test]
    fn test_get_function_patterns_for_language() {
        assert_eq!(get_function_patterns_for_language("python"), ["def {name}"]);
        assert_eq!(get_function_patterns_for_language("PYTHON"), ["def {name}"]);
        assert_eq!(get_function_patterns_for_language("Rust").len(), 8);
        assert_eq!(get_function_patterns_for_language("cobol"), ["{name}("]);
        assert_eq!(get_function_patterns_for_language(""), ["{name}("]);
        let keys: Vec<&str> = FUNCTION_DEFINITION_PATTERNS.keys().copied().collect();
        assert_eq!(keys.first(), Some(&"python"));
        assert_eq!(keys.last(), Some(&"general"));
        assert_eq!(keys.len(), 15);

        for (name, expected) in [
            ("main.py", true),
            ("Main.go", true),
            ("myapp.ts", true),
            ("index.html", false),
            ("setup.py", false),
            ("x.txt", false),
            ("manage.py", true),
            ("app.cpp", true),
            ("Dockerfile", false),
        ] {
            assert_eq!(is_entry_point_file(name), expected, "{name}");
        }
        assert!(is_entry_point_path("src/main/x"));
        assert!(!is_entry_point_path("cmd/x"));
        assert!(!is_entry_point_path("x/y"));
        assert!(has_high_connectivity_potential("util.py", "x/util.py"));
        assert!(has_high_connectivity_potential("foo.py", "src/foo.py"));
        assert!(!has_high_connectivity_potential("foo.py", "foo.py"));
        assert!(has_high_connectivity_potential("Router.ts", "r.ts"));
        assert!(is_critical_function("Main", None));
        assert!(!is_critical_function("foo", Some("")));
        assert!(is_critical_function("foo", Some("EXPORT DEFAULT x")));
        assert!(!is_critical_function("foo", Some("x")));
        assert!(!is_critical_function("foo", None));
    }

    /// Cases run on the old code (CPython 3.12).
    #[test]
    fn test_find_fallback_entry_points_sorts_by_priority() {
        let named = files(&[
            "a/b/c/util.py",
            "src/app.js",
            "cmd/server/main.go",
            "lib/x/index.ts",
            "deep/a/b/c/main.py",
            "README_start.md",
            "scripts/run.sh",
            "MAIN.RS",
            "bin/tool.c",
            "app/Start.java",
        ]);
        assert_eq!(
            paths(&find_fallback_entry_points(&named, 5)),
            [
                "deep/a/b/c/main.py",
                "cmd/server/main.go",
                "src/app.js",
                "MAIN.RS",
                "lib/x/index.ts"
            ]
        );
        assert_eq!(
            paths(&find_fallback_entry_points(&named, 3)),
            ["deep/a/b/c/main.py", "cmd/server/main.go", "src/app.js"]
        );
        assert!(find_fallback_entry_points(&named, 0).is_empty());
        // No name matches: files at most one folder deep, the stable sort keeps ties in order.
        let plain = files(&["a/x.txt", "y.txt", "a/b/z.txt", "q/r.rb"]);
        assert_eq!(
            paths(&find_fallback_entry_points(&plain, 5)),
            ["a/x.txt", "q/r.rb", "y.txt"]
        );
        assert_eq!(
            paths(&find_fallback_entry_points(&plain, 2)),
            ["a/x.txt", "q/r.rb"]
        );
        assert!(find_fallback_entry_points(&[], 5).is_empty());
    }

    /// Cases run on the old code (CPython 3.12).
    #[test]
    fn test_find_fallback_connectivity_files() {
        let all = files(&[
            "src/a.py",
            "tests/test_a.py",
            "b.js",
            "b.js",
            "doc/spec.ts",
            "x/c.go",
            "lib/d.rs",
            "readme.md",
            "e.cpp",
            "core/f.h",
        ]);
        assert_eq!(
            paths(&find_fallback_connectivity_files(&all, 10)),
            ["src/a.py", "lib/d.rs", "core/f.h", "b.js", "x/c.go", "e.cpp"]
        );
        assert_eq!(
            paths(&find_fallback_connectivity_files(&all, 3)),
            ["src/a.py", "lib/d.rs", "core/f.h"]
        );
        assert_eq!(
            paths(&find_fallback_connectivity_files(&all, 2)),
            ["src/a.py", "lib/d.rs"]
        );
        let twice: Vec<CodeFile> = all.iter().chain(all.iter()).cloned().collect();
        assert_eq!(
            paths(&find_fallback_connectivity_files(&twice, 20)),
            [
                "src/a.py", "lib/d.rs", "core/f.h", "src/a.py", "lib/d.rs", "core/f.h", "b.js",
                "x/c.go", "e.cpp",
            ]
        );
        assert!(find_fallback_connectivity_files(&[], 10).is_empty());
    }
}
