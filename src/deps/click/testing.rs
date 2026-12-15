//! click's `testing.py`: CliRunner and its result.
//!
//! `CliRunner().invoke(cli, args)` runs a command as the root on the calling thread, with stdin, stdout
//! and stderr captured (never a terminal, so colours are stripped), the help 80 columns wide whatever
//! COLUMNS says, the text given as `input` echoed after a prompt, and the `env` of the call set for it
//! and put back after. An error click does not know is kept in the result, with nothing printed.
use super::commands::Command;
use super::exceptions::ClickError;
use crate::py;
use crate::py::exceptions::{AnyError, BaseError};

pub use super::streams::{Capture, CaptureOptions};

/// click's `FORCED_WIDTH` while a CliRunner runs a command.
const RUNNER_WIDTH: usize = 80;

/// `click.testing.CliRunner()`.
#[derive(Debug, Clone, Default)]
pub struct CliRunner {}

impl CliRunner {
    pub fn new() -> CliRunner {
        CliRunner {}
    }

    /// `runner.invoke(command, args)`.
    pub fn invoke(&self, command: &Command, args: &[&str]) -> RunResult {
        self.invoke_with(command, args, &InvokeOptions::default())
    }

    /// `runner.invoke(command, args, input=.., env=.., prog_name=..)`.
    pub fn invoke_with(
        &self,
        command: &Command,
        args: &[&str],
        options: &InvokeOptions,
    ) -> RunResult {
        // `isolated()`: the environment first (put back when the guard drops, also on a panic) ...
        let _env = EnvRestore::apply(&options.env);
        // ... then the streams: stdin from `input`, stdout and stderr captured.
        let capture = Capture::start(CaptureOptions {
            input: Some(options.input.clone().unwrap_or_default()),
            tty: false,
            echo_input: true,
            forced_width: Some(RUNNER_WIDTH),
        });
        let prog_name = match &options.prog_name {
            Some(name) => name.clone(),
            None => default_prog_name(command),
        };
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let outcome = command.main_standalone(&args, &prog_name);
        let (stdout, stderr, output) = (capture.stdout(), capture.stderr(), capture.output());
        drop(capture);

        let (exit_code, exception) = match outcome {
            Ok(code) => exit_result(code),
            // `except SystemExit` (main_standalone gives it as a code; this arm is for completeness)
            Err(ClickError::Exit(code)) => exit_result(code),
            // `except Exception as e`: exit code 1, the error kept
            Err(ClickError::Other(error)) => (1, Some(RunException::Exception(error))),
            // a CancelledError that left the command (Python's runner lets it pass to the test)
            Err(ClickError::Base(base)) => (1, Some(RunException::Base(base))),
            Err(other) => (1, Some(RunException::Exception(Box::new(other)))),
        };
        RunResult {
            exit_code,
            output,
            stdout,
            stderr,
            exception,
        }
    }
}

/// `get_default_prog_name(cli)`: `cli.name or "root"`.
fn default_prog_name(command: &Command) -> String {
    let name = command.name();
    if name.is_empty() {
        "root".to_string()
    } else {
        name.to_string()
    }
}

/// `except SystemExit as e`: code 0 is no exception; any other code is kept as `SystemExit(code)`.
fn exit_result(code: i32) -> (i32, Option<RunException>) {
    if code == 0 {
        (0, None)
    } else {
        (code, Some(RunException::SystemExit(code)))
    }
}

/// The `env=` of one call: each variable as it was before, put back on drop (`isolated()`'s
/// `finally`): a variable that was not there is removed again.
struct EnvRestore {
    saved: Vec<(String, Option<String>)>,
}

impl EnvRestore {
    fn apply(env: &[(String, Option<String>)]) -> EnvRestore {
        let mut saved = Vec::with_capacity(env.len());
        for (name, value) in env {
            saved.push((name.clone(), py::env::var(name)));
            match value {
                Some(value) => py::env::set(name, value),
                None => py::env::remove(name),
            }
        }
        EnvRestore { saved }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (name, value) in self.saved.iter() {
            match value {
                Some(value) => py::env::set(name, value),
                None => py::env::remove(name),
            }
        }
    }
}

/// The keyword arguments of `invoke`.
#[derive(Debug, Clone, Default)]
pub struct InvokeOptions {
    /// `input=`: the text stdin gives; each line read by a prompt is echoed after it. `None`: empty.
    pub input: Option<String>,
    /// `env=`: set for the call and put back after (through `py::env`); `None` removes the variable.
    pub env: Vec<(String, Option<String>)>,
    /// `prog_name=`: `None` is the command's name.
    pub prog_name: Option<String>,
}

