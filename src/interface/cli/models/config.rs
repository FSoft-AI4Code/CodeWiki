//! `codewiki/cli/models/config.py`: the saved settings of the CLI (`Configuration`) and the user's
//! instructions for the documentation agent (`AgentInstructions`).
use serde_json::{Map, Value};

use crate::docgen::config::{
    validate_min_module_tokens, Config, FromCliOptions, DEFAULT_MAX_TOKEN_PER_LEAF_MODULE,
    DEFAULT_MIN_TOKEN_PER_MODULE,
};
use crate::docgen::language::format_language_directive;
use crate::interface::cli::utils::errors::CodeWikiError;
use crate::interface::cli::utils::validation::{validate_model_name, validate_url};
use crate::llm::backend::{is_caw_provider, needs_base_url};
use crate::llm::pricing::validate_pricing;
use crate::py::exceptions::AnyError;

/// `type(value).__name__` of a JSON value as Python's json module loads it.
pub(crate) fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_i64() || n.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// The error of a JSON value that does not fit its field (contract, "from_dict").
fn invalid_value(key: &str, kind: &str, value: &Value) -> CodeWikiError {
    CodeWikiError::Configuration(format!(
        "Invalid configuration value for '{key}': expected {kind}, got {}",
        py_type_name(value)
    ))
}

/// Python's truth test of an optional text: None and "" are false.
fn truthy_str(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|s| !s.is_empty())
}

/// Python's truth test of an optional list: None and [] are false.
fn truthy_list(value: &Option<Vec<String>>) -> bool {
    value.as_ref().is_some_and(|v| !v.is_empty())
}

/// `a or b` of two optional texts.
fn or_str(a: &Option<String>, b: &Option<String>) -> Option<String> {
    if truthy_str(a) {
        a.clone()
    } else {
        b.clone()
    }
}

/// `a or b` of two optional lists.
fn or_list(a: &Option<Vec<String>>, b: &Option<Vec<String>>) -> Option<Vec<String>> {
    if truthy_list(a) {
        a.clone()
    } else {
        b.clone()
    }
}

fn list_value(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| Value::String(s.clone())).collect())
}

/// `data.get(key)` of an `AgentInstructions` text field: a missing key and `null` are None.
fn opt_str_field(data: &Map<String, Value>, key: &str) -> Result<Option<String>, CodeWikiError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(invalid_value(
            &format!("agent_instructions.{key}"),
            "str",
            other,
        )),
    }
}

/// `data.get(key)` of an `AgentInstructions` list field: an array whose items are all strings.
fn opt_list_field(
    data: &Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, CodeWikiError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value @ Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => Ok(s.clone()),
                _ => Err(invalid_value(
                    &format!("agent_instructions.{key}"),
                    "list of str",
                    value,
                )),
            })
            .collect::<Result<Vec<String>, CodeWikiError>>()
            .map(Some),
        Some(other) => Err(invalid_value(
            &format!("agent_instructions.{key}"),
            "list of str",
            other,
        )),
    }
}

/// `data.get(key, default)` of a `Configuration` text field.
fn str_field(data: &Map<String, Value>, key: &str, default: &str) -> Result<String, CodeWikiError> {
    match data.get(key) {
        None => Ok(default.to_string()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(other) => Err(invalid_value(key, "str", other)),
    }
}

/// `data.get(key, default)` of a `Configuration` integer field (a JSON integer that fits `i64`).
fn int_field(data: &Map<String, Value>, key: &str, default: i64) -> Result<i64, CodeWikiError> {
    match data.get(key) {
        None => Ok(default),
        Some(value @ Value::Number(n)) => {
            n.as_i64().ok_or_else(|| invalid_value(key, "int", value))
        }
        Some(other) => Err(invalid_value(key, "int", other)),
    }
}

/// `data.get(key, default)` of a `Configuration` flag (`true` / `false` only).
fn bool_field(data: &Map<String, Value>, key: &str, default: bool) -> Result<bool, CodeWikiError> {
    match data.get(key) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(invalid_value(key, "bool", other)),
    }
}

