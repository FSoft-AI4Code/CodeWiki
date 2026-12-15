//! The files of `.git`, read without a process: the search for the repository (`Repo.__init__` and
//! `repo/fun.py`), HEAD, the ref files, packed-refs, the branch list and writing a branch file
//! (`refs/symbolic.py`, `refs/reference.py`). Every path is handled as text with the `os.path` rules
//! (`py::path`), as GitPython does; the system is reached through `from_text` and `py::env::absolute`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{config, GitError, Repo};
use crate::py::env;
use crate::py::exceptions::{BuiltinError, OsError, OsErrorClass};
use crate::py::fmt::repr_str;
use crate::py::path::{self as pypath, posix};
use crate::py::text::{self, Errors};

// ---- small helpers on path texts

/// The path of a text for a call to the system (relative texts from `py::env::getcwd()`).
fn sys_path(text: &str) -> PathBuf {
    env::absolute(&pypath::from_text(text))
}

fn join(first: &str, rest: &str) -> String {
    pypath::join(first, &[rest])
}

/// `os.path.exists`: links followed, every error is "no".
fn exists(text: &str) -> bool {
    std::fs::metadata(sys_path(text)).is_ok()
}

/// `os.path.lexists`.
fn lexists(text: &str) -> bool {
    std::fs::symlink_metadata(sys_path(text)).is_ok()
}

/// `os.path.isdir`.
fn isdir(text: &str) -> bool {
    std::fs::metadata(sys_path(text))
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

/// `os.path.isfile`.
fn isfile(text: &str) -> bool {
    std::fs::metadata(sys_path(text))
        .map(|m| m.is_file())
        .unwrap_or(false)
}

/// `os.path.islink`.
fn islink(text: &str) -> bool {
    std::fs::symlink_metadata(sys_path(text))
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// `os.fsdecode(bytes)`: never fails, a byte that is not UTF-8 is kept in its escaped form.
fn fsdecode(bytes: &[u8]) -> String {
    text::decode_utf8(bytes, Errors::SurrogateEscape).unwrap_or_default()
}

fn value_error(message: String) -> GitError {
    GitError::Builtin(BuiltinError::ValueError(message))
}

/// The lines of a file opened in text mode (universal newlines: `\n`, `\r\n` and `\r` end a line).
fn universal_lines(bytes: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(&bytes[start..i]);
                start = i + 1;
            }
            b'\r' => {
                lines.push(&bytes[start..i]);
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    lines
}

/// `posixpath.expandvars` on a str: `$NAME` and `${NAME}` (NAME of ASCII letters, digits and `_`
/// for the first form, anything but `}` for the second) replaced by the variable when it is set; an
/// unknown name stays as written.
fn expandvars(path: &str) -> String {
    if !path.contains('$') {
        return path.to_string();
    }
    let mut path = path.to_string();
    let mut i = 0;
    while let Some((start, end, name)) = find_var(&path, i) {
        match env::var(&name) {
            Some(value) => {
                let tail = path[end..].to_string();
                path.truncate(start);
                path.push_str(&value);
                i = path.len();
                path.push_str(&tail);
            }
            None => i = end,
        }
    }
    path
}

/// The next match of `\$(\w+|\{[^}]*\})` (re.ASCII) at or after byte `from`: its span and the name.
fn find_var(path: &str, from: usize) -> Option<(usize, usize, String)> {
    let bytes = path.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let rest = &bytes[i + 1..];
            let word = rest
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                .count();
            if word > 0 {
                return Some((i, i + 1 + word, path[i + 1..i + 1 + word].to_string()));
            }
            if rest.first() == Some(&b'{') {
                if let Some(close) = rest.iter().position(|b| *b == b'}') {
                    return Some((i, i + 2 + close, path[i + 2..i + 1 + close].to_string()));
                }
            }
        }
        i += 1;
    }
    None
}

// ---- the search for the repository

/// Why the search of `Repo.__init__` ends early at a `.git` entry.
enum Stop {
    /// An `OSError` while looking (`except OSError: break`): nothing found.
    Os,
    /// An error GitPython lets through (`WorkTreeRepositoryUnsupported`).
    Raise(GitError),
}

/// `repo.fun.is_git_dir`. A folder that looks like a linked worktree's folder but fails the check is
/// GitPython's `WorkTreeRepositoryUnsupported(d)`, an `InvalidGitRepositoryError` with that path.
fn is_git_dir(d: &str) -> Result<bool, GitError> {
    if !isdir(d) {
        return Ok(false);
    }
    let headref = join(d, "HEAD");
    let valid_head = if islink(&headref) {
        match std::fs::read_link(sys_path(&headref)) {
            Ok(target) => pypath::to_text(&target).starts_with("refs/"),
            Err(_) => false,
        }
    } else {
        match read_head(&headref, 256) {
            Ok(head) => {
                let after_ref = head.strip_prefix(b"ref:".as_slice()).map(lstrip_bytes);
                after_ref.is_some_and(|rest| rest.starts_with(b"refs/"))
                    || head.iter().take_while(|b| b.is_ascii_hexdigit()).count() >= 40
            }
            Err(_) => false,
        }
    };

    let common_dir = match env::var("GIT_COMMON_DIR") {
        Some(dir) if dir.is_empty() => return Ok(false),
        Some(dir) => dir,
        None => {
            let file = join(d, "commondir");
            match std::fs::read(sys_path(&file)) {
                Ok(bytes) => {
                    let decoded = fsdecode(&bytes);
                    let dir = text::rstrip_chars(&decoded, "\r\n");
                    if dir.is_empty() {
                        return Ok(false);
                    }
                    pypath::realpath(&join(d, dir))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if lexists(&file) {
                        return Ok(false);
                    }
                    d.to_string()
                }
                Err(_) => return Ok(false),
            }
        }
    };

    let object_dir =
        env::var("GIT_OBJECT_DIRECTORY").unwrap_or_else(|| join(&common_dir, "objects"));
    if valid_head && isdir(&object_dir) && isdir(&join(&common_dir, "refs")) {
        return Ok(true);
    }
    if isfile(&join(d, "gitdir")) && isfile(&join(d, "commondir")) && isfile(&headref) {
        return Err(GitError::InvalidGitRepository(d.to_string()));
    }
    Ok(false)
}

