//! One run of a child program (subprocess.Popen as caw uses it), and the list of running children.
//!
//! Python: `Popen(cmd, stdin=PIPE, stdout=PIPE, stderr=PIPE, text=True)`, the prompt written and stdin
//! closed, `for line in proc.stdout` (UTF-8, strict, universal newlines), `proc.stderr.read()`,
//! `proc.wait()`; on any exception `proc.kill(); proc.wait(); raise`; the child is in the module's
//! `_active_processes` set while it runs, which `_cleanup_processes` (atexit) kills.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use crate::deps::caw::CawError;
use crate::py::exceptions::OsError;
use crate::py::text::{decode_utf8, encode_utf8, Errors};

pub struct RunOptions<'a> {
    /// The RuntimeError text when the program is not on PATH.
    pub not_found: &'a str,
    /// codex: a broken pipe while the prompt is written is not an error by itself.
    pub ignore_broken_pipe: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CliExit {
    pub returncode: i32,
    pub stderr: String,
}

/// One child in the list: who started it (the test, or the program) and the child itself.
struct Running {
    id: u64,
    context: u64,
    child: Arc<Mutex<Child>>,
}

/// `_active_processes`: the children that run now.
static CHILDREN: LazyLock<Mutex<Vec<Running>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static NEXT_CHILD: AtomicU64 = AtomicU64::new(1);

/// `atexit.register(_cleanup_processes)` stands for the Ctrl-C clean-up given to `crate::interrupt`. It is
/// registered once per context (the program has one; each test has its own, so a test's simulated Ctrl-C
/// kills its own children) and kept for the life of the process.
static REGISTERED: LazyLock<Mutex<(HashSet<u64>, Vec<crate::interrupt::CleanupGuard>)>> =
    LazyLock::new(|| Mutex::new((HashSet::new(), Vec::new())));

/// An exception Python lets through caw unchanged (`CawError::Other`).
fn other<E: crate::py::exceptions::PyException>(error: E) -> CawError {
    CawError::Other(Box::new(error))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The list is plain data: a panic elsewhere while it was held leaves it usable.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The identity of the calling test (or of the program), as `crate::interrupt` counts it.
fn context_id() -> u64 {
    crate::py::patch::current_store().id()
}

fn register_cleanup(context: u64) {
    let mut registered = lock(&REGISTERED);
    if registered.0.insert(context) {
        let guard = crate::interrupt::on_interrupt(Arc::new(move || kill_children(Some(context))));
        registered.1.push(guard);
    }
}

/// Kills the children of `context` (all of them when None). A child that already ended is no error.
fn kill_children(context: Option<u64>) {
    let children: Vec<Arc<Mutex<Child>>> = lock(&CHILDREN)
        .iter()
        .filter(|running| context.is_none_or(|wanted| wanted == running.context))
        .map(|running| running.child.clone())
        .collect();
    for child in children {
        let _ = lock(&child).kill();
    }
}

/// Takes the child out of the list when the run ends, whatever the way out.
struct ListEntry {
    id: u64,
}

impl Drop for ListEntry {
    fn drop(&mut self) {
        lock(&CHILDREN).retain(|running| running.id != self.id);
    }
}

/// `proc.wait()`. The child's lock is held only for each look, so `cleanup_processes` can kill a child
/// that is waited for.
fn wait_child(child: &Mutex<Child>) -> Result<ExitStatus, OsError> {
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(status) = lock(child)
            .try_wait()
            .map_err(|e| OsError::from_io(&e, None))?
        {
            return Ok(status);
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(50));
    }
}

/// `proc.kill(); proc.wait()` on the way out of an error.
fn kill_and_wait(child: &Mutex<Child>) {
    let _ = lock(child).kill();
    let _ = wait_child(child);
}

