//! `codewiki/src/be/dependency_analyzer/analysis/cloning.py`: shallow clones of GitHub repositories,
//! and the child-program helper (`subprocess.run(.., capture_output=True)`) of this folder.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::deps::click;
use crate::py;
use crate::py::exceptions::{AnyError, BuiltinError, OsError, OsErrorClass};

/// `GIT_EXECUTABLE_PATH = shutil.which("git")`, found on first use.
pub static GIT_EXECUTABLE_PATH: LazyLock<Option<String>> = LazyLock::new(|| py::fs::which("git"));

/// `https://github.com/{owner}/{repo}` from a URL or `owner/repo`.
pub fn sanitize_github_url(github_url: &str) -> String {
    let mut url = py::text::strip(github_url);
    let mut protocol = "https://";
    if let Some(rest) = url.strip_prefix("https://") {
        url = rest;
    } else if let Some(rest) = url.strip_prefix("http://") {
        url = rest;
        protocol = "http://";
    }
    if let Some(rest) = url.strip_prefix("www.") {
        url = rest;
    }
    let (owner, repo) = if url.starts_with("github.com/") {
        let parts: Vec<&str> = url.split('/').collect();
        if parts.len() >= 3 {
            (parts[1], parts[2])
        } else {
            return github_url.to_string();
        }
    } else if url.contains('/') && !url.starts_with("github.com") {
        let parts: Vec<&str> = url.split('/').collect();
        if parts.len() >= 2 {
            (parts[0], parts[1])
        } else {
            return github_url.to_string();
        }
    } else {
        return github_url.to_string();
    };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    format!("{protocol}github.com/{owner}/{repo}")
}

/// `os.path.exists(path)`
fn exists(path: &str) -> bool {
    std::fs::metadata(py::env::absolute(&py::path::from_text(path))).is_ok()
}

/// A run of git whose failure the source swallows (`except Exception: pass`).
fn run_ignored(args: &[String]) {
    if let Ok(done) = run_captured(args, None) {
        // text=True decodes both outputs; a decode error is swallowed too.
        let _ = py::text::decode_utf8(&done.stdout, py::text::Errors::Strict);
    }
}

/// The Windows steps after the clone: sparse checkout without two paths Windows cannot hold.
fn windows_sparse_checkout(git: &str, temp_dir: &str) -> Result<(), AnyError> {
    run_ignored(&[
        git.to_string(),
        "-C".into(),
        temp_dir.to_string(),
        "config".into(),
        "core.sparseCheckout".into(),
        "true".into(),
    ]);
    let sparse = py::path::join(temp_dir, &[".git", "info", "sparse-checkout"]);
    py::fs::makedirs(&py::path::from_text(&py::path::dirname(&sparse)), true)?;
    py::fs::write_text(
        &py::path::from_text(&sparse),
        "*\n!**/tests/**/CvnF9nAXfESwhrtdkjGhX2wAkKHzwr8N2rjExPK8eZYS/**\n\
         !**/0x0000000000000000000000000000000000000000000000000000000000000002/**\n",
    )?;
    run_ignored(&[
        git.to_string(),
        "-C".into(),
        temp_dir.to_string(),
        "read-tree".into(),
        "-m".into(),
        "-u".into(),
        "HEAD".into(),
    ]);
    Ok(())
}

