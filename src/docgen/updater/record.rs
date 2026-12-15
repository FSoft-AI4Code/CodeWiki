//! The record of one update step (`codewiki/src/be/updater/record.py`): every decision of one incremental
//! step, written to `update_record.json` in the docs folder and summarised in `metadata.json`.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::py::exceptions::{downcast, AnyError, BuiltinError, OsError};
use crate::py::json::{DumpOptions, JSONDecodeError};

pub const RECORD_FILENAME: &str = "update_record.json";
pub const OUTCOME_NO_CHANGE: &str = "no_change";
pub const OUTCOME_INCREMENTAL: &str = "incremental";
pub const OUTCOME_FULL_FALLBACK: &str = "full_fallback";
pub const OUTCOME_DETECTOR_FAILURE: &str = "detector_failure";

/// The timestamp format of `started_at` / `finished_at`.
pub(crate) const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%z";

fn opt_str(v: &Option<String>) -> Value {
    match v {
        Some(s) => Value::from(s.clone()),
        None => Value::Null,
    }
}

fn strings(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::from).collect())
}

/// One model or agent call. `kind`: leaf_agent | rewrite | create | routing | stale_fix | missing_pages | recluster.
#[derive(Debug, Clone, PartialEq)]
pub struct CallCost {
    pub kind: String,
    pub target: String,
    pub seconds: f64,
    pub usage: Option<Map<String, Value>>,
    pub error: Option<String>,
}

impl CallCost {
    /// `CallCost(kind, target, seconds, usage, error)`.
    pub fn new(
        kind: &str,
        target: &str,
        seconds: f64,
        usage: Option<Map<String, Value>>,
        error: Option<String>,
    ) -> CallCost {
        CallCost {
            kind: kind.to_string(),
            target: target.to_string(),
            seconds,
            usage,
            error,
        }
    }

    /// asdict: kind, target, seconds, usage, error (None is null).
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert("kind".to_string(), Value::from(self.kind.clone()));
        d.insert("target".to_string(), Value::from(self.target.clone()));
        d.insert("seconds".to_string(), Value::from(self.seconds));
        d.insert(
            "usage".to_string(),
            self.usage
                .as_ref()
                .map_or(Value::Null, |u| Value::Object(u.clone())),
        );
        d.insert("error".to_string(), opt_str(&self.error));
        d
    }
}

/// What was decided for one page. `verdict`: no-op | patch | rewrite | create | delete.
#[derive(Debug, Clone, PartialEq)]
pub struct PageVerdict {
    pub page: String,
    pub verdict: String,
    pub reason: String,
    pub by_leaf: String,
    pub changed_on_disk: Option<bool>,
}

impl PageVerdict {
    pub fn new(
        page: &str,
        verdict: &str,
        reason: &str,
        by_leaf: &str,
        changed_on_disk: Option<bool>,
    ) -> PageVerdict {
        PageVerdict {
            page: page.to_string(),
            verdict: verdict.to_string(),
            reason: reason.to_string(),
            by_leaf: by_leaf.to_string(),
            changed_on_disk,
        }
    }

    /// asdict: page, verdict, reason, by_leaf, changed_on_disk.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert("page".to_string(), Value::from(self.page.clone()));
        d.insert("verdict".to_string(), Value::from(self.verdict.clone()));
        d.insert("reason".to_string(), Value::from(self.reason.clone()));
        d.insert("by_leaf".to_string(), Value::from(self.by_leaf.clone()));
        d.insert(
            "changed_on_disk".to_string(),
            self.changed_on_disk.map_or(Value::Null, Value::from),
        );
        d
    }
}

/// Every decision of one update step, written to update_record.json and summarised in metadata.json.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateRecord {
    pub started_at: String,
    pub finished_at: Option<String>,
    pub outcome: String,
    pub options: Map<String, Value>,
    pub revision: Map<String, Value>,
    pub diff: Map<String, Value>,
    pub repair: Map<String, Value>,
    pub reclustered: Vec<Vec<String>>,
    pub reports: Map<String, Value>,
    pub ownership: Vec<Value>,
    pub active: Vec<Value>,
    pub write_sets: IndexMap<String, Vec<String>>,
    pub fallback: Map<String, Value>,
    pub verdicts: Vec<Value>,
    pub pages_written: Vec<String>,
    pub pages_removed: Vec<String>,
    pub write_set_violations: Vec<Value>,
    pub stale_scan: Map<String, Value>,
    pub calls: Vec<Value>,
    pub detector_notes: Vec<String>,
    pub errors: Vec<String>,
    pub wall_seconds: Option<f64>,
    pub usage_report: Option<Map<String, Value>>,
    pub run_id: String,
}

