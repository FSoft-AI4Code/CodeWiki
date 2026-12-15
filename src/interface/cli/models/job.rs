//! The job record of one documentation run (source `codewiki/cli/models/job.py`).
use serde_json::{Map, Number, Value};

use crate::py::exceptions::BuiltinError;

/// `datetime.now().isoformat()`
fn now_iso() -> String {
    crate::py::datetime::DateTime::now().isoformat()
}

/// `type(v).__name__` of a value read from JSON.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python's truth test of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The TypeError of a value of another JSON type than its field (a stated difference: Python keeps it).
fn wrong_type(key: &str, kind: &str) -> BuiltinError {
    BuiltinError::TypeError(format!("{key} must be {kind}"))
}

fn as_str(key: &str, v: &Value) -> Result<String, BuiltinError> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| wrong_type(key, "str"))
}

fn as_opt_str(key: &str, v: &Value) -> Result<Option<String>, BuiltinError> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(wrong_type(key, "str or None")),
    }
}

fn as_int(key: &str, v: &Value) -> Result<i64, BuiltinError> {
    match v {
        Value::Number(n) => n.as_i64().ok_or_else(|| wrong_type(key, "int")),
        _ => Err(wrong_type(key, "int")),
    }
}

fn as_bool(key: &str, v: &Value) -> Result<bool, BuiltinError> {
    v.as_bool().ok_or_else(|| wrong_type(key, "bool"))
}

fn as_str_list(key: &str, v: &Value) -> Result<Vec<String>, BuiltinError> {
    let items = v
        .as_array()
        .ok_or_else(|| wrong_type(key, "a list of str"))?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| wrong_type(key, "a list of str"))
        })
        .collect()
}

fn as_map(key: &str, v: &Value) -> Result<Map<String, Value>, BuiltinError> {
    v.as_object()
        .cloned()
        .ok_or_else(|| wrong_type(key, "dict"))
}

/// `Class(**value)`: the mapping, or Python's TypeError for a value that is no mapping.
fn kwargs<'a>(class: &str, value: &'a Value) -> Result<&'a Map<String, Value>, BuiltinError> {
    value.as_object().ok_or_else(|| {
        BuiltinError::TypeError(format!(
            "codewiki.cli.models.job.{class}() argument after ** must be a mapping, not {}",
            type_name(value)
        ))
    })
}

fn unexpected(class: &str, key: &str) -> BuiltinError {
    BuiltinError::TypeError(format!(
        "{class}.__init__() got an unexpected keyword argument {}",
        crate::py::fmt::repr_str(key)
    ))
}

/// CPython's `missing N required positional argument(s): 'a', 'b', and 'c'`.
fn missing_arguments(class: &str, names: &[&str]) -> BuiltinError {
    let quoted: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
    let list = match quoted.len() {
        1 => quoted[0].clone(),
        2 => format!("{} and {}", quoted[0], quoted[1]),
        n => format!("{}, and {}", quoted[..n - 1].join(", "), quoted[n - 1]),
    };
    let plural = if names.len() == 1 {
        "argument"
    } else {
        "arguments"
    };
    BuiltinError::TypeError(format!(
        "{class}.__init__() missing {} required positional {plural}: {list}",
        names.len()
    ))
}

/// `JobStatus(str, Enum)`. `value()` is the Python value: "pending", "running", "completed", "failed".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

impl JobStatus {
    pub fn value(&self) -> &'static str {
        match self {
            JobStatus::Pending => "pending",
            JobStatus::Running => "running",
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
        }
    }

    /// `JobStatus(value)`: Err is ValueError `'<value>' is not a valid JobStatus`.
    pub fn from_value(value: &Value) -> Result<JobStatus, BuiltinError> {
        let found = match value.as_str() {
            Some("pending") => Some(JobStatus::Pending),
            Some("running") => Some(JobStatus::Running),
            Some("completed") => Some(JobStatus::Completed),
            Some("failed") => Some(JobStatus::Failed),
            _ => None,
        };
        found.ok_or_else(|| {
            BuiltinError::ValueError(format!(
                "{} is not a valid JobStatus",
                crate::py::fmt::repr_value(value)
            ))
        })
    }
}

/// `GenerationOptions`. Default: false, false, false, None.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GenerationOptions {
    pub create_branch: bool,
    pub github_pages: bool,
    pub no_cache: bool,
    pub custom_output: Option<String>,
}

