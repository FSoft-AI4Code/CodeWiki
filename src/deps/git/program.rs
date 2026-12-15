//! The git program: the check at first use, running a command, the object check, revisions,
//! the raw diff and status readers.
//!
//! GitPython (`cmd.py`: `Git.refresh`, `Git.execute`, `_parse_object_header`; `diff.py`:
//! `Diff._handle_diff_line`; `repo/base.py`: `is_dirty`, `_get_untracked_files`) does these things by
//! running `git`; so does this file, with the standard library and `crate::py` only.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{LazyLock, Mutex};

use super::{store, Diff, GitError, Repo};
use crate::py;
use crate::py::exceptions::{BuiltinError, OsError, OsErrorClass, PyException};
use crate::py::logging::Logger;
use crate::py::text::Errors;

/// `logging.getLogger("git.cmd")`: GitPython's logger of the program calls.
static GIT_CMD_LOGGER: Logger = Logger::new("git.cmd");

/// The checks of `import git` that passed: (the program asked for, `PATH`) -> the program used from
/// then on (the same one, or `git` after a quiet or warn pass with no usable program). "Once per
/// process" for the installed program, where neither changes; per environment under a test.
static CHECKED_PROGRAMS: LazyLock<Mutex<HashMap<(String, Option<String>), String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `Git.git_exec_name`.
const GIT_EXEC_NAME: &str = "git";

/// The values of `$GIT_PYTHON_REFRESH` (`Git.refresh`), in GitPython's order.
const REFRESH_QUIET: [&str; 8] = ["quiet", "q", "silence", "s", "silent", "none", "n", "0"];
const REFRESH_WARN: [&str; 6] = ["warn", "w", "warning", "log", "l", "1"];
const REFRESH_ERROR: [&str; 6] = ["error", "e", "exception", "raise", "r", "2"];

/// The text of a check that could not start the program (warn and error modes).
fn bad_git_text() -> String {
    format!(
        "Bad git executable.\n\
         The git executable must be specified in one of the following ways:\n    \
         - be included in your $PATH\n    \
         - be set via $GIT_PYTHON_GIT_EXECUTABLE\n    \
         - explicitly set via git.refresh(<full-path-to-git-executable>)\n\
         \n\
         All git commands will error until this is rectified.\n\
         \n\
         This initial message can be silenced or aggravated in the future by setting the\n\
         $GIT_PYTHON_REFRESH environment variable. Use one of the following values:\n    \
         - {}: for no message or exception\n    \
         - {}: for a warning message (logging level CRITICAL, displayed by default)\n    \
         - {}: for a raised exception\n\
         \n\
         Example:\n    \
         export GIT_PYTHON_REFRESH={}\n",
        REFRESH_QUIET.join("|"),
        REFRESH_WARN.join("|"),
        REFRESH_ERROR.join("|"),
        REFRESH_QUIET[0],
    )
}

/// The text of a `$GIT_PYTHON_REFRESH` that is none of the known values.
fn invalid_refresh_text() -> String {
    format!(
        "GIT_PYTHON_REFRESH environment variable has been set but it has been set with an invalid value.\n\
         \n\
         Use only the following values:\n    \
         - {}: for no message or exception\n    \
         - {}: for a warning message (logging level CRITICAL, displayed by default)\n    \
         - {}: for a raised exception\n",
        REFRESH_QUIET.join("|"),
        REFRESH_WARN.join("|"),
        REFRESH_ERROR.join("|"),
    )
}

/// The key of `CHECKED_PROGRAMS` for the calling thread's environment.
fn program_key() -> (String, Option<String>) {
    let program =
        py::env::var("GIT_PYTHON_GIT_EXECUTABLE").unwrap_or_else(|| GIT_EXEC_NAME.to_string());
    (program, py::env::var("PATH"))
}

fn checked_programs() -> std::sync::MutexGuard<'static, HashMap<(String, Option<String>), String>> {
    CHECKED_PROGRAMS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `Git.GIT_PYTHON_GIT_EXECUTABLE`: the program the check passed for, else the one asked for.
fn program() -> String {
    let key = program_key();
    match checked_programs().get(&key) {
        Some(program) => program.clone(),
        None => key.0,
    }
}

/// The check of 1.5. Called first thing by `Repo::open`.
pub(super) fn ensure_git() -> Result<(), GitError> {
    let key = program_key();
    if checked_programs().contains_key(&key) {
        return Ok(());
    }
    let program = key.0.clone();
    // `cls().version()`: a Git with no working folder runs in the current folder.
    match execute(&program, &["version"], None, None, &[]) {
        Ok(finished) => {
            if finished.status == 0 {
                checked_programs().insert(key, program);
                Ok(())
            } else {
                // A GitCommandError leaves `refresh()`; `import git` wraps it.
                let error = command_error(&program, &["version"], finished, Mode::Execute);
                Err(import_error(&error.to_string()))
            }
        }
        Err(e) if not_startable(&e) => {
            let mode = py::env::var("GIT_PYTHON_REFRESH")
                .unwrap_or_else(|| "raise".to_string())
                .to_lowercase();
            let mode = mode.as_str();
            if REFRESH_QUIET.contains(&mode) {
                checked_programs().insert(key, GIT_EXEC_NAME.to_string());
                Ok(())
            } else if REFRESH_WARN.contains(&mode) {
                GIT_CMD_LOGGER.critical(&bad_git_text());
                checked_programs().insert(key, GIT_EXEC_NAME.to_string());
                Ok(())
            } else if REFRESH_ERROR.contains(&mode) {
                Err(import_error(&bad_git_text()))
            } else {
                Err(import_error(&invalid_refresh_text()))
            }
        }
        // Another OSError of Popen (`Exec format error`) is not caught by `refresh`.
        Err(e) => Err(import_error(
            &OsError::from_io(&e, Some(&py::path::from_text(&program))).to_string(),
        )),
    }
}

/// `ImportError(f"Failed to initialize: {_exc}")` of `git/__init__.py`.
fn import_error(text: &str) -> GitError {
    GitError::Builtin(BuiltinError::ImportError(format!(
        "Failed to initialize: {text}"
    )))
}

/// `refresh` catches `GitCommandNotFound` (the program is not there) and `PermissionError`.
fn not_startable(e: &std::io::Error) -> bool {
    matches!(
        OsError::from_io(e, None).class,
        OsErrorClass::FileNotFoundError | OsErrorClass::PermissionError
    )
}

