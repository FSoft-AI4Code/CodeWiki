//! `codewiki/src/be/dependency_analyzer/analysis/repo_analyzer.py`: the filtered file tree of a
//! repository (excludes, `.gitignore`, nested Git checkouts).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::analysis::analysis::cloning::{called_process_error_text, run_captured};
use crate::analysis::utils::patterns::{
    ARTIFACT_WHITELIST, DEFAULT_IGNORE_PATTERNS, DEFAULT_INCLUDE_PATTERNS,
};
use crate::deps::pathspec::GitIgnoreSpec;
use crate::py;
use crate::py::configparser::RawConfigParser;
use crate::py::exceptions::{AnyError, BuiltinError, OsError, OsErrorClass};
use crate::py::logging::Logger;
use crate::py::patch::Patch;
use crate::py::recursion;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analysis.repo_analyzer");

// ---- pathlib's checks as CPython 3.12 makes them

/// The errors `pathlib` reads as "no" (`_IGNORED_ERRNOS`: ENOENT, ENOTDIR, EBADF, ELOOP).
fn ignorable(e: &std::io::Error) -> bool {
    match e.raw_os_error() {
        Some(n) => matches!(n, 2 | 20 | 9 | 40),
        None => matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
        ),
    }
}

/// `os.stat` (follow) or `os.lstat`, with pathlib's ignored errors as `Ok(None)`.
fn stat(path: &Path, follow: bool) -> Result<Option<std::fs::Metadata>, OsError> {
    let target = py::env::absolute(path);
    let meta = if follow {
        std::fs::metadata(&target)
    } else {
        std::fs::symlink_metadata(&target)
    };
    match meta {
        Ok(m) => Ok(Some(m)),
        Err(e) if ignorable(&e) => Ok(None),
        Err(e) => Err(OsError::from_io(&e, Some(path))),
    }
}

/// `Path.exists()`
fn path_exists(path: &Path) -> Result<bool, OsError> {
    Ok(stat(path, true)?.is_some())
}

/// `Path.is_symlink()`
fn path_is_symlink(path: &Path) -> Result<bool, OsError> {
    Ok(stat(path, false)?.is_some_and(|m| m.file_type().is_symlink()))
}

/// `Path.is_dir()`
fn path_is_dir(path: &Path) -> Result<bool, OsError> {
    Ok(stat(path, true)?.is_some_and(|m| m.is_dir()))
}

/// `Path.is_file()`
fn path_is_file(path: &Path) -> Result<bool, OsError> {
    Ok(stat(path, true)?.is_some_and(|m| m.is_file()))
}

/// `path / name`
fn child(path: &Path, name: &str) -> PathBuf {
    py::path::from_text(&py::path::join(&py::path::to_text(path), &[name]))
}

/// The code points Python compares for a name: an escaped byte (U+10DCNN) is its surrogate U+DCNN.
fn python_sort_key(text: &str) -> Vec<u32> {
    text.chars()
        .map(|c| {
            if py::text::is_escaped_byte(c) {
                c as u32 - 0x10_DC00 + 0xDC00
            } else {
                c as u32
            }
        })
        .collect()
}

// ---- RepositoryBoundaryFilter

/// (inside) Keeps declared submodules; does not go down into other nested Git checkouts.
#[derive(Debug)]
pub struct RepositoryBoundaryFilter {
    /// `repo_dir.resolve()`.
    pub root: PathBuf,
    /// The first of `root` and its parents that has a `.git` (file or folder), else `root`.
    pub owner: PathBuf,
    submodule_paths: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
}

impl RepositoryBoundaryFilter {
    pub fn new(repo_dir: &Path) -> RepositoryBoundaryFilter {
        let root = py::path::resolve(repo_dir);
        let owner = root
            .ancestors()
            .find(|p| path_exists(&child(p, ".git")).unwrap_or(false))
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.clone());
        RepositoryBoundaryFilter {
            root,
            owner,
            submodule_paths: BTreeMap::new(),
        }
    }

    /// `_config_path(value)`: Git's quoting, escapes and trailing comment of one config value.
    pub fn config_path(value: &str) -> Result<String, BuiltinError> {
        let mut result: Vec<char> = Vec::new();
        let mut quoted = false;
        let mut escaped = false;
        let mut end = 0;
        for c in value.chars() {
            if escaped {
                let decoded = match c {
                    'n' => '\n',
                    't' => '\t',
                    'b' => '\u{8}',
                    '"' => '"',
                    '\\' => '\\',
                    _ => {
                        return Err(BuiltinError::ValueError(
                            "Invalid escape in submodule path".into(),
                        ))
                    }
                };
                result.push(decoded);
                end = result.len();
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = !quoted;
            } else if (c == '#' || c == ';') && !quoted {
                break;
            } else {
                result.push(c);
                if quoted || !py::text::is_space(c) {
                    end = result.len();
                }
            }
        }
        if quoted || escaped {
            return Err(BuiltinError::ValueError(
                "Unterminated submodule path".into(),
            ));
        }
        Ok(result[..end].iter().collect())
    }

    /// The submodule paths `.gitmodules` of `owner` declares (resolved), read once per owner.
    fn declared_submodules(&mut self, owner: &Path) -> &BTreeSet<PathBuf> {
        if !self.submodule_paths.contains_key(owner) {
            let config_path = child(owner, ".gitmodules");
            let paths = match read_declarations(owner, &config_path) {
                Ok(paths) => paths,
                Err(e) => {
                    LOGGER.warning(&format!(
                        "Could not read submodule declarations at {}: {}",
                        py::path::to_text(&config_path),
                        e
                    ));
                    BTreeSet::new()
                }
            };
            self.submodule_paths.insert(owner.to_path_buf(), paths);
        }
        &self.submodule_paths[owner]
    }

    /// True for a folder (other than the root) with a `.git` that is not a declared submodule.
    pub fn should_skip(&mut self, path: &Path) -> bool {
        let path = py::path::resolve(path);
        if path == self.root || !path_exists(&child(&path, ".git")).unwrap_or(false) {
            return false;
        }
        let mut owner = self.owner.clone();
        for parent in path.ancestors().skip(1) {
            if parent == self.root {
                break;
            }
            if path_exists(&child(parent, ".git")).unwrap_or(false) {
                owner = parent.to_path_buf();
                break;
            }
        }
        if self.declared_submodules(&owner).contains(&path) {
            return false;
        }
        LOGGER.debug(&format!(
            "Skipping nested Git checkout: {}",
            py::path::to_text(&path)
        ));
        true
    }
}

