//! Token counting, `is_complex_module` and the Mermaid check (source `codewiki/src/be/utils.py`).

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use crate::analysis::models::core::Node;
use crate::deps::mermaid::Mermaid;
use crate::deps::requests::{ReqwestTransport, Transport};
use crate::deps::tiktoken::{self, TiktokenError};
use crate::docgen::mermaid_support::{
    is_parse_error, mermaid_blocks, quote_flowchart_labels, DiagramResult, MermaidReport,
};
use crate::py::exceptions::{AnyError, BuiltinError, OsError};
use crate::py::logging::Logger;
use crate::py::patch::Patch;
use crate::py::re::{self, Pattern};
use crate::py::text::{self, Errors};

/// A boxed future the seams give back; `Send`, because the MCP server and caw's tool server await the
/// checks on multi-thread runtimes.
pub type SendFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// `logging.getLogger(__name__)` of utils.py.
static LOGGER: Logger = Logger::new("codewiki.src.be.utils");

// ---- tokens and modules

/// `enc` (`tiktoken.encoding_for_model("gpt-4")`): the facade's one encoding.
pub fn enc() -> Result<&'static tiktoken::Encoding, BuiltinError> {
    tiktoken::encoding_for_model("gpt-4").map_err(TiktokenError::into_builtin)
}

/// `len(enc.encode(text, disallowed_special=()))`: special tokens in the text count as plain text.
pub fn count_tokens(text: &str) -> Result<usize, BuiltinError> {
    tiktoken::count_tokens(text).map_err(TiktokenError::into_builtin)
}

/// True when the core components found in `components` lie in more than one file (`Node::file_path`);
/// ids not in the map are skipped.
pub fn is_complex_module(
    components: &indexmap::IndexMap<String, Node>,
    core_component_ids: &[String],
) -> bool {
    let files: HashSet<&str> = core_component_ids
        .iter()
        .filter_map(|id| components.get(id))
        .map(|node| node.file_path.as_str())
        .collect();
    files.len() > 1
}

/// `_main_loop`: the runtime of the main loop, kept by `set_main_loop`. Nothing reads it: its only
/// reader in Python is the dropped local parser step.
static MAIN_LOOP: Mutex<Option<tokio::runtime::Handle>> = Mutex::new(None);

/// `set_main_loop(loop)`: keeps the runtime handle of the main loop. The caw backend calls it at the
/// start of an agent run.
pub fn set_main_loop(handle: tokio::runtime::Handle) {
    let mut main_loop = MAIN_LOOP
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *main_loop = Some(handle);
}

// ---- the checks a caller uses (all futures are Send; none of them fails)

/// `line (\d+)`: the parser's line numbers in a message.
static LINE_NUMBER: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"line (\d+)", re::NONE));
/// The parse errors a label repair can fix.
static REPAIRABLE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r#"got ['"]?(?:PS|PE|SQS|SQE|DIAMOND_START|DIAMOND_STOP)\b"#,
        re::NONE,
    )
});

/// `await _validate_diagram(content)`: the test's replacement when one is set, else the real check.
async fn check_diagram(diagram_content: String) -> DiagramResult {
    match VALIDATE_DIAGRAM.get() {
        Some(fake) => fake(diagram_content).await,
        None => validate_diagram(diagram_content).await,
    }
}

/// Checks every Mermaid block of a Markdown text through `VALIDATE_DIAGRAM`, in order. With `repair`, a
/// closed block that is invalid with a `got PS|PE|SQS|SQE|DIAMOND_START|DIAMOND_STOP` message is quoted
/// by `quote_flowchart_labels` and checked again: only a `valid` second check is put into `content` (and
/// listed in `repairs`); an `unavailable` one is listed in `unavailable`. Python's default: `repair = false`.
pub async fn validate_mermaid_content(content: &str, repair: bool) -> MermaidReport {
    let mut report = MermaidReport::new(content);
    // (start, end, replacement): code point offsets of the body in `content`.
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    for (number, block) in mermaid_blocks(content)
        .into_iter()
        .enumerate()
        .map(|(n, b)| (n + 1, b))
    {
        report.diagrams += 1;
        let mut result = check_diagram(block.content.clone()).await;
        if repair
            && block.closed
            && result.status == "invalid"
            && REPAIRABLE.search(&result.message).is_some()
        {
            let (candidate, changes) = quote_flowchart_labels(&block.content);
            if !changes.is_empty() {
                let checked = check_diagram(candidate.clone()).await;
                if checked.status == "valid" {
                    replacements.push((block.start, block.end, candidate));
                    report.repairs.extend(changes.iter().map(|(old, new)| {
                        format!(
                            "Diagram {number} (fence line {}): {old} -> {new}",
                            block.line
                        )
                    }));
                    result = checked;
                } else if checked.status == "unavailable" {
                    report.unavailable.push(diagram_message(
                        &format!(
                            "repair not saved; revalidation unavailable: {}",
                            checked.message
                        ),
                        number,
                        block.line,
                    ));
                }
            }
        }
        if result.status == "invalid" {
            report
                .errors
                .push(diagram_message(&result.message, number, block.line));
        } else if result.status == "unavailable" {
            report
                .unavailable
                .push(diagram_message(&result.message, number, block.line));
        }
    }
    // From the last to the first, so that the offsets of the earlier blocks stay right.
    for (start, end, replacement) in replacements.into_iter().rev() {
        let from = text::byte_offset(&report.content, start);
        let to = text::byte_offset(&report.content, end);
        report.content.replace_range(from..to, &replacement);
    }
    report
}