/// `bytes.lstrip()`: ASCII blanks (`\x0b` too) dropped at the start.
fn lstrip_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b" \t\n\r\x0b\x0c".contains(b))
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// The first `limit` bytes of a file (`open(p, "rb").read(limit)`).
fn read_head(path: &str, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(sys_path(path))?
        .take(limit)
        .read_to_end(&mut head)?;
    Ok(head)
}

/// `repo.fun.find_worktree_git_dir`: the path of a `.git` file `gitdir: <path>`. Err: an `OSError` of
/// the `stat` other than "not found" / "not a folder".
fn find_worktree_git_dir(dotgit: &str) -> Result<Option<String>, ()> {
    let meta = match std::fs::metadata(sys_path(dotgit)) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(ENOTDIR) => {
            return Ok(None)
        }
        Err(_) => return Err(()),
    };
    if !meta.is_file() || meta.len() > (1 << 20) {
        return Ok(None);
    }
    let bytes = match std::fs::read(sys_path(dotgit)) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    if bytes.len() as u64 != meta.len() {
        return Ok(None);
    }
    let decoded = fsdecode(&bytes);
    let content = text::rstrip_chars(&decoded, "\r\n");
    if text::char_len(content) >= 9 && content.starts_with("gitdir: ") {
        Ok(Some(content["gitdir: ".len()..].to_string()))
    } else {
        Ok(None)
    }
}

#[cfg(unix)]
const ENOTDIR: i32 = 20;
#[cfg(not(unix))]
const ENOTDIR: i32 = 267; // ERROR_DIRECTORY

/// `repo.fun.find_submodule_git_dir`.
fn find_submodule_git_dir(d: &str) -> Result<Option<String>, Stop> {
    if is_git_dir(d).map_err(Stop::Raise)? {
        return Ok(Some(d.to_string()));
    }
    let Some(mut path) = find_worktree_git_dir(d).map_err(|()| Stop::Os)? else {
        return Ok(None);
    };
    if !pypath::isabs(&path) {
        path = pypath::normpath(&join(&pypath::dirname(d), &path));
    }
    if is_git_dir(&path).map_err(Stop::Raise)? {
        Ok(Some(path))
    } else {
        Ok(None)
    }
}

/// A text file read as Python's `open(p).read()` does (UTF-8, strict).
fn read_text_strict(path: &str) -> Result<String, GitError> {
    let bytes = std::fs::read(sys_path(path))
        .map_err(|e| OsError::from_io(&e, Some(&pypath::from_text(path))))?;
    Ok(text::decode_utf8(&bytes, Errors::Strict)?)
}

/// `configparser`'s `getboolean`: true for `1`, `yes`, `true`, `on` in any case; every other value
/// is false here (Python's ValueError is swallowed by `Repo.__init__`).
fn is_true(value: &str) -> bool {
    matches!(value.to_lowercase().as_str(), "1" | "yes" | "true" | "on")
}

