//! Artifact analyzer: build, CI, container, packaging, manifest, config, schema and script files as
//! dependency-graph nodes (`codewiki/src/be/dependency_analyzer/analyzers/artifact.py`).
//!
//! The pass runs after the language analyzers over the same file tree and gives one `Node` per artifact
//! file, one `Node` per unit where a cheap parser exists (CI job, compose service, Dockerfile stage,
//! Makefile / automake target, configure option, `package.json` script, entry point), and resolved
//! `CallRelationship`s from artifacts to code components or other artifacts.
//!
//! Offsets into a file's text are byte offsets throughout (the regular expressions give them); where the
//! source adds the length of a made-up text to an offset (code points in Python), the sum is done in code
//! points and turned back into bytes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::utils::patterns::ARTIFACT_LOCKFILES;
use crate::analysis::utils::security::safe_read_head;
use crate::docgen::utils::count_tokens;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::Logger;
use crate::py::re::{self, Pattern, DOTALL, IGNORECASE, MULTILINE, NONE};
use crate::py::{fnmatch, json, path, recursion, text, tomllib};

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.artifact");

/// `Node::component_type` of every artifact node.
pub const ARTIFACT_TYPE: &str = "artifact";
/// `Node::node_type` of the node of a whole artifact file.
pub const ARTIFACT_FILE_NODE_TYPE: &str = "artifact_file";
/// `Node::node_type` of a unit (job, stage, target, script, entry point) of an artifact file.
pub const ARTIFACT_UNIT_NODE_TYPE: &str = "artifact_unit";

/// The artifact classes in the order they use the token budget and are shown.
pub const CLASS_PRIORITY: &[&str] = &[
    "manifest",
    "build",
    "container",
    "ci",
    "packaging",
    "test_infra",
    "schema",
    "config",
    "script",
    "prose",
];

/// The marker added to a cut file head; `{shown}` is the bytes shown, `{total}` the file size.
pub const TRUNCATION_MARKER: &str =
    "\n# [codewiki: truncated - showing first {shown} of {total} bytes]\n";

/// Unit names kept first when a file has more units than `per_file_units` (compared lower-cased).
pub static PRIORITY_UNITS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "all", "build", "test", "tests", "install", "lint", "release", "dev", "start", "ci",
        "docker", "publish", "check", "format", "deploy",
    ])
});

const PROSE_EXTS: &[&str] = &[".md", ".mdx", ".rst", ".txt"];
const CODE_OR_SCRIPT_EXTS: &[&str] = &[
    "py", "sh", "bash", "js", "mjs", "cjs", "ts", "tsx", "jsx", "rb", "ps1", "mk", "toml", "yaml",
    "yml", "json", "cfg", "ini", "java", "kt", "go", "rs", "c", "cc", "cpp", "h", "hpp", "cs",
    "php", "proto", "fbs",
];

/// A path with one of the code/script extensions, not after `\w @ : / $ -`.
pub static PATH_TOKEN_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        &format!(
            r"(?<![\w@:/$-])((?:[\w.-]+/)*[\w.-]+\.(?:{}))\b",
            CODE_OR_SCRIPT_EXTS.join("|")
        ),
        NONE,
    )
});
/// `python[0-9.]* -m <module>`: group 1 is the module.
pub static PYTHON_MODULE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"\bpython[0-9.]*\s+-m\s+([A-Za-z_][\w.]*)", NONE));
/// `make [-flags] <target>`: group 1 is the target.
pub static MAKE_TARGET_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"(?<![\w-])make\s+(?:-[\w-]+\s+)*([A-Za-z0-9][\w./-]*)",
        NONE,
    )
});
/// `npm|pnpm|yarn|bun [run] <script>`: group 1 is the script.
pub static NPM_SCRIPT_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"\b(?:npm|pnpm|yarn|bun)\s+(?:run\s+)?([A-Za-z_][\w:.-]*)",
        NONE,
    )
});
/// `docker [buildx] build .. -f|--file <path>`: group 1 is the path.
pub static DOCKER_BUILD_FILE_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"docker\s+(?:buildx\s+)?build\b[^\n]*?(?:-f|--file)[=\s]+(\S+)",
        NONE,
    )
});

const NPM_RESERVED: &[&str] = &[
    "install",
    "ci",
    "test",
    "run",
    "publish",
    "pack",
    "audit",
    "cache",
    "init",
    "add",
    "remove",
    "update",
    "upgrade",
    "exec",
    "link",
    "login",
    "version",
    "--frozen-lockfile",
    "-g",
    "--global",
];

// ---- classification tables

const DROP_SEGMENTS: &[&str] = &[
    "docs",
    "doc",
    "node_modules",
    "vendor",
    "third_party",
    "dist",
    ".git",
    "fixtures",
    "fixture",
    "testdata",
    "test_data",
    "__snapshots__",
];
const CI_NAMES: &[&str] = &[
    ".gitlab-ci.yml",
    "Jenkinsfile",
    ".travis.yml",
    "azure-pipelines.yml",
    "appveyor.yml",
    ".appveyor.yml",
    "bitbucket-pipelines.yml",
    "cloudbuild.yaml",
    "cloudbuild.yml",
    ".drone.yml",
];
const MANIFEST_NAMES: &[&str] = &[
    "package.json",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "Cargo.toml",
    "go.mod",
    "Gemfile",
    "pnpm-workspace.yaml",
    "lerna.json",
    "nx.json",
    "turbo.json",
    "composer.json",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "build.sbt",
    "Package.swift",
    "build.zig.zon",
    "lake-manifest.json",
    "lean-toolchain",
    "pubspec.yaml",
    "Pipfile",
    "environment.yml",
    "environment.yaml",
    "MANIFEST.in",
    "Procfile",
    "conda.yaml",
    "conda.yml",
];
const MANIFEST_EXTS: &[&str] = &[
    ".gemspec", ".csproj", ".fsproj", ".vbproj", ".sln", ".podspec",
];
static MANIFEST_RES: LazyLock<[Pattern; 2]> = LazyLock::new(|| {
    [
        re::pattern(r"^requirements[\w.-]*\.txt$", NONE),
        re::pattern(r"^tsconfig[\w.-]*\.json$", NONE),
    ]
});
const PACKAGING_EXTS: &[&str] = &[
    ".spec", ".service", ".socket", ".timer", ".plist", ".nuspec", ".wxs", ".desktop",
];
const PACKAGING_TOPS: &[&str] = &["debian", "rpm", "installer", "pkg", "packaging"];
const PACKAGING_PACKAGES_NAMES: &[&str] = &[
    "control",
    "rules",
    "changelog",
    "postinst",
    "prerm",
    "postrm",
    "preinst",
    "copyright",
];
const BUILD_NAMES: &[&str] = &[
    "Makefile",
    "GNUmakefile",
    "build.rs",
    "makefile",
    "CMakeLists.txt",
    "Rakefile",
    "BUILD",
    "BUILD.gn",
    "BUILD.bazel",
    "WORKSPACE",
    "DEPS",
    "meson.build",
    "SConstruct",
    "SConscript",
    "build.xml",
    "gulpfile.js",
    "Gruntfile.js",
    "Herebyfile.mjs",
    "build.zig",
    "lakefile.lean",
    "lakefile.toml",
    // Autotools inputs; the generated configure, Makefile.in and aclocal.m4 are not build sources.
    "configure.ac",
    "configure.in",
    "Makefile.am",
    "acinclude.m4",
];
const BUILD_EXTS: &[&str] = &[
    ".gn", ".gni", ".gradle", ".rake", ".mk", ".cmake", ".bzl", ".ninja", ".sbt", ".am",
];
static BUILD_CONFIG_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^(webpack|rollup|vite|esbuild|tsup|babel)\.config\.[cm]?[jt]s$",
        NONE,
    )
});
const BUILD_TOPS: &[&str] = &["build", "rakelib", "cmake"];
const TEST_INFRA_NAMES: &[&str] = &[
    "pytest.ini",
    "tox.ini",
    "conftest.py",
    ".coveragerc",
    "codecov.yml",
    "karma.conf.js",
    ".nycrc",
    "noxfile.py",
];
static TEST_INFRA_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^(jest|vitest|playwright|cypress|wdio|mocha)\.(config|workspace)\.[\w.]+$",
        NONE,
    )
});
const SCHEMA_EXTS: &[&str] = &[
    ".proto", ".fbs", ".avsc", ".thrift", ".graphql", ".gql", ".capnp", ".xsd", ".wsdl",
];
static SCHEMA_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^(openapi|swagger)[\w.-]*\.(ya?ml|json)$", NONE));
const CONFIG_EXTS: &[&str] = &[
    ".toml",
    ".yml",
    ".yaml",
    ".ini",
    ".cfg",
    ".conf",
    ".options",
    ".properties",
    ".tf",
    ".nix",
    ".editorconfig",
    ".env",
];
const CONFIG_TOPS: &[&str] = &["config", "configs", "conf", "etc", "settings", ".github"];
const SCRIPT_EXTS: &[&str] = &[".sh", ".bash", ".zsh", ".ps1", ".bat", ".cmd"];
const SCRIPT_TOPS: &[&str] = &["bin", "scripts", "script", "tools", "tool", "hack", "ci"];
/// The extensions of source files that are code, not artifacts.
const SOURCE_EXTS: &[&str] = &[
    ".py", ".js", ".ts", ".java", ".rb", ".go", ".rs", ".c", ".cpp", ".cs", ".php", ".kt",
    ".scala", ".sc", ".zig", ".lean", ".vue",
];
static COMPOSE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^(docker-)?compose[.\w-]*\.ya?ml$", NONE));
static README_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"^readme", NONE));
static CONTRIBUTING_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"^contributing", NONE));