/// `AgentInstructions` (a dataclass): what the user asks of the documentation agent.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AgentInstructions {
    pub include_patterns: Option<Vec<String>>,
    pub exclude_patterns: Option<Vec<String>>,
    pub focus_modules: Option<Vec<String>>,
    pub doc_type: Option<String>,
    pub custom_instructions: Option<String>,
    pub artifact_exclude: Option<Vec<String>>,
    pub language: Option<String>,
}

impl AgentInstructions {
    /// `to_dict()`: only the truthy fields, in the source's key order.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut result = Map::new();
        let lists = [
            ("include_patterns", &self.include_patterns),
            ("exclude_patterns", &self.exclude_patterns),
            ("artifact_exclude", &self.artifact_exclude),
            ("focus_modules", &self.focus_modules),
        ];
        for (key, value) in lists {
            if let Some(items) = value.as_ref().filter(|v| !v.is_empty()) {
                result.insert(key.to_string(), list_value(items));
            }
        }
        let texts = [
            ("doc_type", &self.doc_type),
            ("custom_instructions", &self.custom_instructions),
            ("language", &self.language),
        ];
        for (key, value) in texts {
            if let Some(text) = value.as_deref().filter(|s| !s.is_empty()) {
                result.insert(key.to_string(), Value::String(text.to_string()));
            }
        }
        result
    }

    /// `from_dict(data)`: each field from its key; a missing key and `null` give None.
    pub fn from_dict(data: &Map<String, Value>) -> Result<AgentInstructions, CodeWikiError> {
        Ok(AgentInstructions {
            include_patterns: opt_list_field(data, "include_patterns")?,
            exclude_patterns: opt_list_field(data, "exclude_patterns")?,
            focus_modules: opt_list_field(data, "focus_modules")?,
            doc_type: opt_str_field(data, "doc_type")?,
            custom_instructions: opt_str_field(data, "custom_instructions")?,
            artifact_exclude: opt_list_field(data, "artifact_exclude")?,
            language: opt_str_field(data, "language")?,
        })
    }

    /// `is_empty()`: no field is truthy.
    pub fn is_empty(&self) -> bool {
        !(truthy_list(&self.include_patterns)
            || truthy_list(&self.exclude_patterns)
            || truthy_list(&self.artifact_exclude)
            || truthy_list(&self.focus_modules)
            || truthy_str(&self.doc_type)
            || truthy_str(&self.custom_instructions)
            || truthy_str(&self.language))
    }

    /// `merged_with(fallback)`: field by field `self.x or fallback.x`.
    pub fn merged_with(&self, fallback: Option<&AgentInstructions>) -> AgentInstructions {
        let Some(fallback) = fallback else {
            return self.clone();
        };
        AgentInstructions {
            include_patterns: or_list(&self.include_patterns, &fallback.include_patterns),
            exclude_patterns: or_list(&self.exclude_patterns, &fallback.exclude_patterns),
            focus_modules: or_list(&self.focus_modules, &fallback.focus_modules),
            doc_type: or_str(&self.doc_type, &fallback.doc_type),
            custom_instructions: or_str(&self.custom_instructions, &fallback.custom_instructions),
            artifact_exclude: or_list(&self.artifact_exclude, &fallback.artifact_exclude),
            language: or_str(&self.language, &fallback.language),
        }
    }

    /// `get_prompt_addition()`: the lines for the system prompt, joined with `\n`.
    pub fn get_prompt_addition(&self) -> String {
        let mut additions: Vec<String> = Vec::new();

        let directive = format_language_directive(self.language.as_deref());
        if !directive.is_empty() {
            additions.push(directive);
        }

        if let Some(doc_type) = self.doc_type.as_deref().filter(|s| !s.is_empty()) {
            let line = match doc_type.to_lowercase().as_str() {
                "api" => "Focus on API documentation: endpoints, parameters, return types, and usage examples."
                    .to_string(),
                "architecture" => "Focus on architecture documentation: system design, component relationships, and data flow."
                    .to_string(),
                "user-guide" => "Focus on user guide documentation: how to use features, step-by-step tutorials."
                    .to_string(),
                "developer" => "Focus on developer documentation: code structure, contribution guidelines, and implementation details."
                    .to_string(),
                _ => format!("Focus on generating {doc_type} documentation."),
            };
            additions.push(line);
        }

        if let Some(modules) = self.focus_modules.as_ref().filter(|v| !v.is_empty()) {
            additions.push(format!(
                "Pay special attention to and provide more detailed documentation for these modules: {}",
                modules.join(", ")
            ));
        }

        if let Some(custom) = self
            .custom_instructions
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            additions.push(format!("Additional instructions: {custom}"));
        }

        additions.join("\n")
    }
}

