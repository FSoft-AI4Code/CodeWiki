//! Facade for the Python library `keyring` 25.7.0, for the part CodeWiki uses: `get_password`,
//! `set_password`, `delete_password` and `KeyringError` (codewiki/cli/config_manager.py).
//!
//! A shim over the crates `keyring` (it opens the store of the system) and `keyring-core` (the entry
//! API and the store in memory of the tests). The shim does what the crates do not do the way Python
//! does: a missing password is `Ok(None)`; the item is written where and how Python writes it, so the
//! two builds share one item; two matching items are not an error (the first one is used); no
//! keyring on the machine is Python's `NoKeyringError`; the backend can be named from outside
//! (`PYTHON_KEYRING_BACKEND`, `keyringrc.cfg`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use keyring_core::{CredentialStore, Entry, Error};

use crate::py::configparser::RawConfigParser;
use crate::py::exceptions::{downcast, OsError, PyException};
use crate::py::logging::Logger;
use crate::py::patch::Patch;
use crate::py::text::Errors;

pub mod secret_service;

pub use secret_service::{
    FakeItem, FakeSecretService, SecretCollection, SecretItem, SecretServiceError,
    SecretServiceRequest,
};

/// `logging.getLogger('keyring')`.
static LOGGER: Logger = Logger::new("keyring");

/// `str(e)` of the `NoKeyringError` every call raises when the machine has no keyring.
pub const NO_KEYRING_MESSAGE: &str = "No recommended backend was available. Install a recommended 3rd party backend package; or, install the keyrings.alt package if you want to use the non-recommended backends. See https://pypi.org/project/keyring for details.";

/// `str(e)` of the `PasswordDeleteError` of the Secret Service backend when there is nothing to delete.
const NO_SUCH_PASSWORD: &str = "No such password!";

/// The same, as the macOS backend words it.
const MACOS_ITEM_NOT_FOUND: &str = "Can't delete password in keychain: (-25300, 'Item not found')";

/// `type(e).__name__` of a failed keyring call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyringErrorClass {
    KeyringError,
    PasswordSetError,
    PasswordDeleteError,
    InitError,
    KeyringLocked,
    NoKeyringError,
    /// A class that is NOT a `KeyringError`: its Python class name.
    Other(String),
}

/// Any failure of a keyring call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringError {
    pub class: KeyringErrorClass,
    /// `str(e)`.
    pub message: String,
    /// The text of the Rust crate's own error, when one caused this. Not part of `str(e)`.
    pub detail: Option<String>,
}

impl KeyringError {
    /// `detail` is None.
    pub fn new(class: KeyringErrorClass, message: impl Into<String>) -> KeyringError {
        KeyringError {
            class,
            message: message.into(),
            detail: None,
        }
    }

    /// `isinstance(e, keyring.errors.KeyringError)`.
    pub fn is_keyring_error(&self) -> bool {
        !matches!(self.class, KeyringErrorClass::Other(_))
    }

    /// An error of a class that is not a `KeyringError` (`ValueError`, `RuntimeError`, ..).
    fn other(class: &str, message: impl Into<String>) -> KeyringError {
        KeyringError::new(KeyringErrorClass::Other(class.to_string()), message)
    }

    fn with_detail(mut self, detail: String) -> KeyringError {
        self.detail = Some(detail);
        self
    }

    /// `keyring.errors.NoKeyringError`, raised by `keyring.backends.fail.Keyring`.
    fn no_keyring() -> KeyringError {
        KeyringError::new(KeyringErrorClass::NoKeyringError, NO_KEYRING_MESSAGE)
    }
}

impl std::fmt::Display for KeyringError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for KeyringError {}