// ---- unit parser patterns

static LINE_START_NONSPACE_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"^\S", MULTILINE));
static DOCKER_FROM_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^FROM\s+(?:--platform=\S+\s+)?(\S+)(?:\s+AS\s+(\S+))?",
        IGNORECASE | MULTILINE,
    )
});
static MAKE_RULE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^([A-Za-z0-9][\w./-]*)\s*:(?![:=])(?P<rest>.*)$", NONE));
static MAKE_ASSIGN_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"\s*[?+!]?=", NONE));
static AUTOMAKE_PRODUCT_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^[ \t]*\w+_(?:LTLIBRARIES|LIBRARIES|PROGRAMS)[ \t]*\+?=(?P<value>(?:[^\n]*\\\n)*[^\n]*)",
        MULTILINE,
    )
});
static AUTOMAKE_LIST_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^[ \t]*(?P<var>\w+)[ \t]*\+?=(?P<value>(?:[^\n]*\\\n)*[^\n]*)",
        MULTILINE,
    )
});
static AC_ARG_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"\bAC_ARG_(ENABLE|WITH)\(\s*\[?([\w.-]+)", NONE));
static AC_CONFIG_FILES_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"\bAC_CONFIG_FILES\(\s*\[?([^\])]*)", NONE));
static M4_PATH_CALL_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"\b(?:m4_include|m4_sinclude|AC_CONFIG_SRCDIR)\(\s*\[?([^\])\s]+)",
        NONE,
    )
});
static PYPROJECT_SCRIPTS_SECTION_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^\[(?:project\.(?:gui-)?scripts|tool\.poetry\.scripts)\]\s*$(.*?)(?=^\[|\Z)",
        MULTILINE | DOTALL,
    )
});
static PYPROJECT_SCRIPT_LINE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r#"^\s*([\w.-]+)\s*=\s*["']([\w.]+):([\w.]+)["']"#, NONE));
static SETUP_CFG_CONSOLE_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^console_scripts\s*=\s*$(.*?)(?=^\S|\Z)",
        MULTILINE | DOTALL,
    )
});
static SETUP_CFG_LINE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^\s*([\w.-]+)\s*=\s*([\w.]+):([\w.]+)", NONE));

// ---- reference patterns

static JS_EXT_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"\.(js|mjs|cjs)$", NONE));
static TS_EXT_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"\.(ts|tsx)$", NONE));
static MODULE_NAME_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^[A-Za-z_][\w.]*$", NONE));
static USES_LOCAL_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"uses:\s*\./(\S+)", NONE));
static WORKING_DIR_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"working-directory:\s*(\S+)", NONE));
static COMPOSE_CONTEXT_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^\s+context:\s*(\S+)", MULTILINE));
static COMPOSE_DOCKERFILE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^\s+dockerfile:\s*(\S+)", MULTILINE));
static COMPOSE_BUILD_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^\s+build:\s*(\S+)\s*$", MULTILINE));
static COPY_ADD_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^(?:COPY|ADD)\s+(.*)$", IGNORECASE | MULTILINE));
static FROM_ALIAS_RE: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"--from=(\S+)", NONE));
static RUN_LINE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^(?:ENTRYPOINT|CMD|RUN)\s+(.*)$", IGNORECASE | MULTILINE));
static MAKE_INCLUDE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^(?:-?include|sinclude)\s+(\S+)", MULTILINE));
static AM_INCLUDE_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^include\s+(\S+)", MULTILINE));

// --------------------------------------------------------------------------------------------------
// Types

/// The knobs of `analyze_artifacts`. `Default` gives the source's defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtifactOptions {
    pub enabled: bool,
    pub token_budget: i64,
    pub with_prose: bool,
    pub exclude_patterns: Vec<String>,
    pub per_file_bytes: i64,
    pub per_class_files: usize,
    pub per_file_units: usize,
}

impl Default for ArtifactOptions {
    fn default() -> Self {
        ArtifactOptions {
            enabled: true,
            token_budget: 200_000,
            with_prose: false,
            exclude_patterns: Vec::new(),
            per_file_bytes: 16_384,
            per_class_files: 40,
            per_file_units: 25,
        }
    }
}

/// What the pass gives: the artifact nodes, the relationships (sorted, all resolved) and the index.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtifactAnalysis {
    pub nodes: Vec<Node>,
    pub relationships: Vec<CallRelationship>,
    pub index: Map<String, Value>,
}

/// One file of `build_artifact_index`.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtifactIndexEntry {
    pub path: String,
    pub id: String,
    pub size: usize,
    pub truncated: bool,
    pub units: Vec<String>,
}

// --------------------------------------------------------------------------------------------------
// Ids

/// `"<rel_path>::<the last part of rel_path>"`.
pub fn artifact_file_node_id(rel_path: &str) -> String {
    let rel = to_slash(rel_path);
    let base = path::posix::basename(&rel);
    format!("{rel}::{base}")
}

/// `node.component_type == ARTIFACT_TYPE`.
pub fn is_artifact_node(node: &Node) -> bool {
    node.component_type == ARTIFACT_TYPE
}

/// An artifact node whose `node_type` is `ARTIFACT_FILE_NODE_TYPE`.
pub fn is_artifact_file_node(node: &Node) -> bool {
    is_artifact_node(node) && node.node_type.as_deref() == Some(ARTIFACT_FILE_NODE_TYPE)
}

/// `s.replace(os.sep, "/")`.
fn to_slash(s: &str) -> String {
    if path::SEP == "/" {
        s.to_string()
    } else {
        s.replace(path::SEP, "/")
    }
}

// --------------------------------------------------------------------------------------------------
// Classification

/// `Path(name).suffix`
fn suffix_of(name: &str) -> String {
    path::suffix(&path::from_text(name))
}

