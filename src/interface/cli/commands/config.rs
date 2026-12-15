//! `codewiki/cli/commands/config.py`: the `config` command group (`pricing set/show/remove`, `set`,
//! `show`, `validate`, `agent`).
use serde_json::{Map, Number, Value};

use crate::deps::anthropic::Anthropic;
use crate::deps::click::{
    self, Arg, ClickError, Color, Command, Group, Opt, ParamType, Params, Style,
};
use crate::deps::openai::{AzureOpenAI, OpenAI};
use crate::docgen::config::{ATLAS_CLOUD_BASE_URL, DEFAULT_MAX_TOKEN_PER_LEAF_MODULE};
use crate::docgen::language::normalize_language;
use crate::interface::cli::config_manager::{ConfigManager, SaveOptions};
use crate::interface::cli::models::config::{AgentInstructions, Configuration};
use crate::interface::cli::utils::errors::{handle_error, CodeWikiError, EXIT_CONFIG_ERROR};
use crate::interface::cli::utils::validation::{
    is_top_tier_model, mask_api_key, validate_api_key, validate_model_name, validate_url,
};
use crate::llm::backend::{is_caw_provider, is_google_provider, needs_api_key, needs_base_url};
use crate::llm::google_provider;
use crate::llm::pricing::validate_pricing;
use crate::py;
use crate::py::exceptions::{downcast, AnyError, BuiltinError, PyException};
use crate::py::json::DumpOptions;

/// The docstring of `config_set`.
const CONFIG_SET_HELP: &str = "
    Set configuration values for CodeWiki.
    
    API keys are stored securely in your system keychain:
      • macOS: Keychain Access
      • Windows: Credential Manager  
      • Linux: Secret Service (GNOME Keyring, KWallet)
    
    Examples:

    \u{8}
    # Set all configuration (API mode)
    $ codewiki config set --api-key sk-abc123 --base-url https://api.anthropic.com \\
        --main-model claude-sonnet-4 --cluster-model claude-sonnet-4 --fallback-model glm-4p5

    \u{8}
    # Atlas Cloud (OpenAI-compatible) — base URL auto-set,
    # API key read from ATLASCLOUD_API_KEY if --api-key is omitted
    $ codewiki config set --provider atlas-cloud --main-model <atlas-model> --cluster-model <atlas-model>

    \u{8}
    # Subscription mode (Claude Code) — no API key needed,
    # authenticate via 'claude login' on the host first
    $ codewiki config set --provider claude-code --main-model claude-sonnet-4-5

    \u{8}
    # Subscription mode (Codex)
    $ codewiki config set --provider codex --main-model gpt-5.2-codex

    \u{8}
    # Vertex AI (Google credentials, no API key or base URL)
    $ codewiki config set --provider google-vertex --google-project my-proj \\
        --google-location eu --main-model gemini-3.8-flash --cluster-model gemini-3.8-flash

    \u{8}
    # Gemini API (key read from GEMINI_API_KEY if --api-key is omitted)
    $ codewiki config set --provider google --main-model gemini-3.8-flash \\
        --cluster-model gemini-3.8-flash

    \u{8}
    # Update only API key
    $ codewiki config set --api-key sk-new-key

    \u{8}
    # Set max tokens for LLM response
    $ codewiki config set --max-tokens 16384

    \u{8}
    # Set all max token settings
    $ codewiki config set --max-tokens 32768 --max-token-per-module 40000 --max-token-per-leaf-module 20000

    \u{8}
    # Set max depth for hierarchical decomposition
    $ codewiki config set --max-depth 3

    \u{8}
    # Persistently disable Git ignore filtering
    $ codewiki config set --no-gitignore
    ";

/// The docstring of `config_show`.
const CONFIG_SHOW_HELP: &str = "
    Display current configuration.

    API keys are masked for security (showing only first and last 4 characters).

    Examples:

    \u{8}
    # Display configuration
    $ codewiki config show

    \u{8}
    # Display as JSON
    $ codewiki config show --json
    ";

/// The docstring of `config_validate`.
const CONFIG_VALIDATE_HELP: &str = "
    Validate configuration and test LLM API connectivity.

    Checks:
      • Configuration file exists and is valid
      • API key is present
      • API settings are correctly formatted
      • (Optional) API connectivity test

    Examples:

    \u{8}
    # Full validation with API test
    $ codewiki config validate

    \u{8}
    # Quick validation (config only)
    $ codewiki config validate --quick

    \u{8}
    # Verbose output
    $ codewiki config validate --verbose
    ";

/// The docstring of `config_agent`.
const CONFIG_AGENT_HELP: &str = "
    Configure default agent instructions for documentation generation.

    These settings are used as defaults when running 'codewiki generate'.
    Runtime options (--include, --exclude, etc.) override these defaults.

    Examples:

    \u{8}
    # Set include patterns for C# projects
    $ codewiki config agent --include \"*.cs\"

    \u{8}
    # Exclude test projects
    $ codewiki config agent --exclude \"*Tests*,*Specs*,test_*\"

    \u{8}
    # Focus on specific modules
    $ codewiki config agent --focus \"src/core,src/api\"

    \u{8}
    # Set default doc type
    $ codewiki config agent --doc-type architecture

    \u{8}
    # Add custom instructions
    $ codewiki config agent --instructions \"Focus on public APIs and include usage examples\"

    \u{8}
    # Write the documentation in Japanese
    $ codewiki config agent --language ja

    \u{8}
    # Clear all agent instructions
    $ codewiki config agent --clear
    ";

/// `--provider` of `config set`.
const SET_PROVIDERS: [&str; 9] = [
    "openai-compatible",
    "atlas-cloud",
    "anthropic",
    "bedrock",
    "azure-openai",
    "claude-code",
    "codex",
    "google",
    "google-vertex",
];

/// The API providers `config pricing` keeps prices for.
const PRICING_PROVIDERS: [&str; 7] = [
    "openai-compatible",
    "atlas-cloud",
    "anthropic",
    "bedrock",
    "azure-openai",
    "google",
    "google-vertex",
];

const PROVIDER_HELP: &str = "LLM provider type (default: openai-compatible). \
    Use 'atlas-cloud' for Atlas Cloud (base URL auto-set; reads ATLASCLOUD_API_KEY). \
    Use 'google' for the Gemini API (reads GEMINI_API_KEY / GOOGLE_API_KEY) or \
    'google-vertex' for Vertex AI with Google credentials (no API key). \
    Use 'claude-code' or 'codex' to run on a CLI subscription instead of an API key.";

const RED: Style = Style::fg(Color::Red);
const GREEN: Style = Style::fg(Color::Green);
const YELLOW: Style = Style::fg(Color::Yellow);
const CYAN: Style = Style::fg(Color::Cyan);
const GREEN_BOLD: Style = Style::fg(Color::Green).bold();
const BLUE_BOLD: Style = Style::fg(Color::Blue).bold();
const CYAN_BOLD: Style = Style::fg(Color::Cyan).bold();

