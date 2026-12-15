//! Port of `codewiki/src/be/cluster_batch_cache.py`: the disk cache for per-batch LLM clustering partial
//! module trees.

use std::io::Write;
use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::docgen::config::{Config, CLUSTERING_BATCH_CACHE_FILENAME};
use crate::docgen::file_manager;
use crate::py::exceptions::{downcast, BuiltinError, OsError, OsErrorClass, Raised};
use crate::py::json::DumpOptions;
use crate::py::logging::Logger;
use crate::py::patch::Patch;

static LOGGER: Logger = Logger::new("codewiki.src.be.cluster_batch_cache");

pub const CACHE_VERSION: i64 = 4;

/// "__root__" for `[]`, else the names joined with "/".
pub fn clustering_cache_scope(module_path: &[String]) -> String {
    if module_path.is_empty() {
        return "__root__".to_string();
    }
    module_path.join("/")
}

/// sha256 hex of the routing fingerprint JSON (sort_keys, compact separators, ensure_ascii off), UTF-8
/// encoded. Err: UnicodeEncodeError.
pub fn clustering_request_fingerprint(
    config: &Config,
    prompt: &str,
) -> Result<String, BuiltinError> {
    let text = |s: &str| Value::String(s.to_string());
    let mut google_project = config.google_project.clone();
    let mut google_location = config.google_location.clone();
    if config.provider == "google-vertex" {
        if google_project.is_empty() {
            google_project = crate::py::env::var("GOOGLE_CLOUD_PROJECT").unwrap_or_default();
        }
        if google_location.is_empty() {
            google_location = crate::py::env::var("GOOGLE_CLOUD_LOCATION")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "global".to_string());
        }
    }
    let mut routing = Map::new();
    routing.insert("provider".to_string(), text(&config.provider));
    routing.insert("cluster_model".to_string(), text(&config.cluster_model));
    routing.insert("main_model".to_string(), text(&config.main_model));
    routing.insert("llm_base_url".to_string(), text(&config.llm_base_url));
    routing.insert(
        "azure_deployment".to_string(),
        text(&config.azure_deployment),
    );
    routing.insert("api_version".to_string(), text(&config.api_version));
    routing.insert("aws_region".to_string(), text(&config.aws_region));
    routing.insert("google_project".to_string(), Value::String(google_project));
    routing.insert(
        "google_location".to_string(),
        Value::String(google_location),
    );
    routing.insert("max_tokens".to_string(), Value::from(config.max_tokens));
    let mut context = Map::new();
    context.insert(
        "repo".to_string(),
        Value::String(crate::py::path::realpath(&config.repo_path)),
    );
    context.insert("routing".to_string(), Value::Object(routing));
    context.insert("prompt".to_string(), text(prompt));
    let canonical = crate::py::json::dumps(
        &Value::Object(context),
        &DumpOptions::default().sorted().unicode().compact(),
    );
    let bytes = crate::py::text::encode_utf8(&canonical)?;
    Ok(crate::py::hashlib::sha256_hex(&bytes))
}

/// `<scope>|<batch_index>|<first 16 hex of sha256 of the sorted ids as compact JSON>|<fingerprint>`.
pub fn batch_entry_key(
    scope: &str,
    batch_index: i64,
    node_ids: &[String],
    request_fingerprint: &str,
) -> Result<String, BuiltinError> {
    let canonical = crate::py::json::dumps(
        &sorted_ids(node_ids),
        &DumpOptions::default().unicode().compact(),
    );
    let bytes = crate::py::text::encode_utf8(&canonical)?;
    let digest = crate::py::hashlib::sha256_hex(&bytes);
    Ok(format!(
        "{scope}|{batch_index}|{}|{request_fingerprint}",
        &digest[..16]
    ))
}

/// `sorted(node_ids)` as a JSON list.
fn sorted_ids(node_ids: &[String]) -> Value {
    let mut ids = node_ids.to_vec();
    ids.sort();
    Value::Array(ids.into_iter().map(Value::String).collect())
}

/// `os.path.join(abspath(docs_dir), "temp", CLUSTERING_BATCH_CACHE_FILENAME)`.
pub fn clustering_batch_cache_path(docs_dir: &str) -> String {
    crate::py::path::join(
        &crate::py::path::abspath(docs_dir),
        &["temp", CLUSTERING_BATCH_CACHE_FILENAME],
    )
}