/// `click.testing.Result`.
#[derive(Debug)]
pub struct RunResult {
    pub exit_code: i32,
    /// stdout and stderr together, in the order written.
    pub output: String,
    pub stdout: String,
    pub stderr: String,
    /// None for exit code 0. `SystemExit(n)` for every end click handled with a code that is not 0;
    /// the error itself for one click does not know (exit code 1, nothing printed).
    pub exception: Option<RunException>,
}

/// `result.exception`.
#[derive(Debug)]
pub enum RunException {
    SystemExit(i32),
    Exception(AnyError),
    /// A CancelledError that left the command as a value (Python's runner lets it pass to the test).
    Base(BaseError),
}

impl RunException {
    /// `type(e).__name__`: `SystemExit`, or the class of what it holds.
    pub fn class_name(&self) -> &str {
        match self {
            RunException::SystemExit(_) => "SystemExit",
            RunException::Exception(error) => error.class_name(),
            RunException::Base(base) => base.class_name(),
        }
    }
}

/// `str(e)`: the code, or the text of what it holds.
impl std::fmt::Display for RunException {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunException::SystemExit(code) => write!(f, "{code}"),
            RunException::Exception(error) => write!(f, "{error}"),
            RunException::Base(base) => write!(f, "{base}"),
        }
    }
}

#[cfg(test)]
mod tests {
    //! p11 (`click.testing.CliRunner` as the tests use it) on the Rust twin of `cli_mirror.py`, each
    //! case compared with what click 8.2.1 gave (`P11_CLI_RUNNER`, copied from `recorded.json`).

    use super::{CliRunner, InvokeOptions, RunException, RunResult};
    use crate::deps::click::commands::test_mirror;
    use crate::deps::click::commands::Command;
    use crate::py;
    use serde_json::{json, Value as Json};

