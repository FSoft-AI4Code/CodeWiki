//! Facade for the Python library GitPython 3.2.1 (`import git`), for the part CodeWiki uses.
//!
//! It reads a few files of `.git` itself (`store`, `config`) and runs the `git` program for the rest
//! (`program`, `index`), as GitPython does. The split is behaviour a user sees: when git refuses the
//! repository or is missing, the calls that only read files still answer.

mod cache;
mod config;
mod index;
mod program;
mod refs;
mod store;

pub use index::{IndexEntry, IndexFile};

use std::path::{Path, PathBuf};

use crate::py::configparser::ConfigParserError;
use crate::py::exceptions::{BuiltinError, OsError, PyException};
use crate::py::fmt::repr_str;

/// Every error of this module. `Display` is Python's `str(e)`, word for word.
#[derive(Debug, Clone, PartialEq)]
pub enum GitError {
    /// `git.InvalidGitRepositoryError(path)`.
    InvalidGitRepository(String),
    /// `git.NoSuchPathError(path)`.
    NoSuchPath(String),
    /// `git.exc.GitCommandError`.
    Command {
        argv: Vec<String>,
        status: i32,
        stderr: String,
        stdout: String,
    },
    /// `git.exc.GitCommandNotFound`.
    CommandNotFound { argv: Vec<String>, cause: String },
    /// `git.exc.HookExecutionError`.
    Hook {
        path: String,
        cause: String,
        stderr: String,
        stdout: String,
    },
    /// `gitdb.exc.BadName(name)`.
    BadName(String),
    /// `git.exc.UnmergedEntriesError(entry)`: the text of the entry (`<mode> <id> <stage>\t<path>`).
    UnmergedEntries(String),
    /// The `TypeError` of `repo.active_branch` on a detached HEAD.
    DetachedHead(String),
    /// The `ValueError` of `repo.remote(name)`.
    NoSuchRemote(String),
    /// A `configparser` error of a git config file.
    Config(crate::py::configparser::ConfigParserError),
    /// Every other built-in exception GitPython raises here.
    Builtin(crate::py::exceptions::BuiltinError),
    /// `OSError` and its subclasses.
    Os(crate::py::exceptions::OsError),
}

impl GitError {
    /// `isinstance(e, ValueError)`: `NoSuchRemote`, and `Builtin` of `ValueError`, `UnicodeDecodeError`
    /// or `UnicodeEncodeError`.
    pub fn is_value_error(&self) -> bool {
        match self {
            GitError::NoSuchRemote(_) => true,
            GitError::Builtin(e) => matches!(
                e,
                BuiltinError::ValueError(_)
                    | BuiltinError::UnicodeDecodeError(_)
                    | BuiltinError::UnicodeEncodeError(_)
            ),
            _ => false,
        }
    }
    /// `isinstance(e, TypeError)`: `DetachedHead` and `Builtin(TypeError)`.
    pub fn is_type_error(&self) -> bool {
        matches!(
            self,
            GitError::DetachedHead(_) | GitError::Builtin(BuiltinError::TypeError(_))
        )
    }
    /// `isinstance(e, OSError)`: `Os` and `NoSuchPath`.
    pub fn is_os_error(&self) -> bool {
        matches!(self, GitError::Os(_) | GitError::NoSuchPath(_))
    }
}

