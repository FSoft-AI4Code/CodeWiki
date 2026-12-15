//! Port of the part of Python's `logging` the source uses.
//!
//! The rules are Python's: levels, a logger with no level takes its parent's (by dotted name, up to the
//! root, which is WARNING), a record goes to the handlers of its logger and of each parent until one has
//! `propagate = False`, a handler has its own level and a stream, and when no handler at all was found the
//! last-resort handler writes WARNING and above to stderr as the bare message.
//!
//! The configuration (level, handlers, propagate per logger name) is one table of the process behind a
//! `Mutex`. Tests get a table of their own: `restore_on_drop()` and `capture()` give the calling thread
//! (and the threads `rt` starts from it, through `context_handle()`) a copy that is dropped with the
//! guard, so tests that run in parallel never see each other's changes.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use crate::py::exceptions::PyException;

pub const NOTSET: i32 = 0;
pub const DEBUG: i32 = 10;
pub const INFO: i32 = 20;
pub const WARNING: i32 = 30;
pub const ERROR: i32 = 40;
pub const CRITICAL: i32 = 50;

/// Names of levels Python does not name (`Level 25`), made once each.
static OTHER_LEVEL_NAMES: LazyLock<Mutex<HashMap<i32, &'static str>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// logging.getLevelName(level): "WARNING", .., and `Level <n>` for a level with no name.
pub fn level_name(level: i32) -> &'static str {
    match level {
        CRITICAL => "CRITICAL",
        ERROR => "ERROR",
        WARNING => "WARNING",
        INFO => "INFO",
        DEBUG => "DEBUG",
        NOTSET => "NOTSET",
        other => {
            let mut names = lock(&OTHER_LEVEL_NAMES);
            names
                .entry(other)
                .or_insert_with(|| Box::leak(format!("Level {other}").into_boxed_str()))
        }
    }
}

/// A poisoned lock still holds a usable table: logging never panics for a panic elsewhere.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------------------------------
// The configuration table

/// What Python keeps on one `Logger` object.
#[derive(Clone)]
struct LoggerConf {
    level: i32,
    propagate: bool,
    handlers: Vec<Handler>,
}

impl LoggerConf {
    fn new(level: i32) -> LoggerConf {
        LoggerConf {
            level,
            propagate: true,
            handlers: Vec::new(),
        }
    }
}

/// The loggers by name ("" is the root) and the names whose import-time level was applied or overridden.
#[derive(Clone)]
struct Table {
    loggers: HashMap<String, LoggerConf>,
    imported: HashSet<String>,
}

impl Table {
    fn new() -> Table {
        let mut loggers = HashMap::new();
        loggers.insert(String::new(), LoggerConf::new(WARNING));
        Table {
            loggers,
            imported: HashSet::new(),
        }
    }

    fn get(&self, name: &str) -> Option<&LoggerConf> {
        self.loggers.get(name)
    }

    /// logging.getLogger(name): made on first use with no level.
    fn get_mut(&mut self, name: &str) -> &mut LoggerConf {
        self.loggers
            .entry(name.to_string())
            .or_insert_with(|| LoggerConf::new(NOTSET))
    }

    /// The logger itself, then each dotted parent, then the root.
    fn chain(name: &str) -> Vec<&str> {
        let mut names = Vec::new();
        let mut current = name;
        while !current.is_empty() {
            names.push(current);
            current = match current.rfind('.') {
                Some(dot) => &current[..dot],
                None => "",
            };
        }
        names.push("");
        names
    }

    /// Logger.getEffectiveLevel().
    fn effective_level(&self, name: &str) -> i32 {
        Table::chain(name)
            .into_iter()
            .filter_map(|n| self.get(n))
            .map(|conf| conf.level)
            .find(|&level| level != NOTSET)
            .unwrap_or(NOTSET)
    }

    fn set_level(&mut self, name: &str, level: i32) {
        self.get_mut(name).level = level;
        self.imported.insert(name.to_string());
    }
}

/// The table of the process.
static GLOBAL_TABLE: LazyLock<Mutex<Table>> = LazyLock::new(|| Mutex::new(Table::new()));