/// The body of the source's `try` in `_declared_submodules`: every error it gives is caught there.
fn read_declarations(owner: &Path, config_path: &Path) -> Result<BTreeSet<PathBuf>, AnyError> {
    let mut paths = BTreeSet::new();
    // Never follow a declaration file outside its owning repository.
    if path_is_symlink(config_path)? || !path_exists(config_path)? {
        return Ok(paths);
    }
    let text = read_text(config_path)?;
    let mut config = RawConfigParser::new(false);
    config.read_string(&text)?;
    let owner_text = py::path::to_text(owner);
    for section in config.sections() {
        if !section.to_lowercase().starts_with("submodule \"") || !section.ends_with('"') {
            continue;
        }
        let value = RepositoryBoundaryFilter::config_path(&config.get_or(&section, "path", ""))?;
        if value.is_empty() {
            continue;
        }
        let path = py::path::resolve(&py::path::from_text(&py::path::join(
            &owner_text,
            &[&value],
        )));
        if py::path::isabs(&value) || path == owner || !py::path::is_relative_to(&path, owner) {
            LOGGER.warning(&format!(
                "Skipping escaping submodule path in {}: {}",
                py::path::to_text(config_path),
                value
            ));
            continue;
        }
        paths.insert(path);
    }
    Ok(paths)
}

// ---- GitIgnoreFilter

/// (inside) Git ignore rules for one analysis.
#[derive(Debug)]
pub struct GitIgnoreFilter {
    /// `repo_dir.resolve()`.
    pub repo_dir: PathBuf,
    using_git: bool,
    ignore_all_untracked: bool,
    ignored_files: BTreeSet<String>,
    ignored_dirs: BTreeSet<String>,
    fallback_specs: Vec<(String, GitIgnoreSpec)>,
}

/// What `git ls-files` reported, or why it could not be asked.
enum GitQuery {
    /// Git is missing or the folder is not in a worktree (a debug line was written).
    Unavailable,
    /// A run or its output failed: the warning's text.
    Failed(String),
    /// The scope inside the worktree and the raw output of `ls-files -z`.
    Ignored { scope: String, stdout: Vec<u8> },
}

impl GitIgnoreFilter {
    /// Err: only `SpecError::BadCharacterRange` of a `.gitignore` line, as `AnyError`.
    pub fn new(
        repo_dir: &Path,
        boundaries: &mut RepositoryBoundaryFilter,
    ) -> Result<GitIgnoreFilter, AnyError> {
        let mut filter = GitIgnoreFilter {
            repo_dir: py::path::resolve(repo_dir),
            using_git: false,
            ignore_all_untracked: false,
            ignored_files: BTreeSet::new(),
            ignored_dirs: BTreeSet::new(),
            fallback_specs: Vec::new(),
        };
        filter.using_git = filter.load_git_ignored_paths();
        if !filter.using_git {
            filter.load_fallback_specs(boundaries)?;
        }
        Ok(filter)
    }

    /// `_load_git_ignored_paths`: true when Git answered.
    fn load_git_ignored_paths(&mut self) -> bool {
        let (scope, stdout) = match self.query_git() {
            GitQuery::Unavailable => return false,
            GitQuery::Failed(text) => {
                LOGGER.warning(&format!(
                    "Could not query Git ignore rules for {}; falling back to direct parsing: {}",
                    py::path::to_text(&self.repo_dir),
                    text
                ));
                return false;
            }
            GitQuery::Ignored { scope, stdout } => (scope, stdout),
        };
        let scope_prefix = if scope == "." {
            String::new()
        } else {
            format!("{}/", py::text::rstrip_chars(&scope, "/"))
        };
        for raw_path in stdout.split(|&b| b == 0) {
            if raw_path.is_empty() {
                continue;
            }
            // surrogateescape never fails
            let repo_relative = py::text::decode_utf8(raw_path, py::text::Errors::SurrogateEscape)
                .unwrap_or_default()
                .replace('\\', "/");
            let relative = if scope_prefix.is_empty() {
                repo_relative.as_str()
            } else {
                match repo_relative.strip_prefix(scope_prefix.as_str()) {
                    Some(rest) => rest,
                    None => continue,
                }
            };
            if relative.is_empty() && repo_relative.ends_with('/') {
                self.ignore_all_untracked = true;
            } else if relative.ends_with('/') {
                self.ignored_dirs
                    .insert(py::text::rstrip_chars(relative, "/").to_string());
            } else {
                self.ignored_files.insert(relative.to_string());
            }
        }
        true
    }