/// `CommandError.__str__`: `<msg % (cmd, cause)>\n  cmdline: <cmdline><stdout><stderr>`, where `msg` is
/// `Cmd('%s') failed%s`, `Cmd('%s') not found%s` or `Hook('%s') failed%s`, and a cause that is empty
/// (a status of 0) is `!`.
fn write_command_error(
    f: &mut std::fmt::Formatter<'_>,
    kind: &str,
    verb: &str,
    argv: &[&str],
    cause: &str,
    stdout: &str,
    stderr: &str,
) -> std::fmt::Result {
    let cmd = argv.first().copied().unwrap_or("");
    write!(f, "{kind}('{cmd}') {verb}")?;
    if cause.is_empty() {
        f.write_str("!")?;
    } else {
        write!(f, " due to: {cause}")?;
    }
    write!(f, "\n  cmdline: {}", argv.join(" "))?;
    if !stdout.is_empty() {
        write!(f, "\n  stdout: '{stdout}'")?;
    }
    if !stderr.is_empty() {
        write!(f, "\n  stderr: '{stderr}'")?;
    }
    Ok(())
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitError::InvalidGitRepository(path) | GitError::NoSuchPath(path) => f.write_str(path),
            GitError::Command { argv, status, stderr, stdout } => {
                let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                let cause = if *status == 0 { String::new() } else { format!("exit code({status})") };
                write_command_error(f, "Cmd", "failed", &argv, &cause, stdout, stderr)
            }
            GitError::CommandNotFound { argv, cause } => {
                let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                write_command_error(f, "Cmd", "not found", &argv, cause, "", "")
            }
            GitError::Hook { path, cause, stderr, stdout } => {
                // GitPython passes the hook path as a str, which CommandError splits at blanks.
                let argv = crate::py::text::split_whitespace(path);
                write_command_error(f, "Hook", "failed", &argv, cause, stdout, stderr)
            }
            GitError::BadName(name) => write!(f, "Ref '{name}' did not resolve to an object"),
            GitError::UnmergedEntries(entry) => f.write_str(entry),
            GitError::DetachedHead(id) => write!(
                f,
                "HEAD is a detached symbolic reference as it points to {}. Use .commit or .object to access \
                 the target directly.",
                repr_str(id)
            ),
            GitError::NoSuchRemote(name) => write!(f, "Remote named '{name}' didn't exist"),
            GitError::Config(e) => write!(f, "{e}"),
            GitError::Builtin(e) => write!(f, "{e}"),
            GitError::Os(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GitError {}

impl PyException for GitError {
    fn class_name(&self) -> &str {
        match self {
            GitError::InvalidGitRepository(_) => "InvalidGitRepositoryError",
            GitError::NoSuchPath(_) => "NoSuchPathError",
            GitError::Command { .. } => "GitCommandError",
            GitError::CommandNotFound { .. } => "GitCommandNotFound",
            GitError::Hook { .. } => "HookExecutionError",
            GitError::BadName(_) => "BadName",
            GitError::UnmergedEntries(_) => "UnmergedEntriesError",
            GitError::DetachedHead(_) => "TypeError",
            GitError::NoSuchRemote(_) => "ValueError",
            GitError::Config(e) => e.class_name(),
            GitError::Builtin(e) => e.class_name(),
            GitError::Os(e) => e.class_name(),
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

impl From<BuiltinError> for GitError {
    fn from(e: BuiltinError) -> Self {
        GitError::Builtin(e)
    }
}

impl From<OsError> for GitError {
    fn from(e: OsError) -> Self {
        GitError::Os(e)
    }
}

impl From<ConfigParserError> for GitError {
    fn from(e: ConfigParserError) -> Self {
        GitError::Config(e)
    }
}

/// `git.Repo`: an open repository. Plain data (paths).
#[derive(Debug, Clone)]
pub struct Repo {
    git_dir: PathBuf,
    common_dir: PathBuf,
    working_tree_dir: Option<PathBuf>,
    working_dir: PathBuf,
    bare: bool,
    /// What `Repo.__init__` adds to the environment of every git process.
    child_env: Vec<(String, String)>,
    /// The `git cat-file` processes `repo.git` keeps open (started on first use, shared by clones).
    helpers: std::sync::Arc<std::sync::Mutex<program::Helpers>>,
}

impl Repo {
    /// `git.Repo(path)` (`search_parent_directories` false) and
    /// `git.Repo(path, search_parent_directories=True)`: the check of the git program first (`import
    /// git`), then the search of the repository, which reads files only.
    pub fn open(path: &Path, search_parent_directories: bool) -> Result<Repo, GitError> {
        program::ensure_git()?;
        store::discover(path, search_parent_directories)
    }
    /// `repo.working_tree_dir`: `None` for a bare repository.
    pub fn working_tree_dir(&self) -> Option<&Path> {
        self.working_tree_dir.as_deref()
    }
    /// `repo.working_dir`: the working tree folder, or the git folder when bare.
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }
    /// `repo.git_dir`.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }
    /// `repo.common_dir`.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }
    /// `repo.bare`.
    pub fn bare(&self) -> bool {
        self.bare
    }
    /// `repo.head.commit`: the id from the files, then the object check of the git program.
    pub fn head_commit(&self) -> Result<Commit<'_>, GitError> {
        let id = store::dereference(self, "HEAD")?;
        let hexsha = program::commit_of_ref(self, &id)?;
        Ok(Commit { repo: self, hexsha })
    }
    /// `repo.active_branch`: the branch HEAD names. Files only.
    pub fn active_branch(&self) -> Result<Head<'_>, GitError> {
        let path = store::head_reference(self)?;
        Ok(Head { repo: self, path })
    }
    /// `repo.branches`: every ref under `refs/heads`, sorted. Files only.
    pub fn branches(&self) -> Result<Vec<Head<'_>>, GitError> {
        Ok(store::head_paths(self)?
            .into_iter()
            .map(|path| Head { repo: self, path })
            .collect())
    }
    /// `repo.create_head(name)`: a new branch at the commit of HEAD; the ref file is written here.
    pub fn create_head(&self, name: &str) -> Result<Head<'_>, GitError> {
        // `Head._create`: the name and its path are checked before HEAD is resolved.
        store::check_head_name(self, name)?;
        let id = program::rev_parse_commit(self, "HEAD")?;
        let path = store::create_head_ref(self, name, &id)?;
        Ok(Head { repo: self, path })
    }
    /// `repo.is_dirty(untracked_files=..)`.
    pub fn is_dirty(&self, untracked_files: bool) -> Result<bool, GitError> {
        program::is_dirty(self, untracked_files)
    }
    /// `repo.untracked_files`.
    pub fn untracked_files(&self) -> Result<Vec<String>, GitError> {
        program::untracked_files(self)
    }
    /// `repo.index`: a handle for the default index. Reads nothing.
    pub fn index(&self) -> IndexFile<'_> {
        IndexFile::new(self)
    }
    /// `repo.commit(rev)`: the commit a revision names.
    pub fn commit(&self, rev: &str) -> Result<Commit<'_>, GitError> {
        let hexsha = program::rev_parse_commit(self, rev)?;
        Ok(Commit { repo: self, hexsha })
    }
    /// `repo.remotes` (`Remote.iter_items`): the `[remote "<name>"]` sections of the repository's own
    /// config file, in file order. Files only.
    pub fn remotes(&self) -> Result<Remotes, GitError> {
        let cfg = config::repository_config(self)?;
        let mut items = Vec::new();
        for section in cfg.sections() {
            if !section.to_lowercase().starts_with("remote ") {
                continue;
            }
            let (Some(lbound), Some(rbound)) = (section.find('"'), section.rfind('"')) else {
                return Err(BuiltinError::ValueError(format!(
                    "Remote-Section has invalid format: {}",
                    repr_str(&section)
                ))
                .into());
            };
            // `section[lbound + 1 : rbound]`: empty when there is one quote only.
            let name = if lbound < rbound {
                section[lbound + 1..rbound].to_string()
            } else {
                String::new()
            };
            let url = cfg.get(&remote_section(&name), "url").map(str::to_string);
            items.push(Remote { name, url });
        }
        Ok(Remotes { items })
    }
    /// `repo.remote(name)`: the remote when the config has its section. Files only.
    pub fn remote(&self, name: &str) -> Result<Remote, GitError> {
        let cfg = config::repository_config(self)?;
        let section = remote_section(name);
        if !cfg.has_section(&section) {
            return Err(GitError::NoSuchRemote(name.to_string()));
        }
        let url = cfg.get(&section, "url").map(str::to_string);
        Ok(Remote {
            name: name.to_string(),
            url,
        })
    }
}