/// `getLogger("")`, `getLogger()` and `getLogger("root")` are the root logger.
fn table_key(name: &str) -> &str {
    if name == "root" {
        ""
    } else {
        name
    }
}

// ---------------------------------------------------------------------------------------------------
// The thread's context: which table it uses and which captures listen

/// What a thread of a test sees: its own table (none: the process's) and the captures it feeds.
#[derive(Clone, Default)]
struct Context {
    table: Option<Arc<Mutex<Table>>>,
    captures: Vec<Arc<CaptureInner>>,
}

thread_local! {
    static CONTEXT: RefCell<Context> = RefCell::new(Context::default());
}

fn current_context() -> Context {
    CONTEXT.try_with(|c| c.borrow().clone()).unwrap_or_default()
}

/// Sets the calling thread's context and gives the one before (nothing while the thread is ending).
fn set_context(context: Context) -> Context {
    CONTEXT
        .try_with(|c| std::mem::replace(&mut *c.borrow_mut(), context))
        .unwrap_or_default()
}

/// Runs `f` on the table the calling thread uses.
fn with_table<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    let table = CONTEXT
        .try_with(|c| c.borrow().table.clone())
        .ok()
        .flatten();
    match table {
        Some(table) => f(&mut lock(&table)),
        None => f(&mut lock(&GLOBAL_TABLE)),
    }
}

/// A copy of the table the calling thread uses now.
fn snapshot_table() -> Table {
    with_table(|t| t.clone())
}

/// The logging state of the calling thread, to carry into another thread (`rt::thread_context` does).
pub fn context_handle() -> ContextHandle {
    ContextHandle {
        context: current_context(),
    }
}

/// The logging state of a thread: its table (a test's own, or the process's) and its log captures.
#[derive(Clone)]
pub struct ContextHandle {
    context: Context,
}

impl ContextHandle {
    /// From this call to the drop of the guard, the calling thread uses this state.
    pub fn enter(&self) -> ContextGuard {
        let previous = set_context(self.context.clone());
        ContextGuard {
            previous: Some(previous),
            _not_send: std::marker::PhantomData,
        }
    }
}

/// Puts the thread's logging state back at the drop.
pub struct ContextGuard {
    previous: Option<Context>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for ContextGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            set_context(previous);
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Loggers

/// logging.getLogger(name): a handle by dotted name ("" is the root logger).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Logger {
    name: &'static str,
    level: Option<i32>,
}