/// `UpdateRecord()`: `UpdateRecord::new(Map::new())`.
impl Default for UpdateRecord {
    fn default() -> Self {
        UpdateRecord::new(Map::new())
    }
}

/// A running sum of `usage_total`: Python's `int` until a float is added.
#[derive(Clone, Copy)]
enum Sum {
    Int(i64),
    Float(f64),
}

impl Sum {
    fn add(self, v: &Value) -> Option<Sum> {
        let next = match v {
            Value::Bool(b) => self.add_int(i64::from(*b)),
            Value::Number(n) => match n.as_i64() {
                Some(i) if !n.is_f64() => self.add_int(i),
                _ => Sum::Float(self.as_f64() + n.as_f64()?),
            },
            _ => return None,
        };
        Some(next)
    }

    fn add_int(self, i: i64) -> Sum {
        match self {
            Sum::Int(a) => match a.checked_add(i) {
                Some(s) => Sum::Int(s),
                None => Sum::Float(a as f64 + i as f64),
            },
            Sum::Float(a) => Sum::Float(a + i as f64),
        }
    }

    fn as_f64(self) -> f64 {
        match self {
            Sum::Int(a) => a as f64,
            Sum::Float(a) => a,
        }
    }

    fn to_value(self) -> Value {
        match self {
            Sum::Int(a) => Value::from(a),
            Sum::Float(a) => Value::from(a),
        }
    }
}

fn sorted_unique(items: &[String]) -> Value {
    let set: BTreeSet<&String> = items.iter().collect();
    Value::Array(set.into_iter().cloned().map(Value::from).collect())
}

impl UpdateRecord {
    /// `UpdateRecord(options=..)`: started_at now, a new run_id, outcome "incremental", the rest empty.
    pub fn new(options: Map<String, Value>) -> UpdateRecord {
        UpdateRecord {
            started_at: crate::py::datetime::strftime(TIME_FORMAT),
            finished_at: None,
            outcome: OUTCOME_INCREMENTAL.to_string(),
            options,
            revision: Map::new(),
            diff: Map::new(),
            repair: Map::new(),
            reclustered: Vec::new(),
            reports: Map::new(),
            ownership: Vec::new(),
            active: Vec::new(),
            write_sets: IndexMap::new(),
            fallback: Map::new(),
            verdicts: Vec::new(),
            pages_written: Vec::new(),
            pages_removed: Vec::new(),
            write_set_violations: Vec::new(),
            stale_scan: Map::new(),
            calls: Vec::new(),
            detector_notes: Vec::new(),
            errors: Vec::new(),
            wall_seconds: None,
            usage_report: None,
            run_id: crate::py::random::uuid4(),
        }
    }

    /// calls.append(asdict(cost))
    pub fn add_call(&mut self, cost: CallCost) {
        self.calls.push(Value::Object(cost.to_dict()));
    }

    /// verdicts.append(asdict(v))
    pub fn add_verdict(&mut self, v: PageVerdict) {
        self.verdicts.push(Value::Object(v.to_dict()));
    }

    /// The numbers of every call's usage added up, keys in the order first met.
    fn usage_total(&self) -> Map<String, Value> {
        let mut totals: IndexMap<String, Sum> = IndexMap::new();
        for call in &self.calls {
            let Some(Value::Object(usage)) = call.get("usage") else {
                continue;
            };
            for (k, v) in usage {
                let current = totals.get(k).copied().unwrap_or(Sum::Int(0));
                if let Some(next) = current.add(v) {
                    totals.insert(k.clone(), next);
                }
            }
        }
        totals.into_iter().map(|(k, s)| (k, s.to_value())).collect()
    }