/// `str(b)` of a Python bool.
fn py_bool(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}

/// Python's truth test of an optional text.
fn truthy(value: Option<&str>) -> bool {
    value.is_some_and(|s| !s.is_empty())
}

/// `x or "Not set"`.
fn or_not_set(value: &str) -> &str {
    if value.is_empty() {
        "Not set"
    } else {
        value
    }
}

/// An error of the program, raised inside a callback (`ClickError::Other`).
fn raise(error: impl PyException) -> ClickError {
    ClickError::other(error)
}

/// `parse_patterns(patterns_str)`: the comma-separated pieces, stripped, the empty ones left out.
pub fn parse_patterns(patterns_str: &str) -> Vec<String> {
    if patterns_str.is_empty() {
        return Vec::new();
    }
    py::text::split(patterns_str, ",", None)
        .into_iter()
        .map(py::text::strip)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// The two arms of `config set`, `validate` and `agent`:
/// `except ConfigurationError as e` (red message, exit 2) and `except Exception as e`
/// (`sys.exit(handle_error(e, verbose))`). `sys.exit` passes both.
fn config_error_arms(result: Result<(), ClickError>, verbose: bool) -> Result<(), ClickError> {
    let Err(err) = result else {
        return Ok(());
    };
    let e = err.into_exception()?;
    if let Some(error @ CodeWikiError::Configuration(message)) = downcast::<CodeWikiError>(&e) {
        click::secho_err(&format!("\n✗ Configuration error: {message}"), RED);
        return Err(ClickError::Exit(error.exit_code()));
    }
    Err(ClickError::Exit(handle_error(&*e, verbose)))
}

/// The one arm of `config show`: `except Exception as e: sys.exit(handle_error(e))`.
fn exception_arm(result: Result<(), ClickError>) -> Result<(), ClickError> {
    let Err(err) = result else {
        return Ok(());
    };
    let e = err.into_exception()?;
    Err(ClickError::Exit(handle_error(&*e, false)))
}

/// The group `config`.
pub fn config_group() -> Group {
    Group::new("config")
        .help("Manage CodeWiki configuration (API credentials and settings).")
        .callback(|_ctx, _params| Ok(()))
        .group(pricing_group())
        .command(config_set())
        .command(config_show())
        .command(config_validate())
        .command(config_agent())
}

/// The group `config pricing`.
pub fn pricing_group() -> Group {
    Group::new("pricing")
        .help("Manage API prices in USD per million tokens.")
        .callback(|_ctx, _params| Ok(()))
        .command(pricing_set())
        .command(pricing_show())
        .command(pricing_remove())
}

/// `_pricing_manager()`: a manager with the configuration loaded; a ConfigurationError of `load`
/// becomes a ClickException.
fn pricing_manager() -> Result<ConfigManager, ClickError> {
    let mut manager = ConfigManager::new();
    if let Err(e) = manager.load() {
        if let Some(CodeWikiError::Configuration(_)) = downcast::<CodeWikiError>(&e) {
            return Err(ClickError::exception(e.to_string()));
        }
        return Err(e.into());
    }
    Ok(manager)
}

/// `_pricing_provider(manager, provider)`: the given provider, else the configured one; an API
/// provider only.
fn pricing_provider(manager: &ConfigManager, provider: Option<&str>) -> Result<String, ClickError> {
    let provider = match provider.filter(|p| !p.is_empty()) {
        Some(provider) => provider.to_string(),
        None => manager
            .get_config()
            .map(|config| config.provider.clone())
            .unwrap_or_else(|| "openai-compatible".to_string()),
    };
    if !PRICING_PROVIDERS.contains(&provider.as_str()) {
        return Err(ClickError::bad_parameter(
            "Choose an API provider; Claude Code and Codex use their provider cost results.",
            Some("--provider"),
        ));
    }
    Ok(provider)
}

/// The saved pricing table (`deepcopy`), or `{}` with no configuration.
fn saved_pricing(manager: &ConfigManager) -> Map<String, Value> {
    manager
        .get_config()
        .map(|config| config.pricing.clone())
        .unwrap_or_default()
}

/// What `except (ValueError, ConfigurationError)` catches.
fn is_value_or_config_error(e: &AnyError) -> bool {
    let value_error = matches!(
        downcast::<BuiltinError>(e),
        Some(
            BuiltinError::ValueError(_)
                | BuiltinError::UnicodeDecodeError(_)
                | BuiltinError::UnicodeEncodeError(_)
        )
    );
    let config_error = matches!(
        downcast::<CodeWikiError>(e),
        Some(CodeWikiError::Configuration(_))
    );
    value_error || config_error
}

/// `config pricing set MODEL --input F --output F [--cache-read F] [--cache-write F] [--provider P]`.
pub fn pricing_set() -> Command {
    Command::new("set")
        .help("Set rates for MODEL. Explicit zero rates are supported.")
        .param(Arg::new("model"))
        .param(
            Opt::new(&["--input", "input_rate"])
                .required()
                .ty(ParamType::Float)
                .help("USD per million input tokens."),
        )
        .param(
            Opt::new(&["--output", "output_rate"])
                .required()
                .ty(ParamType::Float)
                .help("USD per million output tokens."),
        )
        .param(
            Opt::new(&["--cache-read"])
                .ty(ParamType::Float)
                .help("Defaults to the input rate."),
        )
        .param(
            Opt::new(&["--cache-write"])
                .ty(ParamType::Float)
                .help("Defaults to the input rate."),
        )
        .param(Opt::new(&["--provider"]).help("Defaults to the active API provider."))
        .callback(|_ctx, params| run_pricing_set(params))
}

fn run_pricing_set(params: &Params) -> Result<(), ClickError> {
    let model = params.str("model").unwrap_or_default().to_string();
    let mut manager = pricing_manager()?;
    let provider = pricing_provider(&manager, params.str("provider"))?;
    let mut pricing = saved_pricing(&manager);

    // `{"input": .., "output": ..}`, then the cache rates when given. A rate that is NaN or infinite
    // cannot be a JSON number: it gets the text validate_pricing gives it in Python.
    let mut rates = Map::new();
    let given = [
        ("input", params.float("input_rate"), true),
        ("output", params.float("output_rate"), true),
        ("cache_read", params.float("cache_read"), false),
        ("cache_write", params.float("cache_write"), false),
    ];
    for (key, value, always) in given {
        match value {
            Some(rate) => match Number::from_f64(rate) {
                Some(number) => {
                    rates.insert(key.to_string(), Value::Number(number));
                }
                None => {
                    return Err(ClickError::exception(
                        "Pricing rates must be finite, nonnegative numbers",
                    ))
                }
            },
            None if always => {
                rates.insert(key.to_string(), Value::Null);
            }
            None => {}
        }
    }

    let models = pricing
        .entry(provider.clone())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(models) = models.as_object_mut() else {
        return Err(raise(BuiltinError::TypeError(format!(
            "'{}' object does not support item assignment",
            crate::interface::cli::models::config::py_type_name(models)
        ))));
    };
    models.insert(model.clone(), Value::Object(rates));

    let result = validate_pricing(&Value::Object(pricing.clone()))
        .map_err(AnyError::from)
        .and_then(|()| {
            manager.save(SaveOptions {
                pricing: Some(pricing),
                ..SaveOptions::default()
            })
        });
    if let Err(e) = result {
        if is_value_or_config_error(&e) {
            return Err(ClickError::exception(e.to_string()));
        }
        return Err(e.into());
    }
    click::echo(&format!(
        "API pricing saved for {provider}/{model} (USD per million tokens)."
    ));
    Ok(())
}

/// `config pricing show [--json]`.
pub fn pricing_show() -> Command {
    Command::new("show")
        .help("Show configured rates for all API providers.")
        .param(Opt::new(&["--json", "output_json"]).flag())
        .callback(|_ctx, params| run_pricing_show(params))
}

fn run_pricing_show(params: &Params) -> Result<(), ClickError> {
    let manager = pricing_manager()?;
    let pricing = saved_pricing(&manager);
    if params.flag("output_json") {
        click::echo(&py::json::dumps(
            &Value::Object(pricing),
            &DumpOptions::indent(2).sorted(),
        ));
    } else if pricing.is_empty() {
        click::echo("No API prices configured. Use 'codewiki config pricing set --help'.");
    } else {
        click::echo("API pricing (USD per million tokens; omitted cache rates use input):");
        let mut providers: Vec<(&String, &Value)> = pricing.iter().collect();
        providers.sort_by(|a, b| a.0.cmp(b.0));
        for (provider, models) in providers {
            let Some(models) = models.as_object() else {
                return Err(raise(BuiltinError::AttributeError(format!(
                    "'{}' object has no attribute 'items'",
                    crate::interface::cli::models::config::py_type_name(models)
                ))));
            };
            let mut models: Vec<(&String, &Value)> = models.iter().collect();
            models.sort_by(|a, b| a.0.cmp(b.0));
            for (model, rates) in models {
                let text = py::json::dumps(rates, &DumpOptions::default().sorted());
                click::echo(&format!("  {provider}/{model}: {text}"));
            }
        }
    }
    Ok(())
}

/// `config pricing remove MODEL [--provider P]`.
pub fn pricing_remove() -> Command {
    Command::new("remove")
        .help("Remove configured rates for MODEL.")
        .param(Arg::new("model"))
        .param(Opt::new(&["--provider"]).help("Defaults to the active API provider."))
        .callback(|_ctx, params| run_pricing_remove(params))
}

fn run_pricing_remove(params: &Params) -> Result<(), ClickError> {
    let model = params.str("model").unwrap_or_default().to_string();
    let mut manager = pricing_manager()?;
    let provider = pricing_provider(&manager, params.str("provider"))?;
    let mut pricing = saved_pricing(&manager);

    let Some(models) = pricing
        .get_mut(&provider)
        .and_then(Value::as_object_mut)
        .filter(|m| m.contains_key(&model))
    else {
        return Err(ClickError::exception(format!(
            "No price configured for {provider}/{model}"
        )));
    };
    models.shift_remove(&model);
    if models.is_empty() {
        pricing.shift_remove(&provider);
    }
    manager.save(SaveOptions {
        pricing: Some(pricing),
        ..SaveOptions::default()
    })?;
    click::echo(&format!("API pricing removed for {provider}/{model}."));
    Ok(())
}

/// `config set [options]`.
pub fn config_set() -> Command {
    Command::new("set")
        .help(CONFIG_SET_HELP)
        .param(Opt::new(&["--api-key"]).ty(ParamType::String).help("LLM API key (stored securely in system keychain)"))
        .param(
            Opt::new(&["--base-url"])
                .ty(ParamType::String)
                .help("LLM API base URL (e.g., https://api.anthropic.com)"),
        )
        .param(Opt::new(&["--main-model"]).ty(ParamType::String).help("Primary model for documentation generation"))
        .param(
            Opt::new(&["--cluster-model"])
                .ty(ParamType::String)
                .help("Model for module clustering (recommend top-tier)"),
        )
        .param(Opt::new(&["--fallback-model"]).ty(ParamType::String).help("Fallback model for documentation generation"))
        .param(Opt::new(&["--max-tokens"]).ty(ParamType::Int).help("Maximum tokens for LLM response (default: 32768)"))
        .param(
            Opt::new(&["--min-token-per-module"])
                .ty(ParamType::int_range_min(1))
                .help("Minimum code tokens per standalone module (default: 1000)"),
        )
        .param(
            Opt::new(&["--max-token-per-module"])
                .ty(ParamType::Int)
                .help("Maximum tokens per module for clustering (default: 36369)"),
        )
        .param(Opt::new(&["--max-token-per-leaf-module"]).ty(ParamType::Int).help(&format!(
            "Base code-token threshold to allow delegation (default: {DEFAULT_MAX_TOKEN_PER_LEAF_MODULE})"
        )))
        .param(
            Opt::new(&["--max-depth"])
                .ty(ParamType::Int)
                .help("Maximum depth for hierarchical decomposition (default: 2)"),
        )
        .param(
            Opt::new(&["--request-limit"])
                .ty(ParamType::Int)
                .help("Maximum model requests per agent run (default: 100)"),
        )
        .param(
            Opt::new(&["--agent-retries"])
                .ty(ParamType::Int)
                .help("Retries for a failing agent tool call (default: 3)"),
        )
        .param(Opt::new(&["--provider"]).ty(ParamType::choice(&SET_PROVIDERS, false)).help(PROVIDER_HELP))
        .param(
            Opt::new(&["--aws-region"])
                .ty(ParamType::String)
                .help("AWS region for Bedrock provider (default: us-east-1)"),
        )
        .param(
            Opt::new(&["--api-version"])
                .ty(ParamType::String)
                .help("Azure OpenAI API version (default: 2024-12-01-preview)"),
        )
        .param(Opt::new(&["--azure-deployment"]).ty(ParamType::String).help("Azure OpenAI deployment name"))
        .param(
            Opt::new(&["--google-project"])
                .ty(ParamType::String)
                .help("Google Cloud project for google-vertex (default: GOOGLE_CLOUD_PROJECT)"),
        )
        .param(Opt::new(&["--google-location"]).ty(ParamType::String).help(
            "Vertex AI location for google-vertex, e.g. global, eu, us \
             (default: GOOGLE_CLOUD_LOCATION, else global)",
        ))
        .param(
            Opt::new(&["--use-gitignore/--no-gitignore"])
                .help("Apply Git ignore rules during repository analysis (default: enabled)"),
        )
        .param(Opt::new(&["--prompt-caching/--no-prompt-caching"]).help(
            "Add prompt-cache breakpoints to agentic LLM calls; auto-falls back to \
             normal calls if the provider rejects them (default: enabled)",
        ))
        .callback(|_ctx, params| config_error_arms(run_config_set(params), false))
}

/// Python's truth test of an optional integer.
fn int_truthy(value: Option<i64>) -> bool {
    value.is_some_and(|n| n != 0)
}

/// `raise ConfigurationError(message)` inside a callback.
fn config_error(message: &str) -> ClickError {
    raise(CodeWikiError::Configuration(message.to_string()))
}

/// A range check of `config set`: `value < min` is a ConfigurationError.
fn checked_at_least(
    value: Option<i64>,
    min: i64,
    message: &str,
) -> Result<Option<i64>, ClickError> {
    match value {
        Some(n) if n < min => Err(config_error(message)),
        other => Ok(other),
    }
}

fn run_config_set(params: &Params) -> Result<(), ClickError> {
    let mut api_key: Option<String> = params.str("api_key").map(str::to_string);
    let mut base_url: Option<String> = params.str("base_url").map(str::to_string);
    let main_model = params.str("main_model");
    let cluster_model = params.str("cluster_model");
    let fallback_model = params.str("fallback_model");
    let max_tokens = params.int("max_tokens");
    let min_token_per_module = params.int("min_token_per_module");
    let max_token_per_module = params.int("max_token_per_module");
    let max_token_per_leaf_module = params.int("max_token_per_leaf_module");
    let max_depth = params.int("max_depth");
    let request_limit = params.int("request_limit");
    let agent_retries = params.int("agent_retries");
    let provider = params.str("provider");
    let aws_region = params.str("aws_region");
    let api_version = params.str("api_version");
    let azure_deployment = params.str("azure_deployment");
    let google_project = params.str("google_project");
    let google_location = params.str("google_location");
    let use_gitignore = params.bool("use_gitignore");
    let prompt_caching = params.bool("prompt_caching");

    // At least one option must be given (Python's `any([..])`).
    let any_given = truthy(api_key.as_deref())
        || truthy(base_url.as_deref())
        || truthy(main_model)
        || truthy(cluster_model)
        || truthy(fallback_model)
        || int_truthy(max_tokens)
        || int_truthy(min_token_per_module)
        || int_truthy(max_token_per_module)
        || int_truthy(max_token_per_leaf_module)
        || int_truthy(max_depth)
        || request_limit.is_some()
        || agent_retries.is_some()
        || truthy(provider)
        || truthy(aws_region)
        || truthy(api_version)
        || truthy(azure_deployment)
        || truthy(google_project)
        || truthy(google_location)
        || use_gitignore.is_some()
        || prompt_caching.is_some();
    if !any_given {
        click::echo("No options provided. Use --help for usage information.");
        return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
    }

    let provider_lower = provider.filter(|p| !p.is_empty()).map(str::to_lowercase);

    // Atlas Cloud: its base URL, and the key from ATLASCLOUD_API_KEY, when not given.
    if provider_lower.as_deref() == Some("atlas-cloud") {
        if !truthy(base_url.as_deref()) {
            base_url = Some(ATLAS_CLOUD_BASE_URL.to_string());
        }
        if !truthy(api_key.as_deref()) {
            api_key = py::env::var("ATLASCLOUD_API_KEY");
        }
    }

    let mut manager = ConfigManager::new();
    manager.load()?;

    if provider_lower.as_deref() == Some("google") && !truthy(api_key.as_deref()) {
        api_key = match py::env::var("GEMINI_API_KEY") {
            Some(key) if !key.is_empty() => Some(key),
            _ => py::env::var("GOOGLE_API_KEY"),
        };
        let previous_google = manager
            .get_config()
            .is_some_and(|config| config.provider == "google");
        if !truthy(api_key.as_deref()) && !previous_google {
            // The keyring has one key slot: reusing it would send another provider's key to Google.
            return Err(config_error(
                "--provider google needs a Gemini API key: pass --api-key or set GEMINI_API_KEY (or GOOGLE_API_KEY).",
            ));
        }
    }

    // Validate the inputs before saving.
    let mut options = SaveOptions::default();
    if let Some(key) = api_key.as_deref().filter(|s| !s.is_empty()) {
        options.api_key = Some(validate_api_key(key, 10).map_err(raise)?);
    }
    if let Some(url) = base_url.as_deref().filter(|s| !s.is_empty()) {
        options.base_url = Some(validate_url(url, false, true).map_err(raise)?);
    }
    if let Some(model) = main_model.filter(|s| !s.is_empty()) {
        options.main_model = Some(validate_model_name(model).map_err(raise)?);
    }
    if let Some(model) = cluster_model.filter(|s| !s.is_empty()) {
        options.cluster_model = Some(validate_model_name(model).map_err(raise)?);
    }
    if let Some(model) = fallback_model.filter(|s| !s.is_empty()) {
        options.fallback_model = Some(validate_model_name(model).map_err(raise)?);
    }
    options.max_tokens = checked_at_least(max_tokens, 1, "max_tokens must be a positive integer")?;
    options.min_token_per_module = min_token_per_module;
    options.max_token_per_module = checked_at_least(
        max_token_per_module,
        1,
        "max_token_per_module must be a positive integer",
    )?;
    options.max_token_per_leaf_module = checked_at_least(
        max_token_per_leaf_module,
        1,
        "max_token_per_leaf_module must be a positive integer",
    )?;
    options.max_depth = checked_at_least(max_depth, 1, "max_depth must be a positive integer")?;
    options.request_limit =
        checked_at_least(request_limit, 1, "request_limit must be a positive integer")?;
    options.agent_retries = checked_at_least(
        agent_retries,
        0,
        "agent_retries must be zero or a positive integer",
    )?;
    options.provider = provider.map(str::to_string);
    options.aws_region = aws_region.map(str::to_string);
    options.api_version = api_version.map(str::to_string);
    options.azure_deployment = azure_deployment.map(str::to_string);
    options.use_gitignore = use_gitignore;
    options.prompt_caching = prompt_caching;
    options.google_project = google_project.map(str::to_string);
    options.google_location = google_location.map(str::to_string);

    manager.save(options)?;

    // What was set, as given.
    click::echo_nl();
    if truthy(api_key.as_deref()) {
        if manager.keyring_available() {
            click::secho("✓ API key saved to system keychain", GREEN);
        } else {
            click::secho(
                "⚠️  System keychain unavailable. API key stored in encrypted file.",
                YELLOW,
            );
        }
    }
    if let Some(url) = base_url.as_deref().filter(|s| !s.is_empty()) {
        click::secho(&format!("✓ Base URL: {url}"), GREEN);
    }
    if let Some(model) = main_model.filter(|s| !s.is_empty()) {
        click::secho(&format!("✓ Main model: {model}"), GREEN);
    }
    if let Some(model) = cluster_model.filter(|s| !s.is_empty()) {
        click::secho(&format!("✓ Cluster model: {model}"), GREEN);
        // Warn when the clustering model is not a top-tier one.
        if !is_top_tier_model(model) {
            click::secho(
                "\n⚠️  Cluster model is not a top-tier LLM. Documentation quality may be suboptimal.",
                YELLOW,
            );
            click::echo("   Recommended models: claude-opus, claude-sonnet-4, gpt-4, gpt-4-turbo");
        }
    }
    if let Some(model) = fallback_model.filter(|s| !s.is_empty()) {
        click::secho(&format!("✓ Fallback model: {model}"), GREEN);
    }
    if let Some(n) = max_tokens.filter(|n| *n != 0) {
        click::secho(&format!("✓ Max tokens: {n}"), GREEN);
    }
    if let Some(n) = min_token_per_module {
        click::secho(&format!("✓ Min token per module: {n}"), GREEN);
    }
    if let Some(n) = max_token_per_module.filter(|n| *n != 0) {
        click::secho(&format!("✓ Max token per module: {n}"), GREEN);
    }
    if let Some(n) = max_token_per_leaf_module.filter(|n| *n != 0) {
        click::secho(&format!("✓ Max token per leaf module: {n}"), GREEN);
    }
    if let Some(n) = max_depth.filter(|n| *n != 0) {
        click::secho(&format!("✓ Max depth: {n}"), GREEN);
    }
    if let Some(n) = request_limit.filter(|n| *n != 0) {
        click::secho(&format!("✓ Request limit: {n}"), GREEN);
    }
    if let Some(n) = agent_retries {
        click::secho(&format!("✓ Agent retries: {n}"), GREEN);
    }
    let texts = [
        ("Provider", provider),
        ("AWS Region", aws_region),
        ("API Version", api_version),
        ("Azure Deployment", azure_deployment),
        ("Google project", google_project),
        ("Google location", google_location),
    ];
    for (label, value) in texts {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            click::secho(&format!("✓ {label}: {value}"), GREEN);
        }
    }
    if let Some(value) = use_gitignore {
        click::secho(&format!("✓ Use gitignore: {}", py_bool(value)), GREEN);
    }
    if let Some(value) = prompt_caching {
        click::secho(&format!("✓ Prompt caching: {}", py_bool(value)), GREEN);
    }

    click::echo(&format!(
        "\n{}",
        click::style("Configuration updated successfully.", GREEN_BOLD)
    ));
    Ok(())
}

