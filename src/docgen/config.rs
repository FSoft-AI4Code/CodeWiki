//! Port of `codewiki/src/config.py`.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value};

use crate::docgen::language::{format_language_directive, normalize_language};
use crate::llm::pricing::validate_pricing;
use crate::py::env;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::fmt::str_value;
use crate::py::path;
use crate::py::text::is_alnum;

pub const OUTPUT_BASE_DIR: &str = "output";
pub const DEPENDENCY_GRAPHS_DIR: &str = "dependency_graphs";
pub const DOCS_DIR: &str = "docs";
pub const FIRST_MODULE_TREE_FILENAME: &str = "first_module_tree.json";
pub const MODULE_TREE_FILENAME: &str = "module_tree.json";
pub const CLUSTERING_BATCH_CACHE_FILENAME: &str = "clustering_batch_cache.json";
pub const OVERVIEW_FILENAME: &str = "overview.md";
pub const LAYOUT_HIERARCHICAL: &str = "hierarchical";
pub const LAYOUT_FLAT: &str = "flat";
pub const DEFAULT_LAYOUT: &str = LAYOUT_HIERARCHICAL;
pub const MAX_DEPTH: i64 = 2;
pub const DEFAULT_MAX_TOKENS: i64 = 32_768;
pub const DEFAULT_MIN_TOKEN_PER_MODULE: i64 = 1_000;
pub const DEFAULT_MAX_TOKEN_PER_MODULE: i64 = 36_369;
pub const DEFAULT_MAX_TOKEN_PER_LEAF_MODULE: i64 = 8_000;
pub const DEFAULT_REQUEST_LIMIT: i64 = 100;
pub const DEFAULT_AGENT_RETRIES: i64 = 3;
pub const DEFAULT_MIN_MODULES_FOR_SUPER_GROUPING: i64 = 3;
pub const DEFAULT_MAX_LEAF_NODES_PER_CLUSTER: i64 = 600;
pub const DEFAULT_ARTIFACT_TOKEN_BUDGET: i64 = 200_000;
pub const MAX_TOKEN_PER_MODULE: i64 = DEFAULT_MAX_TOKEN_PER_MODULE;
pub const MAX_TOKEN_PER_LEAF_MODULE: i64 = DEFAULT_MAX_TOKEN_PER_LEAF_MODULE;
pub const ATLAS_CLOUD_BASE_URL: &str = "https://api.atlascloud.ai/v1";

/// `_CLI_CONTEXT`: the process-wide switch.
static CLI_CONTEXT: AtomicBool = AtomicBool::new(false);

/// `set_cli_context(enabled)`.
pub fn set_cli_context(enabled: bool) {
    CLI_CONTEXT.store(enabled, Ordering::SeqCst);
}
/// `is_cli_context()`.
pub fn is_cli_context() -> bool {
    CLI_CONTEXT.load(Ordering::SeqCst)
}

/// MAIN_MODEL, default "claude-sonnet-4".
pub fn main_model() -> String {
    env::var_or("MAIN_MODEL", "claude-sonnet-4")
}
/// FALLBACK_MODEL_1, default "glm-4p5".
pub fn fallback_model_1() -> String {
    env::var_or("FALLBACK_MODEL_1", "glm-4p5")
}
/// CLUSTER_MODEL, default main_model().
pub fn cluster_model() -> String {
    env::var("CLUSTER_MODEL").unwrap_or_else(main_model)
}
/// LLM_BASE_URL, default "http://0.0.0.0:4000/".
pub fn llm_base_url() -> String {
    env::var_or("LLM_BASE_URL", "http://0.0.0.0:4000/")
}
/// LLM_API_KEY, default "sk-1234".
pub fn llm_api_key() -> String {
    env::var_or("LLM_API_KEY", "sk-1234")
}

/// ValueError for a value under 1.
pub fn validate_min_module_tokens(value: i64) -> Result<(), BuiltinError> {
    if value < 1 {
        return Err(BuiltinError::ValueError(
            "min_token_per_module must be a positive integer".to_string(),
        ));
    }
    Ok(())
}

