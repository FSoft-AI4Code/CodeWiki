//! `git.IndexFile` of `repo.index`: the diff of the index against the working tree and (reversed)
//! against a commit, `add` (the walk of a folder, the path checks, one blob per file, one index
//! update) and `commit` (the hooks, the identity, the dates, the commit object byte for byte as
//! GitPython writes it, the move of HEAD).

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::program::{self, Mode};
use super::{cache, config, refs, store, Commit, Diff, GitError, Repo};
use crate::py;
use crate::py::exceptions::{BuiltinError, OsError, PyException};
use crate::py::fmt::repr_str;
use crate::py::path::posix;
use crate::py::text::Errors;

/// The options GitPython gives every diff of the index.
const DIFF_ARGS: [&str; 6] = [
    "--abbrev=40",
    "--full-index",
    "-M",
    "--raw",
    "-z",
    "--no-color",
];

/// `git.IndexFile` of `repo.index`: the default index file of the repository.
#[derive(Debug, Clone)]
pub struct IndexFile<'r> {
    repo: &'r Repo,
}

/// `git.BaseIndexEntry`, the two fields a caller can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    /// `0o100644`, `0o100755` or `0o120000`.
    pub mode: u32,
    /// Relative to the working tree, with `/`.
    pub path: String,
}

/// An entry `add` staged: its mode, its blob id and its path.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Staged {
    mode: u32,
    id: String,
    path: String,
}

impl<'r> IndexFile<'r> {
    /// For `Repo::index`.
    pub(super) fn new(repo: &'r Repo) -> IndexFile<'r> {
        IndexFile { repo }
    }

    /// `index.diff(other)`: `None` compares the working tree with the index; `Some(rev)` compares the
    /// commit `rev` names with the index, reversed (`-R`), as GitPython does it.
    pub fn diff(&self, other: Option<&str>) -> Result<Vec<Diff>, GitError> {
        match other {
            None => {
                let mut args = vec!["diff"];
                args.extend(DIFF_ARGS);
                program::diff(self.repo, &args)
            }
            Some(rev) => {
                let id = program::rev_parse_commit(self.repo, rev)?;
                let mut args = vec!["diff", "-R", id.as_str(), "--cached"];
                args.extend(DIFF_ARGS);
                program::diff(self.repo, &args)
            }
        }
    }

    /// `index.add(items)`: every item is checked first; then each path is expanded (a folder is
    /// walked), each file is written as a blob, and the index gets all entries in one update.
    pub fn add(&self, items: &[&str]) -> Result<Vec<IndexEntry>, GitError> {
        let mut paths = Vec::with_capacity(items.len());
        for item in items {
            paths.push(self.relative_item(item)?);
        }
        let mut staged: Vec<Staged> = Vec::new();
        if !paths.is_empty() {
            // `@unbare_repo` of `_entries_for_paths`.
            let root = match (&self.repo.working_tree_dir, self.repo.bare) {
                (Some(dir), false) => py::path::to_text(dir),
                _ => {
                    return Err(GitError::InvalidGitRepository(
                        "Method '_entries_for_paths' cannot operate on bare repositories"
                            .to_string(),
                    ))
                }
            };
            for path in &paths {
                expand_path(&root, path, &mut |filepath| {
                    staged.push(self.store_path(&root, &filepath)?);
                    Ok(())
                })?;
            }
        }
        for entry in &staged {
            validate_repo_path(&entry.path, Some(entry.mode))?;
        }
        // `self.entries[(path, 0)] = IndexEntry.from_base(entry)` (the index file is read at the first
        // of them), then `self.write(ignore_extension_data=True)`: GitPython writes the file itself.
        let index_path = self.index_path();
        let mut cache = cache::read_index(&index_path)?;
        for entry in &staged {
            cache.set(cache::CacheEntry::from_base(
                entry.mode,
                &entry.id,
                &entry.path,
            )?);
        }
        cache::write_index(&index_path, &cache)?;
        Ok(staged
            .into_iter()
            .map(|e| IndexEntry {
                mode: e.mode,
                path: e.path,
            })
            .collect())
    }

    /// `IndexFile._to_relative_path(item)`: on a bare repository a relative path stays as it is and
    /// an absolute one is refused.
    fn relative_item(&self, item: &str) -> Result<String, GitError> {
        match (&self.repo.working_tree_dir, self.repo.bare) {
            (Some(dir), false) => to_relative_path(&py::path::to_text(dir), item),
            _ if item.starts_with('/') => Err(GitError::InvalidGitRepository(
                "paths with a drive or root require a non-bare repository".to_string(),
            )),
            _ => Ok(item.to_string()),
        }
    }

    /// `IndexFile._store_path(filepath)` (the current folder is the working tree there): the checks,
    /// then the blob of the file (its raw bytes) or of the link (its target).
    fn store_path(&self, root: &str, filepath: &str) -> Result<Staged, GitError> {
        let filepath = to_relative_path(root, filepath)?;
        validate_repo_path(&filepath, None)?;
        let mut parent = py::path::realpath(&py::path::to_text(&self.repo.working_dir));
        let components: Vec<&str> = filepath.split('/').collect();
        for component in &components[..components.len() - 1] {
            parent = posix::join(&parent, &[component]);
            if is_link(&parent) || py::path::realpath(&parent) != py::path::abspath(&parent) {
                return Err(value_error(format!(
                    "Cannot stage a path beyond a symbolic link: {}",
                    repr_str(&filepath)
                )));
            }
        }
        let full = posix::join(root, &[&filepath]);
        let meta =
            std::fs::symlink_metadata(sys_path(&full)).map_err(|e| os_error(&e, &filepath))?;
        let (mode, data) = if meta.file_type().is_symlink() {
            let target =
                std::fs::read_link(sys_path(&full)).map_err(|e| os_error(&e, &filepath))?;
            // `force_bytes(os.readlink(..))`: the target's text, encoded as strict UTF-8.
            (
                0o120000,
                py::text::encode_utf8(&py::path::to_text(&target))?,
            )
        } else if meta.file_type().is_file() {
            let mut file =
                std::fs::File::open(sys_path(&full)).map_err(|e| os_error(&e, &filepath))?;
            let opened = file.metadata().map_err(|e| os_error(&e, &filepath))?;
            if !opened.is_file() {
                return Err(value_error(format!(
                    "Can only stage a regular file: {}",
                    repr_str(&filepath)
                )));
            }
            let mut data = Vec::new();
            file.read_to_end(&mut data)
                .map_err(|e| os_error(&e, &filepath))?;
            let mode = if owner_may_execute(&opened) {
                0o100755
            } else {
                0o100644
            };
            (mode, data)
        } else {
            return Err(value_error(format!(
                "Can only stage a regular file or symbolic link: {}",
                repr_str(&filepath)
            )));
        };
        let out = program::run(
            self.repo,
            &["hash-object", "-t", "blob", "-w", "--stdin", "--literally"],
            Some(&data),
            &[],
            Mode::Stream,
        )?;
        Ok(Staged {
            mode,
            id: String::from_utf8_lossy(&out).trim().to_string(),
            path: filepath,
        })
    }

    /// `index.commit(message)`: the hooks `pre-commit` and `commit-msg`, the tree of the index, the
    /// commit object (parent: the commit of HEAD, if any), HEAD moved to it, the hook `post-commit`.
    pub fn commit(&self, message: &str) -> Result<Commit<'r>, GitError> {
        self.run_commit_hook("pre-commit", &[])?;
        let editmsg = posix::join(
            &py::path::to_text(&self.repo.common_dir),
            &["COMMIT_EDITMSG"],
        );
        self.write_commit_editmsg(&editmsg, message)?;
        self.run_commit_hook("commit-msg", &[&editmsg])?;
        let raw = std::fs::read(sys_path(&editmsg)).map_err(|e| os_error(&e, &editmsg))?;
        let message = py::text::decode_utf8(&raw, Errors::Strict)?;
        std::fs::remove_file(sys_path(&editmsg)).map_err(|e| os_error(&e, &editmsg))?;

        // `self.write_tree()`: the trees are made and written by GitPython itself.
        let tree = cache::write_tree(self.repo, &self.index_path())?;

        // `repo.head.commit`; a ValueError means there is no commit yet.
        let parent = match store::dereference(self.repo, "HEAD")
            .and_then(|id| program::commit_of_ref(self.repo, &id))
        {
            Ok(id) => Some(id),
            Err(e) if e.is_value_error() => None,
            Err(e) => return Err(e),
        };

        let cfg = config::merged_config(self.repo)?;
        let committer = main_actor(&cfg, "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL")?;
        let author = main_actor(&cfg, "GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL")?;

        let unix_time = py::datetime::time().floor() as i64;
        let offset = local_altz();
        let author_date = py::env::var("GIT_AUTHOR_DATE").unwrap_or_default();
        let (author_time, author_offset) = if author_date.is_empty() {
            (unix_time, offset)
        } else {
            parse_date(&author_date)?
        };
        let committer_date = py::env::var("GIT_COMMITTER_DATE").unwrap_or_default();
        let (committer_time, committer_offset) = if committer_date.is_empty() {
            (unix_time, offset)
        } else {
            parse_date(&committer_date)?
        };
        let encoding = commit_encoding(&cfg)?;

        let object = serialize_commit(&CommitObject {
            tree: &tree,
            parent: parent.as_deref(),
            author: &author,
            author_time,
            author_offset,
            committer: &committer,
            committer_time,
            committer_offset,
            encoding: &encoding,
            message: &message,
        })?;
        let id = program::run(
            self.repo,
            &[
                "hash-object",
                "-t",
                "commit",
                "-w",
                "--stdin",
                "--literally",
            ],
            Some(&object),
            &[],
            Mode::Stream,
        )?;
        let id = String::from_utf8_lossy(&id).trim().to_string();
        refs::advance_head(self.repo, &id, &message)?;
        self.run_commit_hook("post-commit", &[])?;
        Ok(Commit {
            repo: self.repo,
            hexsha: id,
        })
    }