/// `str.lower()`
fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// The artifact class of a file (one of `CLASS_PRIORITY`), or `None` when it is not an artifact.
/// `first_line` is only read for a file with no extension under `bin/` or `scripts/`.
pub fn classify_artifact(
    rel_path: &str,
    name: &str,
    size: i64,
    opts: &ArtifactOptions,
    first_line: Option<&str>,
) -> Option<&'static str> {
    let owned_rel = to_slash(rel_path);
    let mut rel = owned_rel.as_str();
    while let Some(rest) = rel.strip_prefix("./") {
        rel = rest;
    }
    let segs: Vec<&str> = rel.split('/').collect();
    let depth = segs.len() - 1;
    let top = if depth > 0 { segs[0] } else { "" };
    let dirs = &segs[..segs.len() - 1];
    let ext = lower(&suffix_of(name));
    let ext = ext.as_str();
    let lower_name = lower(name);
    let lower = lower_name.as_str();

    // ---- hard drops
    if size <= 0 || ARTIFACT_LOCKFILES.contains(name) {
        return None;
    }
    if dirs.iter().any(|seg| DROP_SEGMENTS.contains(seg))
        && !(opts.with_prose && (top == "docs" || top == "doc"))
    {
        return None;
    }
    for pat in &opts.exclude_patterns {
        if fnmatch::fnmatch(rel, pat) || fnmatch::fnmatch(name, pat) {
            return None;
        }
        let trimmed = text::rstrip_chars(pat, "/");
        if !pat.is_empty() && (rel.starts_with(&format!("{trimmed}/")) || dirs.contains(&trimmed)) {
            return None;
        }
    }
    if rel.starts_with(".github/ISSUE_TEMPLATE/") || lower.starts_with("pull_request_template") {
        return None;
    }
    if ["CODEOWNERS", "FUNDING.yml", "funding.yml"].contains(&name) {
        return None;
    }

    let manifest_re_match = MANIFEST_RES.iter().any(|r| r.match_(name).is_some());

    // ---- prose (opt-in)
    if PROSE_EXTS.contains(&ext) && !manifest_re_match {
        if !opts.with_prose {
            return None;
        }
        if depth == 0
            && (README_RE.match_(lower).is_some() || CONTRIBUTING_RE.match_(lower).is_some())
        {
            return Some("prose");
        }
        if (top == "docs" || top == "doc") && [".md", ".mdx", ".rst"].contains(&ext) {
            return Some("prose");
        }
        return None;
    }

    // ---- ci
    if rel.starts_with(".github/workflows/") && [".yml", ".yaml"].contains(&ext) {
        return Some("ci");
    }
    if rel.starts_with(".github/actions/") && ["action.yml", "action.yaml"].contains(&lower) {
        return Some("ci");
    }
    if CI_NAMES.contains(&name) {
        return Some("ci");
    }
    if ["ci", ".circleci", ".buildkite", ".yamato"].contains(&top)
        && [".yml", ".yaml", ".sh"].contains(&ext)
    {
        return Some("ci");
    }

    // ---- container
    if fnmatch::fnmatch(name, "Dockerfile*")
        || lower.ends_with(".dockerfile")
        || lower == "containerfile"
    {
        return Some("container");
    }
    if COMPOSE_RE.match_(lower).is_some() {
        return Some("container");
    }
    if top == "docker"
        && ([".yml", ".yaml", ".sh", ".erb", ".conf", ".env", ".mk"].contains(&ext)
            || lower.contains("makefile")
            || lower.ends_with(".conf.py"))
    {
        return Some("container");
    }

    // ---- manifest (before packaging: packages/*/package.json is a manifest)
    if MANIFEST_NAMES.contains(&name) || MANIFEST_EXTS.contains(&ext) || manifest_re_match {
        return Some("manifest");
    }

    // Source files are code, not artifacts, unless an explicit name rule claims them.
    if SOURCE_EXTS.contains(&ext) {
        if TEST_INFRA_NAMES.contains(&name) {
            return Some("test_infra");
        }
        let build_like = BUILD_NAMES.contains(&name) || BUILD_CONFIG_RE.match_(name).is_some();
        if build_like || TEST_INFRA_RE.match_(name).is_some() {
            return Some(if build_like { "build" } else { "test_infra" });
        }
        return None;
    }

    // ---- packaging
    if PACKAGING_EXTS.contains(&ext) {
        return Some("packaging");
    }
    if PACKAGING_TOPS.contains(&top) {
        return Some("packaging");
    }
    if top == "packages"
        && ([".sh", ".conf", ".spec", ".service"].contains(&ext)
            || PACKAGING_PACKAGES_NAMES.contains(&name))
    {
        return Some("packaging");
    }

    // ---- build
    if BUILD_NAMES.contains(&name)
        || BUILD_EXTS.contains(&ext)
        || BUILD_CONFIG_RE.match_(name).is_some()
        || lower.starts_with(".babelrc")
    {
        return Some("build");
    }
    if BUILD_TOPS.contains(&top) && BUILD_EXTS.contains(&ext) {
        return Some("build");
    }
    if ext == ".m4" && name != "aclocal.m4" && (depth == 0 || top == "m4") {
        return Some("build");
    }

    // ---- test infrastructure
    if TEST_INFRA_NAMES.contains(&name)
        || TEST_INFRA_RE.match_(name).is_some()
        || lower.starts_with(".mocharc")
    {
        return Some("test_infra");
    }

    // ---- schema
    if SCHEMA_EXTS.contains(&ext)
        || SCHEMA_RE.match_(lower).is_some()
        || lower.ends_with(".schema.json")
    {
        return Some("schema");
    }
    if (top == "schema" || top == "schemas") && [".json", ".yml", ".yaml"].contains(&ext) {
        return Some("schema");
    }

    // ---- config
    let is_config_like = CONFIG_EXTS.contains(&ext)
        || (name.starts_with('.') && ["", ".json", ".yml", ".yaml", ".js", ".cjs"].contains(&ext));
    if is_config_like && (depth <= 1 || CONFIG_TOPS.contains(&top)) {
        return Some("config");
    }
    if [".json", ".xml"].contains(&ext)
        && (depth == 0 || ["config", "configs", "conf", "etc"].contains(&top))
    {
        return Some("config");
    }

    // ---- script
    if SCRIPT_EXTS.contains(&ext) && (depth <= 2 || SCRIPT_TOPS.contains(&top)) {
        return Some("script");
    }
    if ext.is_empty()
        && (top == "bin" || top == "scripts")
        && first_line.is_some_and(|l| l.starts_with("#!"))
    {
        return Some("script");
    }

    None
}

// --------------------------------------------------------------------------------------------------
// Unit parsers

/// A unit of a file: `(name, start, end)`, byte offsets into the file's text.
type Unit = (String, usize, usize);

/// `text[start:end]` by byte offsets (clipped; empty when `start >= end`).
fn slice_bytes(s: &str, start: usize, end: usize) -> &str {
    let end = end.min(s.len());
    if start >= end {
        return "";
    }
    s.get(start..end).unwrap_or("")
}

/// `text.count("\n", 0, offset) + 1`, `offset` a byte offset.
fn line_of(s: &str, offset: usize) -> i64 {
    let end = offset.min(s.len());
    s.as_bytes()[..end].iter().filter(|&&b| b == b'\n').count() as i64 + 1
}

/// The byte offset `start` moved on by the length (code points) of `added`, clipped to the end.
fn advance_chars(s: &str, start: usize, added: &str) -> usize {
    text::byte_offset(s, text::char_offset(s, start) + text::char_len(added))
}

/// A pattern built from data; an `Err` (which escaped text cannot give) is read as "no match".
fn compile_data(pattern: &str, flags: re::Flags) -> Option<Pattern> {
    re::compile(pattern, flags).ok()
}

/// The direct children of a top-level YAML mapping such as `jobs:` or `services:`.
fn yaml_children(s: &str, top_key: &str) -> Vec<Unit> {
    let Some(head_re) = compile_data(
        &format!(r"^{}:[ \t]*(?:#.*)?$", re::escape(top_key)),
        MULTILINE,
    ) else {
        return Vec::new();
    };
    let Some(m) = head_re.search(s) else {
        return Vec::new();
    };
    let body_start = m.end();
    let next_pos = body_start + 1;
    let nxt = if next_pos <= s.len() {
        LINE_START_NONSPACE_RE.search_from(s, next_pos)
    } else {
        None
    };
    let body_end = nxt.map_or(s.len(), |n| n.start());
    let body = slice_bytes(s, body_start, body_end);
    let mut indent = 0usize;
    for line in text::splitlines(body, false) {
        if !text::strip(line).is_empty() && !text::lstrip(line).starts_with('#') {
            indent = line.len() - text::lstrip_chars(line, " ").len();
            break;
        }
    }
    if indent == 0 {
        return Vec::new();
    }
    let Some(child_re) = compile_data(
        &format!(r#"^ {{{indent}}}([A-Za-z_"'][\w."'-]*):[ \t]*(?:#.*)?$"#),
        MULTILINE,
    ) else {
        return Vec::new();
    };
    let matches = child_re.finditer(body);
    let mut units = Vec::with_capacity(matches.len());
    for (i, cm) in matches.iter().enumerate() {
        let start = body_start + cm.start();
        let end = body_start + matches.get(i + 1).map_or(body.len(), |n| n.start());
        let name = text::strip_chars(cm.group(1).unwrap_or(""), "\"'").to_string();
        units.push((name, start, end));
    }
    units
}

/// The stages of a Dockerfile (none for a single stage without a name).
fn dockerfile_units(s: &str) -> Vec<Unit> {
    let matches = DOCKER_FROM_RE.finditer(s);
    let unnamed_single = matches.len() == 1 && matches[0].group(2).map_or(true, str::is_empty);
    if matches.is_empty() || unnamed_single {
        return Vec::new();
    }
    let mut units = Vec::with_capacity(matches.len());
    for (i, m) in matches.iter().enumerate() {
        let name = match m.group(2) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => format!("stage_{i}"),
        };
        let end = matches.get(i + 1).map_or(s.len(), |n| n.start());
        units.push((name, m.start(), end));
    }
    units
}

/// The explicit targets of a Makefile, each spanning its header line and its recipe lines.
fn makefile_units(s: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let lines: Vec<&str> = s.split('\n').collect();
    let mut offsets = Vec::with_capacity(lines.len());
    let mut pos = 0usize;
    for line in &lines {
        offsets.push(pos);
        pos += line.len() + 1;
    }
    let mut i = 0;
    while i < lines.len() {
        let target = MAKE_RULE_RE.match_(lines[i]).and_then(|m| {
            let name = m.group(1).unwrap_or("");
            let rest = m.name("rest").unwrap_or("");
            let skip = name.contains('%')
                || name.contains('$')
                || name.starts_with('.')
                || MAKE_ASSIGN_RE.match_(rest).is_some();
            (!skip).then(|| name.to_string())
        });
        let Some(name) = target else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < lines.len()
            && (lines[j].starts_with('\t')
                || (text::strip(lines[j]).is_empty()
                    && j + 1 < lines.len()
                    && lines[j + 1].starts_with('\t')))
        {
            j += 1;
        }
        let end = if j < lines.len() {
            offsets[j] - 1
        } else {
            s.len()
        };
        if seen.insert(name.clone()) {
            units.push((name, offsets[i], end));
        }
        i = j;
    }
    units
}