/// The backend configuration (the dataclass).
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub repo_path: String,
    pub output_dir: String,
    pub dependency_graph_dir: String,
    pub docs_dir: String,
    pub max_depth: i64,
    pub llm_base_url: String,
    pub llm_api_key: String,
    pub main_model: String,
    pub cluster_model: String,
    pub fallback_model: String,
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
    pub min_modules_for_super_grouping: i64,
    pub max_leaf_nodes_per_cluster: i64,
    pub request_limit: i64,
    pub agent_retries: i64,
    pub prompt_caching: bool,
    pub pricing: Map<String, Value>,
    pub agent_instructions: Option<Map<String, Value>>,
    pub use_gitignore: bool,
    pub artifacts_enabled: bool,
    pub artifact_token_budget: i64,
    pub with_prose: bool,
    pub layout: String,
    pub cluster_batch_cache: bool,
}

/// The keyword arguments of `Config.from_cli` that have a default.
#[derive(Debug, Clone, PartialEq)]
pub struct FromCliOptions {
    pub fallback_model: String,
    pub provider: String,
    pub aws_region: String,
    pub api_version: String,
    pub azure_deployment: String,
    pub google_project: String,
    pub google_location: String,
    pub max_tokens: i64,
    pub max_token_per_module: i64,
    pub max_token_per_leaf_module: i64,
    pub min_modules_for_super_grouping: i64,
    pub max_leaf_nodes_per_cluster: i64,
    pub max_depth: i64,
    pub request_limit: i64,
    pub agent_retries: i64,
    pub agent_instructions: Option<Map<String, Value>>,
    pub use_gitignore: bool,
    pub prompt_caching: bool,
    pub artifacts_enabled: bool,
    pub artifact_token_budget: i64,
    pub with_prose: bool,
    pub layout: String,
    pub pricing: Option<Map<String, Value>>,
    pub min_token_per_module: i64,
}

impl Default for FromCliOptions {
    fn default() -> FromCliOptions {
        FromCliOptions {
            fallback_model: fallback_model_1(),
            provider: "openai-compatible".to_string(),
            aws_region: "us-east-1".to_string(),
            api_version: "2024-12-01-preview".to_string(),
            azure_deployment: String::new(),
            google_project: String::new(),
            google_location: String::new(),
            max_tokens: DEFAULT_MAX_TOKENS,
            max_token_per_module: DEFAULT_MAX_TOKEN_PER_MODULE,
            max_token_per_leaf_module: DEFAULT_MAX_TOKEN_PER_LEAF_MODULE,
            min_modules_for_super_grouping: DEFAULT_MIN_MODULES_FOR_SUPER_GROUPING,
            max_leaf_nodes_per_cluster: DEFAULT_MAX_LEAF_NODES_PER_CLUSTER,
            max_depth: MAX_DEPTH,
            request_limit: DEFAULT_REQUEST_LIMIT,
            agent_retries: DEFAULT_AGENT_RETRIES,
            agent_instructions: None,
            use_gitignore: true,
            prompt_caching: true,
            artifacts_enabled: true,
            artifact_token_budget: DEFAULT_ARTIFACT_TOKEN_BUDGET,
            with_prose: false,
            layout: DEFAULT_LAYOUT.to_string(),
            pricing: None,
            min_token_per_module: DEFAULT_MIN_TOKEN_PER_MODULE,
        }
    }
}