impl PyException for KeyringError {
    fn class_name(&self) -> &str {
        match &self.class {
            KeyringErrorClass::KeyringError => "KeyringError",
            KeyringErrorClass::PasswordSetError => "PasswordSetError",
            KeyringErrorClass::PasswordDeleteError => "PasswordDeleteError",
            KeyringErrorClass::InitError => "InitError",
            KeyringErrorClass::KeyringLocked => "KeyringLocked",
            KeyringErrorClass::NoKeyringError => "NoKeyringError",
            KeyringErrorClass::Other(name) => name,
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

#[derive(Clone)]
enum Kind {
    Platform,
    Memory(Arc<CredentialStore>),
    /// `keyring.backends.SecretService.Keyring` over a collection the caller gives (a fake).
    SecretService(Arc<dyn SecretCollection>),
    Null,
    Fail,
    Failing(KeyringError),
}

/// Which call failed: it picks the Python class of an error of the store.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Get,
    Set,
    Delete,
}

/// Linux and the BSDs: the store of the system is the Secret Service.
fn is_secret_service_system() -> bool {
    cfg!(all(unix, not(target_os = "macos")))
}

/// The store of the system: Secret Service, Keychain or Credential Manager. The crate opens it at the
/// first call and keeps the result for the process. Err: the crate's text.
fn platform_store() -> Result<Arc<CredentialStore>, String> {
    if let Err(e) = keyring::Entry::store_status() {
        return Err(e.to_string());
    }
    keyring_core::get_default_store().ok_or_else(|| Error::NoDefaultStore.to_string())
}

/// What a call on the system's backend raises when its store cannot be opened (a `RuntimeError`).
fn platform_unavailable(text: String) -> KeyringError {
    let message = if is_secret_service_system() {
        format!("Unable to initialize SecretService: {text}")
    } else {
        text.clone()
    };
    KeyringError::other("RuntimeError", message).with_detail(text)
}

/// The Python class and text of an error of the store.
/// `macos`: the store is the macOS Keychain (its backend words a missing item its own way).
fn store_error(op: Op, e: Error, macos: bool) -> KeyringError {
    let detail = e.to_string();
    let error = match e {
        Error::NoEntry if op == Op::Delete => {
            let message = if macos {
                MACOS_ITEM_NOT_FOUND
            } else {
                NO_SUCH_PASSWORD
            };
            KeyringError::new(KeyringErrorClass::PasswordDeleteError, message)
        }
        Error::NoStorageAccess(_) => {
            KeyringError::new(KeyringErrorClass::KeyringLocked, detail.clone())
        }
        Error::BadEncoding(bytes) => {
            let message = match crate::py::text::decode_utf8(&bytes, Errors::Strict) {
                Err(decode_error) => decode_error.to_string(),
                Ok(_) => detail.clone(),
            };
            KeyringError::other("UnicodeDecodeError", message)
        }
        _ => {
            let class = match op {
                Op::Get => KeyringErrorClass::KeyringError,
                Op::Set => KeyringErrorClass::PasswordSetError,
                Op::Delete => KeyringErrorClass::PasswordDeleteError,
            };
            KeyringError::new(class, detail.clone())
        }
    };
    error.with_detail(detail)
}

/// The entry of `(service, username)`, built so that it IS the item Python's keyring keeps (macOS
/// and the store in memory; the Secret Service is in secret_service.rs, Windows has its own helpers
/// below).
fn build_entry(
    store: &Arc<CredentialStore>,
    service: &str,
    username: &str,
) -> Result<Entry, Error> {
    // macOS: the generic password with service and account, as Python's. The store in memory
    // refuses every modifier.
    Entry::new_in_store(store, service, username)
}

/// The password of an entry: `None` when there is none. Two matching items: the first one.
fn entry_get(entry: &Entry) -> Result<Option<String>, Error> {
    match entry.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(Error::NoEntry) => Ok(None),
        Err(Error::Ambiguous(entries)) => match entries.into_iter().next() {
            None => Ok(None),
            Some(first) => match first.get_password() {
                Ok(password) => Ok(Some(password)),
                Err(Error::NoEntry) => Ok(None),
                Err(e) => Err(e),
            },
        },
        Err(e) => Err(e),
    }
}

/// Writes the password; two matching items: the first one. Gives back the entry that was written.
fn entry_set(entry: Entry, password: &str) -> Result<Entry, Error> {
    match entry.set_password(password) {
        Ok(()) => Ok(entry),
        Err(Error::Ambiguous(entries)) => {
            let mut entries = entries.into_iter();
            match entries.next() {
                Some(first) => {
                    first.set_password(password)?;
                    Ok(first)
                }
                None => Err(Error::Ambiguous(entries.collect())),
            }
        }
        Err(e) => Err(e),
    }
}

/// Deletes the item; two matching items: the first one only, as Python.
fn entry_delete(entry: &Entry) -> Result<(), Error> {
    match entry.delete_credential() {
        Err(Error::Ambiguous(entries)) => {
            let mut entries = entries.into_iter();
            match entries.next() {
                Some(first) => first.delete_credential(),
                None => Err(Error::Ambiguous(entries.collect())),
            }
        }
        other => other,
    }
}

// Windows: keyring/backends/Windows.py (`WinVaultKeyring`) keeps a generic credential with
// TargetName = the service, UserName = the user name and the comment `Stored using python-keyring`.
// The crate's own TargetName is `<username>.<service>`, so every entry here names its `target`; and a
// NEW credential built with a `target` gets an EMPTY UserName from the crate
// (windows-native-keyring-store 1.1.0, cred.rs), which Python's `get_password` skips: so each write
// sets the user name and the comment after it. Read from both sources; it cannot be run here (no
// Windows).

const WINDOWS_COMMENT: &str = "Stored using python-keyring";

/// `WinVaultKeyring._compound_name(username, service)`.
fn compound_name(username: &str, service: &str) -> String {
    format!("{username}@{service}")
}

fn win_entry(
    store: &Arc<CredentialStore>,
    service: &str,
    username: &str,
    target: &str,
) -> Result<Entry, Error> {
    let modifiers = HashMap::from([("target", target)]);
    Entry::new_in_store_with_modifiers(store, service, username, &modifiers)
}

/// `_read_credential(target)`: the credential's (UserName, password), `None` when there is none.
fn win_read(
    store: &Arc<CredentialStore>,
    service: &str,
    target: &str,
) -> Result<Option<(String, String)>, Error> {
    let entry = win_entry(store, service, "", target)?;
    let attributes = match entry.get_attributes() {
        Ok(attributes) => attributes,
        Err(Error::NoEntry) => return Ok(None),
        Err(e) => return Err(e),
    };
    let user = attributes.get("username").cloned().unwrap_or_default();
    match entry.get_password() {
        Ok(password) => Ok(Some((user, password))),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `_set_password(target, username, password)`.
fn win_write(
    store: &Arc<CredentialStore>,
    service: &str,
    target: &str,
    user: &str,
    password: &str,
) -> Result<(), Error> {
    let entry = win_entry(store, service, user, target)?;
    entry.set_password(password)?;
    let attributes = HashMap::from([("username", user), ("comment", WINDOWS_COMMENT)]);
    entry.update_attributes(&attributes)
}

/// `WinVaultKeyring.get_password`: the credential under the service, or (when it is not there or
/// belongs to another user) the one under `<username>@<service>`, whose user is not checked.
fn win_get(
    store: &Arc<CredentialStore>,
    service: &str,
    username: &str,
) -> Result<Option<String>, Error> {
    let mut found = win_read(store, service, service)?;
    let other_user = matches!(&found, Some((user, _)) if !username.is_empty() && user != username);
    if found.is_none() || other_user {
        found = win_read(store, service, &compound_name(username, service))?;
    }
    Ok(found.map(|(_, password)| password))
}

/// `WinVaultKeyring.set_password`: a credential already under the service is first copied to
/// `<its user>@<service>` (also when its user is `username`), then the service's is written.
fn win_set(
    store: &Arc<CredentialStore>,
    service: &str,
    username: &str,
    password: &str,
) -> Result<(), Error> {
    if let Some((old_user, old_password)) = win_read(store, service, service)? {
        let target = compound_name(&old_user, service);
        win_write(store, service, &target, &old_user, &old_password)?;
    }
    win_write(store, service, service, username, password)
}

/// `WinVaultKeyring.delete_password`: removes the credentials under the service and under
/// `<username>@<service>` that belong to `username`; none: `PasswordDeleteError(service)`.
fn win_delete(
    store: &Arc<CredentialStore>,
    service: &str,
    username: &str,
) -> Result<(), KeyringError> {
    let mut deleted = false;
    for target in [service.to_string(), compound_name(username, service)] {
        let existing =
            win_read(store, service, &target).map_err(|e| store_error(Op::Delete, e, false))?;
        if matches!(&existing, Some((user, _)) if user == username) {
            deleted = true;
            let entry = win_entry(store, service, username, &target)
                .map_err(|e| store_error(Op::Delete, e, false))?;
            match entry.delete_credential() {
                Ok(()) | Err(Error::NoEntry) => {}
                Err(e) => return Err(store_error(Op::Delete, e, false)),
            }
        }
    }
    if deleted {
        Ok(())
    } else {
        Err(KeyringError::new(
            KeyringErrorClass::PasswordDeleteError,
            service,
        ))
    }
}

/// The system's store as the Secret Service backend sees it: its default collection.
fn platform_collection(store: Arc<CredentialStore>) -> secret_service::StoreCollection {
    secret_service::StoreCollection::new(store)
}

/// `get_password` on a store. `platform`: it is the system's store (else the store in memory).
fn store_get(
    store: &Arc<CredentialStore>,
    platform: bool,
    service: &str,
    username: &str,
) -> Result<Option<String>, KeyringError> {
    let macos = platform && cfg!(target_os = "macos");
    if platform && is_secret_service_system() {
        return secret_service::get_password(
            &platform_collection(store.clone()),
            service,
            username,
        );
    }
    if platform && cfg!(windows) {
        return win_get(store, service, username).map_err(|e| store_error(Op::Get, e, macos));
    }
    let entry =
        build_entry(store, service, username).map_err(|e| store_error(Op::Get, e, macos))?;
    entry_get(&entry).map_err(|e| store_error(Op::Get, e, macos))
}

/// `set_password` on a store. A value is passed as given (an empty password too).
fn store_set(
    store: &Arc<CredentialStore>,
    platform: bool,
    service: &str,
    username: &str,
    password: &str,
) -> Result<(), KeyringError> {
    let macos = platform && cfg!(target_os = "macos");
    if platform && is_secret_service_system() {
        return secret_service::set_password(
            &platform_collection(store.clone()),
            service,
            username,
            password,
        );
    }
    if platform && cfg!(windows) {
        return win_set(store, service, username, password)
            .map_err(|e| store_error(Op::Set, e, macos));
    }
    let entry =
        build_entry(store, service, username).map_err(|e| store_error(Op::Set, e, macos))?;
    entry_set(entry, password).map_err(|e| store_error(Op::Set, e, macos))?;
    Ok(())
}

/// `delete_password` on a store.
fn store_delete(
    store: &Arc<CredentialStore>,
    platform: bool,
    service: &str,
    username: &str,
) -> Result<(), KeyringError> {
    let macos = platform && cfg!(target_os = "macos");
    if platform && is_secret_service_system() {
        return secret_service::delete_password(
            &platform_collection(store.clone()),
            service,
            username,
        );
    }
    if platform && cfg!(windows) {
        return win_delete(store, service, username);
    }
    let entry =
        build_entry(store, service, username).map_err(|e| store_error(Op::Delete, e, macos))?;
    entry_delete(&entry).map_err(|e| store_error(Op::Delete, e, macos))
}

/// A keyring backend. Cheap to clone; clones of `memory()` share one store.
#[derive(Clone)]
pub struct Backend {
    kind: Kind,
}

impl Backend {
    /// The system's store (Secret Service, Keychain, Credential Manager).
    pub fn platform() -> Backend {
        Backend {
            kind: Kind::Platform,
        }
    }
    /// `keyring.backends.null.Keyring`.
    pub fn null() -> Backend {
        Backend { kind: Kind::Null }
    }
    /// `keyring.backends.fail.Keyring`.
    pub fn fail() -> Backend {
        Backend { kind: Kind::Fail }
    }
    /// For tests: a store in memory (the crate's mock store).
    pub fn memory() -> Backend {
        match keyring_core::mock::Store::new() {
            Ok(store) => Backend::from_store(store),
            Err(e) => Backend::failing(store_error(Op::Get, e, false)),
        }
    }
    /// For tests: every call is Err(a clone of `error`).
    pub fn failing(error: KeyringError) -> Backend {
        Backend {
            kind: Kind::Failing(error),
        }
    }

    /// `keyring.backends.SecretService.Keyring` over the given default collection of a Secret Service
    /// (for tests: `FakeSecretService::backend()`).
    pub fn secret_service(collection: Arc<dyn SecretCollection>) -> Backend {
        Backend {
            kind: Kind::SecretService(collection),
        }
    }

    /// A backend on a store in memory the caller holds (the tests reach its credentials).
    fn from_store(store: Arc<CredentialStore>) -> Backend {
        Backend {
            kind: Kind::Memory(store),
        }
    }

    /// The Python class path of the backend.
    pub fn name(&self) -> &'static str {
        match self.kind {
            Kind::Platform => {
                if cfg!(windows) {
                    "keyring.backends.Windows.WinVaultKeyring"
                } else if cfg!(target_os = "macos") {
                    "keyring.backends.macOS.Keyring"
                } else {
                    "keyring.backends.SecretService.Keyring"
                }
            }
            Kind::Memory(_) => "memory",
            Kind::SecretService(_) => "keyring.backends.SecretService.Keyring",
            Kind::Null => "keyring.backends.null.Keyring",
            Kind::Fail => "keyring.backends.fail.Keyring",
            Kind::Failing(_) => "failing",
        }
    }

    pub fn get_password(
        &self,
        service: &str,
        username: &str,
    ) -> Result<Option<String>, KeyringError> {
        match &self.kind {
            Kind::Platform => store_get(
                &platform_store().map_err(platform_unavailable)?,
                true,
                service,
                username,
            ),
            Kind::Memory(store) => store_get(store, false, service, username),
            Kind::SecretService(c) => secret_service::get_password(c.as_ref(), service, username),
            Kind::Null => Ok(None),
            Kind::Fail => Err(KeyringError::no_keyring()),
            Kind::Failing(error) => Err(error.clone()),
        }
    }

    pub fn set_password(
        &self,
        service: &str,
        username: &str,
        password: &str,
    ) -> Result<(), KeyringError> {
        match &self.kind {
            Kind::Platform => store_set(
                &platform_store().map_err(platform_unavailable)?,
                true,
                service,
                username,
                password,
            ),
            Kind::Memory(store) => store_set(store, false, service, username, password),
            Kind::SecretService(c) => {
                secret_service::set_password(c.as_ref(), service, username, password)
            }
            Kind::Null => Ok(()),
            Kind::Fail => Err(KeyringError::no_keyring()),
            Kind::Failing(error) => Err(error.clone()),
        }
    }

    pub fn delete_password(&self, service: &str, username: &str) -> Result<(), KeyringError> {
        match &self.kind {
            Kind::Platform => store_delete(
                &platform_store().map_err(platform_unavailable)?,
                true,
                service,
                username,
            ),
            Kind::Memory(store) => store_delete(store, false, service, username),
            Kind::SecretService(c) => {
                secret_service::delete_password(c.as_ref(), service, username)
            }
            Kind::Null => Ok(()),
            Kind::Fail => Err(KeyringError::no_keyring()),
            Kind::Failing(error) => Err(error.clone()),
        }
    }
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Backend({})", self.name())
    }
}

/// `keyring.set_keyring(backend)`, for tests only.
pub static KEYRING: Patch<Backend> = Patch::new("keyring.core._keyring_backend");

/// `keyring.get_keyring()`.
pub fn get_keyring() -> Result<Backend, KeyringError> {
    if let Some(backend) = KEYRING.get() {
        return Ok(backend);
    }
    Ok(match selection()? {
        Selection::Null => Backend::null(),
        Selection::Fail => Backend::fail(),
        Selection::Detect => match platform_store() {
            Ok(_) => Backend::platform(),
            Err(_) => Backend::fail(),
        },
        // The chainer with no usable backend keeps nothing and raises nothing.
        Selection::Chainer => match platform_store() {
            Ok(_) => Backend::platform(),
            Err(_) => Backend::null(),
        },
        Selection::Platform => match platform_store() {
            Ok(_) => Backend::platform(),
            Err(text) => return Err(platform_unavailable(text)),
        },
    })
}

/// What the environment asks for, before any store is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Null,
    Fail,
    Platform,
    Chainer,
    Detect,
}