/// `config show [--json]`.
pub fn config_show() -> Command {
    Command::new("show")
        .help(CONFIG_SHOW_HELP)
        .param(
            Opt::new(&["--json", "output_json"])
                .flag()
                .help("Output in JSON format"),
        )
        .callback(|_ctx, params| exception_arm(run_config_show(params.flag("output_json"))))
}

/// The lines of the saved agent instructions that `config show` and `config agent` both print.
fn echo_agent_patterns(agent: &AgentInstructions) {
    let lists = [
        ("Include patterns:   ", &agent.include_patterns),
        ("Exclude patterns:   ", &agent.exclude_patterns),
        ("Focus modules:      ", &agent.focus_modules),
    ];
    for (label, value) in lists {
        if let Some(items) = value.as_ref().filter(|v| !v.is_empty()) {
            click::echo(&format!("  {label}{}", items.join(", ")));
        }
    }
    if let Some(doc_type) = agent.doc_type.as_deref().filter(|s| !s.is_empty()) {
        click::echo(&format!("  Doc type:           {doc_type}"));
    }
}

/// `config show --json`: the 22 keys in the source's order.
fn show_json(
    manager: &ConfigManager,
    config: Option<&Configuration>,
    api_key: Option<&str>,
) -> String {
    let mut output = Map::new();
    let mut put = |key: &str, value: Value| {
        output.insert(key.to_string(), value);
    };
    let text = |f: fn(&Configuration) -> &String, default: &str| -> Value {
        Value::from(config.map(|c| f(c).as_str()).unwrap_or(default))
    };
    let int = |f: fn(&Configuration) -> i64, default: i64| -> Value {
        Value::from(config.map(f).unwrap_or(default))
    };
    let flag =
        |f: fn(&Configuration) -> bool| -> Value { Value::from(config.map(f).unwrap_or(true)) };

    let masked = match api_key.filter(|k| !k.is_empty()) {
        Some(key) => mask_api_key(key, 4),
        None => "Not set".to_string(),
    };
    put("api_key", Value::from(masked));
    put(
        "api_key_storage",
        Value::from(if manager.keyring_available() {
            "keychain"
        } else {
            "encrypted_file"
        }),
    );
    put("base_url", text(|c| &c.base_url, ""));
    put("provider", text(|c| &c.provider, ""));
    put("google_project", text(|c| &c.google_project, ""));
    put("google_location", text(|c| &c.google_location, ""));
    put("main_model", text(|c| &c.main_model, ""));
    put("cluster_model", text(|c| &c.cluster_model, ""));
    put("fallback_model", text(|c| &c.fallback_model, "glm-4p5"));
    put("default_output", text(|c| &c.default_output, "docs"));
    put("max_tokens", int(|c| c.max_tokens, 32768));
    put(
        "min_token_per_module",
        int(|c| c.min_token_per_module, 1000),
    );
    put(
        "max_token_per_module",
        int(|c| c.max_token_per_module, 36369),
    );
    put(
        "max_token_per_leaf_module",
        int(
            |c| c.max_token_per_leaf_module,
            DEFAULT_MAX_TOKEN_PER_LEAF_MODULE,
        ),
    );
    put("max_depth", int(|c| c.max_depth, 2));
    put("request_limit", int(|c| c.request_limit, 100));
    put("agent_retries", int(|c| c.agent_retries, 3));
    put("use_gitignore", flag(|c| c.use_gitignore));
    put("prompt_caching", flag(|c| c.prompt_caching));
    put(
        "pricing",
        Value::Object(config.map(|c| c.pricing.clone()).unwrap_or_default()),
    );
    put(
        "agent_instructions",
        Value::Object(
            config
                .map(|c| c.agent_instructions.to_dict())
                .unwrap_or_default(),
        ),
    );
    put(
        "config_file",
        Value::from(py::path::to_text(&manager.config_file_path())),
    );
    py::json::dumps(&Value::Object(output), &DumpOptions::indent(2))
}

