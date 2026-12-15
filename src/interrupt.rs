//! Ctrl-C (Python's KeyboardInterrupt).
//!
//! One watcher thread is the only signal handling of the program. On Ctrl-C it either hands the interrupt
//! to the code as a value (a `cooperative` scope is alive and holds no untaken interrupt: its flag is set
//! and its `catch` waiters are woken), or it ends the process the way the innermost handler says (after the
//! `on_interrupt` clean-ups).

use std::cell::RefCell;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Poll, Waker};

use crate::py::exceptions::{BaseError, Raised};

/// The exit code when Ctrl-C ends the process and no handler is entered (128 + SIGINT).
const DEFAULT_EXIT_CODE: i32 = 130;

/// Locks a mutex of this module; a panic elsewhere never makes the plain data here unusable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The identity of the test (or the program) the calling thread works for: the id of its `py::patch`
/// store, which `rt` carries into the threads it starts.
fn context_id() -> u64 {
    crate::py::patch::current_store().id()
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------------------------------
// The cooperative scope

/// The interrupt state of one thread that entered `cooperative()`.
pub(crate) struct Scope {
    /// An interrupt was handed to the scope and the code has not taken it yet.
    flag: AtomicBool,
    /// How many interrupts the code took through `catch` (read by `rt::run`).
    delivered: AtomicU64,
    /// The `catch` futures that wait: woken when an interrupt arrives.
    wakers: Mutex<Vec<Waker>>,
}

impl Scope {
    fn new() -> Scope {
        Scope {
            flag: AtomicBool::new(false),
            delivered: AtomicU64::new(0),
            wakers: Mutex::new(Vec::new()),
        }
    }

    fn pending(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Hands an interrupt to the scope and wakes its waiters.
    fn deliver(&self) {
        self.flag.store(true, Ordering::SeqCst);
        let wakers: Vec<Waker> = std::mem::take(&mut *lock(&self.wakers));
        for waker in wakers {
            waker.wake();
        }
    }

    /// Takes the interrupt that waits, if any (one Ctrl-C is taken once).
    fn take(&self) -> bool {
        self.flag.swap(false, Ordering::SeqCst)
    }

    fn register(&self, waker: &Waker) {
        let mut wakers = lock(&self.wakers);
        if !wakers.iter().any(|known| known.will_wake(waker)) {
            wakers.push(waker.clone());
        }
    }
}

/// The scopes alive in the process (one per thread that entered `cooperative`), for the watcher.
static SCOPES: Mutex<Vec<Arc<Scope>>> = Mutex::new(Vec::new());

thread_local! {
    /// The calling thread's scope and how many `cooperative()` guards hold it.
    static MY_SCOPE: RefCell<Option<(Arc<Scope>, usize)>> = const { RefCell::new(None) };
}

fn my_scope() -> Option<Arc<Scope>> {
    MY_SCOPE.with(|mine| mine.borrow().as_ref().map(|(scope, _)| scope.clone()))
}

/// How many interrupts the calling thread's scope gave to the code through `catch` so far (`None`: no
/// scope). `rt::run` compares two readings to know whether a `CancelledError` came from a Ctrl-C.
pub(crate) fn delivered_count() -> Option<u64> {
    my_scope().map(|scope| scope.delivered.load(Ordering::SeqCst))
}

/// From this call to the drop of the guard a Ctrl-C is handed to the code of THIS thread, through `catch`
/// and `check`. A second `cooperative()` on a thread that has a scope is the same scope.
pub fn cooperative() -> CooperativeGuard {
    MY_SCOPE.with(|mine| {
        let mut mine = mine.borrow_mut();
        match mine.as_mut() {
            Some((_, holders)) => *holders += 1,
            None => {
                let scope = Arc::new(Scope::new());
                lock(&SCOPES).push(scope.clone());
                *mine = Some((scope, 1));
            }
        }
    });
    CooperativeGuard {
        _not_send: std::marker::PhantomData,
    }
}

/// Ends the calling thread's share of its `cooperative` scope when dropped.
pub struct CooperativeGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for CooperativeGuard {
    fn drop(&mut self) {
        MY_SCOPE.with(|mine| {
            let mut mine = mine.borrow_mut();
            let last = match mine.as_mut() {
                Some((_, holders)) => {
                    *holders -= 1;
                    *holders == 0
                }
                None => false,
            };
            if last {
                if let Some((scope, _)) = mine.take() {
                    lock(&SCOPES).retain(|alive| !Arc::ptr_eq(alive, &scope));
                }
            }
        });
    }
}

/// `try: <body with awaits> except (KeyboardInterrupt / asyncio.CancelledError / BaseException)`: polls
/// `body` first; while it is pending and the scope's flag is set, takes the flag, drops `body` and returns
/// `Err(Raised::Base(BaseError::CancelledError("")))`. With no scope on the thread it is `body.await`.
pub async fn catch<T, F: Future<Output = Result<T, Raised>>>(body: F) -> Result<T, Raised> {
    let scope = match my_scope() {
        Some(scope) => scope,
        None => return body.await,
    };
    let mut body = std::pin::pin!(body);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(result) = body.as_mut().poll(cx) {
            return Poll::Ready(result);
        }
        let cancelled = || {
            scope.delivered.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Err(Raised::Base(BaseError::CancelledError(String::new()))))
        };
        if scope.take() {
            return cancelled();
        }
        scope.register(cx.waker());
        // The watcher may have set the flag between the look above and the registration.
        if scope.take() {
            return cancelled();
        }
        Poll::Pending
    })
    .await
}