/// The modules of the installed library a backend name can point into (`keyring.backends.<m>`).
const BACKEND_MODULES: [&str; 8] = [
    "null",
    "fail",
    "chainer",
    "SecretService",
    "macOS",
    "Windows",
    "kwallet",
    "libsecret",
];

/// `load_keyring(name)` of keyring/core.py, without opening a store: what the library does with each
/// name when no keyring is reachable (run on the old code). The match is on the exact text.
fn load(name: &str) -> Result<Selection, KeyringError> {
    let runtime = |message: &str| Err(KeyringError::other("RuntimeError", message));
    match name {
        "keyring.backends.null.Keyring" => return Ok(Selection::Null),
        "keyring.backends.fail.Keyring" => return Ok(Selection::Fail),
        "keyring.backends.chainer.ChainerBackend" => return Ok(Selection::Chainer),
        "keyring.backends.SecretService.Keyring" => {
            return if is_secret_service_system() {
                Ok(Selection::Platform)
            } else {
                runtime("SecretStorage required")
            };
        }
        "keyring.backends.macOS.Keyring" => {
            return if cfg!(target_os = "macos") {
                Ok(Selection::Platform)
            } else {
                runtime("macOS required")
            };
        }
        "keyring.backends.Windows.WinVaultKeyring" => {
            return if cfg!(windows) {
                Ok(Selection::Platform)
            } else {
                runtime("Requires Windows and pywin32")
            };
        }
        "keyring.backends.kwallet.DBusKeyring" | "keyring.backends.kwallet.DBusKeyringKWallet4" => {
            return runtime("python-dbus not installed");
        }
        "keyring.backends.libsecret.Keyring" => return runtime("libsecret required"),
        _ => {}
    }
    // `module_name, sep, class_name = keyring_name.rpartition('.')`, then `__import__(module_name)`.
    let (module, class) = name.rsplit_once('.').unwrap_or(("", name));
    if module.is_empty() {
        return Err(KeyringError::other("ValueError", "Empty module name"));
    }
    let known = module == "keyring"
        || module == "keyring.backends"
        || module
            .strip_prefix("keyring.backends.")
            .is_some_and(|m| BACKEND_MODULES.contains(&m));
    if known {
        return Err(KeyringError::other(
            "AttributeError",
            format!("module '{module}' has no attribute '{class}'"),
        ));
    }
    // The first dotted prefix of the module that is not a package of the library.
    let mut end = 0;
    let missing = loop {
        end = match module[end..].find('.') {
            Some(i) => end + i,
            None => module.len(),
        };
        let prefix = &module[..end];
        if (prefix != "keyring" && prefix != "keyring.backends") || end == module.len() {
            break prefix;
        }
        end += 1;
    };
    Err(KeyringError::other(
        "ModuleNotFoundError",
        format!("No module named '{missing}'"),
    ))
}

