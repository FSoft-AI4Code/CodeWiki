//! The Rust twin of `probes/click/cli_mirror.py` (tests only): the cut-down copy of CodeWiki's command
//! tree the click probes drive. Every docstring, option and help text is the probe's; each callback
//! prints the values it got as the one JSON line the probe prints (`show`), then does what the probe's
//! body does.

use crate::deps::click::exceptions::ClickError;
use crate::deps::click::params::{Arg, Opt, Params};
use crate::deps::click::streams::{Capture, CaptureOptions};
use crate::deps::click::termui::{confirm, echo, secho, secho_err, Color, Style};
use crate::deps::click::types::{ParamType, Value};
use crate::py;
use crate::py::exceptions::{BaseError, BuiltinError};

use super::{Command, Group};

/// `VERSION` of the probe.
pub(crate) const VERSION: &str = "2.0.0";

/// What `run` of the probe takes besides the command line.
#[derive(Debug, Clone, Default)]
pub(crate) struct RunOptions {
    /// `input=`: what stdin gives.
    pub input: Option<String>,
    /// `columns=`: the text COLUMNS is set to (`str(columns)`); `None`: the probe's `80`.
    pub columns: Option<String>,
    /// `env=`: more variables for the call.
    pub env: Vec<(String, String)>,
    /// `tty=True`: both captured streams say they are terminals.
    pub tty: bool,
}

/// `_plain(value)` and `default=str` of the probe's `json.dumps`: a value as JSON.
fn plain(value: &Value) -> serde_json::Value {
    match value {
        Value::None => serde_json::Value::Null,
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::Int(n) => serde_json::Value::from(*n),
        Value::Float(x) => match serde_json::Number::from_f64(*x) {
            Some(n) if x.is_finite() => serde_json::Value::Number(n),
            _ => serde_json::Value::String(format!("float:{}", py::fmt::float_repr(*x))),
        },
        Value::Str(s) => serde_json::Value::String(s.clone()),
        Value::Path(p) => serde_json::Value::String(py::path::to_text(p)),
    }
}

/// `show(**params)`: the values as one JSON line, keys sorted.
fn show<'v>(values: impl IntoIterator<Item = (&'v str, serde_json::Value)>) {
    let map: serde_json::Map<String, serde_json::Value> = values
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    echo(&py::json::dumps(
        &serde_json::Value::Object(map),
        &py::json::DumpOptions::default().sorted(),
    ));
}

/// `show(**params)` of every parameter the callback got.
fn show_all(params: &Params) {
    show(params.iter().map(|(k, v)| (k, plain(v))));
}

/// `type(value).__name__` of a techdocs argument.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::None => "NoneType",
        Value::Bool(_) => "bool",
        Value::Int(_) => "int",
        Value::Float(_) => "float",
        Value::Str(_) => "str",
        Value::Path(_) => "PosixPath",
    }
}

/// `cli`: the root group, with `--version`, run with no subcommand too.
pub(crate) fn cli() -> Group {
    Group::new("cli")
        .invoke_without_command()
        .version_option(VERSION, "CodeWiki CLI")
        .help("\n    CodeWiki: repository-level documentation for large codebases.\n\n    AI agents write the documentation from your dependency graph. Supports\n    Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby,\n    Scala, Rust, Dart, Go, Zig, and Vue.\n    ")
        .callback(|ctx, _params| {
            ctx.ensure_object();
            if ctx.invoked_subcommand().is_none() {
                echo(&ctx.get_help());
                return Err(ctx.exit(0));
            }
            Ok(())
        })
        .command(version_command())
        .command(mcp_command())
        .add_command(config_group(), None)
        .add_command(generate_command(), Some("generate"))
        .add_command(techdocs_command(), Some("techdocs"))
}

/// `version`.
fn version_command() -> Command {
    Command::new("version")
        .help("Display version information.")
        .callback(|_ctx, _params| {
            echo(&format!("CodeWiki CLI v{VERSION}"));
            echo("Repository-level documentation for large codebases, written by AI agents");
            Ok(())
        })
}