/// errno EBADF (the same number on every Unix).
const EBADF: i32 = 9;
/// errno ELOOP: 40 on Linux, 62 on macOS and the BSDs.
const ELOOP: i32 = if cfg!(any(target_os = "linux", target_os = "android")) {
    40
} else {
    62
};

/// `Path(p).exists()`: false for a missing file (and the other errors Python's `exists` ignores:
/// ENOTDIR, EBADF, ELOOP, a name Python refuses); any other error of `stat` is raised.
fn path_exists(path: &Path) -> Result<bool, OsError> {
    match std::fs::metadata(crate::py::env::absolute(path)) {
        Ok(_) => Ok(true),
        Err(e) => {
            let ignored = matches!(
                e.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotADirectory
                    | std::io::ErrorKind::InvalidInput
            ) || matches!(e.raw_os_error(), Some(n) if n == EBADF || n == ELOOP);
            if ignored {
                Ok(false)
            } else {
                Err(OsError::from_io(&e, Some(path)))
            }
        }
    }
}

/// `_validate_mermaid_file`: the file forms of the check. Bytes in, bytes out: no newline change.
async fn validate_mermaid_file(md_file_path: &str, relative_path: &str, repair: bool) -> String {
    // `Path(md_file_path)`: its text is normalised as pathlib does (`""` is `.`), which the texts of
    // the OS errors show.
    let file_path: PathBuf = crate::py::path::from_text(&crate::py::path::pure(md_file_path));
    let outcome: Result<String, AnyError> = async {
        if !path_exists(&file_path)? {
            return Ok(format!("Error: File '{md_file_path}' does not exist"));
        }
        let original = crate::py::fs::read_bytes(&file_path)?;
        let decoded = text::decode_utf8(&original, Errors::Strict)?;
        let report = validate_mermaid_content(&decoded, repair).await;
        // The content came from a strict decode, so its UTF-8 bytes are what Python's encode gives.
        if report.content.as_bytes() != original.as_slice() {
            // Validation may await a remote renderer. Never overwrite an edit made while it was
            // running, or claim an unsaved repair succeeded.
            if crate::py::fs::read_bytes(&file_path)? != original {
                return Ok(
                    "Warning: File changed during Mermaid validation; re-run validation."
                        .to_string(),
                );
            }
            crate::py::fs::write_bytes(&file_path, report.content.as_bytes())?;
        }
        Ok(report.format(relative_path))
    }
    .await;
    match outcome {
        Ok(message) => message,
        Err(e) => format!("Warning: Mermaid validation unavailable for {relative_path}: {e}"),
    }
}

/// The file form after an edit, read only (also after an undo): the report text
/// (`MermaidReport::format(relative_path)`), `Error: File '<md_file_path>' does not exist`, or
/// `Warning: Mermaid validation unavailable for <relative_path>: <error>` (a read or UTF-8 decode error).
pub async fn validate_mermaid_diagrams(md_file_path: &str, relative_path: &str) -> String {
    validate_mermaid_file(md_file_path, relative_path, false).await
}

/// The same with `repair`, after a successful write: writes the verified repairs back (no newline
/// change) unless the file changed meanwhile.
pub async fn validate_and_repair_mermaid_diagrams(
    md_file_path: &str,
    relative_path: &str,
) -> String {
    validate_mermaid_file(md_file_path, relative_path, true).await
}

/// Legacy API: (line of the opening fence, body without one final `\n` and then one final `\r`) per block.
pub fn extract_mermaid_blocks(content: &str) -> Vec<(usize, String)> {
    mermaid_blocks(content)
        .into_iter()
        .map(|block| {
            let body = block.content.strip_suffix('\n').unwrap_or(&block.content);
            let body = body.strip_suffix('\r').unwrap_or(body);
            (block.line, body.to_string())
        })
        .collect()
}