impl Config {
    /// The dataclass constructor with the nine fields that have no default; runs `validate()`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        repo_path: &str,
        output_dir: &str,
        dependency_graph_dir: &str,
        docs_dir: &str,
        max_depth: i64,
        llm_base_url: &str,
        llm_api_key: &str,
        main_model: &str,
        cluster_model: &str,
    ) -> Result<Config, BuiltinError> {
        let config = Config {
            repo_path: repo_path.to_string(),
            output_dir: output_dir.to_string(),
            dependency_graph_dir: dependency_graph_dir.to_string(),
            docs_dir: docs_dir.to_string(),
            max_depth,
            llm_base_url: llm_base_url.to_string(),
            llm_api_key: llm_api_key.to_string(),
            main_model: main_model.to_string(),
            cluster_model: cluster_model.to_string(),
            fallback_model: fallback_model_1(),
            provider: "openai-compatible".to_string(),
            aws_region: "us-east-1".to_string(),
            api_version: "2024-12-01-preview".to_string(),
            azure_deployment: String::new(),
            google_project: String::new(),
            google_location: String::new(),
            max_tokens: DEFAULT_MAX_TOKENS,
            min_token_per_module: DEFAULT_MIN_TOKEN_PER_MODULE,
            max_token_per_module: DEFAULT_MAX_TOKEN_PER_MODULE,
            max_token_per_leaf_module: DEFAULT_MAX_TOKEN_PER_LEAF_MODULE,
            min_modules_for_super_grouping: DEFAULT_MIN_MODULES_FOR_SUPER_GROUPING,
            max_leaf_nodes_per_cluster: DEFAULT_MAX_LEAF_NODES_PER_CLUSTER,
            request_limit: DEFAULT_REQUEST_LIMIT,
            agent_retries: DEFAULT_AGENT_RETRIES,
            prompt_caching: true,
            pricing: Map::new(),
            agent_instructions: None,
            use_gitignore: true,
            artifacts_enabled: true,
            artifact_token_budget: DEFAULT_ARTIFACT_TOKEN_BUDGET,
            with_prose: false,
            layout: DEFAULT_LAYOUT.to_string(),
            cluster_batch_cache: true,
        };
        config.validate()?;
        Ok(config)
    }
    /// `__post_init__`.
    pub fn validate(&self) -> Result<(), BuiltinError> {
        validate_min_module_tokens(self.min_token_per_module)
    }
    /// `agent_instructions["artifact_exclude"]`.
    pub fn artifact_exclude(&self) -> Option<Vec<String>> {
        self.text_list("artifact_exclude")
    }
    /// `agent_instructions["include_patterns"]`.
    pub fn include_patterns(&self) -> Option<Vec<String>> {
        self.text_list("include_patterns")
    }
    /// `agent_instructions["exclude_patterns"]`.
    pub fn exclude_patterns(&self) -> Option<Vec<String>> {
        self.text_list("exclude_patterns")
    }
    /// `agent_instructions["focus_modules"]`.
    pub fn focus_modules(&self) -> Option<Vec<String>> {
        self.text_list("focus_modules")
    }
    /// `agent_instructions["doc_type"]`.
    pub fn doc_type(&self) -> Option<String> {
        self.instruction("doc_type").map(str_value)
    }
    /// `agent_instructions["custom_instructions"]`.
    pub fn custom_instructions(&self) -> Option<String> {
        self.instruction("custom_instructions").map(str_value)
    }
    /// `normalize_language(agent_instructions["language"])`; None means English.
    pub fn language(&self) -> Option<String> {
        match self.instruction("language") {
            Some(Value::String(text)) => normalize_language(Some(text)),
            _ => None,
        }
    }
    /// The lines added to a system prompt, joined with `\n`.
    pub fn get_prompt_addition(&self) -> String {
        if !self.has_instructions() {
            return String::new();
        }
        let mut additions: Vec<String> = Vec::new();

        // First, so it is not outweighed by the English prompts around it
        if let Some(language) = self.language().filter(|l| !l.is_empty()) {
            additions.push(format_language_directive(Some(&language)));
        }

        if let Some(doc_type) = self.truthy_instruction("doc_type").map(str_value) {
            let fixed = match doc_type.to_lowercase().as_str() {
                "api" => Some(
                    "Focus on API documentation: endpoints, parameters, return types, and usage examples.",
                ),
                "architecture" => Some(
                    "Focus on architecture documentation: system design, component relationships, and data flow.",
                ),
                "user-guide" => Some(
                    "Focus on user guide documentation: how to use features, step-by-step tutorials.",
                ),
                "developer" => Some(
                    "Focus on developer documentation: code structure, contribution guidelines, and implementation details.",
                ),
                _ => None,
            };
            match fixed {
                Some(text) => additions.push(text.to_string()),
                None => additions.push(format!("Focus on generating {doc_type} documentation.")),
            }
        }

        if let Some(modules) = self.focus_modules().filter(|m| !m.is_empty()) {
            additions.push(format!(
                "Pay special attention to and provide more detailed documentation for these modules: {}",
                modules.join(", ")
            ));
        }

        if let Some(custom) = self
            .truthy_instruction("custom_instructions")
            .map(str_value)
        {
            additions.push(format!("Additional instructions: {custom}"));
        }

        additions.join("\n")
    }
    /// `Config.from_args(args)` of the developer script.
    pub fn from_args(
        repo_path: &str,
        min_token_per_module: Option<i64>,
        use_gitignore: Option<bool>,
        layout: Option<&str>,
    ) -> Result<Config, BuiltinError> {
        let repo_name = path::basename(&path::normpath(repo_path));
        let sanitized_repo_name: String = repo_name
            .chars()
            .map(|c| if is_alnum(&c.to_string()) { c } else { '_' })
            .collect();
        let mut config = Config::new(
            repo_path,
            OUTPUT_BASE_DIR,
            &path::join(OUTPUT_BASE_DIR, &[DEPENDENCY_GRAPHS_DIR]),
            &path::join(
                OUTPUT_BASE_DIR,
                &[DOCS_DIR, &format!("{sanitized_repo_name}-docs")],
            ),
            MAX_DEPTH,
            &llm_base_url(),
            &llm_api_key(),
            &main_model(),
            &cluster_model(),
        )?;
        config.fallback_model = fallback_model_1();
        config.min_token_per_module = min_token_per_module.unwrap_or(DEFAULT_MIN_TOKEN_PER_MODULE);
        config.use_gitignore = use_gitignore.unwrap_or(true);
        config.layout = layout.unwrap_or(DEFAULT_LAYOUT).to_string();
        config.validate()?;
        Ok(config)
    }
    /// `Config.from_cli(..)`.
    pub fn from_cli(
        repo_path: &str,
        output_dir: &str,
        llm_base_url: &str,
        llm_api_key: &str,
        main_model: &str,
        cluster_model: &str,
        options: FromCliOptions,
    ) -> Result<Config, AnyError> {
        let base_output_dir = path::join(output_dir, &["temp"]);
        // `pricing or {}`
        let pricing = options
            .pricing
            .filter(|p| !p.is_empty())
            .unwrap_or_default();
        validate_pricing(&Value::Object(pricing.clone()))?;

        let config = Config {
            repo_path: repo_path.to_string(),
            output_dir: base_output_dir.clone(),
            dependency_graph_dir: path::join(&base_output_dir, &[DEPENDENCY_GRAPHS_DIR]),
            docs_dir: output_dir.to_string(),
            max_depth: options.max_depth,
            llm_base_url: llm_base_url.to_string(),
            llm_api_key: llm_api_key.to_string(),
            main_model: main_model.to_string(),
            cluster_model: cluster_model.to_string(),
            fallback_model: options.fallback_model,
            provider: options.provider,
            aws_region: options.aws_region,
            api_version: options.api_version,
            azure_deployment: options.azure_deployment,
            google_project: options.google_project,
            google_location: options.google_location,
            max_tokens: options.max_tokens,
            min_token_per_module: options.min_token_per_module,
            max_token_per_module: options.max_token_per_module,
            max_token_per_leaf_module: options.max_token_per_leaf_module,
            min_modules_for_super_grouping: options.min_modules_for_super_grouping,
            max_leaf_nodes_per_cluster: options.max_leaf_nodes_per_cluster,
            request_limit: options.request_limit,
            agent_retries: options.agent_retries,
            prompt_caching: options.prompt_caching,
            pricing,
            agent_instructions: options.agent_instructions,
            use_gitignore: options.use_gitignore,
            artifacts_enabled: options.artifacts_enabled,
            artifact_token_budget: options.artifact_token_budget,
            with_prose: options.with_prose,
            layout: options.layout,
            cluster_batch_cache: true,
        };
        config.validate()?;
        Ok(config)
    }

    /// Python's `if self.agent_instructions:`: present and not an empty dict.
    fn has_instructions(&self) -> bool {
        self.agent_instructions
            .as_ref()
            .is_some_and(|m| !m.is_empty())
    }

    /// `self.agent_instructions.get(key)` behind the guard; a `null` is None as in Python.
    fn instruction(&self, key: &str) -> Option<&Value> {
        if !self.has_instructions() {
            return None;
        }
        self.agent_instructions
            .as_ref()
            .and_then(|m| m.get(key))
            .filter(|v| !v.is_null())
    }

    /// The value of `key` only when Python's truth test takes it (`if self.doc_type:`).
    fn truthy_instruction(&self, key: &str) -> Option<&Value> {
        self.instruction(key).filter(|v| truthy(v))
    }

    /// A list of texts: each item as `str()` gives it; a value that is no list is None.
    fn text_list(&self, key: &str) -> Option<Vec<String>> {
        match self.instruction(key) {
            Some(Value::Array(items)) => Some(items.iter().map(str_value).collect()),
            _ => None,
        }
    }
}

