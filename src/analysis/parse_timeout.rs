//! The parse limit of one file and the error type of the analyzers.
//!
//! The source's `TimeoutError(BaseException)` and `timeout(seconds)` (call_graph_analyzer.py:37-71) stop the
//! analysis of one file with SIGALRM, on the main thread of a Unix system only. Here the limit is a deadline of
//! the calling thread, set by a guard (`timeout`) and asked by the code itself (`check`, `frame`). A passed
//! deadline is `ParseTimeout`, which is not a `PyException`: no arm that stands for `except Exception` can take
//! it, and every function between the check and `analyze_code_file` passes it up unchanged.

use std::cell::Cell;
use std::fmt;
use std::time::{Duration, Instant};

use crate::py::exceptions::{AnyError, PyException};
use crate::py::patch::Patch;

/// `TimeoutError(BaseException)`: the analysis of one file went past its limit.
/// NOT a `PyException`: it cannot become an `AnyError`. Display is `File parsing exceeded {seconds}s timeout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseTimeout {
    pub seconds: u64,
}

impl ParseTimeout {
    /// `type(e).__name__`
    pub fn class_name(&self) -> &'static str {
        "TimeoutError"
    }
}

impl fmt::Display for ParseTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "File parsing exceeded {}s timeout", self.seconds)
    }
}

impl std::error::Error for ParseTimeout {}

/// What ends the analysis of one file early.
#[derive(Debug)]
pub enum AnalyzeError {
    /// An Exception of Python: the source's `except Exception` arms take it.
    Exception(AnyError),
    /// The parse limit: only `CallGraphAnalyzer::analyze_code_file` takes it.
    Timeout(ParseTimeout),
}

pub type AnalyzeResult<T> = Result<T, AnalyzeError>;

impl AnalyzeError {
    /// `type(e).__name__`
    pub fn class_name(&self) -> &str {
        match self {
            AnalyzeError::Exception(e) => e.class_name(),
            AnalyzeError::Timeout(t) => t.class_name(),
        }
    }

    /// `except Exception as e`: `let e = err.exception()?;` gives the exception; a time-out goes on to the
    /// caller unchanged.
    pub fn exception(self) -> Result<AnyError, ParseTimeout> {
        match self {
            AnalyzeError::Exception(e) => Ok(e),
            AnalyzeError::Timeout(t) => Err(t),
        }
    }

    /// The time-out, when this is one.
    pub fn timeout(&self) -> Option<&ParseTimeout> {
        match self {
            AnalyzeError::Exception(_) => None,
            AnalyzeError::Timeout(t) => Some(t),
        }
    }
}

impl fmt::Display for AnalyzeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnalyzeError::Exception(e) => fmt::Display::fmt(e, f),
            AnalyzeError::Timeout(t) => fmt::Display::fmt(t, f),
        }
    }
}

impl From<AnyError> for AnalyzeError {
    fn from(e: AnyError) -> Self {
        AnalyzeError::Exception(e)
    }
}

impl<E: PyException> From<E> for AnalyzeError {
    fn from(e: E) -> Self {
        AnalyzeError::Exception(Box::new(e))
    }
}

impl From<ParseTimeout> for AnalyzeError {
    fn from(e: ParseTimeout) -> Self {
        AnalyzeError::Timeout(e)
    }
}

/// `try: <body> except Exception as e: <arm>` around analyzer code:
/// `match except_exception(body())? { Ok(v) => .., Err(e) => <arm> }`. `Ok(Ok(v))` is the body's value,
/// `Ok(Err(e))` the exception for the arm, `Err(timeout)` leaves with `?`.
pub fn except_exception<T>(result: AnalyzeResult<T>) -> Result<Result<T, AnyError>, ParseTimeout> {
    match result {
        Ok(v) => Ok(Ok(v)),
        Err(AnalyzeError::Exception(e)) => Ok(Err(e)),
        Err(AnalyzeError::Timeout(t)) => Err(t),
    }
}