/// `Repo.__init__` after the path check of `open`: the search, the worktree and bare rules.
pub(super) fn discover(path: &Path, search_parent_directories: bool) -> Result<Repo, GitError> {
    let git_dir_env = env::var("GIT_DIR");
    let object_dir_env = env::var("GIT_OBJECT_DIRECTORY").map(|d| pypath::abspath(&d));

    let given = pypath::to_text(path);
    let mut epath = if given.is_empty() {
        git_dir_env.clone().unwrap_or_default()
    } else {
        given.clone()
    };
    if epath.is_empty() {
        epath = pypath::to_text(&env::getcwd());
    }
    let epath = pypath::normpath(&pypath::abspath(&expandvars(&pypath::expanduser(&epath))));
    if !exists(&epath) {
        return Err(GitError::NoSuchPath(epath));
    }

    let explicit_git_dir =
        given.is_empty() && git_dir_env.as_deref().is_some_and(|d| !d.is_empty());
    let mut curpath = epath.clone();
    let mut git_dir: Option<String> = None;
    let mut working_tree: Option<String> = None;
    while !curpath.is_empty() {
        if !explicit_git_dir {
            let dotgit = join(&curpath, ".git");
            match find_submodule_git_dir(&dotgit) {
                Err(Stop::Os) => break,
                Err(Stop::Raise(e)) => return Err(e),
                Ok(Some(found)) => {
                    git_dir = Some(pypath::normpath(&join(&curpath, &found)));
                    working_tree = Some(curpath.clone());
                    break;
                }
                Ok(None) => {}
            }
            if exists(&dotgit) && !isdir(&dotgit) {
                break;
            }
        }
        if is_git_dir(&curpath)? {
            git_dir = Some(curpath.clone());
            if isfile(&join(&curpath, "gitdir")) && isfile(&join(&curpath, "commondir")) {
                working_tree = Some(match env::var("GIT_WORK_TREE") {
                    Some(tree) => tree,
                    None => {
                        let content = read_text_strict(&join(&curpath, "gitdir"))?;
                        let mut gitfile = text::strip(&content).to_string();
                        if !pypath::isabs(&gitfile) {
                            gitfile = pypath::normpath(&join(&curpath, &gitfile));
                        }
                        pypath::dirname(&gitfile)
                    }
                });
                break;
            }
            working_tree = Some(pypath::dirname(&curpath));
            if env::var("GIT_COMMON_DIR").is_none() {
                // `_config_reader("repository", git_dir)`: no common folder is known yet.
                let file = pypath::normpath(&join(&curpath, "config"));
                let cfg = config::GitConfig::read(&[pypath::from_text(&file)], None)?;
                if let Some(tree) = cfg.get("core", "worktree") {
                    working_tree = Some(tree.to_string());
                }
            }
            if let Some(tree) = env::var("GIT_WORK_TREE") {
                working_tree = Some(tree);
            }
            break;
        }
        if explicit_git_dir || !search_parent_directories {
            break;
        }
        let (head, tail) = posix::split(&curpath);
        if tail.is_empty() {
            break;
        }
        curpath = head;
    }
    let Some(git_dir) = git_dir else {
        return Err(GitError::InvalidGitRepository(epath));
    };

    let common_dir_env = env::var("GIT_COMMON_DIR");
    let common_text = match &common_dir_env {
        Some(dir) => pypath::abspath(dir),
        None => match std::fs::read(sys_path(&join(&git_dir, "commondir"))) {
            Ok(bytes) => join(&git_dir, text::rstrip_chars(&fsdecode(&bytes), "\r\n")),
            Err(_) => String::new(),
        },
    };
    let common_dir = if common_text.is_empty() {
        git_dir.clone()
    } else {
        common_text
    };
    let working_tree = working_tree.filter(|tree| !tree.is_empty());

    let mut repo = Repo {
        git_dir: pypath::from_text(&git_dir),
        common_dir: pypath::from_text(&common_dir),
        working_tree_dir: None,
        working_dir: pypath::from_text(&common_dir),
        bare: false,
        child_env: Vec::new(),
        helpers: Default::default(),
    };
    // `config_reader("repository").getboolean("core", "bare")`; every error means "not bare".
    let mut bare = match config::repository_config(&repo) {
        Ok(cfg) => cfg.get("core", "bare").is_some_and(is_true),
        Err(_) => false,
    };
    if bare && working_tree.is_some() && isfile(&join(&git_dir, "commondir")) {
        bare = false;
    }
    let working_tree = if bare { None } else { working_tree };

    let mut child_env = Vec::new();
    if common_dir_env.is_some() {
        child_env.push(("GIT_DIR".to_string(), git_dir.clone()));
        child_env.push(("GIT_COMMON_DIR".to_string(), common_dir.clone()));
    } else if git_dir_env.is_some() {
        child_env.push(("GIT_DIR".to_string(), git_dir.clone()));
    }
    if let Some(object_dir) = object_dir_env {
        child_env.push(("GIT_OBJECT_DIRECTORY".to_string(), object_dir));
    }

    repo.working_dir = pypath::from_text(working_tree.as_deref().unwrap_or(&common_dir));
    repo.working_tree_dir = working_tree.map(|tree| pypath::from_text(&tree));
    repo.bare = bare;
    repo.child_env = child_env;
    Ok(repo)
}

// ---- references

/// One step of a reference (`SymbolicReference._get_ref_info`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RefTarget {
    Id(String),
    Ref(String),
}

/// `_git_dir(repo, path)`: these names live in the git folder, every other ref in the common one.
fn ref_base(repo: &Repo, ref_path: &str) -> String {
    if matches!(
        ref_path,
        "HEAD" | "ORIG_HEAD" | "FETCH_HEAD" | "index" | "logs"
    ) {
        pypath::to_text(&repo.git_dir)
    } else {
        pypath::to_text(&repo.common_dir)
    }
}

/// `SymbolicReference._check_ref_name_valid`, the rules of `git check-ref-format` GitPython checks.
fn check_ref_name_valid(ref_path: &str) -> Result<(), GitError> {
    let invalid = |why: &str| value_error(format!("Invalid reference '{ref_path}': {why}"));
    let mut previous: Option<char> = None;
    let mut one_before_previous: Option<char> = None;
    for c in ref_path.chars() {
        if " ~^:?*[\\".contains(c) {
            return Err(invalid(
                "references cannot contain spaces, tildes (~), carets (^), colons (:), question marks (?), \
                 asterisks (*), open brackets ([) or backslashes (\\)",
            ));
        } else if c == '.' {
            if previous.is_none() || previous == Some('/') {
                return Err(invalid(
                    "references cannot start with a period (.) or contain '/.'",
                ));
            } else if previous == Some('.') {
                return Err(invalid("references cannot contain '..'"));
            }
        } else if c == '/' {
            if previous == Some('/') {
                return Err(invalid("references cannot contain '//'"));
            } else if previous.is_none() {
                return Err(invalid("references cannot start with forward slashes '/'"));
            }
        } else if c == '{' && previous == Some('@') {
            return Err(invalid("references cannot contain '@{'"));
        } else if (c as u32) < 32 || c as u32 == 127 {
            return Err(invalid(
                "references cannot contain ASCII control characters",
            ));
        }
        one_before_previous = previous;
        previous = Some(c);
    }
    if previous == Some('.') {
        Err(invalid("references cannot end with a period (.)"))
    } else if previous == Some('/') {
        Err(invalid("references cannot end with a forward slash (/)"))
    } else if previous == Some('@') && one_before_previous.is_none() {
        Err(invalid("references cannot be '@'"))
    } else if ref_path.split('/').any(|part| part.ends_with(".lock")) {
        Err(invalid(
            "references cannot have slash-separated components that end with '.lock'",
        ))
    } else {
        Ok(())
    }
}

