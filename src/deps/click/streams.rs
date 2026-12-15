//! Console streams per thread: the process's stdout / stderr / stdin, the wrappers colorama puts around
//! them, the captures of `CliRunner` and the tests, and the terminal width.
//!
//! Python has one `sys.stdout` / `sys.stderr` / `sys.stdin` per process and a test swaps them. Here
//! they are one set per thread, so tests can run side by side: each thread has a stack of entered sets
//! and writes to the top one, or to the process's set when its stack is empty.

use crate::py::exceptions::{AnyError, OsError};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

pub use crate::py::logging::Stream;

/// The real stream under a wrapper: the process's stdout / stderr, or a capture.
pub trait RawStream {
    /// One write of the UTF-8 bytes of `text`.
    fn write(&mut self, text: &str) -> Result<(), OsError>;
    fn flush(&mut self) -> Result<(), OsError>;
    /// The real stream's `isatty()`; a CliRunner's capture is never a terminal.
    fn isatty(&self) -> bool;
    /// True for the process's own stdout / stderr (`sys.__stdout__`, `sys.__stderr__`), false for a capture.
    fn is_process_stream(&self) -> bool;
}

/// What `colorama.init` puts around a stream (its StreamWrapper + AnsiToWin32).
pub trait StreamFilter: Send + Sync {
    /// `wrapper.write(text)`: writes to `raw` what the wrapper lets through (and its reset codes).
    fn write(&self, text: &str, raw: &mut dyn RawStream) -> Result<(), AnyError>;
    /// `wrapper.isatty()`.
    fn isatty(&self, raw: &dyn RawStream) -> bool;
}

// ---------------------------------------------------------------------------------------------------
// Text rules of Python's io layer