/// How GitPython runs a command (1.6): `Execute` cuts one trailing line feed from stdout and stderr
/// and puts stdout in the error; `Stream` keeps stderr whole and stdout out of the error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Execute,
    Stream,
}

/// What a finished git process gave.
#[derive(Debug)]
struct Finished {
    /// Python's `returncode`: the exit code, or `-N` for a process killed by signal N.
    status: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// `Git.execute`: starts `program args`, in the repository's working folder (else the current one),
/// with the environment of `py::env` plus `LANGUAGE=C`, `LC_ALL=C`, the repository's own variables and
/// `extra_env`; gives it `stdin` (else the null device) and reads stdout and stderr to the end.
fn execute(
    program: &str,
    args: &[&str],
    repo: Option<&Repo>,
    stdin: Option<&[u8]>,
    extra_env: &[(&str, &str)],
) -> Result<Finished, std::io::Error> {
    let mut command = command(program, args, repo, extra_env);
    command.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let mut child = command.spawn()?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // A process that ends before it read everything closes the pipe: as `communicate`, go on.
        match pipe.write_all(data) {
            Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
                drop(pipe);
                let _ = child.wait();
                return Err(e);
            }
            _ => {}
        }
        drop(pipe);
    }
    let output = child.wait_with_output()?;
    Ok(Finished {
        status: exit_status(&output.status),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

/// The command `Git.execute` starts: `program args` in the repository's working folder (else the
/// current one), with the environment of `py::env` plus `LANGUAGE=C`, `LC_ALL=C`, the repository's own
/// variables and `extra_env`. The pipes are left to the caller.
fn command(
    program: &str,
    args: &[&str],
    repo: Option<&Repo>,
    extra_env: &[(&str, &str)],
) -> Command {
    let mut command = Command::new(py::path::from_text(program));
    command.args(args);
    command.env("LANGUAGE", "C");
    command.env("LC_ALL", "C");
    if let Some(repo) = repo {
        for (name, value) in &repo.child_env {
            command.env(name, value);
        }
        // `os.access(cwd, X_OK)`: a folder that cannot be entered is not used (the current one is).
        if std::fs::metadata(repo.working_dir.join(".")).is_ok() {
            command.current_dir(&repo.working_dir);
        }
    }
    for (name, value) in extra_env {
        command.env(name, value);
    }
    py::env::apply_to(&mut command);
    command
}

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

/// `[program] + args`, the `command` of GitPython's errors.
fn argv(program: &str, args: &[&str]) -> Vec<String> {
    std::iter::once(program.to_string())
        .chain(args.iter().map(|a| a.to_string()))
        .collect()
}

/// `GitCommandNotFound(command, err)`: the program could not be started.
fn not_found(program: &str, args: &[&str], e: &std::io::Error) -> GitError {
    let os_error = OsError::from_io(e, Some(&py::path::from_text(program)));
    let class = os_error.class_name();
    GitError::CommandNotFound {
        argv: argv(program, args),
        cause: format!("{class}('{os_error}')"),
    }
}

/// Cuts one trailing line feed.
fn strip_one_newline(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    bytes
}

/// `safe_decode` of GitPython: UTF-8 with the bad bytes kept as escaped code points.
fn safe_decode(bytes: &[u8]) -> String {
    py::text::decode_utf8(bytes, Errors::SurrogateEscape).unwrap_or_default()
}

/// `GitCommandError(command, status, stderr, stdout)` for a process that ended with a status not 0.
fn command_error(program: &str, args: &[&str], finished: Finished, mode: Mode) -> GitError {
    let (stderr, stdout) = match mode {
        Mode::Execute => (
            strip_one_newline(finished.stderr),
            safe_decode(&strip_one_newline(finished.stdout)),
        ),
        Mode::Stream => (finished.stderr, String::new()),
    };
    GitError::Command {
        argv: argv(program, args),
        status: finished.status,
        stderr: safe_decode(&stderr),
        stdout,
    }
}

/// Starts the command for the repository; a start failure is `CommandNotFound`.
fn start(
    repo: &Repo,
    program: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
    extra_env: &[(&str, &str)],
) -> Result<Finished, GitError> {
    execute(program, args, Some(repo), stdin, extra_env).map_err(|e| not_found(program, args, &e))
}

/// Runs `git <args>` for the repository (1.6) and returns its stdout.
pub(super) fn run(
    repo: &Repo,
    args: &[&str],
    stdin: Option<&[u8]>,
    extra_env: &[(&str, &str)],
    mode: Mode,
) -> Result<Vec<u8>, GitError> {
    let program = program();
    let finished = start(repo, &program, args, stdin, extra_env)?;
    if finished.status != 0 {
        return Err(command_error(&program, args, finished, mode));
    }
    Ok(match mode {
        Mode::Execute => strip_one_newline(finished.stdout),
        Mode::Stream => finished.stdout,
    })
}

// ---------------------------------------------------------------------------------------------------
// Objects and revisions

/// `bytes.split()`: the words between runs of ASCII blanks (space, `\t`, `\n`, `\r`, `\x0b`, `\x0c`).
fn split_ascii_blanks(bytes: &[u8]) -> Vec<&[u8]> {
    bytes
        .split(|b| is_ascii_blank(*b))
        .filter(|word| !word.is_empty())
        .collect()
}

fn is_ascii_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `bytes.strip()`.
fn strip_ascii_blanks(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !is_ascii_blank(*b))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !is_ascii_blank(*b))
        .map_or(start, |i| i + 1);
    &bytes[start..end]
}

/// `repr(b)` of a bytes value: `b'..'` (`b".."` when it holds `'` and no `"`), `\\`, the quote, `\t`,
/// `\n`, `\r` escaped, every other byte outside 0x20..0x7e as `\xNN`.
pub(super) fn repr_bytes(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(bytes.len() + 3);
    out.push('b');
    out.push(quote);
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            _ if char::from(b) == quote => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(char::from(b)),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push(quote);
    out
}

/// What `Git._parse_object_header` gives: the id, the type and the size of an object.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObjectHeader {
    hexsha: String,
    kind: String,
    size: usize,
}