    /// `_write_commit_editmsg`: the file is opened (made empty) first, then the message is encoded.
    fn write_commit_editmsg(&self, path: &str, message: &str) -> Result<(), GitError> {
        use std::io::Write;
        let mut file = std::fs::File::create(sys_path(path)).map_err(|e| os_error(&e, path))?;
        let bytes = py::text::encode_utf8(message)?;
        file.write_all(&bytes).map_err(|e| os_error(&e, path))
    }

    /// `_commit_hook_path(name, index)`: `<git_dir>/hooks/<name>`, or the folder `core.hooksPath`
    /// names (relative to the working folder).
    fn hook_path(&self, name: &str) -> Result<String, GitError> {
        let cfg = config::merged_config(self.repo)?;
        let hooks_dir = cfg.get("core", "hooksPath").unwrap_or("");
        if hooks_dir.is_empty() {
            return Ok(posix::join(
                &py::path::to_text(&self.repo.git_dir),
                &["hooks", name],
            ));
        }
        let joined = posix::join(
            &py::path::to_text(&self.repo.working_dir),
            &[&py::path::expanduser(hooks_dir), name],
        );
        Ok(py::path::abspath(&joined))
    }

    /// `run_commit_hook(name, index, *args)`: a hook that is not there or not executable is skipped.
    fn run_commit_hook(&self, name: &str, args: &[&str]) -> Result<(), GitError> {
        let hp = self.hook_path(name)?;
        if !is_executable(&hp) {
            return Ok(());
        }
        let mut command = Command::new(py::path::from_text(&hp));
        command.args(args);
        command.env("GIT_INDEX_FILE", py::path::from_text(&self.index_path()));
        command.env("GIT_EDITOR", ":");
        command.current_dir(&self.repo.working_dir);
        py::env::apply_to(&mut command);
        command.stdin(Stdio::inherit());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        let output = match command.spawn().and_then(|child| child.wait_with_output()) {
            Ok(output) => output,
            Err(e) => {
                let error = OsError::from_io(&e, Some(&py::path::from_text(&hp)));
                return Err(GitError::Hook {
                    path: hp,
                    cause: format!("{}('{}')", error.class_name(), error),
                    stderr: String::new(),
                    stdout: String::new(),
                });
            }
        };
        let status = exit_status(&output.status);
        if status != 0 {
            return Err(GitError::Hook {
                path: hp,
                cause: format!("exit code({status})"),
                stderr: py::text::decode_utf8(&output.stderr, Errors::Replace)?,
                stdout: py::text::decode_utf8(&output.stdout, Errors::Replace)?,
            });
        }
        Ok(())
    }

    /// The text of `<git_dir>/index` (`index.path`), given to git and to the hooks as GIT_INDEX_FILE.
    fn index_path(&self) -> String {
        posix::join(&py::path::to_text(&self.repo.git_dir), &["index"])
    }
}

// ---------------------------------------------------------------------------------------------------
// Hooks

/// `os.access(path, X_OK)`, read from the mode bits (a stated limit).
#[cfg(unix)]
fn is_executable(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(sys_path(path))
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &str) -> bool {
    std::fs::metadata(sys_path(path)).is_ok()
}

/// Python's `returncode`: the exit code, or `-N` for a process killed by signal N.
#[cfg(unix)]
fn exit_status(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => code,
        (None, Some(signal)) => -signal,
        (None, None) => -1,
    }
}

#[cfg(not(unix))]
fn exit_status(status: &std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(-1)
}

// ---------------------------------------------------------------------------------------------------
// Identity

/// A name and an e-mail (`git.Actor`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Actor {
    pub(super) name: String,
    pub(super) email: String,
}

/// `Actor._main_actor(env_name, env_email, config_reader)`: for the name and then the e-mail, the
/// variable when it is set (even empty), else `user.<name|email>` of the config; no value or an empty
/// one gives the default (`<login>@<host>`, the name is its part before the first `@`).
pub(super) fn main_actor(
    cfg: &config::GitConfig,
    env_name: &str,
    env_email: &str,
) -> Result<Actor, GitError> {
    // `get_user_id()` is asked once at most.
    fn default_email(user_id: &mut Option<String>) -> Result<String, GitError> {
        if user_id.is_none() {
            *user_id = Some(get_user_id()?);
        }
        Ok(user_id.clone().unwrap_or_default())
    }
    let mut user_id: Option<String> = None;
    let name = match py::env::var(env_name) {
        Some(value) => value,
        None => match cfg.get("user", "name") {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => default_email(&mut user_id)?
                .split('@')
                .next()
                .unwrap_or("")
                .to_string(),
        },
    };
    let email = match py::env::var(env_email) {
        Some(value) => value,
        None => match cfg.get("user", "email") {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => default_email(&mut user_id)?,
        },
    };
    Ok(Actor { name, email })
}

/// `git.util.get_user_id()`: `<getpass.getuser()>@<platform.node()>`.
fn get_user_id() -> Result<String, GitError> {
    Ok(format!("{}@{}", getuser()?, node()))
}

/// Runs a small system program and gives its output, stripped, when it ended well.
fn program_output(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args);
    py::env::apply_to(&mut command);
    command.stdin(Stdio::null());
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = py::text::decode_utf8(&output.stdout, Errors::SurrogateEscape).ok()?;
    Some(py::text::strip(&text).to_string())
}

/// `getpass.getuser()`: the first of LOGNAME, USER, LNAME, USERNAME that is not empty, else the
/// user database (`pwd.getpwuid(os.getuid())`, asked through `id -un`). Err: Python's `KeyError`.
fn getuser() -> Result<String, GitError> {
    for name in ["LOGNAME", "USER", "LNAME", "USERNAME"] {
        if let Some(user) = py::env::var(name) {
            if !user.is_empty() {
                return Ok(user);
            }
        }
    }
    match program_output("id", &["-un"]) {
        Some(user) if !user.is_empty() => Ok(user),
        _ => Err(GitError::Builtin(BuiltinError::KeyError(format!(
            "getpwuid(): uid not found: {}",
            uid()
        )))),
    }
}

/// `os.getuid()`.
#[cfg(unix)]
fn uid() -> String {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata("/proc/self") {
        Ok(meta) => meta.uid().to_string(),
        Err(_) => program_output("id", &["-u"]).unwrap_or_default(),
    }
}

