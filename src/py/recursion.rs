//! Python's recursion limit as a counted depth.
//!
//! A recursive function of the source runs its body in `frame`: one Python frame on the calling thread's
//! count. Past `LIMIT` the body is not run and the result is Python's `RecursionError`, an Exception the
//! source's own `except` arms handle. The native stack is grown on demand (crate `stacker`, named in this
//! file only), so a walk of `LIMIT` frames fits on any thread and in a debug build.

use std::cell::Cell;

use crate::py::exceptions::BuiltinError;

/// sys.getrecursionlimit()
pub const LIMIT: usize = 1000;

/// Grow the native stack when less than this is left ...
const RED_ZONE: usize = 128 * 1024;
/// ... by this much.
const STACK_STEP: usize = 2 * 1024 * 1024;

/// CPython's text of the error.
const MESSAGE: &str = "maximum recursion depth exceeded";

thread_local! {
    /// The Python frames of the calling thread (a new thread starts at 0, as a Python thread does).
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Sets the thread's count back to what it was, also when the body panics.
struct Restore(usize);

impl Drop for Restore {
    fn drop(&mut self) {
        DEPTH.with(|depth| depth.set(self.0));
    }
}

/// One Python frame: see `frames`.
pub fn frame<T, E: From<BuiltinError>>(body: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    frames(1, body)
}

/// `n` Python frames around `body`. When the count would pass `LIMIT`, `body` is not run and the result is
/// `RecursionError("maximum recursion depth exceeded")`.
pub fn frames<T, E: From<BuiltinError>>(
    n: usize,
    body: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let before = depth();
    let after = before.saturating_add(n);
    if after > LIMIT {
        return Err(BuiltinError::RecursionError(MESSAGE.to_string()).into());
    }
    DEPTH.with(|depth| depth.set(after));
    let _restore = Restore(before);
    grow(body)
}

/// The calling thread's count is `frames` from this call to the drop of the guard (then what it was).
pub fn base(frames: usize) -> BaseGuard {
    let before = DEPTH.with(|depth| depth.replace(frames));
    BaseGuard {
        before,
        _not_send: std::marker::PhantomData,
    }
}

/// Puts the thread's count back as it was before `base`.
pub struct BaseGuard {
    before: usize,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for BaseGuard {
    fn drop(&mut self) {
        DEPTH.with(|depth| depth.set(self.before));
    }
}

/// The calling thread's count now.
pub fn depth() -> usize {
    DEPTH.with(|depth| depth.get())
}

/// Stack growth alone, no count: for recursive code that has no limit in Python at that depth.
pub fn grow<T>(body: impl FnOnce() -> T) -> T {
    stacker::maybe_grow(RED_ZONE, STACK_STEP, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A function of the source that calls itself `levels` times.
    fn walk(levels: usize) -> Result<usize, BuiltinError> {
        frame(|| {
            // Some stack per level, as a tree walk has.
            let local = [levels as u8; 512];
            if levels == 0 {
                Ok(depth())
            } else {
                std::hint::black_box(&local);
                walk(levels - 1)
            }
        })
    }

    fn message(result: Result<usize, BuiltinError>) -> String {
        match result {
            Err(BuiltinError::RecursionError(text)) => text,
            other => panic!("expected RecursionError, got {other:?}"),
        }
    }

    #[test]
    fn test_limit_frames_fit_and_one_more_is_a_recursion_error() {
        assert_eq!(walk(LIMIT - 1).expect("1000 frames fit"), LIMIT);
        assert_eq!(message(walk(LIMIT)), "maximum recursion depth exceeded");
        assert_eq!(depth(), 0);
    }

    #[test]
    fn test_base_starts_the_count_and_is_undone_at_the_drop() {
        {
            let _base = base(21);
            assert_eq!(depth(), 21);
            assert_eq!(walk(LIMIT - 22).expect("fits"), LIMIT);
            assert!(walk(LIMIT - 21).is_err());
            assert_eq!(depth(), 21);
        }
        assert_eq!(depth(), 0);
    }

    #[test]
    fn test_frames_counts_n_and_does_not_run_the_body_past_the_limit() {
        let _base = base(LIMIT - 3);
        let inside = frames(3, || Ok::<usize, BuiltinError>(depth())).expect("fits");
        assert_eq!(inside, LIMIT);
        let mut ran = false;
        let result = frames(4, || {
            ran = true;
            Ok::<(), BuiltinError>(())
        });
        assert!(result.is_err());
        assert!(!ran);
        assert_eq!(depth(), LIMIT - 3);
    }

    #[test]
    fn test_a_new_thread_starts_at_zero_and_grows_its_small_stack() {
        let _base = base(500);
        let deepest = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(|| (depth(), walk(LIMIT - 1)))
            .expect("thread")
            .join()
            .expect("no stack overflow");
        assert_eq!(deepest.0, 0);
        assert_eq!(deepest.1.expect("fits"), LIMIT);
    }

    #[test]
    fn test_grow_runs_deep_code_with_no_count() {
        fn deep(n: usize) -> usize {
            grow(|| {
                let local = [1u8; 1024];
                if n == 0 {
                    0
                } else {
                    std::hint::black_box(&local);
                    deep(n - 1) + 1
                }
            })
        }
        let result = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(|| deep(5000))
            .expect("thread")
            .join()
            .expect("no stack overflow");
        assert_eq!(result, 5000);
        assert_eq!(depth(), 0);
    }
}