/// `JobStatistics`. Default: zeros, empty maps, None.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JobStatistics {
    pub total_files_analyzed: i64,
    pub leaf_nodes: i64,
    pub max_depth: i64,
    pub total_tokens_used: i64,
    /// `summary["totals"]` of the usage ledger.
    pub usage_totals: Map<String, Value>,
    /// `totals.get("cost_usd")`, None when the totals have no cost.
    pub total_cost_usd: Option<Number>,
    pub unpriced_models: Vec<String>,
    /// The ledger's `summary()`.
    pub usage_report: Map<String, Value>,
}

/// `LLMConfig`.
#[derive(Debug, Clone, PartialEq)]
pub struct LLMConfig {
    pub main_model: String,
    pub cluster_model: String,
    pub base_url: String,
}

impl GenerationOptions {
    /// `asdict(self)`
    fn asdict(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("create_branch".into(), Value::Bool(self.create_branch));
        m.insert("github_pages".into(), Value::Bool(self.github_pages));
        m.insert("no_cache".into(), Value::Bool(self.no_cache));
        m.insert(
            "custom_output".into(),
            self.custom_output
                .clone()
                .map_or(Value::Null, Value::String),
        );
        m
    }

    /// `GenerationOptions(**value)`
    fn from_kwargs(value: &Value) -> Result<GenerationOptions, BuiltinError> {
        let data = kwargs("GenerationOptions", value)?;
        let mut opts = GenerationOptions::default();
        for (key, v) in data {
            match key.as_str() {
                "create_branch" => opts.create_branch = as_bool(key, v)?,
                "github_pages" => opts.github_pages = as_bool(key, v)?,
                "no_cache" => opts.no_cache = as_bool(key, v)?,
                "custom_output" => opts.custom_output = as_opt_str(key, v)?,
                _ => return Err(unexpected("GenerationOptions", key)),
            }
        }
        Ok(opts)
    }
}

impl JobStatistics {
    /// `asdict(self)`
    fn asdict(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(
            "total_files_analyzed".into(),
            Value::from(self.total_files_analyzed),
        );
        m.insert("leaf_nodes".into(), Value::from(self.leaf_nodes));
        m.insert("max_depth".into(), Value::from(self.max_depth));
        m.insert(
            "total_tokens_used".into(),
            Value::from(self.total_tokens_used),
        );
        m.insert(
            "usage_totals".into(),
            Value::Object(self.usage_totals.clone()),
        );
        m.insert(
            "total_cost_usd".into(),
            self.total_cost_usd
                .clone()
                .map_or(Value::Null, Value::Number),
        );
        m.insert(
            "unpriced_models".into(),
            Value::Array(
                self.unpriced_models
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        m.insert(
            "usage_report".into(),
            Value::Object(self.usage_report.clone()),
        );
        m
    }

    /// `JobStatistics(**value)`
    fn from_kwargs(value: &Value) -> Result<JobStatistics, BuiltinError> {
        let data = kwargs("JobStatistics", value)?;
        let mut stats = JobStatistics::default();
        for (key, v) in data {
            match key.as_str() {
                "total_files_analyzed" => stats.total_files_analyzed = as_int(key, v)?,
                "leaf_nodes" => stats.leaf_nodes = as_int(key, v)?,
                "max_depth" => stats.max_depth = as_int(key, v)?,
                "total_tokens_used" => stats.total_tokens_used = as_int(key, v)?,
                "usage_totals" => stats.usage_totals = as_map(key, v)?,
                "total_cost_usd" => {
                    stats.total_cost_usd = match v {
                        Value::Null => None,
                        Value::Number(n) => Some(n.clone()),
                        _ => return Err(wrong_type(key, "a number or None")),
                    }
                }
                "unpriced_models" => stats.unpriced_models = as_str_list(key, v)?,
                "usage_report" => stats.usage_report = as_map(key, v)?,
                _ => return Err(unexpected("JobStatistics", key)),
            }
        }
        Ok(stats)
    }
}

impl LLMConfig {
    /// `asdict(self)`
    fn asdict(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("main_model".into(), Value::String(self.main_model.clone()));
        m.insert(
            "cluster_model".into(),
            Value::String(self.cluster_model.clone()),
        );
        m.insert("base_url".into(), Value::String(self.base_url.clone()));
        m
    }

    /// `LLMConfig(**value)`: the three keys are required.
    fn from_kwargs(value: &Value) -> Result<LLMConfig, BuiltinError> {
        let data = kwargs("LLMConfig", value)?;
        let mut fields: [Option<String>; 3] = [None, None, None];
        const NAMES: [&str; 3] = ["main_model", "cluster_model", "base_url"];
        for (key, v) in data {
            match NAMES.iter().position(|n| *n == key.as_str()) {
                Some(i) => fields[i] = Some(as_str(key, v)?),
                None => return Err(unexpected("LLMConfig", key)),
            }
        }
        let missing: Vec<&str> = NAMES
            .iter()
            .zip(fields.iter())
            .filter(|(_, f)| f.is_none())
            .map(|(n, _)| *n)
            .collect();
        if !missing.is_empty() {
            return Err(missing_arguments("LLMConfig", &missing));
        }
        let [main_model, cluster_model, base_url] = fields;
        Ok(LLMConfig {
            main_model: main_model.unwrap_or_default(),
            cluster_model: cluster_model.unwrap_or_default(),
            base_url: base_url.unwrap_or_default(),
        })
    }
}

/// `DocumentationJob`: fields named and ordered as in the source.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentationJob {
    pub job_id: String,
    pub repository_path: String,
    pub repository_name: String,
    pub output_directory: String,
    pub commit_hash: String,
    pub branch_name: Option<String>,
    pub timestamp_start: String,
    pub timestamp_end: Option<String>,
    pub status: JobStatus,
    pub error_message: Option<String>,
    pub files_generated: Vec<String>,
    pub module_count: i64,
    pub generation_options: GenerationOptions,
    pub llm_config: Option<LLMConfig>,
    pub statistics: JobStatistics,
}

impl Default for DocumentationJob {
    fn default() -> DocumentationJob {
        DocumentationJob::new()
    }
}

impl DocumentationJob {
    /// `DocumentationJob()`: a new id, the time now, everything else empty.
    pub fn new() -> DocumentationJob {
        DocumentationJob {
            job_id: crate::py::random::uuid4(),
            repository_path: String::new(),
            repository_name: String::new(),
            output_directory: String::new(),
            commit_hash: String::new(),
            branch_name: None,
            timestamp_start: now_iso(),
            timestamp_end: None,
            status: JobStatus::Pending,
            error_message: None,
            files_generated: Vec::new(),
            module_count: 0,
            generation_options: GenerationOptions::default(),
            llm_config: None,
            statistics: JobStatistics::default(),
        }
    }

