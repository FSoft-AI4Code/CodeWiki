//! asyncio, threading: the runtime and the threads of the program.

use std::cell::Cell;
use std::sync::{Arc, OnceLock};
use std::thread::ThreadId;

use crate::deps::click::{streams_handle, StreamsGuard, StreamsHandle};
use crate::py::exceptions::{BaseError, Raised};
use crate::py::patch::{current_store, enter_store, Store, StoreGuard};

/// asyncio.run(fut): a new current-thread tokio runtime (`enable_all`), `block_on`, dropped at the end
/// (the drop waits for the work given to the blocking pool, as asyncio.run waits for its executor).
/// The ONE place that builds such a runtime. Never called from async code.
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the system gives no resources for an event loop (asyncio.run)");
    runtime.block_on(future)
}

/// asyncio.run(fut) on a path an interrupt can pass: `block_on(interrupt::catch(future))`; a
/// `CancelledError` that came from a Ctrl-C during this call leaves as `KeyboardInterrupt("")`, as
/// asyncio.run does; a CancelledError from elsewhere (a fake) stays one.
pub fn run<T, F: std::future::Future<Output = Result<T, Raised>>>(future: F) -> Result<T, Raised> {
    let before = crate::interrupt::delivered_count();
    let result = block_on(crate::interrupt::catch(future));
    match result {
        Err(Raised::Base(BaseError::CancelledError(_))) if interrupted_since(before) => {
            Err(Raised::Base(BaseError::KeyboardInterrupt(String::new())))
        }
        other => other,
    }
}

/// Whether the calling thread's interrupt scope gave a Ctrl-C to the code since the reading `before`.
fn interrupted_since(before: Option<u64>) -> bool {
    match crate::interrupt::delivered_count() {
        Some(now) => now > before.unwrap_or(0),
        None => false,
    }
}

// ---------------------------------------------------------------------------------------------------
// The main thread

static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();

thread_local! {
    /// How many `as_main_thread` guards the calling thread holds.
    static AS_MAIN: Cell<usize> = const { Cell::new(0) };
}

/// fn main, first line: remembers the main thread.
pub fn init_main_thread() {
    let _ = MAIN_THREAD.set(std::thread::current().id());
}

/// threading.current_thread() is threading.main_thread(): the thread of `init_main_thread`, or a thread
/// that holds an `as_main_thread` guard.
pub fn is_main_thread() -> bool {
    AS_MAIN.with(|count| count.get() > 0) || MAIN_THREAD.get() == Some(&std::thread::current().id())
}

/// Tests: the calling thread counts as the main thread until the guard is dropped. Not carried to the
/// threads `rt` starts.
pub fn as_main_thread() -> MainThreadGuard {
    AS_MAIN.with(|count| count.set(count.get() + 1));
    MainThreadGuard {
        _not_send: std::marker::PhantomData,
    }
}

/// Ends one `as_main_thread` when dropped.
pub struct MainThreadGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for MainThreadGuard {
    fn drop(&mut self) {
        AS_MAIN.with(|count| count.set(count.get().saturating_sub(1)));
    }
}

// ---------------------------------------------------------------------------------------------------
// Threads

/// threading.Thread(target=f, daemon=True).start(): the program does not wait for it at exit.
pub fn spawn_thread<F: FnOnce() + Send + 'static>(f: F) {
    let context = thread_context();
    std::thread::Builder::new()
        .spawn(move || {
            let _entered = context.enter();
            f();
        })
        .expect("can't start new thread");
}

/// asyncio.to_thread(f): tokio's blocking pool; a panic of `f` is resumed in the caller.
pub async fn spawn_blocking<T: Send + 'static, F: FnOnce() -> T + Send + 'static>(f: F) -> T {
    let context = thread_context();
    let task = tokio::task::spawn_blocking(move || {
        let _entered = context.enter();
        f()
    });
    match task.await {
        Ok(value) => value,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => panic!("the work given to a worker thread did not run: {error}"),
    }
}

/// What the two helpers carry into the new thread: the `py::patch` values, the `py::env` overlay
/// (environment and current folder, shared, not copied), the `py::logging` state with its captures and the
/// click facade's current streams. Not carried: the `as_main_thread` guard, the `interrupt::cooperative`
/// scope and the `py::recursion` count. `enter` is for a thread another library starts.
pub fn thread_context() -> ThreadContext {
    ThreadContext {
        store: current_store(),
        overlay: crate::py::env::current_overlay(),
        logging: crate::py::logging::context_handle(),
        streams: streams_handle(),
    }
}

#[derive(Clone)]
pub struct ThreadContext {
    store: Arc<Store>,
    overlay: Option<crate::py::env::Overlay>,
    logging: crate::py::logging::ContextHandle,
    streams: StreamsHandle,
}

impl ThreadContext {
    /// The calling thread works in this context until the guard is dropped (then in the one it had).
    pub fn enter(&self) -> ThreadContextGuard {
        let store = enter_store(self.store.clone());
        let overlay = crate::py::env::enter_overlay(self.overlay.clone());
        let logging = self.logging.enter();
        let streams = self.streams.enter();
        ThreadContextGuard {
            streams: Some(streams),
            logging: Some(logging),
            overlay: Some(overlay),
            store: Some(store),
        }
    }
}

/// Puts the thread's context back when dropped, in the reverse order of `enter`.
pub struct ThreadContextGuard {
    streams: Option<StreamsGuard>,
    logging: Option<crate::py::logging::ContextGuard>,
    overlay: Option<crate::py::env::EnvGuard>,
    store: Option<StoreGuard>,
}

impl Drop for ThreadContextGuard {
    fn drop(&mut self) {
        drop(self.streams.take());
        drop(self.logging.take());
        drop(self.overlay.take());
        drop(self.store.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_block_on_gives_the_output() {
        assert_eq!(block_on(async { 1 + 2 }), 3);
    }

    #[test]
    fn test_as_main_thread_is_not_carried_to_other_threads() {
        assert!(!is_main_thread());
        {
            let _main = as_main_thread();
            assert!(is_main_thread());
            assert!(!std::thread::spawn(is_main_thread).join().expect("thread"));
        }
        assert!(!is_main_thread());
    }

    #[test]
    fn test_run_turns_a_ctrl_c_cancel_into_keyboard_interrupt() {
        let _scope = crate::interrupt::cooperative();
        let result: Result<(), Raised> = run(async {
            assert_eq!(crate::interrupt::simulate(), None);
            std::future::pending::<()>().await;
            Ok(())
        });
        assert!(
            matches!(result, Err(Raised::Base(BaseError::KeyboardInterrupt(m))) if m.is_empty())
        );
    }

    #[test]
    fn test_run_keeps_a_cancelled_error_of_a_fake() {
        let _scope = crate::interrupt::cooperative();
        let result: Result<(), Raised> =
            run(async { Err(Raised::Base(BaseError::CancelledError("fake".to_string()))) });
        assert!(matches!(result, Err(Raised::Base(BaseError::CancelledError(m))) if m == "fake"));
        let ok: Result<i32, Raised> = run(async { Ok(4) });
        assert!(matches!(ok, Ok(4)));
    }
}