/// `mcp`.
fn mcp_command() -> Command {
    Command::new("mcp")
        .help("Start CodeWiki as an MCP (Model Context Protocol) server.\n\n    Exposes documentation generation tools via MCP stdio transport.\n    Configure in your MCP client (Claude, Cursor, etc.) as:\n\n    \u{8}\n    {\n        \"mcpServers\": {\n            \"codewiki\": {\n                \"command\": \"codewiki\",\n                \"args\": [\"mcp\"]\n            }\n        }\n    }\n    ")
        .callback(|_ctx, _params| {
            echo("mcp");
            Ok(())
        })
}

/// `config`.
pub(crate) fn config_group() -> Group {
    Group::new("config")
        .help("Manage CodeWiki configuration (API credentials and settings).")
        .group(pricing_group())
        .command(config_set())
        .command(config_show())
        .command(config_validate())
}

/// `config pricing`.
fn pricing_group() -> Group {
    Group::new("pricing")
        .help("Manage API prices in USD per million tokens.")
        .command(pricing_set())
        .command(pricing_show())
        .command(pricing_remove())
}

/// `_pricing_provider(provider)`.
fn pricing_provider(provider: Option<&str>) -> Result<String, ClickError> {
    let provider = provider
        .filter(|p| !p.is_empty())
        .unwrap_or("openai-compatible");
    const SUPPORTED: &[&str] = &[
        "openai-compatible",
        "atlas-cloud",
        "anthropic",
        "bedrock",
        "azure-openai",
        "google",
        "google-vertex",
    ];
    if !SUPPORTED.contains(&provider) {
        return Err(ClickError::bad_parameter(
            "Choose an API provider; Claude Code and Codex use their provider cost results.",
            Some("--provider"),
        ));
    }
    Ok(provider.to_string())
}