#[cfg(not(unix))]
fn uid() -> String {
    String::new()
}

/// `platform.node()`: the host name, or an empty text.
fn node() -> String {
    if let Ok(bytes) = std::fs::read("/proc/sys/kernel/hostname") {
        if let Ok(text) = py::text::decode_utf8(&bytes, Errors::SurrogateEscape) {
            return py::text::strip(&text).to_string();
        }
    }
    if let Some(name) = program_output("uname", &["-n"]) {
        return name;
    }
    py::env::var("COMPUTERNAME").unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------
// Dates

/// `altzone if is_dst else timezone`: the local offset now, in seconds WEST of UTC.
fn local_altz() -> i64 {
    let z = py::datetime::strftime("%z");
    let head: String = z.chars().take(5).collect();
    match verify_utctz(&head) {
        Some(offset) => utctz_to_altz(offset),
        None => 0,
    }
}

/// `verify_utctz(offset)`: `+hhmm` or `-hhmm`.
fn verify_utctz(offset: &str) -> Option<&str> {
    let chars: Vec<char> = offset.chars().collect();
    let ok = chars.len() == 5
        && matches!(chars[0], '+' | '-')
        && chars[1..].iter().all(char::is_ascii_digit);
    ok.then_some(offset)
}

/// `utctz_to_altz("+0130")`: seconds west of UTC (`-5400`).
fn utctz_to_altz(utctz: &str) -> i64 {
    let value: i64 = utctz.trim_start_matches('+').parse().unwrap_or(0);
    let seconds = (value.abs() / 100) * 3600 + (value.abs() % 100) * 60;
    if value < 0 {
        seconds
    } else {
        -seconds
    }
}

/// `altz_to_utctz_str(altz)`: `+hhmm` / `-hhmm` (east of UTC is `+`).
pub(super) fn altz_to_utctz_str(altz: i64) -> String {
    let hours = altz.abs() / 3600;
    let minutes = (altz.abs() % 3600) / 60;
    let sign = if altz >= 60 { '-' } else { '+' };
    format!("{sign}{hours:02}{minutes:02}")
}

/// `int(text)` of Python for a text of ASCII digits: blanks around, a sign, `_` between digits.
fn python_int(text: &str) -> Option<i64> {
    let text = py::text::strip(text);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    if !digits.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    let value: i64 = digits.replace('_', "").parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `git.objects.util.parse_date(text)`: `(seconds since the epoch, offset in seconds west of UTC)`.
/// The clock time of the ISO and RFC forms is taken as UTC, not moved by the offset (GitPython's
/// quirk). Err: `ValueError("Unsupported date format or type: <text>, type=<class 'str'>")`, where
/// the text has lost its offset when the offset was read before the failure.
fn parse_date(string_date: &str) -> Result<(i64, i64), GitError> {
    let mut text = string_date.to_string();
    parse_date_text(&mut text).ok_or_else(|| {
        value_error(format!(
            "Unsupported date format or type: {text}, type=<class 'str'>"
        ))
    })
}

/// The body of `parse_date`'s `try`; `text` is changed as the source changes `string_date`.
fn parse_date_text(text: &mut String) -> Option<(i64, i64)> {
    if text.matches(' ').count() == 1 && !text.contains(':') {
        let words = py::text::split_whitespace(text);
        if words.len() != 2 {
            return None;
        }
        let timestamp = words[0].strip_prefix('@').unwrap_or(words[0]);
        let timestamp = python_int(timestamp)?;
        let offset = verify_utctz(words[1])?;
        return Some((timestamp, utctz_to_altz(offset)));
    }
    let chars: Vec<char> = text.chars().collect();
    let mut offset_str = "+0000".to_string();
    // `string_date[-5]`: an IndexError when the text is shorter.
    let fifth_last = *chars.get(chars.len().checked_sub(5)?)?;
    if matches!(fifth_last, '-' | '+') {
        let tail: String = chars[chars.len() - 5..].iter().collect();
        offset_str = verify_utctz(&tail)?.to_string();
        *text = chars[..chars.len().saturating_sub(6)].iter().collect();
    }
    let offset = utctz_to_altz(&offset_str);
    let chars: Vec<char> = text.chars().collect();
    let rfind = |c: char| chars.iter().rposition(|&x| x == c);
    let (formats, splitter): (&[&[Item]], Option<usize>) = if chars.contains(&',') {
        (&[RFC_2822_DATE], rfind(' '))
    } else {
        (
            &[ISO_DATE, DOTTED_DATE, US_DATE, EUROPEAN_DATE],
            rfind('T').or_else(|| rfind(' ')),
        )
    };
    let splitter = splitter?;
    let time_part = &chars[splitter + 1..];
    let date_part = &chars[..splitter];
    let clock = strptime(time_part, CLOCK_TIME)?;
    for format in formats {
        if let Some(date) = strptime(date_part, format) {
            let days = days_from_civil(date.year, date.month, date.day);
            return Some((
                days * 86400 + clock.hour * 3600 + clock.minute * 60 + clock.second,
                offset,
            ));
        }
    }
    None
}

/// One piece of a `time.strptime` format, as the regular expression `_strptime` makes of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    /// A character of the format (matched without case).
    Lit(char),
    /// A run of blanks in the format: `\s+`.
    Blanks,
    /// `%Y`: `\d\d\d\d`.
    Year,
    /// `%m`: `1[0-2]|0[1-9]|[1-9]`.
    Month,
    /// `%d`: `3[0-1]|[1-2]\d|0[1-9]|[1-9]| [1-9]`.
    Day,
    /// `%H`: `2[0-3]|[0-1]\d|\d`.
    Hour,
    /// `%M`: `[0-5]\d|\d`.
    Minute,
    /// `%S`: `6[0-1]|[0-5]\d|\d`.
    Second,
    /// `%a`: an abbreviated weekday name of the C locale.
    Weekday,
    /// `%b`: an abbreviated month name of the C locale.
    MonthName,
}

/// `%a, %d %b %Y`.
const RFC_2822_DATE: &[Item] = &[
    Item::Weekday,
    Item::Lit(','),
    Item::Blanks,
    Item::Day,
    Item::Blanks,
    Item::MonthName,
    Item::Blanks,
    Item::Year,
];
/// `%Y-%m-%d`.
const ISO_DATE: &[Item] = &[
    Item::Year,
    Item::Lit('-'),
    Item::Month,
    Item::Lit('-'),
    Item::Day,
];
/// `%Y.%m.%d`.
const DOTTED_DATE: &[Item] = &[
    Item::Year,
    Item::Lit('.'),
    Item::Month,
    Item::Lit('.'),
    Item::Day,
];
/// `%m/%d/%Y`.
const US_DATE: &[Item] = &[
    Item::Month,
    Item::Lit('/'),
    Item::Day,
    Item::Lit('/'),
    Item::Year,
];
/// `%d.%m.%Y`.
const EUROPEAN_DATE: &[Item] = &[
    Item::Day,
    Item::Lit('.'),
    Item::Month,
    Item::Lit('.'),
    Item::Year,
];
/// `%H:%M:%S`.
const CLOCK_TIME: &[Item] = &[
    Item::Hour,
    Item::Lit(':'),
    Item::Minute,
    Item::Lit(':'),
    Item::Second,
];

const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// The fields `strptime` read (Python's defaults: 1900-01-01 00:00:00).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fields {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
}

impl Fields {
    fn set(&mut self, item: Item, value: i64) {
        match item {
            Item::Year => self.year = value,
            Item::Month | Item::MonthName => self.month = value,
            Item::Day => self.day = value,
            Item::Hour => self.hour = value,
            Item::Minute => self.minute = value,
            Item::Second => self.second = value,
            Item::Lit(_) | Item::Blanks | Item::Weekday => {}
        }
    }
}

/// The value of an ASCII digit.
fn digit(c: char) -> Option<i64> {
    c.to_digit(10).filter(|_| c.is_ascii_digit()).map(i64::from)
}