    /// The summary put into metadata.json.
    pub fn summary(&self) -> Map<String, Value> {
        let report = self.usage_report.as_ref().filter(|r| !r.is_empty());
        let n_adopted_by_agent = self
            .ownership
            .iter()
            .filter(|a| match a {
                Value::Object(m) => {
                    let rule = m
                        .get("rule")
                        .map_or(String::new(), crate::py::fmt::str_value);
                    rule.starts_with("4:")
                }
                _ => false,
            })
            .count();
        let (n_calls, usage_total) = match report {
            Some(r) => (
                r.get("n_calls").cloned().unwrap_or(Value::Null),
                r.get("totals").cloned().unwrap_or(Value::Null),
            ),
            None => (
                Value::from(self.calls.len()),
                Value::Object(self.usage_total()),
            ),
        };
        let mut s = Map::new();
        s.insert("run_id".to_string(), Value::from(self.run_id.clone()));
        s.insert(
            "started_at".to_string(),
            Value::from(self.started_at.clone()),
        );
        s.insert("outcome".to_string(), Value::from(self.outcome.clone()));
        s.insert("finished_at".to_string(), opt_str(&self.finished_at));
        s.insert(
            "rung".to_string(),
            self.options.get("rung").cloned().unwrap_or(Value::Null),
        );
        s.insert("revision".to_string(), Value::Object(self.revision.clone()));
        s.insert(
            "diff_counts".to_string(),
            self.diff
                .get("counts")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new())),
        );
        s.insert("n_active".to_string(), Value::from(self.active.len()));
        s.insert("n_adopted".to_string(), Value::from(self.ownership.len()));
        s.insert(
            "n_adopted_by_agent".to_string(),
            Value::from(n_adopted_by_agent),
        );
        s.insert("fallback".to_string(), Value::Object(self.fallback.clone()));
        s.insert("n_calls".to_string(), n_calls);
        s.insert("usage_total".to_string(), usage_total);
        s.insert(
            "usage".to_string(),
            self.usage_report
                .as_ref()
                .map_or(Value::Null, |u| Value::Object(u.clone())),
        );
        s.insert(
            "pages_written".to_string(),
            sorted_unique(&self.pages_written),
        );
        s.insert(
            "pages_removed".to_string(),
            sorted_unique(&self.pages_removed),
        );
        s.insert(
            "wall_seconds".to_string(),
            self.wall_seconds.map_or(Value::Null, Value::from),
        );
        s
    }

    /// asdict: the 24 fields, in order.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert(
            "started_at".to_string(),
            Value::from(self.started_at.clone()),
        );
        d.insert("finished_at".to_string(), opt_str(&self.finished_at));
        d.insert("outcome".to_string(), Value::from(self.outcome.clone()));
        d.insert("options".to_string(), Value::Object(self.options.clone()));
        d.insert("revision".to_string(), Value::Object(self.revision.clone()));
        d.insert("diff".to_string(), Value::Object(self.diff.clone()));
        d.insert("repair".to_string(), Value::Object(self.repair.clone()));
        d.insert(
            "reclustered".to_string(),
            Value::Array(self.reclustered.iter().map(|p| strings(p)).collect()),
        );
        d.insert("reports".to_string(), Value::Object(self.reports.clone()));
        d.insert(
            "ownership".to_string(),
            Value::Array(self.ownership.clone()),
        );
        d.insert("active".to_string(), Value::Array(self.active.clone()));
        d.insert(
            "write_sets".to_string(),
            Value::Object(
                self.write_sets
                    .iter()
                    .map(|(k, v)| (k.clone(), strings(v)))
                    .collect(),
            ),
        );
        d.insert("fallback".to_string(), Value::Object(self.fallback.clone()));
        d.insert("verdicts".to_string(), Value::Array(self.verdicts.clone()));
        d.insert("pages_written".to_string(), strings(&self.pages_written));
        d.insert("pages_removed".to_string(), strings(&self.pages_removed));
        d.insert(
            "write_set_violations".to_string(),
            Value::Array(self.write_set_violations.clone()),
        );
        d.insert(
            "stale_scan".to_string(),
            Value::Object(self.stale_scan.clone()),
        );
        d.insert("calls".to_string(), Value::Array(self.calls.clone()));
        d.insert("detector_notes".to_string(), strings(&self.detector_notes));
        d.insert("errors".to_string(), strings(&self.errors));
        d.insert(
            "wall_seconds".to_string(),
            self.wall_seconds.map_or(Value::Null, Value::from),
        );
        d.insert(
            "usage_report".to_string(),
            self.usage_report
                .as_ref()
                .map_or(Value::Null, |u| Value::Object(u.clone())),
        );
        d.insert("run_id".to_string(), Value::from(self.run_id.clone()));
        d
    }

    /// Writes `<docs_dir>/update_record.json` (indent 2, ensure_ascii off) and returns its path.
    pub fn save(&self, docs_dir: &str) -> Result<String, AnyError> {
        let path = crate::py::path::join(docs_dir, &[RECORD_FILENAME]);
        crate::py::json::dump_to_file(
            &crate::py::path::from_text(&path),
            &Value::Object(self.to_dict()),
            &DumpOptions::indent(2).unicode(),
        )?;
        Ok(path)
    }
}