/// Sync code of `generate` outside the event loop: `Err(KeyboardInterrupt(""))` once when an interrupt
/// waits in the calling thread's scope; Ok when none waits or there is no scope.
pub fn check() -> Result<(), BaseError> {
    match my_scope() {
        Some(scope) if scope.take() => Err(BaseError::KeyboardInterrupt(String::new())),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------------------------------
// Handlers and clean-ups: what ends the process

type Handler = Arc<dyn Fn() -> i32 + Send + Sync>;
type Cleanup = Arc<dyn Fn() + Send + Sync>;

/// One entry of a stack: its id, the context (test) that entered it, the value.
struct Entry<T> {
    id: u64,
    context: u64,
    value: T,
}

static HANDLERS: Mutex<Vec<Entry<Handler>>> = Mutex::new(Vec::new());
static CLEANUPS: Mutex<Vec<Entry<Cleanup>>> = Mutex::new(Vec::new());

/// What Ctrl-C does while the guard lives: the handler prints what Python prints there and returns the
/// exit code. The innermost (last entered) handler wins.
pub fn enter(handler: Arc<dyn Fn() -> i32 + Send + Sync>) -> InterruptGuard {
    let id = next_id();
    lock(&HANDLERS).push(Entry {
        id,
        context: context_id(),
        value: handler,
    });
    InterruptGuard { id }
}

/// Removes its handler when dropped.
pub struct InterruptGuard {
    id: u64,
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        lock(&HANDLERS).retain(|entry| entry.id != self.id);
    }
}

/// A clean-up to run before the process ends on Ctrl-C.
pub fn on_interrupt(cleanup: Arc<dyn Fn() + Send + Sync>) -> CleanupGuard {
    let id = next_id();
    lock(&CLEANUPS).push(Entry {
        id,
        context: context_id(),
        value: cleanup,
    });
    CleanupGuard { id }
}

/// Removes its clean-up when dropped.
pub struct CleanupGuard {
    id: u64,
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        lock(&CLEANUPS).retain(|entry| entry.id != self.id);
    }
}

/// Runs the clean-ups, then the innermost handler, of `context` (every context when `None`), and gives the
/// exit code (130 with no handler). The locks are not held while they run: a handler may enter or drop
/// guards of its own.
fn run_handlers(context: Option<u64>) -> i32 {
    let matches = |entry_context: u64| context.is_none_or(|wanted| wanted == entry_context);
    let cleanups: Vec<Cleanup> = lock(&CLEANUPS)
        .iter()
        .filter(|entry| matches(entry.context))
        .map(|entry| entry.value.clone())
        .collect();
    for cleanup in cleanups {
        cleanup();
    }
    let handler: Option<Handler> = lock(&HANDLERS)
        .iter()
        .rev()
        .find(|entry| matches(entry.context))
        .map(|entry| entry.value.clone());
    match handler {
        Some(handler) => handler(),
        None => DEFAULT_EXIT_CODE,
    }
}

// ---------------------------------------------------------------------------------------------------
// The watcher

static WATCHER_STARTED: AtomicBool = AtomicBool::new(false);

/// What the watcher does on one Ctrl-C: `true` when the interrupt went to the code, `false` when the
/// process must end.
fn hand_to_scopes() -> bool {
    let scopes: Vec<Arc<Scope>> = lock(&SCOPES).clone();
    if scopes.is_empty() || scopes.iter().any(|scope| scope.pending()) {
        return false;
    }
    for scope in scopes {
        scope.deliver();
    }
    true
}

/// fn main only: starts the ONE watcher thread (a current-thread runtime awaiting `ctrl_c()`).
pub fn start_watcher() {
    if WATCHER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        // No watcher: Ctrl-C then ends the process the system's way.
        Err(_) => return,
    };
    // The handler is installed here, before the thread starts, so no Ctrl-C after this call is missed.
    let mut signal = match runtime.block_on(async { install_signal() }) {
        Some(signal) => signal,
        None => return,
    };
    let spawned = std::thread::Builder::new()
        .name("ctrl-c watcher".to_string())
        .spawn(move || {
            runtime.block_on(async move {
                loop {
                    if !signal.recv().await {
                        return;
                    }
                    if !hand_to_scopes() {
                        let code = run_handlers(None);
                        std::process::exit(code);
                    }
                }
            });
        });
    if spawned.is_err() {
        WATCHER_STARTED.store(false, Ordering::SeqCst);
    }
}

