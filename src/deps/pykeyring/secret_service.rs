//! The Secret Service backend of keyring 25.7.0 (`keyring.backends.SecretService.Keyring`) over a seam:
//! the D-Bus side (what the Python library reaches through `secretstorage`) is the trait
//! [`SecretCollection`], the default collection of the Secret Service.
//!
//! - [`StoreCollection`] (private) is the real one: the system's Secret Service, reached through the
//!   crate's store.
//! - [`FakeSecretService`] is a public fake in memory for tests: it logs each request the way the probe
//!   `secret_service_backend.py` logs them, lists its items, and lets a test add an item written by
//!   another program, a secret that is not UTF-8, or lock the collection. It never reaches D-Bus.
//!
//! The steps of the backend ([`get_password`], [`set_password`], [`delete_password`]) are the Python
//! ones, run on any collection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use keyring_core::{CredentialStore, Entry, Error};
use serde_json::{json, Map, Value};

use super::{entry_set, store_error, KeyringError, KeyringErrorClass, Op, NO_SUCH_PASSWORD};
use crate::py::text::Errors;

/// `appid` of the backend: the third attribute of every item it writes.
pub const APPLICATION: &str = "Python keyring library";

/// The content type `secretstorage.Collection.create_item` gives a secret by default.
pub const CONTENT_TYPE: &str = "text/plain";

/// `str(e)` of the `KeyringLocked` raised when the collection stays locked.
const COLLECTION_LOCKED: &str = "Failed to unlock the collection!";

/// `str(e)` of the `KeyringLocked` raised when an item stays locked.
const ITEM_LOCKED: &str = "Failed to unlock the item!";

/// A failed D-Bus request (`secretstorage`'s exceptions, or a D-Bus error).
#[derive(Debug)]
pub struct SecretServiceError(Error);

impl SecretServiceError {
    /// A failure of the service, with its text (for fakes).
    pub fn new(message: impl Into<String>) -> SecretServiceError {
        SecretServiceError(Error::PlatformFailure(message.into().into()))
    }

    /// The service refused access (a locked item the user did not unlock), for fakes.
    pub fn locked(message: impl Into<String>) -> SecretServiceError {
        SecretServiceError(Error::NoStorageAccess(message.into().into()))
    }

    /// The Python error a call of the backend raises for it.
    fn into_keyring_error(self, op: Op) -> KeyringError {
        store_error(op, self.0, false)
    }
}

impl From<Error> for SecretServiceError {
    fn from(e: Error) -> SecretServiceError {
        SecretServiceError(e)
    }
}

impl std::fmt::Display for SecretServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for SecretServiceError {}

/// One item of the Secret Service (`secretstorage.Item`), as the backend uses it.
pub trait SecretItem {
    /// `item.is_locked()`.
    fn is_locked(&self) -> Result<bool, SecretServiceError>;
    /// `item.unlock()`: may prompt the user.
    fn unlock(&self) -> Result<(), SecretServiceError>;
    /// `item.get_secret()`: the bytes of the secret.
    fn get_secret(&self) -> Result<Vec<u8>, SecretServiceError>;
    /// `item.delete()`.
    fn delete(&self) -> Result<(), SecretServiceError>;
}

/// The default collection of the Secret Service (`secretstorage.get_default_collection(bus)`), as the
/// backend uses it.
pub trait SecretCollection: Send + Sync {
    /// `collection.is_locked()`.
    fn is_locked(&self) -> Result<bool, SecretServiceError>;
    /// `collection.unlock()`: may prompt the user, who may dismiss the prompt.
    fn unlock(&self) -> Result<(), SecretServiceError>;
    /// `collection.search_items(attributes)`: the items that carry every attribute asked for (they may
    /// carry more), in the service's order.
    fn search_items(
        &self,
        attributes: &[(&str, &str)],
    ) -> Result<Vec<Box<dyn SecretItem>>, SecretServiceError>;
    /// `collection.create_item(label, attributes, secret, replace, content_type)`: with `replace`, an
    /// item with the same attributes is replaced.
    fn create_item(
        &self,
        label: &str,
        attributes: &[(&str, &str)],
        secret: &str,
        replace: bool,
        content_type: &str,
    ) -> Result<(), SecretServiceError>;
}

/// `Keyring._query(service, username)`: the attributes of a search.
fn query<'a>(service: &'a str, username: &'a str) -> [(&'a str, &'a str); 2] {
    [("username", username), ("service", service)]
}