/// Deletes the given scopes, or the whole cache file when `scopes` is None. Never fails.
pub fn delete_clustering_batch_cache(docs_dir: &str, scopes: Option<&[String]>) {
    if docs_dir.is_empty() {
        return;
    }
    if let Some(scopes) = scopes {
        if !scopes.is_empty() {
            let mut cache = ClusterBatchCache::new(docs_dir, true);
            if let Err(e) = cache.delete_scopes(scopes) {
                LOGGER.warning(&format!(
                    "Could not save clustering batch cache at {}: {}",
                    cache.path, e
                ));
            }
        }
        return;
    }
    delete_cache_file(&clustering_batch_cache_path(docs_dir));
}

/// `_delete_cache_file`: a missing file is quiet, another OSError a warning.
fn delete_cache_file(path: &str) {
    match crate::py::fs::remove(&crate::py::path::from_text(path)) {
        Ok(()) => LOGGER.info(&format!("Removed clustering batch cache at {path}")),
        Err(e) if e.class == OsErrorClass::FileNotFoundError => {}
        Err(e) => LOGGER.warning(&format!(
            "Could not remove clustering batch cache at {path}: {e}"
        )),
    }
}

/// `isinstance(v, int) and not isinstance(v, bool)`: the integer, else None.
fn json_int(value: &Value) -> Option<i128> {
    match value {
        Value::Number(n) if !n.is_f64() => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        _ => None,
    }
}

/// `_valid_entry`.
fn valid_entry(entry: Option<&Value>) -> bool {
    let Some(Value::Object(entry)) = entry else {
        return false;
    };
    let Some(Value::Array(ids)) = entry.get("node_ids") else {
        return false;
    };
    let scope_ok = matches!(entry.get("scope"), Some(Value::String(_)));
    let fingerprint_ok =
        matches!(entry.get("request_fingerprint"), Some(Value::String(s)) if !s.is_empty());
    let index_ok = entry
        .get("batch_index")
        .and_then(json_int)
        .is_some_and(|i| i > 0);
    if !(scope_ok && fingerprint_ok && index_ok) {
        return false;
    }
    if !ids.iter().all(Value::is_string) {
        return false;
    }
    let Some(Value::Object(partial)) = entry.get("partial_tree") else {
        return false;
    };
    if partial.is_empty() {
        return false;
    }
    partial.values().all(|info| {
        let Value::Object(info) = info else {
            return false;
        };
        let path_ok = info.get("path").is_none_or(Value::is_string);
        let Some(Value::Array(components)) = info.get("components") else {
            return false;
        };
        path_ok
            && components
                .iter()
                .all(|cid| cid.is_string() && ids.contains(cid))
    })
}

/// `raw.get("version") == CACHE_VERSION` with Python's `==` (`4.0` matches, `True` does not).
fn is_cache_version(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(n)) => n.as_f64() == Some(CACHE_VERSION as f64),
        _ => false,
    }
}

/// The temp file of one `_save`: removed when the save ends, whichever way (the `finally:` arm).
struct TempFile(Option<PathBuf>);

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            match crate::py::fs::remove(&path) {
                Ok(()) => {}
                Err(e) if e.class == OsErrorClass::FileNotFoundError => {}
                Err(e) => {
                    LOGGER.warning(&format!("Could not remove temporary clustering cache: {e}"))
                }
            }
        }
    }
}

/// Partial clustering results kept under `<docs>/temp` so that a failed run goes on where it stopped.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterBatchCache {
    enabled: bool,
    path: String,
    /// `self._data["entries"]` (`self._data` is `{"version": CACHE_VERSION, "entries": ..}`)
    entries: Map<String, Value>,
}

impl ClusterBatchCache {
    /// Enabled only when `enabled` and `docs_dir` is not empty; then loads the file. Python's default:
    /// `enabled = true`.
    pub fn new(docs_dir: &str, enabled: bool) -> ClusterBatchCache {
        let enabled = enabled && !docs_dir.is_empty();
        let path = if enabled {
            clustering_batch_cache_path(docs_dir)
        } else {
            String::new()
        };
        let mut cache = ClusterBatchCache {
            enabled,
            path,
            entries: Map::new(),
        };
        if cache.enabled {
            cache.load();
        }
        cache
    }