/// `Remote._config_section_name`.
fn remote_section(name: &str) -> String {
    format!("remote \"{name}\"")
}

/// `git.Head`: a branch of a repository.
#[derive(Debug, Clone)]
pub struct Head<'r> {
    repo: &'r Repo,
    path: String,
}

impl<'r> Head<'r> {
    /// `head.name`: the path without its first two parts, slashes kept.
    pub fn name(&self) -> &str {
        store::short_name_of(&self.path)
    }
    /// `head.path`: `refs/heads/<name>`.
    pub fn path(&self) -> &str {
        &self.path
    }
    /// `head.commit`: the id from the files, then the object check of the git program.
    pub fn commit(&self) -> Result<Commit<'r>, GitError> {
        let id = store::dereference(self.repo, &self.path)?;
        let hexsha = program::commit_of_ref(self.repo, &id)?;
        Ok(Commit {
            repo: self.repo,
            hexsha,
        })
    }
    /// `head.checkout()`: `git checkout <name>` in the working folder.
    pub fn checkout(&self) -> Result<(), GitError> {
        program::run(
            self.repo,
            &["checkout", self.name()],
            None,
            &[],
            program::Mode::Execute,
        )?;
        Ok(())
    }
}

/// `git.Commit`: a commit of a repository.
#[derive(Debug, Clone)]
pub struct Commit<'r> {
    repo: &'r Repo,
    hexsha: String,
}