impl Logger {
    pub fn name(&self) -> &'static str {
        self.name
    }

    pub const fn new(name: &'static str) -> Logger {
        Logger { name, level: None }
    }

    /// A logger whose module sets its level at import (`logger.setLevel(logging.DEBUG)` in ast_parser.py):
    /// the level is set the first time this static is used, unless a `set_level` on that name came before.
    pub const fn with_level(name: &'static str, level: i32) -> Logger {
        Logger {
            name,
            level: Some(level),
        }
    }

    fn key(&self) -> &'static str {
        table_key(self.name)
    }

    /// Runs `f` on the thread's table, after the level the module sets at import.
    fn with_table<R>(&self, f: impl FnOnce(&mut Table) -> R) -> R {
        with_table(|table| {
            if let Some(level) = self.level {
                if !table.imported.contains(self.key()) {
                    table.set_level(self.key(), level);
                }
            }
            f(table)
        })
    }

    pub fn debug(&self, message: &str) {
        self.log(DEBUG, message);
    }

    pub fn info(&self, message: &str) {
        self.log(INFO, message);
    }

    pub fn warning(&self, message: &str) {
        self.log(WARNING, message);
    }

    pub fn error(&self, message: &str) {
        self.log(ERROR, message);
    }

    pub fn critical(&self, message: &str) {
        self.log(CRITICAL, message);
    }

    pub fn log(&self, level: i32, message: &str) {
        self.emit(level, message, None);
    }

    /// logger.exception(msg): ERROR, the message, then the line `<class>: <text>`.
    pub fn exception(&self, message: &str, error: &dyn PyException) {
        self.log_exc(ERROR, message, error);
    }

    /// `logger.log(level, msg, exc_info=True)`: the message, then the line `<class>: <text>`.
    pub fn log_exc(&self, level: i32, message: &str, error: &dyn PyException) {
        if !self.is_enabled_for(level) {
            return;
        }
        let exc_text = format!("{}: {}", error.class_name(), error);
        self.emit(level, message, Some(exc_text));
    }

    pub fn is_enabled_for(&self, level: i32) -> bool {
        level >= self.effective_level()
    }

    /// getEffectiveLevel(): the root's default is WARNING.
    pub fn effective_level(&self) -> i32 {
        self.with_table(|t| t.effective_level(self.key()))
    }

    pub fn set_level(&self, level: i32) {
        with_table(|t| t.set_level(self.key(), level));
    }

    pub fn set_propagate(&self, propagate: bool) {
        self.with_table(|t| t.get_mut(self.key()).propagate = propagate);
    }

    /// logger.addHandler(h): the same handler is not added twice.
    pub fn add_handler(&self, handler: Handler) {
        self.with_table(|t| {
            let conf = t.get_mut(self.key());
            if !conf.handlers.iter().any(|h| h.id == handler.id) {
                conf.handlers.push(handler);
            }
        });
    }

    /// logger.handlers.clear()
    pub fn clear_handlers(&self) {
        self.with_table(|t| t.get_mut(self.key()).handlers.clear());
    }

    pub fn handler_count(&self) -> usize {
        self.with_table(|t| t.get(self.key()).map_or(0, |conf| conf.handlers.len()))
    }

    /// Logger._log + callHandlers: the record goes to each handler on the way up, or to the last resort.
    fn emit(&self, level: i32, message: &str, exc_text: Option<String>) {
        let captures = current_context().captures;
        let targets = self.with_table(|t| {
            let key = self.key();
            if level < t.effective_level(key) {
                return None;
            }
            let mut found = 0usize;
            let mut targets = Vec::new();
            for name in Table::chain(key) {
                let conf = t.get(name);
                if let Some(conf) = conf {
                    for handler in &conf.handlers {
                        found += 1;
                        if level >= handler.level {
                            targets.push(Target::Stream(handler.clone()));
                        }
                    }
                }
                if name.is_empty() {
                    // The captures are handlers of the root, added after its own.
                    for capture in &captures {
                        found += 1;
                        if level >= capture.level.load(Ordering::SeqCst) {
                            targets.push(Target::Capture(capture.clone()));
                        }
                    }
                }
                if conf.is_some_and(|c| !c.propagate) {
                    break;
                }
            }
            if found == 0 && level >= WARNING {
                targets.push(Target::LastResort);
            }
            Some(targets)
        });
        let Some(targets) = targets else { return };
        if targets.is_empty() {
            return;
        }
        let record = Record {
            name: if self.key().is_empty() {
                "root".to_string()
            } else {
                self.name.to_string()
            },
            levelno: level,
            levelname: level_name(level),
            message: message.to_string(),
            created: now(),
            exc_text,
        };
        for target in targets {
            match target {
                Target::Stream(handler) => handler.handle(&record),
                Target::Capture(capture) => lock(&capture.records).push(record.clone()),
                Target::LastResort => Handler::last_resort().handle(&record),
            }
        }
    }
}

/// Where one record goes.
enum Target {
    Stream(Handler),
    Capture(Arc<CaptureInner>),
    LastResort,
}

/// time.time()
fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// logging.LogRecord, the fields the source's formatters read.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub name: String,
    pub levelno: i32,
    pub levelname: &'static str,
    pub message: String,
    pub created: f64,
    pub exc_text: Option<String>,
}

/// logging.Formatter.
pub trait Formatter: Send + Sync {
    fn format(&self, record: &Record) -> String;
}

/// `logging.Formatter()`: `%(message)s`, then the exception text on a line of its own.
fn default_format(record: &Record) -> String {
    let mut text = record.message.clone();
    if let Some(exc_text) = &record.exc_text {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(exc_text);
    }
    text
}

// ---------------------------------------------------------------------------------------------------
// Handlers

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Gives each handler made by `Handler::stream` its own identity (Python compares handlers by object).
static NEXT_HANDLER_ID: AtomicU64 = AtomicU64::new(1);