    /// The two runs of Git of `_load_git_ignored_paths`, with the source's error texts.
    fn query_git(&self) -> GitQuery {
        let git = match WHICH.get() {
            Some(which) => which("git"),
            None => py::fs::which("git"),
        };
        let git = match git {
            Some(git) if !git.is_empty() => git,
            _ => {
                LOGGER.debug("Git is unavailable; falling back to direct .gitignore parsing");
                return GitQuery::Unavailable;
            }
        };
        let repo_text = py::path::to_text(&self.repo_dir);
        let root_args = vec![
            git.clone(),
            "-C".to_string(),
            repo_text.clone(),
            "rev-parse".to_string(),
            "--show-toplevel".to_string(),
        ];
        let root_result = match run_captured(&root_args, Some(Duration::from_secs(10))) {
            Ok(done) => done,
            Err(e) => return GitQuery::Failed(e.to_string()),
        };
        // text=True: both outputs are decoded (strict UTF-8, universal newlines) by the run itself.
        let root_stdout = match py::text::decode_utf8(&root_result.stdout, py::text::Errors::Strict)
            .and_then(|out| {
                py::text::decode_utf8(&root_result.stderr, py::text::Errors::Strict).map(|_| out)
            }) {
            Ok(out) => out.replace("\r\n", "\n").replace('\r', "\n"),
            Err(e) => return GitQuery::Failed(e.to_string()),
        };
        if root_result.returncode != 0 {
            LOGGER.debug(&format!(
                "{repo_text} is not in a Git worktree; using direct .gitignore parsing"
            ));
            return GitQuery::Unavailable;
        }
        let worktree_root = py::path::resolve(&py::path::from_text(py::text::strip(&root_stdout)));
        let scope = match py::path::relative_to(&self.repo_dir, &worktree_root) {
            Ok(relative) => py::path::as_posix(&relative),
            Err(e) => return GitQuery::Failed(e.to_string()),
        };
        let ignored_args = vec![
            git,
            "-C".to_string(),
            py::path::to_text(&worktree_root),
            "ls-files".to_string(),
            "--others".to_string(),
            "--ignored".to_string(),
            "--exclude-standard".to_string(),
            "--directory".to_string(),
            "-z".to_string(),
            "--".to_string(),
            scope.clone(),
        ];
        match run_captured(&ignored_args, Some(Duration::from_secs(30))) {
            Ok(done) if done.returncode != 0 => {
                GitQuery::Failed(called_process_error_text(&ignored_args, done.returncode))
            }
            Ok(done) => GitQuery::Ignored {
                scope,
                stdout: done.stdout,
            },
            Err(e) => GitQuery::Failed(e.to_string()),
        }
    }

    /// `_load_fallback_specs`: every `.gitignore` under the folder (not in `.git`, links or nested
    /// checkouts), shallow ones first.
    fn load_fallback_specs(
        &mut self,
        boundaries: &mut RepositoryBoundaryFilter,
    ) -> Result<(), AnyError> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut failure: Option<OsError> = None;
        py::fs::walk(&self.repo_dir, false, &mut |base, dirs, files| {
            if failure.is_some() {
                dirs.clear();
                return;
            }
            if let Some(hook) = LIST_DIR_HOOK.get() {
                hook(base);
            }
            let mut kept = Vec::with_capacity(dirs.len());
            for name in dirs.iter() {
                if name == ".git" {
                    continue;
                }
                let path = child(base, name);
                match path_is_symlink(&path) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => {
                        failure = Some(e);
                        dirs.clear();
                        return;
                    }
                }
                if boundaries.should_skip(&path) {
                    continue;
                }
                kept.push(name.clone());
            }
            *dirs = kept;
            let gitignore = child(base, ".gitignore");
            if files.iter().any(|f| f == ".gitignore") {
                match path_is_symlink(&gitignore) {
                    Ok(true) => {}
                    Ok(false) => candidates.push(gitignore),
                    Err(e) => {
                        failure = Some(e);
                        dirs.clear();
                    }
                }
            }
        });
        if let Some(e) = failure {
            LOGGER.warning(&format!(
                "Could not discover .gitignore files under {}: {}",
                py::path::to_text(&self.repo_dir),
                e
            ));
            return Ok(());
        }
        let repo_dir = self.repo_dir.clone();
        let depth = |path: &Path| {
            py::path::relative_to(path, &repo_dir)
                .map(|rel| py::path::parts(&rel).len())
                .unwrap_or(0)
        };
        candidates
            .sort_by_cached_key(|path| (depth(path), python_sort_key(&py::path::as_posix(path))));

        for gitignore_path in candidates {
            match self.load_spec(&gitignore_path) {
                Ok(spec) => self.fallback_specs.push(spec),
                Err(SpecLoad::Skip(text)) => LOGGER.warning(&format!(
                    "Skipping unreadable .gitignore at {}: {}",
                    py::path::to_text(&gitignore_path),
                    text
                )),
                Err(SpecLoad::Fatal(e)) => return Err(e),
            }
        }
        Ok(())
    }

    /// One `.gitignore`: its base folder (`""` for the root) and its rules.
    fn load_spec(&self, gitignore_path: &Path) -> Result<(String, GitIgnoreSpec), SpecLoad> {
        let text = read_text(gitignore_path).map_err(|e| SpecLoad::Skip(e.to_string()))?;
        let spec = GitIgnoreSpec::from_lines(py::text::splitlines(&text, false)).map_err(|e| {
            if e.is_value_error() {
                SpecLoad::Skip(e.to_string())
            } else {
                SpecLoad::Fatal(AnyError::from(e))
            }
        })?;
        let parent = gitignore_path.parent().unwrap_or(gitignore_path);
        let base = py::path::relative_to(parent, &self.repo_dir)
            .map(|rel| py::path::as_posix(&rel))
            .map_err(|e| SpecLoad::Skip(e.to_string()))?;
        Ok((if base == "." { String::new() } else { base }, spec))
    }

    /// Is this repository-relative path ignored? `""` and `"."` never are.
    pub fn is_ignored(&self, relative_path: &str, is_dir: bool) -> bool {
        let normalized = relative_path.replace('\\', "/");
        let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
        if normalized.is_empty() || normalized == "." {
            return false;
        }
        if self.using_git {
            if self.ignore_all_untracked {
                return true;
            }
            if self.ignored_files.contains(normalized) || self.ignored_dirs.contains(normalized) {
                return true;
            }
            return self.ignored_dirs.iter().any(|dir| {
                normalized
                    .strip_prefix(dir.as_str())
                    .is_some_and(|r| r.starts_with('/'))
            });
        }
        let mut ignored = false;
        for (base, spec) in &self.fallback_specs {
            let local_path = if base.is_empty() {
                normalized
            } else if normalized == base {
                ""
            } else {
                match normalized
                    .strip_prefix(base.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                {
                    Some(rest) => rest,
                    None => continue,
                }
            };
            if local_path.is_empty() {
                continue;
            }
            let candidate = if is_dir {
                format!("{local_path}/")
            } else {
                local_path.to_string()
            };
            if let Some(include) = spec.check_file(&candidate) {
                ignored = include;
            }
        }
        ignored
    }
}