impl<'r> Commit<'r> {
    /// `commit.hexsha`: 40 lower-case hex digits.
    pub fn hexsha(&self) -> &str {
        &self.hexsha
    }
    /// `commit.diff(other)`: `git diff-tree <id> <other> ..` read as GitPython reads it.
    pub fn diff(&self, other: &str) -> Result<Vec<Diff>, GitError> {
        program::diff(
            self.repo,
            &[
                "diff-tree",
                &self.hexsha,
                other,
                "-r",
                "--abbrev=40",
                "--full-index",
                "-M",
                "--raw",
                "-z",
                "--no-color",
            ],
        )
    }
}

/// `git.Diff`, the three attributes the source reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// `diff.change_type`.
    pub change_type: char,
    /// `diff.a_path`.
    pub a_path: String,
    /// `diff.b_path`.
    pub b_path: String,
}

/// `repo.remotes`: the list of remotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remotes {
    items: Vec<Remote>,
}

impl Remotes {
    /// `bool(repo.remotes)` is `!is_empty()`.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn iter(&self) -> std::slice::Iter<'_, Remote> {
        self.items.iter()
    }
    /// `[r.name for r in repo.remotes]`.
    pub fn names(&self) -> Vec<String> {
        self.items.iter().map(|r| r.name.clone()).collect()
    }
    /// `repo.remotes.<name>` (`IterableList.__getattr__`): the first remote of that name.
    pub fn get(&self, name: &str) -> Result<&Remote, GitError> {
        self.items.iter().find(|r| r.name == name).ok_or_else(|| {
            BuiltinError::AttributeError(format!("No item found with id {name}")).into()
        })
    }
}

/// `git.Remote`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    name: String,
    url: Option<String>,
}