/// Legacy API: `""` for a valid diagram; else `Diagram <n>: <message, line numbers + line_start>`, with
/// the prefix `Warning: Mermaid validation unavailable: ` when the check was unavailable.
pub async fn validate_single_diagram(
    diagram_content: &str,
    diagram_num: usize,
    line_start: usize,
) -> String {
    let result = check_diagram(diagram_content.to_string()).await;
    if result.status == "valid" {
        return String::new();
    }
    let message = diagram_message(&result.message, diagram_num, line_start);
    if result.status == "unavailable" {
        return format!("Warning: Mermaid validation unavailable: {message}");
    }
    message
}

// ---- the real steps (what the seams stand for; tests call them directly)

/// `_MERMAID_PY_BROKEN` of the program: first value `MERMAID_VALIDATE == "0"` (read at the first check,
/// after `fn main` loaded `.env`), set to true by a time-out of the remote check.
static REMOTE_BROKEN: LazyLock<Arc<AtomicBool>> = LazyLock::new(|| {
    Arc::new(AtomicBool::new(
        crate::py::env::var_or("MERMAID_VALIDATE", "1") == "0",
    ))
});

/// The time the remote check may take, in seconds (`asyncio.wait_for(.., timeout=15.0)`).
const REMOTE_TIMEOUT: f64 = 15.0;

/// The real `_validate_diagram`: the local step (`TRY_PYTHONMONKEY_PARSE`), the switch
/// (`MERMAID_PY_BROKEN`), then the remote check `WAIT_FOR(RUN_IN_DAEMON_THREAD(content), 15.0)`. A time-out
/// sets the switch, logs one warning on `codewiki.src.be.utils` and gives `unavailable` /
/// `remote renderer timed out after 15s`; an error gives `unavailable` / its text.
pub async fn validate_diagram(diagram_content: String) -> DiagramResult {
    let local = match TRY_PYTHONMONKEY_PARSE.get() {
        Some(fake) => fake(diagram_content.clone()).await,
        None => try_pythonmonkey_parse(diagram_content.clone()).await,
    };
    if let Some(core_error) = local {
        if core_error.is_empty() {
            return DiagramResult::new("valid", "");
        }
        if is_parse_error(&core_error) {
            return DiagramResult::new("invalid", &core_error);
        }
    }
    let broken = MERMAID_PY_BROKEN
        .get()
        .unwrap_or_else(|| REMOTE_BROKEN.clone());
    if broken.load(Ordering::SeqCst) {
        return DiagramResult::new(
            "unavailable",
            "remote validation disabled or previously timed out",
        );
    }
    let run = RUN_IN_DAEMON_THREAD
        .get()
        .unwrap_or_else(real_run_in_daemon_thread);
    let wait_for = WAIT_FOR.get().unwrap_or_else(real_wait_for);
    match wait_for(run(diagram_content), REMOTE_TIMEOUT).await {
        None => {
            broken.store(true, Ordering::SeqCst);
            LOGGER
                .warning("Mermaid validation timed out (15s); skipping further remote validation");
            DiagramResult::new("unavailable", "remote renderer timed out after 15s")
        }
        Some(Ok(result)) => result,
        Some(Err(e)) => DiagramResult::new("unavailable", &e.to_string()),
    }
}

/// `_run_in_daemon_thread(_parse_via_mermaid_py, content)`: the parse step is looked up here, as Python
/// passes the module's `_parse_via_mermaid_py` to the thread.
fn real_run_in_daemon_thread() -> RunInDaemonThreadFn {
    Arc::new(|diagram_content: String| {
        let parse = PARSE_VIA_MERMAID_PY.get();
        run_in_daemon_thread(move || match parse {
            Some(fake) => fake(&diagram_content),
            None => parse_via_mermaid_py(&diagram_content),
        })
    })
}

/// `asyncio.wait_for(fut, timeout=t)`: `None` when the time ran out (the future is dropped; the daemon
/// thread behind it is left running).
fn real_wait_for() -> WaitForFn {
    Arc::new(
        |future: SendFuture<Result<DiagramResult, AnyError>>, timeout: f64| {
            Box::pin(async move {
                tokio::time::timeout(Duration::from_secs_f64(timeout), future)
                    .await
                    .ok()
            })
        },
    )
}

/// The real `_try_pythonmonkey_parse`: always `None` (the local parser is dropped;
/// on Python >= 3.12 it returns `None` at once too). `Some("")` would mean valid,
/// `Some(text)` a parse error.
pub async fn try_pythonmonkey_parse(diagram_content: String) -> Option<String> {
    drop(diagram_content);
    None
}