/// `Git._parse_object_header` on the line git answered (bytes, with its line feed).
fn parse_object_header(line: &[u8], working_dir: &str) -> Result<ObjectHeader, GitError> {
    let tokens = split_ascii_blanks(line);
    let decode = |b: &[u8]| py::text::decode_utf8(b, Errors::SurrogateEscape).unwrap_or_default();
    match tokens.len() {
        3 => {
            if tokens[0].len() != 40 {
                return Err(GitError::Builtin(BuiltinError::ValueError(format!(
                    "Failed to parse header: {}",
                    repr_bytes(line)
                ))));
            }
            let size = std::str::from_utf8(tokens[2])
                .ok()
                .and_then(|t| t.parse::<usize>().ok())
                .ok_or_else(|| {
                    GitError::Builtin(BuiltinError::ValueError(format!(
                        "invalid literal for int() with base 10: {}",
                        repr_bytes(tokens[2])
                    )))
                })?;
            Ok(ObjectHeader {
                hexsha: decode(tokens[0]),
                kind: decode(tokens[1]),
                size,
            })
        }
        0 => Err(GitError::Builtin(BuiltinError::ValueError(format!(
            "SHA is empty, possible dubious ownership in the repository at {working_dir}.\n            \
             If this is unintended run:\n\n                      \
             \"git config --global --add safe.directory {working_dir}\" "
        )))),
        _ => Err(GitError::Builtin(BuiltinError::ValueError(format!(
            "SHA {} could not be resolved, git returned: {}",
            repr_bytes(tokens[0]),
            repr_bytes(strip_ascii_blanks(line))
        )))),
    }
}

/// One `git cat-file` process `repo.git` keeps open (`Git.AutoInterrupt`): requests go to its stdin,
/// answers come from its stdout. Dropping it ends the process, as `AutoInterrupt.__del__` does.
#[derive(Debug)]
struct Helper {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Drop for Helper {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The processes `repo.git` keeps: `cat_file_header` (`cat-file --batch-check`) and `cat_file_all`
/// (`cat-file --batch`). Each starts on first use and serves every later request of the repository.
#[derive(Debug, Default)]
pub(super) struct Helpers {
    header: Option<Helper>,
    all: Option<Helper>,
}

/// `Git._get_persistent_cmd`: the process in the slot, started (and logged by the git program) the
/// first time only. Err: `CommandNotFound`.
fn helper<'h>(
    slot: &'h mut Option<Helper>,
    repo: &Repo,
    args: &[&str],
) -> Result<&'h mut Helper, GitError> {
    if let Some(helper) = slot {
        return Ok(helper);
    }
    let program = program();
    let mut command = command(&program, args, Some(repo), &[]);
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::null());
    let mut child = command.spawn().map_err(|e| not_found(&program, args, &e))?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitError::Builtin(BuiltinError::ValueError(
            "cmd stdin was empty".to_string(),
        )));
    };
    Ok(slot.insert(Helper {
        child,
        stdin: Some(stdin),
        stdout: BufReader::new(stdout),
    }))
}

/// `Git.__get_object_header`: writes `<ref>\n`, reads one answer line. A process that already ended
/// fails the write (`BrokenPipeError`) or answers nothing (the "SHA is empty" error).
fn ask_header(
    helper: &mut Helper,
    hexsha: &str,
    working_dir: &str,
) -> Result<ObjectHeader, GitError> {
    let os = |e: std::io::Error| GitError::Os(OsError::from_io(&e, None));
    let Some(stdin) = helper.stdin.as_mut() else {
        return Err(GitError::Builtin(BuiltinError::ValueError(
            "cmd stdin was empty".to_string(),
        )));
    };
    stdin
        .write_all(format!("{hexsha}\n").as_bytes())
        .map_err(os)?;
    stdin.flush().map_err(os)?;
    let mut line = Vec::new();
    helper.stdout.read_until(b'\n', &mut line).map_err(os)?;
    parse_object_header(&line, working_dir)
}

fn lock_helpers(repo: &Repo) -> std::sync::MutexGuard<'_, Helpers> {
    repo.helpers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `repo.odb.info(id)`: the type of an object (`commit`, `tag`, `tree`, `blob`), from the
/// `git cat-file --batch-check` process the repository keeps open.
pub(super) fn object_type(repo: &Repo, hexsha: &str) -> Result<String, GitError> {
    let mut helpers = lock_helpers(repo);
    let helper = helper(&mut helpers.header, repo, &["cat-file", "--batch-check"])?;
    let header = ask_header(helper, hexsha, &py::path::to_text(&repo.working_dir))?;
    Ok(header.kind)
}

/// `repo.odb.stream(id).read()`: the type and the bytes of an object, from the `git cat-file --batch`
/// process the repository keeps open (the content, then the line feed after it, are read).
pub(super) fn object_data(repo: &Repo, hexsha: &str) -> Result<(String, Vec<u8>), GitError> {
    let mut helpers = lock_helpers(repo);
    let helper = helper(&mut helpers.all, repo, &["cat-file", "--batch"])?;
    let header = ask_header(helper, hexsha, &py::path::to_text(&repo.working_dir))?;
    let mut data = vec![0u8; header.size];
    let os = |e: std::io::Error| GitError::Os(OsError::from_io(&e, None));
    helper.stdout.read_exact(&mut data).map_err(os)?;
    let mut newline = [0u8; 1];
    helper.stdout.read_exact(&mut newline).map_err(os)?;
    Ok((header.kind, data))
}

/// `repr(obj)` of a git object: `<git.Commit "<id>">`.
fn object_repr(kind: &str, hexsha: &str) -> String {
    let class = match kind {
        "commit" => "Commit",
        "tree" => "Tree",
        "blob" => "Blob",
        "tag" => "TagObject",
        other => other,
    };
    format!("<git.{class} \"{hexsha}\">")
}

/// The object a tag names, followed to the first object that is no tag (`<id>^{}`), with its type.
fn peel_tag(repo: &Repo, hexsha: &str) -> Result<(String, String), GitError> {
    let rev = format!("{hexsha}^{{}}");
    let out = run(
        repo,
        &["rev-parse", "--verify", "--quiet", &rev],
        None,
        &[],
        Mode::Execute,
    )?;
    let target = String::from_utf8_lossy(strip_ascii_blanks(&out)).to_lowercase();
    let kind = object_type(repo, &target)?;
    Ok((target, kind))
}

/// `SymbolicReference._get_commit` for an id read from a ref: the object check, a tag followed once.
/// Returns the commit id. Err: `Builtin(ValueError)`, `Builtin(TypeError)`.
pub(super) fn commit_of_ref(repo: &Repo, hexsha: &str) -> Result<String, GitError> {
    let (id, kind) = match object_type(repo, hexsha)?.as_str() {
        "tag" => peel_tag(repo, hexsha)?,
        other => (hexsha.to_string(), other.to_string()),
    };
    if kind == "commit" {
        return Ok(id);
    }
    Err(GitError::Builtin(BuiltinError::TypeError(format!(
        "Symbolic Reference pointed to object {}, commit was required",
        object_repr(&kind, &id)
    ))))
}

