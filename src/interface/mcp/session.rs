//! `codewiki/mcp/session.py`: the sessions of the MCP server.
//!
//! Each `analyze_repo` call makes a session that keeps the analysis (components, leaf nodes) in
//! memory; the other tools find it again by its id. In Python a session is one object shared by the
//! store, the tools and the tests: here it is a `SessionState` behind a `SessionHandle`.

use std::sync::{Arc, Mutex, MutexGuard};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::interface::mcp::pyvalue;
use crate::interface::mcp::workspace::SessionWorkspace;
use crate::py::datetime;
use crate::py::exceptions::BuiltinError;
use crate::py::fmt::str_value;

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

/// `_SESSION_TTL_SECONDS`: a session not used for longer than this is expired (2 hours).
pub const SESSION_TTL_SECONDS: f64 = 7200.0;
/// `_MAX_SESSIONS`.
pub const MAX_SESSIONS: usize = 10;

/// `SessionState`: the state shared by all tool calls of one session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionState {
    pub session_id: String,
    pub repo_path: String,
    pub output_dir: String,
    pub components: Arc<IndexMap<String, Node>>,
    pub leaf_nodes: Vec<String>,
    pub module_tree: Map<String, Value>,
    pub registry: Map<String, Value>,
    pub workspace: Option<SessionWorkspace>,
    pub analyzed_commit: Option<String>,
    pub docs_written: usize,
    pub created_at: f64,
    pub last_accessed: f64,
}

impl SessionState {
    /// The dataclass constructor as `SessionStore.create` calls it.
    pub fn new(
        session_id: &str,
        repo_path: &str,
        output_dir: &str,
        components: IndexMap<String, Node>,
        leaf_nodes: Vec<String>,
        workspace: Option<SessionWorkspace>,
    ) -> SessionState {
        let created_at = datetime::time();
        let last_accessed = datetime::time();
        SessionState {
            session_id: session_id.to_string(),
            repo_path: repo_path.to_string(),
            output_dir: output_dir.to_string(),
            components: Arc::new(components),
            leaf_nodes,
            module_tree: Map::new(),
            registry: Map::new(),
            workspace,
            analyzed_commit: None,
            docs_written: 0,
            created_at,
            last_accessed,
        }
    }

    /// `touch()`: `last_accessed = time.time()`.
    pub fn touch(&mut self) {
        self.last_accessed = datetime::time();
    }

    /// `is_expired`: not used for longer than `SESSION_TTL_SECONDS`.
    pub fn is_expired(&self) -> bool {
        datetime::time() - self.last_accessed > SESSION_TTL_SECONDS
    }
}

/// One session as the store, the tools and a test share it.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    inner: Arc<Mutex<SessionState>>,
}

impl SessionHandle {
    pub fn new(state: SessionState) -> SessionHandle {
        SessionHandle {
            inner: Arc::new(Mutex::new(state)),
        }
    }

    /// The state, for a short read or change. Never hold the guard across an `.await`, and never
    /// call the store while holding it.
    pub fn lock(&self) -> MutexGuard<'_, SessionState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn session_id(&self) -> String {
        self.lock().session_id.clone()
    }

    /// `a is b`.
    pub fn ptr_eq(&self, other: &SessionHandle) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// `is_expired` read under a short lock.
    fn is_expired(&self) -> bool {
        self.lock().is_expired()
    }

    /// `if state.workspace is not None: state.workspace.cleanup()`, with the session's lock let go
    /// before the folder is removed.
    fn cleanup_workspace(&self) {
        let workspace = self.lock().workspace.clone();
        if let Some(workspace) = workspace {
            workspace.cleanup();
        }
    }
}

/// `SessionStore`: the sessions by id, in the order they were made.
#[derive(Debug, Default)]
pub struct SessionStore {
    sessions: Mutex<IndexMap<String, SessionHandle>>,
}

impl SessionStore {
    pub fn new() -> SessionStore {
        SessionStore {
            sessions: Mutex::new(IndexMap::new()),
        }
    }