/// The real `_parse_via_mermaid_py`: `parse_via_mermaid_py_with(content, &ReqwestTransport::new())`.
/// Blocking (two GETs with no time limit): call it on a thread you can leave behind. Never `Err` itself;
/// the `Result` is the seam's (a test's fake raises `ImportError`).
pub fn parse_via_mermaid_py(diagram_content: &str) -> Result<DiagramResult, AnyError> {
    // A new transport per check: Python's requests reads the environment at each `requests.get`.
    Ok(parse_via_mermaid_py_with(
        diagram_content,
        &ReqwestTransport::new(),
    ))
}

/// `_parse_via_mermaid_py` with `requests.get` given. A GET error -> unavailable `str(e)`; a response
/// with no status -> unavailable `renderer returned no HTTP response`; else `remote_result` of the svg
/// answer, then of the img answer; the first that is not valid is the result. (mermaid-py 0.8.0 has no
/// `MermaidError`, so that branch of the source never runs.)
pub fn parse_via_mermaid_py_with(diagram_content: &str, http: &dyn Transport) -> DiagramResult {
    let diagram = match Mermaid::new(diagram_content, http) {
        Ok(diagram) => diagram,
        Err(e) => return DiagramResult::new("unavailable", &e.to_string()),
    };
    for response in [&diagram.svg_response, &diagram.img_response] {
        let Some(status_code) = response.status_code else {
            return DiagramResult::new("unavailable", "renderer returned no HTTP response");
        };
        let result = remote_result(status_code, &response.text());
        if result.status != "valid" {
            return result;
        }
    }
    DiagramResult::new("valid", "")
}

/// `_remote_result`: 2xx valid; 400 / 422 with a parse error in `body` -> invalid with the whole body
/// (newer mermaid-py truncates its error text, losing the final lexer token); else unavailable
/// `HTTP <code>: <first 500 code points of body>`.
pub fn remote_result(status_code: u16, body: &str) -> DiagramResult {
    if (200..300).contains(&status_code) {
        return DiagramResult::new("valid", "");
    }
    if (status_code == 400 || status_code == 422) && is_parse_error(body) {
        return DiagramResult::new("invalid", body);
    }
    DiagramResult::new(
        "unavailable",
        &format!("HTTP {status_code}: {}", text::slice(body, None, Some(500))),
    )
}

/// `_run_in_daemon_thread(fn, *args)`: runs `f` on a thread of `rt::spawn_thread` (never joined, so a
/// hung GET does not hold the exit) and gives its result back through a oneshot channel; a panic of `f`
/// is resumed in the waiter (Python's `set_exception` for a `BaseException`).
pub fn run_in_daemon_thread<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> SendFuture<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    crate::rt::spawn_thread(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        // Nobody waits any more when the waiter timed out: the result is dropped.
        let _ = sender.send(outcome);
    });
    Box::pin(async move {
        match receiver.await {
            Ok(Ok(value)) => value,
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            // The thread always sends (the panic is caught), so the channel cannot close empty.
            Err(_) => unreachable!("the daemon thread ended without giving a result"),
        }
    })
}

/// `_diagram_message`: every `line <digits>` becomes `line <line_start + digits>` (no overflow, `int()`
/// rules), then `Diagram <diagram_num>: ` is put in front.
pub fn diagram_message(message: &str, diagram_num: usize, line_start: usize) -> String {
    let shifted = LINE_NUMBER.sub_with(
        &mut |found: &re::Match<'_>| {
            let digits = found.group(1).unwrap_or("");
            match add_decimal(digits, line_start) {
                Some(sum) => format!("line {sum}"),
                // A digit Python's `\d` takes that is not ASCII: left as written (stated limit).
                None => found.as_str().to_string(),
            }
        },
        message,
        0,
    );
    format!("Diagram {diagram_num}: {shifted}")
}

/// `n + int(digits)` as decimal text, for a run of ASCII digits of any length (leading zeros dropped,
/// as `int()` does); `None` when a digit is not ASCII.
fn add_decimal(digits: &str, n: usize) -> Option<String> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(digits.len() + 1);
    let mut carry = n as u128;
    for b in digits.bytes().rev() {
        let sum = u128::from(b - b'0') + carry;
        out.push(b'0' + (sum % 10) as u8);
        carry = sum / 10;
    }
    while carry > 0 {
        out.push(b'0' + (carry % 10) as u8);
        carry /= 10;
    }
    while out.len() > 1 && out.last() == Some(&b'0') {
        out.pop();
    }
    out.reverse();
    Some(out.into_iter().map(char::from).collect())
}

// ---- seams (decision `seams`): a test sets one for its own thread and the threads `rt` starts from it

/// `utils._validate_diagram`.
pub type ValidateDiagramFn = Arc<dyn Fn(String) -> SendFuture<DiagramResult> + Send + Sync>;
pub static VALIDATE_DIAGRAM: Patch<ValidateDiagramFn> =
    Patch::new("codewiki.src.be.utils._validate_diagram");