/// `value.replace("\\\n", " ").split()`
fn automake_words(value: &str) -> Vec<String> {
    let joined = value.replace("\\\n", " ");
    text::split_whitespace(&joined)
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Automake's canonical variable prefix of a product (`libfoo.la` -> `libfoo_la`).
fn automake_canonical(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '@' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The programs and libraries a `Makefile.am` builds, then the explicit targets of its rules.
fn automake_units(s: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for m in AUTOMAKE_PRODUCT_RE.finditer(s) {
        for product in automake_words(m.name("value").unwrap_or("")) {
            if product.contains('$') || seen.contains(&product) {
                continue;
            }
            seen.insert(product.clone());
            units.push((product, m.start(), m.end()));
        }
    }
    for (name, start, end) in makefile_units(s) {
        if seen.insert(name.clone()) {
            units.push((name, start, end));
        }
    }
    units
}

/// Every `VAR = words` / `VAR += words` list, joined across lines.
fn automake_lists(s: &str) -> IndexMap<String, Vec<String>> {
    let mut lists: IndexMap<String, Vec<String>> = IndexMap::new();
    for m in AUTOMAKE_LIST_RE.finditer(s) {
        let var = m.name("var").unwrap_or("").to_string();
        lists
            .entry(var)
            .or_default()
            .extend(automake_words(m.name("value").unwrap_or("")));
    }
    lists
}

/// The offset just past the m4 call whose `(` follows `start`.
fn m4_call_end(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    let Some(open) = s.get(start..).and_then(|rest| rest.find('(')) else {
        return s.len();
    };
    let mut depth = 0i64;
    for (i, &b) in bytes.iter().enumerate().skip(start + open) {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
    }
    s.len()
}

/// The `--enable-x` / `--with-x` options a `configure.ac` declares.
fn configure_ac_units(s: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for m in AC_ARG_RE.finditer(s) {
        let name = format!(
            "--{}-{}",
            lower(m.group(1).unwrap_or("")),
            m.group(2).unwrap_or("")
        );
        if seen.insert(name.clone()) {
            units.push((name, m.start(), m4_call_end(s, m.start())));
        }
    }
    units
}

/// A `package.json` script unit: `(name, start, end, text)`.
type ScriptUnit = (String, usize, usize, String);

/// The scripts of a `package.json` and the parsed object (`None` when the text is not a JSON object).
fn package_json_units(s: &str) -> (Vec<ScriptUnit>, Option<Map<String, Value>>) {
    let data = match json::loads(s) {
        Ok(Value::Object(map)) => map,
        _ => return (Vec::new(), None),
    };
    let mut units = Vec::new();
    if let Some(Value::Object(scripts)) = data.get("scripts") {
        for (k, v) in scripts {
            if !v.is_string() {
                continue;
            }
            let mut one = Map::new();
            one.insert(k.clone(), v.clone());
            let unit_text = json::dumps(&Value::Object(one), &json::DumpOptions::default());
            let start = compile_data(&format!(r#""{}"\s*:"#, re::escape(k)), NONE)
                .and_then(|p| p.search(s).map(|m| m.start()))
                .unwrap_or(0);
            let end = advance_chars(s, start, &unit_text);
            units.push((k.clone(), start, end, unit_text));
        }
    }
    (units, Some(data))
}

/// A console-script entry point: `(name, start, end, module, func)`.
type EntryUnit = (String, usize, usize, String, String);

/// `[project] scripts` / `gui-scripts` and `[tool.poetry] scripts` of a parsed `pyproject.toml`.
/// `Err` when a step of the source would raise (`tool` that is not a table).
fn pyproject_tables(data: &Value) -> Result<IndexMap<String, Value>, ()> {
    let mut tables: IndexMap<String, Value> = IndexMap::new();
    let Value::Object(doc) = data else {
        return Ok(tables);
    };
    if let Some(Value::Object(proj)) = doc.get("project") {
        for key in ["scripts", "gui-scripts"] {
            if let Some(Value::Object(val)) = proj.get(key) {
                for (k, v) in val {
                    tables.insert(k.clone(), v.clone());
                }
            }
        }
    }
    // data.get("tool", {}).get("poetry", {}): `.get` fails on a `tool` that is not a table.
    let poetry = match doc.get("tool") {
        None => None,
        Some(Value::Object(tool)) => tool.get("poetry"),
        Some(_) => return Err(()),
    };
    if let Some(Value::Object(poetry)) = poetry {
        if let Some(Value::Object(scripts)) = poetry.get("scripts") {
            for (k, v) in scripts {
                tables.insert(k.clone(), v.clone());
            }
        }
    }
    Ok(tables)
}

/// The console-script entry points of a `pyproject.toml` (`pyproject`) or a `setup.cfg`.
fn entry_point_units(s: &str, pyproject: bool) -> Vec<EntryUnit> {
    let mut results = Vec::new();
    if pyproject {
        let mut tables = tomllib::loads(s)
            .ok()
            .and_then(|data| pyproject_tables(&data).ok())
            .unwrap_or_default();
        if tables.is_empty() {
            for sec in PYPROJECT_SCRIPTS_SECTION_RE.finditer(s) {
                for line in text::splitlines(sec.group(1).unwrap_or(""), false) {
                    if let Some(lm) = PYPROJECT_SCRIPT_LINE_RE.match_(line) {
                        tables.insert(
                            lm.group(1).unwrap_or("").to_string(),
                            Value::String(format!(
                                "{}:{}",
                                lm.group(2).unwrap_or(""),
                                lm.group(3).unwrap_or("")
                            )),
                        );
                    }
                }
            }
        }
        for (name, target) in &tables {
            let Value::String(target) = target else {
                continue;
            };
            let Some((module, func)) = target.split_once(':') else {
                continue;
            };
            let start = compile_data(&format!(r"^\s*{}\s*=", re::escape(name)), MULTILINE)
                .and_then(|p| p.search(s).map(|m| m.start()))
                .unwrap_or(0);
            let snippet = format!("{name} = \"{target}\"");
            let end = advance_chars(s, start, &snippet);
            results.push((
                name.clone(),
                start,
                end,
                text::strip(module).to_string(),
                text::strip(func).to_string(),
            ));
        }
    } else if let Some(m) = SETUP_CFG_CONSOLE_RE.search(s) {
        for line in text::splitlines(m.group(1).unwrap_or(""), false) {
            if let Some(lm) = SETUP_CFG_LINE_RE.match_(line) {
                let pos = s.find(line).unwrap_or(0);
                results.push((
                    lm.group(1).unwrap_or("").to_string(),
                    pos,
                    advance_chars(s, pos, line),
                    lm.group(2).unwrap_or("").to_string(),
                    lm.group(3).unwrap_or("").to_string(),
                ));
            }
        }
    }
    results
}

/// The first `cap` units, those named in `PRIORITY_UNITS` first, when there are more than `cap`.
fn prioritise_units<T>(units: Vec<T>, cap: usize, name: impl Fn(&T) -> &str) -> Vec<T> {
    if units.len() <= cap {
        return units;
    }
    let (mut prio, rest): (Vec<T>, Vec<T>) = units
        .into_iter()
        .partition(|u| PRIORITY_UNITS.contains(lower(name(u)).as_str()));
    prio.extend(rest);
    prio.truncate(cap);
    prio
}

// --------------------------------------------------------------------------------------------------
// Reference resolution

/// Maps textual references (paths, `module:function`) to known node ids.
struct Resolver {
    code_ids: HashSet<String>,
    /// The top-level components of each file, by relative path (tree order).
    by_path: IndexMap<String, Vec<String>>,
    /// Each key of `by_path` with a final `.ts` / `.tsx` taken off (for the tail fallback).
    by_path_stems: Vec<(String, String)>,
    tree_dirs: HashSet<String>,
    artifact_ids: HashSet<String>,
    artifact_files: HashSet<String>,
}

impl Resolver {
    fn new(code_functions: &[Node], tree_dirs: HashSet<String>) -> Resolver {
        let mut code_ids = HashSet::new();
        let mut by_path: IndexMap<String, Vec<String>> = IndexMap::new();
        for f in code_functions {
            if f.id.is_empty() {
                continue;
            }
            code_ids.insert(f.id.clone());
            if f.class_name.as_deref().is_some_and(|c| !c.is_empty()) {
                continue; // only top-level definitions represent a file
            }
            let rel = to_slash(&f.relative_path);
            if !rel.is_empty() {
                by_path.entry(rel).or_default().push(f.id.clone());
            }
        }
        let by_path_stems = by_path
            .keys()
            .map(|p| (p.clone(), TS_EXT_RE.sub("", p, 0)))
            .collect();
        Resolver {
            code_ids,
            by_path,
            by_path_stems,
            tree_dirs,
            artifact_ids: HashSet::new(),
            artifact_files: HashSet::new(),
        }
    }

    fn known(&self, node_id: &str) -> bool {
        self.code_ids.contains(node_id) || self.artifact_ids.contains(node_id)
    }

    fn first_ten(&self, key: &str) -> Vec<String> {
        self.by_path
            .get(key)
            .map(|ids| ids.iter().take(10).cloned().collect())
            .unwrap_or_default()
    }

    fn resolve_path(&self, reference: &str, base_dir: &str) -> Vec<String> {
        let r = text::strip_chars(text::strip(reference), "\"'`");
        if r.is_empty() || r.chars().any(|ch| "*?$[{}<>|".contains(ch)) {
            return Vec::new();
        }
        if ["http://", "https://", "/", "..", "~"]
            .iter()
            .any(|p| r.starts_with(p))
            || r.contains("://")
        {
            return Vec::new();
        }
        let r = r.strip_prefix("./").unwrap_or(r);
        let cand = if base_dir.is_empty() {
            path::posix::normpath(r)
        } else {
            path::posix::normpath(&path::posix::join(base_dir, &[r]))
        };
        if cand == "." || cand.is_empty() || cand.starts_with("../") {
            return Vec::new();
        }
        if self.tree_dirs.contains(&cand) {
            return Vec::new();
        }
        if self.by_path.contains_key(&cand) {
            return self.first_ten(&cand);
        }
        if self.artifact_files.contains(&cand) {
            return vec![artifact_file_node_id(&cand)];
        }
        // dist/lib path -> source fallback: unique match on the last two segments
        let parts: Vec<&str> = cand.split('/').collect();
        if parts.len() >= 2 {
            let tail = parts[parts.len() - 2..].join("/");
            let stem_tail = JS_EXT_RE.sub("", &tail, 0);
            let slash_tail = format!("/{tail}");
            let slash_stem = format!("/{stem_tail}");
            let mut hits = self.by_path_stems.iter().filter(|(p, stem)| {
                *p == tail || p.ends_with(&slash_tail) || stem.ends_with(&slash_stem)
            });
            if let (Some((only, _)), None) = (hits.next(), hits.next()) {
                return self.first_ten(only);
            }
        }
        Vec::new()
    }

    fn resolve_module(&self, module: &str, func: Option<&str>) -> Vec<String> {
        let module = text::strip(module);
        if module.is_empty() || MODULE_NAME_RE.match_(module).is_none() {
            return Vec::new();
        }
        let mod_path = module.replace('.', "/");
        let candidates = [
            format!("{mod_path}.py"),
            format!("{mod_path}/__init__.py"),
            format!("src/{mod_path}.py"),
            format!("{mod_path}/__main__.py"),
        ];
        if let Some(func) = func.filter(|f| !f.is_empty()) {
            for p in &candidates {
                let fid = format!("{p}::{func}");
                if self.code_ids.contains(&fid) {
                    return vec![fid];
                }
            }
        }
        for p in &candidates {
            if self.by_path.contains_key(p) {
                return self.first_ten(p);
            }
        }
        Vec::new()
    }
}

/// The units of each artifact file, by relative path.
type ArtifactUnits = IndexMap<String, BTreeSet<String>>;

fn has_unit(artifact_units: &ArtifactUnits, rel: &str, unit: &str) -> bool {
    artifact_units
        .get(rel)
        .is_some_and(|units| units.contains(unit))
}

/// `posixpath.normpath(posixpath.join(base_dir, name)) if base_dir else name`
fn beside(base_dir: &str, name: &str) -> String {
    if base_dir.is_empty() {
        name.to_string()
    } else {
        path::posix::normpath(&path::posix::join(base_dir, &[name]))
    }
}

/// The ids referenced by shell-ish text (CI `run:` blocks, RUN lines, recipes, npm script values).
fn refs_from_shell_text(
    s: &str,
    resolver: &Resolver,
    base_dir: &str,
    artifact_units: &ArtifactUnits,
) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for m in PATH_TOKEN_RE.finditer(s) {
        found.extend(resolver.resolve_path(m.group(1).unwrap_or(""), base_dir));
    }
    for m in PYTHON_MODULE_RE.finditer(s) {
        found.extend(resolver.resolve_module(m.group(1).unwrap_or(""), None));
    }
    for m in MAKE_TARGET_RE.finditer(s) {
        let target = m.group(1).unwrap_or("");
        for mk in ["Makefile", "GNUmakefile", "makefile"] {
            let mk_path = beside(base_dir, mk);
            if has_unit(artifact_units, &mk_path, target) {
                found.insert(format!("{mk_path}::{target}"));
            }
        }
    }
    for m in NPM_SCRIPT_RE.finditer(s) {
        let script = m.group(1).unwrap_or("");
        if NPM_RESERVED.contains(&script) {
            continue;
        }
        let pj = beside(base_dir, "package.json");
        if has_unit(artifact_units, &pj, script) {
            found.insert(format!("{pj}::{script}"));
        }
    }
    for m in DOCKER_BUILD_FILE_RE.finditer(s) {
        found.extend(resolver.resolve_path(m.group(1).unwrap_or(""), base_dir));
    }
    found
}

// --------------------------------------------------------------------------------------------------
// The file tree (free JSON)

/// Python's truth test of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `type(v).__name__` of a JSON value as Python holds it.
fn py_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `v or None` as an option (a falsy value is `None`).
fn truthy_value(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| truthy(v))
}

/// `(node.get("path") or "").replace(os.sep, "/")`
fn node_path(node: &Map<String, Value>) -> Result<String, AnyError> {
    match truthy_value(node.get("path")) {
        None => Ok(String::new()),
        Some(Value::String(s)) => Ok(to_slash(s)),
        Some(other) => Err(BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'replace'",
            py_type_name(other)
        ))
        .into()),
    }
}