/// `SymbolicReference._get_validated_path`: the real path of `base/path`, which must stay inside the
/// real path of `base`.
fn validated_path(base: &str, path: &str) -> Result<String, GitError> {
    let base_path = pypath::realpath(base);
    let abs_path = pypath::realpath(&join(&base_path, path));
    match posix::commonpath(&[&base_path, &abs_path]) {
        Ok(common) if common == base_path => Ok(abs_path),
        _ => Err(value_error(format!(
            "Reference path {} escapes the repository",
            repr_str(path)
        ))),
    }
}

/// `SymbolicReference._get_validated_ref_path`: the name check, then the path check.
fn validated_ref_path(repo: &Repo, ref_path: &str) -> Result<String, GitError> {
    check_ref_name_valid(ref_path)?;
    validated_path(&ref_base(repo, ref_path), ref_path)
}

/// `SymbolicReference._iter_packed_refs`: the `(id, path)` pairs of `<common_dir>/packed-refs`, read
/// line by line; with `until`, the reading stops after the first entry of that path (Python reads
/// the file lazily and stops there, so later lines are never looked at). No file: no entries.
fn packed_refs(repo: &Repo, until: Option<&str>) -> Result<Vec<(String, String)>, GitError> {
    let file = join(&pypath::to_text(&repo.common_dir), "packed-refs");
    let bytes = match std::fs::read(sys_path(&file)) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(Vec::new()),
    };
    let mut entries = Vec::new();
    for raw in universal_lines(&bytes) {
        let decoded = text::decode_utf8(raw, Errors::Strict)?;
        let line = text::strip(&decoded);
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            if line.starts_with("# pack-refs with:") && !line.contains("peeled") {
                return Err(GitError::Builtin(BuiltinError::TypeError(format!(
                    "PackingType of packed-Refs not understood: {}",
                    repr_str(line)
                ))));
            }
            continue;
        }
        if line.starts_with('^') {
            continue;
        }
        let Some((sha, path)) = line.split_once(' ') else {
            return Err(value_error(
                "not enough values to unpack (expected 2, got 1)".to_string(),
            ));
        };
        entries.push((sha.to_string(), path.to_string()));
        if until == Some(path) {
            break;
        }
    }
    Ok(entries)
}