/// `utils._try_pythonmonkey_parse`.
pub type TryPythonmonkeyParseFn = Arc<dyn Fn(String) -> SendFuture<Option<String>> + Send + Sync>;
pub static TRY_PYTHONMONKEY_PARSE: Patch<TryPythonmonkeyParseFn> =
    Patch::new("codewiki.src.be.utils._try_pythonmonkey_parse");

/// `utils._parse_via_mermaid_py`.
pub type ParseViaMermaidPyFn = Arc<dyn Fn(&str) -> Result<DiagramResult, AnyError> + Send + Sync>;
pub static PARSE_VIA_MERMAID_PY: Patch<ParseViaMermaidPyFn> =
    Patch::new("codewiki.src.be.utils._parse_via_mermaid_py");

/// `utils._run_in_daemon_thread`, as `validate_diagram` uses it.
pub type RunInDaemonThreadFn =
    Arc<dyn Fn(String) -> SendFuture<Result<DiagramResult, AnyError>> + Send + Sync>;
pub static RUN_IN_DAEMON_THREAD: Patch<RunInDaemonThreadFn> =
    Patch::new("codewiki.src.be.utils._run_in_daemon_thread");

/// `utils.asyncio.wait_for(fut, timeout=t)`: `None` is `asyncio.TimeoutError`.
pub type WaitForFn = Arc<
    dyn Fn(
            SendFuture<Result<DiagramResult, AnyError>>,
            f64,
        ) -> SendFuture<Option<Result<DiagramResult, AnyError>>>
        + Send
        + Sync,
>;
pub static WAIT_FOR: Patch<WaitForFn> = Patch::new("codewiki.src.be.utils.asyncio.wait_for");