/// A shallow clone into a new `gitprobe_` temp folder; returns its path.
pub fn clone_repository(github_url: &str) -> Result<String, AnyError> {
    let git = match GIT_EXECUTABLE_PATH.as_deref() {
        Some(git) if !git.is_empty() => git.to_string(),
        _ => return Err(BuiltinError::RuntimeError(
            "Git executable not found. Please install Git and ensure it is in the system's PATH."
                .into(),
        )
        .into()),
    };
    let sanitized_url = sanitize_github_url(github_url);
    let temp_dir = py::path::to_text(&py::fs::mkdtemp("gitprobe_")?);

    if cfg!(windows) {
        run_ignored(&[
            git.clone(),
            "config".into(),
            "--global".into(),
            "core.longpaths".into(),
            "true".into(),
        ]);
    }

    let args = vec![
        git.clone(),
        "clone".to_string(),
        "--depth".to_string(),
        "1".to_string(),
        "--filter=blob:none".to_string(),
        sanitized_url,
        temp_dir.clone(),
    ];
    match run_captured(&args, Some(Duration::from_secs(300))) {
        Ok(done) => {
            // text=True: both outputs are decoded before the exit code is checked.
            py::text::decode_utf8(&done.stdout, py::text::Errors::Strict)?;
            let stderr = universal(py::text::decode_utf8(
                &done.stderr,
                py::text::Errors::Strict,
            )?);
            if done.returncode != 0 {
                if exists(&temp_dir) {
                    cleanup_repository_safe(&temp_dir);
                }
                return Err(BuiltinError::RuntimeError(format!(
                    "Failed to clone repository: {stderr}"
                ))
                .into());
            }
        }
        Err(RunError::Timeout { .. }) => {
            if exists(&temp_dir) {
                cleanup_repository_safe(&temp_dir);
            }
            return Err(BuiltinError::RuntimeError(
                "Repository cloning timed out after 5 minutes. The repository may be too large or network is slow."
                    .into(),
            )
            .into());
        }
        Err(RunError::Os(e)) if e.class == OsErrorClass::FileNotFoundError => {
            if exists(&temp_dir) {
                cleanup_repository_safe(&temp_dir);
            }
            return Err(BuiltinError::RuntimeError(format!(
                "Git executable not found at '{git}'. Please ensure Git is installed and the path is correct."
            ))
            .into());
        }
        Err(RunError::Os(e)) => return Err(e.into()),
    }

    if cfg!(windows) {
        let _ = windows_sparse_checkout(&git, &temp_dir);
    }
    Ok(temp_dir)
}

/// Universal newlines of a text-mode read.
fn universal(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

/// `os.chmod(path, stat.S_IWRITE)`: mode 0o200 on Unix, the read-only flag cleared elsewhere.
fn chmod_write_only(path: &Path) -> Result<(), OsError> {
    let target = py::env::absolute(path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o200))
            .map_err(|e| OsError::from_io(&e, Some(path)))
    }
    #[cfg(not(unix))]
    {
        let meta = std::fs::metadata(&target).map_err(|e| OsError::from_io(&e, Some(path)))?;
        let mut perms = meta.permissions();
        perms.set_readonly(false);
        std::fs::set_permissions(&target, perms).map_err(|e| OsError::from_io(&e, Some(path)))
    }
}