/// Popen's `returncode`: the exit code, or `-N` for a child ended by signal N.
fn returncode(status: ExitStatus) -> i32 {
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

/// Text mode's universal newlines on decoded text: `\r\n` and `\r` become `\n`.
fn translate_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The next line of the child's stdout as raw bytes, with its line end (`\n`, `\r\n` or `\r`), as the
/// universal-newline reader cuts it; None at the end of the stream.
fn read_raw_line(reader: &mut BufReader<ChildStdout>) -> Result<Option<Vec<u8>>, OsError> {
    let mut line = Vec::new();
    loop {
        let buffer = match reader.fill_buf() {
            Ok(buffer) => buffer,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(OsError::from_io(&e, None)),
        };
        if buffer.is_empty() {
            return Ok(if line.is_empty() { None } else { Some(line) });
        }
        match buffer.iter().position(|&b| b == b'\n' || b == b'\r') {
            Some(at) => {
                let end = buffer[at];
                line.extend_from_slice(&buffer[..=at]);
                reader.consume(at + 1);
                if end == b'\r' {
                    // A `\r` may be the first half of `\r\n`: look at the next byte.
                    let next = loop {
                        match reader.fill_buf() {
                            Ok(buffer) => break buffer.first().copied(),
                            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                            Err(e) => return Err(OsError::from_io(&e, None)),
                        }
                    };
                    if next == Some(b'\n') {
                        line.push(b'\n');
                        reader.consume(1);
                    }
                }
                return Ok(Some(line));
            }
            None => {
                let taken = buffer.len();
                line.extend_from_slice(buffer);
                reader.consume(taken);
            }
        }
    }
}

/// One line of text without its line end: decoded strictly (the bad byte is the UnicodeDecodeError, as
/// Python's text-mode reader raises it), the line end cut off.
fn decode_line(raw: &[u8]) -> Result<String, CawError> {
    let text = decode_utf8(raw, Errors::Strict).map_err(other)?;
    let body = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .or_else(|| text.strip_suffix('\r'))
        .unwrap_or(&text);
    Ok(body.to_string())
}

/// The part of a run that can fail once the child is started; the caller kills the child on any Err.
fn talk(
    child: &Mutex<Child>,
    stdin_text: &str,
    options: &RunOptions<'_>,
    on_line: &mut dyn FnMut(&str) -> Result<(), CawError>,
) -> Result<CliExit, CawError> {
    let (stdin, stdout, stderr) = {
        let mut guard = lock(child);
        (guard.stdin.take(), guard.stdout.take(), guard.stderr.take())
    };

    // stderr is read on a helper thread: Python reads it after stdout, which gives the same text; a thread
    // also keeps a child that fills the stderr pipe from blocking.
    let stderr_reader = stderr.map(|mut pipe| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).map(|_| bytes)
        })
    });

    // `proc.stdin.write(message); proc.stdin.close()`.
    let bytes = encode_utf8(stdin_text).map_err(other)?;
    if let Some(mut pipe) = stdin {
        let written = pipe.write_all(&bytes).and_then(|()| pipe.flush());
        drop(pipe);
        if let Err(e) = written {
            let broken = e.kind() == ErrorKind::BrokenPipe;
            if !(broken && options.ignore_broken_pipe) {
                return Err(other(OsError::from_io(&e, None)));
            }
        }
    }

    // `for line in proc.stdout`: each line as it comes, without its line end.
    if let Some(pipe) = stdout {
        let mut reader = BufReader::new(pipe);
        while let Some(raw) = read_raw_line(&mut reader).map_err(other)? {
            let line = decode_line(&raw)?;
            on_line(&line)?;
        }
    }

    // `proc.stderr.read()`.
    let stderr_text = match stderr_reader {
        Some(handle) => match handle.join() {
            Ok(Ok(bytes)) => {
                translate_newlines(&decode_utf8(&bytes, Errors::Strict).map_err(other)?)
            }
            Ok(Err(e)) => return Err(other(OsError::from_io(&e, None))),
            Err(panic) => std::panic::resume_unwind(panic),
        },
        None => String::new(),
    };

    let status = wait_child(child).map_err(other)?;
    Ok(CliExit {
        returncode: returncode(status),
        stderr: stderr_text,
    })
}