/// `Configuration` (a dataclass): the settings kept in ~/.codewiki/config.json.
#[derive(Debug, Clone, PartialEq)]
pub struct Configuration {
    pub base_url: String,
    pub main_model: String,
    pub cluster_model: String,
    pub fallback_model: String,
    pub default_output: String,
    pub provider: String,
    pub aws_region: String,
    pub api_version: String,
    pub azure_deployment: String,
    pub google_project: String,
    pub google_location: String,
    pub max_tokens: i64,
    pub min_token_per_module: i64,
    pub max_token_per_module: i64,
    pub max_token_per_leaf_module: i64,
    pub max_depth: i64,
    pub request_limit: i64,
    pub agent_retries: i64,
    pub use_gitignore: bool,
    pub prompt_caching: bool,
    pub pricing: Map<String, Value>,
    pub agent_instructions: AgentInstructions,
}

impl Configuration {
    /// `Configuration(base_url=.., main_model=.., cluster_model=..)`: the other fields get their defaults.
    pub fn new(base_url: &str, main_model: &str, cluster_model: &str) -> Configuration {
        Configuration {
            base_url: base_url.to_string(),
            main_model: main_model.to_string(),
            cluster_model: cluster_model.to_string(),
            fallback_model: "glm-4p5".to_string(),
            default_output: "docs".to_string(),
            provider: "openai-compatible".to_string(),
            aws_region: "us-east-1".to_string(),
            api_version: "2024-12-01-preview".to_string(),
            azure_deployment: String::new(),
            google_project: String::new(),
            google_location: String::new(),
            max_tokens: 32768,
            min_token_per_module: DEFAULT_MIN_TOKEN_PER_MODULE,
            max_token_per_module: 36369,
            max_token_per_leaf_module: DEFAULT_MAX_TOKEN_PER_LEAF_MODULE,
            max_depth: 2,
            request_limit: 100,
            agent_retries: 3,
            use_gitignore: true,
            prompt_caching: true,
            pricing: Map::new(),
            agent_instructions: AgentInstructions::default(),
        }
    }

    /// `__post_init__`: the pricing table and the module size are checked; a ValueError becomes a
    /// ConfigurationError with its text.
    pub fn post_init(&self) -> Result<(), CodeWikiError> {
        validate_pricing(&Value::Object(self.pricing.clone()))
            .map_err(|exc| CodeWikiError::Configuration(exc.to_string()))?;
        validate_min_module_tokens(self.min_token_per_module)
            .map_err(|exc| CodeWikiError::Configuration(exc.to_string()))
    }

    /// `validate()`: the module size (its ValueError as it is), then the URL and the model names.
    pub fn validate(&self) -> Result<(), AnyError> {
        validate_min_module_tokens(self.min_token_per_module)?;

        if is_caw_provider(&self.provider) {
            validate_model_name(&self.main_model)?;
            return Ok(());
        }
        if needs_base_url(&self.provider) {
            validate_url(&self.base_url, false, true)?;
        }
        validate_model_name(&self.main_model)?;
        validate_model_name(&self.cluster_model)?;
        validate_model_name(&self.fallback_model)?;
        Ok(())
    }