fn run_config_show(output_json: bool) -> Result<(), ClickError> {
    let mut manager = ConfigManager::new();

    if !manager.load()? {
        click::secho_err("\n✗ Configuration not found.", RED);
        click::echo("\nPlease run 'codewiki config set' to configure your API credentials:");
        click::echo("  codewiki config set --api-key <key> --base-url <url> \\");
        click::echo("    --main-model <model> --cluster-model <model> --fallback-model <model>");
        click::echo("\nFor more help: codewiki config set --help");
        return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
    }

    let config = manager.get_config().cloned();
    let config = config.as_ref();
    let api_key = manager.get_api_key();

    if output_json {
        click::echo(&show_json(&manager, config, api_key.as_deref()));
        return Ok(());
    }

    click::echo_nl();
    click::secho("CodeWiki Configuration", BLUE_BOLD);
    click::echo(&"━".repeat(40));
    click::echo_nl();

    let caw_mode = config.is_some_and(|c| is_caw_provider(&c.provider));

    click::secho("Credentials", CYAN_BOLD);
    match config {
        Some(c) if c.provider == "google-vertex" => {
            click::secho("  Google ADC / Workload Identity (no API key needed)", CYAN);
        }
        Some(c) if caw_mode => {
            let cli_name = if c.provider == "claude-code" {
                "claude"
            } else {
                "codex"
            };
            click::secho(
                &format!(
                    "  Subscription mode: authenticate via '{cli_name} login' (no API key needed)"
                ),
                CYAN,
            );
        }
        _ => match api_key.as_deref().filter(|k| !k.is_empty()) {
            Some(key) => {
                let storage = if manager.keyring_available() {
                    "system keychain"
                } else {
                    "encrypted file"
                };
                click::echo(&format!(
                    "  API Key:          {} (in {storage})",
                    mask_api_key(key, 4)
                ));
            }
            None => click::secho("  API Key:          Not set", YELLOW),
        },
    }

    click::echo_nl();
    click::secho("API Settings", CYAN_BOLD);
    if let Some(c) = config {
        click::echo(&format!("  Provider:         {}", c.provider));
        click::echo(&format!(
            "  Main Model:       {}",
            or_not_set(&c.main_model)
        ));
        if !caw_mode {
            if needs_base_url(&c.provider) {
                click::echo(&format!("  Base URL:         {}", or_not_set(&c.base_url)));
            }
            click::echo(&format!(
                "  Cluster Model:    {}",
                or_not_set(&c.cluster_model)
            ));
            click::echo(&format!(
                "  Fallback Model:   {}",
                or_not_set(&c.fallback_model)
            ));
            if c.provider == "google-vertex" {
                let project = if c.google_project.is_empty() {
                    "from GOOGLE_CLOUD_PROJECT"
                } else {
                    &c.google_project
                };
                let location = if c.google_location.is_empty() {
                    "from GOOGLE_CLOUD_LOCATION, else global"
                } else {
                    &c.google_location
                };
                click::echo(&format!("  Google Project:   {project}"));
                click::echo(&format!("  Google Location:  {location}"));
            } else if c.provider == "bedrock" {
                click::echo(&format!("  AWS Region:       {}", c.aws_region));
            } else if c.provider == "azure-openai" {
                click::echo(&format!("  API Version:      {}", c.api_version));
                click::echo(&format!(
                    "  Azure Deployment: {}",
                    or_not_set(&c.azure_deployment)
                ));
            }
        }
    } else {
        click::secho("  Not configured", YELLOW);
    }

    click::echo_nl();
    click::secho("Output Settings", CYAN_BOLD);
    if let Some(c) = config {
        click::echo(&format!("  Default Output:   {}", c.default_output));
    }

    click::echo_nl();
    click::secho("Token Settings", CYAN_BOLD);
    if let Some(c) = config {
        click::echo(&format!("  Max Tokens:              {}", c.max_tokens));
        click::echo(&format!(
            "  Min Token/Module:        {}",
            c.min_token_per_module
        ));
        click::echo(&format!(
            "  Max Token/Module:        {}",
            c.max_token_per_module
        ));
        click::echo(&format!(
            "  Max Token/Leaf Module:   {}",
            c.max_token_per_leaf_module
        ));
        click::echo(&format!(
            "  Prompt Caching:          {}",
            py_bool(c.prompt_caching)
        ));
        let pricing = py::json::dumps(
            &Value::Object(c.pricing.clone()),
            &DumpOptions::default().sorted(),
        );
        click::echo(&format!("  API Pricing:             {pricing}"));
    }

    click::echo_nl();
    click::secho("Decomposition Settings", CYAN_BOLD);
    if let Some(c) = config {
        click::echo(&format!("  Max Depth:               {}", c.max_depth));
        click::echo(&format!("  Request Limit:           {}", c.request_limit));
        click::echo(&format!("  Agent Retries:           {}", c.agent_retries));
        click::echo(&format!(
            "  Use Gitignore:           {}",
            py_bool(c.use_gitignore)
        ));
    }

    click::echo_nl();
    click::secho("Agent Instructions", CYAN_BOLD);
    match config
        .map(|c| &c.agent_instructions)
        .filter(|agent| !agent.is_empty())
    {
        Some(agent) => {
            echo_agent_patterns(agent);
            if let Some(custom) = agent
                .custom_instructions
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                click::echo(&format!(
                    "  Custom instructions: {}...",
                    py::text::slice(custom, None, Some(50))
                ));
            }
        }
        None => click::secho("  Using defaults (no custom settings)", YELLOW),
    }

    click::echo_nl();
    click::echo(&format!(
        "Configuration file: {}",
        py::path::to_text(&manager.config_file_path())
    ));
    click::echo_nl();
    Ok(())
}