/// Every folder and (existing) file under `repo_dir` made writable, as the source's `os.walk` loop.
fn make_tree_writable(repo_dir: &str) -> Result<(), OsError> {
    let mut failure: Option<OsError> = None;
    py::fs::walk(
        &py::path::from_text(repo_dir),
        false,
        &mut |root, dirs, files| {
            if failure.is_some() {
                dirs.clear();
                return;
            }
            let root_text = py::path::to_text(root);
            for dir in dirs.iter() {
                if let Err(e) =
                    chmod_write_only(&py::path::from_text(&py::path::join(&root_text, &[dir])))
                {
                    failure = Some(e);
                    dirs.clear();
                    return;
                }
            }
            for file in files {
                let file_path = py::path::join(&root_text, &[file]);
                if exists(&file_path) {
                    if let Err(e) = chmod_write_only(&py::path::from_text(&file_path)) {
                        failure = Some(e);
                        dirs.clear();
                        return;
                    }
                }
            }
        },
    );
    match failure {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// `shutil.rmtree(repo_dir)`; on Windows read-only entries are made writable (the source's
/// `onerror` handler) before the removal.
fn remove_tree(repo_dir: &str) -> Result<(), OsError> {
    let path = py::path::from_text(repo_dir);
    if cfg!(windows) && py::fs::rmtree(&path, false).is_err() {
        make_tree_writable(repo_dir)?;
    }
    py::fs::rmtree(&path, false)
}

/// Removes the folder; `true` when it existed and is gone. Never fails.
pub fn cleanup_repository_safe(repo_dir: &str) -> bool {
    let first = if exists(repo_dir) {
        remove_tree(repo_dir).map(|_| true)
    } else {
        Ok(false)
    };
    match first {
        Ok(done) => done,
        Err(e) if e.class == OsErrorClass::PermissionError => {
            std::thread::sleep(Duration::from_secs(1));
            let retry = if exists(repo_dir) {
                make_tree_writable(repo_dir)
                    .and_then(|_| py::fs::rmtree(&py::path::from_text(repo_dir), false))
            } else {
                Ok(())
            };
            match retry {
                Ok(()) => true,
                Err(retry_e) => {
                    click::echo(&format!(
                        "⚠️ Warning: Failed to cleanup {repo_dir} after retry: {retry_e}"
                    ));
                    false
                }
            }
        }
        Err(e) => {
            click::echo(&format!("⚠️ Warning: Failed to cleanup {repo_dir}: {e}"));
            false
        }
    }
}

/// `cleanup_repository_safe`.
pub fn cleanup_repository(repo_dir: &str) -> bool {
    cleanup_repository_safe(repo_dir)
}

/// `{"owner", "name", "full_name", "url"}` from the last two parts of the URL.
pub fn parse_github_url(github_url: &str) -> Map<String, Value> {
    let parts: Vec<&str> = py::text::rstrip_chars(github_url, "/").split('/').collect();
    let (owner, name, full_name) = if parts.len() >= 2 {
        let owner = parts[parts.len() - 2].to_string();
        let name = parts[parts.len() - 1].replace(".git", "");
        let full_name = format!("{owner}/{name}");
        (owner, name, full_name)
    } else {
        (
            "unknown".to_string(),
            "unknown".to_string(),
            "unknown".to_string(),
        )
    };
    let mut out = Map::new();
    out.insert("owner".into(), Value::String(owner));
    out.insert("name".into(), Value::String(name));
    out.insert("full_name".into(), Value::String(full_name));
    out.insert("url".into(), Value::String(github_url.to_string()));
    out
}

/// (crate) What `subprocess.run(.., capture_output=True, stdin=DEVNULL, timeout=..)` gives.
#[derive(Debug, Clone)]
pub(crate) struct CompletedProcess {
    pub returncode: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// (crate) Why a run failed.
#[derive(Debug)]
pub(crate) enum RunError {
    Timeout { args: Vec<String>, seconds: u64 },
    Os(OsError),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Timeout { args, seconds } => write!(
                f,
                "Command '{}' timed out after {} seconds",
                py::fmt::repr_str_list(args),
                seconds
            ),
            RunError::Os(e) => write!(f, "{e}"),
        }
    }
}

/// Reads one output pipe to its end on a thread of its own.
fn read_on_side<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut out);
        }
        out
    })
}

/// The exit code as `subprocess` gives it: the code, or minus the signal that ended the child.
fn returncode(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return -signal;
        }
    }
    -1
}