/// `to_commit(obj)` for a full id: a commit is itself, a tag is followed, anything else is a ValueError.
fn to_commit(repo: &Repo, hexsha: &str) -> Result<String, GitError> {
    let (id, kind) = match object_type(repo, hexsha)?.as_str() {
        "tag" => peel_tag(repo, hexsha)?,
        other => (hexsha.to_string(), other.to_string()),
    };
    if kind == "commit" {
        return Ok(id);
    }
    Err(GitError::Builtin(BuiltinError::ValueError(format!(
        "Cannot convert object {} to type commit",
        object_repr(&kind, &id)
    ))))
}

/// A full id: 40 hex digits.
fn is_full_hexsha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `to_commit(repo.rev_parse(rev))`: the commit id a revision names.
/// Err: `BadName`, `Builtin(ValueError)`, `CommandNotFound`.
pub(super) fn rev_parse_commit(repo: &Repo, rev: &str) -> Result<String, GitError> {
    if rev == "HEAD" {
        let id = match store::dereference(repo, "HEAD") {
            Ok(id) => id,
            Err(e) if e.is_value_error() => return Err(GitError::BadName(rev.to_string())),
            Err(e) => return Err(e),
        };
        return to_commit(repo, &id.to_lowercase());
    }
    if is_full_hexsha(rev) {
        return to_commit(repo, &rev.to_lowercase());
    }
    if rev.is_empty() || rev.starts_with('-') {
        // Never handed to git as an option.
        return Err(GitError::BadName(rev.to_string()));
    }
    let spec = format!("{rev}^0");
    match run(
        repo,
        &["rev-parse", "--verify", "--quiet", &spec],
        None,
        &[],
        Mode::Execute,
    ) {
        Ok(out) => Ok(String::from_utf8_lossy(strip_ascii_blanks(&out)).to_lowercase()),
        Err(GitError::Command { .. }) => Err(GitError::BadName(rev.to_string())),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------------------------------
// Diffs

/// Cuts a byte stream into the lines Python's `for line in stream` gives: each ends after a `\n`
/// (kept), the last one may have none.
fn stream_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split_inclusive(|b| *b == b'\n')
}

/// Why CPython's UTF-8 decoder stops at the first bad sequence: the bytes `start..end` and the reason.
fn utf8_failure(bytes: &[u8]) -> Option<(usize, usize, &'static str)> {
    let e = std::str::from_utf8(bytes).err()?;
    let start = e.valid_up_to();
    Some(match e.error_len() {
        None => (start, bytes.len(), "unexpected end of data"),
        Some(len) => {
            let first = bytes[start];
            let reason = if (0x80..0xC2).contains(&first) || first > 0xF4 {
                "invalid start byte"
            } else {
                "invalid continuation byte"
            };
            (start, start + len, reason)
        }
    })
}

/// `repr()` of the `UnicodeDecodeError` of `chunk.decode("utf-8")`.
fn unicode_decode_error_repr(chunk: &[u8], start: usize, end: usize, reason: &str) -> String {
    format!(
        "UnicodeDecodeError('utf-8', {}, {start}, {end}, {})",
        repr_bytes(chunk),
        py::fmt::repr_str(reason)
    )
}

/// `str.split(None, maxsplit)`: words between runs of blanks; the last piece keeps the rest of the text
/// (its leading blanks cut, its trailing ones kept).
fn split_blanks_max(text: &str, maxsplit: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = py::text::lstrip(text);
    while !rest.is_empty() {
        if parts.len() == maxsplit {
            parts.push(rest);
            break;
        }
        match rest.char_indices().find(|(_, c)| py::text::is_space(*c)) {
            Some((i, _)) => {
                parts.push(&rest[..i]);
                rest = py::text::lstrip(&rest[i..]);
            }
            None => {
                parts.push(rest);
                break;
            }
        }
    }
    parts
}

/// `Diff._handle_diff_line` on one line of the stream: the entries are added to `index` one by one.
/// Err: the `repr()` of the exception that ended the reader (the entries added before it stay).
fn handle_diff_line(line_bytes: &[u8], index: &mut Vec<Diff>) -> Result<(), String> {
    if let Some((start, end, reason)) = utf8_failure(line_bytes) {
        return Err(unicode_decode_error_repr(line_bytes, start, end, reason));
    }
    let lines = String::from_utf8_lossy(line_bytes);
    // Everything before the first colon, and the colon itself, is dropped.
    let lines = match lines.find(':') {
        Some(i) => &lines[i + 1..],
        None => "",
    };
    for line in lines.split("\0:") {
        if line.is_empty() {
            continue;
        }
        let (meta, path) = match line.find('\0') {
            Some(i) => (&line[..i], &line[i + 1..]),
            None => (line, ""),
        };
        let path = path.trim_end_matches('\0');
        let fields = split_blanks_max(meta, 4);
        if fields.len() != 5 {
            return Err(format!(
                "ValueError('not enough values to unpack (expected 5, got {})')",
                fields.len()
            ));
        }
        let change_type = fields[4].chars().next().unwrap_or(' ');
        let path = path.trim_matches('\n');
        let (a_path, b_path) = if change_type == 'R' || change_type == 'C' {
            match path.find('\0') {
                Some(i) => (path[..i].to_string(), path[i + 1..].to_string()),
                None => {
                    return Err(
                        "ValueError('not enough values to unpack (expected 2, got 1)')".to_string(),
                    )
                }
            }
        } else {
            (path.to_string(), path.to_string())
        };
        index.push(Diff {
            change_type,
            a_path,
            b_path,
        });
    }
    Ok(())
}

/// The reader of a raw diff: the entries, and the `repr()` of the exception that stopped it, if any.
fn read_raw_diff(stdout: &[u8]) -> (Vec<Diff>, Option<String>) {
    let mut index = Vec::new();
    for chunk in stream_lines(stdout) {
        if let Err(stop) = handle_diff_line(chunk, &mut index) {
            return (index, Some(stop));
        }
    }
    (index, None)
}

/// `Diff._index_from_raw_format` on the whole stdout of a diff command. A line that cannot be read
/// ends the reading: what was read before is the result (GitPython's reader thread dies there).
pub(super) fn parse_raw_diff(stdout: &[u8]) -> Vec<Diff> {
    read_raw_diff(stdout).0
}

/// Runs a diff command (`Mode::Stream`) and reads its `--raw -z` output. When the reader stops on a
/// line, GitPython's pump logs it on `git.cmd` and the call still gives what was read.
pub(super) fn diff(repo: &Repo, args: &[&str]) -> Result<Vec<Diff>, GitError> {
    let program = program();
    let finished = start(repo, &program, args, None, &[])?;
    let (index, stop) = read_raw_diff(&finished.stdout);
    if let Some(stop) = stop {
        GIT_CMD_LOGGER.error(&format!(
            "Pumping 'stdout' of cmd({}) failed due to: {stop}",
            py::fmt::repr_str_list(&argv(&program, args))
        ));
    }
    if finished.status != 0 {
        return Err(command_error(&program, args, finished, Mode::Stream));
    }
    Ok(index)
}

// ---------------------------------------------------------------------------------------------------
// Status

/// The arguments `is_dirty` gives every diff.
const DIRTY_ARGS: [&str; 3] = ["--abbrev=40", "--full-index", "--raw"];

/// `repo.is_dirty(untracked_files=..)`: the first command that finds something decides.
pub(super) fn is_dirty(repo: &Repo, untracked_files: bool) -> Result<bool, GitError> {
    if repo.bare {
        return Ok(false);
    }
    // `osp.isfile(self.index.path)`: links followed.
    let index_path = repo.git_dir.join("index");
    let has_index = std::fs::metadata(&index_path)
        .map(|m| m.is_file())
        .unwrap_or(false);
    if has_index {
        let mut args = vec!["diff", "--cached"];
        args.extend(DIRTY_ARGS);
        if !run(repo, &args, None, &[], Mode::Execute)?.is_empty() {
            return Ok(true);
        }
    }
    let mut args = vec!["diff"];
    args.extend(DIRTY_ARGS);
    if !run(repo, &args, None, &[], Mode::Execute)?.is_empty() {
        return Ok(true);
    }
    if untracked_files && !self::untracked_files(repo)?.is_empty() {
        return Ok(true);
    }
    Ok(false)
}

/// `repo._get_untracked_files()`: the names are read first, then the exit status is looked at.
pub(super) fn untracked_files(repo: &Repo) -> Result<Vec<String>, GitError> {
    let program = program();
    let args = ["status", "--porcelain", "--untracked-files"];
    let finished = start(repo, &program, &args, None, &[])?;
    let names = parse_untracked(&finished.stdout)?;
    if finished.status != 0 {
        return Err(command_error(&program, &args, finished, Mode::Stream));
    }
    Ok(names)
}

/// The untracked names in the stdout of `git status --porcelain --untracked-files`.
pub(super) fn parse_untracked(stdout: &[u8]) -> Result<Vec<String>, GitError> {
    const PREFIX: &str = "?? ";
    let mut names = Vec::new();
    for chunk in stream_lines(stdout) {
        let line = py::text::decode_utf8(chunk, Errors::Strict)?;
        let Some(rest) = line.strip_prefix(PREFIX) else {
            continue;
        };
        let filename = rest.trim_end_matches('\n');
        let (Some(first), Some(last)) = (filename.chars().next(), filename.chars().last()) else {
            // `filename[0]` of an empty name.
            return Err(GitError::Builtin(BuiltinError::IndexError(
                "string index out of range".to_string(),
            )));
        };
        if first == '"' && last == '"' {
            let inner = if filename.len() >= 2 {
                &filename[1..filename.len() - 1]
            } else {
                ""
            };
            names.push(unquote_git_name(inner)?);
        } else {
            names.push(filename.to_string());
        }
    }
    Ok(names)
}

/// `name.encode("ascii").decode("unicode_escape").encode("latin1").decode("utf-8")`: git's quoting
/// undone the way GitPython does it.
fn unquote_git_name(name: &str) -> Result<String, GitError> {
    let chars: Vec<char> = name.chars().collect();
    if let Some(start) = chars.iter().position(|c| !c.is_ascii()) {
        return Err(encode_error("ascii", &chars, start, 128));
    }
    let code_points = unicode_escape(name.as_bytes())?;
    if let Some(start) = code_points.iter().position(|c| *c > 0xFF) {
        let chars: Vec<char> = code_points
            .iter()
            .map(|c| char::from_u32(*c).unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        return Err(encode_error("latin-1", &chars, start, 256));
    }
    let bytes: Vec<u8> = code_points.iter().map(|c| *c as u8).collect();
    Ok(py::text::decode_utf8(&bytes, Errors::Strict)?)
}

/// CPython's `UnicodeEncodeError` for the run of characters from `start` that `codec` (whose characters
/// are those below `limit`) cannot write.
fn encode_error(codec: &str, chars: &[char], start: usize, limit: u32) -> GitError {
    let end = chars[start..]
        .iter()
        .position(|c| (*c as u32) < limit)
        .map_or(chars.len(), |n| start + n);
    let reason = format!("ordinal not in range({limit})");
    let message = if end == start + 1 {
        let cp = chars[start] as u32;
        let shown = if cp <= 0xFF {
            format!("\\x{cp:02x}")
        } else if cp <= 0xFFFF {
            format!("\\u{cp:04x}")
        } else {
            format!("\\U{cp:08x}")
        };
        format!("'{codec}' codec can't encode character '{shown}' in position {start}: {reason}")
    } else {
        format!(
            "'{codec}' codec can't encode characters in position {start}-{}: {reason}",
            end - 1
        )
    };
    GitError::Builtin(BuiltinError::UnicodeEncodeError(message))
}

/// CPython's `UnicodeDecodeError` of the `unicode_escape` codec for the bytes `start..end`.
fn unicode_escape_error(bytes: &[u8], start: usize, end: usize, reason: &str) -> GitError {
    let message = if end == start + 1 {
        format!(
            "'unicodeescape' codec can't decode byte 0x{:02x} in position {start}: {reason}",
            bytes[start]
        )
    } else {
        format!(
            "'unicodeescape' codec can't decode bytes in position {start}-{}: {reason}",
            end - 1
        )
    };
    GitError::Builtin(BuiltinError::UnicodeDecodeError(message))
}

/// `bytes.decode("unicode_escape")` of ASCII bytes, as code points. `\N{name}` is not ported (git never
/// writes it: it doubles every backslash of a name); it stays as written, as an unknown escape does.
fn unicode_escape(bytes: &[u8]) -> Result<Vec<u32>, GitError> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'\\' {
            out.push(u32::from(b));
            i += 1;
            continue;
        }
        let start = i;
        let Some(&code) = bytes.get(i + 1) else {
            return Err(unicode_escape_error(
                bytes,
                start,
                bytes.len(),
                "\\ at end of string",
            ));
        };
        i += 2;
        match code {
            b'\n' => {}
            b'\\' => out.push(u32::from(b'\\')),
            b'\'' => out.push(u32::from(b'\'')),
            b'"' => out.push(u32::from(b'"')),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(0x0a),
            b'r' => out.push(0x0d),
            b't' => out.push(0x09),
            b'v' => out.push(0x0b),
            b'0'..=b'7' => {
                let mut value = u32::from(code - b'0');
                let mut digits = 1;
                while digits < 3 {
                    match bytes.get(i) {
                        Some(&d @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(d - b'0');
                            i += 1;
                            digits += 1;
                        }
                        _ => break,
                    }
                }
                out.push(value);
            }
            b'x' | b'u' | b'U' => {
                let (count, what) = match code {
                    b'x' => (2, "truncated \\xXX escape"),
                    b'u' => (4, "truncated \\uXXXX escape"),
                    _ => (8, "truncated \\UXXXXXXXX escape"),
                };
                let mut value: u32 = 0;
                for _ in 0..count {
                    match bytes.get(i).and_then(|d| char::from(*d).to_digit(16)) {
                        Some(digit) => {
                            value = value.wrapping_mul(16).wrapping_add(digit);
                            i += 1;
                        }
                        None => return Err(unicode_escape_error(bytes, start, i, what)),
                    }
                }
                if value > 0x10_FFFF {
                    return Err(unicode_escape_error(
                        bytes,
                        start,
                        i,
                        "illegal Unicode character",
                    ));
                }
                out.push(value);
            }
            other => {
                out.push(u32::from(b'\\'));
                out.push(u32::from(other));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn diff(change_type: char, a_path: &str, b_path: &str) -> Diff {
        Diff {
            change_type,
            a_path: a_path.to_string(),
            b_path: b_path.to_string(),
        }
    }

    fn value_error(text: &str) -> GitError {
        GitError::Builtin(BuiltinError::ValueError(text.to_string()))
    }

    /// A repository value for a folder, as `store::discover` makes it for a plain checkout.
    fn repo_at(dir: &Path) -> Repo {
        Repo {
            git_dir: dir.join(".git"),
            common_dir: dir.join(".git"),
            working_tree_dir: Some(dir.to_path_buf()),
            working_dir: dir.to_path_buf(),
            bare: false,
            child_env: Vec::new(),
            helpers: Default::default(),
        }
    }

    #[test]
    fn test_raw_diff_entries_and_renames() {
        let stdout = b":100644 100644 1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 M\0a.py\0\
:000000 100644 0000000000000000000000000000000000000000 3333333333333333333333333333333333333333 A\0docs/new file.md\0\
:100644 000000 4444444444444444444444444444444444444444 0000000000000000000000000000000000000000 D\0gone.txt\0\
:100644 100644 5555555555555555555555555555555555555555 6666666666666666666666666666666666666666 R087\0old/name.py\0new/name.py\0\
:100644 120000 7777777777777777777777777777777777777777 8888888888888888888888888888888888888888 T\0link\0";
        assert_eq!(
            parse_raw_diff(stdout),
            vec![
                diff('M', "a.py", "a.py"),
                diff('A', "docs/new file.md", "docs/new file.md"),
                diff('D', "gone.txt", "gone.txt"),
                diff('R', "old/name.py", "new/name.py"),
                diff('T', "link", "link"),
            ]
        );
        assert_eq!(parse_raw_diff(b""), Vec::<Diff>::new());
        // A file name with a line feed: the stream is read line by line; each line drops what comes
        // before its first colon.
        let split = b":100644 100644 a b M\0one\ntwo.py\0:100644 100644 c d M\0three.py\0";
        assert_eq!(
            parse_raw_diff(split),
            vec![diff('M', "one", "one"), diff('M', "three.py", "three.py")]
        );
    }

    #[test]
    fn test_raw_diff_stops_at_bytes_that_are_not_utf8() {
        // One line with a bad byte: nothing is read, and the call still succeeds.
        let bad = b":100644 100644 a b M\0ok.py\0:100644 100644 a b M\0caf\xe9.py\0";
        assert_eq!(parse_raw_diff(bad), Vec::<Diff>::new());
        // The lines before the bad one stay.
        let stdout = b":100644 100644 a b M\0ok.py\0:100644 100644 a b A\0line\nfeed\xff.py\0";
        let (index, stop) = read_raw_diff(stdout);
        assert_eq!(
            index,
            vec![diff('M', "ok.py", "ok.py"), diff('A', "line", "line")]
        );
        assert_eq!(
            stop.as_deref(),
            Some("UnicodeDecodeError('utf-8', b'feed\\xff.py\\x00', 4, 5, 'invalid start byte')")
        );
        // A record git did not write whole ends the reader too.
        let (index, stop) = read_raw_diff(b":100644 100644 a\0x.py\0");
        assert_eq!(index, Vec::<Diff>::new());
        assert_eq!(
            stop.as_deref(),
            Some("ValueError('not enough values to unpack (expected 5, got 3)')")
        );
        let (_, stop) = read_raw_diff(b":100644 100644 a b R100\0only-one\0");
        assert_eq!(
            stop.as_deref(),
            Some("ValueError('not enough values to unpack (expected 2, got 1)')")
        );
    }

    #[test]
    fn test_untracked_names_are_unquoted() {
        let stdout = b"?? plain.txt\n M tracked.py\n?? \"sp\\303\\251cial \\\"q\\\".txt\"\n?? \"tab\\there\"\n?? dir/with space.md\n";
        assert_eq!(
            parse_untracked(stdout).unwrap(),
            vec![
                "plain.txt".to_string(),
                "sp\u{e9}cial \"q\".txt".to_string(),
                "tab\there".to_string(),
                "dir/with space.md".to_string(),
            ]
        );
        assert_eq!(parse_untracked(b"").unwrap(), Vec::<String>::new());
        // A name that is not UTF-8, quoted by git.
        assert_eq!(
            parse_untracked(b"?? \"\\377.txt\"\n"),
            Err(GitError::Builtin(BuiltinError::UnicodeDecodeError(
                "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
                    .to_string()
            )))
        );
        // The same name unquoted (core.quotePath off): the line itself cannot be decoded.
        assert_eq!(
            parse_untracked(b"?? \xff.txt\n"),
            Err(GitError::Builtin(BuiltinError::UnicodeDecodeError(
                "'utf-8' codec can't decode byte 0xff in position 3: invalid start byte"
                    .to_string()
            )))
        );
        // Non-ASCII text inside quotes (core.quotePath off and a quote in the name).
        assert_eq!(
            parse_untracked("?? \"a\u{e9}\u{e9}b\\\"\"\n".as_bytes()),
            Err(GitError::Builtin(BuiltinError::UnicodeEncodeError(
                "'ascii' codec can't encode characters in position 1-2: ordinal not in range(128)"
                    .to_string()
            )))
        );
        // The rules of the unicode_escape codec.
        assert_eq!(unquote_git_name("\\q").unwrap(), "\\q");
        assert_eq!(
            unquote_git_name("\\x4"),
            Err(GitError::Builtin(BuiltinError::UnicodeDecodeError(
                "'unicodeescape' codec can't decode bytes in position 0-2: truncated \\xXX escape"
                    .to_string()
            )))
        );
        assert_eq!(
            unquote_git_name("a\\"),
            Err(GitError::Builtin(BuiltinError::UnicodeDecodeError(
                "'unicodeescape' codec can't decode byte 0x5c in position 1: \\ at end of string"
                    .to_string()
            )))
        );
        assert_eq!(
            unquote_git_name("\\777"),
            Err(GitError::Builtin(BuiltinError::UnicodeEncodeError(
                "'latin-1' codec can't encode character '\\u01ff' in position 0: ordinal not in range(256)"
                    .to_string()
            )))
        );
    }

    #[test]
    fn test_object_header_texts() {
        let id = "eefc8c97c9753896f26e7df548585eed38eca7ee";
        assert_eq!(
            parse_object_header(format!("{id} commit 230\n").as_bytes(), "/w").unwrap(),
            ObjectHeader {
                hexsha: id.to_string(),
                kind: "commit".to_string(),
                size: 230
            }
        );
        assert_eq!(
            parse_object_header(format!("{id} tree 30").as_bytes(), "/w")
                .unwrap()
                .kind,
            "tree"
        );
        assert_eq!(
            parse_object_header(b"", "/w"),
            Err(value_error(
                "SHA is empty, possible dubious ownership in the repository at /w.\n            If this is unintended run:\n\n                      \"git config --global --add safe.directory /w\" "
            ))
        );
        assert_eq!(
            parse_object_header(b"abc missing\n", "/w"),
            Err(value_error(
                "SHA b'abc' could not be resolved, git returned: b'abc missing'"
            ))
        );
        assert_eq!(repr_bytes(b"it's"), "b\"it's\"");
        assert_eq!(repr_bytes(b"a\tb\x00\x7f\\"), "b'a\\tb\\x00\\x7f\\\\'");
        assert_eq!(object_repr("tag", id), format!("<git.TagObject \"{id}\">"));
        assert_eq!(object_repr("tree", id), format!("<git.Tree \"{id}\">"));
    }

    /// A program name no test shares, in a folder that does not exist.
    fn missing_program(case: &str) -> String {
        format!("/nonexistent-codewiki-git-test/{case}/git")
    }

    #[test]
    fn test_refresh_modes_without_a_git_program() {
        let _env = py::env::isolate();
        let bad = format!("Failed to initialize: {}", bad_git_text());
        assert!(bad.starts_with("Failed to initialize: Bad git executable.\n"));
        assert!(bad.ends_with("Example:\n    export GIT_PYTHON_REFRESH=quiet\n"));

        // Not set: the error mode; the check is made again at the next call.
        py::env::set("GIT_PYTHON_GIT_EXECUTABLE", &missing_program("raise"));
        py::env::remove("GIT_PYTHON_REFRESH");
        for _ in 0..2 {
            assert_eq!(
                ensure_git(),
                Err(GitError::Builtin(BuiltinError::ImportError(bad.clone())))
            );
        }
        py::env::set("GIT_PYTHON_REFRESH", "E");
        assert_eq!(
            ensure_git(),
            Err(GitError::Builtin(BuiltinError::ImportError(bad.clone())))
        );

        // A value none of the lists hold.
        py::env::set("GIT_PYTHON_GIT_EXECUTABLE", &missing_program("invalid"));
        py::env::set("GIT_PYTHON_REFRESH", "maybe");
        let invalid = "Failed to initialize: GIT_PYTHON_REFRESH environment variable has been set but it has been set with an invalid value.\n\nUse only the following values:\n    - quiet|q|silence|s|silent|none|n|0: for no message or exception\n    - warn|w|warning|log|l|1: for a warning message (logging level CRITICAL, displayed by default)\n    - error|e|exception|raise|r|2: for a raised exception\n";
        assert_eq!(
            ensure_git(),
            Err(GitError::Builtin(BuiltinError::ImportError(
                invalid.to_string()
            )))
        );

        // Quiet: the check passes, and `git` is the program from then on.
        py::env::set("GIT_PYTHON_GIT_EXECUTABLE", &missing_program("quiet"));
        py::env::set("GIT_PYTHON_REFRESH", "Quiet");
        assert_eq!(ensure_git(), Ok(()));
        assert_eq!(program(), "git");
        py::env::remove("GIT_PYTHON_REFRESH");
        assert_eq!(ensure_git(), Ok(()));

        // Warn: the text is logged once at CRITICAL on `git.cmd`, then as quiet.
        let capture = py::logging::capture();
        py::env::set("GIT_PYTHON_GIT_EXECUTABLE", &missing_program("warn"));
        py::env::set("GIT_PYTHON_REFRESH", "1");
        assert_eq!(ensure_git(), Ok(()));
        assert_eq!(ensure_git(), Ok(()));
        let records: Vec<_> = capture
            .records()
            .into_iter()
            .filter(|r| r.name == "git.cmd")
            .collect();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].levelno, py::logging::CRITICAL);
        assert_eq!(records[0].message, bad_git_text());
        assert_eq!(program(), "git");
    }

    #[test]
    fn test_missing_program_is_command_not_found() {
        let _env = py::env::isolate();
        let program = missing_program("not-found");
        py::env::set("GIT_PYTHON_GIT_EXECUTABLE", &program);
        let repo = repo_at(&py::env::getcwd());
        assert_eq!(
            run(&repo, &["status"], None, &[], Mode::Execute),
            Err(GitError::CommandNotFound {
                argv: vec![program.clone(), "status".to_string()],
                cause: format!(
                    "FileNotFoundError('[Errno 2] No such file or directory: '{program}'')"
                ),
            })
        );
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

    /// A temporary repository with the probes' settings; `None` when there is no git program.
    fn fixture() -> Option<(py::env::EnvGuard, PathBuf)> {
        py::fs::which("git")?;
        let env = py::env::isolate();
        let tmp = py::fs::mkdtemp("gp-program-").expect("temp folder");
        let home = tmp.join("home");
        py::fs::makedirs(&home, true).expect("home");
        for (name, _) in py::env::vars() {
            if name.starts_with("GIT_") {
                py::env::remove(&name);
            }
        }
        let gitconfig = home.join(".gitconfig");
        py::fs::write_bytes(
            &gitconfig,
            b"[user]\n\tname = Probe User\n\temail = probe@example.com\n",
        )
        .expect("config");
        py::env::set("HOME", &py::path::to_text(&home));
        py::env::set("XDG_CONFIG_HOME", &py::path::to_text(&home.join(".config")));
        py::env::set("GIT_CONFIG_NOSYSTEM", "1");
        py::env::set("GIT_CONFIG_GLOBAL", &py::path::to_text(&gitconfig));
        py::env::set("GIT_AUTHOR_DATE", "1700000000 +0000");
        py::env::set("GIT_COMMITTER_DATE", "1700000000 +0000");
        py::env::set("TZ", "UTC");
        let dir = tmp.join("repo");
        py::fs::makedirs(&dir, true).expect("repo folder");
        sh(&dir, &["init", "-q"]);
        Some((env, dir))
    }

    #[test]
    fn test_commands_on_a_real_repository() {
        let Some((_env, dir)) = fixture() else {
            return;
        };
        let repo = repo_at(&dir);
        assert_eq!(ensure_git(), Ok(()));
        py::fs::write_bytes(&dir.join("a.py"), b"x = 1\n").expect("write");
        py::fs::makedirs(&dir.join("pkg"), true).expect("pkg");
        py::fs::write_bytes(&dir.join("pkg/b.py"), b"y = 1\n").expect("write");
        assert_eq!(is_dirty(&repo, false), Ok(false));
        assert_eq!(is_dirty(&repo, true), Ok(true));
        assert_eq!(
            untracked_files(&repo),
            Ok(vec!["a.py".to_string(), "pkg/b.py".to_string()])
        );
        sh(&dir, &["add", "-A"]);
        assert_eq!(is_dirty(&repo, false), Ok(true));
        sh(&dir, &["commit", "-q", "-m", "one"]);
        let c1 = sh(&dir, &["rev-parse", "HEAD"]);
        assert_eq!(is_dirty(&repo, true), Ok(false));
        sh(&dir, &["mv", "pkg/b.py", "pkg/c.py"]);
        py::fs::write_bytes(&dir.join("a.py"), b"x = 2\n").expect("write");
        sh(&dir, &["commit", "-q", "-a", "-m", "two"]);
        let c2 = sh(&dir, &["rev-parse", "HEAD"]);

        assert_eq!(object_type(&repo, &c1), Ok("commit".to_string()));
        assert_eq!(commit_of_ref(&repo, &c2), Ok(c2.clone()));
        assert_eq!(rev_parse_commit(&repo, &c1.to_uppercase()), Ok(c1.clone()));
        assert_eq!(rev_parse_commit(&repo, "HEAD~1"), Ok(c1.clone()));
        assert_eq!(
            rev_parse_commit(&repo, "no-such-branch"),
            Err(GitError::BadName("no-such-branch".to_string()))
        );
        assert_eq!(
            rev_parse_commit(&repo, "--all"),
            Err(GitError::BadName("--all".to_string()))
        );
        let missing = "0123456789012345678901234567890123456789";
        assert_eq!(
            rev_parse_commit(&repo, missing),
            Err(value_error(&format!(
                "SHA b'{missing}' could not be resolved, git returned: b'{missing} missing'"
            )))
        );
        let tree = sh(&dir, &["rev-parse", "HEAD^{tree}"]);
        assert_eq!(
            rev_parse_commit(&repo, &tree),
            Err(value_error(&format!(
                "Cannot convert object <git.Tree \"{tree}\"> to type commit"
            )))
        );
        assert_eq!(
            commit_of_ref(&repo, &tree),
            Err(GitError::Builtin(BuiltinError::TypeError(format!(
                "Symbolic Reference pointed to object <git.Tree \"{tree}\">, commit was required"
            ))))
        );
        sh(&dir, &["tag", "-a", "-m", "release", "v1", &c1]);
        let tag = sh(&dir, &["rev-parse", "v1"]);
        assert_eq!(rev_parse_commit(&repo, &tag), Ok(c1.clone()));
        assert_eq!(commit_of_ref(&repo, &tag), Ok(c1.clone()));

        let args = [
            "diff-tree",
            &c1,
            &c2,
            "-r",
            "--abbrev=40",
            "--full-index",
            "-M",
            "--raw",
            "-z",
            "--no-color",
        ];
        assert_eq!(
            super::diff(&repo, &args),
            Ok(vec![
                diff('M', "a.py", "a.py"),
                diff('R', "pkg/b.py", "pkg/c.py")
            ])
        );
        let bad_args = ["diff-tree", &c1, missing, "-r", "--raw", "-z"];
        match super::diff(&repo, &bad_args) {
            Err(GitError::Command {
                argv,
                status,
                stdout,
                ..
            }) => {
                assert_eq!(argv[0], "git");
                assert_eq!(status, 128);
                assert_eq!(stdout, "");
            }
            other => panic!("expected a Command error, got {other:?}"),
        }
        match run(
            &repo,
            &["checkout", "no-such-branch"],
            None,
            &[],
            Mode::Execute,
        ) {
            Err(GitError::Command { stderr, status, .. }) => {
                assert_eq!(status, 1);
                assert!(!stderr.ends_with('\n'));
            }
            other => panic!("expected a Command error, got {other:?}"),
        }
        let _ = py::fs::rmtree(dir.parent().unwrap_or(&dir), true);
    }
}