/// `config validate [--quick] [--verbose]`.
pub fn config_validate() -> Command {
    Command::new("validate")
        .help(CONFIG_VALIDATE_HELP)
        .param(
            Opt::new(&["--quick"])
                .flag()
                .help("Skip API connectivity test"),
        )
        .param(
            Opt::new(&["--verbose", "-v"])
                .flag()
                .help("Show detailed validation steps"),
        )
        .callback(|_ctx, params| {
            let quick = params.flag("quick");
            let verbose = params.flag("verbose");
            config_error_arms(run_config_validate(quick, verbose), verbose)
        })
}

/// A `✓ ..` line of `config validate`: indented by six spaces with `--verbose`.
fn check_line(verbose: bool, text: &str) {
    if verbose {
        click::secho(&format!("      ✓ {text}"), GREEN);
    } else {
        click::secho(&format!("✓ {text}"), GREEN);
    }
}

/// Step 5 for the API providers: one request with the provider's client.
fn test_api_connectivity(config: &Configuration, api_key: Option<&str>) -> Result<(), AnyError> {
    let base_url_lower = config.base_url.to_lowercase();
    if config.provider == "azure-openai" || base_url_lower.contains(".openai.azure.com") {
        let client = AzureOpenAI::new(api_key, Some(&config.api_version), Some(&config.base_url))?;
        client.models_list()?;
    } else if base_url_lower.contains("api.anthropic.com") {
        let client = Anthropic::new(api_key);
        client.models_list(1)?;
    } else {
        let client = OpenAI::new(api_key, Some(&config.base_url))?;
        client.models_list()?;
    }
    Ok(())
}

