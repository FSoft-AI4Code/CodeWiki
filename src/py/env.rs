//! os.environ and the current folder: the one way the program and the facades read them.
//!
//! In the installed program these are the process's own. Under a test's `isolate()` guard the calling
//! thread (and the threads `rt` starts from it, which carry the same `Overlay`) use a copy of their own:
//! `set`, `remove` and `chdir` change that copy only (decision `seams`).
//!
//! Values that are not UTF-8 are kept as Python keeps them (surrogateescape): each bad byte is the
//! code point `py::path::to_text` writes for it, and `set` turns it back into the byte.
use crate::py::exceptions::OsError;
use indexmap::IndexMap;
use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// The environment and current folder of one test.
struct OverlayState {
    vars: IndexMap<OsString, OsString>,
    cwd: PathBuf,
}

/// A test's environment and current folder, shared by the threads of that test.
/// `rt::thread_context` takes it with `current_overlay()` and enters it in the new thread.
#[derive(Clone)]
pub struct Overlay(Arc<Mutex<OverlayState>>);

impl Overlay {
    fn lock(&self) -> MutexGuard<'_, OverlayState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// From this call to the drop of the guard the calling thread uses this overlay.
    pub fn enter(&self) -> EnvGuard {
        enter_overlay(Some(self.clone()))
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

/// The overlay of the calling thread, if a test set one (for `rt` to carry it to a new thread).
pub fn current_overlay() -> Option<Overlay> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Makes `overlay` the calling thread's (None: the process's own) until the guard is dropped.
pub fn enter_overlay(overlay: Option<Overlay>) -> EnvGuard {
    let prev = CURRENT.with(|c| std::mem::replace(&mut *c.borrow_mut(), overlay));
    EnvGuard {
        prev,
        _not_send: std::marker::PhantomData,
    }
}

fn os_of(text: &str) -> OsString {
    crate::py::path::from_text(text).into_os_string()
}

fn text_of(os: &OsStr) -> String {
    crate::py::path::to_text(Path::new(os))
}

/// putenv refuses these names; os.environ never holds them.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('=') && !name.contains('\0')
}

fn process_cwd() -> PathBuf {
    match std::env::current_dir() {
        Ok(p) => p,
        // the folder was removed: Python's os.getcwd() would fail; the last known name is kept
        Err(_) => std::env::var_os("PWD")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/")),
    }
}

/// os.environ.get(name) / os.getenv(name)
pub fn var(name: &str) -> Option<String> {
    if !valid_name(name) {
        return None;
    }
    let key = os_of(name);
    match current_overlay() {
        Some(o) => o.lock().vars.get(&key).map(|v| text_of(v)),
        None => std::env::var_os(&key).map(|v| text_of(&v)),
    }
}

/// os.getenv(name, default)
pub fn var_or(name: &str, default: &str) -> String {
    var(name).unwrap_or_else(|| default.to_string())
}

/// dict(os.environ), in its order, overlay applied.
pub fn vars() -> Vec<(String, String)> {
    match current_overlay() {
        Some(o) => o
            .lock()
            .vars
            .iter()
            .map(|(k, v)| (text_of(k), text_of(v)))
            .collect(),
        None => std::env::vars_os()
            .map(|(k, v)| (text_of(&k), text_of(&v)))
            .collect(),
    }
}

/// os.environ[name] = value. A name or value the system refuses (empty, `=` or NUL in the name,
/// NUL in the value: ValueError in Python) changes nothing.
pub fn set(name: &str, value: &str) {
    if !valid_name(name) || value.contains('\0') {
        return;
    }
    let (key, val) = (os_of(name), os_of(value));
    match current_overlay() {
        Some(o) => {
            o.lock().vars.insert(key, val);
        }
        None => std::env::set_var(key, val),
    }
}

/// os.environ.pop(name, None)
pub fn remove(name: &str) {
    if !valid_name(name) {
        return;
    }
    let key = os_of(name);
    match current_overlay() {
        Some(o) => {
            o.lock().vars.shift_remove(&key);
        }
        None => std::env::remove_var(key),
    }
}

/// os.getcwd() / Path.cwd()
pub fn getcwd() -> PathBuf {
    match current_overlay() {
        Some(o) => o.lock().cwd.clone(),
        None => process_cwd(),
    }
}

/// os.chdir(path): a relative path is taken from `getcwd()`. Err as Python's (FileNotFoundError,
/// NotADirectoryError, PermissionError, with the path as given). The new folder is read back with
/// its links resolved, as the system gives it to os.getcwd().
pub fn chdir(path: &Path) -> Result<(), OsError> {
    let target = absolute(path);
    match current_overlay() {
        Some(o) => {
            let meta = std::fs::metadata(&target).map_err(|e| OsError::from_io(&e, Some(path)))?;
            if !meta.is_dir() {
                let e = not_a_directory();
                return Err(OsError::from_io(&e, Some(path)));
            }
            // a folder that cannot be entered (no search right) fails here, as chdir does
            std::fs::metadata(target.join(".")).map_err(|e| OsError::from_io(&e, Some(path)))?;
            let resolved =
                std::fs::canonicalize(&target).map_err(|e| OsError::from_io(&e, Some(path)))?;
            o.lock().cwd = resolved;
            Ok(())
        }
        None => std::env::set_current_dir(&target).map_err(|e| OsError::from_io(&e, Some(path))),
    }
}