    fn load(&mut self) {
        // except (OSError, ValueError, UnicodeError): every error a real file gives; any other class is
        // logged the same way (a stated limit: `new` cannot fail).
        let raw = match file_manager::load_json(&self.path) {
            Ok(raw) => raw,
            Err(e) => {
                LOGGER.warning(&format!(
                    "Ignoring unreadable clustering batch cache at {}: {}",
                    self.path, e
                ));
                return;
            }
        };
        let Some(Value::Object(raw)) = raw else {
            return;
        };
        if !is_cache_version(raw.get("version")) {
            return;
        }
        if let Some(Value::Object(entries)) = raw.get("entries") {
            let entries: Map<String, Value> = entries
                .iter()
                .filter(|(_, entry)| valid_entry(Some(entry)))
                .map(|(key, entry)| (key.clone(), entry.clone()))
                .collect();
            let count = entries.len();
            self.entries = entries;
            LOGGER.info(&format!(
                "Loaded clustering batch cache: {count} entries from {}",
                self.path
            ));
        }
    }

    /// `self._data` as it is written.
    fn data(&self) -> Value {
        let mut data = Map::new();
        data.insert("version".to_string(), Value::from(CACHE_VERSION));
        data.insert("entries".to_string(), Value::Object(self.entries.clone()));
        Value::Object(data)
    }

    /// `_save`: publish a complete checkpoint while keeping the previous one on interruption. An OSError
    /// is a warning and `Ok(false)`; anything else goes up. The temp file is removed on every way out.
    fn save(&self) -> Result<bool, Raised> {
        let mut temp = TempFile(None);
        let outcome = self.write_checkpoint(&mut temp);
        let result = match outcome {
            Ok(()) => Ok(true),
            Err(Raised::Exception(e)) if downcast::<OsError>(&e).is_some() => {
                LOGGER.warning(&format!(
                    "Could not save clustering batch cache at {}: {}",
                    self.path, e
                ));
                Ok(false)
            }
            Err(other) => Err(other),
        };
        drop(temp);
        result
    }

    fn write_checkpoint(&self, temp: &mut TempFile) -> Result<(), Raised> {
        let directory = crate::py::path::dirname(&self.path);
        file_manager::ensure_directory(&directory)?;
        let (mut stream, temporary_path) = crate::py::fs::named_temporary_file(
            Some(&crate::py::path::from_text(&directory)),
            ".clustering-cache-",
            "",
        )?;
        temp.0 = Some(temporary_path.clone());
        let data = self.data();
        let options = DumpOptions::indent(4).unicode();
        match JSON_DUMP.get() {
            Some(dump) => dump(&data, &mut stream, &options)?,
            None => crate::py::json::dump_to_file(&temporary_path, &data, &options)?,
        }
        stream.flush().map_err(|e| OsError::from_io(&e, None))?;
        stream.sync_all().map_err(|e| OsError::from_io(&e, None))?;
        drop(stream);
        let target = crate::py::path::from_text(&self.path);
        match OS_REPLACE.get() {
            Some(replace) => replace(&temporary_path, &target)?,
            None => crate::py::fs::replace(&temporary_path, &target)?,
        }
        Ok(())
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn scope_entry_count(&self, scope: &str) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.get("scope").and_then(Value::as_str) == Some(scope))
            .count()
    }

    /// Drops the entries of these scopes and of the scopes under them; saves the rest, or removes the file.
    pub fn delete_scopes(&mut self, scopes: &[String]) -> Result<(), Raised> {
        if !self.enabled || scopes.is_empty() {
            return Ok(());
        }
        let prefixes: Vec<String> = scopes.iter().map(|scope| format!("{scope}/")).collect();
        let before = self.entries.len();
        let remaining: Map<String, Value> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                let scope = entry.get("scope").and_then(Value::as_str).unwrap_or("");
                !scopes.iter().any(|s| s == scope)
                    && !prefixes.iter().any(|p| scope.starts_with(p.as_str()))
            })
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect();
        if remaining.len() == before {
            return Ok(());
        }
        let left = !remaining.is_empty();
        self.entries = remaining;
        if left {
            self.save()?;
        } else {
            delete_cache_file(&self.path);
        }
        Ok(())
    }

    /// A copy of the cached partial tree when a valid matching entry exists; Ok(None) otherwise.
    pub fn lookup(
        &self,
        scope: &str,
        batch_index: i64,
        node_ids: &[String],
        request_fingerprint: &str,
    ) -> Result<Option<Map<String, Value>>, BuiltinError> {
        if !self.enabled {
            return Ok(None);
        }
        let key = batch_entry_key(scope, batch_index, node_ids, request_fingerprint)?;
        let entry = self.entries.get(&key);
        if !valid_entry(entry) {
            return Ok(None);
        }
        let Some(entry) = entry else { return Ok(None) };
        if entry.get("node_ids") != Some(&sorted_ids(node_ids))
            || entry.get("scope").and_then(Value::as_str) != Some(scope)
            || entry.get("batch_index").and_then(json_int) != Some(i128::from(batch_index))
            || entry.get("request_fingerprint").and_then(Value::as_str) != Some(request_fingerprint)
        {
            return Ok(None);
        }
        let Some(Value::Object(partial)) = entry.get("partial_tree") else {
            return Ok(None);
        };
        if partial.is_empty() {
            return Ok(None);
        }
        LOGGER.info(&format!(
            "Using cached clustering result for scope {scope} batch {batch_index} ({} components).",
            node_ids.len()
        ));
        Ok(Some(partial.clone()))
    }

    /// Adds the entry and writes the checkpoint through a temp file `.clustering-cache-*` + `os.replace`.
    pub fn store(
        &mut self,
        scope: &str,
        batch_index: i64,
        node_ids: &[String],
        partial_tree: &Map<String, Value>,
        request_fingerprint: &str,
    ) -> Result<(), Raised> {
        if !self.enabled || partial_tree.is_empty() {
            return Ok(());
        }
        let key = batch_entry_key(scope, batch_index, node_ids, request_fingerprint)?;
        let mut entry = Map::new();
        entry.insert("scope".to_string(), Value::String(scope.to_string()));
        entry.insert("batch_index".to_string(), Value::from(batch_index));
        entry.insert("node_ids".to_string(), sorted_ids(node_ids));
        entry.insert(
            "request_fingerprint".to_string(),
            Value::String(request_fingerprint.to_string()),
        );
        entry.insert(
            "partial_tree".to_string(),
            Value::Object(partial_tree.clone()),
        );
        let entry = Value::Object(entry);
        if !valid_entry(Some(&entry)) {
            return Ok(());
        }
        self.entries.insert(key, entry);
        if !self.save()? {
            return Ok(());
        }
        let module_names: Vec<&str> = partial_tree.keys().map(String::as_str).collect();
        let shown = module_names
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let more = if module_names.len() > 5 { "..." } else { "" };
        LOGGER.info(&format!(
            "Stored clustering batch cache for scope {scope} batch {batch_index} ({} components, {} modules: \
             {shown}{more}); {} total entries at {}",
            node_ids.len(),
            module_names.len(),
            self.entry_count(),
            self.path
        ));
        Ok(())
    }
}