/// `^[0-9A-Fa-f]{40}$` on one word.
fn is_hexsha(word: &str) -> bool {
    word.len() == 40 && word.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Reads `ref_path` (`HEAD` in git_dir; everything else in common_dir; then packed-refs).
pub(super) fn ref_info(repo: &Repo, ref_path: &str) -> Result<RefTarget, GitError> {
    let ref_file = validated_ref_path(repo, ref_path)?;
    let tokens: Vec<String> = match std::fs::read(sys_path(&ref_file)) {
        Ok(bytes) => {
            let value = text::decode_utf8(&bytes, Errors::Strict)?;
            let tokens: Vec<String> = text::split_whitespace(text::rstrip(&value))
                .into_iter()
                .map(str::to_string)
                .collect();
            if tokens.is_empty() {
                // `assert len(tokens) != 0`
                return Err(GitError::Builtin(BuiltinError::AssertionError(
                    String::new(),
                )));
            }
            tokens
        }
        Err(_) => {
            // Probably packed: the entry of this path in packed-refs.
            match packed_refs(repo, Some(ref_path))?
                .into_iter()
                .find(|(_, path)| path == ref_path)
            {
                Some((sha, path)) => vec![sha, path],
                None => {
                    return Err(value_error(format!(
                        "Reference at {} does not exist",
                        repr_str(ref_path)
                    )))
                }
            }
        }
    };
    if tokens[0] == "ref:" {
        return match tokens.get(1) {
            Some(target) => Ok(RefTarget::Ref(target.clone())),
            None => Err(GitError::Builtin(BuiltinError::IndexError(
                "list index out of range".to_string(),
            ))),
        };
    }
    if is_hexsha(&tokens[0]) {
        return Ok(RefTarget::Id(tokens[0].clone()));
    }
    Err(value_error(format!(
        "Failed to parse reference information from {}",
        repr_str(ref_path)
    )))
}

/// `SymbolicReference.dereference_recursive`: at most 5 steps to a 40-hex id.
pub(super) fn dereference(repo: &Repo, ref_path: &str) -> Result<String, GitError> {
    let mut path = ref_path.to_string();
    for _ in 0..5 {
        match ref_info(repo, &path)? {
            RefTarget::Id(hexsha) => return Ok(hexsha),
            RefTarget::Ref(target) => path = target,
        }
    }
    Err(value_error(format!(
        "Too many levels of symbolic references at {}",
        repr_str(&path)
    )))
}

/// How deep `from_path` may follow symbolic references that are not under `refs/` before Python's
/// own limit would stop it.
const FROM_PATH_DEPTH: usize = 100;

/// `SymbolicReference.from_path(repo, path).name`: `HEAD` and every path under `refs/` make a value at
/// once; another path is kept only as a symbolic reference that is not detached.
pub(super) fn from_path_name(repo: &Repo, path: &str, depth: usize) -> Result<String, GitError> {
    if path.is_empty() {
        return Err(value_error(format!(
            "Cannot create Reference from {}",
            repr_str(path)
        )));
    }
    if path == "HEAD" {
        return Ok(path.to_string());
    }
    if path.starts_with("refs/") {
        return Ok(short_name(path));
    }
    let not_suitable = || {
        value_error(format!(
            "Could not find reference type suitable to handle path {}",
            repr_str(path)
        ))
    };
    match ref_info(repo, path) {
        Ok(RefTarget::Ref(next)) => {
            if depth >= FROM_PATH_DEPTH {
                return Err(GitError::Builtin(BuiltinError::RecursionError(
                    "maximum recursion depth exceeded".to_string(),
                )));
            }
            match from_path_name(repo, &next, depth + 1) {
                Ok(_) => Ok(path.to_string()),
                Err(e) if e.is_value_error() => Err(not_suitable()),
                Err(e) => Err(e),
            }
        }
        Ok(RefTarget::Id(_)) => Err(not_suitable()),
        Err(e) if e.is_value_error() || e.is_type_error() => Err(not_suitable()),
        Err(e) => Err(e),
    }
}

/// `repo.head.reference` then the `.invalid` check of `active_branch`: the full path of the ref HEAD
/// names. Err: `DetachedHead(id)`, `Builtin(ValueError)`.
pub(super) fn head_reference(repo: &Repo) -> Result<String, GitError> {
    let target = match ref_info(repo, "HEAD")? {
        RefTarget::Id(hexsha) => return Err(GitError::DetachedHead(hexsha)),
        RefTarget::Ref(target) => target,
    };
    if from_path_name(repo, &target, 0)? == ".invalid" {
        return Err(value_error(
            "HEAD points to 'refs/heads/.invalid', which Git uses to mark refs as incompatible with older clients"
                .to_string(),
        ));
    }
    Ok(target)
}

/// `Head.iter_items(repo)`: the full ref paths under `refs/heads` (the loose files of the folder, links
/// not followed, and the packed-refs paths that start with `refs/heads`), each once, sorted by bytes.
pub(super) fn head_paths(repo: &Repo) -> Result<Vec<String>, GitError> {
    let common = pypath::to_text(&repo.common_dir);
    let top = join(&common, "refs/heads");
    let prefix = format!("{common}/");
    let mut paths: BTreeSet<String> = BTreeSet::new();
    crate::py::fs::walk(
        &pypath::from_text(&top),
        false,
        &mut |root, _dirs, files| {
            let root = pypath::to_text(root);
            for name in files {
                if name == "packed-refs" {
                    continue;
                }
                paths.insert(join(&root, name).replace(&prefix, ""));
            }
        },
    );
    for (_, path) in packed_refs(repo, None)? {
        if path.starts_with("refs/heads") {
            paths.insert(path);
        }
    }
    Ok(paths.into_iter().collect())
}

/// `Head.to_full_path(name)`.
fn full_head_path(name: &str) -> String {
    if name.starts_with("refs/heads/") {
        name.to_string()
    } else {
        format!("refs/heads/{name}")
    }
}

/// The checks `Head._create` makes before it resolves the commit: the name and the path of the ref
/// file. Returns the full ref path and the real path of its file.
pub(super) fn check_head_name(repo: &Repo, name: &str) -> Result<(String, String), GitError> {
    let full = full_head_path(name);
    let file = validated_ref_path(repo, &full)?;
    Ok((full, file))
}

/// `Head.create(repo, name)` with the commit id already found: the checks, then the ref file is
/// written (`<id>\n`, through `<file>.lock`). Returns the full ref path.
pub(super) fn create_head_ref(
    repo: &Repo,
    name: &str,
    commit_id: &str,
) -> Result<String, GitError> {
    let (full, _) = check_head_name(repo, name)?;
    check_new_ref(repo, &full, Some(commit_id))?;
    write_ref(repo, &full, commit_id)?;
    Ok(full)
}

/// The checks of `SymbolicReference._create` (not forced) for the full ref path: the path, then, with
/// the id the ref is to get, an existing file must already hold it.
pub(super) fn check_new_ref(
    repo: &Repo,
    full: &str,
    commit_id: Option<&str>,
) -> Result<(), GitError> {
    let file = validated_ref_path(repo, full)?;
    let Some(commit_id) = commit_id else {
        return Ok(());
    };
    if isfile(&file) {
        let bytes = std::fs::read(sys_path(&file))
            .map_err(|e| OsError::from_io(&e, Some(&pypath::from_text(&file))))?;
        let decoded = text::decode_utf8(&bytes, Errors::Strict)?;
        let existing = text::strip(&decoded);
        if existing != commit_id {
            return Err(GitError::Os(OsError::with_message(
                OsErrorClass::OSError,
                format!(
                    "Reference at {} does already exist, pointing to {}, requested was {}",
                    repr_str(full),
                    repr_str(existing),
                    repr_str(commit_id)
                ),
            )));
        }
    }
    Ok(())
}

/// The write of `set_reference`: the path checked, its folder made, `<value>\n` written through a lock.
pub(super) fn write_ref(repo: &Repo, ref_path: &str, value: &str) -> Result<(), GitError> {
    let file = validated_ref_path(repo, ref_path)?;
    let parent = pypath::dirname(&file);
    if !isdir(&parent) {
        crate::py::fs::makedirs(&pypath::from_text(&parent), true)?;
    }
    write_locked(&file, format!("{value}\n").as_bytes())
}

/// `RefLog.path(ref)` (`_get_validated_reflog_path`): the name check, then `<git_dir>/logs/<path>`
/// checked not to leave that folder.
pub(super) fn reflog_path(repo: &Repo, ref_path: &str) -> Result<String, GitError> {
    check_ref_name_valid(ref_path)?;
    validated_path(&join(&pypath::to_text(&repo.git_dir), "logs"), ref_path)
}

/// gitdb's `LockedFD` for writing: `<file>.lock` is made new (mode 0600), written, and renamed onto
/// the file, which then gets mode 0644. A failed write removes the lock; a failed rename leaves it, as
/// gitdb does.
pub(super) fn write_locked(file: &str, data: &[u8]) -> Result<(), GitError> {
    use std::io::Write;
    let lock = format!("{file}.lock");
    let lock_path = sys_path(&lock);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut handle = options.open(&lock_path).map_err(|_| {
        GitError::Os(OsError::with_message(
            OsErrorClass::OSError,
            format!("Lock at {} could not be obtained", repr_str(&lock)),
        ))
    })?;
    if let Err(e) = handle.write_all(data) {
        drop(handle);
        let _ = std::fs::remove_file(&lock_path);
        return Err(GitError::Os(OsError::from_io(&e, None)));
    }
    drop(handle);
    let target = sys_path(file);
    std::fs::rename(&lock_path, &target)
        .map_err(|e| OsError::from_io2(&e, &pypath::from_text(&lock), &pypath::from_text(file)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644))
            .map_err(|e| OsError::from_io(&e, Some(&pypath::from_text(file))))?;
    }
    Ok(())
}