/// One file of the tree: the path (with `/`), and the `name` and `_size_bytes` of its entry.
struct TreeFile {
    path: String,
    name: Option<Value>,
    size: Option<Value>,
}

/// The files (tree order) and the folder paths of the tree.
fn walk_tree(tree: Option<&Value>) -> Result<(Vec<TreeFile>, HashSet<String>), AnyError> {
    recursion::frame(|| {
        let mut files = Vec::new();
        let mut dirs = HashSet::new();
        if let Some(tree) = tree {
            walk(tree, &mut files, &mut dirs)?;
        }
        Ok((files, dirs))
    })
}

fn walk(
    node: &Value,
    files: &mut Vec<TreeFile>,
    dirs: &mut HashSet<String>,
) -> Result<(), AnyError> {
    recursion::frame(|| {
        if !truthy(node) {
            return Ok(());
        }
        let Value::Object(node) = node else {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'get'",
                py_type_name(node)
            ))
            .into());
        };
        let kind = node.get("type").and_then(Value::as_str);
        if kind == Some("file") {
            let p = node_path(node)?;
            files.push(TreeFile {
                path: p,
                name: node.get("name").cloned(),
                size: node.get("_size_bytes").cloned(),
            });
        } else if kind == Some("directory") {
            let p = node_path(node)?;
            if p != "." && !p.is_empty() {
                dirs.insert(p);
            }
            match truthy_value(node.get("children")) {
                None => {}
                Some(Value::Array(children)) => {
                    for child in children {
                        walk(child, files, dirs)?;
                    }
                }
                Some(Value::Object(children)) => {
                    for key in children.keys() {
                        walk(&Value::String(key.clone()), files, dirs)?;
                    }
                }
                Some(Value::String(s)) => {
                    for c in s.chars() {
                        walk(&Value::String(c.to_string()), files, dirs)?;
                    }
                }
                Some(other) => {
                    return Err(BuiltinError::TypeError(format!(
                        "'{}' object is not iterable",
                        py_type_name(other)
                    ))
                    .into());
                }
            }
        }
        Ok(())
    })
}

/// `int(s)` of a text, base 10 (ASCII digits; a value past `i64` is clamped).
fn int_of_str(raw: &str) -> Result<i64, AnyError> {
    let invalid = || -> AnyError {
        BuiltinError::ValueError(format!(
            "invalid literal for int() with base 10: {}",
            crate::py::fmt::repr_str(raw)
        ))
        .into()
    };
    let s = text::strip(raw);
    let (negative, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return Err(invalid());
    }
    let mut value: i128 = 0;
    for c in digits.chars() {
        match c {
            '_' => {}
            '0'..='9' => {
                value = (value * 10 + i128::from(c as u8 - b'0')).min(i128::from(u64::MAX) * 2);
            }
            _ => return Err(invalid()),
        }
    }
    let value = if negative { -value } else { value };
    Ok(value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
}

/// `int(f.get("_size_bytes") or 0)`
fn size_of(v: Option<&Value>) -> Result<i64, AnyError> {
    let Some(v) = truthy_value(v) else {
        return Ok(0);
    };
    match v {
        Value::Bool(_) => Ok(1),
        Value::Number(n) => Ok(if let Some(i) = n.as_i64() {
            i
        } else if n.is_u64() {
            i64::MAX
        } else {
            // a float is cut toward zero (saturating)
            n.as_f64().map_or(0, |x| x.trunc() as i64)
        }),
        Value::String(s) => int_of_str(s),
        other => Err(BuiltinError::TypeError(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            py_type_name(other)
        ))
        .into()),
    }
}

/// The first line of a file head (256 bytes), or `None` when it cannot be read or is binary.
fn first_line(base_dir: &str, target: &str) -> Option<String> {
    match safe_read_head(base_dir, target, 256) {
        Ok((head, _, false)) => Some(head.split('\n').next().unwrap_or("").to_string()),
        _ => None,
    }
}

// --------------------------------------------------------------------------------------------------
// Main entry

/// A file the classifier kept: its path, name and the tree's size.
struct Candidate {
    path: String,
    name: String,
    size: i64,
}

/// What the index keeps of one class.
#[derive(Default)]
struct ClassIndex {
    files: Vec<Value>,
    omitted_by_class_cap: Vec<String>,
    not_loaded_budget: Vec<String>,
}

/// A file whose head was read within the budget.
struct Loaded {
    cls: &'static str,
    path: String,
    name: String,
    size: i64,
    text: String,
    truncated: bool,
}

/// A unit node still to be made.
struct UnitSpec {
    cls: &'static str,
    rel: String,
    name: String,
    text: String,
    start_line: i64,
    end_line: i64,
}

/// `len(text.encode("utf-8", "replace"))`: an escaped byte of a file name is one `?`.
fn utf8_replace_len(s: &str) -> usize {
    s.chars()
        .map(|c| {
            if text::is_escaped_byte(c) {
                1
            } else {
                c.len_utf8()
            }
        })
        .sum()
}