/// logging.StreamHandler(stream): one write of the line and `\n` per record, to the click facade's
/// current stream (which the colorama facade wraps), then a flush.
#[derive(Clone)]
pub struct Handler {
    id: u64,
    stream: Stream,
    level: i32,
    formatter: Option<Arc<dyn Formatter>>,
}

impl Handler {
    pub fn stream(stream: Stream) -> Handler {
        Handler {
            id: NEXT_HANDLER_ID.fetch_add(1, Ordering::Relaxed),
            stream,
            level: NOTSET,
            formatter: None,
        }
    }

    pub fn set_level(self, level: i32) -> Handler {
        Handler { level, ..self }
    }

    /// None set: the bare message (`logging.Formatter()`).
    pub fn set_formatter(self, formatter: Arc<dyn Formatter>) -> Handler {
        Handler {
            formatter: Some(formatter),
            ..self
        }
    }

    /// logging.lastResort: `_StderrHandler(WARNING)` with the default formatter.
    fn last_resort() -> Handler {
        Handler {
            id: 0,
            stream: Stream::Stderr,
            level: WARNING,
            formatter: None,
        }
    }

    /// StreamHandler.emit; a failure goes to `handle_error` as in Python.
    fn handle(&self, record: &Record) {
        let text = match &self.formatter {
            Some(formatter) => formatter.format(record),
            None => default_format(record),
        };
        let line = format!("{text}\n");
        let result = match self.stream {
            // Python's stderr writes a lone surrogate as `\udcNN` (errors="backslashreplace").
            Stream::Stderr => Ok(backslash_escaped_bytes(&line)),
            // Python's stdout is strict UTF-8: a lone surrogate fails the whole write.
            Stream::Stdout => match utf8_encode_error(&line) {
                Some(error) => Err(format!("UnicodeEncodeError: {error}")),
                None => Ok(line),
            },
        };
        let written = result.and_then(|line| {
            crate::deps::click::stream_write(self.stream, &line)
                .and_then(|()| crate::deps::click::stream_flush(self.stream))
                .map_err(|error| format!("{}: {}", error.class_name(), error))
        });
        if let Err(exc_line) = written {
            handle_error(&exc_line, record);
        }
    }
}

/// Handler.handleError: the report Python writes on stderr, with the traceback's last line only.
fn handle_error(exc_line: &str, record: &Record) {
    let report = format!(
        "--- Logging error ---\n{exc_line}\nMessage: {}\nArguments: ()\n",
        crate::py::fmt::repr_str(&record.message)
    );
    let _ = crate::deps::click::stream_write(Stream::Stderr, &backslash_escaped_bytes(&report));
}

/// U+10DC80..=U+10DCFF stand for Python's lone surrogates U+DC80..=U+DCFF (decision `text`).
fn is_escaped_byte(c: char) -> bool {
    ('\u{10DC80}'..='\u{10DCFF}').contains(&c)
}

/// `text.encode("utf-8")` fails on the first lone surrogate: CPython's text of that UnicodeEncodeError
/// (positions in code points; a run of them is named as one range).
fn utf8_encode_error(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.iter().position(|&c| is_escaped_byte(c))?;
    let end = chars[start..]
        .iter()
        .take_while(|&&c| is_escaped_byte(c))
        .count()
        + start;
    Some(if end - start == 1 {
        format!(
            "'utf-8' codec can't encode character '\\udc{:02x}' in position {start}: surrogates not allowed",
            chars[start] as u32 - 0x10DC00
        )
    } else {
        format!(
            "'utf-8' codec can't encode characters in position {start}-{}: surrogates not allowed",
            end - 1
        )
    })
}