/// `Reference.name` without a copy: the path without its first two parts (`refs/heads/a/b` -> `a/b`);
/// a path of fewer than three parts is itself.
pub(super) fn short_name_of(ref_path: &str) -> &str {
    let mut slashes = ref_path.match_indices('/');
    match (slashes.next(), slashes.next()) {
        (Some(_), Some((second, _))) => &ref_path[second + 1..],
        _ => ref_path,
    }
}

/// `Reference.name`: the path without its first two parts (`refs/heads/a/b` -> `a/b`).
pub(super) fn short_name(ref_path: &str) -> String {
    short_name_of(ref_path).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;

    const C1: &str = "cdfd40e69fcce92b280e3534f6fbb70cda159aa7";
    const C2: &str = "b1baeaf870f8b6cd7b96d0218584b4417351ea78";

    /// A temp folder that is removed at the end of the test, inside an environment overlay with
    /// none of the variables that change the search.
    struct Sandbox {
        root: String,
        _env: env::EnvGuard,
    }

    impl Sandbox {
        fn new() -> Sandbox {
            let guard = env::isolate();
            for name in [
                "GIT_DIR",
                "GIT_COMMON_DIR",
                "GIT_WORK_TREE",
                "GIT_OBJECT_DIRECTORY",
            ] {
                env::remove(name);
            }
            let tmp = crate::py::fs::mkdtemp("gitstore-").unwrap();
            Sandbox {
                root: pypath::normpath(&pypath::to_text(&tmp)),
                _env: guard,
            }
        }
        fn path(&self, rel: &str) -> String {
            join(&self.root, rel)
        }
        fn mkdir(&self, rel: &str) -> String {
            let p = self.path(rel);
            std::fs::create_dir_all(sys_path(&p)).unwrap();
            p
        }
        fn write(&self, rel: &str, content: &str) -> String {
            let p = self.path(rel);
            std::fs::create_dir_all(sys_path(&pypath::dirname(&p))).unwrap();
            std::fs::write(sys_path(&p), content).unwrap();
            p
        }
        /// `<rel>/.git` with HEAD on `main`, `objects` and `refs/heads`: what `git init` makes.
        fn git_folder(&self, rel: &str) -> String {
            let git = join(rel, ".git");
            self.write(&join(&git, "HEAD"), "ref: refs/heads/main\n");
            self.mkdir(&join(&git, "objects"));
            self.mkdir(&join(&git, "refs/heads"));
            self.mkdir(&join(&git, "refs/tags"));
            self.path(&git)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(sys_path(&self.root));
        }
    }

    fn open(path: &str, search: bool) -> Result<Repo, GitError> {
        discover(&pypath::from_text(path), search)
    }

    #[test]
    fn test_discover_finds_the_repository_above_a_subfolder() {
        let sb = Sandbox::new();
        let git = sb.git_folder("repo");
        let inner = sb.mkdir("repo/pkg/inner");
        let repo_dir = sb.path("repo");

        let repo = open(&inner, true).unwrap();
        assert_eq!(pypath::to_text(repo.git_dir()), git);
        assert_eq!(pypath::to_text(repo.common_dir()), git);
        assert_eq!(
            repo.working_tree_dir().map(pypath::to_text),
            Some(repo_dir.clone())
        );
        assert_eq!(pypath::to_text(repo.working_dir()), repo_dir);
        assert!(!repo.bare());
        assert!(repo.child_env.is_empty());

        // Without search only the given folder is tried.
        let err = open(&inner, false).unwrap_err();
        assert_eq!(err, GitError::InvalidGitRepository(inner.clone()));
        assert_eq!(err.class_name(), "InvalidGitRepositoryError");

        // The root itself, a trailing slash, a dot part, the .git folder and a folder inside it.
        for path in [
            repo_dir.clone(),
            format!("{repo_dir}/"),
            format!("{repo_dir}/./pkg/.."),
            git.clone(),
        ] {
            let repo = open(&path, false).unwrap();
            assert_eq!(pypath::to_text(repo.git_dir()), git, "{path}");
            assert_eq!(
                repo.working_tree_dir().map(pypath::to_text),
                Some(repo_dir.clone()),
                "{path}"
            );
        }
        let repo = open(&join(&git, "refs/heads"), true).unwrap();
        assert_eq!(pypath::to_text(repo.git_dir()), git);

        // A relative path is taken from the current folder; `$NAME` is expanded.
        env::chdir(&pypath::from_text(&repo_dir)).unwrap();
        let repo = open("pkg/inner", true).unwrap();
        assert_eq!(pypath::to_text(repo.git_dir()), git);
        env::set("CODEWIKI_TEST_REPO", &repo_dir);
        let repo = open("${CODEWIKI_TEST_REPO}/pkg", true).unwrap();
        assert_eq!(pypath::to_text(repo.git_dir()), git);
        assert_eq!(
            expandvars("$CODEWIKI_TEST_UNSET_NAME/x"),
            "$CODEWIKI_TEST_UNSET_NAME/x"
        );

        // No repository anywhere above: the path as given, made absolute.
        let plain = sb.mkdir("plain/sub");
        assert_eq!(
            open(&plain, true).unwrap_err(),
            GitError::InvalidGitRepository(plain.clone())
        );

        // A bare repository: no working tree, the git folder is the working folder.
        sb.write("bare.git/HEAD", "ref: refs/heads/main\n");
        sb.mkdir("bare.git/objects");
        sb.mkdir("bare.git/refs");
        sb.write("bare.git/config", "[core]\n\tbare = true\n");
        let bare = sb.path("bare.git");
        let repo = open(&bare, false).unwrap();
        assert!(repo.bare());
        assert_eq!(repo.working_tree_dir(), None);
        assert_eq!(pypath::to_text(repo.working_dir()), bare);
    }

    #[test]
    fn test_discover_stops_at_a_broken_git_file() {
        let sb = Sandbox::new();
        let git = sb.git_folder("repo");
        sb.write("repo/broken/.git", "this is no pointer\n");
        let broken = sb.path("repo/broken");
        // The repository above is NOT used.
        assert_eq!(
            open(&broken, true).unwrap_err(),
            GitError::InvalidGitRepository(broken.clone())
        );
        let deeper = sb.mkdir("repo/broken/deeper");
        assert_eq!(
            open(&deeper, true).unwrap_err(),
            GitError::InvalidGitRepository(deeper.clone())
        );

        // A valid pointer file (relative to its folder) is followed.
        sb.write("repo/linked/.git", "gitdir: ../.git\r\n");
        let linked = sb.path("repo/linked");
        let repo = open(&linked, false).unwrap();
        assert_eq!(pypath::to_text(repo.git_dir()), git);
        assert_eq!(repo.working_tree_dir().map(pypath::to_text), Some(linked));

        // A pointer to a folder that is no repository stops the search too.
        sb.write("repo/dangling/.git", "gitdir: /nowhere/at/all\n");
        let dangling = sb.path("repo/dangling");
        assert_eq!(
            open(&dangling, true).unwrap_err(),
            GitError::InvalidGitRepository(dangling)
        );
    }

    #[test]
    fn test_missing_path_is_no_such_path() {
        let sb = Sandbox::new();
        sb.git_folder("repo");
        for search in [true, false] {
            let missing = sb.path("nowhere");
            let err = open(&missing, search).unwrap_err();
            assert_eq!(err, GitError::NoSuchPath(missing.clone()));
            assert_eq!(err.class_name(), "NoSuchPathError");
            assert_eq!(err.to_string(), missing);
            assert!(err.is_os_error());
        }
        // Inside a repository, a missing path is still NoSuchPath, not the repository.
        let missing = sb.path("repo/not/there");
        assert_eq!(
            open(&missing, true).unwrap_err(),
            GitError::NoSuchPath(missing)
        );
    }

    #[test]
    fn test_head_on_a_branch_and_detached() {
        let sb = Sandbox::new();
        let git = sb.git_folder("repo");
        let repo = open(&sb.path("repo"), false).unwrap();

        // No commit yet: the branch is known, its commit is not.
        assert_eq!(head_reference(&repo).unwrap(), "refs/heads/main");
        assert_eq!(short_name(&head_reference(&repo).unwrap()), "main");
        let err = dereference(&repo, "HEAD").unwrap_err();
        assert!(err.is_value_error());
        assert_eq!(
            err.to_string(),
            "Reference at 'refs/heads/main' does not exist"
        );

        sb.write("repo/.git/refs/heads/main", &format!("{C1}\n"));
        assert_eq!(dereference(&repo, "HEAD").unwrap(), C1);
        assert_eq!(
            ref_info(&repo, "HEAD").unwrap(),
            RefTarget::Ref("refs/heads/main".into())
        );
        assert_eq!(
            ref_info(&repo, "refs/heads/main").unwrap(),
            RefTarget::Id(C1.into())
        );

        // A branch with slashes.
        sb.write("repo/.git/refs/heads/feature/x/y", &format!("{C2}\n"));
        sb.write("repo/.git/HEAD", "ref: refs/heads/feature/x/y\n");
        assert_eq!(short_name(&head_reference(&repo).unwrap()), "feature/x/y");
        assert_eq!(dereference(&repo, "HEAD").unwrap(), C2);

        // Detached.
        sb.write("repo/.git/HEAD", &format!("{C1}\n"));
        let err = head_reference(&repo).unwrap_err();
        assert_eq!(err, GitError::DetachedHead(C1.into()));
        assert!(err.is_type_error());
        assert_eq!(dereference(&repo, "HEAD").unwrap(), C1);

        // Reftable: HEAD names `.invalid`.
        sb.write("repo/.git/HEAD", "ref: refs/heads/.invalid\n");
        assert_eq!(
            head_reference(&repo).unwrap_err().to_string(),
            "HEAD points to 'refs/heads/.invalid', which Git uses to mark refs as incompatible with older clients"
        );

        // A HEAD that cannot be parsed, an empty one, a loop of symbolic refs.
        sb.write("repo/.git/HEAD", "garbage\n");
        assert_eq!(
            ref_info(&repo, "HEAD").unwrap_err().to_string(),
            "Failed to parse reference information from 'HEAD'"
        );
        sb.write("repo/.git/HEAD", "\n");
        assert_eq!(
            ref_info(&repo, "HEAD").unwrap_err().class_name(),
            "AssertionError"
        );
        sb.write("repo/.git/refs/heads/a", "ref: refs/heads/b\n");
        sb.write("repo/.git/refs/heads/b", "ref: refs/heads/a\n");
        assert_eq!(
            dereference(&repo, "refs/heads/a").unwrap_err().to_string(),
            "Too many levels of symbolic references at 'refs/heads/b'"
        );

        // Names git refuses, and a path that leaves the repository.
        assert_eq!(
            ref_info(&repo, "refs/heads/a..b").unwrap_err().to_string(),
            "Invalid reference 'refs/heads/a..b': references cannot contain '..'"
        );
        assert_eq!(
            ref_info(&repo, "refs/heads/x.lock").unwrap_err().to_string(),
            "Invalid reference 'refs/heads/x.lock': references cannot have slash-separated components that end \
             with '.lock'"
        );
        #[cfg(unix)]
        {
            let outside = sb.mkdir("outside");
            std::os::unix::fs::symlink(
                sys_path(&outside),
                sys_path(&join(&git, "refs/heads/escape")),
            )
            .unwrap();
            assert_eq!(
                ref_info(&repo, "refs/heads/escape/x")
                    .unwrap_err()
                    .to_string(),
                "Reference path 'refs/heads/escape/x' escapes the repository"
            );
        }
    }

    #[test]
    fn test_branches_join_loose_and_packed_refs_sorted() {
        let sb = Sandbox::new();
        sb.git_folder("repo");
        let repo = open(&sb.path("repo"), false).unwrap();
        assert!(head_paths(&repo).unwrap().is_empty());

        for name in [
            "main",
            "beta",
            "zeta",
            "feature/x/y",
            "docs/codewiki-20240101-120000",
        ] {
            sb.write(&format!("repo/.git/refs/heads/{name}"), &format!("{C1}\n"));
        }
        sb.write(
            "repo/.git/packed-refs",
            &format!(
                "# pack-refs with: peeled fully-peeled sorted \n{C2} refs/heads/Alpha\n{C1} refs/heads/main\n\
                 {C1} refs/tags/v1\n^{C2}\n{C2} refs/remotes/origin/main\n"
            ),
        );
        let paths = head_paths(&repo).unwrap();
        let names: Vec<String> = paths.iter().map(|p| short_name(p)).collect();
        assert_eq!(
            names,
            [
                "Alpha",
                "beta",
                "docs/codewiki-20240101-120000",
                "feature/x/y",
                "main",
                "zeta"
            ]
        );
        assert_eq!(paths[0], "refs/heads/Alpha");

        // A packed-only branch is read from packed-refs; a loose file wins over the packed line.
        assert_eq!(dereference(&repo, "refs/heads/Alpha").unwrap(), C2);
        assert_eq!(dereference(&repo, "refs/heads/main").unwrap(), C1);
        assert_eq!(
            ref_info(&repo, "refs/heads/nope").unwrap_err().to_string(),
            "Reference at 'refs/heads/nope' does not exist"
        );

        // A packing scheme GitPython does not know.
        sb.write(
            "repo/.git/packed-refs",
            &format!("# pack-refs with: sorted\n{C2} refs/heads/Alpha\n"),
        );
        let err = head_paths(&repo).unwrap_err();
        assert_eq!(err.class_name(), "TypeError");
        assert_eq!(
            err.to_string(),
            "PackingType of packed-Refs not understood: '# pack-refs with: sorted'"
        );
    }

    #[test]
    fn test_create_head_ref_writes_the_file_and_refuses_another_commit() {
        let sb = Sandbox::new();
        let git = sb.git_folder("repo");
        sb.write("repo/.git/refs/heads/main", &format!("{C2}\n"));
        sb.write("repo/.git/refs/heads/other", &format!("{C1}\n"));
        let repo = open(&sb.path("repo"), false).unwrap();

        let name = "docs/codewiki-20240101-120000";
        let path = create_head_ref(&repo, name, C2).unwrap();
        assert_eq!(path, format!("refs/heads/{name}"));
        assert_eq!(short_name(&path), name);
        let file = join(&git, &path);
        assert_eq!(
            std::fs::read_to_string(sys_path(&file)).unwrap(),
            format!("{C2}\n")
        );
        assert!(!lexists(&format!("{file}.lock")));
        assert_eq!(
            head_paths(&repo).unwrap(),
            vec![
                path.clone(),
                "refs/heads/main".into(),
                "refs/heads/other".into()
            ]
        );

        // The same branch at the same commit: no error; a full path is taken as it is.
        assert_eq!(create_head_ref(&repo, name, C2).unwrap(), path);
        assert_eq!(
            create_head_ref(&repo, "refs/heads/main", C2).unwrap(),
            "refs/heads/main"
        );

        // The branch exists elsewhere.
        let err = create_head_ref(&repo, "other", C2).unwrap_err();
        assert_eq!(err.class_name(), "OSError");
        assert_eq!(
            err.to_string(),
            format!("Reference at 'refs/heads/other' does already exist, pointing to '{C1}', requested was '{C2}'")
        );
        assert!(err.is_os_error());

        // A part of the name is a branch file.
        let err = create_head_ref(&repo, "other/x", C2).unwrap_err();
        assert_eq!(err.class_name(), "FileExistsError");
        let other = pypath::realpath(&join(&git, "refs/heads/other"));
        assert_eq!(
            err.to_string(),
            format!("[Errno 17] File exists: '{other}'")
        );

        // A name git refuses: nothing is written.
        let err = create_head_ref(&repo, "bad name", C2).unwrap_err();
        assert!(err.is_value_error());
        assert!(err.to_string().starts_with(
            "Invalid reference 'refs/heads/bad name': references cannot contain spaces"
        ));
        assert!(check_head_name(&repo, "-ok/name").is_ok());
        assert!(!lexists(&join(&git, "refs/heads/bad name")));
    }
}