/// `Keyring.get_preferred_collection()`, once the collection is open: a locked collection is
/// unlocked; when it stays locked (the user dismissed the prompt), `KeyringLocked`.
fn ensure_unlocked(collection: &dyn SecretCollection, op: Op) -> Result<(), KeyringError> {
    let locked = |c: &dyn SecretCollection| c.is_locked().map_err(|e| e.into_keyring_error(op));
    if locked(collection)? {
        collection.unlock().map_err(|e| e.into_keyring_error(op))?;
        if locked(collection)? {
            return Err(KeyringError::new(
                KeyringErrorClass::KeyringLocked,
                COLLECTION_LOCKED,
            ));
        }
    }
    Ok(())
}

/// `Keyring.get_password(service, username)`: the secret of the first item found, decoded as UTF-8
/// (strict); `None` when no item matches.
pub fn get_password(
    collection: &dyn SecretCollection,
    service: &str,
    username: &str,
) -> Result<Option<String>, KeyringError> {
    let fail = |e: SecretServiceError| e.into_keyring_error(Op::Get);
    ensure_unlocked(collection, Op::Get)?;
    let items = collection
        .search_items(&query(service, username))
        .map_err(fail)?;
    let Some(item) = items.into_iter().next() else {
        return Ok(None);
    };
    // `Keyring.unlock(item)`.
    item.unlock().map_err(fail)?;
    if item.is_locked().map_err(fail)? {
        return Err(KeyringError::new(
            KeyringErrorClass::KeyringLocked,
            ITEM_LOCKED,
        ));
    }
    let secret = item.get_secret().map_err(fail)?;
    match crate::py::text::decode_utf8(&secret, Errors::Strict) {
        Ok(password) => Ok(Some(password)),
        Err(e) => Err(KeyringError::other("UnicodeDecodeError", e.to_string())),
    }
}

/// `Keyring.set_password(service, username, password)`: one item with the label
/// `Password for '<username>' on '<service>'` and the attributes application, service, username,
/// replacing the one with the same attributes.
pub fn set_password(
    collection: &dyn SecretCollection,
    service: &str,
    username: &str,
    password: &str,
) -> Result<(), KeyringError> {
    ensure_unlocked(collection, Op::Set)?;
    let label = format!("Password for '{username}' on '{service}'");
    let attributes = [
        ("application", APPLICATION),
        ("service", service),
        ("username", username),
    ];
    collection
        .create_item(&label, &attributes, password, true, CONTENT_TYPE)
        .map_err(|e| e.into_keyring_error(Op::Set))
}

/// `Keyring.delete_password(service, username)`: deletes the first item found only; none:
/// `PasswordDeleteError("No such password!")`.
pub fn delete_password(
    collection: &dyn SecretCollection,
    service: &str,
    username: &str,
) -> Result<(), KeyringError> {
    let fail = |e: SecretServiceError| e.into_keyring_error(Op::Delete);
    ensure_unlocked(collection, Op::Delete)?;
    let items = collection
        .search_items(&query(service, username))
        .map_err(fail)?;
    match items.into_iter().next() {
        Some(item) => item.delete().map_err(fail),
        None => Err(KeyringError::new(
            KeyringErrorClass::PasswordDeleteError,
            NO_SUCH_PASSWORD,
        )),
    }
}

// ---------------------------------------------------------------- the real Secret Service

/// The system's Secret Service, through the crate's store. What the crate cannot do as `secretstorage`
/// does: it unlocks by itself (a dismissed prompt is an error of the request), it
/// searches every collection, it writes the content type `application/octet-stream`, and it cannot
/// add an item next to one of another program that has the same service and username (it writes that
/// one instead).
pub(super) struct StoreCollection {
    store: Arc<CredentialStore>,
}

impl StoreCollection {
    pub(super) fn new(store: Arc<CredentialStore>) -> StoreCollection {
        StoreCollection { store }
    }
}

struct StoreItem(Entry);

impl SecretItem for StoreItem {
    fn is_locked(&self) -> Result<bool, SecretServiceError> {
        Ok(false)
    }
    fn unlock(&self) -> Result<(), SecretServiceError> {
        Ok(())
    }
    fn get_secret(&self) -> Result<Vec<u8>, SecretServiceError> {
        Ok(self.0.get_secret()?)
    }
    fn delete(&self) -> Result<(), SecretServiceError> {
        Ok(self.0.delete_credential()?)
    }
}

fn spec<'a>(attributes: &[(&'a str, &'a str)]) -> HashMap<&'a str, &'a str> {
    attributes.iter().copied().collect()
}