    /// `start()`: status Running, `timestamp_start` = now.
    pub fn start(&mut self) {
        self.status = JobStatus::Running;
        self.timestamp_start = now_iso();
    }

    /// `complete()`: status Completed, `timestamp_end` = now.
    pub fn complete(&mut self) {
        self.status = JobStatus::Completed;
        self.timestamp_end = Some(now_iso());
    }

    /// `fail(error_message)`: status Failed, the message, `timestamp_end` = now.
    pub fn fail(&mut self, error_message: &str) {
        self.status = JobStatus::Failed;
        self.error_message = Some(error_message.to_string());
        self.timestamp_end = Some(now_iso());
    }

    /// `to_dict()`: the 15 keys in the order of the source.
    pub fn to_dict(&self) -> Map<String, Value> {
        let opt = |v: &Option<String>| v.clone().map_or(Value::Null, Value::String);
        let mut m = Map::new();
        m.insert("job_id".into(), Value::String(self.job_id.clone()));
        m.insert(
            "repository_path".into(),
            Value::String(self.repository_path.clone()),
        );
        m.insert(
            "repository_name".into(),
            Value::String(self.repository_name.clone()),
        );
        m.insert(
            "output_directory".into(),
            Value::String(self.output_directory.clone()),
        );
        m.insert(
            "commit_hash".into(),
            Value::String(self.commit_hash.clone()),
        );
        m.insert("branch_name".into(), opt(&self.branch_name));
        m.insert(
            "timestamp_start".into(),
            Value::String(self.timestamp_start.clone()),
        );
        m.insert("timestamp_end".into(), opt(&self.timestamp_end));
        m.insert(
            "status".into(),
            Value::String(self.status.value().to_string()),
        );
        m.insert("error_message".into(), opt(&self.error_message));
        m.insert(
            "files_generated".into(),
            Value::Array(
                self.files_generated
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        m.insert("module_count".into(), Value::from(self.module_count));
        m.insert(
            "generation_options".into(),
            Value::Object(self.generation_options.asdict()),
        );
        m.insert(
            "llm_config".into(),
            self.llm_config
                .as_ref()
                .map_or(Value::Null, |c| Value::Object(c.asdict())),
        );
        m.insert("statistics".into(), Value::Object(self.statistics.asdict()));
        m
    }

    /// `to_json()`: `json.dumps(self.to_dict(), indent=2)`.
    pub fn to_json(&self) -> String {
        crate::py::json::dumps(
            &Value::Object(self.to_dict()),
            &crate::py::json::DumpOptions::indent(2),
        )
    }

    /// `from_dict(data)`: each field from its key, the default for a missing key.
    pub fn from_dict(data: &Map<String, Value>) -> Result<DocumentationJob, BuiltinError> {
        let text = |key: &str, default: &dyn Fn() -> String| -> Result<String, BuiltinError> {
            data.get(key)
                .map_or_else(|| Ok(default()), |v| as_str(key, v))
        };
        let optional = |key: &str| -> Result<Option<String>, BuiltinError> {
            data.get(key).map_or(Ok(None), |v| as_opt_str(key, v))
        };
        let pending = Value::String("pending".to_string());
        let mut job = DocumentationJob {
            job_id: text("job_id", &crate::py::random::uuid4)?,
            repository_path: text("repository_path", &String::new)?,
            repository_name: text("repository_name", &String::new)?,
            output_directory: text("output_directory", &String::new)?,
            commit_hash: text("commit_hash", &String::new)?,
            branch_name: optional("branch_name")?,
            timestamp_start: text("timestamp_start", &now_iso)?,
            timestamp_end: optional("timestamp_end")?,
            status: JobStatus::from_value(data.get("status").unwrap_or(&pending))?,
            error_message: optional("error_message")?,
            files_generated: data
                .get("files_generated")
                .map_or(Ok(Vec::new()), |v| as_str_list("files_generated", v))?,
            module_count: data
                .get("module_count")
                .map_or(Ok(0), |v| as_int("module_count", v))?,
            generation_options: GenerationOptions::default(),
            llm_config: None,
            statistics: JobStatistics::default(),
        };

        if let Some(opts) = data.get("generation_options") {
            job.generation_options = GenerationOptions::from_kwargs(opts)?;
        }
        if let Some(cfg) = data.get("llm_config").filter(|v| truthy(v)) {
            job.llm_config = Some(LLMConfig::from_kwargs(cfg)?);
        }
        if let Some(stats) = data.get("statistics") {
            job.statistics = JobStatistics::from_kwargs(stats)?;
        }
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn test_new_job_to_json_has_the_source_keys_and_defaults() {
        let job = DocumentationJob::new();
        let d = job.to_dict();
        let keys: Vec<&str> = d.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "job_id",
                "repository_path",
                "repository_name",
                "output_directory",
                "commit_hash",
                "branch_name",
                "timestamp_start",
                "timestamp_end",
                "status",
                "error_message",
                "files_generated",
                "module_count",
                "generation_options",
                "llm_config",
                "statistics",
            ]
        );
        assert_eq!(job.job_id.len(), 36);
        assert_eq!(d["status"], json!("pending"));
        assert_eq!(d["llm_config"], Value::Null);
        assert_eq!(
            d["generation_options"],
            json!({"create_branch": false, "github_pages": false, "no_cache": false, "custom_output": null})
        );
        let stats = d["statistics"].as_object().unwrap();
        let stat_keys: Vec<&str> = stats.keys().map(String::as_str).collect();
        assert_eq!(
            stat_keys,
            [
                "total_files_analyzed",
                "leaf_nodes",
                "max_depth",
                "total_tokens_used",
                "usage_totals",
                "total_cost_usd",
                "unpriced_models",
                "usage_report",
            ]
        );
        assert_eq!(stats["total_cost_usd"], Value::Null);

        let text = job.to_json();
        let expected_head = format!(
            "{{\n  \"job_id\": \"{}\",\n  \"repository_path\": \"\",\n",
            job.job_id
        );
        assert!(text.starts_with(&expected_head), "{text}");
        assert!(text.contains("\n  \"status\": \"pending\",\n"));
        assert!(text.contains("\n    \"total_cost_usd\": null,\n"));
        assert!(text.ends_with("\"usage_report\": {}\n  }\n}"));

        let mut priced = DocumentationJob::new();
        priced.statistics.total_cost_usd = serde_json::Number::from_f64(0.0);
        priced.llm_config = Some(LLMConfig {
            main_model: "m".into(),
            cluster_model: "c".into(),
            base_url: "u".into(),
        });
        let text = priced.to_json();
        assert!(text.contains("\"total_cost_usd\": 0.0,"), "{text}");
        assert!(text.contains("\"llm_config\": {\n    \"main_model\": \"m\",\n    \"cluster_model\": \"c\",\n    \"base_url\": \"u\"\n  },"));
    }

    #[test]
    fn test_start_complete_fail_set_status_and_times() {
        let mut job = DocumentationJob::new();
        assert_eq!(job.status, JobStatus::Pending);
        assert!(job.timestamp_end.is_none());
        job.start();
        assert_eq!(job.status, JobStatus::Running);
        assert!(crate::py::datetime::DateTime::fromisoformat(&job.timestamp_start).is_ok());
        job.complete();
        assert_eq!(job.status, JobStatus::Completed);
        assert!(job.timestamp_end.is_some());
        assert!(job.error_message.is_none());

        let mut failed = DocumentationJob::new();
        failed.start();
        failed.fail("boom");
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.error_message.as_deref(), Some("boom"));
        let end = failed.timestamp_end.clone().unwrap();
        assert!(crate::py::datetime::DateTime::fromisoformat(&end).is_ok());
        assert_eq!(failed.to_dict()["status"], json!("failed"));
        assert_eq!(JobStatus::Running.value(), "running");
        assert_eq!(JobStatus::Completed.value(), "completed");
    }