/// The ways `item` can match at the start of `input`, in the order the regular expression tries
/// them: (characters taken, value).
fn candidates(item: Item, input: &[char]) -> Vec<(usize, i64)> {
    let d = |i: usize| input.get(i).copied().and_then(digit);
    let two = |first: fn(i64) -> bool, second: fn(i64) -> bool| match (d(0), d(1)) {
        (Some(a), Some(b)) if first(a) && second(b) => Some((2, a * 10 + b)),
        _ => None,
    };
    let one = |pred: fn(i64) -> bool| d(0).filter(|v| pred(*v)).map(|v| (1, v));
    let any = |_: i64| true;
    let mut out = Vec::new();
    match item {
        Item::Lit(c) => {
            if input
                .first()
                .is_some_and(|x| x.to_lowercase().eq(c.to_lowercase()))
            {
                out.push((1, 0));
            }
        }
        Item::Blanks => {
            let run = input.iter().take_while(|c| py::text::is_space(**c)).count();
            out.extend((1..=run).rev().map(|n| (n, 0)));
        }
        Item::Year => {
            if let (Some(a), Some(b), Some(c), Some(e)) = (d(0), d(1), d(2), d(3)) {
                out.push((4, a * 1000 + b * 100 + c * 10 + e));
            }
        }
        Item::Month => {
            out.extend(two(|a| a == 1, |b| b <= 2));
            out.extend(two(|a| a == 0, |b| b >= 1));
            out.extend(one(|a| a >= 1));
        }
        Item::Day => {
            out.extend(two(|a| a == 3, |b| b <= 1));
            out.extend(two(|a| (1..=2).contains(&a), any));
            out.extend(two(|a| a == 0, |b| b >= 1));
            out.extend(one(|a| a >= 1));
            if input.first() == Some(&' ') {
                if let Some(v) = d(1).filter(|v| *v >= 1) {
                    out.push((2, v));
                }
            }
        }
        Item::Hour => {
            out.extend(two(|a| a == 2, |b| b <= 3));
            out.extend(two(|a| a <= 1, any));
            out.extend(one(any));
        }
        Item::Minute => {
            out.extend(two(|a| a <= 5, any));
            out.extend(one(any));
        }
        Item::Second => {
            out.extend(two(|a| a == 6, |b| b <= 1));
            out.extend(two(|a| a <= 5, any));
            out.extend(one(any));
        }
        Item::Weekday | Item::MonthName => {
            let names: &[&str] = if item == Item::Weekday {
                &WEEKDAYS
            } else {
                &MONTHS
            };
            for (i, name) in names.iter().enumerate() {
                let len = name.chars().count();
                let matches = input.len() >= len
                    && input[..len]
                        .iter()
                        .zip(name.chars())
                        .all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()));
                if matches {
                    out.push((len, i as i64 + 1));
                }
            }
        }
    }
    out
}

/// The first match of the items at `pos` in the order of the regular expression; the end of it.
fn match_items(items: &[Item], input: &[char], pos: usize, fields: &mut Fields) -> Option<usize> {
    let Some((first, rest)) = items.split_first() else {
        return Some(pos);
    };
    for (len, value) in candidates(*first, &input[pos..]) {
        let saved = *fields;
        fields.set(*first, value);
        if let Some(end) = match_items(rest, input, pos + len, fields) {
            return Some(end);
        }
        *fields = saved;
    }
    None
}

/// `time.strptime(text, format)` for the formats of `parse_date`: the first match must take the
/// whole text ("unconverted data remains" otherwise), and the date must exist.
fn strptime(input: &[char], items: &[Item]) -> Option<Fields> {
    let mut fields = Fields {
        year: 1900,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    };
    let end = match_items(items, input, 0, &mut fields)?;
    if end != input.len() {
        return None;
    }
    if fields.year < 1 || fields.day > days_in_month(fields.year, fields.month) {
        return None;
    }
    Some(fields)
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the date (`calendar.timegm` without the clock).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------------------------------
// The commit object

/// `cr.get_value("i18n", "commitencoding", "UTF-8")`: a value that reads as a number or a boolean is
/// `TypeError("conf_encoding could not be coerced to str")`.
fn commit_encoding(cfg: &config::GitConfig) -> Result<String, GitError> {
    let Some(value) = cfg.get("i18n", "commitencoding") else {
        return Ok("UTF-8".to_string());
    };
    let stripped = py::text::strip(value);
    let number = python_int(value).is_some() || stripped.parse::<f64>().is_ok_and(|f| !f.is_nan());
    let boolean = matches!(
        value.to_lowercase().as_str(),
        "false" | "no" | "off" | "true" | "yes" | "on"
    );
    if number || boolean {
        return Err(GitError::Builtin(BuiltinError::TypeError(
            "conf_encoding could not be coerced to str".to_string(),
        )));
    }
    Ok(value.to_string())
}

/// The codec Python finds for an encoding name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Utf8,
    Latin1,
}

/// `codecs.lookup(name)` for the codecs ported here (`encodings.normalize_encoding`, then the
/// aliases of `utf_8` and `latin_1`). Err: `ValueError("unknown encoding: <name>")` (Python's class
/// is LookupError: a stated limit).
fn codec(name: &str) -> Result<Codec, GitError> {
    let mut normal = String::new();
    let mut punct = false;
    for c in name.to_lowercase().chars() {
        if c.is_alphanumeric() || c == '.' {
            if punct && !normal.is_empty() {
                normal.push('_');
            }
            if c.is_ascii() {
                normal.push(c);
            }
            punct = false;
        } else {
            punct = true;
        }
    }
    let normal = normal.replace('.', "_");
    match normal.as_str() {
        "utf_8" | "utf8" | "u8" | "utf" | "utf8_ucs2" | "utf8_ucs4" | "cp65001" => Ok(Codec::Utf8),
        "latin_1" | "latin1" | "latin" | "l1" | "iso8859_1" | "iso_8859_1" | "iso_8859_1_1987"
        | "iso_ir_100" | "8859" | "cp819" | "csisolatin1" | "ibm819" | "iso8859" => {
            Ok(Codec::Latin1)
        }
        _ => Err(value_error(format!("unknown encoding: {name}"))),
    }
}

/// `text.encode(encoding)`.
fn encode(text: &str, encoding: &str) -> Result<Vec<u8>, GitError> {
    Ok(match codec(encoding)? {
        Codec::Utf8 => py::text::encode_utf8(text)?,
        Codec::Latin1 => py::text::encode_latin1(text)?,
    })
}

/// What `Commit._serialize` writes.
#[derive(Debug, Clone, Copy)]
struct CommitObject<'a> {
    tree: &'a str,
    parent: Option<&'a str>,
    author: &'a Actor,
    author_time: i64,
    /// Seconds west of UTC.
    author_offset: i64,
    committer: &'a Actor,
    committer_time: i64,
    /// Seconds west of UTC.
    committer_offset: i64,
    encoding: &'a str,
    message: &'a str,
}