impl SecretCollection for StoreCollection {
    fn is_locked(&self) -> Result<bool, SecretServiceError> {
        Ok(false)
    }
    fn unlock(&self) -> Result<(), SecretServiceError> {
        Ok(())
    }
    fn search_items(
        &self,
        attributes: &[(&str, &str)],
    ) -> Result<Vec<Box<dyn SecretItem>>, SecretServiceError> {
        let entries = Entry::search_in_store(&self.store, &spec(attributes))?;
        Ok(entries
            .into_iter()
            .map(|entry| Box::new(StoreItem(entry)) as Box<dyn SecretItem>)
            .collect())
    }
    fn create_item(
        &self,
        label: &str,
        attributes: &[(&str, &str)],
        secret: &str,
        replace: bool,
        _content_type: &str,
    ) -> Result<(), SecretServiceError> {
        let wanted = spec(attributes);
        if replace {
            // The item with these very attributes, when there is one: its secret is replaced.
            for entry in Entry::search_in_store(&self.store, &wanted)? {
                let same = entry.get_attributes().is_ok_and(|found| {
                    found.len() == wanted.len()
                        && wanted
                            .iter()
                            .all(|(k, v)| found.get(*k).map(String::as_str) == Some(*v))
                });
                if same {
                    return Ok(entry.set_password(secret)?);
                }
            }
        }
        // A new item, built by the crate from its service and username (the label as a modifier);
        // the other attributes after it, best effort.
        let service = wanted.get("service").copied().unwrap_or_default();
        let username = wanted.get("username").copied().unwrap_or_default();
        let modifiers = HashMap::from([("label", label)]);
        let entry = Entry::new_in_store_with_modifiers(&self.store, service, username, &modifiers)?;
        let written = entry_set(entry, secret)?;
        let others: HashMap<&str, &str> = wanted
            .iter()
            .filter(|(k, _)| **k != "service" && **k != "username")
            .map(|(k, v)| (*k, *v))
            .collect();
        if !others.is_empty() {
            let _ = written.update_attributes(&others);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- the fake for tests

/// One request the fake received, as the probe logs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretServiceRequest {
    /// `Collection.search_items`.
    SearchItems { attributes: Vec<(String, String)> },
    /// `Collection.create_item`. `secret_type`: the Python type of the secret (`str`).
    CreateItem {
        label: String,
        attributes: Vec<(String, String)>,
        secret_type: String,
        replace: bool,
        content_type: String,
    },
    /// `Collection.unlock`.
    UnlockCollection,
    /// `Item.get_secret` of the item with this label.
    GetSecret { label: String },
    /// `Item.delete` of the item with this label and these attributes.
    DeleteItem {
        label: String,
        attributes: Vec<(String, String)>,
    },
}

fn attributes_json(attributes: &[(String, String)]) -> Value {
    let map: Map<String, Value> = attributes
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    Value::Object(map)
}

impl SecretServiceRequest {
    /// The entry of the probe's `LOG`.
    pub fn to_json(&self) -> Value {
        match self {
            SecretServiceRequest::SearchItems { attributes } => json!({
                "call": "Collection.search_items",
                "attributes": attributes_json(attributes),
            }),
            SecretServiceRequest::CreateItem {
                label,
                attributes,
                secret_type,
                replace,
                content_type,
            } => json!({
                "call": "Collection.create_item",
                "label": label,
                "attributes": attributes_json(attributes),
                "secret_type": secret_type,
                "replace": replace,
                "content_type": content_type,
            }),
            SecretServiceRequest::UnlockCollection => json!({ "call": "Collection.unlock" }),
            SecretServiceRequest::GetSecret { label } => json!({
                "call": "Item.get_secret",
                "label": label,
            }),
            SecretServiceRequest::DeleteItem { label, attributes } => json!({
                "call": "Item.delete",
                "label": label,
                "attributes": attributes_json(attributes),
            }),
        }
    }
}

/// An item of the fake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeItem {
    pub label: String,
    /// In the order they were given.
    pub attributes: Vec<(String, String)>,
    pub secret: Vec<u8>,
    pub content_type: String,
}

impl FakeItem {
    fn has(&self, key: &str, value: &str) -> bool {
        self.attributes.iter().any(|(k, v)| k == key && v == value)
    }