#[cfg(unix)]
fn not_a_directory() -> std::io::Error {
    std::io::Error::from_raw_os_error(20)
}

#[cfg(not(unix))]
fn not_a_directory() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotADirectory, "Not a directory")
}

/// `path` when it is absolute, else `getcwd()` joined with it (no normalising, no look at the disk).
pub fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if path.as_os_str().is_empty() {
        getcwd()
    } else {
        getcwd().join(path)
    }
}

/// For a child program: the environment with the calling thread's overlay applied (what the caller
/// set on `command` itself stays), and its folder: the one the caller set, taken from `getcwd()`
/// when relative, else `getcwd()`.
pub fn apply_to(command: &mut std::process::Command) {
    if let Some(o) = current_overlay() {
        let own: Vec<(OsString, Option<OsString>)> = command
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
            .collect();
        let vars: Vec<(OsString, OsString)> = o
            .lock()
            .vars
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        command.env_clear();
        command.envs(vars);
        for (k, v) in own {
            match v {
                Some(v) => command.env(k, v),
                None => command.env_remove(k),
            };
        }
    }
    let dir = match command.get_current_dir() {
        Some(d) => absolute(d),
        None => getcwd(),
    };
    command.current_dir(dir);
}

/// Tests (`monkeypatch.setenv` / `delenv` / `chdir`): from this call to the drop of the guard the
/// calling thread and the threads `rt` starts from it share ONE overlay, a copy of the environment
/// and current folder seen so far. `set`, `remove` and `chdir` change the overlay only.
pub fn isolate() -> EnvGuard {
    let state = match current_overlay() {
        Some(o) => {
            let s = o.lock();
            OverlayState {
                vars: s.vars.clone(),
                cwd: s.cwd.clone(),
            }
        }
        None => OverlayState {
            vars: std::env::vars_os().collect(),
            cwd: process_cwd(),
        },
    };
    enter_overlay(Some(Overlay(Arc::new(Mutex::new(state)))))
}

/// Puts back the overlay the thread had before (none: the process's own) when dropped.
pub struct EnvGuard {
    prev: Option<Overlay>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        CURRENT.with(|c| *c.borrow_mut() = prev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_keeps_changes_to_the_test() {
        let name = "CODEWIKI_PY_ENV_TEST_VALUE";
        {
            let _g = isolate();
            assert_eq!(var(name), None);
            set(name, "one");
            assert_eq!(var(name).as_deref(), Some("one"));
            assert_eq!(var_or(name, "x"), "one");
            assert!(vars().iter().any(|(k, v)| k == name && v == "one"));
            // a thread that enters the same overlay sees and changes the same values
            let shared = current_overlay().expect("overlay");
            std::thread::spawn(move || {
                let _t = shared.enter();
                assert_eq!(var(name).as_deref(), Some("one"));
                set(name, "two");
            })
            .join()
            .unwrap();
            assert_eq!(var(name).as_deref(), Some("two"));
            remove(name);
            assert_eq!(var(name), None);
            assert_eq!(var_or(name, "x"), "x");
            set("", "ignored");
            set("A=B", "ignored");
            assert_eq!(var("A=B"), None);
        }
        assert_eq!(std::env::var_os(name), None);
    }

    #[test]
    fn values_that_are_not_utf8_are_escaped() {
        let _g = isolate();
        set("CODEWIKI_PY_ENV_RAW", "a\u{10DCFF}");
        assert_eq!(var("CODEWIKI_PY_ENV_RAW").as_deref(), Some("a\u{10DCFF}"));
        let o = current_overlay().unwrap();
        let raw = o
            .lock()
            .vars
            .get(OsStr::new("CODEWIKI_PY_ENV_RAW"))
            .cloned()
            .unwrap();
        assert_eq!(crate::py::path::to_text(Path::new(&raw)), "a\u{10DCFF}");
        assert_eq!(raw.len(), 2);
    }

    #[test]
    fn chdir_changes_the_overlay_folder_only() {
        let before = std::env::current_dir().unwrap();
        let _g = isolate();
        chdir(Path::new("/")).unwrap();
        assert_eq!(getcwd(), PathBuf::from("/"));
        chdir(Path::new("usr")).unwrap();
        assert_eq!(getcwd(), std::fs::canonicalize("/usr").unwrap());
        assert_eq!(absolute(Path::new("x/y")), getcwd().join("x/y"));
        assert_eq!(absolute(Path::new("/abs")), PathBuf::from("/abs"));
        assert_eq!(std::env::current_dir().unwrap(), before);
        let mut cmd = std::process::Command::new("true");
        cmd.env("ONLY_CHILD", "1");
        set("CODEWIKI_PY_ENV_CHILD", "yes");
        apply_to(&mut cmd);
        assert_eq!(cmd.get_current_dir(), Some(getcwd().as_path()));
        let envs: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
            .collect();
        assert!(envs.contains(&("ONLY_CHILD".into(), Some("1".into()))));
        assert!(envs.contains(&("CODEWIKI_PY_ENV_CHILD".into(), Some("yes".into()))));
    }
}
