//! A name of a module that tests replace (pytest's monkeypatch.setattr).
//!
//! Python's tests replace a module-level name for the whole process; `cargo test` runs many tests at once
//! in one process, so a value set here is kept in a *store* that belongs to the setting thread and to the
//! threads `crate::rt` starts from it (`rt::thread_context`). Those threads share the one store, as the
//! threads of one Python process share its modules: a value set by any of them is seen by all of them,
//! and by no other test.
//!
//! In the installed program no value is ever set: `get` is `None` and the code uses the real thing.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The key of a value in a store: the Python dotted name and the Rust type it holds.
type Key = (&'static str, TypeId);
type Value = Arc<dyn Any + Send + Sync>;

/// The values set by one test (one thread and the threads started from it).
pub(crate) struct Store {
    id: u64,
    values: Mutex<HashMap<Key, Value>>,
}

static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);

impl Store {
    fn new() -> Store {
        Store {
            id: NEXT_STORE_ID.fetch_add(1, Ordering::Relaxed),
            values: Mutex::new(HashMap::new()),
        }
    }

    /// A number no other store has: the identity of the test (or of the program) this store belongs to.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    fn values(&self) -> MutexGuard<'_, HashMap<Key, Value>> {
        // A test that panicked while it held the lock leaves plain data behind: keep using it.
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

thread_local! {
    /// The store of the calling thread: none until a value is set or a thread context is taken.
    static CURRENT: RefCell<Option<Arc<Store>>> = const { RefCell::new(None) };
}

/// The calling thread's store, made when it has none (`rt::thread_context` hands it to a new thread).
pub(crate) fn current_store() -> Arc<Store> {
    CURRENT.with(|current| {
        current
            .borrow_mut()
            .get_or_insert_with(|| Arc::new(Store::new()))
            .clone()
    })
}

fn current_store_if_any() -> Option<Arc<Store>> {
    CURRENT.with(|current| current.borrow().clone())
}

/// From this call to the drop of the guard the calling thread uses `store` (then the store it had before).
pub(crate) fn enter_store(store: Arc<Store>) -> StoreGuard {
    let previous = CURRENT.with(|current| current.borrow_mut().replace(store));
    StoreGuard {
        previous,
        _not_send: std::marker::PhantomData,
    }
}

/// Puts the thread's store back as it was before `enter_store`.
pub(crate) struct StoreGuard {
    previous: Option<Arc<Store>>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for StoreGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

pub struct Patch<T: Clone + Send + Sync + 'static> {
    name: &'static str,
    _marker: std::marker::PhantomData<fn() -> T>,
}

impl<T: Clone + Send + Sync + 'static> Patch<T> {
    pub const fn new(name: &'static str) -> Patch<T> {
        Patch {
            name,
            _marker: std::marker::PhantomData,
        }
    }

    /// The Python dotted name this seam stands for.
    pub fn name(&self) -> &'static str {
        self.name
    }

    fn key(&self) -> Key {
        (self.name, TypeId::of::<T>())
    }

    /// The value a test set, seen from the calling thread; `None` when no test set one.
    pub fn get(&self) -> Option<T> {
        let store = current_store_if_any()?;
        let value = store.values().get(&self.key()).cloned()?;
        value.downcast_ref::<T>().cloned()
    }

    /// The value a test set, else `real`.
    pub fn get_or(&self, real: T) -> T {
        self.get().unwrap_or(real)
    }

    /// Sets the value until the guard is dropped (then the value before, or none).
    pub fn set(&self, value: T) -> PatchGuard {
        let store = current_store();
        let key = self.key();
        let previous = store.values().insert(key, Arc::new(value) as Value);
        PatchGuard {
            store,
            key,
            previous,
        }
    }
}

/// Undoes one `Patch::set` when dropped.
pub struct PatchGuard {
    store: Arc<Store>,
    key: Key,
    previous: Option<Value>,
}

impl Drop for PatchGuard {
    fn drop(&mut self) {
        let mut values = self.store.values();
        match self.previous.take() {
            Some(previous) => {
                values.insert(self.key, previous);
            }
            None => {
                values.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static NUMBER: Patch<i32> = Patch::new("tests.module.NUMBER");
    static TEXT: Patch<String> = Patch::new("tests.module.TEXT");

    #[test]
    fn test_get_is_none_when_no_test_set_a_value() {
        assert_eq!(NUMBER.get(), None);
        assert_eq!(NUMBER.get_or(7), 7);
    }

    #[test]
    fn test_set_until_the_guard_is_dropped_then_the_value_before() {
        {
            let _outer = NUMBER.set(1);
            assert_eq!(NUMBER.get(), Some(1));
            {
                let _inner = NUMBER.set(2);
                assert_eq!(NUMBER.get_or(7), 2);
            }
            assert_eq!(NUMBER.get(), Some(1));
        }
        assert_eq!(NUMBER.get(), None);
    }

    #[test]
    fn test_two_names_are_two_values() {
        let _number = NUMBER.set(3);
        assert_eq!(TEXT.get(), None);
        let _text = TEXT.set("x".to_string());
        assert_eq!(TEXT.get().as_deref(), Some("x"));
        assert_eq!(NUMBER.get(), Some(3));
        assert_eq!(NUMBER.name(), "tests.module.NUMBER");
    }

    #[test]
    fn test_another_thread_does_not_see_the_value() {
        let _number = NUMBER.set(4);
        let seen = std::thread::spawn(|| NUMBER.get()).join().expect("thread");
        assert_eq!(seen, None);
    }

    #[test]
    fn test_a_thread_that_enters_the_store_shares_it() {
        let _number = NUMBER.set(5);
        let store = current_store();
        let id = store.id();
        let (seen, same_id) = std::thread::spawn(move || {
            let _entered = enter_store(store);
            let seen = NUMBER.get();
            // A value the worker sets is seen by the test's thread too (one process in Python).
            std::mem::forget(TEXT.set("from worker".to_string()));
            (seen, current_store().id() == id)
        })
        .join()
        .expect("thread");
        assert_eq!(seen, Some(5));
        assert!(same_id);
        assert_eq!(TEXT.get().as_deref(), Some("from worker"));
    }

    #[test]
    fn test_the_store_guard_puts_the_store_before_back() {
        let _number = NUMBER.set(6);
        {
            let _other = enter_store(Arc::new(Store::new()));
            assert_eq!(NUMBER.get(), None);
        }
        assert_eq!(NUMBER.get(), Some(6));
    }
}