/// One Ctrl-C after another, as `tokio::signal` gives them.
struct Signal {
    #[cfg(unix)]
    inner: tokio::signal::unix::Signal,
    #[cfg(windows)]
    inner: tokio::signal::windows::CtrlC,
}

impl Signal {
    /// The next Ctrl-C; `false` when no more can come.
    async fn recv(&mut self) -> bool {
        self.inner.recv().await.is_some()
    }
}

fn install_signal() -> Option<Signal> {
    #[cfg(unix)]
    {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .ok()
            .map(|inner| Signal { inner })
    }
    #[cfg(windows)]
    {
        tokio::signal::windows::ctrl_c()
            .ok()
            .map(|inner| Signal { inner })
    }
}

/// For tests: what the watcher would do now for the CALLING thread, without ending the process: `None`
/// when the interrupt was handed to the thread's `cooperative` scope (its flag is set), else the clean-ups
/// and the handler of the calling thread's test are run and `Some(code)` is the exit code.
pub fn simulate() -> Option<i32> {
    if let Some(scope) = my_scope() {
        if !scope.pending() {
            scope.deliver();
            return None;
        }
    }
    Some(run_handlers(Some(context_id())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn is_cancelled(result: &Result<i32, Raised>) -> bool {
        matches!(result, Err(Raised::Base(BaseError::CancelledError(message))) if message.is_empty())
    }

    #[test]
    fn test_check_is_ok_with_no_scope_and_gives_one_keyboard_interrupt_in_a_scope() {
        assert!(check().is_ok());
        let _scope = cooperative();
        assert!(check().is_ok());
        assert_eq!(simulate(), None);
        assert_eq!(check(), Err(BaseError::KeyboardInterrupt(String::new())));
        assert!(check().is_ok());
    }

    #[test]
    fn test_simulate_without_scope_runs_the_clean_ups_and_the_innermost_handler() {
        assert_eq!(simulate(), Some(130));
        let cleaned = Arc::new(AtomicUsize::new(0));
        let counter = cleaned.clone();
        let _cleanup = on_interrupt(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let _outer = enter(Arc::new(|| 1));
        {
            let _inner = enter(Arc::new(|| 130));
            assert_eq!(simulate(), Some(130));
        }
        assert_eq!(simulate(), Some(1));
        assert_eq!(cleaned.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_a_second_interrupt_before_the_first_is_taken_ends_the_process() {
        let _handler = enter(Arc::new(|| 1));
        let _scope = cooperative();
        let _same = cooperative();
        assert_eq!(simulate(), None);
        assert_eq!(simulate(), Some(1));
        assert!(check().is_err());
        assert_eq!(simulate(), None);
    }

    #[test]
    fn test_the_scope_ends_with_its_last_guard() {
        let outer = cooperative();
        {
            let _inner = cooperative();
        }
        assert!(delivered_count().is_some());
        drop(outer);
        assert!(delivered_count().is_none());
        assert_eq!(simulate(), Some(130));
    }

    #[test]
    fn test_catch_with_no_scope_is_the_body() {
        let result = crate::rt::block_on(catch(async { Ok::<i32, Raised>(3) }));
        assert!(matches!(result, Ok(3)));
    }

    #[test]
    fn test_catch_gives_cancelled_error_to_the_innermost_waiting_arm() {
        let _scope = cooperative();
        let result = crate::rt::block_on(catch(async {
            let inner = catch(async {
                assert_eq!(simulate(), None);
                std::future::pending::<()>().await;
                Ok::<i32, Raised>(0)
            })
            .await;
            assert!(is_cancelled(&inner));
            Ok::<i32, Raised>(5)
        }));
        assert!(matches!(result, Ok(5)));
        assert_eq!(delivered_count(), Some(1));
    }

    #[test]
    fn test_catch_returns_what_the_body_returns_first() {
        let _scope = cooperative();
        let result = crate::rt::block_on(catch(async {
            assert_eq!(simulate(), None);
            Err::<i32, Raised>(Raised::Base(BaseError::KeyboardInterrupt(
                "fake".to_string(),
            )))
        }));
        assert!(
            matches!(result, Err(Raised::Base(BaseError::KeyboardInterrupt(m))) if m == "fake")
        );
        // The interrupt was not taken by `catch`: it still waits for the code.
        assert!(check().is_err());
    }

    #[test]
    fn test_the_watcher_wakes_a_waiting_catch() {
        let _scope = cooperative();
        let scope = my_scope().expect("scope");
        let watcher = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(hand_to_scopes_of(&[scope]));
        });
        let result = crate::rt::block_on(catch(async {
            std::future::pending::<()>().await;
            Ok::<i32, Raised>(0)
        }));
        watcher.join().expect("watcher");
        assert!(is_cancelled(&result));
    }

    /// `hand_to_scopes` on the given scopes only (the process's list holds other tests' scopes).
    fn hand_to_scopes_of(scopes: &[Arc<Scope>]) -> bool {
        if scopes.iter().any(|scope| scope.pending()) {
            return false;
        }
        scopes.iter().for_each(|scope| scope.deliver());
        true
    }
}