/// `Commit._serialize`: the commit object, byte for byte as GitPython writes it.
/// Err: `ValueError` (an identity with `<`, `>` or a line feed; an unknown encoding),
/// `UnicodeEncodeError`.
fn serialize_commit(c: &CommitObject<'_>) -> Result<Vec<u8>, GitError> {
    for actor in [c.author, c.committer] {
        for value in [&actor.name, &actor.email] {
            if !value.is_empty() && value.contains(['<', '>', '\n']) {
                return Err(value_error(format!(
                    "Commit identity {} must not contain '<', '>' or a line feed",
                    repr_str(value)
                )));
            }
        }
    }
    let mut out = format!("tree {}\n", c.tree).into_bytes();
    if let Some(parent) = c.parent {
        out.extend_from_slice(format!("parent {parent}\n").as_bytes());
    }
    for (kind, actor, time, offset) in [
        ("author", c.author, c.author_time, c.author_offset),
        (
            "committer",
            c.committer,
            c.committer_time,
            c.committer_offset,
        ),
    ] {
        let line = format!(
            "{kind} {} <{}> {time} {}\n",
            actor.name,
            actor.email,
            altz_to_utctz_str(offset)
        );
        out.extend(encode(&line, c.encoding)?);
    }
    if c.encoding != "UTF-8" {
        out.extend_from_slice(format!("encoding {}\n", c.encoding).as_bytes());
    }
    out.push(b'\n');
    out.extend(encode(c.message, c.encoding)?);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------
// Paths

/// A `ValueError` with its text.
fn value_error(text: String) -> GitError {
    GitError::Builtin(BuiltinError::ValueError(text))
}

/// The path of a text for a call to the system, made absolute from `py::env::getcwd()`.
fn sys_path(text: &str) -> PathBuf {
    py::env::absolute(&py::path::from_text(text))
}

/// `os.path.islink(path)`.
fn is_link(text: &str) -> bool {
    std::fs::symlink_metadata(sys_path(text))
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// An `OSError` of a file call, with the path as Python named it.
fn os_error(e: &std::io::Error, name: &str) -> GitError {
    GitError::Os(OsError::from_io(e, Some(&py::path::from_text(name))))
}

/// `git.util._to_relative_path(root, path)`: the path relative to `root`, with `/`, a trailing `/`
/// kept. An empty path stays empty. Err: `ValueError` when the path leaves `root`.
fn to_relative_path(root: &str, path: &str) -> Result<String, GitError> {
    if path.is_empty() {
        return Ok(String::new());
    }
    let root_abs = py::path::abspath(root);
    let path_abs = py::path::abspath(&posix::join(&root_abs, &[path]));
    let inside =
        matches!(posix::commonpath(&[&root_abs, &path_abs]), Ok(common) if common == root_abs);
    if !inside {
        return Err(value_error(format!(
            "Path {} is not in repository at {}",
            repr_str(path),
            repr_str(&root_abs)
        )));
    }
    let mut relative = posix::relpath(&path_abs, &root_abs);
    if path.ends_with('/') && relative != "." && !relative.ends_with('/') {
        relative.push('/');
    }
    Ok(relative)
}

/// `S_IXUSR` of the file's mode (`stat_mode_to_index_mode`).
#[cfg(unix)]
fn owner_may_execute(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn owner_may_execute(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Why the walk of a folder stopped.
enum WalkStop {
    /// `os.walk` raised an `OSError` (the path is no folder, or a folder could not be read).
    Os,
    /// The consumer of a path failed.
    Consumer(GitError),
}

/// `IndexFile._iter_expand_paths` for one path: each path it yields goes to `consume` at once, as
/// the generator gives it to `_store_path`. A glob pattern is not expanded (a stated limit).
fn expand_path(
    root: &str,
    path: &str,
    consume: &mut dyn FnMut(String) -> Result<(), GitError>,
) -> Result<(), GitError> {
    let rs = format!("{root}/");
    let abs_path = if posix::isabs(path) {
        path.to_string()
    } else {
        posix::join(root, &[path])
    };
    if is_link(&abs_path) {
        return consume(abs_path.replace(&rs, ""));
    }
    match walk_folder(root, &rs, &abs_path, consume) {
        Ok(()) => Ok(()),
        Err(WalkStop::Consumer(e)) => Err(e),
        Err(WalkStop::Os) => consume(abs_path.replace(&rs, "")),
    }
}

/// `os.walk(abs_path, onerror=raise)` top-down with the body of `_iter_expand_paths`: sub-folders
/// that are no valid repository path (`.git`) are not entered, links to folders are yielded and not
/// entered, every other name is yielded as `<folder relative to root>/<name>`.
fn walk_folder(
    root: &str,
    rs: &str,
    top: &str,
    consume: &mut dyn FnMut(String) -> Result<(), GitError>,
) -> Result<(), WalkStop> {
    let mut stack = vec![top.to_string()];
    while let Some(top) = stack.pop() {
        let entries = std::fs::read_dir(sys_path(&top)).map_err(|_| WalkStop::Os)?;
        let mut dirs: Vec<String> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| WalkStop::Os)?;
            // `DirEntry.is_dir()` follows links; an error means "no folder".
            let is_dir = match entry.file_type() {
                Ok(t) if t.is_symlink() => std::fs::metadata(entry.path())
                    .map(|m| m.is_dir())
                    .unwrap_or(false),
                Ok(t) => t.is_dir(),
                Err(_) => false,
            };
            let name = py::path::to_text(std::path::Path::new(&entry.file_name()));
            if is_dir {
                dirs.push(name);
            } else {
                files.push(name);
            }
        }
        let mut entered: Vec<String> = Vec::new();
        for dirname in dirs {
            let directory = posix::join(&top, &[&dirname]);
            let relative = posix::relpath(&directory, root);
            if validate_repo_path(&relative, None).is_err() {
                continue;
            }
            if is_link(&directory) {
                consume(relative).map_err(WalkStop::Consumer)?;
                continue;
            }
            entered.push(dirname);
        }
        let folder = top.replace(rs, "");
        for name in files {
            consume(posix::join(&folder, &[&name])).map_err(WalkStop::Consumer)?;
        }
        for dirname in entered.iter().rev() {
            let new_path = posix::join(&top, &[dirname]);
            if !is_link(&new_path) {
                stack.push(new_path);
            }
        }
    }
    Ok(())
}

/// The code points HFS+ ignores in a name (`_HFS_IGNORABLES`).
const HFS_IGNORABLES: [char; 16] = [
    '\u{200c}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
    '\u{202e}', '\u{206a}', '\u{206b}', '\u{206c}', '\u{206d}', '\u{206e}', '\u{206f}', '\u{feff}',
];

/// `_NTFS_DOTGITMODULES_SHORT_NAME.fullmatch(name)`: the 8.3 names NTFS may give `.gitmodules`.
fn is_ntfs_gitmodules_short_name(name: &str) -> bool {
    const FORMS: [(&str, usize); 8] = [
        ("gitmod~", 1),
        ("gi7eba~", 1),
        ("gi7eb~", 2),
        ("gi7e~", 3),
        ("gi7~", 4),
        ("gi~", 5),
        ("g~", 6),
        ("~", 7),
    ];
    FORMS.iter().any(|(prefix, count)| {
        let Some(digits) = name.strip_prefix(prefix) else {
            return false;
        };
        let bytes = digits.as_bytes();
        if bytes.len() != *count || !bytes.iter().all(u8::is_ascii_digit) {
            return false;
        }
        if *prefix == "gitmod~" {
            (b'1'..=b'4').contains(&bytes[0])
        } else {
            bytes[0] != b'0'
        }
    })
}

/// `ntpath.splitdrive(name)[0]` is not empty: `X:` at the start, or two separators (a UNC name).
fn has_nt_drive(name: &str) -> bool {
    let mut chars = name.chars();
    let first = chars.next();
    let second = chars.next();
    second == Some(':') || (matches!(first, Some('/' | '\\')) && matches!(second, Some('/' | '\\')))
}

/// `git.util._validate_repo_path(name, mode)`: a path git must not hold in a tree or the index.
pub(super) fn validate_repo_path(name: &str, mode: Option<u32>) -> Result<(), GitError> {
    if name.is_empty() || name.contains('\0') || has_nt_drive(name) || name.starts_with('/') {
        return Err(value_error(format!(
            "Invalid repository path {}",
            repr_str(name)
        )));
    }
    let is_link = mode.is_some_and(|m| m & 0o170000 == 0o120000);
    for component in name.split('/') {
        if matches!(component, "" | "." | "..") {
            return Err(value_error(format!(
                "Invalid repository path {}",
                repr_str(name)
            )));
        }
        for part in component.split('\\') {
            let ntfs_name = part
                .split(':')
                .next()
                .unwrap_or("")
                .trim_end_matches([' ', '.'])
                .to_lowercase();
            let hfs_name = part
                .chars()
                .filter(|c| !HFS_IGNORABLES.contains(c))
                .collect::<String>()
                .to_lowercase();
            if ntfs_name == ".git" || ntfs_name == "git~1" || hfs_name == ".git" {
                return Err(value_error(format!(
                    "Repository path aliases Git metadata: {}",
                    repr_str(name)
                )));
            }
            if is_link
                && (ntfs_name == ".gitmodules"
                    || hfs_name == ".gitmodules"
                    || is_ntfs_gitmodules_short_name(&ntfs_name))
            {
                return Err(value_error(format!(
                    "Symbolic link aliases the submodule configuration: {}",
                    repr_str(name)
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn value_err(text: &str) -> GitError {
        GitError::Builtin(BuiltinError::ValueError(text.to_string()))
    }

    #[test]
    fn test_commit_object_bytes() {
        let author = Actor {
            name: "Jos\u{e9}".to_string(),
            email: "j@x".to_string(),
        };
        let committer = Actor {
            name: "C".to_string(),
            email: "c@x".to_string(),
        };
        let object = |encoding: &str, author: &Actor, author_offset: i64, committer_offset: i64| {
            serialize_commit(&CommitObject {
                tree: "3c94562667e48422838cb3a462bcc95d9b86cfcb",
                parent: Some("52ad1eab4f0b76c5036bd9730b812948c3bfa61c"),
                author,
                author_time: 1_700_000_000,
                author_offset,
                committer: &committer,
                committer_time: 1_700_000_001,
                committer_offset,
                encoding,
                message: "caf\u{e9}\n",
            })
        };
        let head = "tree 3c94562667e48422838cb3a462bcc95d9b86cfcb\nparent 52ad1eab4f0b76c5036bd9730b812948c3bfa61c\n";
        // The values below are what GitPython 3.2.1's `Commit._serialize` wrote for the same fields.
        let mut utf8 = head.as_bytes().to_vec();
        utf8.extend_from_slice(
            "author Jos\u{e9} <j@x> 1700000000 +0100\ncommitter C <c@x> 1700000001 -0500\n\ncaf\u{e9}\n".as_bytes(),
        );
        assert_eq!(object("UTF-8", &author, -3600, 18000).unwrap(), utf8);

        let mut latin1 = head.as_bytes().to_vec();
        latin1.extend_from_slice(
            b"author Jos\xe9 <j@x> 1700000000 +0100\ncommitter C <c@x> 1700000001 -0500\n",
        );
        latin1.extend_from_slice(b"encoding latin-1\n\ncaf\xe9\n");
        assert_eq!(object("latin-1", &author, -3600, 18000).unwrap(), latin1);
        let iso = object("ISO-8859-1", &author, -3600, 18000).unwrap();
        assert!(iso.windows(20).any(|w| w == b"encoding ISO-8859-1\n"));

        let mut named_utf8 = head.as_bytes().to_vec();
        named_utf8.extend_from_slice(
            "author Jos\u{e9} <j@x> 1700000000 +0000\ncommitter C <c@x> 1700000001 +0130\nencoding utf8\n\ncaf\u{e9}\n"
                .as_bytes(),
        );
        assert_eq!(object("utf8", &author, 30, -5430).unwrap(), named_utf8);

        // No parent: no parent line.
        let first = serialize_commit(&CommitObject {
            tree: "3c94562667e48422838cb3a462bcc95d9b86cfcb",
            parent: None,
            author: &Actor {
                name: "Probe User".into(),
                email: "probe@example.com".into(),
            },
            author_time: 1_700_000_000,
            author_offset: 0,
            committer: &Actor {
                name: "Probe User".into(),
                email: "probe@example.com".into(),
            },
            committer_time: 1_700_000_000,
            committer_offset: 0,
            encoding: "UTF-8",
            message: "Add generated documentation\n\nGenerated by CodeWiki CLI",
        })
        .unwrap();
        assert_eq!(
            String::from_utf8(first).unwrap(),
            "tree 3c94562667e48422838cb3a462bcc95d9b86cfcb\nauthor Probe User <probe@example.com> 1700000000 +0000\n\
             committer Probe User <probe@example.com> 1700000000 +0000\n\nAdd generated documentation\n\n\
             Generated by CodeWiki CLI"
        );

        let snowman = Actor {
            name: "\u{2603}".to_string(),
            email: "j@x".to_string(),
        };
        assert_eq!(
            object("latin-1", &snowman, 0, 0).unwrap_err().to_string(),
            "'latin-1' codec can't encode character '\\u2603' in position 7: ordinal not in range(256)"
        );
        assert_eq!(
            object("koi9", &author, 0, 0).unwrap_err().to_string(),
            "unknown encoding: koi9"
        );
        let bad = Actor {
            name: "a<b".to_string(),
            email: "j@x".to_string(),
        };
        assert_eq!(
            object("UTF-8", &bad, 0, 0),
            Err(value_err(
                "Commit identity 'a<b' must not contain '<', '>' or a line feed"
            ))
        );
        let feed = Actor {
            name: "A".to_string(),
            email: "x\n@y".to_string(),
        };
        assert_eq!(
            object("UTF-8", &feed, 0, 0),
            Err(value_err(
                "Commit identity 'x\\n@y' must not contain '<', '>' or a line feed"
            ))
        );
    }

    #[test]
    fn test_parse_date_forms() {
        // Each value is what GitPython 3.2.1's `parse_date` gave for the text.
        let ok: [(&str, (i64, i64)); 16] = [
            ("1700000000 +0000", (1_700_000_000, 0)),
            ("@1700000000 -0130", (1_700_000_000, 5400)),
            ("1_700_000_000 -0000", (1_700_000_000, 0)),
            ("2023-11-15T01:00:00 -0500", (1_700_010_000, 18000)),
            ("2023.11.15 01:00:00", (1_700_010_000, 0)),
            ("11/15/2023 01:00:00", (1_700_010_000, 0)),
            ("15.11.2023 01:00:00", (1_700_010_000, 0)),
            ("15.11.2023T01:00:00 +0000", (1_700_010_000, 0)),
            ("Wed, 15 Nov 2023 01:00:00 +0200", (1_700_010_000, -7200)),
            ("Wed, 15 Nov 2023 01:00:00", (1_700_010_000, 0)),
            ("Wed,  5 nov 2023 01:00:00", (1_699_146_000, 0)),
            ("2023-11-15T01:00:00", (1_700_010_000, 0)),
            ("2023-11-15T01:00:00+0100", (1_700_010_000, -3600)),
            ("2024-02-29 01:00:00", (1_709_168_400, 0)),
            ("2023-1-5 1:2:3", (1_672_880_523, 0)),
            ("2023-11-15 01:00:60", (1_700_010_060, 0)),
        ];
        for (text, expected) in ok {
            assert_eq!(parse_date(text), Ok(expected), "{text}");
        }
        let failing: [(&str, &str); 10] = [
            ("bad", "bad"),
            ("1700000000", "1700000000"),
            ("  1700000000 +0000", "  1700000000"),
            ("1700000000 +01000", "1700000000 +01000"),
            (
                "Wed, 15 Nov 2023 01:00:00 +0200x",
                "Wed, 15 Nov 2023 01:00:00 +0200x",
            ),
            ("2023-02-29 01:00:00", "2023-02-29 01:00:00"),
            ("2023-11-15 01:00:001", "2023-11-15 01:00:001"),
            ("2023-11-15", "2023-11-15"),
            ("0000-01-01 00:00:00", "0000-01-01 00:00:00"),
            ("abc", "abc"),
        ];
        for (text, shown) in failing {
            assert_eq!(
                parse_date(text),
                Err(value_err(&format!(
                    "Unsupported date format or type: {shown}, type=<class 'str'>"
                ))),
                "{text}"
            );
        }
        assert_eq!(altz_to_utctz_str(-3600), "+0100");
        assert_eq!(altz_to_utctz_str(18000), "-0500");
        assert_eq!(altz_to_utctz_str(59), "+0000");
        assert_eq!(altz_to_utctz_str(60), "-0001");
        assert_eq!(altz_to_utctz_str(-5400), "+0130");
    }

    #[test]
    fn test_to_relative_path_rules() {
        // Each value is what GitPython 3.2.1's `_to_relative_path('/r', ..)` gave.
        let ok: [(&str, &str); 11] = [
            ("docs", "docs"),
            ("/r/docs/", "docs/"),
            ("/r", "."),
            ("/r/", "."),
            ("", ""),
            ("a/../b", "b"),
            ("./", "."),
            ("docs//x/", "docs/x/"),
            ("/r/../r/a", "a"),
            ("a/../../r/b", "b"),
            ("docs/overview.md", "docs/overview.md"),
        ];
        for (path, expected) in ok {
            assert_eq!(
                to_relative_path("/r", path),
                Ok(expected.to_string()),
                "{path}"
            );
        }
        for path in ["../x", "/other", "/rx/a"] {
            assert_eq!(
                to_relative_path("/r", path),
                Err(value_err(&format!(
                    "Path '{path}' is not in repository at '/r'"
                ))),
                "{path}"
            );
        }

        // `_validate_repo_path`, with and without a link mode.
        let link = Some(0o120000);
        for name in ["ok/name", ".gitmodules", "gi7eb~12", "docs/.hidden"] {
            assert_eq!(validate_repo_path(name, None), Ok(()), "{name}");
        }
        for name in [
            "C:x", "\\\\srv", "a//b", "a/./b", "x:y/z", "", "/abs", "a/..", "a\0b",
        ] {
            assert_eq!(
                validate_repo_path(name, None),
                Err(value_err(&format!(
                    "Invalid repository path {}",
                    repr_str(name)
                ))),
                "{name}"
            );
        }
        for name in [
            "a/.git/b",
            "A/.GIT",
            "x/git~1",
            ".Git .. ",
            "a/.g\u{200c}it",
            "a\\.git",
            ".git:stream",
        ] {
            assert_eq!(
                validate_repo_path(name, link),
                Err(value_err(&format!(
                    "Repository path aliases Git metadata: {}",
                    repr_str(name)
                ))),
                "{name}"
            );
        }
        for name in [
            ".gitmodules",
            "gi7eb~12",
            "x/GITMOD~4",
            "~1234567",
            ".gitmodules. ",
        ] {
            assert_eq!(
                validate_repo_path(name, link),
                Err(value_err(&format!(
                    "Symbolic link aliases the submodule configuration: {}",
                    repr_str(name)
                ))),
                "{name}"
            );
        }
        for name in ["gitmod~5", "gi7eb~02", "~123456"] {
            assert_eq!(validate_repo_path(name, link), Ok(()), "{name}");
        }
    }

    /// `git <args>` in `dir`, for a fixture (never the call under test).
    fn sh(dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        command.arg("-C").arg(dir).args(args);
        py::env::apply_to(&mut command);
        let output = command.output().expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write(path: &Path, text: &str) {
        py::fs::makedirs(path.parent().expect("a parent"), true).expect("folder");
        py::fs::write_bytes(path, text.as_bytes()).expect("write");
    }

    /// The settings of the probes: a private HOME with the identity, fixed dates, no GIT_* variable
    /// of the caller. `None` when there is no git program (the Python tests skip the same way).
    fn fixture(prefix: &str) -> Option<(py::env::EnvGuard, PathBuf)> {
        py::fs::which("git")?;
        let env = py::env::isolate();
        let tmp = py::fs::mkdtemp(prefix).expect("temp folder");
        let tmp = PathBuf::from(py::path::realpath(&py::path::to_text(&tmp)));
        let home = tmp.join("home");
        py::fs::makedirs(&home, true).expect("home");
        for (name, _) in py::env::vars() {
            if name.starts_with("GIT_") {
                py::env::remove(&name);
            }
        }
        let gitconfig = home.join(".gitconfig");
        write(
            &gitconfig,
            "[user]\n\tname = Probe User\n\temail = probe@example.com\n[init]\n\tdefaultBranch = main\n",
        );
        py::env::set("HOME", &py::path::to_text(&home));
        py::env::set("XDG_CONFIG_HOME", &py::path::to_text(&home.join(".config")));
        py::env::set("GIT_CONFIG_NOSYSTEM", "1");
        py::env::set("GIT_CONFIG_GLOBAL", &py::path::to_text(&gitconfig));
        py::env::set("GIT_AUTHOR_DATE", "1700000000 +0000");
        py::env::set("GIT_COMMITTER_DATE", "1700000000 +0000");
        py::env::set("TZ", "UTC");
        Some((env, tmp))
    }

    fn new_repo(tmp: &Path, name: &str) -> PathBuf {
        let dir = tmp.join(name);
        py::fs::makedirs(&dir, true).expect("repo folder");
        sh(&dir, &["init", "-q", "-b", "main"]);
        dir
    }

    /// `sorted([oct(e.mode), e.path] for e in added)` of the probe.
    fn sorted_entries(entries: &[IndexEntry]) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = entries
            .iter()
            .map(|e| (format!("0o{:o}", e.mode), e.path.clone()))
            .collect();
        out.sort();
        out
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn test_add_and_commit_give_gitpythons_ids() {
        let Some((_env, tmp)) = fixture("gp-index-") else {
            return;
        };
        // "first commit of a repository" of p06.
        let fresh_dir = new_repo(&tmp, "fresh");
        write(&fresh_dir.join("docs/overview.md"), "# Overview\n");
        let fresh = Repo::open(&fresh_dir, false).expect("open");
        let docs_text = py::path::to_text(&fresh_dir.join("docs"));
        let added = fresh.index().add(&[&docs_text]).expect("add");
        assert_eq!(
            added,
            vec![IndexEntry {
                mode: 0o100644,
                path: "docs/overview.md".to_string()
            }]
        );
        let commit = fresh
            .index()
            .commit("Add generated documentation\n\nGenerated by CodeWiki CLI")
            .expect("commit");
        assert_eq!(commit.hexsha(), "52ad1eab4f0b76c5036bd9730b812948c3bfa61c");
        assert_eq!(
            sh(&fresh_dir, &["rev-parse", "HEAD^{tree}"]),
            "3c94562667e48422838cb3a462bcc95d9b86cfcb"
        );
        assert_eq!(sh(&fresh_dir, &["rev-parse", "HEAD"]), commit.hexsha());
        assert_eq!(
            sh(&fresh_dir, &["symbolic-ref", "-q", "HEAD"]),
            "refs/heads/main"
        );
        assert_eq!(
            sh(
                &fresh_dir,
                &["status", "--porcelain", "--untracked-files=all"]
            ),
            ""
        );
        assert!(!fresh_dir.join(".git/COMMIT_EDITMSG").exists());

        // "add the docs folder (absolute path) and commit" of p06.
        let repo_dir = new_repo(&tmp, "repo");
        write(&repo_dir.join("README.md"), "# project\n");
        write(&repo_dir.join("src/a.py"), "x = 1\n");
        write(&repo_dir.join(".gitignore"), "*.tmp\ndocs/cache/\n");
        sh(&repo_dir, &["add", "-A"]);
        sh(&repo_dir, &["commit", "-q", "-m", "one"]);
        assert_eq!(
            sh(&repo_dir, &["rev-parse", "HEAD"]),
            "dc84ccb45368d8aba33d81d59f41b477f349a35d"
        );
        let docs = repo_dir.join("docs");
        write(&docs.join("overview.md"), "# Overview\n");
        write(&docs.join("module_tree.json"), "{}\n");
        write(&docs.join("modules/core.md"), "# Core\n");
        write(&docs.join("modules/deep/leaf.md"), "# Leaf\n");
        write(&docs.join(".hidden"), "dot file\n");
        write(&docs.join("run.sh"), "#!/bin/sh\n");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(docs.join("run.sh"), std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        std::os::unix::fs::symlink("overview.md", docs.join("index.md")).expect("symlink");
        py::fs::makedirs(&docs.join("empty"), true).expect("empty folder");
        write(&docs.join("scratch.tmp"), "ignored by *.tmp\n");
        write(&docs.join("cache/c.bin"), "ignored by docs/cache/\n");
        write(&repo_dir.join("src/staged.py"), "s = 1\n");
        sh(&repo_dir, &["add", "src/staged.py"]);
        // The new text has another length than the committed one. Git compares file times by the
        // second: an index written by this code a second later would hide a change of the same length
        // from `git status` (GitPython's index does the same), and the test would fail now and then.
        write(&repo_dir.join("src/a.py"), "x = 22\n");
        write(&repo_dir.join("notes.txt"), "untracked\n");

        let repo = Repo::open(&repo_dir, true).expect("open");
        let docs_text = py::path::to_text(&docs);
        let message = "Add generated documentation\n\nGenerated by CodeWiki CLI";
        let all_docs = pairs(&[
            ("0o100644", "docs/.hidden"),
            ("0o100644", "docs/cache/c.bin"),
            ("0o100644", "docs/module_tree.json"),
            ("0o100644", "docs/modules/core.md"),
            ("0o100644", "docs/modules/deep/leaf.md"),
            ("0o100644", "docs/overview.md"),
            ("0o100644", "docs/scratch.tmp"),
            ("0o100755", "docs/run.sh"),
            ("0o120000", "docs/index.md"),
        ]);
        let added = repo.index().add(&[&docs_text]).expect("add");
        assert_eq!(sorted_entries(&added), all_docs);
        let commit = repo.index().commit(message).expect("commit");
        assert_eq!(commit.hexsha(), "21af19091fb13c6dcfe763ab9e12683c9fc599b1");
        assert_eq!(
            sh(&repo_dir, &["rev-parse", "HEAD^{tree}"]),
            "bbc1403a5b22e7d32cba72aa22c5cca5cbac8d94"
        );
        assert_eq!(
            sh(
                &repo_dir,
                &["status", "--porcelain", "--untracked-files=all"]
            ),
            // `sh` strips the output: the first line is ` M src/a.py`.
            "M src/a.py\n?? notes.txt"
        );

        // "commit again with nothing new": a commit is still made.
        let added = repo.index().add(&[&docs_text]).expect("add");
        assert_eq!(sorted_entries(&added), all_docs);
        assert_eq!(
            repo.index().commit(message).expect("commit").hexsha(),
            "5a04b7bbbd0be41819155b5f37574fd4a489b3e3"
        );

        // "relative path 'docs' after an edit and a deletion": the deleted file stays in the index.
        write(&docs.join("overview.md"), "# Overview\n\nsecond version\n");
        std::fs::remove_file(docs.join("module_tree.json")).expect("remove");
        let added = repo.index().add(&["docs"]).expect("add");
        assert_eq!(added.len(), 8);
        assert_eq!(
            repo.index().commit("Update docs").expect("commit").hexsha(),
            "815659b69e70719be7136969babec27c2f02a868"
        );

        // "a single file, other message".
        write(&docs.join("single.md"), "# Single\n");
        let single = py::path::to_text(&docs.join("single.md"));
        assert_eq!(
            repo.index().add(&[&single]).expect("add"),
            vec![IndexEntry {
                mode: 0o100644,
                path: "docs/single.md".to_string()
            }]
        );
        assert_eq!(
            repo.index()
                .commit("docs: caf\u{e9} \u{2713}\n")
                .expect("commit")
                .hexsha(),
            "1e329573f5c4bc8bb50f4fddf963ef2e57bbda28"
        );

        // Paths that cannot be added.
        let missing = py::path::to_text(&repo_dir.join("no_such_dir"));
        let err = repo.index().add(&[&missing]).unwrap_err();
        assert_eq!(err.class_name(), "FileNotFoundError");
        assert_eq!(
            err.to_string(),
            "[Errno 2] No such file or directory: 'no_such_dir'"
        );
        let outside = tmp.join("outside");
        write(&outside.join("x.md"), "# x\n");
        let outside_text = py::path::to_text(&outside);
        assert_eq!(
            repo.index().add(&[&outside_text]),
            Err(value_err(&format!(
                "Path '{outside_text}' is not in repository at '{}'",
                py::path::to_text(&repo_dir)
            )))
        );
        py::fs::makedirs(&repo_dir.join("hollow"), true).expect("hollow");
        assert_eq!(
            repo.index()
                .add(&[&py::path::to_text(&repo_dir.join("hollow"))]),
            Ok(Vec::new())
        );

        // "a folder that holds its own .git": its .git is skipped.
        let nested = repo_dir.join("docs2");
        write(&nested.join("page.md"), "# page\n");
        sh(&nested, &["init", "-q", "-b", "main"]);
        let added = repo
            .index()
            .add(&[&py::path::to_text(&nested)])
            .expect("add");
        assert_eq!(
            added,
            vec![IndexEntry {
                mode: 0o100644,
                path: "docs2/page.md".to_string()
            }]
        );
        assert_eq!(
            repo.index().commit("nested").expect("commit").hexsha(),
            "6ac46ad820fc94016a68d79e72d9516150a8f358"
        );

        // The diff of the index: the working tree against it, and the staged changes reversed.
        let diff = repo.index().diff(None).expect("diff");
        assert_eq!(
            diff,
            vec![
                Diff {
                    change_type: 'D',
                    a_path: "docs/module_tree.json".into(),
                    b_path: "docs/module_tree.json".into()
                },
                Diff {
                    change_type: 'M',
                    a_path: "src/a.py".into(),
                    b_path: "src/a.py".into()
                },
            ]
        );
        write(&repo_dir.join("new.md"), "new\n");
        sh(&repo_dir, &["add", "new.md"]);
        let staged = repo.index().diff(Some("HEAD")).expect("diff");
        assert_eq!(
            staged,
            vec![Diff {
                change_type: 'D',
                a_path: "new.md".into(),
                b_path: "new.md".into()
            }]
        );
        assert_eq!(
            strings(&["new.md"]),
            staged.iter().map(|d| d.a_path.clone()).collect::<Vec<_>>()
        );
        let _ = py::fs::rmtree(&tmp, true);
    }

    #[cfg(unix)]
    #[test]
    fn test_failing_pre_commit_hook_stops_the_commit() {
        let Some((_env, tmp)) = fixture("gp-hooks-") else {
            return;
        };
        let repo_dir = new_repo(&tmp, "repo");
        write(&repo_dir.join("README.md"), "# project\n");
        let repo = Repo::open(&repo_dir, false).expect("open");
        repo.index().add(&["README.md"]).expect("add");
        let first = repo.index().commit("one").expect("commit");

        let hooks = repo_dir.join(".git/hooks");
        let make_hook = |name: &str, body: &str| {
            use std::os::unix::fs::PermissionsExt;
            write(&hooks.join(name), body);
            std::fs::set_permissions(hooks.join(name), std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        };

        // A commit-msg hook may rewrite the message.
        make_hook(
            "commit-msg",
            "#!/bin/sh\necho 'added by the hook' >> \"$1\"\n",
        );
        let second = repo.index().commit("with hook").expect("commit");
        let raw = sh(&repo_dir, &["cat-file", "commit", second.hexsha()]);
        assert!(raw.ends_with("\n\nwith hookadded by the hook"), "{raw}");
        assert!(raw.contains(&format!("parent {}\n", first.hexsha())));
        assert!(!repo_dir.join(".git/COMMIT_EDITMSG").exists());
        std::fs::remove_file(hooks.join("commit-msg")).expect("remove");

        // A failing pre-commit hook: HookExecutionError, HEAD does not move.
        make_hook(
            "pre-commit",
            "#!/bin/sh\necho 'refused by pre-commit' >&2\nexit 3\n",
        );
        let err = repo.index().commit("never made").unwrap_err();
        let hook = py::path::to_text(&hooks.join("pre-commit"));
        assert_eq!(err.class_name(), "HookExecutionError");
        assert_eq!(
            err.to_string(),
            format!("Hook('{hook}') failed due to: exit code(3)\n  cmdline: {hook}\n  stderr: 'refused by pre-commit\n'")
        );
        assert_eq!(sh(&repo_dir, &["rev-parse", "HEAD"]), second.hexsha());

        // A hook without an execute bit is skipped.
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                hooks.join("pre-commit"),
                std::fs::Permissions::from_mode(0o644),
            )
            .expect("chmod");
        }
        let third = repo.index().commit("made").expect("commit");
        assert_eq!(sh(&repo_dir, &["rev-parse", "HEAD"]), third.hexsha());

        // A detached HEAD moves and stays detached.
        sh(&repo_dir, &["checkout", "-q", "--detach", "HEAD"]);
        let fourth = repo.index().commit("on a detached HEAD").expect("commit");
        assert_eq!(sh(&repo_dir, &["rev-parse", "HEAD"]), fourth.hexsha());
        assert_eq!(sh(&repo_dir, &["rev-parse", "main"]), third.hexsha());
        let _ = py::fs::rmtree(&tmp, true);
    }
}