/// `load_env() or load_config()` of keyring/core.py, without opening a store.
pub fn selection() -> Result<Selection, KeyringError> {
    if let Some(name) = crate::py::env::var("PYTHON_KEYRING_BACKEND") {
        return load(&name);
    }
    let path = config_root().join("keyringrc.cfg");
    let text = match crate::py::fs::read_text(&path, Errors::Strict) {
        Ok(text) => text,
        // No file (`_ensure_path`), or one `config.read` cannot open (it skips it).
        Err(e) if downcast::<OsError>(&e).is_some() => return Ok(Selection::Detect),
        Err(e) => return Err(KeyringError::other(e.class_name(), e.to_string())),
    };
    let mut config = RawConfigParser::new(true);
    if let Err(e) = config.read_string(&text) {
        return Err(KeyringError::other(e.class_name(), e.to_string()));
    }
    if !config.has_section("backend") {
        return Ok(Selection::Detect);
    }
    match config.get("backend", "default-keyring") {
        Ok(name) => load(name.trim()),
        Err(_) => {
            LOGGER.warning(&format!(
                "Keyring config file contains incorrect values.\nConfig file: {}",
                crate::py::path::to_text(&path)
            ));
            Ok(Selection::Detect)
        }
    }
}

/// `keyring.util.platform_.config_root()`.
pub fn config_root() -> PathBuf {
    use crate::py::env::var;
    use crate::py::path::from_text;
    if cfg!(windows) {
        let root = var("LOCALAPPDATA")
            .or_else(|| var("ProgramData"))
            .unwrap_or_else(|| ".".to_string());
        return from_text(&root).join("Python Keyring");
    }
    let root = match var("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(root) => from_text(&root),
        None => crate::py::path::home().join(".config"),
    };
    root.join("python_keyring")
}