fn run_config_validate(quick: bool, verbose: bool) -> Result<(), ClickError> {
    click::echo_nl();
    click::secho("Validating configuration...", BLUE_BOLD);
    click::echo_nl();

    let mut manager = ConfigManager::new();

    // Step 1: the configuration file.
    if verbose {
        click::echo("[1/5] Checking configuration file...");
        click::echo(&format!(
            "      Path: {}",
            py::path::to_text(&manager.config_file_path())
        ));
    }

    if !manager.load()? {
        click::secho("✗ Configuration file not found", RED);
        click::echo_nl();
        click::echo("Error: Configuration is incomplete. Run 'codewiki config set --help' for setup instructions.");
        return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
    }

    if verbose {
        click::secho("      ✓ File exists", GREEN);
        click::secho("      ✓ Valid JSON format", GREEN);
    } else {
        click::secho("✓ Configuration file exists", GREEN);
    }

    // `load()` returned true: the configuration is there.
    let Some(config) = manager.get_config().cloned() else {
        return Err(raise(BuiltinError::AttributeError(
            "'NoneType' object has no attribute 'provider'".to_string(),
        )));
    };

    let caw_mode = is_caw_provider(&config.provider);
    let key_needed = needs_api_key(&config.provider);
    let url_needed = needs_base_url(&config.provider);
    let mut api_key: Option<String> = None;

    // Step 2: the API key (not for subscription providers and Vertex AI).
    if verbose {
        click::echo_nl();
        click::echo("[2/5] Checking API key...");
    }

    if !key_needed {
        let reason = if caw_mode {
            "subscription mode"
        } else {
            "Google credentials"
        };
        check_line(verbose, &format!("API key not required ({reason})"));
    } else {
        if verbose {
            let storage = if manager.keyring_available() {
                "system keychain"
            } else {
                "encrypted file"
            };
            click::echo(&format!("      Storage: {storage}"));
        }

        api_key = manager.get_api_key();
        let Some(key) = api_key.as_deref().filter(|k| !k.is_empty()) else {
            click::secho("✗ API key missing", RED);
            click::echo_nl();
            click::echo("Error: API key not set. Run 'codewiki config set --api-key <key>'");
            return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
        };

        if verbose {
            click::secho("      ✓ API key retrieved", GREEN);
            click::secho(
                &format!("      ✓ Length: {} characters", py::text::char_len(key)),
                GREEN,
            );
        } else {
            click::secho("✓ API key present (stored in keychain)", GREEN);
        }
    }

    // Step 3: the base URL (not for subscription and Google providers).
    if verbose {
        click::echo_nl();
        click::echo("[3/5] Checking base URL...");
    }

    if !url_needed {
        let reason = if caw_mode {
            "subscription mode"
        } else {
            "Google endpoint"
        };
        check_line(verbose, &format!("Base URL not required ({reason})"));
    } else {
        if verbose {
            click::echo(&format!("      URL: {}", config.base_url));
        }

        if config.base_url.is_empty() {
            click::secho("✗ Base URL not set", RED);
            return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
        }

        match validate_url(&config.base_url, false, true) {
            Ok(_) => {
                if verbose {
                    click::secho("      ✓ Valid HTTPS URL", GREEN);
                } else {
                    click::secho(&format!("✓ Base URL valid: {}", config.base_url), GREEN);
                }
            }
            Err(CodeWikiError::Configuration(message)) => {
                click::secho(&format!("✗ Invalid base URL: {message}"), RED);
                return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
            }
            Err(other) => return Err(raise(other)),
        }
    }

    // Step 4: the models.
    if verbose {
        click::echo_nl();
        click::echo("[4/5] Checking model configuration...");
        click::echo(&format!("      Main model: {}", config.main_model));
        if !caw_mode {
            click::echo(&format!("      Cluster model: {}", config.cluster_model));
            click::echo(&format!("      Fallback model: {}", config.fallback_model));
        }
    }

    if caw_mode {
        if config.main_model.is_empty() {
            click::secho("✗ Main model not configured", RED);
            return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
        }
        if verbose {
            click::secho("      ✓ Main model configured", GREEN);
        } else {
            click::secho(
                &format!("✓ Main model configured: {}", config.main_model),
                GREEN,
            );
        }
    } else {
        if config.main_model.is_empty()
            || config.cluster_model.is_empty()
            || config.fallback_model.is_empty()
        {
            click::secho("✗ Models not configured", RED);
            return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
        }

        if verbose {
            click::secho("      ✓ Models configured", GREEN);
        } else {
            click::secho(
                &format!("✓ Main model configured: {}", config.main_model),
                GREEN,
            );
            click::secho(
                &format!("✓ Cluster model configured: {}", config.cluster_model),
                GREEN,
            );
            click::secho(
                &format!("✓ Fallback model configured: {}", config.fallback_model),
                GREEN,
            );
        }

        if !is_top_tier_model(&config.cluster_model) {
            click::secho(
                "⚠️  Cluster model is not top-tier. Consider a Claude Sonnet/Opus, GPT-5 or Gemini 3 model.",
                YELLOW,
            );
        }
    }

    // Step 5: the CLI of a subscription provider, or one API request (unless --quick).
    if caw_mode {
        if verbose {
            click::echo_nl();
            click::echo("[5/5] Checking CLI availability...");
        }

        let cli_name = if config.provider == "claude-code" {
            "claude"
        } else {
            "codex"
        };
        let Some(cli_path) = py::fs::which(cli_name).filter(|p| !p.is_empty()) else {
            click::secho(&format!("✗ {cli_name} CLI not found in PATH"), RED);
            click::echo(&format!(
                "\nInstall the {cli_name} CLI and run '{cli_name} login' to authenticate, then re-run this command."
            ));
            return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
        };

        if verbose {
            click::secho(
                &format!("      ✓ {cli_name} CLI found at {cli_path}"),
                GREEN,
            );
            click::secho(
                &format!("      ↳ Ensure '{cli_name} login' has been run on this host."),
                CYAN,
            );
        } else {
            click::secho(
                &format!(
                    "✓ {cli_name} CLI available (run '{cli_name} login' if not yet authenticated)"
                ),
                GREEN,
            );
        }
    } else if is_google_provider(&config.provider) && !quick {
        if verbose {
            click::echo_nl();
            click::echo("[5/5] Testing Google API access...");
        }
        let key = if key_needed { api_key.as_deref() } else { None };
        match google_provider::check_access(
            &config.provider,
            key,
            &config.main_model,
            &config.google_project,
            &config.google_location,
        ) {
            Ok(()) => click::secho("✓ API connectivity test successful", GREEN),
            Err(e) => {
                click::secho("✗ API connectivity test failed", RED);
                if verbose {
                    click::echo(&format!("      Error: {e}"));
                }
                return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
            }
        }
    } else if !quick {
        if verbose {
            click::echo_nl();
            click::echo("[5/5] Testing API connectivity...");
            click::echo(&format!("      URL: {}", config.base_url));
        }

        match test_api_connectivity(&config, api_key.as_deref()) {
            Ok(()) => {
                if verbose {
                    click::secho("      ✓ API responded successfully", GREEN);
                } else {
                    click::secho("✓ API connectivity test successful", GREEN);
                }
            }
            Err(e) => {
                click::secho("✗ API connectivity test failed", RED);
                if verbose {
                    click::echo(&format!("      Error: {e}"));
                }
                return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
            }
        }
    }

    click::echo_nl();
    click::secho("✓ Configuration is valid!", GREEN_BOLD);
    click::echo_nl();
    Ok(())
}