/// Why one `.gitignore` adds no rule: a warning, or the error that leaves `GitIgnoreFilter::new`.
enum SpecLoad {
    Skip(String),
    Fatal(AnyError),
}

// ---- RepoAnalyzer

/// (fixed) What `analyze_repository_structure` returns: the dict `{"file_tree", "summary"}`.
#[derive(Debug, Clone, PartialEq)]
pub struct StructureResult {
    pub file_tree: Value,
    pub summary: Map<String, Value>,
}

/// (fixed) `RepoAnalyzer(include_patterns, exclude_patterns, use_gitignore)`.
#[derive(Debug)]
pub struct RepoAnalyzer {
    /// The given list, or `DEFAULT_INCLUDE_PATTERNS` for `None`. An empty list lets every file in.
    pub include_patterns: Vec<String>,
    /// `DEFAULT_IGNORE_PATTERNS` (they give way to `ARTIFACT_WHITELIST`).
    pub default_exclude_patterns: Vec<String>,
    /// The given excludes (empty for `None`); they always win.
    pub user_exclude_patterns: Vec<String>,
    /// The defaults, then the user's.
    pub exclude_patterns: Vec<String>,
    pub use_gitignore: bool,
    gitignore_filter: Option<GitIgnoreFilter>,
    boundary_filter: Option<RepositoryBoundaryFilter>,
}

/// Python's `sum()` of sizes: the integer 0 until a float is added.
#[derive(Debug, Clone, Copy)]
enum Size {
    Int,
    Float(f64),
}

impl Size {
    fn add(self, other: Size) -> Size {
        match (self, other) {
            (Size::Int, Size::Int) => Size::Int,
            (Size::Int, Size::Float(b)) => Size::Float(0.0 + b),
            (Size::Float(a), Size::Int) => Size::Float(a + 0.0),
            (Size::Float(a), Size::Float(b)) => Size::Float(a + b),
        }
    }

    fn to_value(self) -> Value {
        match self {
            Size::Int => Value::from(0),
            Size::Float(x) => Value::from(x),
        }
    }
}

impl RepoAnalyzer {
    /// Python's defaults: `RepoAnalyzer::new(None, None, true)`.
    pub fn new(
        include_patterns: Option<Vec<String>>,
        exclude_patterns: Option<Vec<String>>,
        use_gitignore: bool,
    ) -> RepoAnalyzer {
        let include_patterns = include_patterns.unwrap_or_else(|| {
            DEFAULT_INCLUDE_PATTERNS
                .iter()
                .map(|p| p.to_string())
                .collect()
        });
        let default_exclude_patterns: Vec<String> = DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|p| p.to_string())
            .collect();
        let user_exclude_patterns = exclude_patterns.unwrap_or_default();
        let mut exclude_patterns = default_exclude_patterns.clone();
        exclude_patterns.extend(user_exclude_patterns.iter().cloned());
        RepoAnalyzer {
            include_patterns,
            default_exclude_patterns,
            user_exclude_patterns,
            exclude_patterns,
            use_gitignore,
            gitignore_filter: None,
            boundary_filter: None,
        }
    }

    /// The filtered file tree of `repo_dir` and its two sums.
    pub fn analyze_repository_structure(
        &mut self,
        repo_dir: &str,
    ) -> Result<StructureResult, AnyError> {
        recursion::frame(|| {
            let repo_path = py::path::from_text(repo_dir);
            self.gitignore_filter = None;
            let mut boundaries = RepositoryBoundaryFilter::new(&repo_path);
            let gitignore = if self.use_gitignore {
                Some(GitIgnoreFilter::new(&repo_path, &mut boundaries)?)
            } else {
                None
            };
            self.boundary_filter = Some(boundaries);
            self.gitignore_filter = gitignore;
            let file_tree = self.build_file_tree(repo_dir)?;
            let Some(file_tree) = file_tree else {
                // `_count_files(None)`
                return Err(BuiltinError::TypeError(
                    "'NoneType' object is not subscriptable".into(),
                )
                .into());
            };
            let total_files = count_files(&file_tree)?;
            let total_size_kb = calculate_size(&file_tree)?;
            let mut summary = Map::new();
            summary.insert("total_files".into(), Value::from(total_files));
            summary.insert("total_size_kb".into(), total_size_kb.to_value());
            Ok(StructureResult { file_tree, summary })
        })
    }

    /// `_build_file_tree(repo_dir)`
    fn build_file_tree(&mut self, repo_dir: &str) -> Result<Option<Value>, AnyError> {
        recursion::frame(|| {
            let root = py::path::pure(repo_dir);
            let base_resolved = py::path::resolve(&py::path::from_text(&root));
            let mut boundaries = self.boundary_filter.take();
            let walk = TreeWalk {
                analyzer: self,
                base_resolved,
            };
            let tree = walk.build_tree(&root, ".", &mut boundaries);
            self.boundary_filter = boundaries;
            tree
        })
    }

    /// `_matches_any(path, filename, patterns)`
    fn matches_any(path: &str, filename: &str, patterns: &[String]) -> bool {
        patterns.iter().any(|pattern| {
            py::fnmatch::fnmatch(path, pattern)
                || py::fnmatch::fnmatch(filename, pattern)
                || (pattern.ends_with('/')
                    && path.starts_with(py::text::rstrip_chars(pattern, "/")))
                || path.starts_with(&format!("{pattern}/"))
                || path == pattern
                || path.split('/').any(|part| part == pattern)
        })
    }

    /// `_is_artifact_whitelisted(path, filename, is_dir)`
    fn is_artifact_whitelisted(path: &str, filename: &str, is_dir: bool) -> bool {
        let norm = path.replace(py::path::SEP, "/");
        let dir_prefix = format!("{}/", py::text::rstrip_chars(&norm, "/"));
        ARTIFACT_WHITELIST.iter().any(|pattern| {
            py::fnmatch::fnmatch(&norm, pattern)
                || py::fnmatch::fnmatch(filename, pattern)
                || (is_dir && pattern.contains('/') && pattern.starts_with(&dir_prefix))
        })
    }

    /// `_should_exclude_path(path, filename, is_dir)`
    fn should_exclude_path(&self, path: &str, filename: &str, is_dir: bool) -> bool {
        // User-provided excludes always win.
        if Self::matches_any(path, filename, &self.user_exclude_patterns) {
            return true;
        }
        // Built-in ignores yield to the artifact whitelist.
        if !Self::is_artifact_whitelisted(path, filename, is_dir)
            && Self::matches_any(path, filename, &self.default_exclude_patterns)
        {
            return true;
        }
        self.gitignore_filter
            .as_ref()
            .is_some_and(|f| f.is_ignored(path, is_dir))
    }

    /// `_should_include_file(path, filename)`
    fn should_include_file(&self, path: &str, filename: &str) -> bool {
        if self.include_patterns.is_empty() {
            return true;
        }
        self.include_patterns
            .iter()
            .any(|p| py::fnmatch::fnmatch(path, p) || py::fnmatch::fnmatch(filename, p))
    }
}