    #[test]
    fn test_from_dict_status_errors_and_nested_objects() {
        let err = DocumentationJob::from_dict(&map(json!({"status": "bogus"}))).unwrap_err();
        assert_eq!(err.to_string(), "'bogus' is not a valid JobStatus");
        assert_eq!(
            JobStatus::from_value(&json!(5)).unwrap_err().to_string(),
            "5 is not a valid JobStatus"
        );

        let err =
            DocumentationJob::from_dict(&map(json!({"generation_options": null}))).unwrap_err();
        assert_eq!(
            err.to_string(),
            "codewiki.cli.models.job.GenerationOptions() argument after ** must be a mapping, not NoneType"
        );
        let err = DocumentationJob::from_dict(&map(json!({"statistics": [1]}))).unwrap_err();
        assert_eq!(
            err.to_string(),
            "codewiki.cli.models.job.JobStatistics() argument after ** must be a mapping, not list"
        );
        let err =
            DocumentationJob::from_dict(&map(json!({"generation_options": {"x": 1}}))).unwrap_err();
        assert_eq!(
            err.to_string(),
            "GenerationOptions.__init__() got an unexpected keyword argument 'x'"
        );
        let err = DocumentationJob::from_dict(&map(json!({"llm_config": {"main_model": "m"}})))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "LLMConfig.__init__() missing 2 required positional arguments: 'cluster_model' and 'base_url'"
        );
        let err = DocumentationJob::from_dict(&map(
            json!({"llm_config": {"main_model": "m", "cluster_model": "c"}}),
        ))
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "LLMConfig.__init__() missing 1 required positional argument: 'base_url'"
        );
        let err = DocumentationJob::from_dict(&map(json!({"llm_config": {"a": 1}}))).unwrap_err();
        assert_eq!(
            err.to_string(),
            "LLMConfig.__init__() got an unexpected keyword argument 'a'"
        );