/// Python's truth test of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// The TypeError of `meta["last_update"] = ..` on a truthy value that is no dict.
fn item_assignment_error(v: &Value) -> BuiltinError {
    let name = match v {
        Value::Array(_) => {
            return BuiltinError::TypeError(
                "list indices must be integers or slices, not str".to_string(),
            )
        }
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Null => "NoneType",
        Value::Object(_) => "dict",
    };
    BuiltinError::TypeError(format!("'{name}' object does not support item assignment"))
}

/// Puts `summary` under `last_update` of `<docs_dir>/metadata.json` and appends it to `update_history`.
/// `prior_history` restores the history when the caller rewrote metadata.json in between.
pub fn merge_into_metadata(
    docs_dir: &str,
    summary: &Map<String, Value>,
    prior_history: Option<&[Value]>,
) -> Result<(), AnyError> {
    let path = crate::py::path::join(docs_dir, &["metadata.json"]);
    let fs_path = crate::py::path::from_text(&path);
    let mut loaded = Value::Object(Map::new());
    if crate::py::env::absolute(&fs_path).exists() {
        match crate::py::json::load_file(&fs_path) {
            Ok(v) => {
                if truthy(&v) {
                    loaded = v;
                }
            }
            Err(e) => {
                if downcast::<OsError>(&e).is_none() && downcast::<JSONDecodeError>(&e).is_none() {
                    return Err(e);
                }
            }
        }
    }
    let mut meta = match loaded {
        Value::Object(m) => m,
        other => return Err(item_assignment_error(&other).into()),
    };
    meta.insert("last_update".to_string(), Value::Object(summary.clone()));
    let mut history = match meta.get("update_history") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    if history.is_empty() {
        if let Some(prior) = prior_history.filter(|p| !p.is_empty()) {
            history = prior.to_vec();
        }
    }
    history.push(Value::Object(summary.clone()));
    meta.insert("update_history".to_string(), Value::Array(history));
    crate::py::json::dump_to_file(
        &fs_path,
        &Value::Object(meta),
        &DumpOptions::indent(4).unicode(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py;
    use serde_json::json;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(py::fs::mkdtemp("update_record_test_").expect("mkdtemp"))
        }
        fn text(&self) -> String {
            py::path::to_text(&self.0)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = py::fs::rmtree(&self.0, true);
        }
    }

    fn map(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    #[test]
    fn test_summary_keys_and_usage_totals() {
        let mut rec = UpdateRecord::new(map(json!({"rung": "3"})));
        assert_eq!(rec.outcome, OUTCOME_INCREMENTAL);
        assert_eq!(rec.run_id.len(), 36);
        assert_ne!(rec.run_id, UpdateRecord::default().run_id);
        rec.add_call(CallCost::new(
            "leaf_agent",
            "a",
            1.5,
            Some(map(json!({"in": 10, "out": 2, "m": "x"}))),
            None,
        ));
        rec.add_call(CallCost::new(
            "rewrite",
            "b",
            0.5,
            None,
            Some("E: x".to_string()),
        ));
        rec.add_call(CallCost::new(
            "routing",
            "c",
            0.5,
            Some(map(json!({"out": 0.5, "in": 5, "flag": true}))),
            None,
        ));
        rec.add_call(CallCost::new("routing", "d", 0.5, Some(Map::new()), None));
        rec.ownership = vec![
            json!({"rule": "4:routing_agent"}),
            json!({"rule": "1:same_file"}),
            json!({"rule": null}),
        ];
        rec.pages_written = vec!["b".into(), "a".into(), "b".into()];
        rec.pages_removed = vec!["z".into(), "z".into()];
        rec.diff = map(json!({"counts": {"added": 1}}));
        let s = rec.summary();
        let keys: Vec<&str> = s.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "run_id",
                "started_at",
                "outcome",
                "finished_at",
                "rung",
                "revision",
                "diff_counts",
                "n_active",
                "n_adopted",
                "n_adopted_by_agent",
                "fallback",
                "n_calls",
                "usage_total",
                "usage",
                "pages_written",
                "pages_removed",
                "wall_seconds",
            ]
        );
        assert_eq!(s["rung"], json!("3"));
        assert_eq!(s["diff_counts"], json!({"added": 1}));
        assert_eq!(s["n_adopted"], json!(3));
        assert_eq!(s["n_adopted_by_agent"], json!(1));
        assert_eq!(s["n_calls"], json!(4));
        assert_eq!(s["usage_total"], json!({"in": 15, "out": 2.5, "flag": 1}));
        assert_eq!(
            py::json::dumps(&s["usage_total"], &DumpOptions::default()),
            "{\"in\": 15, \"out\": 2.5, \"flag\": 1}"
        );
        assert_eq!(s["usage"], Value::Null);
        assert_eq!(s["pages_written"], json!(["a", "b"]));
        assert_eq!(s["pages_removed"], json!(["z"]));
        assert_eq!(s["wall_seconds"], Value::Null);

        // An empty report is falsy: the calls count.
        rec.usage_report = Some(Map::new());
        assert_eq!(rec.summary()["n_calls"], json!(4));
        rec.usage_report = Some(map(json!({"n_calls": 7, "totals": {"cost_usd": 0.1}})));
        let s = rec.summary();
        assert_eq!(s["n_calls"], json!(7));
        assert_eq!(s["usage_total"], json!({"cost_usd": 0.1}));
        assert_eq!(
            s["usage"],
            json!({"n_calls": 7, "totals": {"cost_usd": 0.1}})
        );
        // A record without options has no rung and no counts.
        let empty = UpdateRecord::default().summary();
        assert_eq!(empty["rung"], Value::Null);
        assert_eq!(empty["diff_counts"], json!({}));
        assert_eq!(empty["usage_total"], json!({}));
    }

    #[test]
    fn test_save_writes_indent_2_unicode() {
        let dir = TempDir::new();
        let mut rec = UpdateRecord::new(map(json!({"rung": "3"})));
        rec.started_at = "2024-01-01T00:00:00+0000".to_string();
        rec.run_id = "id".to_string();
        rec.detector_notes.push("é☃".to_string());
        rec.reclustered.push(vec!["a".into(), "b".into()]);
        rec.write_sets.insert("leaf".into(), vec!["a".into()]);
        rec.wall_seconds = Some(1.0);
        rec.add_verdict(PageVerdict::new("p", "patch", "", "leaf", None));
        let path = rec.save(&dir.text()).unwrap();
        assert_eq!(path, py::path::join(&dir.text(), &[RECORD_FILENAME]));
        let text = std::fs::read_to_string(dir.file(RECORD_FILENAME)).unwrap();
        assert!(text.starts_with(
            "{\n  \"started_at\": \"2024-01-01T00:00:00+0000\",\n  \"finished_at\": null,\n"
        ));
        assert!(text.contains("\"detector_notes\": [\n    \"é☃\"\n  ],"));
        assert!(text.contains("\"reclustered\": [\n    [\n      \"a\",\n      \"b\"\n    ]\n  ],"));
        assert!(text.contains(
            "\"verdicts\": [\n    {\n      \"page\": \"p\",\n      \"verdict\": \"patch\",\n      \"reason\": \"\",\n      \"by_leaf\": \"leaf\",\n      \"changed_on_disk\": null\n    }\n  ],"
        ));
        assert!(text.contains("\"wall_seconds\": 1.0,"));
        assert!(text.ends_with("\"run_id\": \"id\"\n}"));
        let keys: Vec<String> = map(serde_json::from_str(&text).unwrap())
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys.len(), 24);
        assert_eq!(keys, rec.to_dict().keys().cloned().collect::<Vec<_>>());

        // A missing folder is an OSError of the open.
        let missing = py::path::join(&dir.text(), &["nope"]);
        let e = rec.save(&missing).unwrap_err();
        assert_eq!(e.class_name(), "FileNotFoundError");
    }

    #[test]
    fn test_merge_into_metadata_history_and_bad_files() {
        let dir = TempDir::new();
        let d = dir.text();
        let meta_path = dir.file("metadata.json");
        let s1 = map(json!({"run_id": "1", "outcome": "é"}));
        let s2 = map(json!({"run_id": "2"}));

        // No file: a new one with the summary and a history of one.
        merge_into_metadata(&d, &s1, None).unwrap();
        let text = std::fs::read_to_string(&meta_path).unwrap();
        assert_eq!(
            text,
            "{\n    \"last_update\": {\n        \"run_id\": \"1\",\n        \"outcome\": \"é\"\n    },\n    \
             \"update_history\": [\n        {\n            \"run_id\": \"1\",\n            \"outcome\": \"é\"\n        }\n    ]\n}"
        );

        // An existing history grows; prior_history is not used then.
        let prior = vec![json!({"run_id": "0"})];
        merge_into_metadata(&d, &s2, Some(&prior)).unwrap();
        let meta: Value =
            serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
        assert_eq!(meta["last_update"], json!({"run_id": "2"}));
        assert_eq!(
            meta["update_history"],
            json!([{"run_id": "1", "outcome": "é"}, {"run_id": "2"}])
        );

        // Existing keys keep their place; a history that is no list starts again from prior_history.
        std::fs::write(
            &meta_path,
            r#"{"a": 1, "last_update": 0, "update_history": "x", "b": 2}"#,
        )
        .unwrap();
        merge_into_metadata(&d, &s2, Some(&prior)).unwrap();
        let meta =
            map(serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap());
        let keys: Vec<&str> = meta.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["a", "last_update", "update_history", "b"]);
        assert_eq!(
            meta["update_history"],
            json!([{"run_id": "0"}, {"run_id": "2"}])
        );

        // Bad JSON and falsy values count as {}.
        for bad in ["{not json", "null", "[]", "0", "\"\"", "false"] {
            std::fs::write(&meta_path, bad).unwrap();
            merge_into_metadata(&d, &s1, None).unwrap();
            let meta: Value =
                serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
            assert_eq!(
                meta,
                json!({"last_update": s1, "update_history": [s1]}),
                "{bad}"
            );
        }

        // A truthy value that is no object fails as Python does.
        for (bad, text) in [
            ("[1]", "list indices must be integers or slices, not str"),
            ("\"s\"", "'str' object does not support item assignment"),
            ("3", "'int' object does not support item assignment"),
            ("1.5", "'float' object does not support item assignment"),
            ("true", "'bool' object does not support item assignment"),
        ] {
            std::fs::write(&meta_path, bad).unwrap();
            let e = merge_into_metadata(&d, &s1, None).unwrap_err();
            assert_eq!(e.class_name(), "TypeError", "{bad}");
            assert_eq!(e.to_string(), text);
        }

        // A file that is not UTF-8 is not caught.
        std::fs::write(&meta_path, b"{\"a\": \"\xff\"}").unwrap();
        let e = merge_into_metadata(&d, &s1, None).unwrap_err();
        assert_eq!(e.class_name(), "UnicodeDecodeError");

        // A folder named metadata.json: the read's OSError counts as {}, the write's goes out.
        std::fs::remove_file(&meta_path).unwrap();
        std::fs::create_dir(&meta_path).unwrap();
        let e = merge_into_metadata(&d, &s1, None).unwrap_err();
        assert_eq!(e.class_name(), "IsADirectoryError");
    }
}