impl Remote {
    pub fn name(&self) -> &str {
        &self.name
    }
    /// `remote.url`: the last `url` value of the section, as written.
    pub fn url(&self) -> Result<&str, GitError> {
        self.url.as_deref().ok_or_else(|| {
            BuiltinError::AttributeError("'Remote' object has no attribute 'url'".to_string())
                .into()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::{downcast, AnyError, OsErrorClass};

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_git_command_error_text_is_gitpythons() {
        // p05: "checkout while the index is locked" (Execute mode: one trailing line feed cut).
        let stderr = "fatal: Unable to create '<TMP>/repo/.git/index.lock': File exists.\n\nAnother git process \
                      seems to be running in this repository, e.g.\nan editor opened by 'git commit'. Please make \
                      sure all processes\nare terminated then try again. If it still fails, a git process\nmay \
                      have crashed in this repository earlier:\nremove the file manually to continue.";
        let e = GitError::Command {
            argv: strings(&["git", "checkout", "docs/codewiki-20240101-120002"]),
            status: 128,
            stderr: stderr.to_string(),
            stdout: String::new(),
        };
        assert_eq!(
            format!("Failed to create branch: {e}"),
            format!(
                "Failed to create branch: Cmd('git') failed due to: exit code(128)\n  cmdline: git checkout \
                 docs/codewiki-20240101-120002\n  stderr: '{stderr}'"
            )
        );

        let e = GitError::Command {
            argv: strings(&["/usr/bin/git", "diff", "--raw"]),
            status: 1,
            stderr: "err\n".to_string(),
            stdout: "out".to_string(),
        };
        assert_eq!(
            e.to_string(),
            "Cmd('/usr/bin/git') failed due to: exit code(1)\n  cmdline: /usr/bin/git diff --raw\n  stdout: \
             'out'\n  stderr: 'err\n'"
        );

        // A status of 0 is no cause: `failed!`.
        let e = GitError::Command {
            argv: strings(&["git"]),
            status: 0,
            stderr: String::new(),
            stdout: String::new(),
        };
        assert_eq!(e.to_string(), "Cmd('git') failed!\n  cmdline: git");
        // A process killed by a signal has a negative status.
        let e = GitError::Command {
            argv: strings(&["git", "x"]),
            status: -9,
            stderr: String::new(),
            stdout: String::new(),
        };
        assert_eq!(
            e.to_string(),
            "Cmd('git') failed due to: exit code(-9)\n  cmdline: git x"
        );

        let e = GitError::CommandNotFound {
            argv: strings(&["git", "cat-file", "--batch-check"]),
            cause: "FileNotFoundError('[Errno 2] No such file or directory: 'git'')".to_string(),
        };
        assert_eq!(
            e.to_string(),
            "Cmd('git') not found due to: FileNotFoundError('[Errno 2] No such file or directory: 'git'')\n  \
             cmdline: git cat-file --batch-check"
        );
    }

    #[test]
    fn test_hook_error_text_splits_the_path_at_blanks() {
        let e = GitError::Hook {
            path: "/work/my repo/.git/hooks/pre-commit".to_string(),
            cause: "exit code(3)".to_string(),
            stderr: "no way\n".to_string(),
            stdout: "checking\n".to_string(),
        };
        assert_eq!(
            e.to_string(),
            "Hook('/work/my') failed due to: exit code(3)\n  cmdline: /work/my repo/.git/hooks/pre-commit\n  \
             stdout: 'checking\n'\n  stderr: 'no way\n'"
        );
        let e = GitError::Hook {
            path: "/r/.git/hooks/commit-msg".to_string(),
            cause: "PermissionError('[Errno 13] Permission denied: '/r/.git/hooks/commit-msg'')"
                .to_string(),
            stderr: String::new(),
            stdout: String::new(),
        };
        assert_eq!(
            e.to_string(),
            "Hook('/r/.git/hooks/commit-msg') failed due to: PermissionError('[Errno 13] Permission denied: \
             '/r/.git/hooks/commit-msg'')\n  cmdline: /r/.git/hooks/commit-msg"
        );
        assert_eq!(e.class_name(), "HookExecutionError");
    }

    #[test]
    fn test_error_classes_are_pythons() {
        let id = "cdfd40e69fcce92b280e3534f6fbb70cda159aa7";
        let cases: Vec<(GitError, &str, &str)> = vec![
            (GitError::InvalidGitRepository("/t/repo/pkg".into()), "InvalidGitRepositoryError", "/t/repo/pkg"),
            (GitError::NoSuchPath("/t/nowhere".into()), "NoSuchPathError", "/t/nowhere"),
            (GitError::BadName("HEAD".into()), "BadName", "Ref 'HEAD' did not resolve to an object"),
            (
                GitError::DetachedHead(id.into()),
                "TypeError",
                "HEAD is a detached symbolic reference as it points to 'cdfd40e69fcce92b280e3534f6fbb70cda159aa7'. \
                 Use .commit or .object to access the target directly.",
            ),
            (GitError::NoSuchRemote("origin".into()), "ValueError", "Remote named 'origin' didn't exist"),
            (
                GitError::Builtin(BuiltinError::AttributeError("No item found with id origin".into())),
                "AttributeError",
                "No item found with id origin",
            ),
            (
                GitError::Os(OsError::with_message(
                    OsErrorClass::OSError,
                    format!("Reference at 'refs/heads/other' does already exist, pointing to '{id}', requested was 'x'"),
                )),
                "OSError",
                "Reference at 'refs/heads/other' does already exist, pointing to \
                 'cdfd40e69fcce92b280e3534f6fbb70cda159aa7', requested was 'x'",
            ),
        ];
        for (e, class, text) in &cases {
            assert_eq!(e.class_name(), *class);
            assert_eq!(e.to_string(), *text);
        }

        assert!(GitError::NoSuchRemote("x".into()).is_value_error());
        assert!(GitError::Builtin(BuiltinError::ValueError("v".into())).is_value_error());
        assert!(GitError::Builtin(BuiltinError::UnicodeDecodeError("u".into())).is_value_error());
        assert!(!GitError::BadName("HEAD".into()).is_value_error());
        assert!(!GitError::InvalidGitRepository("p".into()).is_value_error());
        assert!(!GitError::Builtin(BuiltinError::TypeError("t".into())).is_value_error());

        assert!(GitError::DetachedHead(id.into()).is_type_error());
        assert!(GitError::Builtin(BuiltinError::TypeError("t".into())).is_type_error());
        assert!(!GitError::NoSuchRemote("x".into()).is_type_error());

        assert!(GitError::NoSuchPath("p".into()).is_os_error());
        assert!(
            GitError::Os(OsError::with_message(OsErrorClass::FileExistsError, "m")).is_os_error()
        );
        assert!(!GitError::InvalidGitRepository("p".into()).is_os_error());
        let cmd = GitError::Command {
            argv: strings(&["git"]),
            status: 1,
            stderr: String::new(),
            stdout: String::new(),
        };
        assert!(!cmd.is_os_error() && !cmd.is_value_error() && !cmd.is_type_error());
        assert_eq!(cmd.class_name(), "GitCommandError");
        let not_found = GitError::CommandNotFound {
            argv: strings(&["git"]),
            cause: String::new(),
        };
        assert_eq!(not_found.class_name(), "GitCommandNotFound");

        // `except Exception as e`: the class and the text survive the trip through AnyError.
        let any: AnyError = GitError::BadName("HEAD".into()).into();
        assert_eq!(any.class_name(), "BadName");
        assert_eq!(
            downcast::<GitError>(&any),
            Some(&GitError::BadName("HEAD".into()))
        );
        let any: AnyError =
            GitError::from(BuiltinError::ImportError("Failed to initialize: x".into())).into();
        assert_eq!(any.class_name(), "ImportError");
        assert_eq!(any.to_string(), "Failed to initialize: x");
    }

    /// Runs git for the test's set-up, in `dir`, with the test's environment.
    fn git(dir: &Path, args: &[&str]) -> String {
        let mut command = std::process::Command::new("git");
        command.args(args);
        crate::py::env::apply_to(&mut command);
        command.current_dir(dir);
        let out = command.output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn test_open_a_real_repository_reads_head_branches_and_remotes() {
        if crate::py::fs::which("git").is_none() {
            return;
        }
        let _env = crate::py::env::isolate();
        let tmp = crate::py::fs::mkdtemp("gitrepo-").unwrap();
        let root = crate::py::path::to_text(&tmp);
        for name in [
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_PYTHON_GIT_EXECUTABLE",
        ] {
            crate::py::env::remove(name);
        }
        crate::py::env::set("HOME", &root);
        crate::py::env::set("XDG_CONFIG_HOME", &format!("{root}/.config"));
        crate::py::env::set("GIT_CONFIG_NOSYSTEM", "1");
        crate::py::env::set("GIT_CONFIG_GLOBAL", &format!("{root}/gitconfig"));
        for (k, v) in [
            ("GIT_AUTHOR_NAME", "Probe User"),
            ("GIT_AUTHOR_EMAIL", "probe@example.com"),
            ("GIT_COMMITTER_NAME", "Probe User"),
            ("GIT_COMMITTER_EMAIL", "probe@example.com"),
            ("GIT_AUTHOR_DATE", "1700000000 +0000"),
            ("GIT_COMMITTER_DATE", "1700000000 +0000"),
        ] {
            crate::py::env::set(k, v);
        }
        let work = tmp.join("repo");
        std::fs::create_dir_all(work.join("pkg")).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("pkg/a.py"), "x = 1\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "first"]);
        git(
            &work,
            &[
                "remote",
                "add",
                "upstream",
                "https://github.com/up/stream.git",
            ],
        );
        git(
            &work,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:owner/project.git",
            ],
        );
        let head = git(&work, &["rev-parse", "HEAD"]);

        let repo = Repo::open(&work.join("pkg"), true).unwrap();
        assert_eq!(repo.working_tree_dir(), Some(work.as_path()));
        assert_eq!(repo.head_commit().unwrap().hexsha(), head);
        assert_eq!(repo.active_branch().unwrap().name(), "main");
        assert_eq!(repo.commit(&head).unwrap().hexsha(), head);
        let remotes = repo.remotes().unwrap();
        assert_eq!(remotes.names(), strings(&["upstream", "origin"]));
        assert_eq!(
            remotes.get("origin").unwrap().url().unwrap(),
            "git@github.com:owner/project.git"
        );
        assert_eq!(
            repo.remote("upstream").unwrap().url().unwrap(),
            "https://github.com/up/stream.git"
        );
        assert_eq!(
            repo.remote("nope").unwrap_err(),
            GitError::NoSuchRemote("nope".into())
        );

        let branch = repo.create_head("docs/codewiki-20240101-120000").unwrap();
        assert_eq!(branch.path(), "refs/heads/docs/codewiki-20240101-120000");
        assert_eq!(branch.commit().unwrap().hexsha(), head);
        branch.checkout().unwrap();
        assert_eq!(
            repo.active_branch().unwrap().name(),
            "docs/codewiki-20240101-120000"
        );
        let names: Vec<String> = repo
            .branches()
            .unwrap()
            .iter()
            .map(|b| b.name().to_string())
            .collect();
        assert_eq!(names, strings(&["docs/codewiki-20240101-120000", "main"]));

        // A checkout git refuses is a GitCommandError with GitPython's text.
        let missing = Head {
            repo: &repo,
            path: "refs/heads/no-such-branch".into(),
        };
        let err = missing.checkout().unwrap_err();
        assert_eq!(err.class_name(), "GitCommandError");
        assert!(err.to_string().starts_with(
            "Cmd('git') failed due to: exit code(1)\n  cmdline: git checkout no-such-branch\n  stderr: 'error: "
        ));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_remotes_list_and_lookup() {
        let remotes = Remotes {
            items: vec![
                Remote {
                    name: "upstream".into(),
                    url: Some("https://github.com/up/stream.git".into()),
                },
                Remote {
                    name: "origin".into(),
                    url: None,
                },
            ],
        };
        assert!(!remotes.is_empty());
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes.names(), strings(&["upstream", "origin"]));
        assert_eq!(
            remotes.get("upstream").unwrap().url().unwrap(),
            "https://github.com/up/stream.git"
        );
        assert_eq!(
            remotes
                .get("origin")
                .unwrap()
                .url()
                .unwrap_err()
                .to_string(),
            "'Remote' object has no attribute 'url'"
        );
        let missing = remotes.get("nope").unwrap_err();
        assert_eq!(missing.class_name(), "AttributeError");
        assert_eq!(missing.to_string(), "No item found with id nope");
    }
}