/// Python's stderr (the process's and CliRunner's) encodes with errors="backslashreplace": a lone
/// surrogate (here an escaped byte U+10DCNN, decision `text`) is written `\udcNN`.
fn backslash_replace(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(crate::py::text::is_escaped_byte) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if crate::py::text::is_escaped_byte(c) {
            out.push_str(&format!("\\udc{:02x}", c as u32 - 0x10DC00));
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Python's stdout is strict UTF-8: a lone surrogate fails the whole write with UnicodeEncodeError
/// and nothing is written. (stderr never fails here: its raw stream writes `\udcNN`.)
fn check_encodable(stream: Stream, text: &str) -> Result<(), AnyError> {
    if stream == Stream::Stdout {
        crate::py::text::encode_utf8(text)?;
    }
    Ok(())
}

/// Universal newlines of a text-mode read: `\r\n` and `\r` become `\n`.
fn universal_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Cuts text into lines that keep their `\n` (the last one may have none).
fn split_lines_keep_ends(text: &str) -> VecDeque<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

// ---------------------------------------------------------------------------------------------------
// The process's raw streams

/// `sys.__stdout__` / `sys.__stderr__`.
struct ProcessStream {
    which: Stream,
}

impl RawStream for ProcessStream {
    fn write(&mut self, text: &str) -> Result<(), OsError> {
        let text = backslash_replace_if_stderr(self.which, text);
        let result = match self.which {
            Stream::Stdout => std::io::stdout().write_all(text.as_bytes()),
            Stream::Stderr => std::io::stderr().write_all(text.as_bytes()),
        };
        result.map_err(|e| OsError::from_io(&e, None))
    }

    fn flush(&mut self) -> Result<(), OsError> {
        let result = match self.which {
            Stream::Stdout => std::io::stdout().flush(),
            Stream::Stderr => std::io::stderr().flush(),
        };
        result.map_err(|e| OsError::from_io(&e, None))
    }

    fn isatty(&self) -> bool {
        match self.which {
            Stream::Stdout => std::io::stdout().is_terminal(),
            Stream::Stderr => std::io::stderr().is_terminal(),
        }
    }

    fn is_process_stream(&self) -> bool {
        true
    }
}

fn backslash_replace_if_stderr(which: Stream, text: &str) -> std::borrow::Cow<'_, str> {
    match which {
        Stream::Stdout => std::borrow::Cow::Borrowed(text),
        Stream::Stderr => backslash_replace(text),
    }
}

// ---------------------------------------------------------------------------------------------------
// A capture's raw streams

/// What a capture's two streams wrote, in the order written.
type Pieces = Arc<Mutex<Vec<(Stream, String)>>>;

struct CaptureStream {
    which: Stream,
    pieces: Pieces,
    tty: bool,
}

impl RawStream for CaptureStream {
    fn write(&mut self, text: &str) -> Result<(), OsError> {
        let text = backslash_replace_if_stderr(self.which, text);
        if !text.is_empty() {
            lock(&self.pieces).push((self.which, text.into_owned()));
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), OsError> {
        Ok(())
    }

    fn isatty(&self) -> bool {
        self.tty
    }

    fn is_process_stream(&self) -> bool {
        false
    }
}

/// A poisoned lock is used as it is: a panic in one test must not hide the next output.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------------
// The set of streams of a thread

/// One stream and the wrapper put around it.
struct Slot {
    raw: Box<dyn RawStream + Send>,
    wrapper: Option<Arc<dyn StreamFilter>>,
}

impl Slot {
    fn new(raw: Box<dyn RawStream + Send>) -> Slot {
        Slot { raw, wrapper: None }
    }

    fn write(&mut self, text: &str) -> Result<(), AnyError> {
        let Slot { raw, wrapper } = self;
        match wrapper {
            Some(filter) => filter.write(text, raw.as_mut()),
            None => raw.write(text).map_err(AnyError::from),
        }
    }

    fn isatty(&self) -> bool {
        match &self.wrapper {
            Some(filter) => filter.isatty(self.raw.as_ref()),
            None => self.raw.isatty(),
        }
    }
}

/// Where `sys.stdin` reads from.
enum Stdin {
    /// The process's stdin; the lines of a read that are not given out yet.
    Process(VecDeque<String>),
    /// A capture's input, cut into lines that keep their ends.
    Lines(VecDeque<String>),
}

/// stdout, stderr and stdin as one thread sees them, with what a capture asks for.
struct StreamSet {
    stdout: Slot,
    stderr: Slot,
    stdin: Stdin,
    echo_input: bool,
    forced_width: Option<usize>,
    /// A write of echo's family failed since the mark was last taken.
    write_error: bool,
    /// The process's own set (not a capture).
    process: bool,
}

impl StreamSet {
    fn slot(&mut self, stream: Stream) -> &mut Slot {
        match stream {
            Stream::Stdout => &mut self.stdout,
            Stream::Stderr => &mut self.stderr,
        }
    }

    fn slot_ref(&self, stream: Stream) -> &Slot {
        match stream {
            Stream::Stdout => &self.stdout,
            Stream::Stderr => &self.stderr,
        }
    }
}

type SharedSet = Arc<Mutex<StreamSet>>;

/// The process's streams: what a thread uses when it entered no other set.
static PROCESS_SET: LazyLock<SharedSet> = LazyLock::new(|| {
    Arc::new(Mutex::new(StreamSet {
        stdout: Slot::new(Box::new(ProcessStream {
            which: Stream::Stdout,
        })),
        stderr: Slot::new(Box::new(ProcessStream {
            which: Stream::Stderr,
        })),
        stdin: Stdin::Process(VecDeque::new()),
        echo_input: false,
        forced_width: None,
        write_error: false,
        process: true,
    }))
});

thread_local! {
    /// The sets this thread entered; the last one is the current set.
    static ENTERED: RefCell<Vec<SharedSet>> = const { RefCell::new(Vec::new()) };
}

/// The calling thread's current set.
fn current_set() -> SharedSet {
    ENTERED
        .with(|stack| stack.borrow().last().cloned())
        .unwrap_or_else(|| PROCESS_SET.clone())
}

/// Runs `f` on the current set, locked.
fn with_current<R>(f: impl FnOnce(&mut StreamSet) -> R) -> R {
    let set = current_set();
    let mut guard = lock(&set);
    f(&mut guard)
}

/// `sys.stdout = wrap(sys.stdout)`: puts `make(raw)` around the calling thread's CURRENT `stream` (the
/// process's, or the capture that is in place on this thread). `make` sees the raw stream. A wrapper on
/// a capture ends with the capture; a wrapper on the process's stream stays. A second call replaces the
/// first wrapper.
pub fn wrap_stream(stream: Stream, make: &dyn Fn(&dyn RawStream) -> Arc<dyn StreamFilter>) {
    with_current(|set| {
        let slot = set.slot(stream);
        let wrapper = make(slot.raw.as_ref());
        slot.wrapper = Some(wrapper);
    });
}

/// `sys.stdout.write(text)` / `sys.stderr.write(text)`: ONE write of `text` to the calling thread's
/// current stream, through its wrapper when it has one. No rule of click is applied (no colour strip, no
/// newline, no flush).
pub fn stream_write(stream: Stream, text: &str) -> Result<(), AnyError> {
    check_encodable(stream, text)?;
    with_current(|set| set.slot(stream).write(text))
}

/// `sys.stdout.flush()`.
pub fn stream_flush(stream: Stream) -> Result<(), AnyError> {
    with_current(|set| set.slot(stream).raw.flush().map_err(AnyError::from))
}

/// `sys.stdout.isatty()` / `sys.stderr.isatty()` as Python code sees it: the wrapper's answer when the
/// stream has one, else the raw stream's.
pub fn is_tty(stream: Stream) -> bool {
    with_current(|set| set.slot_ref(stream).isatty())
}

/// The calling thread's current streams (the process's, or a capture, with their wrappers), to carry
/// them into a thread the program starts.
pub fn streams_handle() -> StreamsHandle {
    StreamsHandle { set: current_set() }
}

#[derive(Clone)]
pub struct StreamsHandle {
    set: SharedSet,
}

impl StreamsHandle {
    /// From this call to the drop of the guard the calling thread writes to (and reads from) the
    /// handle's streams. Guards nest; they are dropped in the reverse order.
    pub fn enter(&self) -> StreamsGuard {
        let depth = ENTERED.with(|stack| {
            let mut stack = stack.borrow_mut();
            stack.push(self.set.clone());
            stack.len() - 1
        });
        StreamsGuard {
            depth,
            _not_send: std::marker::PhantomData,
        }
    }
}

/// Puts back the streams the thread had before `enter` when dropped.
pub struct StreamsGuard {
    /// The length of the thread's stack before `enter`.
    depth: usize,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for StreamsGuard {
    fn drop(&mut self) {
        // `try_with`: a guard dropped while the thread ends finds nothing left to pop.
        let _ = ENTERED.try_with(|stack| stack.borrow_mut().truncate(self.depth));
    }
}

// ---------------------------------------------------------------------------------------------------
// The terminal width

/// `int(text)` for the values COLUMNS takes: spaces around are cut, an optional sign, ASCII digits
/// (single `_` between digits, as Python allows). `None` is Python's ValueError.
fn parse_python_int(text: &str) -> Option<i128> {
    let text = crate::py::text::strip(text);
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i128 = 0;
    for c in digits.chars() {
        if c == '_' {
            continue;
        }
        let d = c.to_digit(10)?;
        value = value.saturating_mul(10).saturating_add(i128::from(d));
    }
    Some(if negative { -value } else { value })
}

/// `shutil.get_terminal_size((fallback, 24)).columns`: the variable COLUMNS (read with `py::env::var`)
/// when it is a whole number above 0, else the width of the terminal on the PROCESS's stdout (never
/// stderr or stdin, never a capture), else `fallback`.
pub fn terminal_columns(fallback: usize) -> usize {
    let from_env = crate::py::env::var("COLUMNS")
        .and_then(|v| parse_python_int(&v))
        .unwrap_or(0);
    if from_env > 0 {
        return usize::try_from(from_env).unwrap_or(usize::MAX);
    }
    // `size.columns or fallback`: a terminal that says 0 columns gives the fallback too.
    match terminal_size::terminal_size_of(std::io::stdout()) {
        Some((terminal_size::Width(w), _)) if w > 0 => usize::from(w),
        _ => fallback,
    }
}

// ---------------------------------------------------------------------------------------------------
// Captures

#[derive(Debug, Clone, Default)]
pub struct CaptureOptions {
    /// What stdin gives; `None`: nothing (the end of input at once).
    pub input: Option<String>,
    /// Both captured streams say `isatty()` is true (colours are kept, the progress bar draws).
    pub tty: bool,
    /// A line read by a prompt is written to stdout after it, with `\n` (CliRunner does this).
    pub echo_input: bool,
    /// click's FORCED_WIDTH: the help width (CliRunner: `Some(80)`); `None`: by `terminal_columns`.
    pub forced_width: Option<usize>,
}

/// From `start` to the drop of the value, the calling thread's console streams are the capture (and the
/// threads that enter `handle()`, or that `rt` starts from this thread). Not `Send`.
pub struct Capture {
    pieces: Pieces,
    handle: StreamsHandle,
    _guard: StreamsGuard,
}

impl Capture {
    pub fn start(options: CaptureOptions) -> Capture {
        let pieces: Pieces = Arc::new(Mutex::new(Vec::new()));
        let raw = |which: Stream| -> Box<dyn RawStream + Send> {
            Box::new(CaptureStream {
                which,
                pieces: pieces.clone(),
                tty: options.tty,
            })
        };
        // CliRunner reads its input through a text wrapper: universal newlines.
        let input = options
            .input
            .as_deref()
            .map(universal_newlines)
            .unwrap_or_default();
        let set = StreamSet {
            stdout: Slot::new(raw(Stream::Stdout)),
            stderr: Slot::new(raw(Stream::Stderr)),
            stdin: Stdin::Lines(split_lines_keep_ends(&input)),
            echo_input: options.echo_input,
            forced_width: options.forced_width,
            write_error: false,
            process: false,
        };
        let handle = StreamsHandle {
            set: Arc::new(Mutex::new(set)),
        };
        let guard = handle.enter();
        Capture {
            pieces,
            handle,
            _guard: guard,
        }
    }

    fn collect(&self, only: Option<Stream>) -> String {
        lock(&self.pieces)
            .iter()
            .filter(|(which, _)| only.is_none_or(|s| s == *which))
            .map(|(_, text)| text.as_str())
            .collect()
    }

    /// What was written to stdout so far.
    pub fn stdout(&self) -> String {
        self.collect(Some(Stream::Stdout))
    }

    /// What was written to stderr so far.
    pub fn stderr(&self) -> String {
        self.collect(Some(Stream::Stderr))
    }

    /// Both, in the order written.
    pub fn output(&self) -> String {
        self.collect(None)
    }

    /// Forget what was written so far.
    pub fn clear(&self) {
        lock(&self.pieces).clear();
    }

    pub fn handle(&self) -> StreamsHandle {
        self.handle.clone()
    }
}

// ---------------------------------------------------------------------------------------------------
// Shared with the other files of the facade

/// `sys.stdin.readline()` on the calling thread's current stdin: the line with its line end, `None` at
/// the end of input. Bytes that are not UTF-8 become U+FFFD.
pub(crate) fn read_line() -> Option<String> {
    let set = current_set();
    {
        let mut guard = lock(&set);
        match &mut guard.stdin {
            Stdin::Lines(lines) => return lines.pop_front(),
            Stdin::Process(pending) => {
                if let Some(line) = pending.pop_front() {
                    return Some(line);
                }
            }
        }
    }
    // The process's stdin is read without the set locked: other threads go on writing meanwhile.
    let mut bytes = Vec::new();
    match std::io::stdin().lock().read_until(b'\n', &mut bytes) {
        Ok(0) | Err(_) => return None,
        Ok(_) => {}
    }
    let text = universal_newlines(&String::from_utf8_lossy(&bytes));
    let mut lines = split_lines_keep_ends(&text);
    let first = lines.pop_front();
    if !lines.is_empty() {
        let mut guard = lock(&set);
        if let Stdin::Process(pending) = &mut guard.stdin {
            pending.extend(lines);
        }
    }
    first
}

/// `CaptureOptions::echo_input` of the current streams.
pub(crate) fn echoes_input() -> bool {
    with_current(|set| set.echo_input)
}

/// True when the current streams are the process's own and its stdin and stdout are both terminals:
/// Python's `input()` then reads with PyOS_Readline, which writes its prompt on the C stderr.
pub(crate) fn console_is_interactive() -> bool {
    with_current(|set| set.process)
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
}

/// One write to the raw stream UNDER the wrapper (what C code writes with `fprintf(stderr, ..)`), then a flush.
pub(crate) fn raw_write(stream: Stream, text: &str) -> Result<(), OsError> {
    with_current(|set| {
        let slot = set.slot(stream);
        slot.raw.write(text)?;
        slot.raw.flush()
    })
}

/// `CaptureOptions::forced_width`; `None` on the process's streams.
pub(crate) fn forced_width() -> Option<usize> {
    with_current(|set| set.forced_width)
}

/// Remembers the first write of echo's family that failed on the current streams.
pub(crate) fn note_write_error(_error: &AnyError) {
    with_current(|set| set.write_error = true);
}

/// True when a write failed since the last call; the mark is cleared.
pub(crate) fn take_write_error() -> bool {
    with_current(|set| std::mem::replace(&mut set.write_error, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrapper that writes the text in upper case and says it is a terminal.
    struct Upper {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl StreamFilter for Upper {
        fn write(&self, text: &str, raw: &mut dyn RawStream) -> Result<(), AnyError> {
            lock(&self.seen).push(text.to_string());
            raw.write(&text.to_uppercase())?;
            Ok(())
        }
        fn isatty(&self, _raw: &dyn RawStream) -> bool {
            true
        }
    }

    #[test]
    fn capture_keeps_streams_apart_and_in_order() {
        let capture = Capture::start(CaptureOptions::default());
        stream_write(Stream::Stdout, "a").unwrap();
        stream_write(Stream::Stderr, "b").unwrap();
        stream_flush(Stream::Stderr).unwrap();
        stream_write(Stream::Stdout, "c\n").unwrap();
        assert_eq!(capture.stdout(), "ac\n");
        assert_eq!(capture.stderr(), "b");
        assert_eq!(capture.output(), "abc\n");
        assert!(!is_tty(Stream::Stdout));
        assert!(!is_tty(Stream::Stderr));
        assert!(!console_is_interactive());
        assert_eq!(forced_width(), None);

        // a raw write passes under no wrapper and lands in the same list
        raw_write(Stream::Stderr, " ").unwrap();
        assert_eq!(capture.output(), "abc\n ");

        capture.clear();
        assert_eq!(capture.output(), "");
        stream_write(Stream::Stderr, "x").unwrap();
        assert_eq!(capture.stderr(), "x");

        // stderr writes an escaped byte as `\udcNN`; stdout refuses it and writes nothing
        let bad = "n\u{10DCFE}";
        stream_write(Stream::Stderr, bad).unwrap();
        assert_eq!(capture.stderr(), "xn\\udcfe");
        let err = stream_write(Stream::Stdout, bad).unwrap_err();
        assert_eq!(err.class_name(), "UnicodeEncodeError");
        assert_eq!(capture.stdout(), "");

        // nested captures: the inner one takes the writes until it is dropped
        {
            let inner = Capture::start(CaptureOptions {
                input: Some("yes\r\nno\rlast".to_string()),
                tty: true,
                echo_input: true,
                forced_width: Some(80),
            });
            stream_write(Stream::Stdout, "inner").unwrap();
            assert_eq!(inner.stdout(), "inner");
            assert!(is_tty(Stream::Stdout));
            assert!(!console_is_interactive());
            assert!(echoes_input());
            assert_eq!(forced_width(), Some(80));
            assert_eq!(read_line().as_deref(), Some("yes\n"));
            assert_eq!(read_line().as_deref(), Some("no\n"));
            assert_eq!(read_line().as_deref(), Some("last"));
            assert_eq!(read_line(), None);
        }
        stream_write(Stream::Stdout, "outer").unwrap();
        assert_eq!(capture.stdout(), "outer");
        assert!(!echoes_input());
        assert_eq!(read_line(), None);

        // the write-error mark belongs to the capture and is cleared when taken
        assert!(!take_write_error());
        let error: AnyError = OsError::from_io(&std::io::Error::from_raw_os_error(32), None).into();
        note_write_error(&error);
        assert!(take_write_error());
        assert!(!take_write_error());
    }

    #[test]
    fn wrapper_sees_writes_and_answers_isatty() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let capture = Capture::start(CaptureOptions::default());
            let made_on_tty = Arc::new(Mutex::new(None));
            let (seen2, made2) = (seen.clone(), made_on_tty.clone());
            wrap_stream(
                Stream::Stdout,
                &move |raw: &dyn RawStream| -> Arc<dyn StreamFilter> {
                    *lock(&made2) = Some((raw.isatty(), raw.is_process_stream()));
                    Arc::new(Upper {
                        seen: seen2.clone(),
                    })
                },
            );
            // `make` saw the capture's raw stream
            assert_eq!(*lock(&made_on_tty), Some((false, false)));
            assert!(is_tty(Stream::Stdout));
            assert!(!is_tty(Stream::Stderr));

            stream_write(Stream::Stdout, "hello ").unwrap();
            stream_write(Stream::Stderr, "err ").unwrap();
            stream_write(Stream::Stdout, "world").unwrap();
            assert_eq!(
                *lock(&seen),
                vec!["hello ".to_string(), "world".to_string()]
            );
            assert_eq!(capture.stdout(), "HELLO WORLD");
            assert_eq!(capture.output(), "HELLO err WORLD");

            // a raw write goes under the wrapper
            raw_write(Stream::Stdout, "raw").unwrap();
            assert_eq!(capture.stdout(), "HELLO WORLDraw");
            assert_eq!(lock(&seen).len(), 2);

            // a second call replaces the first wrapper
            let seen3 = Arc::new(Mutex::new(Vec::new()));
            let seen3b = seen3.clone();
            wrap_stream(
                Stream::Stdout,
                &move |_raw: &dyn RawStream| -> Arc<dyn StreamFilter> {
                    Arc::new(Upper {
                        seen: seen3b.clone(),
                    })
                },
            );
            stream_write(Stream::Stdout, "!").unwrap();
            assert_eq!(lock(&seen).len(), 2);
            assert_eq!(lock(&seen3).len(), 1);
        }
        // the wrapper ended with its capture
        let capture = Capture::start(CaptureOptions::default());
        assert!(!is_tty(Stream::Stdout));
        stream_write(Stream::Stdout, "plain").unwrap();
        assert_eq!(capture.stdout(), "plain");
        assert_eq!(lock(&seen).len(), 2);
    }

    #[test]
    fn handle_carries_streams_to_another_thread() {
        let capture = Capture::start(CaptureOptions {
            echo_input: true,
            ..CaptureOptions::default()
        });
        stream_write(Stream::Stdout, "main ").unwrap();
        let handle = streams_handle();
        let worker = std::thread::spawn(move || {
            let _entered = handle.enter();
            stream_write(Stream::Stdout, "worker ").unwrap();
            stream_write(Stream::Stderr, "warn ").unwrap();
            echoes_input()
        });
        assert!(worker.join().unwrap());
        // the capture's own handle works the same, and guards nest
        let handle = capture.handle();
        std::thread::spawn(move || {
            let _outer = handle.enter();
            {
                let inner = Capture::start(CaptureOptions::default());
                stream_write(Stream::Stdout, "hidden").unwrap();
                assert_eq!(inner.stdout(), "hidden");
            }
            stream_write(Stream::Stdout, "again").unwrap();
        })
        .join()
        .unwrap();
        // a thread that enters nothing does not write into the capture
        std::thread::spawn(|| assert_eq!(forced_width(), None))
            .join()
            .unwrap();
        assert_eq!(capture.stdout(), "main worker again");
        assert_eq!(capture.stderr(), "warn ");
        assert_eq!(capture.output(), "main worker warn again");
    }

    #[test]
    fn terminal_columns_reads_columns() {
        let _env = crate::py::env::isolate();
        let terminal = || match terminal_size::terminal_size_of(std::io::stdout()) {
            Some((terminal_size::Width(w), _)) if w > 0 => usize::from(w),
            _ => 80,
        };
        crate::py::env::set("COLUMNS", "120");
        assert_eq!(terminal_columns(80), 120);
        crate::py::env::set("COLUMNS", " 99\n");
        assert_eq!(terminal_columns(80), 99);
        crate::py::env::set("COLUMNS", "+1_00");
        assert_eq!(terminal_columns(80), 100);
        // a capture does not change the width: Python asks the process's stdout
        {
            let _capture = Capture::start(CaptureOptions {
                tty: true,
                ..CaptureOptions::default()
            });
            assert_eq!(terminal_columns(80), 100);
        }
        for not_a_width in ["wide", "0", "-5", "", "1__0", "_1", "12.5"] {
            crate::py::env::set("COLUMNS", not_a_width);
            assert_eq!(terminal_columns(80), terminal(), "COLUMNS={not_a_width:?}");
        }
        crate::py::env::remove("COLUMNS");
        assert_eq!(terminal_columns(80), terminal());
    }
}