/// Starts `argv` (environment and folder from `py::env::apply_to`), keeps it in the list of running
/// children, writes `stdin_text` and closes stdin, gives each stdout line to `on_line` as it comes (without
/// its line end; text is UTF-8, strict, with universal newlines), then gives stderr and the exit code (a
/// child ended by signal N: `-N`). Any Err (of `on_line`, of a read, of the write) kills the child, waits
/// for it and is returned. The child leaves the list in every case.
pub fn run_cli(
    argv: &[String],
    stdin_text: &str,
    options: &RunOptions<'_>,
    on_line: &mut dyn FnMut(&str) -> Result<(), CawError>,
) -> Result<CliExit, CawError> {
    let Some(program) = argv.first() else {
        return Err(other(crate::py::exceptions::BuiltinError::IndexError(
            "list index out of range".to_string(),
        )));
    };
    let mut command = Command::new(crate::py::path::from_text(program));
    command
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::py::env::apply_to(&mut command);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(CawError::Runtime(options.not_found.to_string()));
        }
        Err(e) => {
            let path = crate::py::path::from_text(program);
            return Err(other(OsError::from_io(&e, Some(&path))));
        }
    };

    // `_register_process(proc)`.
    let context = context_id();
    register_cleanup(context);
    let child = Arc::new(Mutex::new(child));
    let id = NEXT_CHILD.fetch_add(1, Ordering::Relaxed);
    lock(&CHILDREN).push(Running {
        id,
        context,
        child: child.clone(),
    });
    // `finally: _unregister_process(proc)`.
    let _entry = ListEntry { id };

    let result = talk(&child, stdin_text, options, on_line);
    if result.is_err() {
        kill_and_wait(&child);
    }
    result
}

/// `_cleanup_processes` (Python's atexit hook, and the Ctrl-C clean-up given to
/// `crate::interrupt::on_interrupt` at the first spawn): kills every child still in the list.
pub fn cleanup_processes() {
    kill_children(None);
}

/// Tests: the number of children in the list that the calling test (or the program) started.
pub fn active_process_count() -> usize {
    let context = context_id();
    lock(&CHILDREN)
        .iter()
        .filter(|running| running.context == context)
        .count()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["sh".to_string(), "-c".to_string(), script.to_string()]
    }

    const CLAUDE: RunOptions<'static> = RunOptions {
        not_found: "claude CLI not found",
        ignore_broken_pipe: false,
    };

    #[test]
    fn test_run_cli_lines_stderr_and_code() {
        let script = r#"read -r first; printf 'got %s\n' "$first"; printf 'a\r\nb\rc\n\nlast'; printf 'oops\r\n' >&2; exit 3"#;
        let mut lines = Vec::new();
        let exit = run_cli(&sh(script), "hello\nworld", &CLAUDE, &mut |line| {
            lines.push(line.to_string());
            Ok(())
        })
        .expect("runs");
        assert_eq!(lines, ["got hello", "a", "b", "c", "", "last"]);
        assert_eq!(
            exit,
            CliExit {
                returncode: 3,
                stderr: "oops\n".to_string()
            }
        );
        assert_eq!(active_process_count(), 0);
    }

    #[test]
    fn test_run_cli_not_found() {
        let argv = vec!["caw-no-such-program-here".to_string()];
        let err = run_cli(&argv, "", &CLAUDE, &mut |_| Ok(())).unwrap_err();
        assert!(matches!(err, CawError::Runtime(ref text) if text == "claude CLI not found"));
    }

    #[test]
    fn test_run_cli_error_kills_child() {
        // The child would run for a minute; the Err of the first line ends it at once.
        let started = std::time::Instant::now();
        let err = run_cli(
            &sh("echo first; sleep 60; echo never"),
            "",
            &CLAUDE,
            &mut |line| Err(CawError::Runtime(format!("stop at {line}"))),
        )
        .unwrap_err();
        assert!(matches!(err, CawError::Runtime(ref text) if text == "stop at first"));
        assert!(started.elapsed() < Duration::from_secs(30));
        assert_eq!(active_process_count(), 0);
    }

    #[test]
    fn test_run_cli_signal_and_bad_utf8() {
        let exit = run_cli(&sh("kill -9 $$"), "", &CLAUDE, &mut |_| Ok(())).expect("runs");
        assert_eq!(exit.returncode, -9);
        let err = run_cli(&sh(r"printf 'ok\n\377\n'"), "", &CLAUDE, &mut |_| Ok(())).unwrap_err();
        assert!(matches!(
            err,
            CawError::Other(ref inner) if inner.class_name() == "UnicodeDecodeError"
        ));
    }

    #[test]
    fn test_run_cli_child_in_list_while_running() {
        let mut seen = 0;
        run_cli(&sh("echo one"), "", &CLAUDE, &mut |_| {
            seen = active_process_count();
            Ok(())
        })
        .expect("runs");
        assert_eq!(seen, 1);
        assert_eq!(active_process_count(), 0);
    }
}