/// `config pricing set`.
fn pricing_set() -> Command {
    Command::new("set")
        .help("Set rates for MODEL. Explicit zero rates are supported.")
        .param(Arg::new("model"))
        .param(
            Opt::new(&["--input", "input_rate"])
                .ty(ParamType::Float)
                .required()
                .help("USD per million input tokens."),
        )
        .param(
            Opt::new(&["--output", "output_rate"])
                .ty(ParamType::Float)
                .required()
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
        .callback(|_ctx, p| {
            let provider = pricing_provider(p.str("provider"))?;
            let model = p.str("model").expect("a required argument is never None");
            let input_rate = p
                .float("input_rate")
                .expect("a required option is never None");
            if input_rate < 0.0 {
                return Err(ClickError::exception(format!(
                    "pricing.{provider}.{model}.input must be a non-negative number"
                )));
            }
            show([
                ("model", plain(p.get("model"))),
                ("input_rate", plain(p.get("input_rate"))),
                ("output_rate", plain(p.get("output_rate"))),
                ("cache_read", plain(p.get("cache_read"))),
                ("cache_write", plain(p.get("cache_write"))),
                ("provider", serde_json::Value::String(provider.clone())),
            ]);
            echo(&format!(
                "API pricing saved for {provider}/{model} (USD per million tokens)."
            ));
            Ok(())
        })
}

/// `config pricing show`.
fn pricing_show() -> Command {
    Command::new("show")
        .help("Show configured rates for all API providers.")
        .param(Opt::new(&["--json", "output_json"]).flag())
        .callback(|_ctx, p| {
            show_all(p);
            Ok(())
        })
}

/// `config pricing remove`.
fn pricing_remove() -> Command {
    Command::new("remove")
        .help("Remove configured rates for MODEL.")
        .param(Arg::new("model"))
        .param(Opt::new(&["--provider"]).help("Defaults to the active API provider."))
        .callback(|_ctx, p| {
            let provider = pricing_provider(p.str("provider"))?;
            let model = p.str("model").expect("a required argument is never None");
            if model == "missing" {
                return Err(ClickError::exception(format!(
                    "No price configured for {provider}/{model}"
                )));
            }
            echo(&format!("API pricing removed for {provider}/{model}."));
            Ok(())
        })
}

/// `config set`.
pub(crate) fn config_set() -> Command {
    Command::new("set")
        .help("\n    Set configuration values for CodeWiki.\n    \n    API keys are stored securely in your system keychain:\n      • macOS: Keychain Access\n      • Windows: Credential Manager  \n      • Linux: Secret Service (GNOME Keyring, KWallet)\n    \n    Examples:\n\n    \u{8}\n    # Set all configuration (API mode)\n    $ codewiki config set --api-key sk-abc123 --base-url https://api.anthropic.com \\\n        --main-model claude-sonnet-4 --cluster-model claude-sonnet-4 --fallback-model glm-4p5\n\n    \u{8}\n    # Atlas Cloud (OpenAI-compatible) — base URL auto-set,\n    # API key read from ATLASCLOUD_API_KEY if --api-key is omitted\n    $ codewiki config set --provider atlas-cloud --main-model <atlas-model> --cluster-model <atlas-model>\n\n    \u{8}\n    # Update only API key\n    $ codewiki config set --api-key sk-new-key\n    ")
        .param(Opt::new(&["--api-key"]).help("LLM API key (stored securely in system keychain)"))
        .param(Opt::new(&["--base-url"]).help("LLM API base URL (e.g., https://api.anthropic.com)"))
        .param(Opt::new(&["--max-tokens"]).ty(ParamType::Int).help("Maximum tokens for LLM response (default: 32768)"))
        .param(Opt::new(&["--min-token-per-module"]).ty(ParamType::int_range_min(1)).help("Minimum code tokens per standalone module (default: 1000)"))
        .param(Opt::new(&["--max-token-per-leaf-module"]).ty(ParamType::Int).help("Base code-token threshold to allow delegation (default: 16000)"))
        .param(Opt::new(&["--provider"]).ty(ParamType::choice(&["openai-compatible", "atlas-cloud", "anthropic", "bedrock", "azure-openai", "claude-code", "codex", "google", "google-vertex"], false)).help("LLM provider type (default: openai-compatible). Use 'atlas-cloud' for Atlas Cloud (base URL auto-set; reads ATLASCLOUD_API_KEY). Use 'google' for the Gemini API (reads GEMINI_API_KEY / GOOGLE_API_KEY) or 'google-vertex' for Vertex AI with Google credentials (no API key). Use 'claude-code' or 'codex' to run on a CLI subscription instead of an API key."))
        .param(Opt::new(&["--google-location"]).help("Vertex AI location for google-vertex, e.g. global, eu, us (default: GOOGLE_CLOUD_LOCATION, else global)"))
        .param(Opt::new(&["--use-gitignore/--no-gitignore"]).help("Apply Git ignore rules during repository analysis (default: enabled)"))
        .param(Opt::new(&["--prompt-caching/--no-prompt-caching"]).help("Add prompt-cache breakpoints to agentic LLM calls; auto-falls back to normal calls if the provider rejects them (default: enabled)"))
        .callback(|_ctx, p| {
            show_all(p);
            Ok(())
        })
}

/// `config show`.
pub(crate) fn config_show() -> Command {
    Command::new("show")
        .help("\n    Display current configuration.\n\n    API keys are masked for security (showing only first and last 4 characters).\n\n    Examples:\n\n    \u{8}\n    # Display configuration\n    $ codewiki config show\n\n    \u{8}\n    # Display as JSON\n    $ codewiki config show --json\n    ")
        .param(Opt::new(&["--json", "output_json"]).flag().help("Output in JSON format"))
        .callback(|_ctx, p| {
            show_all(p);
            Ok(())
        })
}

/// `config validate`.
pub(crate) fn config_validate() -> Command {
    Command::new("validate")
        .help("\n    Validate configuration and test LLM API connectivity.\n\n    Checks:\n      • Configuration file exists and is valid\n      • API key is present\n      • API settings are correctly formatted\n      • (Optional) API connectivity test\n\n    Examples:\n\n    \u{8}\n    # Full validation with API test\n    $ codewiki config validate\n\n    \u{8}\n    # Quick validation (config only)\n    $ codewiki config validate --quick\n    ")
        .param(Opt::new(&["--quick"]).flag().help("Skip API connectivity test"))
        .param(Opt::new(&["--verbose", "-v"]).flag().help("Show detailed validation steps"))
        .callback(|_ctx, p| {
            show([("quick", plain(p.get("quick"))), ("verbose", plain(p.get("verbose")))]);
            if p.flag("quick") {
                secho("✓ Configuration is valid!", Style::fg(Color::Green).bold());
                return Ok(());
            }
            secho_err("✗ Configuration file not found", Style::fg(Color::Red));
            Err(ClickError::Exit(2))
        })
}

/// `generate`.
pub(crate) fn generate_command() -> Command {
    Command::new("generate")
        .help("\n    Generate comprehensive documentation for a code repository.\n\n    Analyzes the current repository and generates documentation using LLM-powered\n    analysis. Documentation is output to ./docs/ by default.\n\n    Examples:\n\n    \u{8}\n    # Basic generation\n    $ codewiki generate\n\n    \u{8}\n    # C# project: only .cs files, exclude tests\n    $ codewiki generate --include \"*.cs\" --exclude \"*Tests*,*Specs*\"\n\n    \u{8}\n    # Set all max token limits\n    $ codewiki generate --max-tokens 32768 --max-token-per-module 40000 --max-token-per-leaf-module 20000\n\n    \u{8}\n    # Use other models for this generation\n    $ codewiki generate --main-model claude-haiku-5-5 --cluster-model claude-haiku-5-5\n    ")
        .param(Opt::new(&["--output", "-o"]).ty(ParamType::Path { file_okay: true, dir_okay: true, as_path: false }).default("docs").help("Output directory for generated documentation (default: ./docs)"))
        .param(Opt::new(&["--create-branch"]).flag().help("Create a new git branch for documentation changes"))
        .param(Opt::new(&["--techdocs-dir"]).ty(ParamType::Path { file_okay: false, dir_okay: true, as_path: false }).default("techdocs").show_default().help("Where --techdocs writes the TechDocs project (outside the --output directory)"))
        .param(Opt::new(&["--include", "-i"]).help("Comma-separated file patterns to include (e.g., '*.cs,*.py'). Overrides defaults."))
        .param(Opt::new(&["--doc-type", "-t"]).ty(ParamType::choice(&["api", "architecture", "user-guide", "developer"], false)).help("Type of documentation to generate"))
        .param(Opt::new(&["--language", "-l"]).help("Language of the generated documentation, as a code or name (e.g. 'ja', 'Japanese', 'vi'). Filenames and module names stay ASCII. Default: English, or the language stored in metadata.json when used with --update"))
        .param(Opt::new(&["--use-gitignore/--no-gitignore"]).help("Apply Git ignore rules during analysis (default: enabled)"))
        .param(Opt::new(&["--verbose", "-v"]).flag().help("Show detailed progress and debug information"))
        .param(Opt::new(&["--max-tokens"]).ty(ParamType::Int).help("Maximum tokens for LLM response (overrides config)"))
        .param(Opt::new(&["--min-token-per-module"]).ty(ParamType::int_range_min(1)).help("Minimum code tokens per standalone module (default: 1000)"))
        .param(Opt::new(&["--agent-retries"]).ty(ParamType::int_range_min(0)).help("Retries for a failing agent tool call (overrides config)"))
        .param(Opt::new(&["--main-model"]).help("Model for documentation agents (overrides config)"))
        .param(Opt::new(&["--artifacts/--no-artifacts"]).default(true).help("Document build, CI, container, packaging, manifest, config, schema and script files as part of the dependency graph (default: enabled)"))
        .param(Opt::new(&["--artifact-token-budget"]).ty(ParamType::Int).default(200_000).show_default().help("Total token budget for artifact file contents added to the graph"))
        .param(Opt::new(&["--update"]).flag().help("Incremental update: only regenerate modules affected by changes since last generation"))
        .param(Opt::new(&["--update-rung"]).ty(ParamType::choice(&["0", "1", "2", "3", "3b"], true)).default("3").show_default().help("Incremental updater variant used with --update. 0 = legacy file-level invalidation; 1-3 = component-level updater ablation rungs; 3b = rung 3 with 2 hops."))
        .param(Opt::new(&["--tau-ren"]).ty(ParamType::Float).help("Rename similarity threshold (default 0.95)."))
        .param(Opt::new(&["--k-hop"]).ty(ParamType::Int).help("Dependency hops followed for Up (default 1)."))
        .param(Opt::new(&["--no-ownership-closure"]).flag().default(false).help("Do not give changed components that no module tracks an effective owner by the placement rules; such changes then reach no page (default: give one)."))
        .param(Opt::new(&["--compare-to"]).help("Commit hash to compare against for incremental updates (overrides stored commit in metadata.json)"))
        .callback(|_ctx, p| {
            show_all(p);
            compare_to(p.str("compare_to"))
        })
}

/// The `--compare-to` cases of the probe's `generate`: `confirm`, `interrupt`, `boom`, `exit3`.
pub(crate) fn compare_to(case: Option<&str>) -> Result<(), ClickError> {
    match case {
        Some("confirm") => {
            // the call site: stop unless the user agrees to overwrite existing docs
            if !confirm("\ndocs already contains documentation. Overwrite?", true)? {
                echo("Generation cancelled by user.");
                return Err(ClickError::Exit(0));
            }
            echo("overwriting");
            Ok(())
        }
        Some("interrupt") => Err(ClickError::Base(
            BaseError::KeyboardInterrupt(String::new()),
        )),
        Some("boom") => Err(ClickError::other(BuiltinError::RuntimeError(
            "boom".to_string(),
        ))),
        Some("exit3") => Err(ClickError::Exit(3)),
        _ => Ok(()),
    }
}

/// `techdocs`.
pub(crate) fn techdocs_command() -> Command {
    Command::new("techdocs")
        .help("Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n\n    Reads the pages in DOCS_DIR (default: ./docs) and writes mkdocs.yml and\n    docs/ to OUT_DIR (default: ./techdocs). No LLM is called, so run it again\n    after every `codewiki generate --update`. The source docs are not changed.\n\n    \u{8}\n    Examples:\n      $ codewiki techdocs\n      $ codewiki techdocs docs techdocs --site-name \"Payments API\"\n    ")
        .param(Arg::new("docs_dir").ty(ParamType::Path { file_okay: false, dir_okay: true, as_path: true }).default("docs"))
        .param(Arg::new("out_dir").ty(ParamType::Path { file_okay: false, dir_okay: true, as_path: true }).default("techdocs"))
        .param(Opt::new(&["--site-name"]).help("Site name (default: repository folder name)"))
        .param(Opt::new(&["--repo-url"]).help("https repository URL (default: git origin)"))
        .param(Opt::new(&["--source-url-template"]).help("Source link format with {repo}, {ref} and {path}, e.g. for Bitbucket Server: 'https://bb.example.com/projects/P/repos/R/browse/{path}?at={ref}'. GitHub, GitLab and bitbucket.org are detected automatically."))
        .callback(|_ctx, p| {
            show([
                ("docs_dir", plain(p.get("docs_dir"))),
                ("out_dir", plain(p.get("out_dir"))),
                ("site_name", plain(p.get("site_name"))),
                ("repo_url", plain(p.get("repo_url"))),
                ("source_url_template", plain(p.get("source_url_template"))),
                ("docs_dir_type", serde_json::Value::String(type_name(p.get("docs_dir")).to_string())),
            ]);
            Ok(())
        })
}

/// What `run` of the probe gives: the exit code (None when an exception left click), stdout, stderr,
/// and the exception as `"<class>: <text>"`.
pub(crate) type RunOutcome = (Option<i32>, String, String, Option<String>);

/// `run(args, command, prog_name, input, columns, env, tty)` of the probe: `command` in click's
/// standalone mode with stdin, stdout and stderr captured and the environment of the probe
/// (COLUMNS=80 unless `columns` says otherwise), for this call only.
pub(crate) fn run(
    command: &Command,
    args: &[String],
    prog_name: &str,
    options: &RunOptions,
) -> RunOutcome {
    let _env = py::env::isolate();
    py::env::set("COLUMNS", "80");
    for (name, value) in &options.env {
        py::env::set(name, value);
    }
    if let Some(columns) = &options.columns {
        py::env::set("COLUMNS", columns);
    }
    let capture = Capture::start(CaptureOptions {
        input: Some(options.input.clone().unwrap_or_default()),
        tty: options.tty,
        echo_input: false,
        forced_width: None,
    });
    let result = command.main_standalone(args, prog_name);
    let (stdout, stderr) = (capture.stdout(), capture.stderr());
    drop(capture);
    match result {
        Ok(code) => (Some(code), stdout, stderr, None),
        Err(error) => {
            let text = format!(
                "{}: {}",
                py::exceptions::PyException::class_name(&error),
                error
            );
            (None, stdout, stderr, Some(text))
        }
    }
}