        // A falsy llm_config is skipped; null optional fields are None.
        let job = DocumentationJob::from_dict(&map(json!({
            "job_id": "abc",
            "status": "completed",
            "branch_name": null,
            "llm_config": {},
            "files_generated": ["a.md"],
            "module_count": 3,
            "generation_options": {"github_pages": true, "custom_output": "out"},
            "statistics": {"total_tokens_used": 120, "total_cost_usd": 0.001, "unpriced_models": ["x"]},
        })))
        .unwrap();
        assert_eq!(job.job_id, "abc");
        assert_eq!(job.status, JobStatus::Completed);
        assert!(job.branch_name.is_none());
        assert!(job.llm_config.is_none());
        assert_eq!(job.files_generated, vec!["a.md".to_string()]);
        assert_eq!(job.module_count, 3);
        assert!(job.generation_options.github_pages);
        assert_eq!(job.generation_options.custom_output.as_deref(), Some("out"));
        assert_eq!(job.statistics.total_tokens_used, 120);
        assert_eq!(
            job.statistics.total_cost_usd,
            serde_json::Number::from_f64(0.001)
        );
        assert_eq!(job.statistics.unpriced_models, vec!["x".to_string()]);

        // Missing keys take the defaults.
        let job = DocumentationJob::from_dict(&Map::new()).unwrap();
        assert_eq!(job.status, JobStatus::Pending);
        assert_eq!(job.job_id.len(), 36);
        let cfg = DocumentationJob::from_dict(&map(json!({
            "llm_config": {"main_model": "m", "cluster_model": "c", "base_url": "u"}
        })))
        .unwrap()
        .llm_config
        .unwrap();
        assert_eq!(cfg.base_url, "u");
        let err = DocumentationJob::from_dict(&map(json!({"module_count": null}))).unwrap_err();
        assert_eq!(err.to_string(), "module_count must be int");
    }
}