    /// `run_runner(args, command, prog_name, input, env)` of the probe: the dict it returns.
    fn run_runner(
        args: &[&str],
        command: &Command,
        prog_name: Option<&str>,
        input: Option<&str>,
        env: &[(&str, &str)],
    ) -> Json {
        let options = InvokeOptions {
            input: input.map(str::to_string),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), Some(v.to_string())))
                .collect(),
            prog_name: prog_name.map(str::to_string),
        };
        let result = CliRunner::new().invoke_with(command, args, &options);
        as_json(args, &result)
    }

    fn as_json(args: &[&str], result: &RunResult) -> Json {
        let exception = result
            .exception
            .as_ref()
            .map(|e| format!("{}: {}", e.class_name(), e));
        json!({
            "args": args,
            "exit_code": result.exit_code,
            "stdout": result.stdout,
            "stderr": result.stderr,
            "output": result.output,
            "exception": exception,
        })
    }

    /// `short(r, lines)` of the probe.
    fn short(r: Json, lines: usize) -> Json {
        let cut = |text: &Json| -> Json {
            let text = text.as_str().expect("a text");
            Json::from(text.split('\n').take(lines).collect::<Vec<_>>())
        };
        json!({"exit_code": r["exit_code"], "exception": r["exception"], "output": cut(&r["output"]),
               "stderr": cut(&r["stderr"])})
    }

    fn cli() -> Command {
        test_mirror::cli().into()
    }

    /// `run_runner(args)` with the probe's defaults: `cli`, prog_name `codewiki`.
    fn run_default(args: &[&str]) -> Json {
        run_runner(args, &cli(), Some("codewiki"), None, &[])
    }

    #[test]
    fn runner_results_match_recorded() {
        let mut cases: Vec<(String, Json)> = Vec::new();
        let mut emit = |case: &str, value: Json| cases.push((case.to_string(), value));
        let root = cli();
        let config: Command = test_mirror::config_group().into();

        emit(
            "invoke(cli, ['version'])",
            short(run_runner(&["version"], &root, None, None, &[]), 6),
        );
        emit(
            "invoke(cli, [])",
            short(run_runner(&[], &root, None, None, &[]), 8),
        );
        emit(
            "invoke(cli, ['generate', '--help'])",
            short(
                run_runner(&["generate", "--help"], &root, None, None, &[]),
                6,
            ),
        );
        emit(
            "invoke(cli, ['config', 'set', '--help'])",
            short(
                run_runner(&["config", "set", "--help"], &root, None, None, &[]),
                6,
            ),
        );
        emit(
            "invoke(config_group, ['pricing', 'show', '--json'])",
            short(
                run_runner(&["pricing", "show", "--json"], &config, None, None, &[]),
                6,
            ),
        );
        emit(
            "invoke(config_group, ['pricing', 'remove', 'missing'])",
            short(
                run_runner(&["pricing", "remove", "missing"], &config, None, None, &[]),
                6,
            ),
        );
        emit("invoke(config_group, ['pricing', 'set', 'main', '--input', '1', '--output', '2', '--provider', 'codex'])",
             short(run_runner(&["pricing", "set", "main", "--input", "1", "--output", "2", "--provider", "codex"],
                              &config, None, None, &[]), 6));
        let config_set = test_mirror::config_set();
        emit(
            "invoke(config_set, ['--min-token-per-module', '2000'])",
            short(
                run_runner(
                    &["--min-token-per-module", "2000"],
                    &config_set,
                    None,
                    None,
                    &[],
                ),
                6,
            ),
        );
        emit(
            "invoke(config_set, ['--min-token-per-module', '0'])",
            short(
                run_runner(
                    &["--min-token-per-module", "0"],
                    &config_set,
                    None,
                    None,
                    &[],
                ),
                6,
            ),
        );
        emit(
            "invoke(generate_command, ['--min-token-per-module', '0'])",
            short(
                run_runner(
                    &["--min-token-per-module", "0"],
                    &test_mirror::generate_command(),
                    None,
                    None,
                    &[],
                ),
                6,
            ),
        );
        emit(
            "invoke(config_show)",
            short(
                run_runner(&[], &test_mirror::config_show(), None, None, &[]),
                6,
            ),
        );
        emit(
            "invoke(techdocs_command, ['docs', 'out'])",
            short(
                run_runner(
                    &["docs", "out"],
                    &test_mirror::techdocs_command(),
                    None,
                    None,
                    &[],
                ),
                6,
            ),
        );

        emit(
            "invoke(cli, ['--help']) whole",
            run_runner(&["--help"], &root, None, None, &[]),
        );
        emit(
            "invoke(cli, ['config', 'validate', '--help'], env COLUMNS=40) whole",
            run_runner(
                &["config", "validate", "--help"],
                &root,
                None,
                None,
                &[("COLUMNS", "40")],
            ),
        );

        emit(
            "sys.exit(2) after writing to both streams",
            run_default(&["config", "validate"]),
        );
        emit(
            "styled output is stripped",
            run_default(&["config", "validate", "--quick"]),
        );
        emit(
            "sys.exit(3)",
            short(run_default(&["generate", "--compare-to", "exit3"]), 1),
        );
        emit(
            "KeyboardInterrupt in a callback",
            short(run_default(&["generate", "--compare-to", "interrupt"]), 4),
        );
        emit(
            "RuntimeError in a callback",
            short(run_default(&["generate", "--compare-to", "boom"]), 4),
        );
        emit("usage error", run_default(&["generate", "--bogus"]));
        emit(
            "group without subcommand",
            short(run_default(&["config"]), 3),
        );

        for answer in ["y\n", "n\n", "\n", "", "what\nn\n"] {
            let r = run_runner(
                &["generate", "--compare-to", "confirm"],
                &root,
                Some("codewiki"),
                Some(answer),
                &[],
            );
            let stdout = r["stdout"].as_str().expect("a text");
            let after = stdout.split_once('\n').map(|(_, rest)| rest).unwrap_or("");
            emit(
                &format!("confirm with input {}", py::fmt::repr_str(answer)),
                json!({"exit_code": r["exit_code"], "exception": r["exception"], "stderr": r["stderr"],
                        "stdout_after_values": after}),
            );
        }

        let recorded: Vec<(String, Json)> = P11_CLI_RUNNER
            .lines()
            .map(|line| {
                let record: Json = serde_json::from_str(line).expect("a recorded line is JSON");
                (
                    record["case"].as_str().expect("a case").to_string(),
                    record["result"].clone(),
                )
            })
            .collect();
        assert_eq!(cases.len(), recorded.len(), "one case per recorded line");
        let mut failures = Vec::new();
        for ((case, got), (recorded_case, expected)) in cases.iter().zip(recorded.iter()) {
            assert_eq!(
                case, recorded_case,
                "the cases are taken in the probe's order"
            );
            if got != expected {
                failures.push(format!("{case}\n  got:      {got}\n  expected: {expected}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} case(s) differ:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// A command that prints the two variables the env test sets, then ends as `end` says.
    fn env_command(fail: bool) -> Command {
        Command::new("envcheck").callback(move |_ctx, _p| {
            let show = |name: &str| py::env::var(name).unwrap_or_else(|| "<unset>".to_string());
            crate::deps::click::echo(&format!(
                "A={} B={}",
                show("CODEWIKI_RUNNER_TEST_A"),
                show("CODEWIKI_RUNNER_TEST_B")
            ));
            if fail {
                return Err(crate::deps::click::ClickError::other(
                    py::exceptions::BuiltinError::RuntimeError("boom".to_string()),
                ));
            }
            Ok(())
        })
    }

    #[test]
    fn runner_sets_and_restores_env() {
        let _env = py::env::isolate();
        py::env::remove("CODEWIKI_RUNNER_TEST_A");
        py::env::set("CODEWIKI_RUNNER_TEST_B", "before");
        let options = InvokeOptions {
            env: vec![
                (
                    "CODEWIKI_RUNNER_TEST_A".to_string(),
                    Some("set".to_string()),
                ),
                ("CODEWIKI_RUNNER_TEST_B".to_string(), None),
            ],
            ..InvokeOptions::default()
        };
        for fail in [false, true] {
            let result = CliRunner::new().invoke_with(&env_command(fail), &[], &options);
            assert_eq!(result.stdout, "A=set B=<unset>\n");
            assert_eq!(result.output, "A=set B=<unset>\n");
            assert_eq!(result.stderr, "");
            // put back as it was, also after a command that failed
            assert_eq!(py::env::var("CODEWIKI_RUNNER_TEST_A"), None);
            assert_eq!(
                py::env::var("CODEWIKI_RUNNER_TEST_B").as_deref(),
                Some("before")
            );
            if fail {
                assert_eq!(result.exit_code, 1);
                let exception = result.exception.expect("the error is kept");
                assert!(matches!(exception, RunException::Exception(_)));
                assert_eq!(
                    format!("{}: {}", exception.class_name(), exception),
                    "RuntimeError: boom"
                );
            } else {
                assert_eq!(result.exit_code, 0);
                assert!(result.exception.is_none());
            }
        }
    }

    #[test]
    fn runner_keeps_cancelled_error_and_names_root() {
        let command = Command::new("").callback(|_ctx, _p| {
            Err(crate::deps::click::ClickError::Base(
                py::exceptions::BaseError::CancelledError("stop".to_string()),
            ))
        });
        let result = CliRunner::new().invoke(&command, &[]);
        assert_eq!(result.exit_code, 1);
        assert_eq!(result.output, "");
        let exception = result.exception.expect("the error is kept");
        assert!(matches!(exception, RunException::Base(_)));
        assert_eq!(
            format!("{}: {}", exception.class_name(), exception),
            "CancelledError: stop"
        );

        // a command with no name is run as `root`
        let result = CliRunner::new().invoke(&Command::new(""), &["--bogus"]);
        assert_eq!(result.exit_code, 2);
        assert!(
            result.stderr.starts_with("Usage: root [OPTIONS]\n"),
            "{}",
            result.stderr
        );
        assert_eq!(
            result.exception.map(|e| e.to_string()),
            Some("2".to_string())
        );
    }

    /// `p11_cli_runner.py`: the stdout of the probe as recorded on click 8.2.1.
    const P11_CLI_RUNNER: &str = r####"{"case": "invoke(cli, ['version'])", "result": {"exception": null, "exit_code": 0, "output": ["CodeWiki CLI v2.0.0", "Repository-level documentation for large codebases, written by AI agents", ""], "stderr": [""]}}
{"case": "invoke(cli, [])", "result": {"exception": null, "exit_code": 0, "output": ["Usage: cli [OPTIONS] COMMAND [ARGS]...", "", "  CodeWiki: repository-level documentation for large codebases.", "", "  AI agents write the documentation from your dependency graph. Supports Python,", "  Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala, Rust,", "  Dart, Go, Zig, and Vue.", ""], "stderr": [""]}}
{"case": "invoke(cli, ['generate', '--help'])", "result": {"exception": null, "exit_code": 0, "output": ["Usage: cli generate [OPTIONS]", "", "  Generate comprehensive documentation for a code repository.", "", "  Analyzes the current repository and generates documentation using LLM-powered", "  analysis. Documentation is output to ./docs/ by default."], "stderr": [""]}}
{"case": "invoke(cli, ['config', 'set', '--help'])", "result": {"exception": null, "exit_code": 0, "output": ["Usage: cli config set [OPTIONS]", "", "  Set configuration values for CodeWiki.", "", "  API keys are stored securely in your system keychain:   \u2022 macOS: Keychain", "  Access   \u2022 Windows: Credential Manager     \u2022 Linux: Secret Service (GNOME"], "stderr": [""]}}
{"case": "invoke(config_group, ['pricing', 'show', '--json'])", "result": {"exception": null, "exit_code": 0, "output": ["{\"output_json\": true}", ""], "stderr": [""]}}
{"case": "invoke(config_group, ['pricing', 'remove', 'missing'])", "result": {"exception": "SystemExit: 1", "exit_code": 1, "output": ["Error: No price configured for openai-compatible/missing", ""], "stderr": ["Error: No price configured for openai-compatible/missing", ""]}}
{"case": "invoke(config_group, ['pricing', 'set', 'main', '--input', '1', '--output', '2', '--provider', 'codex'])", "result": {"exception": "SystemExit: 2", "exit_code": 2, "output": ["Usage: config pricing set [OPTIONS] MODEL", "Try 'config pricing set --help' for help.", "", "Error: Invalid value for --provider: Choose an API provider; Claude Code and Codex use their provider cost results.", ""], "stderr": ["Usage: config pricing set [OPTIONS] MODEL", "Try 'config pricing set --help' for help.", "", "Error: Invalid value for --provider: Choose an API provider; Claude Code and Codex use their provider cost results.", ""]}}
{"case": "invoke(config_set, ['--min-token-per-module', '2000'])", "result": {"exception": null, "exit_code": 0, "output": ["{\"api_key\": null, \"base_url\": null, \"google_location\": null, \"max_token_per_leaf_module\": null, \"max_tokens\": null, \"min_token_per_module\": 2000, \"prompt_caching\": null, \"provider\": null, \"use_gitignore\": null}", ""], "stderr": [""]}}
{"case": "invoke(config_set, ['--min-token-per-module', '0'])", "result": {"exception": "SystemExit: 2", "exit_code": 2, "output": ["Usage: set [OPTIONS]", "Try 'set --help' for help.", "", "Error: Invalid value for '--min-token-per-module': 0 is not in the range x>=1.", ""], "stderr": ["Usage: set [OPTIONS]", "Try 'set --help' for help.", "", "Error: Invalid value for '--min-token-per-module': 0 is not in the range x>=1.", ""]}}
{"case": "invoke(generate_command, ['--min-token-per-module', '0'])", "result": {"exception": "SystemExit: 2", "exit_code": 2, "output": ["Usage: generate [OPTIONS]", "Try 'generate --help' for help.", "", "Error: Invalid value for '--min-token-per-module': 0 is not in the range x>=1.", ""], "stderr": ["Usage: generate [OPTIONS]", "Try 'generate --help' for help.", "", "Error: Invalid value for '--min-token-per-module': 0 is not in the range x>=1.", ""]}}
{"case": "invoke(config_show)", "result": {"exception": null, "exit_code": 0, "output": ["{\"output_json\": false}", ""], "stderr": [""]}}
{"case": "invoke(techdocs_command, ['docs', 'out'])", "result": {"exception": null, "exit_code": 0, "output": ["{\"docs_dir\": \"docs\", \"docs_dir_type\": \"PosixPath\", \"out_dir\": \"out\", \"repo_url\": null, \"site_name\": null, \"source_url_template\": null}", ""], "stderr": [""]}}
{"case": "invoke(cli, ['--help']) whole", "result": {"args": ["--help"], "exception": null, "exit_code": 0, "output": "Usage: cli [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large codebases.\n\n  AI agents write the documentation from your dependency graph. Supports Python,\n  Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala, Rust,\n  Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API credentials and settings).\n  generate  Generate comprehensive documentation for a code repository.\n  mcp       Start CodeWiki as an MCP (Model Context Protocol) server.\n  techdocs  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n  version   Display version information.\n", "stderr": "", "stdout": "Usage: cli [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large codebases.\n\n  AI agents write the documentation from your dependency graph. Supports Python,\n  Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala, Rust,\n  Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API credentials and settings).\n  generate  Generate comprehensive documentation for a code repository.\n  mcp       Start CodeWiki as an MCP (Model Context Protocol) server.\n  techdocs  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n  version   Display version information.\n"}}
{"case": "invoke(cli, ['config', 'validate', '--help'], env COLUMNS=40) whole", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "output": "Usage: cli config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present   \u2022\n  API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n", "stderr": "", "stdout": "Usage: cli config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present   \u2022\n  API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "sys.exit(2) after writing to both streams", "result": {"args": ["config", "validate"], "exception": "SystemExit: 2", "exit_code": 2, "output": "{\"quick\": false, \"verbose\": false}\n\u2717 Configuration file not found\n", "stderr": "\u2717 Configuration file not found\n", "stdout": "{\"quick\": false, \"verbose\": false}\n"}}
{"case": "styled output is stripped", "result": {"args": ["config", "validate", "--quick"], "exception": null, "exit_code": 0, "output": "{\"quick\": true, \"verbose\": false}\n\u2713 Configuration is valid!\n", "stderr": "", "stdout": "{\"quick\": true, \"verbose\": false}\n\u2713 Configuration is valid!\n"}}
{"case": "sys.exit(3)", "result": {"exception": "SystemExit: 3", "exit_code": 3, "output": ["{\"agent_retries\": null, \"artifact_token_budget\": 200000, \"artifacts\": true, \"compare_to\": \"exit3\", \"create_branch\": false, \"doc_type\": null, \"include\": null, \"k_hop\": null, \"language\": null, \"main_model\": null, \"max_tokens\": null, \"min_token_per_module\": null, \"no_ownership_closure\": false, \"output\": \"docs\", \"tau_ren\": null, \"techdocs_dir\": \"techdocs\", \"update\": false, \"update_rung\": \"3\", \"use_gitignore\": null, \"verbose\": false}"], "stderr": [""]}}
{"case": "KeyboardInterrupt in a callback", "result": {"exception": "SystemExit: 1", "exit_code": 1, "output": ["{\"agent_retries\": null, \"artifact_token_budget\": 200000, \"artifacts\": true, \"compare_to\": \"interrupt\", \"create_branch\": false, \"doc_type\": null, \"include\": null, \"k_hop\": null, \"language\": null, \"main_model\": null, \"max_tokens\": null, \"min_token_per_module\": null, \"no_ownership_closure\": false, \"output\": \"docs\", \"tau_ren\": null, \"techdocs_dir\": \"techdocs\", \"update\": false, \"update_rung\": \"3\", \"use_gitignore\": null, \"verbose\": false}", "", "Aborted!", ""], "stderr": ["", "Aborted!", ""]}}
{"case": "RuntimeError in a callback", "result": {"exception": "RuntimeError: boom", "exit_code": 1, "output": ["{\"agent_retries\": null, \"artifact_token_budget\": 200000, \"artifacts\": true, \"compare_to\": \"boom\", \"create_branch\": false, \"doc_type\": null, \"include\": null, \"k_hop\": null, \"language\": null, \"main_model\": null, \"max_tokens\": null, \"min_token_per_module\": null, \"no_ownership_closure\": false, \"output\": \"docs\", \"tau_ren\": null, \"techdocs_dir\": \"techdocs\", \"update\": false, \"update_rung\": \"3\", \"use_gitignore\": null, \"verbose\": false}", ""], "stderr": [""]}}
{"case": "usage error", "result": {"args": ["generate", "--bogus"], "exception": "SystemExit: 2", "exit_code": 2, "output": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --bogus Did you mean --verbose?\n", "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --bogus Did you mean --verbose?\n", "stdout": ""}}
{"case": "group without subcommand", "result": {"exception": "SystemExit: 2", "exit_code": 2, "output": ["Usage: codewiki config [OPTIONS] COMMAND [ARGS]...", "", "  Manage CodeWiki configuration (API credentials and settings)."], "stderr": ["Usage: codewiki config [OPTIONS] COMMAND [ARGS]...", "", "  Manage CodeWiki configuration (API credentials and settings)."]}}
{"case": "confirm with input 'y\\n'", "result": {"exception": null, "exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: y\noverwriting\n"}}
{"case": "confirm with input 'n\\n'", "result": {"exception": null, "exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: n\nGeneration cancelled by user.\n"}}
{"case": "confirm with input '\\n'", "result": {"exception": null, "exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: \noverwriting\n"}}
{"case": "confirm with input ''", "result": {"exception": "SystemExit: 1", "exit_code": 1, "stderr": "Aborted!\n", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: "}}
{"case": "confirm with input 'what\\nn\\n'", "result": {"exception": null, "exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: what\nError: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: n\nGeneration cancelled by user.\n"}}"####;
}