/// The text of `Path(repo_dir) / rel`.
fn file_path_of(repo_dir: &str, rel: &str) -> String {
    path::pure(&path::join(repo_dir, &[rel]))
}

/// The node of an artifact file or unit.
#[allow(clippy::too_many_arguments)]
fn make_node(
    repo_dir: &str,
    rel: &str,
    name: &str,
    cls: &str,
    source: &str,
    node_type: &str,
    start_line: i64,
    end_line: i64,
) -> Node {
    let id = format!("{rel}::{name}");
    let display_name = if node_type == ARTIFACT_FILE_NODE_TYPE {
        rel.to_string()
    } else {
        id.clone()
    };
    Node {
        source_code: Some(source.to_string()),
        start_line,
        end_line,
        has_docstring: false,
        docstring: String::new(),
        parameters: Some(Vec::new()),
        node_type: Some(node_type.to_string()),
        display_name: Some(display_name),
        component_id: Some(id.clone()),
        artifact_class: Some(cls.to_string()),
        ..Node::new(id, name, ARTIFACT_TYPE, file_path_of(repo_dir, rel), rel)
    }
}

/// `fnmatch(name, "Dockerfile*") or lower.endswith(".dockerfile")`
fn is_dockerfile(name: &str, lower_name: &str) -> bool {
    fnmatch::fnmatch(name, "Dockerfile*") || lower_name.ends_with(".dockerfile")
}

/// `lower in {"makefile", "gnumakefile"} or lower.endswith(".mk")`
fn is_makefile(lower_name: &str) -> bool {
    lower_name == "makefile" || lower_name == "gnumakefile" || lower_name.ends_with(".mk")
}

/// Turns the artifact files of `file_tree` into nodes, unit nodes and edges.
pub fn analyze_artifacts(
    file_tree: Option<&Value>,
    repo_dir: &str,
    code_functions: &[Node],
    opts: Option<&ArtifactOptions>,
) -> Result<ArtifactAnalysis, AnyError> {
    recursion::frame(|| {
        let defaults = ArtifactOptions::default();
        let opts = opts.unwrap_or(&defaults);
        analyze(file_tree, repo_dir, code_functions, opts)
    })
}

fn analyze(
    file_tree: Option<&Value>,
    repo_dir: &str,
    code_functions: &[Node],
    opts: &ArtifactOptions,
) -> Result<ArtifactAnalysis, AnyError> {
    let base_dir = path::pure(repo_dir);
    let (files, tree_dirs) = walk_tree(file_tree)?;

    // 1. classify (no reads except a shebang sniff)
    let mut candidates: IndexMap<&'static str, Vec<Candidate>> =
        CLASS_PRIORITY.iter().map(|c| (*c, Vec::new())).collect();
    for f in &files {
        let rel = &f.path;
        let name = match truthy_value(f.name.as_ref()) {
            Some(Value::String(s)) => s.clone(),
            _ => path::posix::basename(rel),
        };
        let size = size_of(f.size.as_ref())?;
        let top = rel.split('/').next().unwrap_or("");
        let first = if suffix_of(&name).is_empty()
            && (top == "bin" || top == "scripts")
            && rel.contains('/')
        {
            first_line(&base_dir, &file_path_of(repo_dir, rel))
        } else {
            None
        };
        if let Some(cls) = classify_artifact(rel, &name, size, opts, first.as_deref()) {
            if let Some(list) = candidates.get_mut(cls) {
                list.push(Candidate {
                    path: rel.clone(),
                    name,
                    size,
                });
            }
        }
    }

    // 2. per-class cap
    let mut index_classes: IndexMap<&'static str, ClassIndex> = IndexMap::new();
    let mut selected: Vec<(&'static str, Candidate)> = Vec::new();
    for &cls in CLASS_PRIORITY {
        let mut items = candidates.swap_remove(cls).unwrap_or_default();
        items.sort_by(|a, b| {
            let ka = (a.path.matches('/').count(), &a.path);
            let kb = (b.path.matches('/').count(), &b.path);
            ka.cmp(&kb)
        });
        let omitted = items.split_off(opts.per_class_files.min(items.len()));
        index_classes.insert(
            cls,
            ClassIndex {
                omitted_by_class_cap: omitted.iter().take(50).map(|d| d.path.clone()).collect(),
                ..ClassIndex::default()
            },
        );
        selected.extend(items.into_iter().map(|d| (cls, d)));
    }

    // 3./4. read heads within the budget, in class priority order
    let mut resolver = Resolver::new(code_functions, tree_dirs);
    let mut loaded: Vec<Loaded> = Vec::new();
    let mut tokens_used: i64 = 0;
    for (cls, info) in selected {
        let target = file_path_of(repo_dir, &info.path);
        let (mut head, total, is_binary) =
            match safe_read_head(&base_dir, &target, opts.per_file_bytes) {
                Ok(read) => read,
                Err(e) => {
                    LOGGER.debug(&format!("Skipping artifact {}: {}", info.path, e));
                    continue;
                }
            };
        if is_binary || text::strip(&head).is_empty() {
            continue;
        }
        let truncated = i128::from(total) > i128::from(opts.per_file_bytes);
        if truncated {
            let marker = TRUNCATION_MARKER
                .replace("{shown}", &utf8_replace_len(&head).to_string())
                .replace("{total}", &total.to_string());
            head.push_str(&marker);
        }
        let n_tokens = i64::try_from(count_tokens(&head)?).unwrap_or(i64::MAX);
        if tokens_used.saturating_add(n_tokens) > opts.token_budget {
            if let Some(ci) = index_classes.get_mut(cls) {
                ci.not_loaded_budget.push(info.path);
            }
            continue;
        }
        tokens_used += n_tokens;
        resolver.artifact_files.insert(info.path.clone());
        resolver
            .artifact_ids
            .insert(artifact_file_node_id(&info.path));
        loaded.push(Loaded {
            cls,
            path: info.path,
            name: info.name,
            size: info.size,
            text: head,
            truncated,
        });
    }

    // 5. nodes, units and edges
    let mut nodes: Vec<Node> = Vec::new();
    let mut artifact_units: ArtifactUnits = IndexMap::new();
    let mut unit_specs: Vec<UnitSpec> = Vec::new();

    // First pass: file nodes + unit discovery (so cross-file unit refs resolve).
    for l in &loaded {
        let (rel, name, s) = (l.path.as_str(), l.name.as_str(), l.text.as_str());
        let line_count = s.matches('\n').count() as i64 + 1;
        nodes.push(make_node(
            repo_dir,
            rel,
            name,
            l.cls,
            s,
            ARTIFACT_FILE_NODE_TYPE,
            1,
            line_count,
        ));
        let lower_name = lower(name);
        let mut units: Vec<Unit> = Vec::new();
        if l.cls == "ci" && rel.starts_with(".github/workflows/") {
            units = yaml_children(s, "jobs");
        } else if l.cls == "container" && COMPOSE_RE.match_(&lower_name).is_some() {
            units = yaml_children(s, "services");
        } else if l.cls == "container" && is_dockerfile(name, &lower_name) {
            units = dockerfile_units(s);
        } else if is_makefile(&lower_name) {
            units = makefile_units(s);
        } else if lower_name.ends_with(".am") {
            units = automake_units(s);
        } else if lower_name == "configure.ac" || lower_name == "configure.in" {
            units = configure_ac_units(s);
        } else if name == "package.json" {
            let (pj_units, _) = package_json_units(s);
            for (uname, start, end, utext) in
                prioritise_units(pj_units, opts.per_file_units, |u| u.0.as_str())
            {
                unit_specs.push(UnitSpec {
                    cls: l.cls,
                    rel: rel.to_string(),
                    name: uname.clone(),
                    text: utext,
                    start_line: line_of(s, start),
                    end_line: line_of(s, end),
                });
                artifact_units
                    .entry(rel.to_string())
                    .or_default()
                    .insert(uname);
            }
        } else if name == "pyproject.toml" || name == "setup.cfg" {
            let entries = entry_point_units(s, name == "pyproject.toml");
            for (uname, start, end, module, func) in
                prioritise_units(entries, opts.per_file_units, |u| u.0.as_str())
            {
                unit_specs.push(UnitSpec {
                    cls: l.cls,
                    rel: rel.to_string(),
                    name: uname.clone(),
                    text: format!("{uname} = {module}:{func}"),
                    start_line: line_of(s, start),
                    end_line: line_of(s, end),
                });
                artifact_units
                    .entry(rel.to_string())
                    .or_default()
                    .insert(uname);
            }
        }
        for (uname, start, end) in prioritise_units(units, opts.per_file_units, |u| u.0.as_str()) {
            unit_specs.push(UnitSpec {
                cls: l.cls,
                rel: rel.to_string(),
                name: uname.clone(),
                text: format!("{}\n", text::rstrip(slice_bytes(s, start, end))),
                start_line: line_of(s, start),
                end_line: line_of(s, start.max(end.saturating_sub(1))),
            });
            artifact_units
                .entry(rel.to_string())
                .or_default()
                .insert(uname);
        }
        let units_of_file: Vec<Value> = artifact_units
            .get(rel)
            .map(|u| u.iter().map(|n| Value::String(n.clone())).collect())
            .unwrap_or_default();
        let mut entry = Map::new();
        entry.insert("path".into(), Value::String(rel.to_string()));
        entry.insert("bytes".into(), Value::from(l.size));
        entry.insert("truncated".into(), Value::Bool(l.truncated));
        entry.insert("loaded".into(), Value::Bool(true));
        entry.insert("units".into(), Value::Array(units_of_file));
        if let Some(ci) = index_classes.get_mut(l.cls) {
            ci.files.push(Value::Object(entry));
        }
    }

    for spec in unit_specs {
        let uid = format!("{}::{}", spec.rel, spec.name);
        if resolver.known(&uid) {
            continue; // unit name collides with the file node name; keep the file node
        }
        nodes.push(make_node(
            repo_dir,
            &spec.rel,
            &spec.name,
            spec.cls,
            &spec.text,
            ARTIFACT_UNIT_NODE_TYPE,
            spec.start_line,
            spec.end_line,
        ));
        resolver.artifact_ids.insert(uid);
    }

    // Second pass: edges.
    let mut edges = Edges {
        resolver: &resolver,
        set: BTreeSet::new(),
    };
    for l in &loaded {
        edges.add_file(l, &artifact_units)?;
    }
    let relationships: Vec<CallRelationship> = edges
        .set
        .into_iter()
        .map(|(caller, callee)| CallRelationship {
            is_resolved: true,
            ..CallRelationship::new(caller, callee)
        })
        .collect();

    let mut caps = Map::new();
    caps.insert("per_file_bytes".into(), Value::from(opts.per_file_bytes));
    caps.insert(
        "per_class_files".into(),
        Value::from(opts.per_class_files as u64),
    );
    caps.insert(
        "per_file_units".into(),
        Value::from(opts.per_file_units as u64),
    );
    let mut classes = Map::new();
    for (cls, v) in index_classes {
        if v.files.is_empty() && v.omitted_by_class_cap.is_empty() && v.not_loaded_budget.is_empty()
        {
            continue;
        }
        let mut entry = Map::new();
        entry.insert("files".into(), Value::Array(v.files));
        entry.insert(
            "omitted_by_class_cap".into(),
            strings(v.omitted_by_class_cap),
        );
        entry.insert("not_loaded_budget".into(), strings(v.not_loaded_budget));
        classes.insert(cls.to_string(), Value::Object(entry));
    }
    let mut index = Map::new();
    index.insert("token_budget".into(), Value::from(opts.token_budget));
    index.insert("tokens_used".into(), Value::from(tokens_used));
    index.insert("caps".into(), Value::Object(caps));
    index.insert("with_prose".into(), Value::Bool(opts.with_prose));
    index.insert("classes".into(), Value::Object(classes));
    index.insert("nodes".into(), Value::from(nodes.len() as u64));
    index.insert("edges".into(), Value::from(relationships.len() as u64));
    LOGGER.info(&format!(
        "Artifact analysis: {} files, {} nodes, {} edges, {} tokens (budget {})",
        loaded.len(),
        nodes.len(),
        relationships.len(),
        tokens_used,
        opts.token_budget
    ));
    Ok(ArtifactAnalysis {
        nodes,
        relationships,
        index,
    })
}

/// A JSON list of texts.
fn strings(items: Vec<String>) -> Value {
    Value::Array(items.into_iter().map(Value::String).collect())
}

/// The edges of the second pass (sorted, as `sorted(edges)`).
struct Edges<'a> {
    resolver: &'a Resolver,
    set: BTreeSet<(String, String)>,
}