/// `monkeypatch.setattr("codewiki.src.be.cluster_batch_cache.os.replace", fake)`.  (inside)
pub type ReplaceFn = std::sync::Arc<
    dyn Fn(&std::path::Path, &std::path::Path) -> Result<(), crate::py::exceptions::OsError>
        + Send
        + Sync,
>;
pub static OS_REPLACE: Patch<ReplaceFn> =
    Patch::new("codewiki.src.be.cluster_batch_cache.os.replace");

/// `monkeypatch.setattr(json, "dump", fake)` while the cache writes.  (inside)
pub type JsonDumpFn = std::sync::Arc<
    dyn Fn(&Value, &mut dyn std::io::Write, &crate::py::json::DumpOptions) -> Result<(), Raised>
        + Send
        + Sync,
>;
pub static JSON_DUMP: Patch<JsonDumpFn> =
    Patch::new("codewiki.src.be.cluster_batch_cache.json.dump");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::BaseError;
    use serde_json::json;
    use std::sync::Arc;

    /// A fresh folder, removed when dropped.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> TempDir {
            TempDir(crate::py::fs::mkdtemp("cluster-cache-").expect("temp dir"))
        }
        fn path(&self) -> String {
            crate::py::path::to_text(&self.0)
        }
        fn temp_names(&self) -> Vec<String> {
            let mut names = crate::py::fs::listdir(&self.0.join("temp")).unwrap_or_default();
            names.sort();
            names
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.0, true);
        }
    }

    fn tree_of(cid: &str) -> Map<String, Value> {
        match json!({"Module": {"components": [cid]}}) {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn ids(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn lookup(
        cache: &ClusterBatchCache,
        scope: &str,
        index: i64,
        nodes: &[&str],
    ) -> Option<Map<String, Value>> {
        cache
            .lookup(scope, index, &ids(nodes), "test-request")
            .expect("lookup")
    }

    #[test]
    fn test_store_and_lookup_roundtrip() {
        let dir = TempDir::new();
        let mut cache = ClusterBatchCache::new(&dir.path(), true);
        cache
            .store(
                "__root__",
                1,
                &ids(&["a", "b"]),
                &tree_of("a"),
                "request-one",
            )
            .expect("store");
        assert_eq!(
            cache
                .lookup("__root__", 1, &ids(&["b", "a"]), "request-one")
                .expect("ok"),
            Some(tree_of("a"))
        );
        assert_eq!(
            cache
                .lookup("__root__", 1, &ids(&["a", "b"]), "request-two")
                .expect("ok"),
            None
        );
        assert_eq!(
            cache
                .lookup("__root__", 1, &ids(&["a", "c"]), "request-one")
                .expect("ok"),
            None
        );
        assert_eq!(
            cache
                .lookup("__root__", 2, &ids(&["a", "b"]), "request-one")
                .expect("ok"),
            None
        );
        let resumed = ClusterBatchCache::new(&dir.path(), true);
        assert_eq!(resumed.entry_count(), 1);
        assert_eq!(resumed.scope_entry_count("__root__"), 1);
        assert_eq!(
            resumed
                .lookup("__root__", 1, &ids(&["a", "b"]), "request-one")
                .expect("ok"),
            Some(tree_of("a"))
        );
        // The file is json.dump(indent=4, ensure_ascii=False) of the version and the entries.
        let text =
            std::fs::read_to_string(clustering_batch_cache_path(&dir.path())).expect("cache file");
        assert!(
            text.starts_with("{\n    \"version\": 4,\n    \"entries\": {\n        \"__root__|1|")
        );
        // A tree whose components are not in the batch is not stored; a disabled cache does nothing.
        cache
            .store(
                "__root__",
                3,
                &ids(&["a"]),
                &tree_of("outside"),
                "request-one",
            )
            .expect("store");
        assert_eq!(cache.entry_count(), 1);
        let mut disabled = ClusterBatchCache::new(&dir.path(), false);
        disabled
            .store("x", 1, &ids(&["a"]), &tree_of("a"), "r")
            .expect("store");
        assert_eq!(disabled.entry_count(), 0);
        assert_eq!(
            disabled
                .lookup("__root__", 1, &ids(&["a", "b"]), "request-one")
                .expect("ok"),
            None
        );
        assert_eq!(clustering_cache_scope(&[]), "__root__");
        assert_eq!(clustering_cache_scope(&ids(&["A", "B"])), "A/B");
    }

    #[test]
    fn test_interrupted_write_preserves_previous_checkpoint() {
        let dir = TempDir::new();
        let mut cache = ClusterBatchCache::new(&dir.path(), true);
        cache
            .store("__root__", 1, &ids(&["a"]), &tree_of("a"), "test-request")
            .expect("store");
        {
            let interrupted: JsonDumpFn = Arc::new(|_data, stream, _options| {
                let _ = stream.write_all(b"{\"version\":");
                let _ = stream.flush();
                Err(Raised::Base(BaseError::KeyboardInterrupt(String::new())))
            });
            let _guard = JSON_DUMP.set(interrupted);
            let err = cache
                .store("__root__", 2, &ids(&["b"]), &tree_of("b"), "test-request")
                .expect_err("interrupted");
            assert!(err.is_keyboard_interrupt());
        }
        let resumed = ClusterBatchCache::new(&dir.path(), true);
        assert_eq!(lookup(&resumed, "__root__", 1, &["a"]), Some(tree_of("a")));
        assert_eq!(lookup(&resumed, "__root__", 2, &["b"]), None);
        assert_eq!(
            dir.temp_names(),
            vec!["clustering_batch_cache.json".to_string()]
        );
    }

    #[test]
    fn test_failed_replace_preserves_previous_checkpoint() {
        let dir = TempDir::new();
        let mut cache = ClusterBatchCache::new(&dir.path(), true);
        cache
            .store("__root__", 1, &ids(&["a"]), &tree_of("a"), "test-request")
            .expect("store");
        let capture = crate::py::logging::capture();
        {
            let denied: ReplaceFn = Arc::new(|_, _| {
                Err(OsError::with_message(
                    OsErrorClass::PermissionError,
                    "replace denied",
                ))
            });
            let _guard = OS_REPLACE.set(denied);
            cache
                .store("__root__", 2, &ids(&["b"]), &tree_of("b"), "test-request")
                .expect("a warning only");
        }
        let resumed = ClusterBatchCache::new(&dir.path(), true);
        assert_eq!(lookup(&resumed, "__root__", 1, &["a"]), Some(tree_of("a")));
        assert_eq!(lookup(&resumed, "__root__", 2, &["b"]), None);
        assert!(capture.text().contains("replace denied"));
        assert_eq!(dir.temp_names().len(), 1);
    }

    #[test]
    fn test_invalid_cache_is_a_miss() {
        let contents = [
            String::new(),
            "{\"version\":".to_string(),
            "[]".to_string(),
            "null".to_string(),
            "42".to_string(),
            "\"text\"".to_string(),
            "{\"version\": -1, \"entries\": {}}".to_string(),
            "{\"version\": 4, \"entries\": []}".to_string(),
            "{\"version\": true, \"entries\": {}}".to_string(),
        ];
        for content in contents {
            let dir = TempDir::new();
            let path = clustering_batch_cache_path(&dir.path());
            std::fs::create_dir(dir.0.join("temp")).expect("mkdir");
            std::fs::write(&path, &content).expect("write");
            let cache = ClusterBatchCache::new(&dir.path(), true);
            assert_eq!(cache.entry_count(), 0, "{content}");
            assert_eq!(lookup(&cache, "__root__", 1, &["a"]), None, "{content}");
        }
        // Malformed entries are dropped one by one; an entry naming components outside its batch too.
        let dir = TempDir::new();
        let mut cache = ClusterBatchCache::new(&dir.path(), true);
        cache
            .store("__root__", 1, &ids(&["a"]), &tree_of("a"), "test-request")
            .expect("store");
        cache
            .store("__root__", 2, &ids(&["b"]), &tree_of("b"), "test-request")
            .expect("store");
        let path = clustering_batch_cache_path(&dir.path());
        let mut data: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let entries = data["entries"].as_object_mut().expect("entries");
        let second = entries.keys().nth(1).expect("two entries").clone();
        entries[&second]["partial_tree"]["Module"]["components"] = json!(["b", "outside"]);
        entries.insert("null".to_string(), Value::Null);
        entries.insert("list".to_string(), json!([]));
        entries.insert("bad".to_string(), json!({"scope": "__root__"}));
        std::fs::write(&path, data.to_string()).expect("write");
        let resumed = ClusterBatchCache::new(&dir.path(), true);
        assert_eq!(resumed.entry_count(), 1);
        assert_eq!(lookup(&resumed, "__root__", 1, &["a"]), Some(tree_of("a")));
        assert_eq!(lookup(&resumed, "__root__", 2, &["b"]), None);
    }

    #[test]
    fn test_scoped_cleanup_preserves_unrelated_scopes() {
        let dir = TempDir::new();
        let mut cache = ClusterBatchCache::new(&dir.path(), true);
        let scopes = [
            "core",
            "core/child",
            "core_extra",
            "failed",
            "failed/child",
            "__root__",
        ];
        for scope in scopes {
            cache
                .store(scope, 1, &ids(&["a"]), &tree_of("a"), "test-request")
                .expect("store");
        }
        delete_clustering_batch_cache(&dir.path(), Some(&[]));
        assert_eq!(ClusterBatchCache::new(&dir.path(), true).entry_count(), 6);
        delete_clustering_batch_cache(&dir.path(), Some(&ids(&["core"])));
        let resumed = ClusterBatchCache::new(&dir.path(), true);
        assert_eq!(resumed.entry_count(), 4);
        for scope in scopes {
            let gone = lookup(&resumed, scope, 1, &["a"]).is_none();
            assert_eq!(gone, scope == "core" || scope == "core/child", "{scope}");
        }
        delete_clustering_batch_cache(&dir.path(), Some(&ids(&scopes[2..])));
        assert!(!std::path::Path::new(&clustering_batch_cache_path(&dir.path())).exists());
    }

    #[test]
    fn test_cleanup_does_not_parse_cache() {
        let dir = TempDir::new();
        let path = clustering_batch_cache_path(&dir.path());
        std::fs::create_dir(dir.0.join("temp")).expect("mkdir");
        std::fs::write(&path, "broken JSON").expect("write");
        delete_clustering_batch_cache(&dir.path(), None);
        delete_clustering_batch_cache(&dir.path(), None);
        delete_clustering_batch_cache("", None);
        assert!(!std::path::Path::new(&path).exists());
    }
}