/// `keyring.get_password(service, username)`.
pub fn get_password(service: &str, username: &str) -> Result<Option<String>, KeyringError> {
    get_keyring()?.get_password(service, username)
}

/// `keyring.set_password(service, username, password)`.
pub fn set_password(service: &str, username: &str, password: &str) -> Result<(), KeyringError> {
    get_keyring()?.set_password(service, username, password)
}

/// `keyring.delete_password(service, username)`.
pub fn delete_password(service: &str, username: &str) -> Result<(), KeyringError> {
    get_keyring()?.delete_password(service, username)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py;
    use crate::py::exceptions::AnyError;

    /// No test opens the system's store: the environment names no backend, and the config folder is a
    /// new empty folder of the test.
    struct Isolated {
        _env: py::env::EnvGuard,
        dir: PathBuf,
    }

    impl Drop for Isolated {
        fn drop(&mut self) {
            let _ = py::fs::rmtree(&self.dir, true);
        }
    }

    fn isolated() -> Isolated {
        let env = py::env::isolate();
        let dir = py::fs::mkdtemp("keyring-test-").expect("temp folder");
        py::env::remove("PYTHON_KEYRING_BACKEND");
        py::env::set("XDG_CONFIG_HOME", &py::path::to_text(&dir));
        py::env::set("LOCALAPPDATA", &py::path::to_text(&dir));
        Isolated { _env: env, dir }
    }

    fn mock_store() -> Arc<CredentialStore> {
        keyring_core::mock::Store::new().expect("mock store")
    }

    fn set_error(store: &Arc<CredentialStore>, service: &str, username: &str, error: Error) {
        let entry = Entry::new_in_store(store, service, username).expect("entry");
        let cred = entry
            .as_any()
            .downcast_ref::<keyring_core::mock::Cred>()
            .expect("mock credential");
        cred.set_error(error);
    }

    fn class(e: &KeyringError) -> &str {
        e.class_name()
    }

    #[test]
    fn memory_round_trip() {
        let backend = Backend::memory();
        assert_eq!(backend.get_password("codewiki", "__test__"), Ok(None));
        assert_eq!(backend.get_password("codewiki", "api_key"), Ok(None));
        assert_eq!(
            backend.set_password("codewiki", "api_key", "sk-test-1234"),
            Ok(())
        );
        assert_eq!(
            backend.get_password("codewiki", "api_key"),
            Ok(Some("sk-test-1234".to_string()))
        );
        assert_eq!(
            backend.set_password("codewiki", "api_key", "sk-ünï-ключ"),
            Ok(())
        );
        assert_eq!(
            backend.get_password("codewiki", "api_key"),
            Ok(Some("sk-ünï-ключ".to_string()))
        );
        // A clone shares the store.
        assert_eq!(
            backend.clone().get_password("codewiki", "api_key"),
            Ok(Some("sk-ünï-ключ".to_string()))
        );
        assert_eq!(backend.delete_password("codewiki", "api_key"), Ok(()));
        assert_eq!(backend.get_password("codewiki", "api_key"), Ok(None));
        // An empty password is a password.
        assert_eq!(backend.set_password("codewiki", "api_key", ""), Ok(()));
        assert_eq!(
            backend.get_password("codewiki", "api_key"),
            Ok(Some(String::new()))
        );
    }

    #[test]
    fn delete_missing_is_an_error() {
        let backend = Backend::memory();
        let e = backend.delete_password("codewiki", "api_key").unwrap_err();
        assert_eq!(e.class, KeyringErrorClass::PasswordDeleteError);
        assert_eq!(class(&e), "PasswordDeleteError");
        assert_eq!(e.to_string(), "No such password!");
        assert!(e.is_keyring_error());
        assert!(e.detail.is_some());
    }

    #[test]
    fn null_backend_keeps_nothing() {
        let backend = Backend::null();
        assert_eq!(backend.name(), "keyring.backends.null.Keyring");
        assert_eq!(backend.get_password("codewiki", "__test__"), Ok(None));
        assert_eq!(backend.get_password("codewiki", "api_key"), Ok(None));
        assert_eq!(
            backend.set_password("codewiki", "api_key", "sk-test-1234"),
            Ok(())
        );
        assert_eq!(backend.get_password("codewiki", "api_key"), Ok(None));
        assert_eq!(backend.delete_password("codewiki", "api_key"), Ok(()));
    }

    #[test]
    fn fail_backend_raises_no_keyring_error() {
        let backend = Backend::fail();
        assert_eq!(backend.name(), "keyring.backends.fail.Keyring");
        let errors = [
            backend.get_password("codewiki", "__test__").unwrap_err(),
            backend
                .set_password("codewiki", "api_key", "sk-test-1234")
                .unwrap_err(),
            backend.delete_password("codewiki", "api_key").unwrap_err(),
        ];
        for e in errors {
            assert_eq!(e.class, KeyringErrorClass::NoKeyringError);
            assert_eq!(class(&e), "NoKeyringError");
            assert_eq!(e.to_string(), NO_KEYRING_MESSAGE);
            assert!(e.is_keyring_error());
        }
    }

    #[test]
    fn ambiguous_takes_the_first() {
        let store = mock_store();
        let backend = Backend::from_store(store.clone());
        backend
            .set_password("codewiki", "other", "other-pw")
            .unwrap();
        backend.set_password("codewiki", "api_key", "mine").unwrap();

        let other = Entry::new_in_store(&store, "codewiki", "other").unwrap();
        set_error(&store, "codewiki", "api_key", Error::Ambiguous(vec![other]));
        assert_eq!(
            backend.get_password("codewiki", "api_key"),
            Ok(Some("other-pw".to_string()))
        );

        let other = Entry::new_in_store(&store, "codewiki", "other").unwrap();
        set_error(&store, "codewiki", "api_key", Error::Ambiguous(vec![other]));
        assert_eq!(backend.delete_password("codewiki", "api_key"), Ok(()));
        assert_eq!(backend.get_password("codewiki", "other"), Ok(None));
        assert_eq!(
            backend.get_password("codewiki", "api_key"),
            Ok(Some("mine".to_string()))
        );

        let other = Entry::new_in_store(&store, "codewiki", "other").unwrap();
        set_error(&store, "codewiki", "api_key", Error::Ambiguous(vec![other]));
        assert_eq!(backend.set_password("codewiki", "api_key", "new"), Ok(()));
        assert_eq!(
            backend.get_password("codewiki", "other"),
            Ok(Some("new".to_string()))
        );
        assert_eq!(
            backend.get_password("codewiki", "api_key"),
            Ok(Some("mine".to_string()))
        );
    }

    #[test]
    fn bad_encoding_is_unicode_decode_error() {
        let store = mock_store();
        let backend = Backend::from_store(store.clone());
        set_error(
            &store,
            "codewiki",
            "api_key",
            Error::BadEncoding(vec![0xff, 0x41]),
        );
        let e = backend.get_password("codewiki", "api_key").unwrap_err();
        assert_eq!(
            e.class,
            KeyringErrorClass::Other("UnicodeDecodeError".to_string())
        );
        assert_eq!(class(&e), "UnicodeDecodeError");
        assert!(!e.is_keyring_error());
        assert_eq!(
            e.to_string(),
            "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
        );
    }

    #[test]
    fn store_errors_take_the_class_of_the_call() {
        let store = mock_store();
        let backend = Backend::from_store(store.clone());
        let platform = || Error::PlatformFailure("boom".into());
        set_error(&store, "codewiki", "api_key", platform());
        assert_eq!(
            class(&backend.get_password("codewiki", "api_key").unwrap_err()),
            "KeyringError"
        );
        set_error(&store, "codewiki", "api_key", platform());
        assert_eq!(
            class(
                &backend
                    .set_password("codewiki", "api_key", "x")
                    .unwrap_err()
            ),
            "PasswordSetError"
        );
        set_error(&store, "codewiki", "api_key", platform());
        assert_eq!(
            class(&backend.delete_password("codewiki", "api_key").unwrap_err()),
            "PasswordDeleteError"
        );
        set_error(
            &store,
            "codewiki",
            "api_key",
            Error::NoStorageAccess("locked".into()),
        );
        let e = backend.get_password("codewiki", "api_key").unwrap_err();
        assert_eq!(class(&e), "KeyringLocked");
        assert!(e.is_keyring_error());
    }

    fn selection_error(name: &str) -> KeyringError {
        py::env::set("PYTHON_KEYRING_BACKEND", name);
        selection().unwrap_err()
    }

    #[test]
    fn backend_from_environment() {
        let _iso = isolated();
        assert_eq!(selection(), Ok(Selection::Detect));

        let cases = [
            ("keyring.backends.null.Keyring", Selection::Null),
            ("keyring.backends.fail.Keyring", Selection::Fail),
            (
                "keyring.backends.chainer.ChainerBackend",
                Selection::Chainer,
            ),
        ];
        for (name, expected) in cases {
            py::env::set("PYTHON_KEYRING_BACKEND", name);
            assert_eq!(selection(), Ok(expected), "{name}");
        }

        let errors = [
            (
                "no_such_module.Keyring",
                "ModuleNotFoundError",
                "No module named 'no_such_module'",
            ),
            ("a.b.C", "ModuleNotFoundError", "No module named 'a'"),
            (
                "keyring.backends.nope.X",
                "ModuleNotFoundError",
                "No module named 'keyring.backends.nope'",
            ),
            (
                " keyring.backends.null.Keyring",
                "ModuleNotFoundError",
                "No module named ' keyring'",
            ),
            (
                "keyring.backends.null.NoSuchClass",
                "AttributeError",
                "module 'keyring.backends.null' has no attribute 'NoSuchClass'",
            ),
            (
                "keyring.Nope",
                "AttributeError",
                "module 'keyring' has no attribute 'Nope'",
            ),
            ("", "ValueError", "Empty module name"),
            ("Keyring", "ValueError", "Empty module name"),
            (".Keyring", "ValueError", "Empty module name"),
            (
                "keyring.backends.kwallet.DBusKeyring",
                "RuntimeError",
                "python-dbus not installed",
            ),
            (
                "keyring.backends.libsecret.Keyring",
                "RuntimeError",
                "libsecret required",
            ),
        ];
        for (name, class_name, message) in errors {
            let e = selection_error(name);
            assert_eq!(class(&e), class_name, "{name:?}");
            assert_eq!(e.to_string(), message, "{name:?}");
            assert!(!e.is_keyring_error(), "{name:?}");
            // Every call raises it, and the availability check says no.
            let e = get_password("codewiki", "__test__").unwrap_err();
            assert_eq!(class(&e), class_name, "{name:?}");
            assert!(set_password("codewiki", "api_key", "x").is_err());
            assert!(delete_password("codewiki", "api_key").is_err());
        }

        // The three names of the systems' own backends.
        py::env::set(
            "PYTHON_KEYRING_BACKEND",
            "keyring.backends.SecretService.Keyring",
        );
        if is_secret_service_system() {
            assert_eq!(selection(), Ok(Selection::Platform));
        } else {
            assert_eq!(
                selection().unwrap_err().to_string(),
                "SecretStorage required"
            );
        }
        py::env::set("PYTHON_KEYRING_BACKEND", "keyring.backends.macOS.Keyring");
        if cfg!(target_os = "macos") {
            assert_eq!(selection(), Ok(Selection::Platform));
        } else {
            let e = selection().unwrap_err();
            assert_eq!(
                (class(&e), e.to_string().as_str()),
                ("RuntimeError", "macOS required")
            );
        }
        py::env::set(
            "PYTHON_KEYRING_BACKEND",
            "keyring.backends.Windows.WinVaultKeyring",
        );
        if cfg!(windows) {
            assert_eq!(selection(), Ok(Selection::Platform));
        } else {
            let e = selection().unwrap_err();
            assert_eq!(
                (class(&e), e.to_string().as_str()),
                ("RuntimeError", "Requires Windows and pywin32")
            );
        }

        // The recorded `env_null` and `env_fail` cases, through the three calls.
        py::env::set("PYTHON_KEYRING_BACKEND", "keyring.backends.null.Keyring");
        assert_eq!(get_password("codewiki", "__test__"), Ok(None));
        assert_eq!(set_password("codewiki", "api_key", "sk-test-1234"), Ok(()));
        assert_eq!(get_password("codewiki", "api_key"), Ok(None));
        assert_eq!(delete_password("codewiki", "api_key"), Ok(()));
        py::env::set("PYTHON_KEYRING_BACKEND", "keyring.backends.fail.Keyring");
        for e in [
            get_password("codewiki", "__test__").unwrap_err(),
            set_password("codewiki", "api_key", "sk-test-1234").unwrap_err(),
            delete_password("codewiki", "api_key").unwrap_err(),
        ] {
            assert_eq!(class(&e), "NoKeyringError");
            assert!(e.is_keyring_error());
        }
    }

    fn write_config(iso: &Isolated, text: &[u8]) -> PathBuf {
        let folder = iso.dir.join("python_keyring");
        py::fs::makedirs(&folder, true).unwrap();
        let path = folder.join("keyringrc.cfg");
        py::fs::write_bytes(&path, text).unwrap();
        path
    }

    #[test]
    fn backend_from_config_file() {
        let iso = isolated();
        assert_eq!(config_root(), iso.dir.join("python_keyring"));

        write_config(
            &iso,
            b"[backend]\ndefault-keyring=keyring.backends.null.Keyring\n",
        );
        assert_eq!(selection(), Ok(Selection::Null));
        assert_eq!(get_password("codewiki", "__test__"), Ok(None));
        assert_eq!(
            get_keyring().unwrap().name(),
            "keyring.backends.null.Keyring"
        );

        write_config(
            &iso,
            b"[backend]\ndefault-keyring = keyring.backends.fail.Keyring  \n",
        );
        assert_eq!(selection(), Ok(Selection::Fail));
        assert_eq!(
            class(&get_password("codewiki", "__test__").unwrap_err()),
            "NoKeyringError"
        );

        // The variable wins over the file.
        py::env::set("PYTHON_KEYRING_BACKEND", "keyring.backends.null.Keyring");
        assert_eq!(selection(), Ok(Selection::Null));
        assert_eq!(get_password("codewiki", "__test__"), Ok(None));
        py::env::remove("PYTHON_KEYRING_BACKEND");

        // A name in the file that cannot be loaded is an error.
        write_config(&iso, b"[backend]\ndefault-keyring=nope.Keyring\n");
        assert_eq!(class(&selection().unwrap_err()), "ModuleNotFoundError");

        // No `[backend]` section: nothing named, no warning.
        write_config(&iso, b"[other]\nkey=value\n");
        let capture = py::logging::capture();
        assert_eq!(selection(), Ok(Selection::Detect));
        assert!(capture.records().is_empty());

        // `[backend]` with no `default-keyring`: nothing named, and the warning.
        let path = write_config(&iso, b"[backend]\nother=x\n");
        assert_eq!(selection(), Ok(Selection::Detect));
        let records = capture.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "keyring");
        assert_eq!(records[0].levelname, "WARNING");
        assert_eq!(
            records[0].message,
            format!(
                "Keyring config file contains incorrect values.\nConfig file: {}",
                py::path::to_text(&path)
            )
        );
        drop(capture);

        // The option is also found in `[DEFAULT]`.
        write_config(
            &iso,
            b"[DEFAULT]\ndefault-keyring=keyring.backends.null.Keyring\n[backend]\n",
        );
        assert_eq!(selection(), Ok(Selection::Null));

        // A file with no section header.
        write_config(&iso, b"default-keyring = keyring.backends.null.Keyring\n");
        let e = selection().unwrap_err();
        assert_eq!(class(&e), "MissingSectionHeaderError");
        assert!(!e.is_keyring_error());
        assert!(
            e.to_string()
                .starts_with("File contains no section headers."),
            "{e}"
        );

        // A file that is not UTF-8.
        write_config(&iso, b"[backend]\ndefault-keyring=\xff\n");
        let e = selection().unwrap_err();
        assert_eq!(class(&e), "UnicodeDecodeError");
        assert!(!e.is_keyring_error());

        // A folder in place of the file: as if there were none.
        let path = iso.dir.join("python_keyring").join("keyringrc.cfg");
        py::fs::remove(&path).unwrap();
        py::fs::makedirs(&path, true).unwrap();
        assert_eq!(selection(), Ok(Selection::Detect));
    }

    #[test]
    fn config_root_falls_back_to_home() {
        let _iso = isolated();
        if cfg!(windows) {
            return;
        }
        py::env::set("XDG_CONFIG_HOME", "");
        py::env::set("HOME", "/home/someone");
        assert_eq!(
            config_root(),
            PathBuf::from("/home/someone/.config/python_keyring")
        );
        py::env::remove("XDG_CONFIG_HOME");
        assert_eq!(
            config_root(),
            PathBuf::from("/home/someone/.config/python_keyring")
        );
    }

    #[test]
    fn patched_backend_is_used() {
        let _iso = isolated();
        {
            let _g = KEYRING.set(Backend::memory());
            assert_eq!(get_keyring().unwrap().name(), "memory");
            assert_eq!(get_password("codewiki", "api_key"), Ok(None));
            assert_eq!(set_password("codewiki", "api_key", "sk-test-1234"), Ok(()));
            assert_eq!(
                get_password("codewiki", "api_key"),
                Ok(Some("sk-test-1234".to_string()))
            );
            assert_eq!(delete_password("codewiki", "api_key"), Ok(()));
            assert_eq!(get_password("codewiki", "api_key"), Ok(None));
            assert_eq!(
                class(&delete_password("codewiki", "api_key").unwrap_err()),
                "PasswordDeleteError"
            );
        }
        {
            let error = KeyringError::new(KeyringErrorClass::KeyringLocked, "locked");
            let _g = KEYRING.set(Backend::failing(error.clone()));
            assert_eq!(get_keyring().unwrap().name(), "failing");
            assert_eq!(get_password("codewiki", "api_key"), Err(error.clone()));
            assert_eq!(set_password("codewiki", "api_key", "x"), Err(error.clone()));
            assert_eq!(delete_password("codewiki", "api_key"), Err(error));
        }
        py::env::set("PYTHON_KEYRING_BACKEND", "keyring.backends.null.Keyring");
        assert_eq!(
            get_keyring().unwrap().name(),
            "keyring.backends.null.Keyring"
        );
        py::env::set("PYTHON_KEYRING_BACKEND", "keyring.backends.fail.Keyring");
        let backend = get_keyring().unwrap();
        assert_eq!(backend.name(), "keyring.backends.fail.Keyring");
        assert_eq!(
            format!("{backend:?}"),
            "Backend(keyring.backends.fail.Keyring)"
        );
    }

    #[test]
    fn error_is_a_py_exception() {
        let e = KeyringError::new(KeyringErrorClass::PasswordDeleteError, "No such password!");
        assert_eq!(e.detail, None);
        assert_eq!(e.class_name(), "PasswordDeleteError");
        assert_eq!(e.to_string(), "No such password!");
        assert!(e.is_keyring_error());
        let any: AnyError = e.clone().into();
        assert_eq!(any.class_name(), "PasswordDeleteError");
        assert_eq!(py::exceptions::downcast::<KeyringError>(&any), Some(&e));
        assert_eq!(
            py::exceptions::format_exc(any.as_ref()),
            "PasswordDeleteError: No such password!"
        );

        let other = KeyringError::new(
            KeyringErrorClass::Other("ValueError".to_string()),
            "Empty module name",
        );
        assert_eq!(other.class_name(), "ValueError");
        assert!(!other.is_keyring_error());
        for (class_value, name) in [
            (KeyringErrorClass::KeyringError, "KeyringError"),
            (KeyringErrorClass::PasswordSetError, "PasswordSetError"),
            (KeyringErrorClass::InitError, "InitError"),
            (KeyringErrorClass::KeyringLocked, "KeyringLocked"),
            (KeyringErrorClass::NoKeyringError, "NoKeyringError"),
        ] {
            let e = KeyringError::new(class_value, "some message");
            assert_eq!(e.class_name(), name);
            assert_eq!(e.to_string(), "some message");
            assert!(e.is_keyring_error());
        }
    }
}