/// Python's `bool(value)` for a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn backend_config(agent_instructions: Value) -> Config {
        let Value::Object(map) = agent_instructions else {
            panic!("not an object")
        };
        Config::from_cli(
            ".",
            "/tmp/out",
            "http://x",
            "k",
            "m",
            "m",
            FromCliOptions {
                agent_instructions: Some(map),
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn test_validate_min_module_tokens() {
        assert!(validate_min_module_tokens(1).is_ok());
        assert!(validate_min_module_tokens(1000).is_ok());
        for bad in [0, -1, i64::MIN] {
            let err = validate_min_module_tokens(bad).unwrap_err();
            assert_eq!(
                err.to_string(),
                "min_token_per_module must be a positive integer"
            );
            assert!(matches!(err, BuiltinError::ValueError(_)));
        }
        let err = Config::from_cli(
            ".",
            "out",
            "u",
            "k",
            "m",
            "m",
            FromCliOptions {
                min_token_per_module: 0,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.class_name(), "ValueError");
        assert_eq!(
            err.to_string(),
            "min_token_per_module must be a positive integer"
        );
        let mut cfg = Config::new(".", "o", "o/d", "docs", 2, "u", "k", "m", "c").unwrap();
        cfg.min_token_per_module = -5;
        assert!(cfg.validate().is_err());
        assert!(Config::from_args("repo", Some(0), None, None).is_err());
    }

    #[test]
    fn test_config_new_defaults() {
        let _env = env::isolate();
        env::set("FALLBACK_MODEL_1", "fb");
        let cfg = Config::new("r", "o", "o/d", "docs", 2, "u", "k", "m", "c").unwrap();
        assert_eq!(cfg.fallback_model, "fb");
        assert_eq!(cfg.provider, "openai-compatible");
        assert_eq!(cfg.aws_region, "us-east-1");
        assert_eq!(cfg.api_version, "2024-12-01-preview");
        assert_eq!(
            (
                cfg.azure_deployment.as_str(),
                cfg.google_project.as_str(),
                cfg.google_location.as_str()
            ),
            ("", "", "")
        );
        assert_eq!(cfg.max_tokens, 32_768);
        assert_eq!(cfg.min_token_per_module, 1_000);
        assert_eq!(cfg.max_token_per_module, 36_369);
        assert_eq!(cfg.max_token_per_leaf_module, 8_000);
        assert_eq!(cfg.min_modules_for_super_grouping, 3);
        assert_eq!(cfg.max_leaf_nodes_per_cluster, 600);
        assert_eq!((cfg.request_limit, cfg.agent_retries), (100, 3));
        assert!(
            cfg.prompt_caching
                && cfg.use_gitignore
                && cfg.artifacts_enabled
                && cfg.cluster_batch_cache
        );
        assert!(!cfg.with_prose);
        assert!(cfg.pricing.is_empty());
        assert_eq!(cfg.agent_instructions, None);
        assert_eq!(cfg.artifact_token_budget, 200_000);
        assert_eq!(cfg.layout, "hierarchical");
        assert_eq!(cfg.get_prompt_addition(), "");
        assert_eq!(cfg.language(), None);

        // from_cli with the defaults gives the same values, the paths of the CLI
        let cli =
            Config::from_cli("r", "/out", "u", "k", "m", "c", FromCliOptions::default()).unwrap();
        assert_eq!(cli.output_dir, "/out/temp");
        assert_eq!(cli.dependency_graph_dir, "/out/temp/dependency_graphs");
        assert_eq!(cli.docs_dir, "/out");
        assert_eq!(cli.fallback_model, "fb");
        let expected = Config {
            repo_path: "r".into(),
            output_dir: "/out/temp".into(),
            dependency_graph_dir: "/out/temp/dependency_graphs".into(),
            docs_dir: "/out".into(),
            ..cfg
        };
        assert_eq!(cli, expected);

        // pricing: validated first, `pricing or {}`
        let bad = Map::from_iter([("openai".to_string(), json!("x"))]);
        let err = Config::from_cli(
            "r",
            "/out",
            "u",
            "k",
            "m",
            "c",
            FromCliOptions {
                pricing: Some(bad),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.class_name(), "ValueError");
        assert_eq!(err.to_string(), "pricing must be a provider/model mapping");
        let empty = Config::from_cli(
            "r",
            "/out",
            "u",
            "k",
            "m",
            "c",
            FromCliOptions {
                pricing: Some(Map::new()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(empty.pricing.is_empty());
    }

    #[test]
    fn test_agent_instruction_properties() {
        let cfg = backend_config(json!({
            "artifact_exclude": ["gen/*"],
            "include_patterns": ["*.py", 3],
            "exclude_patterns": "tests/*",
            "focus_modules": null,
            "doc_type": "api",
            "custom_instructions": 5,
            "language": "ko",
        }));
        assert_eq!(cfg.artifact_exclude(), Some(vec!["gen/*".to_string()]));
        assert_eq!(
            cfg.include_patterns(),
            Some(vec!["*.py".to_string(), "3".to_string()])
        );
        assert_eq!(cfg.exclude_patterns(), None);
        assert_eq!(cfg.focus_modules(), None);
        assert_eq!(cfg.doc_type().as_deref(), Some("api"));
        assert_eq!(cfg.custom_instructions().as_deref(), Some("5"));
        assert_eq!(cfg.language().as_deref(), Some("Korean"));

        let empty = backend_config(json!({}));
        assert_eq!(empty.artifact_exclude(), None);
        assert_eq!(empty.doc_type(), None);
        assert_eq!(empty.language(), None);
        assert_eq!(empty.get_prompt_addition(), "");

        assert_eq!(backend_config(json!({"language": 7})).language(), None);
        assert_eq!(
            backend_config(json!({"language": "English"})).language(),
            None
        );
    }

    #[test]
    fn test_prompt_addition_puts_language_first_and_keeps_filenames() {
        let cfg = backend_config(json!({"language": "ja", "custom_instructions": "Be brief."}));
        let addition = cfg.get_prompt_addition();
        assert!(addition.starts_with("<OUTPUT_LANGUAGE>"));
        assert!(addition.contains("in Japanese"));
        assert!(addition.contains("never translate or rename them"));
        assert!(addition.ends_with("</OUTPUT_LANGUAGE>\nAdditional instructions: Be brief."));
        assert_eq!(cfg.language().as_deref(), Some("Japanese"));

        assert_eq!(
            backend_config(json!({"language": "en"})).get_prompt_addition(),
            ""
        );
        assert_eq!(
            backend_config(json!({"custom_instructions": "x"})).get_prompt_addition(),
            "Additional instructions: x"
        );
    }

    #[test]
    fn test_prompt_addition_doc_type_and_focus_modules() {
        let cfg = backend_config(json!({
            "custom_instructions": "Be brief.",
            "focus_modules": ["core", "api"],
            "doc_type": "Architecture",
        }));
        assert_eq!(
            cfg.get_prompt_addition(),
            "Focus on architecture documentation: system design, component relationships, and data flow.\n\
             Pay special attention to and provide more detailed documentation for these modules: core, api\n\
             Additional instructions: Be brief."
        );
        let cases = [
            ("api", "Focus on API documentation: endpoints, parameters, return types, and usage examples."),
            ("USER-GUIDE", "Focus on user guide documentation: how to use features, step-by-step tutorials."),
            ("developer", "Focus on developer documentation: code structure, contribution guidelines, and implementation details."),
            ("Tutorial", "Focus on generating Tutorial documentation."),
        ];
        for (doc_type, line) in cases {
            assert_eq!(
                backend_config(json!({"doc_type": doc_type})).get_prompt_addition(),
                line
            );
        }
        // falsy values add nothing
        let none = backend_config(
            json!({"doc_type": "", "focus_modules": [], "custom_instructions": "", "language": "  "}),
        );
        assert_eq!(none.get_prompt_addition(), "");
        assert_eq!(
            backend_config(json!({"custom_instructions": 0})).get_prompt_addition(),
            ""
        );
    }

    #[test]
    fn test_from_args_paths_and_env_defaults() {
        let _env = env::isolate();
        for name in [
            "MAIN_MODEL",
            "FALLBACK_MODEL_1",
            "CLUSTER_MODEL",
            "LLM_BASE_URL",
            "LLM_API_KEY",
        ] {
            env::remove(name);
        }
        let cfg = Config::from_args("/home/u/my-repo.v2/", None, None, None).unwrap();
        assert_eq!(cfg.repo_path, "/home/u/my-repo.v2/");
        assert_eq!(cfg.output_dir, "output");
        assert_eq!(cfg.dependency_graph_dir, "output/dependency_graphs");
        assert_eq!(cfg.docs_dir, "output/docs/my_repo_v2-docs");
        assert_eq!(cfg.max_depth, 2);
        assert_eq!(cfg.llm_base_url, "http://0.0.0.0:4000/");
        assert_eq!(cfg.llm_api_key, "sk-1234");
        assert_eq!(cfg.main_model, "claude-sonnet-4");
        assert_eq!(cfg.cluster_model, "claude-sonnet-4");
        assert_eq!(cfg.fallback_model, "glm-4p5");
        assert_eq!(cfg.min_token_per_module, DEFAULT_MIN_TOKEN_PER_MODULE);
        assert!(cfg.use_gitignore);
        assert_eq!(cfg.layout, DEFAULT_LAYOUT);

        env::set("MAIN_MODEL", "main-x");
        assert_eq!(cluster_model(), "main-x");
        env::set("CLUSTER_MODEL", "");
        assert_eq!(cluster_model(), "");
        env::set("CLUSTER_MODEL", "clu");
        env::set("FALLBACK_MODEL_1", "fb");
        env::set("LLM_BASE_URL", "http://h/");
        env::set("LLM_API_KEY", "key");
        let cfg = Config::from_args("café ünï", Some(7), Some(false), Some(LAYOUT_FLAT)).unwrap();
        assert_eq!(cfg.docs_dir, "output/docs/café_ünï-docs");
        assert_eq!(
            (
                cfg.main_model.as_str(),
                cfg.cluster_model.as_str(),
                cfg.fallback_model.as_str()
            ),
            ("main-x", "clu", "fb")
        );
        assert_eq!(
            (cfg.llm_base_url.as_str(), cfg.llm_api_key.as_str()),
            ("http://h/", "key")
        );
        assert_eq!(cfg.min_token_per_module, 7);
        assert!(!cfg.use_gitignore);
        assert_eq!(cfg.layout, "flat");
        // a combining mark is not alnum in Python
        assert_eq!(
            Config::from_args("a\u{0301}b", None, None, None)
                .unwrap()
                .docs_dir,
            "output/docs/a_b-docs"
        );
    }
}