/// `config agent [-i ..] [-e ..] [-f ..] [-t ..] [--instructions ..] [-l ..] [--clear]`.
pub fn config_agent() -> Command {
    Command::new("agent")
        .help(CONFIG_AGENT_HELP)
        .param(
            Opt::new(&["--include", "-i"])
                .ty(ParamType::String)
                .help("Comma-separated file patterns to include (e.g., '*.cs,*.py')"),
        )
        .param(
            Opt::new(&["--exclude", "-e"])
                .ty(ParamType::String)
                .help("Comma-separated patterns to exclude (e.g., '*Tests*,*Specs*')"),
        )
        .param(
            Opt::new(&["--focus", "-f"])
                .ty(ParamType::String)
                .help("Comma-separated modules/paths to focus on (e.g., 'src/core,src/api')"),
        )
        .param(
            Opt::new(&["--doc-type", "-t"])
                .ty(ParamType::choice(&["api", "architecture", "user-guide", "developer"], false))
                .help("Default type of documentation to generate"),
        )
        .param(
            Opt::new(&["--instructions"])
                .ty(ParamType::String)
                .help("Custom instructions for the documentation agent"),
        )
        .param(Opt::new(&["--language", "-l"]).ty(ParamType::String).help(
            "Default language of the generated documentation (e.g. 'ja', 'Japanese'); '' resets to English",
        ))
        .param(Opt::new(&["--clear"]).flag().help("Clear all agent instructions"))
        .callback(|_ctx, params| config_error_arms(run_config_agent(params), false))
}