impl Edges<'_> {
    fn add<I: IntoIterator<Item = String>>(&mut self, caller: &str, callees: I) {
        for callee in callees {
            if !callee.is_empty() && callee != caller && self.resolver.known(&callee) {
                self.set.insert((caller.to_string(), callee));
            }
        }
    }

    /// The unit's id when it is a node, else the file's id.
    fn caller(&self, rel: &str, unit: &str, file_id: &str) -> String {
        let uid = format!("{rel}::{unit}");
        if self.resolver.known(&uid) {
            uid
        } else {
            file_id.to_string()
        }
    }

    /// Edges of each explicit make rule: its recipe and its prerequisites.
    fn add_rule_edges(
        &mut self,
        rel: &str,
        s: &str,
        base_dir: &str,
        file_id: &str,
        artifact_units: &ArtifactUnits,
    ) {
        for (uname, start, end) in makefile_units(s) {
            let recipe = slice_bytes(s, start, end);
            let mut refs = refs_from_shell_text(recipe, self.resolver, base_dir, artifact_units);
            let header = recipe.split('\n').next().unwrap_or("");
            if let Some((_, prereqs)) = header.split_once(':') {
                for prereq in text::split_whitespace(prereqs) {
                    if has_unit(artifact_units, rel, prereq) {
                        refs.insert(format!("{rel}::{prereq}"));
                    } else {
                        refs.extend(self.resolver.resolve_path(prereq, base_dir));
                    }
                }
            }
            let caller = self.caller(rel, &uname, file_id);
            self.add(&caller, refs);
        }
    }

    /// The edges of one loaded artifact file.
    fn add_file(&mut self, l: &Loaded, artifact_units: &ArtifactUnits) -> Result<(), AnyError> {
        let resolver = self.resolver;
        let (rel, name, s) = (l.path.as_str(), l.name.as_str(), l.text.as_str());
        let lower_name = lower(name);
        let file_id = artifact_file_node_id(rel);
        let base_dir = path::posix::dirname(rel);
        let base_dir = base_dir.as_str();
        if let Some(units) = artifact_units.get(rel) {
            for uname in units {
                self.add(&file_id, [format!("{rel}::{uname}")]);
            }
        }

        if l.cls == "ci" && rel.starts_with(".github/workflows/") {
            for (uname, start, end) in yaml_children(s, "jobs") {
                let job_text = slice_bytes(s, start, end);
                let mut refs: BTreeSet<String> = BTreeSet::new();
                for m in USES_LOCAL_RE.finditer(job_text) {
                    for action in ["action.yml", "action.yaml"] {
                        let p = path::posix::join(m.group(1).unwrap_or(""), &[action]);
                        refs.extend(resolver.resolve_path(&p, ""));
                    }
                }
                let mut job_base = match WORKING_DIR_RE.search(job_text) {
                    Some(wd) => {
                        path::posix::normpath(text::strip_chars(wd.group(1).unwrap_or(""), "\"'"))
                    }
                    None => String::new(),
                };
                if job_base == "." || job_base == "/" {
                    job_base.clear();
                }
                refs.extend(refs_from_shell_text(
                    job_text,
                    resolver,
                    &job_base,
                    artifact_units,
                ));
                let caller = self.caller(rel, &uname, &file_id);
                self.add(&caller, refs);
            }
        } else if l.cls == "container" && COMPOSE_RE.match_(&lower_name).is_some() {
            for (uname, start, end) in yaml_children(s, "services") {
                let svc = slice_bytes(s, start, end);
                let mut refs: BTreeSet<String> = BTreeSet::new();
                let ctx = COMPOSE_CONTEXT_RE.search(svc);
                let dfile = COMPOSE_DOCKERFILE_RE.search(svc);
                let build_str = COMPOSE_BUILD_RE.search(svc);
                let context = match (&ctx, &build_str) {
                    (Some(c), _) => c.group(1).unwrap_or(""),
                    (None, Some(b)) => b.group(1).unwrap_or(""),
                    (None, None) => "",
                };
                let context = text::strip_chars(context, "\"'");
                let dockerfile = dfile
                    .as_ref()
                    .map_or("Dockerfile", |d| d.group(1).unwrap_or(""));
                let dockerfile = text::strip_chars(dockerfile, "\"'");
                if ctx.is_some() || build_str.is_some() || dfile.is_some() {
                    let p = path::posix::join(context, &[dockerfile]);
                    refs.extend(resolver.resolve_path(&p, base_dir));
                }
                let caller = self.caller(rel, &uname, &file_id);
                self.add(&caller, refs);
            }
        } else if l.cls == "container" && is_dockerfile(name, &lower_name) {
            let mut stages: Vec<(Option<String>, usize, usize)> = dockerfile_units(s)
                .into_iter()
                .map(|(n, a, b)| (Some(n), a, b))
                .collect();
            if stages.is_empty() {
                stages.push((None, 0, s.len()));
            }
            for (uname, start, end) in stages {
                let stage = slice_bytes(s, start, end);
                let mut refs: BTreeSet<String> = BTreeSet::new();
                let caller = match uname.as_deref() {
                    Some(u) if !u.is_empty() => self.caller(rel, u, &file_id),
                    _ => file_id.clone(),
                };
                for m in COPY_ADD_RE.finditer(stage) {
                    let args: Vec<&str> = text::split_whitespace(m.group(1).unwrap_or(""))
                        .into_iter()
                        .filter(|a| !a.starts_with("--"))
                        .collect();
                    let whole = m.as_str();
                    if whole.contains("--from=") {
                        let Some(alias) = FROM_ALIAS_RE.search(whole) else {
                            return Err(BuiltinError::AttributeError(
                                "'NoneType' object has no attribute 'group'".to_string(),
                            )
                            .into());
                        };
                        let alias = alias.group(1).unwrap_or("");
                        self.add(&caller, [format!("{rel}::{alias}")]);
                        continue;
                    }
                    if let Some((_, sources)) = args.split_last() {
                        for a in sources {
                            refs.extend(resolver.resolve_path(a, base_dir));
                        }
                    }
                }
                for m in RUN_LINE_RE.finditer(stage) {
                    refs.extend(refs_from_shell_text(
                        m.group(1).unwrap_or(""),
                        resolver,
                        base_dir,
                        artifact_units,
                    ));
                }
                self.add(&caller, refs);
            }
        } else if is_makefile(&lower_name) {
            for m in MAKE_INCLUDE_RE.finditer(s) {
                self.add(
                    &file_id,
                    resolver.resolve_path(m.group(1).unwrap_or(""), base_dir),
                );
            }
            self.add_rule_edges(rel, s, base_dir, &file_id, artifact_units);
        } else if lower_name.ends_with(".am") {
            let lists = automake_lists(s);
            for m in AM_INCLUDE_RE.finditer(s) {
                self.add(
                    &file_id,
                    resolver.resolve_path(m.group(1).unwrap_or(""), base_dir),
                );
            }
            let subdirs = lists.get("SUBDIRS").into_iter().flatten();
            let dist_subdirs = lists.get("DIST_SUBDIRS").into_iter().flatten();
            for sub in subdirs.chain(dist_subdirs) {
                if sub != "." {
                    let p = format!("{sub}/Makefile.am");
                    self.add(&file_id, resolver.resolve_path(&p, base_dir));
                }
            }
            let mut products: HashMap<String, String> = HashMap::new();
            if let Some(units) = artifact_units.get(rel) {
                for u in units {
                    if resolver.known(&format!("{rel}::{u}")) {
                        products.insert(automake_canonical(u), u.clone());
                    }
                }
            }
            for (var, words) in &lists {
                let (prefix, primary) = match var.rfind('_') {
                    Some(i) => (&var[..i], &var[i + 1..]),
                    None => ("", var.as_str()),
                };
                if primary != "SOURCES" && primary != "HEADERS" {
                    continue;
                }
                let prefix = prefix.strip_prefix("nodist_").unwrap_or(prefix);
                let prefix = prefix.strip_prefix("dist_").unwrap_or(prefix);
                let caller = match products.get(prefix) {
                    Some(product) if !product.is_empty() => format!("{rel}::{product}"),
                    _ => file_id.clone(),
                };
                for word in words {
                    self.add(&caller, resolver.resolve_path(word, base_dir));
                }
            }
            self.add_rule_edges(rel, s, base_dir, &file_id, artifact_units);
        } else if lower_name == "configure.ac" || lower_name == "configure.in" {
            for m in AC_CONFIG_FILES_RE.finditer(s) {
                for output in text::split_whitespace(m.group(1).unwrap_or("")) {
                    let output = output.split(':').next().unwrap_or("");
                    for candidate in [
                        format!("{output}.am"),
                        format!("{output}.in"),
                        output.to_string(),
                    ] {
                        let refs = resolver.resolve_path(&candidate, base_dir);
                        if !refs.is_empty() {
                            self.add(&file_id, refs);
                            break;
                        }
                    }
                }
            }
            for m in M4_PATH_CALL_RE.finditer(s) {
                self.add(
                    &file_id,
                    resolver.resolve_path(m.group(1).unwrap_or(""), base_dir),
                );
            }
        } else if name == "package.json" {
            if let (_, Some(data)) = package_json_units(s) {
                let mut refs: BTreeSet<String> = BTreeSet::new();
                for key in ["main", "module", "types", "browser"] {
                    if let Some(Value::String(v)) = data.get(key) {
                        refs.extend(resolver.resolve_path(v, base_dir));
                    }
                }
                let bins: Vec<&Value> = match data.get("bin") {
                    Some(v @ Value::String(_)) => vec![v],
                    Some(Value::Object(map)) => map.values().collect(),
                    _ => Vec::new(),
                };
                for v in bins {
                    if let Value::String(v) = v {
                        refs.extend(resolver.resolve_path(v, base_dir));
                    }
                }
                walk_exports(data.get("exports"), &mut refs, resolver, base_dir)?;
                self.add(&file_id, refs);
                if let Some(Value::Object(scripts)) = data.get("scripts") {
                    for (sname, sval) in scripts {
                        let Value::String(sval) = sval else {
                            continue;
                        };
                        let caller = self.caller(rel, sname, &file_id);
                        let found = refs_from_shell_text(sval, resolver, base_dir, artifact_units);
                        self.add(&caller, found);
                    }
                }
            }
        } else if name == "pyproject.toml" || name == "setup.cfg" {
            for (uname, _, _, module, func) in entry_point_units(s, name == "pyproject.toml") {
                let caller = self.caller(rel, &uname, &file_id);
                self.add(&caller, resolver.resolve_module(&module, Some(&func)));
            }
        } else if ["script", "ci", "packaging", "test_infra"].contains(&l.cls) {
            self.add(
                &file_id,
                refs_from_shell_text(s, resolver, base_dir, artifact_units),
            );
        }
        Ok(())
    }
}