/// `utils._MERMAID_PY_BROKEN`.
pub static MERMAID_PY_BROKEN: Patch<Arc<AtomicBool>> =
    Patch::new("codewiki.src.be.utils._MERMAID_PY_BROKEN");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::requests::{FnTransport, RequestError, Response};
    use crate::docgen::mermaid_support::MERMAID_GUIDELINES;

    const INVALID: &str = "flowchart TD\nC{msg.error()?}";
    const FIXED: &str = "flowchart TD\nC{\"msg.error()?\"}";
    const PARSE_ERROR: &str = "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'";

    fn markdown(diagram: &str) -> String {
        format!("```mermaid\n{diagram}\n```\n")
    }

    fn calls() -> Arc<Mutex<Vec<String>>> {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn taken(calls: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// The `parser` fixture: invalid for the issue's diamond, invalid for "broken", else valid.
    fn parser() -> (Arc<Mutex<Vec<String>>>, crate::py::patch::PatchGuard) {
        let seen = calls();
        let record = seen.clone();
        let fake: ValidateDiagramFn = Arc::new(move |source: String| {
            if let Ok(mut c) = record.lock() {
                c.push(source.clone());
            }
            Box::pin(async move {
                if source.contains("C{msg.error()?}") {
                    DiagramResult::new("invalid", PARSE_ERROR)
                } else if source.contains("broken") {
                    DiagramResult::new("invalid", "Parse error on line 2: got 'TEXT'")
                } else {
                    DiagramResult::new("valid", "")
                }
            })
        });
        let guard = VALIDATE_DIAGRAM.set(fake);
        (seen, guard)
    }

    /// A fake `_validate_diagram` that gives the results in turn.
    fn results(list: Vec<DiagramResult>) -> crate::py::patch::PatchGuard {
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(list)));
        VALIDATE_DIAGRAM.set(Arc::new(move |_source: String| {
            let next = queue.lock().ok().and_then(|mut q| q.pop_front());
            Box::pin(async move { next.expect("more checks than results") })
        }))
    }

    /// A temporary folder, removed when dropped (pytest's `tmp_path`).
    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A file with `bytes` in a new temporary folder: the folder guard, the path and its text.
    fn temp_file(name: &str, bytes: &[u8]) -> (TempDir, PathBuf, String) {
        let dir = crate::py::fs::mkdtemp("mermaid-test-").expect("temp dir");
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write");
        let text = crate::py::path::to_text(&path);
        (TempDir(dir), path, text)
    }

    #[test]
    fn test_read_only_validation_reports_absolute_lines() {
        let (seen, _guard) = parser();
        let original = markdown(INVALID);
        let report = crate::rt::block_on(validate_mermaid_content(&original, false));
        assert_eq!(report.content, original);
        assert!(!report.errors.is_empty() && report.repairs.is_empty());
        assert!(report.errors[0].contains("line 3"));
        assert!(report.errors[0].contains("got"));
        assert!(report.format("x.md").contains(MERMAID_GUIDELINES));
        assert_eq!(taken(&seen).len(), 1);
    }

    #[test]
    fn test_valid_result_never_triggers_repair() {
        let seen = calls();
        let record = seen.clone();
        let _guard = VALIDATE_DIAGRAM.set(Arc::new(move |source: String| {
            if let Ok(mut c) = record.lock() {
                c.push(source);
            }
            Box::pin(async { DiagramResult::new("valid", "") })
        }));
        let report = crate::rt::block_on(validate_mermaid_content(&markdown(INVALID), true));
        assert!(report.errors.is_empty() && report.repairs.is_empty());
        assert_eq!(report.content, markdown(INVALID));
        assert_eq!(taken(&seen).len(), 1);
        // test_empty_markdown_does_not_use_parser
        let report = crate::rt::block_on(validate_mermaid_content("# No diagrams", false));
        assert_eq!(
            report.format("x.md"),
            "No mermaid diagrams found in the file"
        );
        assert_eq!(taken(&seen).len(), 1);
    }

    #[test]
    fn test_repair_is_saved_only_after_valid_recheck() {
        // test_repairs_only_after_failure_and_persists_exact_bytes
        {
            let (_seen, _guard) = parser();
            let text = format!(
                "# Intro\r\n\r\n{}\n```python\nC{{msg.error()?}}\n```\n",
                markdown(INVALID)
            )
            .replace('\n', "\r\n")
            .replace("\r\r\n", "\r\n");
            let before = text.into_bytes();
            let (_dir, path, name) = temp_file("x.md", &before);
            let readonly = crate::rt::block_on(validate_mermaid_diagrams(&name, "x.md"));
            assert!(readonly.contains("syntax errors"));
            assert_eq!(std::fs::read(&path).expect("read"), before);
            let result = crate::rt::block_on(validate_and_repair_mermaid_diagrams(&name, "x.md"));
            assert!(result.contains("repaired and validated"));
            assert!(result.contains("fence line 3"));
            let expected = String::from_utf8(before.clone()).expect("utf-8").replacen(
                &INVALID.replace('\n', "\r\n"),
                &FIXED.replace('\n', "\r\n"),
                1,
            );
            let after = std::fs::read(&path).expect("read");
            assert_eq!(after, expected.into_bytes());
            let result = crate::rt::block_on(validate_and_repair_mermaid_diagrams(&name, "x.md"));
            assert!(result.contains("syntax correct") && !result.contains("repaired"));
            assert_eq!(std::fs::read(&path).expect("read"), after);
        }
        // test_failed_revalidation_does_not_save_candidate
        for status in ["invalid", "unavailable"] {
            let (_dir, path, name) = temp_file("x.md", markdown(INVALID).as_bytes());
            let _guard = results(vec![
                DiagramResult::new("invalid", PARSE_ERROR),
                DiagramResult::new(status, "still broken"),
            ]);
            let result = crate::rt::block_on(validate_and_repair_mermaid_diagrams(&name, "x.md"));
            assert!(
                result.contains("syntax errors") && !result.contains("repaired and validated"),
                "{status}"
            );
            assert_eq!(
                std::fs::read(&path).expect("read"),
                markdown(INVALID).into_bytes()
            );
            assert_eq!(
                result.contains("revalidation unavailable"),
                status == "unavailable"
            );
        }
        // test_concurrent_change_is_not_overwritten
        {
            let (_dir, path, name) = temp_file("x.md", markdown(INVALID).as_bytes());
            let edited = path.clone();
            let _guard = VALIDATE_DIAGRAM.set(Arc::new(move |source: String| {
                let edited = edited.clone();
                Box::pin(async move {
                    if source.contains("C{msg.error()?}") {
                        return DiagramResult::new("invalid", PARSE_ERROR);
                    }
                    std::fs::write(&edited, "concurrent edit").expect("write");
                    DiagramResult::new("valid", "")
                })
            }));
            let result = crate::rt::block_on(validate_and_repair_mermaid_diagrams(&name, "x.md"));
            assert!(result.contains("File changed") && !result.contains("repaired and validated"));
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                "concurrent edit"
            );
        }
        // A missing file and a file that is not UTF-8.
        assert_eq!(
            crate::rt::block_on(validate_mermaid_diagrams("/no/such/dir/x.md", "x.md")),
            "Error: File '/no/such/dir/x.md' does not exist"
        );
        let (_dir, _path, name) = temp_file("bad.md", b"\xff");
        let result = crate::rt::block_on(validate_mermaid_diagrams(&name, "bad.md"));
        assert!(result.starts_with(
            "Warning: Mermaid validation unavailable for bad.md: 'utf-8' codec can't decode"
        ));
    }

    #[test]
    fn test_disabled_or_timed_out_validation_is_unavailable() {
        for disabled in [true, false] {
            let _local = TRY_PYTHONMONKEY_PARSE.set(Arc::new(|_: String| Box::pin(async { None })));
            let _broken = MERMAID_PY_BROKEN.set(Arc::new(AtomicBool::new(disabled)));
            let timeouts: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
            let record = timeouts.clone();
            let _wait = WAIT_FOR.set(Arc::new(move |_future, timeout: f64| {
                if let Ok(mut t) = record.lock() {
                    t.push(timeout);
                }
                Box::pin(async { None })
            }));
            let _run = RUN_IN_DAEMON_THREAD.set(Arc::new(|_: String| {
                Box::pin(async { Ok(DiagramResult::new("valid", "")) })
            }));
            let logs = crate::py::logging::capture();
            let doubled = markdown(INVALID).repeat(2);
            let report = crate::rt::block_on(validate_mermaid_content(&doubled, true));
            assert!(
                report.unavailable.len() == 2
                    && report.errors.is_empty()
                    && report.repairs.is_empty()
            );
            assert_eq!(report.content, doubled);
            assert!(!report.format("x.md").contains("syntax correct"));
            let seen = timeouts.lock().map(|t| t.clone()).unwrap_or_default();
            assert_eq!(seen, if disabled { vec![] } else { vec![15.0] });
            let warnings = logs.messages();
            if disabled {
                assert!(warnings.is_empty());
                assert!(report.unavailable[0]
                    .contains("remote validation disabled or previously timed out"));
            } else {
                assert_eq!(
                    warnings,
                    vec!["Mermaid validation timed out (15s); skipping further remote validation"]
                );
                assert!(report.unavailable[0].contains("remote renderer timed out after 15s"));
            }
        }
    }

    #[test]
    fn test_local_parser_success_error_and_fallback() {
        for local in [Some(""), Some(PARSE_ERROR), None] {
            let given = local.map(str::to_string);
            let _local = TRY_PYTHONMONKEY_PARSE.set(Arc::new(move |_: String| {
                let given = given.clone();
                Box::pin(async move { given })
            }));
            let _broken = MERMAID_PY_BROKEN.set(Arc::new(AtomicBool::new(false)));
            let seen = calls();
            let record = seen.clone();
            let _remote = PARSE_VIA_MERMAID_PY.set(Arc::new(move |source: &str| {
                if let Ok(mut c) = record.lock() {
                    c.push(source.to_string());
                }
                Ok(DiagramResult::new("valid", ""))
            }));
            let result = crate::rt::block_on(validate_diagram(INVALID.to_string()));
            let expected = if local.is_some_and(|l| !l.is_empty()) {
                "invalid"
            } else {
                "valid"
            };
            assert_eq!(result.status, expected, "{local:?}");
            assert_eq!(
                taken(&seen).len(),
                if local.is_none() { 1 } else { 0 },
                "{local:?}"
            );
        }
        assert_eq!(
            crate::rt::block_on(try_pythonmonkey_parse(INVALID.to_string())),
            None
        );
    }

    #[test]
    fn test_missing_dependency_and_legacy_warning() {
        let _local = TRY_PYTHONMONKEY_PARSE.set(Arc::new(|_: String| Box::pin(async { None })));
        let _missing = PARSE_VIA_MERMAID_PY.set(Arc::new(|_: &str| {
            Err(BuiltinError::ImportError("mermaid not installed".to_string()).into())
        }));
        let _broken = MERMAID_PY_BROKEN.set(Arc::new(AtomicBool::new(false)));
        let result = crate::rt::block_on(validate_single_diagram(FIXED, 1, 1));
        assert!(
            result.contains("validation unavailable") && result.contains("not installed"),
            "{result}"
        );
        assert_eq!(
            result,
            "Warning: Mermaid validation unavailable: Diagram 1: mermaid not installed"
        );
    }

    #[test]
    fn test_diagram_message_shifts_line_numbers() {
        assert_eq!(
            diagram_message("Parse error on line 2: x; line 007 and line 99999999999999999999999999999999", 4, 10),
            "Diagram 4: Parse error on line 12: x; line 17 and line 100000000000000000000000000000009"
        );
        assert_eq!(diagram_message("no lines", 1, 3), "Diagram 1: no lines");
        assert_eq!(diagram_message("line 0", 2, 0), "Diagram 2: line 0");
    }

    #[test]
    fn test_extract_mermaid_blocks_strips_one_line_end() {
        let content = "```mermaid\r\nA\r\n\r\n```\n~~~mermaid\nB\n\n~~~\n```mermaid\nC";
        assert_eq!(
            extract_mermaid_blocks(content),
            vec![
                (1, "A\r\n".to_string()),
                (5, "B\n".to_string()),
                (9, "C".to_string())
            ]
        );
        // test_multiple_diagrams_and_non_mermaid_fences
        let original = format!(
            "# Title\n````markdown\n{}````\n{}\n~~~mermaid\n{INVALID}\n~~~\n",
            markdown(INVALID),
            markdown(INVALID)
        );
        let (seen, _guard) = parser();
        let report = crate::rt::block_on(validate_mermaid_content(&original, true));
        assert!(report.diagrams == 2 && report.repairs.len() == 2);
        assert_eq!(report.content.matches(FIXED).count(), 2);
        assert_eq!(report.content.matches(INVALID).count(), 1);
        assert_eq!(taken(&seen).len(), 4);
        assert_eq!(extract_mermaid_blocks(&original).len(), 2);
    }

    #[test]
    fn test_unclosed_fence_and_mixed_results() {
        let (_seen, guard) = parser();
        let original = format!("```mermaidx\n{INVALID}\n```\n```mermaid\n{INVALID}");
        let report = crate::rt::block_on(validate_mermaid_content(&original, true));
        assert!(report.diagrams == 1 && !report.errors.is_empty());
        assert!(report.content == original && report.repairs.is_empty());
        drop(guard);
        let _guard = results(vec![
            DiagramResult::new("valid", ""),
            DiagramResult::new("invalid", &PARSE_ERROR.replace("'PS'", "'TEXT'")),
            DiagramResult::new("unavailable", "offline"),
        ]);
        let tripled = markdown(INVALID).repeat(3);
        let report = crate::rt::block_on(validate_mermaid_content(&tripled, true));
        assert_eq!(report.content, tripled);
        assert!(report.errors.len() == 1 && !report.unavailable.is_empty());
        let message = report.format("mixed.md");
        assert!(message.contains("syntax errors") && message.contains("unavailable"));
        assert!(!message.contains("are syntax correct"));
    }

    fn answer(code: u16, body: &str) -> Response {
        Response {
            status_code: Some(code),
            content: Some(body.as_bytes().to_vec()),
            encoding: None,
        }
    }

    #[test]
    fn test_remote_adapter_classifies_http_responses() {
        for (code, message, expected) in [
            (400, PARSE_ERROR, "invalid"),
            (503, PARSE_ERROR, "unavailable"),
            (429, "Too many requests", "unavailable"),
            (400, "Bad parameters", "unavailable"),
        ] {
            let http = FnTransport(move |_: &str| Ok(answer(code, message)));
            assert_eq!(
                parse_via_mermaid_py_with(INVALID, &http).status,
                expected,
                "{code} {message}"
            );
        }
        let ok = FnTransport(|_: &str| Ok(answer(200, "<svg></svg>")));
        assert_eq!(
            parse_via_mermaid_py_with(FIXED, &ok),
            DiagramResult::new("valid", "")
        );
        let offline = FnTransport(|_: &str| Err(RequestError::Connection("offline".to_string())));
        assert_eq!(
            parse_via_mermaid_py_with(FIXED, &offline),
            DiagramResult::new("unavailable", "offline")
        );
        let fresh = FnTransport(|_: &str| Ok(Response::default()));
        assert_eq!(
            parse_via_mermaid_py_with(FIXED, &fresh),
            DiagramResult::new("unavailable", "renderer returned no HTTP response")
        );
        let long = format!(
            "Parse error on line 2: {}got 'PS'",
            "expected token, ".repeat(50)
        );
        let lexer = FnTransport(move |_: &str| Ok(answer(400, &long)));
        let result = parse_via_mermaid_py_with(INVALID, &lexer);
        assert!(result.status == "invalid" && result.message.contains("got 'PS'"));
        let body = "é".repeat(600);
        assert_eq!(
            remote_result(503, &body).message,
            format!("HTTP 503: {}", "é".repeat(500))
        );
    }

    #[test]
    fn test_checks_are_send_futures() {
        fn assert_send<T: Send>(_: T) {}
        assert_send(validate_mermaid_content("", false));
        assert_send(validate_mermaid_diagrams("x.md", "x.md"));
        assert_send(validate_and_repair_mermaid_diagrams("x.md", "x.md"));
        assert_send(validate_single_diagram("", 1, 1));
        assert_send(validate_diagram(String::new()));
    }

    #[test]
    fn test_run_in_daemon_thread_gives_the_result() {
        assert_eq!(crate::rt::block_on(run_in_daemon_thread(|| 6 * 7)), 42);
        assert!(!is_complex_module(
            &indexmap::IndexMap::new(),
            &["a".to_string()]
        ));
    }
}