    fn sessions(&self) -> MutexGuard<'_, IndexMap<String, SessionHandle>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `create(..)`: drops expired sessions, evicts the least recently used one at capacity, then
    /// makes a session with a new 12-hex-digit id.
    pub fn create(
        &self,
        repo_path: &str,
        output_dir: &str,
        components: IndexMap<String, Node>,
        leaf_nodes: Vec<String>,
        workspace: Option<SessionWorkspace>,
    ) -> SessionHandle {
        let mut sessions = self.sessions();
        purge_expired_locked(&mut sessions);
        if sessions.len() >= MAX_SESSIONS {
            // min(): the first of the sessions with the smallest last_accessed.
            let mut oldest: Option<(String, f64)> = None;
            for (sid, handle) in sessions.iter() {
                let last = handle.lock().last_accessed;
                match &oldest {
                    Some((_, best)) if !(last < *best) => {}
                    _ => oldest = Some((sid.clone(), last)),
                }
            }
            if let Some((oldest_id, _)) = oldest {
                if let Some(evicted) = sessions.get(&oldest_id).cloned() {
                    evicted.cleanup_workspace();
                }
                sessions.shift_remove(&oldest_id);
            }
        }
        let mut session_id = new_id();
        while sessions.contains_key(&session_id) {
            session_id = new_id();
        }
        let handle = SessionHandle::new(SessionState::new(
            &session_id,
            repo_path,
            output_dir,
            components,
            leaf_nodes,
            workspace,
        ));
        sessions.insert(session_id, handle.clone());
        handle
    }

    /// `get(session_id)`: the session, touched; `None` for an unknown or expired one.
    pub fn get(&self, session_id: &str) -> Option<SessionHandle> {
        let mut sessions = self.sessions();
        let handle = sessions.get(session_id)?.clone();
        if handle.is_expired() {
            handle.cleanup_workspace();
            sessions.shift_remove(session_id);
            return None;
        }
        handle.lock().touch();
        Some(handle)
    }

    /// `remove(session_id)`: true when it was there.
    pub fn remove(&self, session_id: &str) -> bool {
        self.sessions().shift_remove(session_id).is_some()
    }

    /// `session_id = arguments["session_id"]` and `store.get(session_id)`, with the answer for a
    /// session that is not there.
    pub fn lookup(&self, arguments: &Args) -> Result<Result<SessionHandle, String>, BuiltinError> {
        let session_id = pyvalue::item(arguments, "session_id")?;
        if let Some(error) = pyvalue::unhashable(session_id) {
            return Err(error);
        }
        let found = match session_id {
            Value::String(sid) => self.get(sid),
            _ => None,
        };
        Ok(found.ok_or_else(|| {
            pyvalue::error_json(&format!(
                "Session {} not found or expired.",
                str_value(session_id)
            ))
        }))
    }
}

/// `uuid.uuid4().hex[:12]`.
fn new_id() -> String {
    crate::py::random::uuid4_hex().chars().take(12).collect()
}