    /// `to_dict()`: 21 keys in the source's order, then `agent_instructions` when it is not empty.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut result = Map::new();
        let mut put = |key: &str, value: Value| {
            result.insert(key.to_string(), value);
        };
        put("base_url", Value::from(self.base_url.as_str()));
        put("main_model", Value::from(self.main_model.as_str()));
        put("cluster_model", Value::from(self.cluster_model.as_str()));
        put("default_output", Value::from(self.default_output.as_str()));
        put("provider", Value::from(self.provider.as_str()));
        put("aws_region", Value::from(self.aws_region.as_str()));
        put("api_version", Value::from(self.api_version.as_str()));
        put(
            "azure_deployment",
            Value::from(self.azure_deployment.as_str()),
        );
        put("google_project", Value::from(self.google_project.as_str()));
        put(
            "google_location",
            Value::from(self.google_location.as_str()),
        );
        put("max_tokens", Value::from(self.max_tokens));
        put(
            "min_token_per_module",
            Value::from(self.min_token_per_module),
        );
        put(
            "max_token_per_module",
            Value::from(self.max_token_per_module),
        );
        put(
            "max_token_per_leaf_module",
            Value::from(self.max_token_per_leaf_module),
        );
        put("max_depth", Value::from(self.max_depth));
        put("request_limit", Value::from(self.request_limit));
        put("agent_retries", Value::from(self.agent_retries));
        put("use_gitignore", Value::from(self.use_gitignore));
        put("prompt_caching", Value::from(self.prompt_caching));
        put("pricing", Value::Object(self.pricing.clone()));
        put("fallback_model", Value::from(self.fallback_model.as_str()));
        if !self.agent_instructions.is_empty() {
            put(
                "agent_instructions",
                Value::Object(self.agent_instructions.to_dict()),
            );
        }
        result
    }

    /// `from_dict(data)`: each field from its key, the default for a missing key; unknown keys are
    /// skipped. A value of the wrong JSON type is refused (contract, "from_dict").
    pub fn from_dict(data: &Map<String, Value>) -> Result<Configuration, CodeWikiError> {
        // 1. agent_instructions: Python calls `.get` on it.
        let agent_instructions = match data.get("agent_instructions") {
            None => AgentInstructions::default(),
            Some(Value::Object(map)) => AgentInstructions::from_dict(map)?,
            Some(other) => {
                return Err(CodeWikiError::Configuration(format!(
                    "'{}' object has no attribute 'get'",
                    py_type_name(other)
                )))
            }
        };

        // 2. pricing, checked as __post_init__ checks it.
        let pricing = match data.get("pricing") {
            None => Map::new(),
            Some(value) => {
                validate_pricing(value)
                    .map_err(|exc| CodeWikiError::Configuration(exc.to_string()))?;
                match value {
                    Value::Object(map) => map.clone(),
                    _ => {
                        return Err(CodeWikiError::Configuration(
                            "pricing must be a provider/model mapping".to_string(),
                        ))
                    }
                }
            }
        };

        // 3. min_token_per_module, checked as __post_init__ checks it.
        let min_token_per_module = match data.get("min_token_per_module") {
            None => DEFAULT_MIN_TOKEN_PER_MODULE,
            Some(value) => match value.as_i64() {
                Some(n) => {
                    validate_min_module_tokens(n)
                        .map_err(|exc| CodeWikiError::Configuration(exc.to_string()))?;
                    n
                }
                None => {
                    return Err(CodeWikiError::Configuration(
                        "min_token_per_module must be a positive integer".to_string(),
                    ))
                }
            },
        };

        // 4. the other fields, in the order of the struct.
        let config = Configuration {
            base_url: str_field(data, "base_url", "")?,
            main_model: str_field(data, "main_model", "")?,
            cluster_model: str_field(data, "cluster_model", "")?,
            fallback_model: str_field(data, "fallback_model", "glm-4p5")?,
            default_output: str_field(data, "default_output", "docs")?,
            provider: str_field(data, "provider", "openai-compatible")?,
            aws_region: str_field(data, "aws_region", "us-east-1")?,
            api_version: str_field(data, "api_version", "2024-12-01-preview")?,
            azure_deployment: str_field(data, "azure_deployment", "")?,
            google_project: str_field(data, "google_project", "")?,
            google_location: str_field(data, "google_location", "")?,
            max_tokens: int_field(data, "max_tokens", 32768)?,
            min_token_per_module,
            max_token_per_module: int_field(data, "max_token_per_module", 36369)?,
            max_token_per_leaf_module: int_field(
                data,
                "max_token_per_leaf_module",
                DEFAULT_MAX_TOKEN_PER_LEAF_MODULE,
            )?,
            max_depth: int_field(data, "max_depth", 2)?,
            request_limit: int_field(data, "request_limit", 100)?,
            agent_retries: int_field(data, "agent_retries", 3)?,
            use_gitignore: bool_field(data, "use_gitignore", true)?,
            prompt_caching: bool_field(data, "prompt_caching", true)?,
            pricing,
            agent_instructions,
        };
        // `__post_init__` checks only pricing and min_token_per_module: steps 2 and 3 did that already
        // (a missing key gives a default that passes).
        Ok(config)
    }

    /// `is_complete()`: a caw provider needs the main model only; the others the URL (when needed)
    /// and the three models.
    pub fn is_complete(&self) -> bool {
        if is_caw_provider(&self.provider) {
            return !self.main_model.is_empty();
        }
        let has_url = !self.base_url.is_empty() || !needs_base_url(&self.provider);
        has_url
            && !self.main_model.is_empty()
            && !self.cluster_model.is_empty()
            && !self.fallback_model.is_empty()
    }

    /// `to_backend_config(..)`: docgen's `Config::from_cli` with these settings; runtime instructions
    /// that are not empty are merged over the saved ones.
    pub fn to_backend_config(
        &self,
        repo_path: &str,
        output_dir: &str,
        api_key: &str,
        runtime_instructions: Option<&AgentInstructions>,
    ) -> Result<Config, AnyError> {
        let final_instructions = match runtime_instructions {
            Some(runtime) if !runtime.is_empty() => {
                runtime.merged_with(Some(&self.agent_instructions))
            }
            _ => self.agent_instructions.clone(),
        };

        Config::from_cli(
            repo_path,
            output_dir,
            &self.base_url,
            api_key,
            &self.main_model,
            &self.cluster_model,
            FromCliOptions {
                fallback_model: self.fallback_model.clone(),
                provider: self.provider.clone(),
                aws_region: self.aws_region.clone(),
                api_version: self.api_version.clone(),
                azure_deployment: self.azure_deployment.clone(),
                google_project: self.google_project.clone(),
                google_location: self.google_location.clone(),
                max_tokens: self.max_tokens,
                min_token_per_module: self.min_token_per_module,
                max_token_per_module: self.max_token_per_module,
                max_token_per_leaf_module: self.max_token_per_leaf_module,
                max_depth: self.max_depth,
                request_limit: self.request_limit,
                agent_retries: self.agent_retries,
                agent_instructions: Some(final_instructions.to_dict()),
                use_gitignore: self.use_gitignore,
                prompt_caching: self.prompt_caching,
                pricing: Some(self.pricing.clone()),
                ..FromCliOptions::default()
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn keys(map: &Map<String, Value>) -> Vec<&str> {
        map.keys().map(String::as_str).collect()
    }

    fn strings(items: &[&str]) -> Option<Vec<String>> {
        Some(items.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn test_agent_instructions_to_dict_order_and_is_empty() {
        let empty = AgentInstructions::default();
        assert!(empty.is_empty());
        assert!(empty.to_dict().is_empty());

        // Empty texts and lists count as empty (Python's truth test).
        let falsy = AgentInstructions {
            include_patterns: Some(vec![]),
            doc_type: Some(String::new()),
            language: Some(String::new()),
            ..AgentInstructions::default()
        };
        assert!(falsy.is_empty());
        assert!(falsy.to_dict().is_empty());

        let full = AgentInstructions {
            include_patterns: strings(&["*.py"]),
            exclude_patterns: strings(&["*test*"]),
            focus_modules: strings(&["src/core"]),
            doc_type: Some("api".to_string()),
            custom_instructions: Some("be brief".to_string()),
            artifact_exclude: strings(&["docker/*"]),
            language: Some("ja".to_string()),
        };
        assert!(!full.is_empty());
        let dict = full.to_dict();
        assert_eq!(
            keys(&dict),
            vec![
                "include_patterns",
                "exclude_patterns",
                "artifact_exclude",
                "focus_modules",
                "doc_type",
                "custom_instructions",
                "language"
            ]
        );
        assert_eq!(dict["include_patterns"], json!(["*.py"]));
        assert_eq!(dict["language"], json!("ja"));

        let only_language = AgentInstructions {
            language: Some("ja".to_string()),
            ..AgentInstructions::default()
        };
        assert!(!only_language.is_empty());
    }

    #[test]
    fn test_merged_with_follows_python_truth() {
        let runtime = AgentInstructions {
            include_patterns: Some(vec![]),
            doc_type: Some(String::new()),
            custom_instructions: Some("mine".to_string()),
            ..AgentInstructions::default()
        };
        let saved = AgentInstructions {
            include_patterns: strings(&["*.cs"]),
            doc_type: Some("architecture".to_string()),
            custom_instructions: Some("saved".to_string()),
            language: Some("fr".to_string()),
            ..AgentInstructions::default()
        };
        let merged = runtime.merged_with(Some(&saved));
        assert_eq!(merged.include_patterns, strings(&["*.cs"]));
        assert_eq!(merged.doc_type.as_deref(), Some("architecture"));
        assert_eq!(merged.custom_instructions.as_deref(), Some("mine"));
        assert_eq!(merged.language.as_deref(), Some("fr"));
        assert_eq!(merged.focus_modules, None);

        // `"" or None` is None: the fallback's value is taken even when it is empty too.
        let falsy = AgentInstructions {
            doc_type: Some(String::new()),
            ..AgentInstructions::default()
        };
        assert_eq!(
            falsy
                .merged_with(Some(&AgentInstructions::default()))
                .doc_type,
            None
        );

        // No fallback: a copy of self.
        assert_eq!(runtime.merged_with(None), runtime);
    }

    #[test]
    fn test_configuration_to_dict_key_order() {
        let mut config = Configuration::new("https://x", "m", "c");
        let dict = config.to_dict();
        assert_eq!(
            keys(&dict),
            vec![
                "base_url",
                "main_model",
                "cluster_model",
                "default_output",
                "provider",
                "aws_region",
                "api_version",
                "azure_deployment",
                "google_project",
                "google_location",
                "max_tokens",
                "min_token_per_module",
                "max_token_per_module",
                "max_token_per_leaf_module",
                "max_depth",
                "request_limit",
                "agent_retries",
                "use_gitignore",
                "prompt_caching",
                "pricing",
                "fallback_model"
            ]
        );
        assert_eq!(dict["fallback_model"], json!("glm-4p5"));
        assert_eq!(dict["max_tokens"], json!(32768));
        assert_eq!(dict["pricing"], json!({}));

        config.agent_instructions.doc_type = Some("api".to_string());
        let dict = config.to_dict();
        assert_eq!(keys(&dict).last(), Some(&"agent_instructions"));
        assert_eq!(dict["agent_instructions"], json!({"doc_type": "api"}));
    }

    #[test]
    fn test_from_dict_refuses_agent_instructions_that_are_no_mapping() {
        let data = |value: Value| -> Map<String, Value> {
            let mut map = Map::new();
            map.insert("agent_instructions".to_string(), value);
            map
        };
        let err = Configuration::from_dict(&data(Value::Null)).unwrap_err();
        assert_eq!(
            err,
            CodeWikiError::Configuration("'NoneType' object has no attribute 'get'".to_string())
        );
        let err = Configuration::from_dict(&data(json!(["a"]))).unwrap_err();
        assert_eq!(err.to_string(), "'list' object has no attribute 'get'");
        let err = Configuration::from_dict(&data(json!(1.5))).unwrap_err();
        assert_eq!(err.to_string(), "'float' object has no attribute 'get'");

        let err = Configuration::from_dict(&data(json!({"include_patterns": "*.py"}))).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Invalid configuration value for 'agent_instructions.include_patterns': expected list of str, got str"
        );
        let ok =
            Configuration::from_dict(&data(json!({"doc_type": null, "language": "ja"}))).unwrap();
        assert_eq!(ok.agent_instructions.language.as_deref(), Some("ja"));
        assert_eq!(ok.agent_instructions.doc_type, None);

        let mut wrong = Map::new();
        wrong.insert("max_tokens".to_string(), Value::Null);
        let err = Configuration::from_dict(&wrong).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Invalid configuration value for 'max_tokens': expected int, got NoneType"
        );
    }
}