    /// The same attributes, in any order (Python's dict equality).
    fn same_attributes(&self, attributes: &[(String, String)]) -> bool {
        self.attributes.len() == attributes.len() && attributes.iter().all(|(k, v)| self.has(k, v))
    }
}

#[derive(Default)]
struct FakeState {
    /// Each item with its id, in the order of the collection.
    items: Vec<(u64, FakeItem)>,
    next_id: u64,
    locked: bool,
    requests: Vec<SecretServiceRequest>,
}

/// A Secret Service in memory with one default collection, which follows the Secret Service rules:
/// a search finds the items that carry every attribute asked for (they may carry more), and
/// `replace` replaces the item with the same attributes (the new one goes last). A locked collection
/// stays locked: its unlock prompt is always dismissed. Cheap to clone; clones share the service.
#[derive(Clone, Default)]
pub struct FakeSecretService {
    state: Arc<Mutex<FakeState>>,
}

fn owned(attributes: &[(&str, &str)]) -> Vec<(String, String)> {
    attributes
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

impl FakeSecretService {
    /// An empty, unlocked collection.
    pub fn new() -> FakeSecretService {
        FakeSecretService::default()
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        // A test that panicked while holding the lock leaves a state that is still whole.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `keyring.backends.SecretService.Keyring` over this service.
    pub fn backend(&self) -> super::Backend {
        super::Backend::secret_service(Arc::new(self.clone()))
    }

    /// Adds an item as another program would (no request is logged), last in the collection.
    pub fn add_item(
        &self,
        label: &str,
        attributes: &[(&str, &str)],
        secret: &[u8],
        content_type: &str,
    ) {
        let mut state = self.lock();
        state.next_id += 1;
        let id = state.next_id;
        state.items.push((
            id,
            FakeItem {
                label: label.to_string(),
                attributes: owned(attributes),
                secret: secret.to_vec(),
                content_type: content_type.to_string(),
            },
        ));
    }

    /// Removes every item (no request is logged).
    pub fn clear_items(&self) {
        self.lock().items.clear();
    }

    /// Locks or unlocks the collection.
    pub fn set_locked(&self, locked: bool) {
        self.lock().locked = locked;
    }

    /// The items, in the order of the collection.
    pub fn items(&self) -> Vec<FakeItem> {
        self.lock()
            .items
            .iter()
            .map(|(_, item)| item.clone())
            .collect()
    }

    /// The requests received since the last call, in order; the log is emptied.
    pub fn take_requests(&self) -> Vec<SecretServiceRequest> {
        std::mem::take(&mut self.lock().requests)
    }

    fn log(&self, request: SecretServiceRequest) {
        self.lock().requests.push(request);
    }
}

/// An item of the fake, found by a search.
struct FakeItemRef {
    service: FakeSecretService,
    id: u64,
}

impl FakeItemRef {
    fn item(&self) -> Result<FakeItem, SecretServiceError> {
        let state = self.service.lock();
        match state.items.iter().find(|(id, _)| *id == self.id) {
            Some((_, item)) => Ok(item.clone()),
            None => Err(SecretServiceError(Error::NoEntry)),
        }
    }
}

impl SecretItem for FakeItemRef {
    fn is_locked(&self) -> Result<bool, SecretServiceError> {
        Ok(false)
    }
    fn unlock(&self) -> Result<(), SecretServiceError> {
        Ok(())
    }
    fn get_secret(&self) -> Result<Vec<u8>, SecretServiceError> {
        let item = self.item()?;
        self.service
            .log(SecretServiceRequest::GetSecret { label: item.label });
        Ok(item.secret)
    }
    fn delete(&self) -> Result<(), SecretServiceError> {
        let item = self.item()?;
        self.service.log(SecretServiceRequest::DeleteItem {
            label: item.label,
            attributes: item.attributes,
        });
        self.service.lock().items.retain(|(id, _)| *id != self.id);
        Ok(())
    }
}

impl SecretCollection for FakeSecretService {
    fn is_locked(&self) -> Result<bool, SecretServiceError> {
        Ok(self.lock().locked)
    }
    fn unlock(&self) -> Result<(), SecretServiceError> {
        // The user dismissed the prompt: the collection stays locked.
        self.log(SecretServiceRequest::UnlockCollection);
        Ok(())
    }
    fn search_items(
        &self,
        attributes: &[(&str, &str)],
    ) -> Result<Vec<Box<dyn SecretItem>>, SecretServiceError> {
        self.log(SecretServiceRequest::SearchItems {
            attributes: owned(attributes),
        });
        let state = self.lock();
        Ok(state
            .items
            .iter()
            .filter(|(_, item)| attributes.iter().all(|(k, v)| item.has(k, v)))
            .map(|(id, _)| {
                Box::new(FakeItemRef {
                    service: self.clone(),
                    id: *id,
                }) as Box<dyn SecretItem>
            })
            .collect())
    }
    fn create_item(
        &self,
        label: &str,
        attributes: &[(&str, &str)],
        secret: &str,
        replace: bool,
        content_type: &str,
    ) -> Result<(), SecretServiceError> {
        let attributes = owned(attributes);
        self.log(SecretServiceRequest::CreateItem {
            label: label.to_string(),
            attributes: attributes.clone(),
            secret_type: "str".to_string(),
            replace,
            content_type: content_type.to_string(),
        });
        let mut state = self.lock();
        if replace {
            state
                .items
                .retain(|(_, item)| !item.same_attributes(&attributes));
        }
        state.next_id += 1;
        let id = state.next_id;
        state.items.push((
            id,
            FakeItem {
                label: label.to_string(),
                attributes,
                // `secretstorage.util.format_secret`: a str is sent as UTF-8.
                secret: secret.as_bytes().to_vec(),
                content_type: content_type.to_string(),
            },
        ));
        Ok(())
    }
}