/// The seconds `_analyze_code_file` gives one file (`with timeout(30):`).
pub const FILE_TIMEOUT_SECONDS: u64 = 30;

thread_local! {
    /// The calling thread's deadline and the seconds it was set with (the text of the error).
    static DEADLINE: Cell<Option<(Instant, u64)>> = const { Cell::new(None) };
}

/// `with timeout(seconds):` as a guard. On Unix and on the main thread the calling thread gets a deadline
/// `seconds` from now; `seconds == 0` sets none (`signal.alarm(0)` cancels the alarm). Anywhere else the
/// guard does nothing and the body runs with no limit. The drop takes the deadline away (`signal.alarm(0)`).
pub fn timeout(seconds: u64) -> TimeoutGuard {
    let active = cfg!(unix) && crate::rt::is_main_thread();
    if active {
        let deadline = if seconds > 0 {
            Instant::now()
                .checked_add(Duration::from_secs(seconds))
                .map(|at| (at, seconds))
        } else {
            None
        };
        DEADLINE.with(|d| d.set(deadline));
    }
    TimeoutGuard {
        active,
        _not_send: std::marker::PhantomData,
    }
}

/// Not `Send`: it is dropped on the thread that made it.
#[must_use]
pub struct TimeoutGuard {
    /// Whether `timeout` touched the thread's alarm (the main thread of a Unix system).
    active: bool,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for TimeoutGuard {
    fn drop(&mut self) {
        if self.active {
            DEADLINE.with(|d| d.set(None));
        }
    }
}

/// The seam of tests/test_parse_timeout.py (`monkeypatch.setattr(call_graph_analyzer, "timeout", ..)`).
pub type TimeoutFn = std::sync::Arc<dyn Fn(u64) -> TimeoutGuard + Send + Sync>;
pub static TIMEOUT: Patch<TimeoutFn> =
    Patch::new("codewiki.src.be.dependency_analyzer.analysis.call_graph_analyzer.timeout");

/// What `analyze_code_file` calls: the function a test set in `TIMEOUT`, else `timeout`.
pub fn enter(seconds: u64) -> TimeoutGuard {
    match TIMEOUT.get() {
        Some(patched) => patched(seconds),
        None => timeout(seconds),
    }
}

/// `Ok` when the calling thread has no deadline or it has not passed. From the deadline on,
/// `Err(ParseTimeout { seconds })` at every call until the guard is dropped.
pub fn check() -> Result<(), ParseTimeout> {
    match DEADLINE.with(Cell::get) {
        Some((at, seconds)) if Instant::now() >= at => Err(ParseTimeout { seconds }),
        _ => Ok(()),
    }
}

/// `check().is_err()`: for a callback of a library that asks "stop?".
pub fn expired() -> bool {
    check().is_err()
}

/// The time left: `None` with no deadline, `Some(Duration::ZERO)` once it has passed.
pub fn remaining() -> Option<Duration> {
    DEADLINE
        .with(Cell::get)
        .map(|(at, _)| at.saturating_duration_since(Instant::now()))
}

/// One level of a walk: `check()?`, then one Python frame (`py::recursion::frame`).
pub fn frame<T>(body: impl FnOnce() -> AnalyzeResult<T>) -> AnalyzeResult<T> {
    check()?;
    crate::py::recursion::frame(body)
}

/// `frame` for a level that is `n` Python frames (`py::recursion::frames`).
pub fn frames<T>(n: usize, body: impl FnOnce() -> AnalyzeResult<T>) -> AnalyzeResult<T> {
    check()?;
    crate::py::recursion::frames(n, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::{downcast, BuiltinError};

    #[test]
    fn test_check_is_ok_without_a_deadline() {
        assert_eq!(check(), Ok(()));
        assert!(!expired());
        assert_eq!(remaining(), None);
    }

    #[test]
    fn test_check_fails_after_the_deadline_until_the_guard_drops() {
        if !cfg!(unix) {
            return;
        }
        let _main = crate::rt::as_main_thread();
        {
            let _limit = timeout(1);
            assert_eq!(check(), Ok(()));
            assert!(remaining().is_some_and(|left| left > Duration::ZERO));
            std::thread::sleep(Duration::from_millis(1100));
            let err = check().expect_err("the deadline has passed");
            assert_eq!(err, ParseTimeout { seconds: 1 });
            assert_eq!(err.to_string(), "File parsing exceeded 1s timeout");
            assert_eq!(err.class_name(), "TimeoutError");
            // The same error again if the code asks again.
            assert!(expired());
            assert_eq!(remaining(), Some(Duration::ZERO));
            let walked = frame(|| Ok(()));
            assert!(matches!(walked, Err(AnalyzeError::Timeout(_))));
        }
        assert_eq!(check(), Ok(()));
        assert_eq!(remaining(), None);
    }

    #[test]
    fn test_timeout_sets_no_deadline_off_the_main_thread() {
        assert!(!crate::rt::is_main_thread());
        let _limit = timeout(1);
        assert_eq!(remaining(), None);
        assert_eq!(check(), Ok(()));
        // seconds == 0 sets none on the main thread either.
        let _main = crate::rt::as_main_thread();
        let _zero = timeout(0);
        assert_eq!(remaining(), None);
    }

    #[test]
    fn test_a_timeout_passes_an_except_exception_arm() {
        let timed_out: AnalyzeResult<u32> = Err(ParseTimeout { seconds: 30 }.into());
        assert_eq!(
            except_exception(timed_out).expect_err("a time-out is not caught"),
            ParseTimeout { seconds: 30 }
        );

        let raised: AnalyzeResult<u32> = Err(BuiltinError::ValueError("bad".to_string()).into());
        match except_exception(raised) {
            Ok(Err(e)) => {
                assert_eq!(e.class_name(), "ValueError");
                assert_eq!(e.to_string(), "bad");
            }
            other => panic!("expected the exception for the arm, got {other:?}"),
        }

        assert_eq!(
            except_exception(Ok::<u32, AnalyzeError>(7))
                .ok()
                .and_then(Result::ok),
            Some(7)
        );

        let err: AnalyzeError = ParseTimeout { seconds: 30 }.into();
        assert_eq!(err.class_name(), "TimeoutError");
        assert_eq!(err.to_string(), "File parsing exceeded 30s timeout");
        assert!(err.timeout().is_some());
        assert!(err.exception().is_err());
    }

    /// A function of an analyzer that calls itself `levels` times.
    fn walk(levels: usize) -> AnalyzeResult<usize> {
        frame(|| {
            if levels == 0 {
                Ok(crate::py::recursion::depth())
            } else {
                walk(levels - 1)
            }
        })
    }

    #[test]
    fn test_frame_gives_recursion_error_past_the_limit() {
        assert_eq!(walk(999).expect("1000 frames fit"), 1000);
        let err = walk(1000).expect_err("1001 frames do not fit");
        assert_eq!(err.class_name(), "RecursionError");
        assert_eq!(err.to_string(), "maximum recursion depth exceeded");
        let e = err.exception().expect("an Exception, not a time-out");
        assert!(matches!(
            downcast::<BuiltinError>(&e),
            Some(BuiltinError::RecursionError(_))
        ));
        assert_eq!(crate::py::recursion::depth(), 0);
    }

    #[test]
    fn test_enter_uses_the_patched_timeout() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = calls.clone();
        let _patch = TIMEOUT.set(std::sync::Arc::new(move |seconds| {
            if let Ok(mut list) = seen.lock() {
                list.push(seconds);
            }
            timeout(0)
        }));
        let _guard = enter(FILE_TIMEOUT_SECONDS);
        assert_eq!(
            calls.lock().map(|l| l.clone()).unwrap_or_default(),
            vec![30]
        );
    }
}