/// `parse_patterns(x) if x else None`.
fn patterns_or_none(value: &str) -> Option<Vec<String>> {
    if value.is_empty() {
        None
    } else {
        Some(parse_patterns(value))
    }
}

fn run_config_agent(params: &Params) -> Result<(), ClickError> {
    let include = params.str("include");
    let exclude = params.str("exclude");
    let focus = params.str("focus");
    let doc_type = params.str("doc_type");
    let instructions = params.str("instructions");
    let language = params.str("language");
    let clear = params.flag("clear");

    let mut manager = ConfigManager::new();

    if !manager.load()? {
        click::secho_err("\n✗ Configuration not found.", RED);
        click::echo("\nPlease run 'codewiki config set' first to configure your API credentials.");
        return Err(ClickError::Exit(EXIT_CONFIG_ERROR));
    }

    // `load()` returned true: the configuration is there.
    let Some(config) = manager.get_config_mut() else {
        return Err(raise(BuiltinError::AttributeError(
            "'NoneType' object has no attribute 'agent_instructions'".to_string(),
        )));
    };

    if clear {
        config.agent_instructions = AgentInstructions::default();
        manager.save(SaveOptions::default())?;
        click::echo_nl();
        click::secho("✓ Agent instructions cleared", GREEN);
        click::echo_nl();
        return Ok(());
    }

    // With no option given, the current settings are shown.
    let any_given = truthy(include)
        || truthy(exclude)
        || truthy(focus)
        || truthy(doc_type)
        || truthy(instructions);
    if !any_given && language.is_none() {
        click::echo_nl();
        click::secho("Agent Instructions", BLUE_BOLD);
        click::echo(&"━".repeat(40));
        click::echo_nl();

        let agent = &config.agent_instructions;
        if !agent.is_empty() {
            echo_agent_patterns(agent);
            if let Some(custom) = agent
                .custom_instructions
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                click::echo(&format!("  Custom instructions: {custom}"));
            }
            if let Some(language) = agent.language.as_deref().filter(|s| !s.is_empty()) {
                click::echo(&format!("  Language:           {language}"));
            }
        } else {
            click::secho(
                "  No agent instructions configured (using defaults)",
                YELLOW,
            );
        }

        click::echo_nl();
        click::echo("Use 'codewiki config agent --help' for usage information.");
        click::echo_nl();
        return Ok(());
    }

    // Update the saved instructions in place.
    let current = &mut config.agent_instructions;
    if let Some(value) = include {
        current.include_patterns = patterns_or_none(value);
    }
    if let Some(value) = exclude {
        current.exclude_patterns = patterns_or_none(value);
    }
    if let Some(value) = focus {
        current.focus_modules = patterns_or_none(value);
    }
    if let Some(value) = doc_type {
        current.doc_type = Some(value.to_string()).filter(|s| !s.is_empty());
    }
    if let Some(value) = instructions {
        current.custom_instructions = Some(value.to_string()).filter(|s| !s.is_empty());
    }
    if let Some(value) = language {
        current.language = normalize_language(Some(value));
    }
    let language_now = current.language.clone();

    manager.save(SaveOptions::default())?;

    click::echo_nl();
    let lists = [
        ("Include patterns", include),
        ("Exclude patterns", exclude),
        ("Focus modules", focus),
    ];
    for (label, value) in lists {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            click::secho(
                &format!(
                    "✓ {label}: {}",
                    py::fmt::repr_str_list(&parse_patterns(value))
                ),
                GREEN,
            );
        }
    }
    if let Some(value) = doc_type.filter(|s| !s.is_empty()) {
        click::secho(&format!("✓ Doc type: {value}"), GREEN);
    }
    if truthy(instructions) {
        click::secho("✓ Custom instructions set", GREEN);
    }
    if language.is_some() {
        let shown = language_now
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("English (default)");
        click::secho(&format!("✓ Language: {shown}"), GREEN);
    }

    click::echo(&format!(
        "\n{}",
        click::style("Agent instructions updated successfully.", GREEN_BOLD)
    ));
    click::echo_nl();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_patterns_splits_strips_and_drops_empty() {
        assert_eq!(parse_patterns(""), Vec::<String>::new());
        assert_eq!(parse_patterns("*.cs"), vec!["*.cs"]);
        assert_eq!(parse_patterns(" *.cs , *.py ,, "), vec!["*.cs", "*.py"]);
        assert_eq!(parse_patterns(",,,"), Vec::<String>::new());
        assert_eq!(parse_patterns("  "), Vec::<String>::new());
        // Python's white space, also the non-ASCII kind.
        assert_eq!(
            parse_patterns("\u{a0}src/core\u{3000},\tsrc/api\n"),
            vec!["src/core", "src/api"]
        );
    }
}