/// (crate) Runs `args[0]` with the rest, stdin closed, both outputs read on the side.
pub(crate) fn run_captured(
    args: &[String],
    timeout: Option<Duration>,
) -> Result<CompletedProcess, RunError> {
    let program = args.first().map(String::as_str).unwrap_or("");
    let mut command = Command::new(py::path::from_text(program));
    command.args(args.iter().skip(1).map(|a| py::path::from_text(a)));
    py::env::apply_to(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| RunError::Os(OsError::from_io(&e, Some(&py::path::from_text(program)))))?;
    let stdout = read_on_side(child.stdout.take());
    let stderr = read_on_side(child.stderr.take());
    let deadline = timeout.map(|t| Instant::now() + t);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Os(OsError::from_io(&e, None)));
            }
        }
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Timeout {
                    args: args.to_vec(),
                    seconds: timeout.map(|t| t.as_secs()).unwrap_or(0),
                });
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    Ok(CompletedProcess {
        returncode: returncode(status),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// `signal.Signals(n)` as `repr` writes it (Linux numbers).
fn signal_repr(signal: i32) -> Option<String> {
    const NAMES: [&str; 31] = [
        "SIGHUP",
        "SIGINT",
        "SIGQUIT",
        "SIGILL",
        "SIGTRAP",
        "SIGABRT",
        "SIGBUS",
        "SIGFPE",
        "SIGKILL",
        "SIGUSR1",
        "SIGSEGV",
        "SIGUSR2",
        "SIGPIPE",
        "SIGALRM",
        "SIGTERM",
        "SIGSTKFLT",
        "SIGCHLD",
        "SIGCONT",
        "SIGSTOP",
        "SIGTSTP",
        "SIGTTIN",
        "SIGTTOU",
        "SIGURG",
        "SIGXCPU",
        "SIGXFSZ",
        "SIGVTALRM",
        "SIGPROF",
        "SIGWINCH",
        "SIGIO",
        "SIGPWR",
        "SIGSYS",
    ];
    let index = usize::try_from(signal).ok()?.checked_sub(1)?;
    NAMES
        .get(index)
        .map(|name| format!("<Signals.{name}: {signal}>"))
}

/// (crate) `str(CalledProcessError)`.
pub(crate) fn called_process_error_text(args: &[String], returncode: i32) -> String {
    let cmd = py::fmt::repr_str_list(args);
    if returncode < 0 {
        match signal_repr(-returncode) {
            Some(signal) => format!("Command '{cmd}' died with {signal}."),
            None => format!("Command '{cmd}' died with unknown signal {}.", -returncode),
        }
    } else {
        format!("Command '{cmd}' returned non-zero exit status {returncode}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_github_url() {
        let cases = [
            (
                "https://github.com/owner/repo",
                "https://github.com/owner/repo",
            ),
            (
                "https://github.com/owner/repo.git",
                "https://github.com/owner/repo",
            ),
            (
                "http://www.github.com/owner/repo/tree/main",
                "http://github.com/owner/repo",
            ),
            (
                "  github.com/owner/repo.git  ",
                "https://github.com/owner/repo",
            ),
            ("owner/repo", "https://github.com/owner/repo"),
            ("owner/repo/extra", "https://github.com/owner/repo"),
            ("https://github.com/owner", "https://github.com/owner"),
            (" github.com/owner ", " github.com/owner "),
            ("repo", "repo"),
            ("github.comowner/repo", "github.comowner/repo"),
        ];
        for (input, expected) in cases {
            assert_eq!(sanitize_github_url(input), expected, "{input:?}");
        }
    }

    #[test]
    fn test_parse_github_url() {
        let info = parse_github_url("https://github.com/owner/my.git.repo.git/");
        assert_eq!(
            Value::Object(info),
            serde_json::json!({
                "owner": "owner",
                "name": "my.repo",
                "full_name": "owner/my.repo",
                "url": "https://github.com/owner/my.git.repo.git/",
            })
        );
        let unknown = parse_github_url("repo");
        assert_eq!(
            Value::Object(unknown),
            serde_json::json!({
                "owner": "unknown",
                "name": "unknown",
                "full_name": "unknown",
                "url": "repo",
            })
        );
        let keys: Vec<String> = parse_github_url("a/b").keys().cloned().collect();
        assert_eq!(keys, ["owner", "name", "full_name", "url"]);
    }

    #[test]
    fn test_called_process_error_text() {
        let args = vec!["git".to_string(), "status".to_string()];
        assert_eq!(
            called_process_error_text(&args, 128),
            "Command '['git', 'status']' returned non-zero exit status 128."
        );
        assert_eq!(
            called_process_error_text(&args, -9),
            "Command '['git', 'status']' died with <Signals.SIGKILL: 9>."
        );
        let timeout = RunError::Timeout { args, seconds: 10 };
        assert_eq!(
            timeout.to_string(),
            "Command '['git', 'status']' timed out after 10 seconds"
        );
    }

    #[test]
    fn test_run_captured_missing_program_is_file_not_found() {
        let args = vec!["/nonexistent/codewiki-no-such-program".to_string()];
        match run_captured(&args, Some(Duration::from_secs(5))) {
            Err(RunError::Os(e)) => {
                assert_eq!(e.class, OsErrorClass::FileNotFoundError);
                assert_eq!(
                    e.to_string(),
                    "[Errno 2] No such file or directory: '/nonexistent/codewiki-no-such-program'"
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}