/// The paths of a `package.json` `exports` value (texts, objects and lists, at any depth).
fn walk_exports(
    val: Option<&Value>,
    found: &mut BTreeSet<String>,
    resolver: &Resolver,
    rel_dir: &str,
) -> Result<(), AnyError> {
    recursion::frame(|| {
        match val {
            Some(Value::String(s)) => found.extend(resolver.resolve_path(s, rel_dir)),
            Some(Value::Object(map)) => {
                for v in map.values() {
                    walk_exports(Some(v), found, resolver, rel_dir)?;
                }
            }
            Some(Value::Array(items)) => {
                for v in items {
                    walk_exports(Some(v), found, resolver, rel_dir)?;
                }
            }
            _ => {}
        }
        Ok(())
    })
}

// --------------------------------------------------------------------------------------------------
// Index rendering (from the nodes, so prompts never read the JSON)

fn human_size(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

/// The word for the units of a class in the rendered index.
fn unit_label(cls: &str) -> &'static str {
    match cls {
        "ci" => "jobs",
        "container" => "stages/services",
        "build" => "targets",
        "manifest" => "scripts/entry points",
        _ => "units",
    }
}

/// The artifact file nodes grouped by `artifact_class or "config"`, files sorted by path.
pub fn build_artifact_index(
    components: &IndexMap<String, Node>,
) -> IndexMap<String, Vec<ArtifactIndexEntry>> {
    let mut units_by_file: HashMap<&str, Vec<String>> = HashMap::new();
    let mut files: BTreeMap<&str, &Node> = BTreeMap::new();
    for node in components.values() {
        if !is_artifact_node(node) {
            continue;
        }
        if is_artifact_file_node(node) {
            files.insert(node.relative_path.as_str(), node);
        } else {
            units_by_file
                .entry(node.relative_path.as_str())
                .or_default()
                .push(node.name.clone());
        }
    }
    let mut index: IndexMap<String, Vec<ArtifactIndexEntry>> = IndexMap::new();
    for (rel, node) in files {
        let src = node.source_code.as_deref().unwrap_or("");
        let cls = node
            .artifact_class
            .as_deref()
            .filter(|c| !c.is_empty())
            .unwrap_or("config");
        let mut units = units_by_file.get(rel).cloned().unwrap_or_default();
        units.sort();
        index
            .entry(cls.to_string())
            .or_default()
            .push(ArtifactIndexEntry {
                path: rel.to_string(),
                id: node.id.clone(),
                size: utf8_replace_len(src),
                truncated: src.contains("[codewiki: truncated"),
                units,
            });
    }
    index
}

/// The index as a text block for the prompts, or `""` when there is no artifact file node.
pub fn render_artifact_index(
    components: &IndexMap<String, Node>,
    max_files_per_class: usize,
) -> String {
    let index = build_artifact_index(components);
    if index.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = vec![
        "<REPOSITORY_ARTIFACTS>".to_string(),
        "Build, CI, container, packaging, manifest, config, schema and script files in this \
         repository, grouped by class. Component ids are `<path>::<name>`; read a file with \
         `str_replace_editor view` (working_dir=`repo`)."
            .to_string(),
    ];
    for &cls in CLASS_PRIORITY {
        let Some(entries) = index.get(cls).filter(|e| !e.is_empty()) else {
            continue;
        };
        let n_trunc = entries.iter().filter(|e| e.truncated).count();
        let mut header = format!("## {cls} ({} files)", entries.len());
        if n_trunc > 0 {
            header.push_str(&format!(" [{n_trunc} truncated]"));
        }
        lines.push(header);
        for e in entries.iter().take(max_files_per_class) {
            let mut line = format!("- {} ({})", e.path, human_size(e.size));
            if !e.units.is_empty() {
                let shown: Vec<&str> = e.units.iter().take(8).map(String::as_str).collect();
                let more = e.units.len() - shown.len();
                line.push_str(&format!(" - {}: {}", unit_label(cls), shown.join(", ")));
                if more > 0 {
                    line.push_str(&format!(", +{more} more"));
                }
            }
            lines.push(line);
        }
        if entries.len() > max_files_per_class {
            lines.push(format!(
                "- ... {} more {cls} files",
                entries.len() - max_files_per_class
            ));
        }
    }
    lines.push("</REPOSITORY_ARTIFACTS>".to_string());
    lines.join("\n")
}