/// errors="backslashreplace" for the lone surrogates.
fn backslash_escaped_bytes(text: &str) -> String {
    if !text.chars().any(is_escaped_byte) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if is_escaped_byte(c) {
            out.push_str(&format!("\\udc{:02x}", c as u32 - 0x10DC00));
        } else {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------
// pytest's caplog

/// The handler a capture puts on the root logger for its thread.
struct CaptureInner {
    records: Mutex<Vec<Record>>,
    level: AtomicI32,
}

/// pytest's caplog: from this call to the drop of the guard, a handler of level 0 on the root logger that
/// keeps the records of the calling thread (and of the threads `rt` starts from it). As in Python it gets
/// what passes the logger's effective level and propagates up to the root: a record under a logger with
/// `propagate = False` does not reach it. When the thread has no table of its own yet, it gets one for
/// the capture's lifetime (as `restore_on_drop`), so what the code under test configures stays in the test.
pub fn capture() -> Capture {
    let mut context = current_context();
    if context.table.is_none() {
        context.table = Some(Arc::new(Mutex::new(snapshot_table())));
    }
    let inner = Arc::new(CaptureInner {
        records: Mutex::new(Vec::new()),
        level: AtomicI32::new(NOTSET),
    });
    context.captures.push(inner.clone());
    let table = context.table.clone();
    let previous = set_context(context);
    Capture {
        inner,
        table,
        saved_levels: Mutex::new(Vec::new()),
        previous: Some(previous),
        _not_send: std::marker::PhantomData,
    }
}

pub struct Capture {
    inner: Arc<CaptureInner>,
    table: Option<Arc<Mutex<Table>>>,
    saved_levels: Mutex<Vec<(String, i32)>>,
    previous: Option<Context>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Capture {
    pub fn records(&self) -> Vec<Record> {
        lock(&self.inner.records).clone()
    }

    /// caplog.text: one `LEVEL    name message` line per record (pytest's format without file:line),
    /// the exception text under it.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for record in lock(&self.inner.records).iter() {
            let line = Record {
                message: format!("{:<8} {} {}", record.levelname, record.name, record.message),
                ..record.clone()
            };
            text.push_str(&default_format(&line));
            text.push('\n');
        }
        text
    }

    pub fn messages(&self) -> Vec<String> {
        lock(&self.inner.records)
            .iter()
            .map(|r| r.message.clone())
            .collect()
    }

    pub fn clear(&self) {
        lock(&self.inner.records).clear();
    }

    /// caplog.set_level(level, logger) / at_level: the logger's level ("" is the root) and the capture's
    /// own level, put back at the drop.
    pub fn set_level(&self, level: i32, logger: &str) {
        let key = table_key(logger).to_string();
        self.with_own_table(|t| {
            let mut saved = lock(&self.saved_levels);
            if !saved.iter().any(|(name, _)| *name == key) {
                saved.push((key.clone(), t.get(&key).map_or(NOTSET, |conf| conf.level)));
            }
            t.set_level(&key, level);
        });
        self.inner.level.store(level, Ordering::SeqCst);
    }

    fn with_own_table<R>(&self, f: impl FnOnce(&mut Table) -> R) -> R {
        match &self.table {
            Some(table) => f(&mut lock(table)),
            None => f(&mut lock(&GLOBAL_TABLE)),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let saved = std::mem::take(&mut *lock(&self.saved_levels));
        self.with_own_table(|t| {
            for (name, level) in saved.into_iter().rev() {
                t.get_mut(&name).level = level;
            }
        });
        if let Some(previous) = self.previous.take() {
            set_context(previous);
        }
    }
}

/// Tests that change levels or handlers: from this call the calling thread (and the threads `rt` starts
/// from it) works on a copy of the configuration; at the drop every logger is as it was at the call.
pub fn restore_on_drop() -> ConfigGuard {
    let mut context = current_context();
    context.table = Some(Arc::new(Mutex::new(snapshot_table())));
    let previous = set_context(context);
    ConfigGuard {
        previous: Some(previous),
        _not_send: std::marker::PhantomData,
    }
}

pub struct ConfigGuard {
    previous: Option<Context>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for ConfigGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            set_context(previous);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Boom;
    impl std::fmt::Display for Boom {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("it broke")
        }
    }
    impl std::error::Error for Boom {}
    impl PyException for Boom {
        fn class_name(&self) -> &str {
            "ValueError"
        }
        fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
            self
        }
    }

    #[test]
    fn test_level_names() {
        assert_eq!(level_name(WARNING), "WARNING");
        assert_eq!(level_name(CRITICAL), "CRITICAL");
        assert_eq!(level_name(NOTSET), "NOTSET");
        assert_eq!(level_name(25), "Level 25");
    }

    #[test]
    fn test_levels_follow_parents_and_import_level() {
        let _guard = restore_on_drop();
        let child = Logger::new("t_levels.a.b");
        assert_eq!(child.effective_level(), WARNING);
        Logger::new("t_levels.a").set_level(INFO);
        assert_eq!(child.effective_level(), INFO);
        assert!(child.is_enabled_for(INFO));
        assert!(!child.is_enabled_for(DEBUG));
        let imported = Logger::with_level("t_levels.imp", DEBUG);
        assert_eq!(imported.effective_level(), DEBUG);
        let overridden = Logger::with_level("t_levels.over", DEBUG);
        Logger::new("t_levels.over").set_level(ERROR);
        assert_eq!(overridden.effective_level(), ERROR);
        assert_eq!(Logger::new("root").effective_level(), WARNING);
    }

    #[test]
    fn test_capture_levels_propagation_and_text() {
        let _guard = restore_on_drop();
        let cap = capture();
        let logger = Logger::new("t_cap.mod");
        logger.info("not seen");
        logger.warning("seen");
        cap.set_level(INFO, "");
        logger.info("now seen");
        logger.debug("still not");
        logger.exception("failed", &Boom);
        assert_eq!(cap.messages(), vec!["seen", "now seen", "failed"]);
        assert_eq!(
            cap.text(),
            "WARNING  t_cap.mod seen\nINFO     t_cap.mod now seen\nERROR    t_cap.mod failed\nValueError: it broke\n"
        );
        assert_eq!(
            cap.records()[2].exc_text.as_deref(),
            Some("ValueError: it broke")
        );
        Logger::new("t_cap").set_propagate(false);
        // INFO: below the last resort, which writes WARNING and above when no handler is found.
        logger.info("blocked");
        assert_eq!(cap.messages().len(), 3);
        cap.clear();
        assert!(cap.records().is_empty());
        Logger::new("").info("from root");
        assert_eq!(cap.records()[0].name, "root");
        drop(cap);
        assert_eq!(Logger::new("").effective_level(), WARNING);
    }

    #[test]
    fn test_restore_on_drop_undoes_configuration() {
        let logger = Logger::new("t_restore.x");
        {
            let _guard = restore_on_drop();
            logger.set_level(DEBUG);
            logger.add_handler(Handler::stream(Stream::Stderr));
            let same = Handler::stream(Stream::Stdout).set_level(INFO);
            logger.add_handler(same.clone());
            logger.add_handler(same);
            assert_eq!(logger.handler_count(), 2);
            assert_eq!(logger.effective_level(), DEBUG);
            logger.clear_handlers();
            assert_eq!(logger.handler_count(), 0);
        }
        assert_eq!(logger.handler_count(), 0);
        assert_eq!(logger.effective_level(), WARNING);
    }

    #[test]
    fn test_capture_follows_context_into_threads() {
        let cap = capture();
        let handle = context_handle();
        std::thread::spawn(move || {
            let _entered = handle.enter();
            Logger::new("t_thread").warning("from a worker");
        })
        .join()
        .unwrap();
        assert_eq!(cap.messages(), vec!["from a worker"]);
    }

    #[test]
    fn test_backslash_escaped_bytes() {
        assert_eq!(backslash_escaped_bytes("a\u{10DCFE}b"), "a\\udcfeb");
        assert_eq!(backslash_escaped_bytes("plain"), "plain");
        assert_eq!(
            utf8_encode_error("bad\u{10DCFE}.py").as_deref(),
            Some("'utf-8' codec can't encode character '\\udcfe' in position 3: surrogates not allowed")
        );
        assert_eq!(
            utf8_encode_error("ab\u{10DC80}\u{10DC81}c").as_deref(),
            Some("'utf-8' codec can't encode characters in position 2-3: surrogates not allowed")
        );
        assert_eq!(utf8_encode_error("fine"), None);
    }
}