/// `_purge_expired_locked`: removes every expired session (its workspace cleaned up).
fn purge_expired_locked(sessions: &mut IndexMap<String, SessionHandle>) {
    let expired: Vec<String> = sessions
        .iter()
        .filter(|(_, handle)| handle.is_expired())
        .map(|(sid, _)| sid.clone())
        .collect();
    for sid in expired {
        if let Some(handle) = sessions.get(&sid).cloned() {
            handle.cleanup_workspace();
        }
        sessions.shift_remove(&sid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(v: Value) -> Args {
        v.as_object().cloned().unwrap_or_default()
    }

    fn empty_session(store: &SessionStore) -> SessionHandle {
        store.create("/repo", "/repo/docs", IndexMap::new(), Vec::new(), None)
    }

    #[test]
    fn test_create_and_get_share_one_session() {
        let store = SessionStore::new();
        let session = store.create(
            "/repo",
            "/repo/docs",
            IndexMap::new(),
            vec!["a".to_string()],
            None,
        );
        let sid = session.session_id();
        assert_eq!(sid.len(), 12);
        assert!(sid
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        let again = store.get(&sid).expect("the session is there");
        assert!(again.ptr_eq(&session));
        session.lock().docs_written += 3;
        assert_eq!(again.lock().docs_written, 3);
        assert_eq!(again.lock().leaf_nodes, vec!["a".to_string()]);
        assert_eq!(again.lock().repo_path, "/repo");
        assert!(store.get("nope").is_none());
    }

    #[test]
    fn test_get_drops_an_expired_session() {
        let store = SessionStore::new();
        let old = empty_session(&store);
        let sid = old.session_id();
        old.lock().last_accessed = datetime::time() - 7201.0;
        assert!(store.get(&sid).is_none());
        assert!(!store.remove(&sid), "the expired session was dropped");

        let recent = empty_session(&store);
        let sid = recent.session_id();
        recent.lock().last_accessed = datetime::time() - 7195.0;
        let found = store.get(&sid).expect("not expired yet");
        assert!(found.ptr_eq(&recent));
        assert!(
            datetime::time() - found.lock().last_accessed < 60.0,
            "get touches the session"
        );
    }

    #[test]
    fn test_create_evicts_the_first_least_recently_used() {
        let repo = crate::py::fs::mkdtemp("mcp_session_").expect("temp folder");
        let store = SessionStore::new();
        let mut handles = Vec::new();
        for _ in 0..MAX_SESSIONS {
            let handle = empty_session(&store);
            let workspace = SessionWorkspace::new(&repo, &handle.session_id()).expect("workspace");
            handle.lock().workspace = Some(workspace);
            handles.push(handle);
        }
        let now = datetime::time();
        for handle in &handles {
            handle.lock().last_accessed = now;
        }
        handles[3].lock().last_accessed = now - 10.0;
        handles[7].lock().last_accessed = now - 10.0;
        let fourth_root = handles[3]
            .lock()
            .workspace
            .clone()
            .map(|w| w.root)
            .expect("root");
        assert!(fourth_root.exists());

        let _new = empty_session(&store);
        assert!(
            store.get(&handles[3].session_id()).is_none(),
            "the 4th was evicted"
        );
        assert!(!fourth_root.exists(), "its workspace folder is removed");
        assert!(
            store.get(&handles[7].session_id()).is_some(),
            "the 8th is still there"
        );
        assert_eq!(store.sessions().len(), MAX_SESSIONS);
        let _ = crate::py::fs::rmtree(&repo, true);
    }

    #[test]
    fn test_remove_reports_whether_it_was_there() {
        let store = SessionStore::new();
        let session = empty_session(&store);
        let sid = session.session_id();
        assert!(store.remove(&sid));
        assert!(!store.remove(&sid));
        assert!(!store.remove("unknown"));
        assert!(store.get(&sid).is_none());
    }

    #[test]
    fn test_lookup_answers() {
        let store = SessionStore::new();
        let session = empty_session(&store);
        let sid = session.session_id();
        let found = store
            .lookup(&args(json!({"session_id": sid})))
            .expect("no error");
        assert!(found.expect("found").ptr_eq(&session));

        let missing = store
            .lookup(&args(json!({"session_id": "nope"})))
            .expect("no error");
        assert_eq!(
            missing.err(),
            Some(r#"{"error": "Session nope not found or expired."}"#.to_string())
        );

        let number = store
            .lookup(&args(json!({"session_id": 5})))
            .expect("no error");
        assert_eq!(
            number.err(),
            Some(r#"{"error": "Session 5 not found or expired."}"#.to_string())
        );

        let no_arg = store.lookup(&args(json!({}))).err().expect("KeyError");
        assert_eq!(no_arg, BuiltinError::KeyError("session_id".to_string()));
        assert_eq!(no_arg.to_string(), "'session_id'");

        let list = store
            .lookup(&args(json!({"session_id": ["a"]})))
            .err()
            .expect("TypeError");
        assert_eq!(list.to_string(), "unhashable type: 'list'");
        let dict = store
            .lookup(&args(json!({"session_id": {}})))
            .err()
            .expect("TypeError");
        assert_eq!(dict.to_string(), "unhashable type: 'dict'");
    }
}