/// The inner `build_tree` of `_build_file_tree`.
struct TreeWalk<'a> {
    analyzer: &'a RepoAnalyzer,
    base_resolved: PathBuf,
}

/// An error of a child's walk: Python's `except PermissionError: pass` around the folder's loop
/// takes the PermissionErrors.
fn is_permission_error(e: &AnyError) -> bool {
    py::exceptions::downcast::<OsError>(e)
        .is_some_and(|os| os.class == OsErrorClass::PermissionError)
}

impl TreeWalk<'_> {
    /// `build_tree(path, base_path)`: `path_text` is `str(path)`, `relative` is
    /// `str(path.relative_to(base_path))`.
    fn build_tree(
        &self,
        path_text: &str,
        relative: &str,
        boundaries: &mut Option<RepositoryBoundaryFilter>,
    ) -> Result<Option<Value>, AnyError> {
        recursion::frame(|| {
            let path = py::path::from_text(path_text);
            // Reject symlinks
            if path_is_symlink(&path)? {
                return Ok(None);
            }
            // Reject escaped paths (e.g., symlinks pointing outside)
            if !py::path::is_relative_to(&py::path::resolve(&path), &self.base_resolved) {
                return Ok(None);
            }
            let name = py::path::name(&path);
            let is_dir = path_is_dir(&path)?;
            if self.analyzer.should_exclude_path(relative, &name, is_dir) {
                return Ok(None);
            }
            if path_is_file(&path)? {
                if !self.analyzer.should_include_file(relative, &name) {
                    return Ok(None);
                }
                let meta = std::fs::metadata(py::env::absolute(&path))
                    .map_err(|e| OsError::from_io(&e, Some(&path)))?;
                let mut node = Map::new();
                node.insert("type".into(), Value::from("file"));
                node.insert("name".into(), Value::from(name));
                node.insert("path".into(), Value::from(relative));
                node.insert("extension".into(), Value::from(py::path::suffix(&path)));
                node.insert("_size_bytes".into(), Value::from(meta.len()));
                return Ok(Some(Value::Object(node)));
            }
            if is_dir {
                if let Some(b) = boundaries.as_mut() {
                    if b.should_skip(&path) {
                        return Ok(None);
                    }
                }
                let children = self.children(path_text, relative, &path, boundaries)?;
                if !children.is_empty() || relative == "." {
                    let mut node = Map::new();
                    node.insert("type".into(), Value::from("directory"));
                    node.insert("name".into(), Value::from(name));
                    node.insert("path".into(), Value::from(relative));
                    node.insert("children".into(), Value::Array(children));
                    return Ok(Some(Value::Object(node)));
                }
                return Ok(None);
            }
            // Other types (sockets, devices, etc.)
            Ok(None)
        })
    }

    /// The kept children of a folder, sorted by name; a PermissionError ends the loop quietly.
    fn children(
        &self,
        path_text: &str,
        relative: &str,
        path: &Path,
        boundaries: &mut Option<RepositoryBoundaryFilter>,
    ) -> Result<Vec<Value>, AnyError> {
        let mut children = Vec::new();
        if let Some(hook) = LIST_DIR_HOOK.get() {
            hook(path);
        }
        let mut names = match py::fs::listdir(path) {
            Ok(names) => names,
            Err(e) if e.class == OsErrorClass::PermissionError => return Ok(children),
            Err(e) => return Err(e.into()),
        };
        names.sort_by_cached_key(|n| python_sort_key(n));
        for name in names {
            let child_text = py::path::pure(&py::path::join(path_text, &[&name]));
            let child_relative = if relative == "." {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            match self.build_tree(&child_text, &child_relative, boundaries) {
                Ok(Some(tree)) => children.push(tree),
                Ok(None) => {}
                Err(e) if is_permission_error(&e) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(children)
    }
}

/// `tree["type"]`
fn node_type(tree: &Value) -> Result<&Value, AnyError> {
    tree.get("type")
        .ok_or_else(|| BuiltinError::KeyError("type".into()).into())
}

/// `tree.get("children", [])`
fn node_children(tree: &Value) -> &[Value] {
    tree.get("children")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// `_count_files(tree)`: one frame, and two more per folder level (the generator, then the call).
fn count_files(tree: &Value) -> Result<u64, AnyError> {
    recursion::frame(|| {
        if node_type(tree)? == "file" {
            return Ok(1);
        }
        let mut total = 0u64;
        for child in node_children(tree) {
            total += recursion::frame(|| count_files(child))?;
        }
        Ok(total)
    })
}

/// `_calculate_size(tree)`: the sizes in KB, added as Python's nested `sum()` adds them.
fn calculate_size(tree: &Value) -> Result<Size, AnyError> {
    recursion::frame(|| {
        if node_type(tree)? == "file" {
            let bytes = tree
                .get("_size_bytes")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            return Ok(Size::Float(bytes / 1024.0));
        }
        let mut total = Size::Int;
        for child in node_children(tree) {
            total = total.add(recursion::frame(|| calculate_size(child))?);
        }
        Ok(total)
    })
}

// ---- seams

/// `repo_analyzer.shutil.which`.
pub type WhichFn = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub static WHICH: Patch<WhichFn> =
    Patch::new("codewiki.src.be.dependency_analyzer.analysis.repo_analyzer.shutil.which");

/// `os.scandir` / `Path.iterdir`: called with each folder before it is listed.
pub type ListDirHookFn = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;
pub static LIST_DIR_HOOK: Patch<ListDirHookFn> =
    Patch::new("codewiki.src.be.dependency_analyzer.analysis.repo_analyzer.os.scandir");

/// `Path.read_text(encoding="utf-8")` of `.gitmodules` and `.gitignore` files.
pub type ReadTextFn = std::sync::Arc<dyn Fn(&Path) -> Result<String, AnyError> + Send + Sync>;
pub static READ_TEXT: Patch<ReadTextFn> =
    Patch::new("codewiki.src.be.dependency_analyzer.analysis.repo_analyzer.Path.read_text");

/// The real read: `py::fs::read_text(path, Errors::Strict)`.
pub fn read_text_strict(path: &Path) -> Result<String, AnyError> {
    py::fs::read_text(path, py::text::Errors::Strict)
}

/// `Path.read_text(encoding="utf-8")` through the seam.
fn read_text(path: &Path) -> Result<String, AnyError> {
    match READ_TEXT.get() {
        Some(fake) => fake(path),
        None => read_text_strict(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A new folder, removed at the end of the test.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            // resolved, so that the texts the code logs and compares are the real ones
            TempDir(py::path::resolve(
                &py::fs::mkdtemp("repo-analyzer-test-").expect("temp dir"),
            ))
        }
        fn path(&self, relative: &str) -> PathBuf {
            child(&self.0, relative)
        }
        fn text(&self) -> String {
            py::path::to_text(&self.0)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = py::fs::rmtree(&self.0, true);
        }
    }

    fn write(path: &Path, text: &str) {
        let parent = path.parent().expect("parent");
        py::fs::makedirs(parent, true).expect("makedirs");
        std::fs::write(path, text).expect("write");
    }

    fn write_source(path: &Path) {
        write(path, "def example():\n    return True\n");
    }

    fn tree_paths(tree: &Value) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        fn visit(node: &Value, out: &mut BTreeSet<String>) {
            if node["type"] == "file" {
                out.insert(node["path"].as_str().unwrap_or_default().to_string());
            }
            for child in node_children(node) {
                visit(child, out);
            }
        }
        visit(tree, &mut out);
        out
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn analyzed_paths(
        repo: &str,
        exclude: Option<&[&str]>,
        use_gitignore: bool,
    ) -> BTreeSet<String> {
        let mut analyzer = RepoAnalyzer::new(
            Some(strings(&["*.py"])),
            exclude.map(strings),
            use_gitignore,
        );
        let result = analyzer
            .analyze_repository_structure(repo)
            .expect("analysis");
        tree_paths(&result.file_tree)
    }

    fn no_git() -> py::patch::PatchGuard {
        WHICH.set(Arc::new(|_: &str| None))
    }

    #[test]
    fn test_empty_folder_structure() {
        let _git = no_git();
        let tmp = TempDir::new();
        let mut analyzer = RepoAnalyzer::new(None, None, true);
        let result = analyzer
            .analyze_repository_structure(&tmp.text())
            .expect("analysis");
        assert_eq!(
            result.file_tree,
            serde_json::json!({
                "type": "directory",
                "name": py::path::name(&tmp.0),
                "path": ".",
                "children": [],
            })
        );
        assert_eq!(
            Value::Object(result.summary.clone()),
            serde_json::json!({"total_files": 0, "total_size_kb": 0})
        );
        assert!(
            result.summary["total_size_kb"].is_u64() || result.summary["total_size_kb"].is_i64()
        );

        // an empty file makes the sum a float; folders keep their sorted order
        write(&tmp.path("b/empty.py"), "");
        write(&tmp.path("a.py"), &"x".repeat(2048));
        let result = analyzer
            .analyze_repository_structure(&tmp.text())
            .expect("analysis");
        assert_eq!(result.summary["total_files"], serde_json::json!(2));
        assert!(result.summary["total_size_kb"].is_f64());
        assert_eq!(result.summary["total_size_kb"].as_f64(), Some(2.0));
        let children = result.file_tree["children"].as_array().expect("children");
        assert_eq!(
            children[0],
            serde_json::json!({"type": "file", "name": "a.py", "path": "a.py", "extension": ".py", "_size_bytes": 2048})
        );
        assert_eq!(children[1]["type"], "directory");
        assert_eq!(children[1]["path"], "b");
        assert_eq!(children[1]["children"][0]["path"], "b/empty.py");
        let keys: Vec<&String> = children[1].as_object().expect("dir").keys().collect();
        assert_eq!(keys, ["type", "name", "path", "children"]);
    }

    #[test]
    fn test_include_and_exclude_patterns() {
        let _git = no_git();
        let tmp = TempDir::new();
        for relative in [
            "a.py",
            "b.js",
            "docs/c.md",
            "skip/d.py",
            "node_modules/e.py",
            "pkg/f.py",
        ] {
            write_source(&tmp.path(relative));
        }
        assert_eq!(
            analyzed_paths(&tmp.text(), None, true),
            set(&["a.py", "pkg/f.py", "skip/d.py"])
        );
        assert_eq!(
            analyzed_paths(&tmp.text(), Some(&["skip"]), true),
            set(&["a.py", "pkg/f.py"])
        );
        assert_eq!(
            analyzed_paths(&tmp.text(), Some(&["pkg/"]), true),
            set(&["a.py", "skip/d.py"])
        );
        assert_eq!(
            analyzed_paths(&tmp.text(), Some(&["*/f.py"]), true),
            set(&["a.py", "skip/d.py"])
        );

        // an empty include list lets every file in (the defaults still drop node_modules)
        let mut analyzer = RepoAnalyzer::new(Some(Vec::new()), None, false);
        let result = analyzer
            .analyze_repository_structure(&tmp.text())
            .expect("analysis");
        assert_eq!(
            tree_paths(&result.file_tree),
            set(&["a.py", "b.js", "docs/c.md", "pkg/f.py", "skip/d.py"])
        );

        let analyzer = RepoAnalyzer::new(None, Some(strings(&["x"])), true);
        assert_eq!(analyzer.user_exclude_patterns, strings(&["x"]));
        assert_eq!(
            analyzer.exclude_patterns.len(),
            analyzer.default_exclude_patterns.len() + 1
        );
        assert_eq!(
            analyzer.exclude_patterns.last().map(String::as_str),
            Some("x")
        );
        assert_eq!(
            analyzer.include_patterns.len(),
            DEFAULT_INCLUDE_PATTERNS.len()
        );
    }

    #[test]
    fn test_artifact_whitelist_keeps_github_workflows() {
        let _git = no_git();
        let tmp = TempDir::new();
        write(&tmp.path(".github/workflows/ci.yml"), "on: push\n");
        write(&tmp.path(".github/other.txt"), "x\n");
        write(&tmp.path("setup.ini"), "[a]\n");
        let mut analyzer = RepoAnalyzer::new(Some(Vec::new()), None, false);
        let result = analyzer
            .analyze_repository_structure(&tmp.text())
            .expect("analysis");
        assert_eq!(
            tree_paths(&result.file_tree),
            set(&[".github/workflows/ci.yml", "setup.ini"])
        );

        // user excludes always win over the whitelist
        let mut analyzer = RepoAnalyzer::new(Some(Vec::new()), Some(strings(&[".github"])), false);
        let result = analyzer
            .analyze_repository_structure(&tmp.text())
            .expect("analysis");
        assert_eq!(tree_paths(&result.file_tree), set(&["setup.ini"]));
    }

    #[test]
    fn test_non_git_fallback_supports_nested_rules_and_negation() {
        let _git = no_git();
        let tmp = TempDir::new();
        write(
            &tmp.path(".gitignore"),
            "ignored.py\n*.generated.py\n!keep.generated.py\n",
        );
        write(&tmp.path("nested/.gitignore"), "secret.py\n!visible.py\n");
        for relative in [
            "ignored.py",
            "drop.generated.py",
            "keep.generated.py",
            "kept.py",
            "nested/secret.py",
            "nested/visible.py",
        ] {
            write_source(&tmp.path(relative));
        }
        assert_eq!(
            analyzed_paths(&tmp.text(), None, true),
            set(&["keep.generated.py", "kept.py", "nested/visible.py"])
        );
        // the rules are not used when Git ignore rules are off
        assert_eq!(analyzed_paths(&tmp.text(), None, false).len(), 6);

        let mut boundaries = RepositoryBoundaryFilter::new(&tmp.0);
        let filter = GitIgnoreFilter::new(&tmp.0, &mut boundaries).expect("filter");
        assert!(filter.is_ignored("./ignored.py", false));
        assert!(filter.is_ignored("nested\\secret.py", false));
        assert!(!filter.is_ignored("nested/visible.py", false));
        assert!(!filter.is_ignored(".", true));
        assert!(!filter.is_ignored("", true));
    }

    #[test]
    fn test_unreadable_fallback_gitignore_does_not_abort_analysis() {
        let _git = no_git();
        let tmp = TempDir::new();
        std::fs::write(tmp.path(".gitignore"), b"\xff\xfe").expect("write");
        write_source(&tmp.path("kept.py"));
        let logs = py::logging::capture();
        assert_eq!(analyzed_paths(&tmp.text(), None, true), set(&["kept.py"]));
        assert!(logs.messages().iter().any(|m| m.starts_with(&format!(
            "Skipping unreadable .gitignore at {}/.gitignore: 'utf-8' codec can't decode byte 0xff",
            tmp.text()
        ))));
    }

    #[test]
    fn test_config_path_decodes_quotes_escapes_and_comments() {
        let ok = [
            (
                "\"packages/registered dependency\" # keep",
                "packages/registered dependency",
            ),
            ("copies/other ; comment", "copies/other"),
            ("\" dependency \" # keep", " dependency "),
            ("a\\tb", "a\tb"),
            ("\"a\\\"b\"", "a\"b"),
            ("a\\\\b\\n", "a\\b\n"),
            ("path   ", "path"),
            ("", ""),
            ("\"#;\"", "#;"),
        ];
        for (value, expected) in ok {
            assert_eq!(
                RepositoryBoundaryFilter::config_path(value),
                Ok(expected.to_string()),
                "{value:?}"
            );
        }
        let unterminated = BuiltinError::ValueError("Unterminated submodule path".into());
        let invalid = BuiltinError::ValueError("Invalid escape in submodule path".into());
        assert_eq!(
            RepositoryBoundaryFilter::config_path("\"copies/other"),
            Err(unterminated.clone())
        );
        assert_eq!(
            RepositoryBoundaryFilter::config_path("copies\\"),
            Err(unterminated)
        );
        assert_eq!(
            RepositoryBoundaryFilter::config_path("\"copies/other\\q\""),
            Err(invalid)
        );
    }

    #[test]
    fn test_nested_checkout_is_skipped_unless_declared() {
        let _git = no_git();
        let tmp = TempDir::new();
        write_source(&tmp.path("main.py"));
        write_source(&tmp.path("nested/a.py"));
        py::fs::makedirs(&tmp.path("nested/.git"), true).expect("makedirs");

        let listed: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = listed.clone();
        let _hook = LIST_DIR_HOOK.set(Arc::new(move |p: &Path| {
            seen.lock().expect("lock").push(py::path::resolve(p));
        }));
        assert_eq!(analyzed_paths(&tmp.text(), None, true), set(&["main.py"]));
        assert!(!listed.lock().expect("lock").contains(&tmp.path("nested")));
        assert!(listed.lock().expect("lock").contains(&tmp.0));

        // declared (with Git's quoting and a comment): kept
        write(
            &tmp.path(".gitmodules"),
            "[submodule \"n\"]\n\tpath = \"nested\" # keep\n",
        );
        assert_eq!(
            analyzed_paths(&tmp.text(), None, true),
            set(&["main.py", "nested/a.py"])
        );

        // malformed or escaping declarations do not exempt the checkout
        let logs = py::logging::capture();
        write(
            &tmp.path(".gitmodules"),
            "[submodule \"n\"]\n path = nested\n[broken",
        );
        assert_eq!(analyzed_paths(&tmp.text(), None, false), set(&["main.py"]));
        assert!(logs
            .messages()
            .iter()
            .any(|m| m.starts_with("Could not read submodule declarations at ")));
        write(
            &tmp.path(".gitmodules"),
            "[submodule \"out\"]\n path = ../outside\n",
        );
        assert_eq!(analyzed_paths(&tmp.text(), None, false), set(&["main.py"]));
        assert!(logs.messages().contains(&format!(
            "Skipping escaping submodule path in {}/.gitmodules: ../outside",
            tmp.text()
        )));

        // an unreadable declaration file is a warning, not a failure
        write(
            &tmp.path(".gitmodules"),
            "[submodule \"n\"]\n path = nested\n",
        );
        logs.clear();
        let _read = READ_TEXT.set(Arc::new(|p: &Path| {
            if py::path::name(p) == ".gitmodules" {
                Err(OsError::with_message(OsErrorClass::PermissionError, "fixture").into())
            } else {
                read_text_strict(p)
            }
        }));
        assert_eq!(analyzed_paths(&tmp.text(), None, false), set(&["main.py"]));
        assert!(logs.messages().contains(&format!(
            "Could not read submodule declarations at {}/.gitmodules: fixture",
            tmp.text()
        )));
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn test_gitignore_is_default_and_keeps_tracked_matches() {
        if py::fs::which("git").is_none() {
            return;
        }
        let tmp = TempDir::new();
        git(&tmp.0, &["init", "-q"]);
        write(
            &tmp.path(".gitignore"),
            "ignored.py\nignored_dir/\n*.generated.py\n!keep.generated.py\ntracked.py\n",
        );
        write(&tmp.path("nested/.gitignore"), "secret.py\n!visible.py\n");
        for relative in [
            "ignored.py",
            "ignored_dir/child.py",
            "drop.generated.py",
            "keep.generated.py",
            "kept.py",
            "nested/secret.py",
            "nested/visible.py",
            "tracked.py",
        ] {
            write_source(&tmp.path(relative));
        }
        git(&tmp.0, &["add", "-f", "tracked.py"]);
        assert_eq!(
            analyzed_paths(&tmp.text(), None, true),
            set(&[
                "keep.generated.py",
                "kept.py",
                "nested/visible.py",
                "tracked.py"
            ])
        );
        // turned off: only the explicit excludes apply
        assert_eq!(
            analyzed_paths(&tmp.text(), Some(&["kept.py"]), false),
            set(&[
                "drop.generated.py",
                "ignored.py",
                "ignored_dir/child.py",
                "keep.generated.py",
                "nested/secret.py",
                "nested/visible.py",
                "tracked.py",
            ])
        );
        // a sub-folder of the worktree honours the parent's rules
        write_source(&tmp.path("packages/app/ignored.py"));
        write_source(&tmp.path("packages/app/kept.py"));
        write(&tmp.path(".gitignore"), "packages/app/ignored.py\n");
        assert_eq!(
            analyzed_paths(&py::path::to_text(&tmp.path("packages/app")), None, true),
            set(&["kept.py"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_symlinked_root_is_type_error() {
        let _git = no_git();
        let tmp = TempDir::new();
        write_source(&tmp.path("real/a.py"));
        std::os::unix::fs::symlink(tmp.path("real"), tmp.path("link")).expect("symlink");
        let mut analyzer = RepoAnalyzer::new(None, None, true);
        let err = analyzer
            .analyze_repository_structure(&py::path::to_text(&tmp.path("link")))
            .expect_err("a link root fails");
        assert_eq!(err.class_name(), "TypeError");
        assert_eq!(err.to_string(), "'NoneType' object is not subscriptable");
        let err = analyzer
            .analyze_repository_structure(&py::path::to_text(&tmp.path("missing")))
            .expect_err("a missing root fails");
        assert_eq!(err.to_string(), "'NoneType' object is not subscriptable");
        // a link inside the folder is left out
        std::os::unix::fs::symlink(tmp.path("real/a.py"), tmp.path("real/b.py")).expect("symlink");
        assert_eq!(
            analyzed_paths(&py::path::to_text(&tmp.path("real")), None, true),
            set(&["a.py"])
        );
    }
}
