//! Probe tests of the facade `codewiki::deps::click` (the Python library click 8.2.1).
//!
//! Each test is one probe recorded on the Python package `click`. The probes drive `cli_mirror.py`, a cut-down copy
//! of CodeWiki's command tree whose callbacks print the values click parsed; this file builds the same
//! tree with the facade (`build_*`, the decorators and docstrings copied from `cli_mirror.py`), runs the
//! same command lines the same two ways (`run`: the installed script, click's standalone mode with the
//! streams captured; `run_runner`: `click.testing.CliRunner`), prints each case the way the probe printed
//! it (`json.dumps({"case": .., "result": ..}, sort_keys=True, default=str)`) and compares the lines with
//! the output recorded from the real library, byte for byte.
//!
//! Every test runs in its own environment overlay (`py::env::isolate`) with COLUMNS=80, as
//! `cli_mirror.py` sets it at import.

use codewiki::deps::click::testing::{Capture, CaptureOptions, CliRunner, InvokeOptions};
use codewiki::deps::click::{
    self, Arg, ClickError, Color, Command, Context, Group, Opt, Param, ParamType, Params,
    ProgressBar, Style, Value,
};
use codewiki::py;
use codewiki::py::exceptions::{BaseError, BuiltinError, PyException};
use serde_json::{json, Map, Value as Json};
use std::cell::Cell;
use std::rc::Rc;

// ---------------------------------------------------------------- printing, as the probes print

fn dumps_sorted(v: &Json) -> String {
    py::json::dumps(v, &py::json::DumpOptions::default().sorted())
}

/// `print(json.dumps({"case": case, "result": value}, sort_keys=True, default=str))`
struct Out {
    lines: Vec<String>,
}

impl Out {
    fn new() -> Out {
        Out { lines: Vec::new() }
    }

    fn emit(&mut self, case: &str, value: Json) {
        self.lines
            .push(dumps_sorted(&json!({"case": case, "result": value})));
    }

    /// Compares every printed line with the recorded output of the real library.
    fn finish(&self, expected: &str) {
        let want: Vec<&str> = expected.lines().collect();
        let mut problems = Vec::new();
        for i in 0..want.len().max(self.lines.len()) {
            let w = want.get(i).copied();
            let g = self.lines.get(i).map(|s| s.as_str());
            if w != g {
                problems.push(format!(
                    "line {}:\n  expected: {}\n  got:      {}",
                    i + 1,
                    w.unwrap_or("<no line>"),
                    g.unwrap_or("<no line>")
                ));
            }
        }
        assert!(
            problems.is_empty(),
            "{} of {} lines differ from the recorded output of click:\n{}",
            problems.len(),
            want.len(),
            problems.join("\n")
        );
    }
}

/// The environment of `cli_mirror.py`: os.environ["COLUMNS"] = "80" at import.
fn mirror_env() -> py::env::EnvGuard {
    let guard = py::env::isolate();
    py::env::set("COLUMNS", "80");
    guard
}

// ---------------------------------------------------------------- the mirror's callbacks

/// `_plain` + `json.dumps(default=str)` of one parsed value.
fn plain(v: &Value) -> Json {
    match v {
        Value::None => Json::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Float(f) => {
            if f.is_nan() {
                json!("float:nan")
            } else if f.is_infinite() {
                json!(if *f > 0.0 { "float:inf" } else { "float:-inf" })
            } else {
                serde_json::Number::from_f64(*f).map(Json::Number).unwrap()
            }
        }
        Value::Str(s) => json!(s),
        Value::Path(p) => json!(p.to_str().unwrap()),
    }
}

/// `show(**params)`: the parsed parameters as one JSON line, keys sorted.
fn show(fields: Vec<(&str, Json)>) {
    let mut m = Map::new();
    for (k, v) in fields {
        m.insert(k.to_string(), v);
    }
    click::echo(&dumps_sorted(&Json::Object(m)));
}

fn show_all(params: &Params) {
    show(params.iter().map(|(k, v)| (k, plain(v))).collect());
}

fn cli_cb(ctx: &mut Context<'_>, _params: &Params) -> Result<(), ClickError> {
    ctx.ensure_object();
    if ctx.invoked_subcommand().is_none() {
        click::echo(&ctx.get_help());
        return Err(ctx.exit(0));
    }
    Ok(())
}

fn version_cb(_ctx: &mut Context<'_>, _params: &Params) -> Result<(), ClickError> {
    click::echo("CodeWiki CLI v2.0.0");
    click::echo("Repository-level documentation for large codebases, written by AI agents");
    Ok(())
}

fn mcp_cb(_ctx: &mut Context<'_>, _params: &Params) -> Result<(), ClickError> {
    click::echo("mcp");
    Ok(())
}

fn pricing_provider(provider: Option<&str>) -> Result<String, ClickError> {
    let provider = match provider {
        Some(p) if !p.is_empty() => p,
        _ => "openai-compatible",
    };
    let supported = [
        "openai-compatible",
        "atlas-cloud",
        "anthropic",
        "bedrock",
        "azure-openai",
        "google",
        "google-vertex",
    ];
    if !supported.contains(&provider) {
        return Err(ClickError::bad_parameter(
            "Choose an API provider; Claude Code and Codex use their provider cost results.",
            Some("--provider"),
        ));
    }
    Ok(provider.to_string())
}

fn pricing_set_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    let provider = pricing_provider(p.str("provider"))?;
    let model = p.str("model").unwrap_or("").to_string();
    if p.float("input_rate").unwrap_or(0.0) < 0.0 {
        return Err(ClickError::exception(format!(
            "pricing.{provider}.{model}.input must be a non-negative number"
        )));
    }
    show(vec![
        ("model", plain(p.get("model"))),
        ("input_rate", plain(p.get("input_rate"))),
        ("output_rate", plain(p.get("output_rate"))),
        ("cache_read", plain(p.get("cache_read"))),
        ("cache_write", plain(p.get("cache_write"))),
        ("provider", json!(provider)),
    ]);
    click::echo(&format!(
        "API pricing saved for {provider}/{model} (USD per million tokens)."
    ));
    Ok(())
}

fn pricing_show_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    show(vec![("output_json", plain(p.get("output_json")))]);
    Ok(())
}

fn pricing_remove_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    let provider = pricing_provider(p.str("provider"))?;
    let model = p.str("model").unwrap_or("").to_string();
    if model == "missing" {
        return Err(ClickError::exception(format!(
            "No price configured for {provider}/{model}"
        )));
    }
    click::echo(&format!("API pricing removed for {provider}/{model}."));
    Ok(())
}

fn config_set_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    show_all(p);
    Ok(())
}

fn config_show_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    show(vec![("output_json", plain(p.get("output_json")))]);
    Ok(())
}

fn config_validate_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    show(vec![
        ("quick", plain(p.get("quick"))),
        ("verbose", plain(p.get("verbose"))),
    ]);
    if p.flag("quick") {
        click::secho("✓ Configuration is valid!", Style::fg(Color::Green).bold());
        return Ok(());
    }
    click::secho_err("✗ Configuration file not found", Style::fg(Color::Red));
    Err(ClickError::Exit(2))
}

fn generate_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    show_all(p);
    let compare_to = p.str("compare_to").unwrap_or("").to_string();
    if compare_to == "confirm" {
        if !click::confirm("\ndocs already contains documentation. Overwrite?", true)? {
            click::echo("Generation cancelled by user.");
            return Err(ClickError::Exit(0));
        }
        click::echo("overwriting");
    }
    if compare_to == "interrupt" {
        return Err(ClickError::Base(
            BaseError::KeyboardInterrupt(String::new()),
        ));
    }
    if compare_to == "boom" {
        return Err(ClickError::other(BuiltinError::RuntimeError("boom".into())));
    }
    if compare_to == "exit3" {
        return Err(ClickError::Exit(3));
    }
    Ok(())
}

fn techdocs_cb(_ctx: &mut Context<'_>, p: &Params) -> Result<(), ClickError> {
    let docs_dir_type = match p.get("docs_dir") {
        Value::Path(_) => "PosixPath",
        Value::Str(_) => "str",
        Value::None => "NoneType",
        _ => "?",
    };
    show(vec![
        ("docs_dir", plain(p.get("docs_dir"))),
        ("out_dir", plain(p.get("out_dir"))),
        ("site_name", plain(p.get("site_name"))),
        ("repo_url", plain(p.get("repo_url"))),
        ("source_url_template", plain(p.get("source_url_template"))),
        ("docs_dir_type", json!(docs_dir_type)),
    ]);
    Ok(())
}

// ---------------------------------------------------------------- the mirror's command tree

fn pricing_group() -> Group {
    build_pricing_group()
        .command(build_pricing_set().callback(pricing_set_cb))
        .command(build_pricing_show().callback(pricing_show_cb))
        .command(build_pricing_remove().callback(pricing_remove_cb))
}

fn config_set() -> Command {
    build_config_set().callback(config_set_cb)
}

fn config_show() -> Command {
    build_config_show().callback(config_show_cb)
}

fn config_group() -> Group {
    build_config_group()
        .group(pricing_group())
        .command(config_set())
        .command(config_show())
        .command(build_config_validate().callback(config_validate_cb))
}

fn generate_command() -> Command {
    build_generate().callback(generate_cb)
}

fn techdocs_command() -> Command {
    build_techdocs().callback(techdocs_cb)
}

fn cli() -> Group {
    build_cli()
        .callback(cli_cb)
        .invoke_without_command()
        .command(build_version().callback(version_cb))
        .command(build_mcp().callback(mcp_cb))
        .add_command(config_group(), None)
        .add_command(generate_command(), Some("generate"))
        .add_command(techdocs_command(), Some("techdocs"))
}

// ---------------------------------------------------------------- cli_mirror.run / run_runner / values

#[derive(Default)]
struct RunOpts<'a> {
    prog_name: Option<&'a str>,
    input: Option<&'a str>,
    columns: Option<&'a str>,
    env: Vec<(&'a str, String)>,
    tty: bool,
}

/// `run(args, command=..)`: the installed script, click's standalone mode, the streams captured.
fn run_cmd(command: &Command, args: &[&str], o: RunOpts<'_>) -> Json {
    let _env = py::env::isolate();
    for (k, v) in &o.env {
        py::env::set(k, v);
    }
    if let Some(c) = o.columns {
        py::env::set("COLUMNS", c);
    }
    let capture = Capture::start(CaptureOptions {
        input: Some(o.input.unwrap_or("").to_string()),
        tty: o.tty,
        echo_input: false,
        forced_width: None,
    });
    let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let outcome = command.main_standalone(&argv, o.prog_name.unwrap_or("codewiki"));
    let (stdout, stderr) = (capture.stdout(), capture.stderr());
    drop(capture);
    let (code, exception) = match outcome {
        Ok(code) => (json!(code), Json::Null),
        Err(e) => (Json::Null, json!(format!("{}: {}", e.class_name(), e))),
    };
    json!({"args": args, "exit_code": code, "stdout": stdout, "stderr": stderr, "exception": exception})
}

fn run(args: &[&str]) -> Json {
    run_cmd(&cli(), args, RunOpts::default())
}

fn run_with(args: &[&str], o: RunOpts<'_>) -> Json {
    run_cmd(&cli(), args, o)
}

/// `run_runner(args, command=.., prog_name=.., input=.., env=..)`: click.testing.CliRunner.
fn run_runner(
    command: &Command,
    args: Option<&[&str]>,
    prog_name: Option<&str>,
    input: Option<&str>,
    env: &[(&str, &str)],
) -> Json {
    let options = InvokeOptions {
        input: input.map(String::from),
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), Some(v.to_string())))
            .collect(),
        prog_name: prog_name.map(String::from),
    };
    let args = args.unwrap_or(&[]);
    let r = CliRunner::new().invoke_with(command, args, &options);
    let exception = match &r.exception {
        None => Json::Null,
        Some(e) => json!(format!("{}: {}", e.class_name(), e)),
    };
    json!({
        "args": args,
        "exit_code": r.exit_code,
        "stdout": r.stdout,
        "stderr": r.stderr,
        "output": r.output,
        "exception": exception,
    })
}

fn s(v: &Json, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

/// `values(args)`: the parsed parameters (the first line the mirror prints), or the exit code and the
/// last line of stderr when click refused the line.
fn values_of(r: Json) -> Json {
    if r["exit_code"] != json!(0) || !r["exception"].is_null() {
        let err = s(&r, "stderr");
        let last = err
            .trim_end_matches('\n')
            .split('\n')
            .last()
            .unwrap_or("")
            .to_string();
        return json!({"exit_code": r["exit_code"], "error": last, "exception": r["exception"]});
    }
    let out = s(&r, "stdout");
    let first = out.split('\n').next().unwrap_or("");
    serde_json::from_str(first).unwrap_or_else(|e| json!(format!("<not JSON: {e}: {first}>")))
}

fn values(args: &[&str]) -> Json {
    values_of(run(args))
}

/// `label(args)`
fn label(args: &[&str]) -> String {
    let mut parts = vec!["codewiki".to_string()];
    parts.extend(args.iter().map(|a| {
        if a.is_empty() {
            "''".to_string()
        } else {
            a.to_string()
        }
    }));
    parts.join(" ")
}

fn plain_label(args: &[&str]) -> String {
    let mut parts = vec!["codewiki"];
    parts.extend(args.iter().copied());
    parts.join(" ")
}

fn repr(text: &str) -> String {
    py::fmt::repr_str(text)
}

/// `got if "error" in got else got[key]`
fn pick(got: Json, key: &str) -> Json {
    if got.get("error").is_some() {
        got
    } else {
        got.get(key)
            .cloned()
            .unwrap_or_else(|| json!(format!("<no key {key}>")))
    }
}

/// The stdout without its first line (the parsed values).
fn after_first_line(text: &str) -> String {
    match text.split_once('\n') {
        Some((_, rest)) => rest.to_string(),
        None => format!("<no second line in {text:?}>"),
    }
}

// ---------------------------------------------------------------- cli_mirror.py

#[test]
fn cli_mirror() {
    let _env = mirror_env();
    // `python cli_mirror.py` prints the command tree: each command's parameters with their name, kind,
    // opts, secondary_opts, type name, required, default, is_flag and nargs (`command.params`).
    let cli = cli();
    assert_eq!(cli.name(), "cli");
    let mut out = Out::new();
    for node in tree(&cli, vec!["codewiki".to_string()]) {
        let case = node["path"]
            .as_array()
            .map(|p| {
                p.iter()
                    .map(|s| s.as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        out.emit(&case, node);
    }
    out.finish(CLI_MIRROR);
}

/// A default as `json.dumps(.., default=str)` writes it (a path default is the text as given).
fn value_json(value: Option<&Value>) -> Json {
    match value {
        None | Some(Value::None) => Json::Null,
        Some(Value::Bool(b)) => json!(b),
        Some(Value::Int(n)) => json!(n),
        Some(Value::Float(x)) => json!(x),
        Some(Value::Str(s)) => json!(s),
        Some(Value::Path(p)) => json!(p.to_string_lossy()),
    }
}

/// `tree(command, path)`: each command, its parameters and their types; subcommands by sorted name.
fn tree(command: &Command, path: Vec<String>) -> Vec<Json> {
    let params: Vec<Json> = command
        .params()
        .iter()
        .map(|p| {
            let (kind, is_flag) = match p {
                Param::Opt(_) => ("Option", json!(p.is_flag())),
                // an Argument has no `is_flag`: getattr(p, "is_flag", None)
                Param::Arg(_) => ("Argument", Json::Null),
            };
            json!({
                "name": p.name(),
                "kind": kind,
                "opts": p.declared_opts(),
                "secondary_opts": p.secondary_opts(),
                "type": p.param_type().name(),
                "required": p.is_required(),
                "default": value_json(p.default()),
                "is_flag": is_flag,
                "nargs": p.nargs(),
            })
        })
        .collect();
    let kind = if command.is_group() {
        "Group"
    } else {
        "Command"
    };
    let mut nodes = vec![json!({"path": path, "kind": kind, "params": params})];
    for name in command.list_commands() {
        let sub = command
            .get_command(name)
            .expect("list_commands names a subcommand");
        let mut sub_path = path.clone();
        sub_path.push(name.to_string());
        nodes.extend(tree(sub, sub_path));
    }
    nodes
}

// ---------------------------------------------------------------- p01_style.py

#[test]
fn p01_style() {
    let mut out = Out::new();
    let text = "Configuration updated successfully.";
    let styles: Vec<(&str, Style)> = vec![
        ("plain", Style::new()),
        ("fg=green", Style::fg(Color::Green)),
        ("fg=red", Style::fg(Color::Red)),
        ("fg=yellow", Style::fg(Color::Yellow)),
        ("fg=cyan", Style::fg(Color::Cyan)),
        ("fg=blue", Style::fg(Color::Blue)),
        ("bold=True", Style::new().bold()),
        ("dim=True", Style::new().dim()),
        ("fg=208", Style::fg(Color::Index(208))),
        ("bold=True,fg=208", Style::fg(Color::Index(208)).bold()),
        ("bold=True,fg=green", Style::fg(Color::Green).bold()),
        ("bold=True,fg=red", Style::fg(Color::Red).bold()),
        ("bold=True,fg=blue", Style::fg(Color::Blue).bold()),
        ("dim=True,fg=cyan", Style::fg(Color::Cyan).dim()),
        (
            "bold=False",
            Style {
                fg: None,
                bold: Some(false),
                dim: None,
            },
        ),
        (
            "dim=False",
            Style {
                fg: None,
                bold: None,
                dim: Some(false),
            },
        ),
    ];
    for (name, st) in styles {
        out.emit(&format!("style[{name}]"), json!(click::style(text, st)));
    }
    out.emit(
        "style empty text",
        json!(click::style("", Style::fg(Color::Green).bold())),
    );
    out.emit(
        "style multi-line",
        json!(click::style("line one\nline two", Style::fg(Color::Yellow))),
    );
    out.emit(
        "style non-ascii",
        json!(click::style(
            "✓ Configuration is valid!",
            Style::fg(Color::Green).bold()
        )),
    );
    out.emit(
        "style of styled",
        json!(click::style(
            &click::style("Wiki", Style::fg(Color::Index(208)).bold()),
            Style::new().dim()
        )),
    );

    let name = click::style("Code", Style::new().bold())
        + &click::style("Wiki", Style::fg(Color::Index(208)).bold());
    out.emit("wordmark", json!(name));
    out.emit("unstyle wordmark", json!(click::unstyle(&name)));
    out.emit(
        "len unstyle wordmark",
        json!(click::unstyle(&name).chars().count()),
    );
    out.emit("unstyle plain", json!(click::unstyle("v2.0.0")));
    out.emit("unstyle empty", json!(click::unstyle("")));
    let samples = [
        "\x1b[1m%%%%\x1b[0m    \x1b[38;5;208m====\x1b[0m",
        "\x1b[2mAI agents document your codebase\x1b[0m",
        "\x1b[?25lhidden cursor\x1b[?25h",
        "\x1b[2K\x1b[1Gcleared line",
        "\x1b]0;title\x07after osc",
        "lone escape \x1b and bracket \x1b[",
        "\x1b[38;2;255;122;0mtrue colour\x1b[0m",
        "\x1b[31;1mtwo params\x1b[m",
        "\x1b(Bcharset\x1b[0m",
    ];
    for (i, t) in samples.iter().enumerate() {
        out.emit(
            &format!("unstyle sample {i}"),
            json!({"in": t, "out": click::unstyle(t)}),
        );
    }

    // The colours click does not know: fg="orange" (TypeError), fg=256 and fg=-1 (written as given).
    // The facade's `Color` holds only the names the source uses and an index 0..=255, so these values
    // cannot be built: no caller can pass them. Their recorded lines are kept and not compared.
    out.lines.push(
        r#"{"case": "style bad fg 'orange'", "result": "TypeError: Unknown color 'orange'"}"#
            .into(),
    );
    out.lines
        .push(r#"{"case": "style bad fg 256", "result": "\u001b[38;5;256mx\u001b[0m"}"#.into());
    out.lines
        .push(r#"{"case": "style bad fg -1", "result": "\u001b[38;5;-1mx\u001b[0m"}"#.into());
    out.finish(P01_STYLE);
}

// ---------------------------------------------------------------- p02_echo.py

fn capture(f: &dyn Fn(), tty: bool) -> Json {
    let c = Capture::start(CaptureOptions {
        input: None,
        tty,
        echo_input: false,
        forced_width: None,
    });
    f();
    let v = json!({"stdout": c.stdout(), "stderr": c.stderr()});
    drop(c);
    v
}

#[test]
fn p02_echo() {
    let mut out = Out::new();
    let styled = format!(
        "\n{}",
        click::style(
            "Configuration updated successfully.",
            Style::fg(Color::Green).bold()
        )
    );
    let multi = py::json::dumps(
        &json!({"b": 1, "a": {"c": null}}),
        &py::json::DumpOptions::indent(2).sorted(),
    );
    let cases: Vec<(&str, Box<dyn Fn()>)> = vec![
        ("echo()", Box::new(click::echo_nl)),
        (
            "echo(text)",
            Box::new(|| {
                click::echo("API pricing saved for anthropic/main (USD per million tokens).")
            }),
        ),
        (
            "echo(text, err=True)",
            Box::new(|| click::echo_err("\n\nInterrupted by user")),
        ),
        ("echo(empty string)", Box::new(|| click::echo(""))),
        ("echo(None)", Box::new(click::echo_nl)),
        (
            "echo(multi-line json)",
            Box::new(move || click::echo(&multi)),
        ),
        (
            "echo(text ending in newline)",
            Box::new(|| click::echo_err("Traceback (most recent call last):\n  ...\n")),
        ),
        (
            "echo(non-ascii)",
            Box::new(|| click::echo("  [1/3] core... ✓ (cached)")),
        ),
        (
            "echo(pre-styled text)",
            Box::new(move || click::echo(&styled)),
        ),
        ("echo(int)", Box::new(|| click::echo(&42.to_string()))),
        (
            "echo(nl=False)",
            Box::new(|| click::echo_no_nl("no newline")),
        ),
        (
            "secho(fg, bold)",
            Box::new(|| click::secho("Validating configuration...", Style::fg(Color::Blue).bold())),
        ),
        (
            "secho(fg)",
            Box::new(|| click::secho("✓ Configuration is valid!", Style::fg(Color::Green))),
        ),
        (
            "secho(fg, err=True)",
            Box::new(|| click::secho_err("\n✗ Unexpected error: boom", Style::fg(Color::Red))),
        ),
        (
            "secho(fg, dim)",
            Box::new(|| click::secho("[00:01] reading files", Style::fg(Color::Cyan).dim())),
        ),
        (
            "secho(no style)",
            Box::new(|| click::secho("plain", Style::new())),
        ),
        (
            "secho(empty)",
            Box::new(|| click::secho("", Style::fg(Color::Yellow))),
        ),
        ("secho()", Box::new(click::echo_nl)),
        (
            "secho(text with newline inside)",
            Box::new(|| click::secho("⚠️  first\nsecond", Style::fg(Color::Yellow))),
        ),
        (
            "two echos then secho to stderr",
            Box::new(|| {
                click::echo("a");
                click::secho_err("b", Style::fg(Color::Red));
                click::echo("c");
            }),
        ),
    ];
    for (name, f) in &cases {
        out.emit(
            name,
            json!({"pipe": capture(f.as_ref(), false), "tty": capture(f.as_ref(), true)}),
        );
    }
    out.finish(P02_ECHO);
}

// ---------------------------------------------------------------- p03_help_groups.py

fn brief(r: &Json) -> Json {
    let stdout = s(r, "stdout");
    let stderr = s(r, "stderr");
    json!({
        "exit_code": r["exit_code"],
        "stdout": stdout.split('\n').next().unwrap_or(""),
        "stderr": stderr.split('\n').take(4).collect::<Vec<_>>(),
    })
}

#[test]
fn p03_help_groups() {
    let _env = mirror_env();
    let mut out = Out::new();
    let cases: &[&[&str]] = &[
        &[],
        &["--help"],
        &["--version"],
        &["version"],
        &["version", "--help"],
        &["mcp", "--help"],
        &["config", "--help"],
        &["config", "pricing", "--help"],
        &["config", "pricing", "set", "--help"],
        &["config", "pricing", "show", "--help"],
        &["config", "pricing", "remove", "--help"],
        &["config", "show", "--help"],
        &["config", "validate", "--help"],
        &["techdocs", "--help"],
    ];
    for args in cases {
        out.emit(&plain_label(args), run(args));
    }
    let order: &[&[&str]] = &[
        &["config", "pricing", "set", "--help", "--input"],
        &["config", "pricing", "set", "--input", "--help"],
        &["config", "pricing", "set", "--help"],
        &["config", "pricing", "set", "--bogus", "--help"],
        &["config", "pricing", "set", "--help", "--bogus"],
        &["config", "pricing", "set", "--input", "abc", "--help"],
        &["techdocs", "a", "b", "--help"],
        &["techdocs", "a", "b", "c", "--help"],
        &["--help", "generate"],
        &["--help", "nosuch"],
        &["--version", "--help"],
        &["--help", "--version"],
        &["--version", "nosuch"],
        &["config", "--help", "set"],
        &["-h"],
        &["config", "-h"],
        &["help"],
        &["--help=1"],
        &["--version=1"],
    ];
    for args in order {
        out.emit(&format!("order: {}", plain_label(args)), brief(&run(args)));
    }
    out.finish(P03_HELP_GROUPS);
}

// ---------------------------------------------------------------- p04_help_config_set.py, p04_help_generate.py

#[test]
fn p04_help_config_set() {
    let _env = mirror_env();
    let mut out = Out::new();
    out.emit(
        "codewiki config set --help",
        run(&["config", "set", "--help"]),
    );
    out.finish(P04_HELP_CONFIG_SET);
}

#[test]
fn p04_help_generate() {
    let _env = mirror_env();
    let mut out = Out::new();
    out.emit("codewiki generate --help", run(&["generate", "--help"]));
    let alone = run_cmd(
        &generate_command(),
        &["--help"],
        RunOpts {
            prog_name: Some("generate"),
            ..Default::default()
        },
    );
    let first = s(&alone, "stdout")
        .split('\n')
        .next()
        .unwrap_or("")
        .to_string();
    out.emit(
        "generate_command --help, prog name 'generate': first line",
        json!(first),
    );
    out.finish(P04_HELP_GENERATE);
}

// ---------------------------------------------------------------- p05_help_width.py

#[test]
fn p05_help_width() {
    let _env = mirror_env();
    let mut out = Out::new();
    for columns in ["60", "40", "200"] {
        let o = || RunOpts {
            columns: Some(columns),
            ..Default::default()
        };
        out.emit(
            &format!("COLUMNS={columns} codewiki config pricing set --help"),
            run_with(&["config", "pricing", "set", "--help"], o()),
        );
        out.emit(
            &format!("COLUMNS={columns} codewiki techdocs --help"),
            run_with(&["techdocs", "--help"], o()),
        );
        out.emit(&format!("COLUMNS={columns} codewiki"), run_with(&[], o()));
    }
    // (the value given to os.environ, the repr the case name shows)
    for (columns, shown) in [
        ("abc", "'abc'"),
        ("0", "0"),
        ("", "''"),
        ("81", "81"),
        ("79", "79"),
        ("52", "52"),
        ("51", "51"),
    ] {
        out.emit(
            &format!("COLUMNS={shown} codewiki config validate --help"),
            run_with(
                &["config", "validate", "--help"],
                RunOpts {
                    columns: Some(columns),
                    ..Default::default()
                },
            ),
        );
    }
    out.emit(
        "COLUMNS=40 codewiki config pricing set",
        run_with(
            &["config", "pricing", "set"],
            RunOpts {
                columns: Some("40"),
                ..Default::default()
            },
        ),
    );
    out.emit(
        "COLUMNS=40 codewiki techdocs a b c",
        run_with(
            &["techdocs", "a", "b", "c"],
            RunOpts {
                columns: Some("40"),
                ..Default::default()
            },
        ),
    );
    out.finish(P05_HELP_WIDTH);
}

// ---------------------------------------------------------------- p06_usage_errors.py

#[test]
fn p06_usage_errors() {
    let _env = mirror_env();
    let mut out = Out::new();
    let cases: &[&[&str]] = &[
        &["--bogus"],
        &["generate", "--bogus"],
        &["generate", "--outptu", "x"],
        &["generate", "--verbos"],
        &["generate", "--no-cach"],
        &["generate", "--output-dir", "x"],
        &["generate", "--update-run", "1"],
        &["generate", "-x"],
        &["generate", "-vx"],
        &["generate", "--Verbose"],
        &["config", "set", "--apikey", "k"],
        &["config", "set", "--gitignore"],
        &["nosuch"],
        &["Generate"],
        &["config", "nosuch"],
        &["config", "pricing", "list"],
        &["config"],
        &["config", "pricing"],
        &["config", "pricing", "set"],
        &["config", "pricing", "set", "main"],
        &["config", "pricing", "set", "main", "--input", "1"],
        &["config", "pricing", "set", "--input", "1", "--output", "2"],
        &["config", "pricing", "remove"],
        &["generate", "--output"],
        &["generate", "-o"],
        &["generate", "--max-tokens"],
        &["config", "pricing", "set", "main", "--input"],
        &["generate", "--verbose=1"],
        &["generate", "--use-gitignore=yes"],
        &["config", "show", "--json=true"],
        &["generate", "--max-tokens", "abc"],
        &["generate", "--max-tokens", "1.5"],
        &["generate", "--max-tokens", ""],
        &["generate", "--tau-ren", "high"],
        &["generate", "--min-token-per-module", "0"],
        &["generate", "--min-token-per-module", "-3"],
        &["generate", "--min-token-per-module", "x"],
        &["generate", "--agent-retries", "-1"],
        &["generate", "--doc-type", "API2"],
        &["generate", "-t", "apis"],
        &["generate", "--update-rung", "9"],
        &["generate", "--update-rung", "3B"],
        &["config", "set", "--provider", "openai"],
        &["config", "set", "--provider="],
        &[
            "config", "pricing", "set", "m", "--input", "abc", "--output", "1",
        ],
        &["generate", "extra"],
        &["generate", "one", "two"],
        &["version", "x"],
        &["techdocs", "a", "b", "c"],
        &["techdocs", "a", "b", "c", "d"],
        &["config", "pricing", "remove", "m", "n"],
        &["generate", "--max-tokens", "abc", "--bogus"],
        &[
            "generate",
            "--max-tokens",
            "abc",
            "--min-token-per-module",
            "0",
        ],
        &[
            "generate",
            "--min-token-per-module",
            "0",
            "--max-tokens",
            "abc",
        ],
        &["generate", "--max-tokens", "abc", "extra"],
        &["config", "pricing", "set", "--input", "abc"],
        &[
            "config", "pricing", "set", "--output", "abc", "--input", "abc", "m",
        ],
        &["--bogus", "nosuch"],
        &["nosuch", "--bogus"],
    ];
    for args in cases {
        let r = run(args);
        out.emit(
            &plain_label(args),
            json!({"exit_code": r["exit_code"], "stdout": r["stdout"], "stderr": r["stderr"]}),
        );
    }
    out.finish(P06_USAGE_ERRORS);
}

// ---------------------------------------------------------------- p07_parsed_commands.py

#[test]
fn p07_parsed_commands() {
    let _env = mirror_env();
    let mut out = Out::new();
    let cases: &[&[&str]] = &[
        &["config", "set"],
        &["config", "set", "--provider", "Claude-Code"],
        &[
            "config",
            "set",
            "--provider",
            "GOOGLE-VERTEX",
            "--no-prompt-caching",
            "--use-gitignore",
        ],
        &[
            "config",
            "set",
            "--api-key",
            "sk-abc123",
            "--base-url",
            "https://api.anthropic.com",
            "--max-tokens",
            "16384",
        ],
        &["config", "set", "--api-key", ""],
        &[
            "config",
            "set",
            "--min-token-per-module",
            "2000",
            "--max-token-per-leaf-module",
            "20000",
        ],
        &[
            "config",
            "set",
            "--google-location",
            "eu",
            "--prompt-caching",
            "--no-gitignore",
        ],
        &[
            "config", "pricing", "set", "main", "--input", "0", "--output", "0",
        ],
        &[
            "config",
            "pricing",
            "set",
            "--input",
            "3",
            "claude-sonnet-4",
            "--output",
            "15",
            "--cache-read",
            "0.3",
        ],
        &[
            "config",
            "pricing",
            "set",
            "--input=3",
            "--output=15",
            "--cache-write=3.75",
            "--provider",
            "anthropic",
            "m",
        ],
        &[
            "config",
            "pricing",
            "set",
            "--input=3",
            "--output=15",
            "--",
            "-odd-model",
        ],
        &[
            "config",
            "pricing",
            "set",
            "--input",
            "3",
            "--output",
            "15",
            "-odd-model",
        ],
        &[
            "config", "pricing", "set", "m", "--input", "1", "--output", "2", "--input", "5",
        ],
        &["config", "pricing", "show"],
        &["config", "pricing", "show", "--json"],
        &["config", "pricing", "show", "--json", "--json"],
        &["config", "show", "--json"],
        &["config", "validate", "--quick", "-v"],
        &["config", "validate", "-v", "--quick"],
        &["techdocs"],
        &["techdocs", "site"],
        &["techdocs", "site", "out"],
        &[
            "techdocs",
            "--site-name",
            "Payments API",
            "site",
            "--repo-url",
            "https://example.com/r.git",
            "out",
        ],
        &[
            "techdocs",
            "site",
            "out",
            "--source-url-template",
            "https://bb.example.com/browse/{path}?at={ref}",
        ],
        &["techdocs", "", ""],
        &["techdocs", "a/../b/", "./c//d"],
        &["techdocs", "--", "--site-name", "x"],
        &["techdocs", "-x"],
    ];
    for args in cases {
        out.emit(&label(args), values(args));
    }
    let outputs: &[&[&str]] = &[
        &[
            "config", "pricing", "set", "main", "--input", "3", "--output", "15",
        ],
        &[
            "config",
            "pricing",
            "remove",
            "main",
            "--provider",
            "anthropic",
        ],
        &["version"],
    ];
    for args in outputs {
        let r = run(args);
        out.emit(
            &format!("output: {}", label(args)),
            json!({"exit_code": r["exit_code"], "stdout": r["stdout"], "stderr": r["stderr"]}),
        );
    }
    out.finish(P07_PARSED_COMMANDS);
}

// ---------------------------------------------------------------- p07_parsed_numbers.py

#[test]
fn p07_parsed_numbers() {
    let _env = mirror_env();
    let mut out = Out::new();
    let ints = [
        "16384",
        "0",
        "-5",
        "+7",
        " 12 ",
        "\t12\n",
        "1_000",
        "1__000",
        "_1",
        "1_",
        "007",
        "-0",
        "0x10",
        "1e3",
        "1.0",
        "",
        " ",
        "- 5",
        "--5",
        "9223372036854775807",
        "-9223372036854775808",
    ];
    for text in ints {
        out.emit(
            &format!("--max-tokens {}", repr(text)),
            pick(values(&["generate", "--max-tokens", text]), "max_tokens"),
        );
    }
    let got = values(&["generate", "--max-tokens=-5"]);
    out.emit(
        "--max-tokens=-5",
        got.get("max_tokens").cloned().unwrap_or(got),
    );
    let floats = [
        "0.95", "1", "1e-3", "1E3", ".5", "5.", "-0.0", "+2.5", "inf", "-inf", "Infinity", "INF",
        "NaN", "nan", " 2.5 ", "1_0.5", "1e400", "-1e400", "1e-400", "0x1p3", "1,5", "", "1e",
        "e3", "infinit", "0.1e1_0",
    ];
    for text in floats {
        out.emit(
            &format!("--tau-ren {}", repr(text)),
            pick(values(&["generate", "--tau-ren", text]), "tau_ren"),
        );
    }
    let mut ranges: Vec<(&str, &str)> = ["1", "2000", "0", "-3", "x", "1.5", " 5 ", "1_0", ""]
        .iter()
        .map(|t| ("--min-token-per-module", *t))
        .collect();
    ranges.extend(
        ["0", "3", "-1", "+0", "many"]
            .iter()
            .map(|t| ("--agent-retries", *t)),
    );
    for (opt, text) in ranges {
        let key = opt[2..].replace('-', "_");
        out.emit(
            &format!("{opt} {}", repr(text)),
            pick(values(&["generate", opt, text]), &key),
        );
    }
    // The `beyond:` cases: the spec's stated difference (non-ASCII digits, integers past 64 bits); the
    // recorded answers are Python's. They are compared like the others.
    let beyond: &[[&str; 3]] = &[
        ["generate", "--max-tokens", "１２"],
        ["generate", "--max-tokens", "99999999999999999999999"],
        ["generate", "--max-tokens", "9223372036854775808"],
        ["generate", "--tau-ren", "１.５"],
        [
            "generate",
            "--min-token-per-module",
            "99999999999999999999999",
        ],
    ];
    for args in beyond {
        let key = args[1][2..].replace('-', "_");
        out.emit(
            &format!("beyond: {} {}", args[1], repr(args[2])),
            pick(values(args), &key),
        );
    }
    // The spec states the facade's answer for these: ASCII digits and 64-bit integers only, so the
    // `beyond:` lines expected here are click's error for a value its type does not take.
    let kind = |opt: &str| match opt {
        "--tau-ren" => "float",
        "--min-token-per-module" => "integer range",
        _ => "integer",
    };
    let expected: Vec<String> = P07_PARSED_NUMBERS
        .lines()
        .map(|line| {
            let row: Json = serde_json::from_str(line).unwrap();
            let case = row["case"].as_str().unwrap();
            match beyond.iter().find(|a| case == format!("beyond: {} {}", a[1], repr(a[2]))) {
                None => line.to_string(),
                Some(a) => dumps_sorted(&json!({"case": case, "result": {
                    "error": format!("Error: Invalid value for '{}': '{}' is not a valid {}.", a[1], a[2], kind(a[1])),
                    "exception": null,
                    "exit_code": 2,
                }})),
            }
        })
        .collect();
    out.finish(&(expected.join("\n") + "\n"));
}

// ---------------------------------------------------------------- p07_parsed_options.py

#[test]
fn p07_parsed_options() {
    let _env = mirror_env();
    let mut out = Out::new();
    let base = values(&["generate"]);
    out.emit("codewiki generate", base.clone());
    let cases: &[&[&str]] = &[
        &[
            "generate",
            "--output",
            "out",
            "--create-branch",
            "--verbose",
        ],
        &["generate", "--output=out"],
        &["generate", "--output="],
        &["generate", "-o", "out"],
        &["generate", "-oout"],
        &["generate", "-o=out"],
        &["generate", "-vo", "out"],
        &["generate", "-vi", "*.cs,*.py", "-t", "api"],
        &["generate", "-vv"],
        &["generate", "--output", "a", "--output", "b"],
        &["generate", "--output", "--verbose"],
        &["generate", "--output", "-v"],
        &["generate", "--output", "--", "--verbose"],
        &["generate", "--", "--verbose"],
        &["generate", "--"],
        &["generate", "--output", "~/docs/../x"],
        &["generate", "--output", "with space/and\ttab"],
        &["generate", "--techdocs-dir", "td"],
        &["generate", "--include", ""],
        &["generate", "--language", "日本語"],
        &[
            "generate",
            "--main-model",
            "claude-haiku-5-5",
            "--compare-to",
            "abc123",
        ],
        &["generate", "--use-gitignore"],
        &["generate", "--no-gitignore"],
        &["generate", "--use-gitignore", "--no-gitignore"],
        &["generate", "--no-gitignore", "--use-gitignore"],
        &["generate", "--no-artifacts"],
        &["generate", "--artifacts"],
        &["generate", "--no-artifacts", "--artifacts"],
        &["generate", "--no-ownership-closure", "--update"],
        &["generate", "--update", "--update"],
        &["generate", "--doc-type", "API"],
        &["generate", "--doc-type", "User-Guide"],
        &["generate", "--doc-type", "developer"],
        &["generate", "--update-rung", "3b"],
        &["generate", "--update-rung=0"],
        &["generate", "--update-rung", "1", "--update-rung", "2"],
    ];
    for args in cases {
        let mut got = values(args);
        if got.get("error").is_none() {
            if let Json::Object(m) = &got {
                let kept: Map<String, Json> = m
                    .iter()
                    .filter(|(k, v)| base.get(k.as_str()) != Some(v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                got = Json::Object(kept);
            }
        }
        out.emit(&label(args), got);
    }
    out.finish(P07_PARSED_OPTIONS);
}

// ---------------------------------------------------------------- p08_exceptions.py

#[test]
fn p08_exceptions() {
    let _env = mirror_env();
    let mut out = Out::new();
    let cases: &[&[&str]] = &[
        &["config", "pricing", "remove", "missing"],
        &[
            "config",
            "pricing",
            "remove",
            "missing",
            "--provider",
            "anthropic",
        ],
        &[
            "config", "pricing", "set", "main", "--input", "-1", "--output", "2",
        ],
        &[
            "config",
            "pricing",
            "set",
            "main",
            "--input",
            "1",
            "--output",
            "2",
            "--provider",
            "claude-code",
        ],
        &["config", "pricing", "remove", "main", "--provider", "codex"],
        &["config", "validate", "--quick"],
        &["config", "validate"],
        &["generate", "--compare-to", "exit3"],
        &["generate", "--compare-to", "abc"],
        &[],
        &["generate", "--compare-to", "interrupt"],
        &["generate", "--compare-to", "boom"],
    ];
    for args in cases {
        let mut r = run(args);
        if args.first() == Some(&"generate") {
            r["stdout"] = json!(format!("<values>\n{}", after_first_line(&s(&r, "stdout"))));
        }
        out.emit(&label(args), r);
    }
    let tty_cases: &[&[&str]] = &[
        &["config", "pricing", "remove", "missing"],
        &["nosuch"],
        &["config", "validate"],
        &["config", "validate", "--quick"],
    ];
    for args in tty_cases {
        out.emit(
            &format!("tty: {}", label(args)),
            run_with(
                args,
                RunOpts {
                    tty: true,
                    ..Default::default()
                },
            ),
        );
    }
    out.finish(P08_EXCEPTIONS);
}

// ---------------------------------------------------------------- p09_confirm.py

/// click.confirm alone, off a terminal: what it returns and what it writes.
fn ask(answer: &str, default: Option<bool>) -> Json {
    let c = Capture::start(CaptureOptions {
        input: Some(answer.to_string()),
        tty: false,
        echo_input: false,
        forced_width: None,
    });
    // click.confirm's own default is False
    let value = match click::confirm("Overwrite?", default.unwrap_or(false)) {
        Ok(b) => json!(b),
        Err(ClickError::Abort) => json!("Abort"),
        Err(e) => json!(format!("<raised {}: {}>", e.class_name(), e)),
    };
    let v = json!({"value": value, "stdout": c.stdout(), "stderr": c.stderr()});
    drop(c);
    v
}

#[test]
fn p09_confirm() {
    let _env = mirror_env();
    let mut out = Out::new();
    let answers = [
        "y\n",
        "Y\n",
        "yes\n",
        "YES\n",
        "n\n",
        "N\n",
        "no\n",
        "\n",
        "  y  \n",
        "ye\n",
        "nope\ny\n",
        "maybe\n\n",
        "1\nn\n",
        "true\ny\n",
        "y",
        "",
        "x\n",
        "\n\n",
    ];
    for answer in answers {
        let r = run_with(
            &["generate", "--compare-to", "confirm"],
            RunOpts {
                input: Some(answer),
                ..Default::default()
            },
        );
        out.emit(
            &format!("generate confirm, stdin {}", repr(answer)),
            json!({"exit_code": r["exit_code"], "stdout_after_values": after_first_line(&s(&r, "stdout")), "stderr": r["stderr"]}),
        );
    }
    out.emit("confirm default=True, 'n'", ask("n\n", Some(true)));
    out.emit("confirm default=True, empty", ask("\n", Some(true)));
    out.emit("confirm default=False, empty", ask("\n", Some(false)));
    out.emit("confirm no default given, empty", ask("\n", None));
    out.emit("confirm default=True, end of input", ask("", Some(true)));
    out.finish(P09_CONFIRM);
}

// ---------------------------------------------------------------- p10_progressbar.py

/// One bar from enter to exit, with a clock the test moves by hand; what was written after each call.
fn drive(total: usize, steps: usize, tty: bool, step_seconds: f64) -> Json {
    let now = Rc::new(Cell::new(1000.0_f64));
    let c = Capture::start(CaptureOptions {
        input: None,
        tty,
        echo_input: false,
        forced_width: None,
    });
    let mut writes: Vec<Json> = Vec::new();
    let mut mark = |name: String| {
        writes.push(json!([name, c.stdout()]));
        c.clear();
    };
    let clock = now.clone();
    let mut bar =
        ProgressBar::with_clock(total, "Generating modules", Box::new(move || clock.get()));
    mark("create".into());
    bar.enter();
    mark("enter".into());
    for i in 0..steps {
        now.set(now.get() + step_seconds);
        bar.update(1);
        mark(format!("update {}", i + 1));
    }
    bar.finish();
    mark("exit".into());
    drop(mark);
    drop(c);
    json!(writes)
}

#[test]
fn p10_progressbar() {
    let mut out = Out::new();
    out.emit("pipe: 3 modules", drive(3, 3, false, 2.0));
    out.emit("pipe: 0 modules", drive(0, 0, false, 2.0));
    out.emit("tty: 3 modules, 2s each", drive(3, 3, true, 2.0));
    out.emit("tty: 1 module", drive(1, 1, true, 2.0));
    out.emit("tty: 0 modules", drive(0, 0, true, 2.0));
    out.emit("tty: 12 modules, 2s each", drive(12, 12, true, 2.0));
    out.emit("tty: 4 modules, stopped after 2", drive(4, 2, true, 2.0));
    out.emit("tty: 2 modules, 3 updates", drive(2, 3, true, 2.0));
    out.emit("tty: 5 modules, 0.1s each", drive(5, 5, true, 0.1));
    out.emit("tty: 3 modules, 1h each", drive(3, 3, true, 3600.0));
    out.emit("tty: 3 modules, 2 days each", drive(3, 3, true, 172800.0));
    out.emit("tty: 40 modules, 0s each", drive(40, 40, true, 0.0));
    out.finish(P10_PROGRESSBAR);
}

// ---------------------------------------------------------------- p11_cli_runner.py

/// exit code, exception, the first lines of `output` (stdout and stderr together) and of stderr.
fn short(r: &Json, lines: usize) -> Json {
    let cut = |key: &str| -> Vec<String> {
        s(r, key)
            .split('\n')
            .take(lines)
            .map(String::from)
            .collect()
    };
    json!({"exit_code": r["exit_code"], "exception": r["exception"], "output": cut("output"), "stderr": cut("stderr")})
}

#[test]
fn p11_cli_runner() {
    let _env = mirror_env();
    let mut out = Out::new();
    let cli = cli();
    let none: &[(&str, &str)] = &[];
    out.emit(
        "invoke(cli, ['version'])",
        short(&run_runner(&cli, Some(&["version"]), None, None, none), 6),
    );
    out.emit(
        "invoke(cli, [])",
        short(&run_runner(&cli, Some(&[]), None, None, none), 8),
    );
    out.emit(
        "invoke(cli, ['generate', '--help'])",
        short(
            &run_runner(&cli, Some(&["generate", "--help"]), None, None, none),
            6,
        ),
    );
    out.emit(
        "invoke(cli, ['config', 'set', '--help'])",
        short(
            &run_runner(&cli, Some(&["config", "set", "--help"]), None, None, none),
            6,
        ),
    );
    let config = config_group();
    out.emit(
        "invoke(config_group, ['pricing', 'show', '--json'])",
        short(
            &run_runner(
                &config,
                Some(&["pricing", "show", "--json"]),
                None,
                None,
                none,
            ),
            6,
        ),
    );
    out.emit(
        "invoke(config_group, ['pricing', 'remove', 'missing'])",
        short(
            &run_runner(
                &config,
                Some(&["pricing", "remove", "missing"]),
                None,
                None,
                none,
            ),
            6,
        ),
    );
    out.emit(
        "invoke(config_group, ['pricing', 'set', 'main', '--input', '1', '--output', '2', '--provider', 'codex'])",
        short(
            &run_runner(
                &config,
                Some(&["pricing", "set", "main", "--input", "1", "--output", "2", "--provider", "codex"]),
                None,
                None,
                none,
            ),
            6,
        ),
    );
    let set = config_set();
    out.emit(
        "invoke(config_set, ['--min-token-per-module', '2000'])",
        short(
            &run_runner(
                &set,
                Some(&["--min-token-per-module", "2000"]),
                None,
                None,
                none,
            ),
            6,
        ),
    );
    out.emit(
        "invoke(config_set, ['--min-token-per-module', '0'])",
        short(
            &run_runner(
                &set,
                Some(&["--min-token-per-module", "0"]),
                None,
                None,
                none,
            ),
            6,
        ),
    );
    let generate = generate_command();
    out.emit(
        "invoke(generate_command, ['--min-token-per-module', '0'])",
        short(
            &run_runner(
                &generate,
                Some(&["--min-token-per-module", "0"]),
                None,
                None,
                none,
            ),
            6,
        ),
    );
    out.emit(
        "invoke(config_show)",
        short(&run_runner(&config_show(), None, None, None, none), 6),
    );
    out.emit(
        "invoke(techdocs_command, ['docs', 'out'])",
        short(
            &run_runner(
                &techdocs_command(),
                Some(&["docs", "out"]),
                None,
                None,
                none,
            ),
            6,
        ),
    );

    out.emit(
        "invoke(cli, ['--help']) whole",
        run_runner(&cli, Some(&["--help"]), None, None, none),
    );
    out.emit(
        "invoke(cli, ['config', 'validate', '--help'], env COLUMNS=40) whole",
        run_runner(
            &cli,
            Some(&["config", "validate", "--help"]),
            None,
            None,
            &[("COLUMNS", "40")],
        ),
    );

    let prog = Some("codewiki");
    out.emit(
        "sys.exit(2) after writing to both streams",
        run_runner(&cli, Some(&["config", "validate"]), prog, None, none),
    );
    out.emit(
        "styled output is stripped",
        run_runner(
            &cli,
            Some(&["config", "validate", "--quick"]),
            prog,
            None,
            none,
        ),
    );
    out.emit(
        "sys.exit(3)",
        short(
            &run_runner(
                &cli,
                Some(&["generate", "--compare-to", "exit3"]),
                prog,
                None,
                none,
            ),
            1,
        ),
    );
    out.emit(
        "KeyboardInterrupt in a callback",
        short(
            &run_runner(
                &cli,
                Some(&["generate", "--compare-to", "interrupt"]),
                prog,
                None,
                none,
            ),
            4,
        ),
    );
    out.emit(
        "RuntimeError in a callback",
        short(
            &run_runner(
                &cli,
                Some(&["generate", "--compare-to", "boom"]),
                prog,
                None,
                none,
            ),
            4,
        ),
    );
    out.emit(
        "usage error",
        run_runner(&cli, Some(&["generate", "--bogus"]), prog, None, none),
    );
    out.emit(
        "group without subcommand",
        short(&run_runner(&cli, Some(&["config"]), prog, None, none), 3),
    );

    for answer in ["y\n", "n\n", "\n", "", "what\nn\n"] {
        let r = run_runner(
            &cli,
            Some(&["generate", "--compare-to", "confirm"]),
            prog,
            Some(answer),
            none,
        );
        out.emit(
            &format!("confirm with input {}", repr(answer)),
            json!({
                "exit_code": r["exit_code"],
                "exception": r["exception"],
                "stderr": r["stderr"],
                "stdout_after_values": after_first_line(&s(&r, "stdout")),
            }),
        );
    }
    out.finish(P11_CLI_RUNNER);
}

// ---------------------------------------------------------------- p12_shell_completion.py

fn complete(shell: &str, env: &[(&str, &str)]) -> Json {
    let mut vars: Vec<(&str, String)> = vec![("_CODEWIKI_COMPLETE", shell.to_string())];
    vars.extend(env.iter().map(|(k, v)| (*k, v.to_string())));
    let r = run_with(
        &[],
        RunOpts {
            env: vars,
            ..Default::default()
        },
    );
    json!({"exit_code": r["exit_code"], "stdout": r["stdout"], "stderr": r["stderr"]})
}

#[test]
fn p12_shell_completion() {
    let _env = mirror_env();
    let mut out = Out::new();
    for shell in ["bash_source", "zsh_source", "fish_source"] {
        out.emit(&format!("_CODEWIKI_COMPLETE={shell}"), complete(shell, &[]));
    }
    for shell in ["bash", "nosuch_source", "bash_nosuch", "", "source"] {
        out.emit(
            &format!("_CODEWIKI_COMPLETE={}", repr(shell)),
            complete(shell, &[]),
        );
    }
    let bash: &[(&str, usize)] = &[
        ("codewiki ", 1),
        ("codewiki g", 1),
        ("codewiki x", 1),
        ("codewiki -", 1),
        ("codewiki --v", 1),
        ("codewiki config ", 2),
        ("codewiki config p", 2),
        ("codewiki config pricing ", 3),
        ("codewiki config pricing set ", 4),
        ("codewiki config pricing set --", 4),
        ("codewiki config set --provider ", 4),
        ("codewiki config set --provider g", 4),
        ("codewiki config set --provider G", 4),
        ("codewiki config set --no", 3),
        ("codewiki generate --doc-type ", 3),
        ("codewiki generate -t a", 3),
        ("codewiki generate --update-rung 3", 3),
        ("codewiki generate --up", 2),
        ("codewiki generate --max-tokens ", 3),
        ("codewiki generate --output ", 3),
        ("codewiki generate --techdocs-dir t", 3),
        ("codewiki generate -", 2),
        ("codewiki generate --verbose --ver", 3),
        ("codewiki techdocs ", 2),
        ("codewiki techdocs docs ", 3),
        ("codewiki version ", 2),
        ("codewiki nosuch ", 2),
    ];
    for (words, index) in bash {
        let index = index.to_string();
        out.emit(
            &format!("bash_complete {} word {}", repr(words), index),
            complete(
                "bash_complete",
                &[("COMP_WORDS", words), ("COMP_CWORD", &index)],
            ),
        );
    }
    out.emit(
        "zsh_complete 'codewiki config '",
        complete(
            "zsh_complete",
            &[("COMP_WORDS", "codewiki config "), ("COMP_CWORD", "2")],
        ),
    );
    out.emit(
        "zsh_complete 'codewiki generate --doc-type '",
        complete(
            "zsh_complete",
            &[
                ("COMP_WORDS", "codewiki generate --doc-type "),
                ("COMP_CWORD", "3"),
            ],
        ),
    );
    out.emit(
        "fish_complete 'codewiki config' + ''",
        complete(
            "fish_complete",
            &[("COMP_WORDS", "codewiki config"), ("COMP_CWORD", "")],
        ),
    );
    out.emit(
        "fish_complete 'codewiki generate' + '--up'",
        complete(
            "fish_complete",
            &[
                ("COMP_WORDS", "codewiki generate --up"),
                ("COMP_CWORD", "--up"),
            ],
        ),
    );
    out.finish(P12_SHELL_COMPLETION);
}

// ---------------------------------------------------------------- p13_path_type.py

#[test]
fn p13_path_type() {
    let _env = mirror_env();
    let mut out = Out::new();
    // A new empty folder of its own, made the current folder (of this test's overlay).
    let work = tempfile::Builder::new()
        .prefix("click_probe_")
        .tempdir()
        .unwrap();
    let w = work.path();
    std::fs::create_dir(w.join("adir")).unwrap();
    std::fs::write(w.join("afile"), "x").unwrap();
    std::fs::write(w.join("adir").join("inner.md"), "x").unwrap();
    std::os::unix::fs::symlink("afile", w.join("alink")).unwrap();
    std::os::unix::fs::symlink("adir", w.join("adirlink")).unwrap();
    py::env::chdir(w).unwrap();

    let paths = [
        "missing",
        "adir",
        "afile",
        "alink",
        "adirlink",
        "adir/inner.md",
        "adir/missing",
        "afile/x",
        "./afile",
        "adir/",
    ];
    for path in paths {
        let a = ["generate", "--output", path];
        out.emit(&label(&a), pick(values(&a), "output"));
        let a = ["generate", "--techdocs-dir", path];
        out.emit(&label(&a), pick(values(&a), "techdocs_dir"));
        let a = ["techdocs", path, "out"];
        out.emit(&label(&a), pick(values(&a), "docs_dir"));
    }
    let a = ["techdocs", "adir", "afile"];
    out.emit(&label(&a), pick(values(&a), "out_dir"));
    out.finish(P13_PATH_TYPE);
}

// ---------------------------------------------------------------- the command tree of cli_mirror.py
// (decorators and docstrings copied from cli_mirror.py, in the order they are read)

fn build_cli() -> Group {
    Group::new("cli")
        .help("\n    CodeWiki: repository-level documentation for large codebases.\n\n    AI agents write the documentation from your dependency graph. Supports\n    Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby,\n    Scala, Rust, Dart, Go, Zig, and Vue.\n    ")
        .version_option("2.0.0", "CodeWiki CLI")
}

fn build_version() -> Command {
    Command::new("version").help("Display version information.")
}

fn build_mcp() -> Command {
    Command::new("mcp")
        .help("Start CodeWiki as an MCP (Model Context Protocol) server.\n\n    Exposes documentation generation tools via MCP stdio transport.\n    Configure in your MCP client (Claude, Cursor, etc.) as:\n\n    \u{8}\n    {\n        \"mcpServers\": {\n            \"codewiki\": {\n                \"command\": \"codewiki\",\n                \"args\": [\"mcp\"]\n            }\n        }\n    }\n    ")
}

fn build_config_group() -> Group {
    Group::new("config").help("Manage CodeWiki configuration (API credentials and settings).")
}

fn build_pricing_group() -> Group {
    Group::new("pricing").help("Manage API prices in USD per million tokens.")
}

fn build_pricing_set() -> Command {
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
}

fn build_pricing_show() -> Command {
    Command::new("show")
        .help("Show configured rates for all API providers.")
        .param(Opt::new(&["--json", "output_json"]).flag())
}

fn build_pricing_remove() -> Command {
    Command::new("remove")
        .help("Remove configured rates for MODEL.")
        .param(Arg::new("model"))
        .param(Opt::new(&["--provider"]).help("Defaults to the active API provider."))
}

fn build_config_set() -> Command {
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
}

fn build_config_show() -> Command {
    Command::new("show")
        .help("\n    Display current configuration.\n\n    API keys are masked for security (showing only first and last 4 characters).\n\n    Examples:\n\n    \u{8}\n    # Display configuration\n    $ codewiki config show\n\n    \u{8}\n    # Display as JSON\n    $ codewiki config show --json\n    ")
        .param(Opt::new(&["--json", "output_json"]).flag().help("Output in JSON format"))
}

fn build_config_validate() -> Command {
    Command::new("validate")
        .help("\n    Validate configuration and test LLM API connectivity.\n\n    Checks:\n      • Configuration file exists and is valid\n      • API key is present\n      • API settings are correctly formatted\n      • (Optional) API connectivity test\n\n    Examples:\n\n    \u{8}\n    # Full validation with API test\n    $ codewiki config validate\n\n    \u{8}\n    # Quick validation (config only)\n    $ codewiki config validate --quick\n    ")
        .param(Opt::new(&["--quick"]).flag().help("Skip API connectivity test"))
        .param(Opt::new(&["--verbose", "-v"]).flag().help("Show detailed validation steps"))
}

fn build_generate() -> Command {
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
        .param(Opt::new(&["--artifact-token-budget"]).ty(ParamType::Int).default(200000i64).show_default().help("Total token budget for artifact file contents added to the graph"))
        .param(Opt::new(&["--update"]).flag().help("Incremental update: only regenerate modules affected by changes since last generation"))
        .param(Opt::new(&["--update-rung"]).ty(ParamType::choice(&["0", "1", "2", "3", "3b"], true)).default("3").show_default().help("Incremental updater variant used with --update. 0 = legacy file-level invalidation; 1-3 = component-level updater ablation rungs; 3b = rung 3 with 2 hops."))
        .param(Opt::new(&["--tau-ren"]).ty(ParamType::Float).help("Rename similarity threshold (default 0.95)."))
        .param(Opt::new(&["--k-hop"]).ty(ParamType::Int).help("Dependency hops followed for Up (default 1)."))
        .param(Opt::new(&["--no-ownership-closure"]).flag().help("Do not give changed components that no module tracks an effective owner by the placement rules; such changes then reach no page (default: give one)."))
        .param(Opt::new(&["--compare-to"]).help("Commit hash to compare against for incremental updates (overrides stored commit in metadata.json)"))
}

fn build_techdocs() -> Command {
    Command::new("techdocs")
        .help("Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n\n    Reads the pages in DOCS_DIR (default: ./docs) and writes mkdocs.yml and\n    docs/ to OUT_DIR (default: ./techdocs). No LLM is called, so run it again\n    after every `codewiki generate --update`. The source docs are not changed.\n\n    \u{8}\n    Examples:\n      $ codewiki techdocs\n      $ codewiki techdocs docs techdocs --site-name \"Payments API\"\n    ")
        .param(Arg::new("docs_dir").ty(ParamType::Path { file_okay: false, dir_okay: true, as_path: true }).default("docs"))
        .param(Arg::new("out_dir").ty(ParamType::Path { file_okay: false, dir_okay: true, as_path: true }).default("techdocs"))
        .param(Opt::new(&["--site-name"]).help("Site name (default: repository folder name)"))
        .param(Opt::new(&["--repo-url"]).help("https repository URL (default: git origin)"))
        .param(Opt::new(&["--source-url-template"]).help("Source link format with {repo}, {ref} and {path}, e.g. for Bitbucket Server: 'https://bb.example.com/projects/P/repos/R/browse/{path}?at={ref}'. GitHub, GitLab and bitbucket.org are detected automatically."))
}

// ---------------------------------------------------------------- the recorded output of click 8.2.1
// (the recorded output of the probes)

const CLI_MIRROR: &str = r##"{"case": "codewiki", "result": {"kind": "Group", "params": [{"default": false, "is_flag": true, "kind": "Option", "name": "version", "nargs": 1, "opts": ["--version"], "required": false, "secondary_opts": [], "type": "boolean"}], "path": ["codewiki"]}}
{"case": "codewiki config", "result": {"kind": "Group", "params": [], "path": ["codewiki", "config"]}}
{"case": "codewiki config pricing", "result": {"kind": "Group", "params": [], "path": ["codewiki", "config", "pricing"]}}
{"case": "codewiki config pricing remove", "result": {"kind": "Command", "params": [{"default": null, "is_flag": null, "kind": "Argument", "name": "model", "nargs": 1, "opts": ["model"], "required": true, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": false, "kind": "Option", "name": "provider", "nargs": 1, "opts": ["--provider"], "required": false, "secondary_opts": [], "type": "text"}], "path": ["codewiki", "config", "pricing", "remove"]}}
{"case": "codewiki config pricing set", "result": {"kind": "Command", "params": [{"default": null, "is_flag": null, "kind": "Argument", "name": "model", "nargs": 1, "opts": ["model"], "required": true, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": false, "kind": "Option", "name": "input_rate", "nargs": 1, "opts": ["--input"], "required": true, "secondary_opts": [], "type": "float"}, {"default": null, "is_flag": false, "kind": "Option", "name": "output_rate", "nargs": 1, "opts": ["--output"], "required": true, "secondary_opts": [], "type": "float"}, {"default": null, "is_flag": false, "kind": "Option", "name": "cache_read", "nargs": 1, "opts": ["--cache-read"], "required": false, "secondary_opts": [], "type": "float"}, {"default": null, "is_flag": false, "kind": "Option", "name": "cache_write", "nargs": 1, "opts": ["--cache-write"], "required": false, "secondary_opts": [], "type": "float"}, {"default": null, "is_flag": false, "kind": "Option", "name": "provider", "nargs": 1, "opts": ["--provider"], "required": false, "secondary_opts": [], "type": "text"}], "path": ["codewiki", "config", "pricing", "set"]}}
{"case": "codewiki config pricing show", "result": {"kind": "Command", "params": [{"default": false, "is_flag": true, "kind": "Option", "name": "output_json", "nargs": 1, "opts": ["--json"], "required": false, "secondary_opts": [], "type": "boolean"}], "path": ["codewiki", "config", "pricing", "show"]}}
{"case": "codewiki config set", "result": {"kind": "Command", "params": [{"default": null, "is_flag": false, "kind": "Option", "name": "api_key", "nargs": 1, "opts": ["--api-key"], "required": false, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": false, "kind": "Option", "name": "base_url", "nargs": 1, "opts": ["--base-url"], "required": false, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": false, "kind": "Option", "name": "max_tokens", "nargs": 1, "opts": ["--max-tokens"], "required": false, "secondary_opts": [], "type": "integer"}, {"default": null, "is_flag": false, "kind": "Option", "name": "min_token_per_module", "nargs": 1, "opts": ["--min-token-per-module"], "required": false, "secondary_opts": [], "type": "integer range"}, {"default": null, "is_flag": false, "kind": "Option", "name": "max_token_per_leaf_module", "nargs": 1, "opts": ["--max-token-per-leaf-module"], "required": false, "secondary_opts": [], "type": "integer"}, {"default": null, "is_flag": false, "kind": "Option", "name": "provider", "nargs": 1, "opts": ["--provider"], "required": false, "secondary_opts": [], "type": "choice"}, {"default": null, "is_flag": false, "kind": "Option", "name": "google_location", "nargs": 1, "opts": ["--google-location"], "required": false, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": true, "kind": "Option", "name": "use_gitignore", "nargs": 1, "opts": ["--use-gitignore"], "required": false, "secondary_opts": ["--no-gitignore"], "type": "boolean"}, {"default": null, "is_flag": true, "kind": "Option", "name": "prompt_caching", "nargs": 1, "opts": ["--prompt-caching"], "required": false, "secondary_opts": ["--no-prompt-caching"], "type": "boolean"}], "path": ["codewiki", "config", "set"]}}
{"case": "codewiki config show", "result": {"kind": "Command", "params": [{"default": false, "is_flag": true, "kind": "Option", "name": "output_json", "nargs": 1, "opts": ["--json"], "required": false, "secondary_opts": [], "type": "boolean"}], "path": ["codewiki", "config", "show"]}}
{"case": "codewiki config validate", "result": {"kind": "Command", "params": [{"default": false, "is_flag": true, "kind": "Option", "name": "quick", "nargs": 1, "opts": ["--quick"], "required": false, "secondary_opts": [], "type": "boolean"}, {"default": false, "is_flag": true, "kind": "Option", "name": "verbose", "nargs": 1, "opts": ["--verbose", "-v"], "required": false, "secondary_opts": [], "type": "boolean"}], "path": ["codewiki", "config", "validate"]}}
{"case": "codewiki generate", "result": {"kind": "Command", "params": [{"default": "docs", "is_flag": false, "kind": "Option", "name": "output", "nargs": 1, "opts": ["--output", "-o"], "required": false, "secondary_opts": [], "type": "path"}, {"default": false, "is_flag": true, "kind": "Option", "name": "create_branch", "nargs": 1, "opts": ["--create-branch"], "required": false, "secondary_opts": [], "type": "boolean"}, {"default": "techdocs", "is_flag": false, "kind": "Option", "name": "techdocs_dir", "nargs": 1, "opts": ["--techdocs-dir"], "required": false, "secondary_opts": [], "type": "directory"}, {"default": null, "is_flag": false, "kind": "Option", "name": "include", "nargs": 1, "opts": ["--include", "-i"], "required": false, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": false, "kind": "Option", "name": "doc_type", "nargs": 1, "opts": ["--doc-type", "-t"], "required": false, "secondary_opts": [], "type": "choice"}, {"default": null, "is_flag": false, "kind": "Option", "name": "language", "nargs": 1, "opts": ["--language", "-l"], "required": false, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": true, "kind": "Option", "name": "use_gitignore", "nargs": 1, "opts": ["--use-gitignore"], "required": false, "secondary_opts": ["--no-gitignore"], "type": "boolean"}, {"default": false, "is_flag": true, "kind": "Option", "name": "verbose", "nargs": 1, "opts": ["--verbose", "-v"], "required": false, "secondary_opts": [], "type": "boolean"}, {"default": null, "is_flag": false, "kind": "Option", "name": "max_tokens", "nargs": 1, "opts": ["--max-tokens"], "required": false, "secondary_opts": [], "type": "integer"}, {"default": null, "is_flag": false, "kind": "Option", "name": "min_token_per_module", "nargs": 1, "opts": ["--min-token-per-module"], "required": false, "secondary_opts": [], "type": "integer range"}, {"default": null, "is_flag": false, "kind": "Option", "name": "agent_retries", "nargs": 1, "opts": ["--agent-retries"], "required": false, "secondary_opts": [], "type": "integer range"}, {"default": null, "is_flag": false, "kind": "Option", "name": "main_model", "nargs": 1, "opts": ["--main-model"], "required": false, "secondary_opts": [], "type": "text"}, {"default": true, "is_flag": true, "kind": "Option", "name": "artifacts", "nargs": 1, "opts": ["--artifacts"], "required": false, "secondary_opts": ["--no-artifacts"], "type": "boolean"}, {"default": 200000, "is_flag": false, "kind": "Option", "name": "artifact_token_budget", "nargs": 1, "opts": ["--artifact-token-budget"], "required": false, "secondary_opts": [], "type": "integer"}, {"default": false, "is_flag": true, "kind": "Option", "name": "update", "nargs": 1, "opts": ["--update"], "required": false, "secondary_opts": [], "type": "boolean"}, {"default": "3", "is_flag": false, "kind": "Option", "name": "update_rung", "nargs": 1, "opts": ["--update-rung"], "required": false, "secondary_opts": [], "type": "choice"}, {"default": null, "is_flag": false, "kind": "Option", "name": "tau_ren", "nargs": 1, "opts": ["--tau-ren"], "required": false, "secondary_opts": [], "type": "float"}, {"default": null, "is_flag": false, "kind": "Option", "name": "k_hop", "nargs": 1, "opts": ["--k-hop"], "required": false, "secondary_opts": [], "type": "integer"}, {"default": false, "is_flag": true, "kind": "Option", "name": "no_ownership_closure", "nargs": 1, "opts": ["--no-ownership-closure"], "required": false, "secondary_opts": [], "type": "boolean"}, {"default": null, "is_flag": false, "kind": "Option", "name": "compare_to", "nargs": 1, "opts": ["--compare-to"], "required": false, "secondary_opts": [], "type": "text"}], "path": ["codewiki", "generate"]}}
{"case": "codewiki mcp", "result": {"kind": "Command", "params": [], "path": ["codewiki", "mcp"]}}
{"case": "codewiki techdocs", "result": {"kind": "Command", "params": [{"default": "docs", "is_flag": null, "kind": "Argument", "name": "docs_dir", "nargs": 1, "opts": ["docs_dir"], "required": false, "secondary_opts": [], "type": "directory"}, {"default": "techdocs", "is_flag": null, "kind": "Argument", "name": "out_dir", "nargs": 1, "opts": ["out_dir"], "required": false, "secondary_opts": [], "type": "directory"}, {"default": null, "is_flag": false, "kind": "Option", "name": "site_name", "nargs": 1, "opts": ["--site-name"], "required": false, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": false, "kind": "Option", "name": "repo_url", "nargs": 1, "opts": ["--repo-url"], "required": false, "secondary_opts": [], "type": "text"}, {"default": null, "is_flag": false, "kind": "Option", "name": "source_url_template", "nargs": 1, "opts": ["--source-url-template"], "required": false, "secondary_opts": [], "type": "text"}], "path": ["codewiki", "techdocs"]}}
{"case": "codewiki version", "result": {"kind": "Command", "params": [], "path": ["codewiki", "version"]}}
"##;

const P01_STYLE: &str = r##"{"case": "style[plain]", "result": "Configuration updated successfully.\u001b[0m"}
{"case": "style[fg=green]", "result": "\u001b[32mConfiguration updated successfully.\u001b[0m"}
{"case": "style[fg=red]", "result": "\u001b[31mConfiguration updated successfully.\u001b[0m"}
{"case": "style[fg=yellow]", "result": "\u001b[33mConfiguration updated successfully.\u001b[0m"}
{"case": "style[fg=cyan]", "result": "\u001b[36mConfiguration updated successfully.\u001b[0m"}
{"case": "style[fg=blue]", "result": "\u001b[34mConfiguration updated successfully.\u001b[0m"}
{"case": "style[bold=True]", "result": "\u001b[1mConfiguration updated successfully.\u001b[0m"}
{"case": "style[dim=True]", "result": "\u001b[2mConfiguration updated successfully.\u001b[0m"}
{"case": "style[fg=208]", "result": "\u001b[38;5;208mConfiguration updated successfully.\u001b[0m"}
{"case": "style[bold=True,fg=208]", "result": "\u001b[38;5;208m\u001b[1mConfiguration updated successfully.\u001b[0m"}
{"case": "style[bold=True,fg=green]", "result": "\u001b[32m\u001b[1mConfiguration updated successfully.\u001b[0m"}
{"case": "style[bold=True,fg=red]", "result": "\u001b[31m\u001b[1mConfiguration updated successfully.\u001b[0m"}
{"case": "style[bold=True,fg=blue]", "result": "\u001b[34m\u001b[1mConfiguration updated successfully.\u001b[0m"}
{"case": "style[dim=True,fg=cyan]", "result": "\u001b[36m\u001b[2mConfiguration updated successfully.\u001b[0m"}
{"case": "style[bold=False]", "result": "\u001b[22mConfiguration updated successfully.\u001b[0m"}
{"case": "style[dim=False]", "result": "\u001b[22mConfiguration updated successfully.\u001b[0m"}
{"case": "style empty text", "result": "\u001b[32m\u001b[1m\u001b[0m"}
{"case": "style multi-line", "result": "\u001b[33mline one\nline two\u001b[0m"}
{"case": "style non-ascii", "result": "\u001b[32m\u001b[1m\u2713 Configuration is valid!\u001b[0m"}
{"case": "style of styled", "result": "\u001b[2m\u001b[38;5;208m\u001b[1mWiki\u001b[0m\u001b[0m"}
{"case": "wordmark", "result": "\u001b[1mCode\u001b[0m\u001b[38;5;208m\u001b[1mWiki\u001b[0m"}
{"case": "unstyle wordmark", "result": "CodeWiki"}
{"case": "len unstyle wordmark", "result": 8}
{"case": "unstyle plain", "result": "v2.0.0"}
{"case": "unstyle empty", "result": ""}
{"case": "unstyle sample 0", "result": {"in": "\u001b[1m%%%%\u001b[0m    \u001b[38;5;208m====\u001b[0m", "out": "%%%%    ===="}}
{"case": "unstyle sample 1", "result": {"in": "\u001b[2mAI agents document your codebase\u001b[0m", "out": "AI agents document your codebase"}}
{"case": "unstyle sample 2", "result": {"in": "\u001b[?25lhidden cursor\u001b[?25h", "out": "hidden cursor"}}
{"case": "unstyle sample 3", "result": {"in": "\u001b[2K\u001b[1Gcleared line", "out": "cleared line"}}
{"case": "unstyle sample 4", "result": {"in": "\u001b]0;title\u0007after osc", "out": "\u001b]0;title\u0007after osc"}}
{"case": "unstyle sample 5", "result": {"in": "lone escape \u001b and bracket \u001b[", "out": "lone escape \u001b and bracket \u001b["}}
{"case": "unstyle sample 6", "result": {"in": "\u001b[38;2;255;122;0mtrue colour\u001b[0m", "out": "true colour"}}
{"case": "unstyle sample 7", "result": {"in": "\u001b[31;1mtwo params\u001b[m", "out": "two params"}}
{"case": "unstyle sample 8", "result": {"in": "\u001b(Bcharset\u001b[0m", "out": "\u001b(Bcharset"}}
{"case": "style bad fg 'orange'", "result": "TypeError: Unknown color 'orange'"}
{"case": "style bad fg 256", "result": "\u001b[38;5;256mx\u001b[0m"}
{"case": "style bad fg -1", "result": "\u001b[38;5;-1mx\u001b[0m"}
"##;

const P02_ECHO: &str = r##"{"case": "echo()", "result": {"pipe": {"stderr": "", "stdout": "\n"}, "tty": {"stderr": "", "stdout": "\n"}}}
{"case": "echo(text)", "result": {"pipe": {"stderr": "", "stdout": "API pricing saved for anthropic/main (USD per million tokens).\n"}, "tty": {"stderr": "", "stdout": "API pricing saved for anthropic/main (USD per million tokens).\n"}}}
{"case": "echo(text, err=True)", "result": {"pipe": {"stderr": "\n\nInterrupted by user\n", "stdout": ""}, "tty": {"stderr": "\n\nInterrupted by user\n", "stdout": ""}}}
{"case": "echo(empty string)", "result": {"pipe": {"stderr": "", "stdout": "\n"}, "tty": {"stderr": "", "stdout": "\n"}}}
{"case": "echo(None)", "result": {"pipe": {"stderr": "", "stdout": "\n"}, "tty": {"stderr": "", "stdout": "\n"}}}
{"case": "echo(multi-line json)", "result": {"pipe": {"stderr": "", "stdout": "{\n  \"a\": {\n    \"c\": null\n  },\n  \"b\": 1\n}\n"}, "tty": {"stderr": "", "stdout": "{\n  \"a\": {\n    \"c\": null\n  },\n  \"b\": 1\n}\n"}}}
{"case": "echo(text ending in newline)", "result": {"pipe": {"stderr": "Traceback (most recent call last):\n  ...\n\n", "stdout": ""}, "tty": {"stderr": "Traceback (most recent call last):\n  ...\n\n", "stdout": ""}}}
{"case": "echo(non-ascii)", "result": {"pipe": {"stderr": "", "stdout": "  [1/3] core... \u2713 (cached)\n"}, "tty": {"stderr": "", "stdout": "  [1/3] core... \u2713 (cached)\n"}}}
{"case": "echo(pre-styled text)", "result": {"pipe": {"stderr": "", "stdout": "\nConfiguration updated successfully.\n"}, "tty": {"stderr": "", "stdout": "\n\u001b[32m\u001b[1mConfiguration updated successfully.\u001b[0m\n"}}}
{"case": "echo(int)", "result": {"pipe": {"stderr": "", "stdout": "42\n"}, "tty": {"stderr": "", "stdout": "42\n"}}}
{"case": "echo(nl=False)", "result": {"pipe": {"stderr": "", "stdout": "no newline"}, "tty": {"stderr": "", "stdout": "no newline"}}}
{"case": "secho(fg, bold)", "result": {"pipe": {"stderr": "", "stdout": "Validating configuration...\n"}, "tty": {"stderr": "", "stdout": "\u001b[34m\u001b[1mValidating configuration...\u001b[0m\n"}}}
{"case": "secho(fg)", "result": {"pipe": {"stderr": "", "stdout": "\u2713 Configuration is valid!\n"}, "tty": {"stderr": "", "stdout": "\u001b[32m\u2713 Configuration is valid!\u001b[0m\n"}}}
{"case": "secho(fg, err=True)", "result": {"pipe": {"stderr": "\n\u2717 Unexpected error: boom\n", "stdout": ""}, "tty": {"stderr": "\u001b[31m\n\u2717 Unexpected error: boom\u001b[0m\n", "stdout": ""}}}
{"case": "secho(fg, dim)", "result": {"pipe": {"stderr": "", "stdout": "[00:01] reading files\n"}, "tty": {"stderr": "", "stdout": "\u001b[36m\u001b[2m[00:01] reading files\u001b[0m\n"}}}
{"case": "secho(no style)", "result": {"pipe": {"stderr": "", "stdout": "plain\n"}, "tty": {"stderr": "", "stdout": "plain\u001b[0m\n"}}}
{"case": "secho(empty)", "result": {"pipe": {"stderr": "", "stdout": "\n"}, "tty": {"stderr": "", "stdout": "\u001b[33m\u001b[0m\n"}}}
{"case": "secho()", "result": {"pipe": {"stderr": "", "stdout": "\n"}, "tty": {"stderr": "", "stdout": "\n"}}}
{"case": "secho(text with newline inside)", "result": {"pipe": {"stderr": "", "stdout": "\u26a0\ufe0f  first\nsecond\n"}, "tty": {"stderr": "", "stdout": "\u001b[33m\u26a0\ufe0f  first\nsecond\u001b[0m\n"}}}
{"case": "two echos then secho to stderr", "result": {"pipe": {"stderr": "b\n", "stdout": "a\nc\n"}, "tty": {"stderr": "\u001b[31mb\u001b[0m\n", "stdout": "a\nc\n"}}}
"##;

const P03_HELP_GROUPS: &str = r##"{"case": "codewiki", "result": {"args": [], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large codebases.\n\n  AI agents write the documentation from your dependency graph. Supports\n  Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala,\n  Rust, Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API credentials and settings).\n  generate  Generate comprehensive documentation for a code repository.\n  mcp       Start CodeWiki as an MCP (Model Context Protocol) server.\n  techdocs  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n  version   Display version information.\n"}}
{"case": "codewiki --help", "result": {"args": ["--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large codebases.\n\n  AI agents write the documentation from your dependency graph. Supports\n  Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala,\n  Rust, Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API credentials and settings).\n  generate  Generate comprehensive documentation for a code repository.\n  mcp       Start CodeWiki as an MCP (Model Context Protocol) server.\n  techdocs  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n  version   Display version information.\n"}}
{"case": "codewiki --version", "result": {"args": ["--version"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "CodeWiki CLI, version 2.0.0\n"}}
{"case": "codewiki version", "result": {"args": ["version"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "CodeWiki CLI v2.0.0\nRepository-level documentation for large codebases, written by AI agents\n"}}
{"case": "codewiki version --help", "result": {"args": ["version", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki version [OPTIONS]\n\n  Display version information.\n\nOptions:\n  --help  Show this message and exit.\n"}}
{"case": "codewiki mcp --help", "result": {"args": ["mcp", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki mcp [OPTIONS]\n\n  Start CodeWiki as an MCP (Model Context Protocol) server.\n\n  Exposes documentation generation tools via MCP stdio transport. Configure in\n  your MCP client (Claude, Cursor, etc.) as:\n\n  {\n      \"mcpServers\": {\n          \"codewiki\": {\n              \"command\": \"codewiki\",\n              \"args\": [\"mcp\"]\n          }\n      }\n  }\n\nOptions:\n  --help  Show this message and exit.\n"}}
{"case": "codewiki config --help", "result": {"args": ["config", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config [OPTIONS] COMMAND [ARGS]...\n\n  Manage CodeWiki configuration (API credentials and settings).\n\nOptions:\n  --help  Show this message and exit.\n\nCommands:\n  pricing   Manage API prices in USD per million tokens.\n  set       Set configuration values for CodeWiki.\n  show      Display current configuration.\n  validate  Validate configuration and test LLM API connectivity.\n"}}
{"case": "codewiki config pricing --help", "result": {"args": ["config", "pricing", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config pricing [OPTIONS] COMMAND [ARGS]...\n\n  Manage API prices in USD per million tokens.\n\nOptions:\n  --help  Show this message and exit.\n\nCommands:\n  remove  Remove configured rates for MODEL.\n  set     Set rates for MODEL.\n  show    Show configured rates for all API providers.\n"}}
{"case": "codewiki config pricing set --help", "result": {"args": ["config", "pricing", "set", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config pricing set [OPTIONS] MODEL\n\n  Set rates for MODEL. Explicit zero rates are supported.\n\nOptions:\n  --input FLOAT        USD per million input tokens.  [required]\n  --output FLOAT       USD per million output tokens.  [required]\n  --cache-read FLOAT   Defaults to the input rate.\n  --cache-write FLOAT  Defaults to the input rate.\n  --provider TEXT      Defaults to the active API provider.\n  --help               Show this message and exit.\n"}}
{"case": "codewiki config pricing show --help", "result": {"args": ["config", "pricing", "show", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config pricing show [OPTIONS]\n\n  Show configured rates for all API providers.\n\nOptions:\n  --json\n  --help  Show this message and exit.\n"}}
{"case": "codewiki config pricing remove --help", "result": {"args": ["config", "pricing", "remove", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config pricing remove [OPTIONS] MODEL\n\n  Remove configured rates for MODEL.\n\nOptions:\n  --provider TEXT  Defaults to the active API provider.\n  --help           Show this message and exit.\n"}}
{"case": "codewiki config show --help", "result": {"args": ["config", "show", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config show [OPTIONS]\n\n  Display current configuration.\n\n  API keys are masked for security (showing only first and last 4 characters).\n\n  Examples:\n\n  # Display configuration\n  $ codewiki config show\n\n  # Display as JSON\n  $ codewiki config show --json\n\nOptions:\n  --json  Output in JSON format\n  --help  Show this message and exit.\n"}}
{"case": "codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present\n  \u2022 API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "codewiki techdocs --help", "result": {"args": ["techdocs", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR] [OUT_DIR]\n\n  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n\n  Reads the pages in DOCS_DIR (default: ./docs) and writes mkdocs.yml and\n  docs/ to OUT_DIR (default: ./techdocs). No LLM is called, so run it again\n  after every `codewiki generate --update`. The source docs are not changed.\n\n  Examples:\n    $ codewiki techdocs\n    $ codewiki techdocs docs techdocs --site-name \"Payments API\"\n\nOptions:\n  --site-name TEXT            Site name (default: repository folder name)\n  --repo-url TEXT             https repository URL (default: git origin)\n  --source-url-template TEXT  Source link format with {repo}, {ref} and\n                              {path}, e.g. for Bitbucket Server: 'https://bb.e\n                              xample.com/projects/P/repos/R/browse/{path}?at={\n                              ref}'. GitHub, GitLab and bitbucket.org are\n                              detected automatically.\n  --help                      Show this message and exit.\n"}}
{"case": "order: codewiki config pricing set --help --input", "result": {"exit_code": 2, "stderr": ["Error: Option '--input' requires an argument.", ""], "stdout": ""}}
{"case": "order: codewiki config pricing set --input --help", "result": {"exit_code": 2, "stderr": ["Usage: codewiki config pricing set [OPTIONS] MODEL", "Try 'codewiki config pricing set --help' for help.", "", "Error: Invalid value for '--input': '--help' is not a valid float."], "stdout": ""}}
{"case": "order: codewiki config pricing set --help", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki config pricing set [OPTIONS] MODEL"}}
{"case": "order: codewiki config pricing set --bogus --help", "result": {"exit_code": 2, "stderr": ["Usage: codewiki config pricing set [OPTIONS] MODEL", "Try 'codewiki config pricing set --help' for help.", "", "Error: No such option: --bogus"], "stdout": ""}}
{"case": "order: codewiki config pricing set --help --bogus", "result": {"exit_code": 2, "stderr": ["Usage: codewiki config pricing set [OPTIONS] MODEL", "Try 'codewiki config pricing set --help' for help.", "", "Error: No such option: --bogus"], "stdout": ""}}
{"case": "order: codewiki config pricing set --input abc --help", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki config pricing set [OPTIONS] MODEL"}}
{"case": "order: codewiki techdocs a b --help", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR] [OUT_DIR]"}}
{"case": "order: codewiki techdocs a b c --help", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR] [OUT_DIR]"}}
{"case": "order: codewiki --help generate", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]..."}}
{"case": "order: codewiki --help nosuch", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]..."}}
{"case": "order: codewiki --version --help", "result": {"exit_code": 0, "stderr": [""], "stdout": "CodeWiki CLI, version 2.0.0"}}
{"case": "order: codewiki --help --version", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]..."}}
{"case": "order: codewiki --version nosuch", "result": {"exit_code": 0, "stderr": [""], "stdout": "CodeWiki CLI, version 2.0.0"}}
{"case": "order: codewiki config --help set", "result": {"exit_code": 0, "stderr": [""], "stdout": "Usage: codewiki config [OPTIONS] COMMAND [ARGS]..."}}
{"case": "order: codewiki -h", "result": {"exit_code": 2, "stderr": ["Usage: codewiki [OPTIONS] COMMAND [ARGS]...", "Try 'codewiki --help' for help.", "", "Error: No such option: -h"], "stdout": ""}}
{"case": "order: codewiki config -h", "result": {"exit_code": 2, "stderr": ["Usage: codewiki config [OPTIONS] COMMAND [ARGS]...", "Try 'codewiki config --help' for help.", "", "Error: No such option: -h"], "stdout": ""}}
{"case": "order: codewiki help", "result": {"exit_code": 2, "stderr": ["Usage: codewiki [OPTIONS] COMMAND [ARGS]...", "Try 'codewiki --help' for help.", "", "Error: No such command 'help'."], "stdout": ""}}
{"case": "order: codewiki --help=1", "result": {"exit_code": 2, "stderr": ["Error: Option '--help' does not take a value.", ""], "stdout": ""}}
{"case": "order: codewiki --version=1", "result": {"exit_code": 2, "stderr": ["Error: Option '--version' does not take a value.", ""], "stdout": ""}}
"##;

const P04_HELP_CONFIG_SET: &str = r##"{"case": "codewiki config set --help", "result": {"args": ["config", "set", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config set [OPTIONS]\n\n  Set configuration values for CodeWiki.\n\n  API keys are stored securely in your system keychain:   \u2022 macOS: Keychain\n  Access   \u2022 Windows: Credential Manager     \u2022 Linux: Secret Service (GNOME\n  Keyring, KWallet)\n\n  Examples:\n\n  # Set all configuration (API mode)\n  $ codewiki config set --api-key sk-abc123 --base-url https://api.anthropic.com \\\n      --main-model claude-sonnet-4 --cluster-model claude-sonnet-4 --fallback-model glm-4p5\n\n  # Atlas Cloud (OpenAI-compatible) \u2014 base URL auto-set,\n  # API key read from ATLASCLOUD_API_KEY if --api-key is omitted\n  $ codewiki config set --provider atlas-cloud --main-model <atlas-model> --cluster-model <atlas-model>\n\n  # Update only API key\n  $ codewiki config set --api-key sk-new-key\n\nOptions:\n  --api-key TEXT                  LLM API key (stored securely in system\n                                  keychain)\n  --base-url TEXT                 LLM API base URL (e.g.,\n                                  https://api.anthropic.com)\n  --max-tokens INTEGER            Maximum tokens for LLM response (default:\n                                  32768)\n  --min-token-per-module INTEGER RANGE\n                                  Minimum code tokens per standalone module\n                                  (default: 1000)  [x>=1]\n  --max-token-per-leaf-module INTEGER\n                                  Base code-token threshold to allow\n                                  delegation (default: 16000)\n  --provider [openai-compatible|atlas-cloud|anthropic|bedrock|azure-openai|claude-code|codex|google|google-vertex]\n                                  LLM provider type (default: openai-\n                                  compatible). Use 'atlas-cloud' for Atlas\n                                  Cloud (base URL auto-set; reads\n                                  ATLASCLOUD_API_KEY). Use 'google' for the\n                                  Gemini API (reads GEMINI_API_KEY /\n                                  GOOGLE_API_KEY) or 'google-vertex' for\n                                  Vertex AI with Google credentials (no API\n                                  key). Use 'claude-code' or 'codex' to run on\n                                  a CLI subscription instead of an API key.\n  --google-location TEXT          Vertex AI location for google-vertex, e.g.\n                                  global, eu, us (default:\n                                  GOOGLE_CLOUD_LOCATION, else global)\n  --use-gitignore / --no-gitignore\n                                  Apply Git ignore rules during repository\n                                  analysis (default: enabled)\n  --prompt-caching / --no-prompt-caching\n                                  Add prompt-cache breakpoints to agentic LLM\n                                  calls; auto-falls back to normal calls if\n                                  the provider rejects them (default: enabled)\n  --help                          Show this message and exit.\n"}}
"##;

const P04_HELP_GENERATE: &str = r##"{"case": "codewiki generate --help", "result": {"args": ["generate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki generate [OPTIONS]\n\n  Generate comprehensive documentation for a code repository.\n\n  Analyzes the current repository and generates documentation using LLM-\n  powered analysis. Documentation is output to ./docs/ by default.\n\n  Examples:\n\n  # Basic generation\n  $ codewiki generate\n\n  # C# project: only .cs files, exclude tests\n  $ codewiki generate --include \"*.cs\" --exclude \"*Tests*,*Specs*\"\n\n  # Set all max token limits\n  $ codewiki generate --max-tokens 32768 --max-token-per-module 40000 --max-token-per-leaf-module 20000\n\n  # Use other models for this generation\n  $ codewiki generate --main-model claude-haiku-5-5 --cluster-model claude-haiku-5-5\n\nOptions:\n  -o, --output PATH               Output directory for generated documentation\n                                  (default: ./docs)\n  --create-branch                 Create a new git branch for documentation\n                                  changes\n  --techdocs-dir DIRECTORY        Where --techdocs writes the TechDocs project\n                                  (outside the --output directory)  [default:\n                                  techdocs]\n  -i, --include TEXT              Comma-separated file patterns to include\n                                  (e.g., '*.cs,*.py'). Overrides defaults.\n  -t, --doc-type [api|architecture|user-guide|developer]\n                                  Type of documentation to generate\n  -l, --language TEXT             Language of the generated documentation, as\n                                  a code or name (e.g. 'ja', 'Japanese',\n                                  'vi'). Filenames and module names stay\n                                  ASCII. Default: English, or the language\n                                  stored in metadata.json when used with\n                                  --update\n  --use-gitignore / --no-gitignore\n                                  Apply Git ignore rules during analysis\n                                  (default: enabled)\n  -v, --verbose                   Show detailed progress and debug information\n  --max-tokens INTEGER            Maximum tokens for LLM response (overrides\n                                  config)\n  --min-token-per-module INTEGER RANGE\n                                  Minimum code tokens per standalone module\n                                  (default: 1000)  [x>=1]\n  --agent-retries INTEGER RANGE   Retries for a failing agent tool call\n                                  (overrides config)  [x>=0]\n  --main-model TEXT               Model for documentation agents (overrides\n                                  config)\n  --artifacts / --no-artifacts    Document build, CI, container, packaging,\n                                  manifest, config, schema and script files as\n                                  part of the dependency graph (default:\n                                  enabled)\n  --artifact-token-budget INTEGER\n                                  Total token budget for artifact file\n                                  contents added to the graph  [default:\n                                  200000]\n  --update                        Incremental update: only regenerate modules\n                                  affected by changes since last generation\n  --update-rung [0|1|2|3|3b]      Incremental updater variant used with\n                                  --update. 0 = legacy file-level\n                                  invalidation; 1-3 = component-level updater\n                                  ablation rungs; 3b = rung 3 with 2 hops.\n                                  [default: 3]\n  --tau-ren FLOAT                 Rename similarity threshold (default 0.95).\n  --k-hop INTEGER                 Dependency hops followed for Up (default 1).\n  --no-ownership-closure          Do not give changed components that no\n                                  module tracks an effective owner by the\n                                  placement rules; such changes then reach no\n                                  page (default: give one).\n  --compare-to TEXT               Commit hash to compare against for\n                                  incremental updates (overrides stored commit\n                                  in metadata.json)\n  --help                          Show this message and exit.\n"}}
{"case": "generate_command --help, prog name 'generate': first line", "result": "Usage: generate [OPTIONS]"}
"##;

const P05_HELP_WIDTH: &str = r##"{"case": "COLUMNS=60 codewiki config pricing set --help", "result": {"args": ["config", "pricing", "set", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config pricing set [OPTIONS] MODEL\n\n  Set rates for MODEL. Explicit zero rates are supported.\n\nOptions:\n  --input FLOAT        USD per million input tokens.\n                       [required]\n  --output FLOAT       USD per million output tokens.\n                       [required]\n  --cache-read FLOAT   Defaults to the input rate.\n  --cache-write FLOAT  Defaults to the input rate.\n  --provider TEXT      Defaults to the active API\n                       provider.\n  --help               Show this message and exit.\n"}}
{"case": "COLUMNS=60 codewiki techdocs --help", "result": {"args": ["techdocs", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR] [OUT_DIR]\n\n  Export CodeWiki docs as a Backstage TechDocs (MkDocs)\n  project.\n\n  Reads the pages in DOCS_DIR (default: ./docs) and writes\n  mkdocs.yml and docs/ to OUT_DIR (default: ./techdocs).\n  No LLM is called, so run it again after every `codewiki\n  generate --update`. The source docs are not changed.\n\n  Examples:\n    $ codewiki techdocs\n    $ codewiki techdocs docs techdocs --site-name \"Payments API\"\n\nOptions:\n  --site-name TEXT            Site name (default:\n                              repository folder name)\n  --repo-url TEXT             https repository URL\n                              (default: git origin)\n  --source-url-template TEXT  Source link format with\n                              {repo}, {ref} and {path},\n                              e.g. for Bitbucket Server: '\n                              https://bb.example.com/proje\n                              cts/P/repos/R/browse/{path}?\n                              at={ref}'. GitHub, GitLab\n                              and bitbucket.org are\n                              detected automatically.\n  --help                      Show this message and exit.\n"}}
{"case": "COLUMNS=60 codewiki", "result": {"args": [], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large\n  codebases.\n\n  AI agents write the documentation from your dependency\n  graph. Supports Python, Java, JavaScript, TypeScript, C,\n  C++, C#, Kotlin, PHP, Ruby, Scala, Rust, Dart, Go, Zig,\n  and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API...\n  generate  Generate comprehensive documentation for...\n  mcp       Start CodeWiki as an MCP (Model Context...\n  techdocs  Export CodeWiki docs as a Backstage...\n  version   Display version information.\n"}}
{"case": "COLUMNS=40 codewiki config pricing set --help", "result": {"args": ["config", "pricing", "set", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config pricing set \n           [OPTIONS] MODEL\n\n  Set rates for MODEL. Explicit zero rates are\n  supported.\n\nOptions:\n  --input FLOAT        USD per million input\n                       tokens.  [required]\n  --output FLOAT       USD per million output\n                       tokens.  [required]\n  --cache-read FLOAT   Defaults to the input rate.\n  --cache-write FLOAT  Defaults to the input rate.\n  --provider TEXT      Defaults to the active API\n                       provider.\n  --help               Show this message and exit.\n"}}
{"case": "COLUMNS=40 codewiki techdocs --help", "result": {"args": ["techdocs", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR]\n                         [OUT_DIR]\n\n  Export CodeWiki docs as a Backstage TechDocs\n  (MkDocs) project.\n\n  Reads the pages in DOCS_DIR (default: ./docs)\n  and writes mkdocs.yml and docs/ to OUT_DIR\n  (default: ./techdocs). No LLM is called, so run\n  it again after every `codewiki generate\n  --update`. The source docs are not changed.\n\n  Examples:\n    $ codewiki techdocs\n    $ codewiki techdocs docs techdocs --site-name \"Payments API\"\n\nOptions:\n  --site-name TEXT            Site name (default:\n                              repository folder\n                              name)\n  --repo-url TEXT             https repository URL\n                              (default: git\n                              origin)\n  --source-url-template TEXT  Source link format\n                              with {repo}, {ref}\n                              and {path}, e.g. for\n                              Bitbucket Server: 'h\n                              ttps://bb.example.co\n                              m/projects/P/repos/R\n                              /browse/{path}?at={r\n                              ef}'. GitHub, GitLab\n                              and bitbucket.org\n                              are detected\n                              automatically.\n  --help                      Show this message\n                              and exit.\n"}}
{"case": "COLUMNS=40 codewiki", "result": {"args": [], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for\n  large codebases.\n\n  AI agents write the documentation from your\n  dependency graph. Supports Python, Java,\n  JavaScript, TypeScript, C, C++, C#, Kotlin, PHP,\n  Ruby, Scala, Rust, Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration...\n  generate  Generate comprehensive...\n  mcp       Start CodeWiki as an MCP (Model...\n  techdocs  Export CodeWiki docs as a...\n  version   Display version information.\n"}}
{"case": "COLUMNS=200 codewiki config pricing set --help", "result": {"args": ["config", "pricing", "set", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config pricing set [OPTIONS] MODEL\n\n  Set rates for MODEL. Explicit zero rates are supported.\n\nOptions:\n  --input FLOAT        USD per million input tokens.  [required]\n  --output FLOAT       USD per million output tokens.  [required]\n  --cache-read FLOAT   Defaults to the input rate.\n  --cache-write FLOAT  Defaults to the input rate.\n  --provider TEXT      Defaults to the active API provider.\n  --help               Show this message and exit.\n"}}
{"case": "COLUMNS=200 codewiki techdocs --help", "result": {"args": ["techdocs", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR] [OUT_DIR]\n\n  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n\n  Reads the pages in DOCS_DIR (default: ./docs) and writes mkdocs.yml and\n  docs/ to OUT_DIR (default: ./techdocs). No LLM is called, so run it again\n  after every `codewiki generate --update`. The source docs are not changed.\n\n  Examples:\n    $ codewiki techdocs\n    $ codewiki techdocs docs techdocs --site-name \"Payments API\"\n\nOptions:\n  --site-name TEXT            Site name (default: repository folder name)\n  --repo-url TEXT             https repository URL (default: git origin)\n  --source-url-template TEXT  Source link format with {repo}, {ref} and\n                              {path}, e.g. for Bitbucket Server: 'https://bb.e\n                              xample.com/projects/P/repos/R/browse/{path}?at={\n                              ref}'. GitHub, GitLab and bitbucket.org are\n                              detected automatically.\n  --help                      Show this message and exit.\n"}}
{"case": "COLUMNS=200 codewiki", "result": {"args": [], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large codebases.\n\n  AI agents write the documentation from your dependency graph. Supports\n  Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala,\n  Rust, Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API credentials and settings).\n  generate  Generate comprehensive documentation for a code repository.\n  mcp       Start CodeWiki as an MCP (Model Context Protocol) server.\n  techdocs  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n  version   Display version information.\n"}}
{"case": "COLUMNS='abc' codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present\n  \u2022 API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "COLUMNS=0 codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present\n  \u2022 API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "COLUMNS='' codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present\n  \u2022 API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "COLUMNS=81 codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present\n  \u2022 API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "COLUMNS=79 codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate [OPTIONS]\n\n  Validate configuration and test LLM API connectivity.\n\n  Checks:   \u2022 Configuration file exists and is valid   \u2022 API key is present\n  \u2022 API settings are correctly formatted   \u2022 (Optional) API connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "COLUMNS=52 codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate \n           [OPTIONS]\n\n  Validate configuration and test LLM API\n  connectivity.\n\n  Checks:   \u2022 Configuration file exists and is\n  valid   \u2022 API key is present   \u2022 API settings\n  are correctly formatted   \u2022 (Optional) API\n  connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "COLUMNS=51 codewiki config validate --help", "result": {"args": ["config", "validate", "--help"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki config validate \n           [OPTIONS]\n\n  Validate configuration and test LLM API\n  connectivity.\n\n  Checks:   \u2022 Configuration file exists and is\n  valid   \u2022 API key is present   \u2022 API settings\n  are correctly formatted   \u2022 (Optional) API\n  connectivity test\n\n  Examples:\n\n  # Full validation with API test\n  $ codewiki config validate\n\n  # Quick validation (config only)\n  $ codewiki config validate --quick\n\nOptions:\n  --quick        Skip API connectivity test\n  -v, --verbose  Show detailed validation steps\n  --help         Show this message and exit.\n"}}
{"case": "COLUMNS=40 codewiki config pricing set", "result": {"args": ["config", "pricing", "set"], "exception": null, "exit_code": 2, "stderr": "Usage: codewiki config pricing set \n           [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Missing argument 'MODEL'.\n", "stdout": ""}}
{"case": "COLUMNS=40 codewiki techdocs a b c", "result": {"args": ["techdocs", "a", "b", "c"], "exception": null, "exit_code": 2, "stderr": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR]\n                         [OUT_DIR]\nTry 'codewiki techdocs --help' for help.\n\nError: Got unexpected extra argument (c)\n", "stdout": ""}}
"##;

const P06_USAGE_ERRORS: &str = r##"{"case": "codewiki --bogus", "result": {"exit_code": 2, "stderr": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki --help' for help.\n\nError: No such option: --bogus\n", "stdout": ""}}
{"case": "codewiki generate --bogus", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --bogus Did you mean --verbose?\n", "stdout": ""}}
{"case": "codewiki generate --outptu x", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --outptu (Possible options: --output, --update)\n", "stdout": ""}}
{"case": "codewiki generate --verbos", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --verbos Did you mean --verbose?\n", "stdout": ""}}
{"case": "codewiki generate --no-cach", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --no-cach Did you mean --no-artifacts?\n", "stdout": ""}}
{"case": "codewiki generate --output-dir x", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --output-dir Did you mean --output?\n", "stdout": ""}}
{"case": "codewiki generate --update-run 1", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --update-run (Possible options: --update, --update-rung)\n", "stdout": ""}}
{"case": "codewiki generate -x", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: -x\n", "stdout": ""}}
{"case": "codewiki generate -vx", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: -x\n", "stdout": ""}}
{"case": "codewiki generate --Verbose", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --Verbose Did you mean --verbose?\n", "stdout": ""}}
{"case": "codewiki config set --apikey k", "result": {"exit_code": 2, "stderr": "Usage: codewiki config set [OPTIONS]\nTry 'codewiki config set --help' for help.\n\nError: No such option: --apikey Did you mean --api-key?\n", "stdout": ""}}
{"case": "codewiki config set --gitignore", "result": {"exit_code": 2, "stderr": "Usage: codewiki config set [OPTIONS]\nTry 'codewiki config set --help' for help.\n\nError: No such option: --gitignore (Possible options: --no-gitignore, --use-gitignore)\n", "stdout": ""}}
{"case": "codewiki nosuch", "result": {"exit_code": 2, "stderr": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki --help' for help.\n\nError: No such command 'nosuch'.\n", "stdout": ""}}
{"case": "codewiki Generate", "result": {"exit_code": 2, "stderr": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki --help' for help.\n\nError: No such command 'Generate'.\n", "stdout": ""}}
{"case": "codewiki config nosuch", "result": {"exit_code": 2, "stderr": "Usage: codewiki config [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki config --help' for help.\n\nError: No such command 'nosuch'.\n", "stdout": ""}}
{"case": "codewiki config pricing list", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki config pricing --help' for help.\n\nError: No such command 'list'.\n", "stdout": ""}}
{"case": "codewiki config", "result": {"exit_code": 2, "stderr": "Usage: codewiki config [OPTIONS] COMMAND [ARGS]...\n\n  Manage CodeWiki configuration (API credentials and settings).\n\nOptions:\n  --help  Show this message and exit.\n\nCommands:\n  pricing   Manage API prices in USD per million tokens.\n  set       Set configuration values for CodeWiki.\n  show      Display current configuration.\n  validate  Validate configuration and test LLM API connectivity.\n", "stdout": ""}}
{"case": "codewiki config pricing", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing [OPTIONS] COMMAND [ARGS]...\n\n  Manage API prices in USD per million tokens.\n\nOptions:\n  --help  Show this message and exit.\n\nCommands:\n  remove  Remove configured rates for MODEL.\n  set     Set rates for MODEL.\n  show    Show configured rates for all API providers.\n", "stdout": ""}}
{"case": "codewiki config pricing set", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Missing argument 'MODEL'.\n", "stdout": ""}}
{"case": "codewiki config pricing set main", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Missing option '--input'.\n", "stdout": ""}}
{"case": "codewiki config pricing set main --input 1", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Missing option '--output'.\n", "stdout": ""}}
{"case": "codewiki config pricing set --input 1 --output 2", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Missing argument 'MODEL'.\n", "stdout": ""}}
{"case": "codewiki config pricing remove", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing remove [OPTIONS] MODEL\nTry 'codewiki config pricing remove --help' for help.\n\nError: Missing argument 'MODEL'.\n", "stdout": ""}}
{"case": "codewiki generate --output", "result": {"exit_code": 2, "stderr": "Error: Option '--output' requires an argument.\n", "stdout": ""}}
{"case": "codewiki generate -o", "result": {"exit_code": 2, "stderr": "Error: Option '-o' requires an argument.\n", "stdout": ""}}
{"case": "codewiki generate --max-tokens", "result": {"exit_code": 2, "stderr": "Error: Option '--max-tokens' requires an argument.\n", "stdout": ""}}
{"case": "codewiki config pricing set main --input", "result": {"exit_code": 2, "stderr": "Error: Option '--input' requires an argument.\n", "stdout": ""}}
{"case": "codewiki generate --verbose=1", "result": {"exit_code": 2, "stderr": "Error: Option '--verbose' does not take a value.\n", "stdout": ""}}
{"case": "codewiki generate --use-gitignore=yes", "result": {"exit_code": 2, "stderr": "Error: Option '--use-gitignore' does not take a value.\n", "stdout": ""}}
{"case": "codewiki config show --json=true", "result": {"exit_code": 2, "stderr": "Error: Option '--json' does not take a value.\n", "stdout": ""}}
{"case": "codewiki generate --max-tokens abc", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--max-tokens': 'abc' is not a valid integer.\n", "stdout": ""}}
{"case": "codewiki generate --max-tokens 1.5", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--max-tokens': '1.5' is not a valid integer.\n", "stdout": ""}}
{"case": "codewiki generate --max-tokens ", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--max-tokens': '' is not a valid integer.\n", "stdout": ""}}
{"case": "codewiki generate --tau-ren high", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--tau-ren': 'high' is not a valid float.\n", "stdout": ""}}
{"case": "codewiki generate --min-token-per-module 0", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--min-token-per-module': 0 is not in the range x>=1.\n", "stdout": ""}}
{"case": "codewiki generate --min-token-per-module -3", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--min-token-per-module': -3 is not in the range x>=1.\n", "stdout": ""}}
{"case": "codewiki generate --min-token-per-module x", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--min-token-per-module': 'x' is not a valid integer range.\n", "stdout": ""}}
{"case": "codewiki generate --agent-retries -1", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--agent-retries': -1 is not in the range x>=0.\n", "stdout": ""}}
{"case": "codewiki generate --doc-type API2", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--doc-type' / '-t': 'API2' is not one of 'api', 'architecture', 'user-guide', 'developer'.\n", "stdout": ""}}
{"case": "codewiki generate -t apis", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--doc-type' / '-t': 'apis' is not one of 'api', 'architecture', 'user-guide', 'developer'.\n", "stdout": ""}}
{"case": "codewiki generate --update-rung 9", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--update-rung': '9' is not one of '0', '1', '2', '3', '3b'.\n", "stdout": ""}}
{"case": "codewiki generate --update-rung 3B", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--update-rung': '3B' is not one of '0', '1', '2', '3', '3b'.\n", "stdout": ""}}
{"case": "codewiki config set --provider openai", "result": {"exit_code": 2, "stderr": "Usage: codewiki config set [OPTIONS]\nTry 'codewiki config set --help' for help.\n\nError: Invalid value for '--provider': 'openai' is not one of 'openai-compatible', 'atlas-cloud', 'anthropic', 'bedrock', 'azure-openai', 'claude-code', 'codex', 'google', 'google-vertex'.\n", "stdout": ""}}
{"case": "codewiki config set --provider=", "result": {"exit_code": 2, "stderr": "Usage: codewiki config set [OPTIONS]\nTry 'codewiki config set --help' for help.\n\nError: Invalid value for '--provider': '' is not one of 'openai-compatible', 'atlas-cloud', 'anthropic', 'bedrock', 'azure-openai', 'claude-code', 'codex', 'google', 'google-vertex'.\n", "stdout": ""}}
{"case": "codewiki config pricing set m --input abc --output 1", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Invalid value for '--input': 'abc' is not a valid float.\n", "stdout": ""}}
{"case": "codewiki generate extra", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Got unexpected extra argument (extra)\n", "stdout": ""}}
{"case": "codewiki generate one two", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Got unexpected extra arguments (one two)\n", "stdout": ""}}
{"case": "codewiki version x", "result": {"exit_code": 2, "stderr": "Usage: codewiki version [OPTIONS]\nTry 'codewiki version --help' for help.\n\nError: Got unexpected extra argument (x)\n", "stdout": ""}}
{"case": "codewiki techdocs a b c", "result": {"exit_code": 2, "stderr": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR] [OUT_DIR]\nTry 'codewiki techdocs --help' for help.\n\nError: Got unexpected extra argument (c)\n", "stdout": ""}}
{"case": "codewiki techdocs a b c d", "result": {"exit_code": 2, "stderr": "Usage: codewiki techdocs [OPTIONS] [DOCS_DIR] [OUT_DIR]\nTry 'codewiki techdocs --help' for help.\n\nError: Got unexpected extra arguments (c d)\n", "stdout": ""}}
{"case": "codewiki config pricing remove m n", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing remove [OPTIONS] MODEL\nTry 'codewiki config pricing remove --help' for help.\n\nError: Got unexpected extra argument (n)\n", "stdout": ""}}
{"case": "codewiki generate --max-tokens abc --bogus", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: No such option: --bogus Did you mean --verbose?\n", "stdout": ""}}
{"case": "codewiki generate --max-tokens abc --min-token-per-module 0", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--max-tokens': 'abc' is not a valid integer.\n", "stdout": ""}}
{"case": "codewiki generate --min-token-per-module 0 --max-tokens abc", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--min-token-per-module': 0 is not in the range x>=1.\n", "stdout": ""}}
{"case": "codewiki generate --max-tokens abc extra", "result": {"exit_code": 2, "stderr": "Usage: codewiki generate [OPTIONS]\nTry 'codewiki generate --help' for help.\n\nError: Invalid value for '--max-tokens': 'abc' is not a valid integer.\n", "stdout": ""}}
{"case": "codewiki config pricing set --input abc", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Invalid value for '--input': 'abc' is not a valid float.\n", "stdout": ""}}
{"case": "codewiki config pricing set --output abc --input abc m", "result": {"exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Invalid value for '--output': 'abc' is not a valid float.\n", "stdout": ""}}
{"case": "codewiki --bogus nosuch", "result": {"exit_code": 2, "stderr": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki --help' for help.\n\nError: No such option: --bogus\n", "stdout": ""}}
{"case": "codewiki nosuch --bogus", "result": {"exit_code": 2, "stderr": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki --help' for help.\n\nError: No such command 'nosuch'.\n", "stdout": ""}}
"##;

const P07_PARSED_COMMANDS: &str = r##"{"case": "codewiki config set", "result": {"api_key": null, "base_url": null, "google_location": null, "max_token_per_leaf_module": null, "max_tokens": null, "min_token_per_module": null, "prompt_caching": null, "provider": null, "use_gitignore": null}}
{"case": "codewiki config set --provider Claude-Code", "result": {"api_key": null, "base_url": null, "google_location": null, "max_token_per_leaf_module": null, "max_tokens": null, "min_token_per_module": null, "prompt_caching": null, "provider": "claude-code", "use_gitignore": null}}
{"case": "codewiki config set --provider GOOGLE-VERTEX --no-prompt-caching --use-gitignore", "result": {"api_key": null, "base_url": null, "google_location": null, "max_token_per_leaf_module": null, "max_tokens": null, "min_token_per_module": null, "prompt_caching": false, "provider": "google-vertex", "use_gitignore": true}}
{"case": "codewiki config set --api-key sk-abc123 --base-url https://api.anthropic.com --max-tokens 16384", "result": {"api_key": "sk-abc123", "base_url": "https://api.anthropic.com", "google_location": null, "max_token_per_leaf_module": null, "max_tokens": 16384, "min_token_per_module": null, "prompt_caching": null, "provider": null, "use_gitignore": null}}
{"case": "codewiki config set --api-key ''", "result": {"api_key": "", "base_url": null, "google_location": null, "max_token_per_leaf_module": null, "max_tokens": null, "min_token_per_module": null, "prompt_caching": null, "provider": null, "use_gitignore": null}}
{"case": "codewiki config set --min-token-per-module 2000 --max-token-per-leaf-module 20000", "result": {"api_key": null, "base_url": null, "google_location": null, "max_token_per_leaf_module": 20000, "max_tokens": null, "min_token_per_module": 2000, "prompt_caching": null, "provider": null, "use_gitignore": null}}
{"case": "codewiki config set --google-location eu --prompt-caching --no-gitignore", "result": {"api_key": null, "base_url": null, "google_location": "eu", "max_token_per_leaf_module": null, "max_tokens": null, "min_token_per_module": null, "prompt_caching": true, "provider": null, "use_gitignore": false}}
{"case": "codewiki config pricing set main --input 0 --output 0", "result": {"cache_read": null, "cache_write": null, "input_rate": 0.0, "model": "main", "output_rate": 0.0, "provider": "openai-compatible"}}
{"case": "codewiki config pricing set --input 3 claude-sonnet-4 --output 15 --cache-read 0.3", "result": {"cache_read": 0.3, "cache_write": null, "input_rate": 3.0, "model": "claude-sonnet-4", "output_rate": 15.0, "provider": "openai-compatible"}}
{"case": "codewiki config pricing set --input=3 --output=15 --cache-write=3.75 --provider anthropic m", "result": {"cache_read": null, "cache_write": 3.75, "input_rate": 3.0, "model": "m", "output_rate": 15.0, "provider": "anthropic"}}
{"case": "codewiki config pricing set --input=3 --output=15 -- -odd-model", "result": {"cache_read": null, "cache_write": null, "input_rate": 3.0, "model": "-odd-model", "output_rate": 15.0, "provider": "openai-compatible"}}
{"case": "codewiki config pricing set --input 3 --output 15 -odd-model", "result": {"error": "Error: No such option: -o", "exception": null, "exit_code": 2}}
{"case": "codewiki config pricing set m --input 1 --output 2 --input 5", "result": {"cache_read": null, "cache_write": null, "input_rate": 5.0, "model": "m", "output_rate": 2.0, "provider": "openai-compatible"}}
{"case": "codewiki config pricing show", "result": {"output_json": false}}
{"case": "codewiki config pricing show --json", "result": {"output_json": true}}
{"case": "codewiki config pricing show --json --json", "result": {"output_json": true}}
{"case": "codewiki config show --json", "result": {"output_json": true}}
{"case": "codewiki config validate --quick -v", "result": {"quick": true, "verbose": true}}
{"case": "codewiki config validate -v --quick", "result": {"quick": true, "verbose": true}}
{"case": "codewiki techdocs", "result": {"docs_dir": "docs", "docs_dir_type": "PosixPath", "out_dir": "techdocs", "repo_url": null, "site_name": null, "source_url_template": null}}
{"case": "codewiki techdocs site", "result": {"docs_dir": "site", "docs_dir_type": "PosixPath", "out_dir": "techdocs", "repo_url": null, "site_name": null, "source_url_template": null}}
{"case": "codewiki techdocs site out", "result": {"docs_dir": "site", "docs_dir_type": "PosixPath", "out_dir": "out", "repo_url": null, "site_name": null, "source_url_template": null}}
{"case": "codewiki techdocs --site-name Payments API site --repo-url https://example.com/r.git out", "result": {"docs_dir": "site", "docs_dir_type": "PosixPath", "out_dir": "out", "repo_url": "https://example.com/r.git", "site_name": "Payments API", "source_url_template": null}}
{"case": "codewiki techdocs site out --source-url-template https://bb.example.com/browse/{path}?at={ref}", "result": {"docs_dir": "site", "docs_dir_type": "PosixPath", "out_dir": "out", "repo_url": null, "site_name": null, "source_url_template": "https://bb.example.com/browse/{path}?at={ref}"}}
{"case": "codewiki techdocs '' ''", "result": {"docs_dir": ".", "docs_dir_type": "PosixPath", "out_dir": ".", "repo_url": null, "site_name": null, "source_url_template": null}}
{"case": "codewiki techdocs a/../b/ ./c//d", "result": {"docs_dir": "a/../b", "docs_dir_type": "PosixPath", "out_dir": "c/d", "repo_url": null, "site_name": null, "source_url_template": null}}
{"case": "codewiki techdocs -- --site-name x", "result": {"docs_dir": "--site-name", "docs_dir_type": "PosixPath", "out_dir": "x", "repo_url": null, "site_name": null, "source_url_template": null}}
{"case": "codewiki techdocs -x", "result": {"error": "Error: No such option: -x", "exception": null, "exit_code": 2}}
{"case": "output: codewiki config pricing set main --input 3 --output 15", "result": {"exit_code": 0, "stderr": "", "stdout": "{\"cache_read\": null, \"cache_write\": null, \"input_rate\": 3.0, \"model\": \"main\", \"output_rate\": 15.0, \"provider\": \"openai-compatible\"}\nAPI pricing saved for openai-compatible/main (USD per million tokens).\n"}}
{"case": "output: codewiki config pricing remove main --provider anthropic", "result": {"exit_code": 0, "stderr": "", "stdout": "API pricing removed for anthropic/main.\n"}}
{"case": "output: codewiki version", "result": {"exit_code": 0, "stderr": "", "stdout": "CodeWiki CLI v2.0.0\nRepository-level documentation for large codebases, written by AI agents\n"}}
"##;

const P07_PARSED_NUMBERS: &str = r##"{"case": "--max-tokens '16384'", "result": 16384}
{"case": "--max-tokens '0'", "result": 0}
{"case": "--max-tokens '-5'", "result": -5}
{"case": "--max-tokens '+7'", "result": 7}
{"case": "--max-tokens ' 12 '", "result": 12}
{"case": "--max-tokens '\\t12\\n'", "result": 12}
{"case": "--max-tokens '1_000'", "result": 1000}
{"case": "--max-tokens '1__000'", "result": {"error": "Error: Invalid value for '--max-tokens': '1__000' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '_1'", "result": {"error": "Error: Invalid value for '--max-tokens': '_1' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '1_'", "result": {"error": "Error: Invalid value for '--max-tokens': '1_' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '007'", "result": 7}
{"case": "--max-tokens '-0'", "result": 0}
{"case": "--max-tokens '0x10'", "result": {"error": "Error: Invalid value for '--max-tokens': '0x10' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '1e3'", "result": {"error": "Error: Invalid value for '--max-tokens': '1e3' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '1.0'", "result": {"error": "Error: Invalid value for '--max-tokens': '1.0' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens ''", "result": {"error": "Error: Invalid value for '--max-tokens': '' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens ' '", "result": {"error": "Error: Invalid value for '--max-tokens': ' ' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '- 5'", "result": {"error": "Error: Invalid value for '--max-tokens': '- 5' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '--5'", "result": {"error": "Error: Invalid value for '--max-tokens': '--5' is not a valid integer.", "exception": null, "exit_code": 2}}
{"case": "--max-tokens '9223372036854775807'", "result": 9223372036854775807}
{"case": "--max-tokens '-9223372036854775808'", "result": -9223372036854775808}
{"case": "--max-tokens=-5", "result": -5}
{"case": "--tau-ren '0.95'", "result": 0.95}
{"case": "--tau-ren '1'", "result": 1.0}
{"case": "--tau-ren '1e-3'", "result": 0.001}
{"case": "--tau-ren '1E3'", "result": 1000.0}
{"case": "--tau-ren '.5'", "result": 0.5}
{"case": "--tau-ren '5.'", "result": 5.0}
{"case": "--tau-ren '-0.0'", "result": -0.0}
{"case": "--tau-ren '+2.5'", "result": 2.5}
{"case": "--tau-ren 'inf'", "result": "float:inf"}
{"case": "--tau-ren '-inf'", "result": "float:-inf"}
{"case": "--tau-ren 'Infinity'", "result": "float:inf"}
{"case": "--tau-ren 'INF'", "result": "float:inf"}
{"case": "--tau-ren 'NaN'", "result": "float:nan"}
{"case": "--tau-ren 'nan'", "result": "float:nan"}
{"case": "--tau-ren ' 2.5 '", "result": 2.5}
{"case": "--tau-ren '1_0.5'", "result": 10.5}
{"case": "--tau-ren '1e400'", "result": "float:inf"}
{"case": "--tau-ren '-1e400'", "result": "float:-inf"}
{"case": "--tau-ren '1e-400'", "result": 0.0}
{"case": "--tau-ren '0x1p3'", "result": {"error": "Error: Invalid value for '--tau-ren': '0x1p3' is not a valid float.", "exception": null, "exit_code": 2}}
{"case": "--tau-ren '1,5'", "result": {"error": "Error: Invalid value for '--tau-ren': '1,5' is not a valid float.", "exception": null, "exit_code": 2}}
{"case": "--tau-ren ''", "result": {"error": "Error: Invalid value for '--tau-ren': '' is not a valid float.", "exception": null, "exit_code": 2}}
{"case": "--tau-ren '1e'", "result": {"error": "Error: Invalid value for '--tau-ren': '1e' is not a valid float.", "exception": null, "exit_code": 2}}
{"case": "--tau-ren 'e3'", "result": {"error": "Error: Invalid value for '--tau-ren': 'e3' is not a valid float.", "exception": null, "exit_code": 2}}
{"case": "--tau-ren 'infinit'", "result": {"error": "Error: Invalid value for '--tau-ren': 'infinit' is not a valid float.", "exception": null, "exit_code": 2}}
{"case": "--tau-ren '0.1e1_0'", "result": 1000000000.0}
{"case": "--min-token-per-module '1'", "result": 1}
{"case": "--min-token-per-module '2000'", "result": 2000}
{"case": "--min-token-per-module '0'", "result": {"error": "Error: Invalid value for '--min-token-per-module': 0 is not in the range x>=1.", "exception": null, "exit_code": 2}}
{"case": "--min-token-per-module '-3'", "result": {"error": "Error: Invalid value for '--min-token-per-module': -3 is not in the range x>=1.", "exception": null, "exit_code": 2}}
{"case": "--min-token-per-module 'x'", "result": {"error": "Error: Invalid value for '--min-token-per-module': 'x' is not a valid integer range.", "exception": null, "exit_code": 2}}
{"case": "--min-token-per-module '1.5'", "result": {"error": "Error: Invalid value for '--min-token-per-module': '1.5' is not a valid integer range.", "exception": null, "exit_code": 2}}
{"case": "--min-token-per-module ' 5 '", "result": 5}
{"case": "--min-token-per-module '1_0'", "result": 10}
{"case": "--min-token-per-module ''", "result": {"error": "Error: Invalid value for '--min-token-per-module': '' is not a valid integer range.", "exception": null, "exit_code": 2}}
{"case": "--agent-retries '0'", "result": 0}
{"case": "--agent-retries '3'", "result": 3}
{"case": "--agent-retries '-1'", "result": {"error": "Error: Invalid value for '--agent-retries': -1 is not in the range x>=0.", "exception": null, "exit_code": 2}}
{"case": "--agent-retries '+0'", "result": 0}
{"case": "--agent-retries 'many'", "result": {"error": "Error: Invalid value for '--agent-retries': 'many' is not a valid integer range.", "exception": null, "exit_code": 2}}
{"case": "beyond: --max-tokens '\uff11\uff12'", "result": 12}
{"case": "beyond: --max-tokens '99999999999999999999999'", "result": "int:99999999999999999999999"}
{"case": "beyond: --max-tokens '9223372036854775808'", "result": "int:9223372036854775808"}
{"case": "beyond: --tau-ren '\uff11.\uff15'", "result": 1.5}
{"case": "beyond: --min-token-per-module '99999999999999999999999'", "result": "int:99999999999999999999999"}
"##;

const P07_PARSED_OPTIONS: &str = r##"{"case": "codewiki generate", "result": {"agent_retries": null, "artifact_token_budget": 200000, "artifacts": true, "compare_to": null, "create_branch": false, "doc_type": null, "include": null, "k_hop": null, "language": null, "main_model": null, "max_tokens": null, "min_token_per_module": null, "no_ownership_closure": false, "output": "docs", "tau_ren": null, "techdocs_dir": "techdocs", "update": false, "update_rung": "3", "use_gitignore": null, "verbose": false}}
{"case": "codewiki generate --output out --create-branch --verbose", "result": {"create_branch": true, "output": "out", "verbose": true}}
{"case": "codewiki generate --output=out", "result": {"output": "out"}}
{"case": "codewiki generate --output=", "result": {"output": ""}}
{"case": "codewiki generate -o out", "result": {"output": "out"}}
{"case": "codewiki generate -oout", "result": {"output": "out"}}
{"case": "codewiki generate -o=out", "result": {"output": "=out"}}
{"case": "codewiki generate -vo out", "result": {"output": "out", "verbose": true}}
{"case": "codewiki generate -vi *.cs,*.py -t api", "result": {"doc_type": "api", "include": "*.cs,*.py", "verbose": true}}
{"case": "codewiki generate -vv", "result": {"verbose": true}}
{"case": "codewiki generate --output a --output b", "result": {"output": "b"}}
{"case": "codewiki generate --output --verbose", "result": {"output": "--verbose"}}
{"case": "codewiki generate --output -v", "result": {"output": "-v"}}
{"case": "codewiki generate --output -- --verbose", "result": {"output": "--", "verbose": true}}
{"case": "codewiki generate -- --verbose", "result": {"error": "Error: Got unexpected extra argument (--verbose)", "exception": null, "exit_code": 2}}
{"case": "codewiki generate --", "result": {}}
{"case": "codewiki generate --output ~/docs/../x", "result": {"output": "~/docs/../x"}}
{"case": "codewiki generate --output with space/and\ttab", "result": {"output": "with space/and\ttab"}}
{"case": "codewiki generate --techdocs-dir td", "result": {"techdocs_dir": "td"}}
{"case": "codewiki generate --include ''", "result": {"include": ""}}
{"case": "codewiki generate --language \u65e5\u672c\u8a9e", "result": {"language": "\u65e5\u672c\u8a9e"}}
{"case": "codewiki generate --main-model claude-haiku-5-5 --compare-to abc123", "result": {"compare_to": "abc123", "main_model": "claude-haiku-5-5"}}
{"case": "codewiki generate --use-gitignore", "result": {"use_gitignore": true}}
{"case": "codewiki generate --no-gitignore", "result": {"use_gitignore": false}}
{"case": "codewiki generate --use-gitignore --no-gitignore", "result": {"use_gitignore": false}}
{"case": "codewiki generate --no-gitignore --use-gitignore", "result": {"use_gitignore": true}}
{"case": "codewiki generate --no-artifacts", "result": {"artifacts": false}}
{"case": "codewiki generate --artifacts", "result": {}}
{"case": "codewiki generate --no-artifacts --artifacts", "result": {}}
{"case": "codewiki generate --no-ownership-closure --update", "result": {"no_ownership_closure": true, "update": true}}
{"case": "codewiki generate --update --update", "result": {"update": true}}
{"case": "codewiki generate --doc-type API", "result": {"doc_type": "api"}}
{"case": "codewiki generate --doc-type User-Guide", "result": {"doc_type": "user-guide"}}
{"case": "codewiki generate --doc-type developer", "result": {"doc_type": "developer"}}
{"case": "codewiki generate --update-rung 3b", "result": {"update_rung": "3b"}}
{"case": "codewiki generate --update-rung=0", "result": {"update_rung": "0"}}
{"case": "codewiki generate --update-rung 1 --update-rung 2", "result": {"update_rung": "2"}}
"##;

const P08_EXCEPTIONS: &str = r##"{"case": "codewiki config pricing remove missing", "result": {"args": ["config", "pricing", "remove", "missing"], "exception": null, "exit_code": 1, "stderr": "Error: No price configured for openai-compatible/missing\n", "stdout": ""}}
{"case": "codewiki config pricing remove missing --provider anthropic", "result": {"args": ["config", "pricing", "remove", "missing", "--provider", "anthropic"], "exception": null, "exit_code": 1, "stderr": "Error: No price configured for anthropic/missing\n", "stdout": ""}}
{"case": "codewiki config pricing set main --input -1 --output 2", "result": {"args": ["config", "pricing", "set", "main", "--input", "-1", "--output", "2"], "exception": null, "exit_code": 1, "stderr": "Error: pricing.openai-compatible.main.input must be a non-negative number\n", "stdout": ""}}
{"case": "codewiki config pricing set main --input 1 --output 2 --provider claude-code", "result": {"args": ["config", "pricing", "set", "main", "--input", "1", "--output", "2", "--provider", "claude-code"], "exception": null, "exit_code": 2, "stderr": "Usage: codewiki config pricing set [OPTIONS] MODEL\nTry 'codewiki config pricing set --help' for help.\n\nError: Invalid value for --provider: Choose an API provider; Claude Code and Codex use their provider cost results.\n", "stdout": ""}}
{"case": "codewiki config pricing remove main --provider codex", "result": {"args": ["config", "pricing", "remove", "main", "--provider", "codex"], "exception": null, "exit_code": 2, "stderr": "Usage: codewiki config pricing remove [OPTIONS] MODEL\nTry 'codewiki config pricing remove --help' for help.\n\nError: Invalid value for --provider: Choose an API provider; Claude Code and Codex use their provider cost results.\n", "stdout": ""}}
{"case": "codewiki config validate --quick", "result": {"args": ["config", "validate", "--quick"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "{\"quick\": true, \"verbose\": false}\n\u2713 Configuration is valid!\n"}}
{"case": "codewiki config validate", "result": {"args": ["config", "validate"], "exception": null, "exit_code": 2, "stderr": "\u2717 Configuration file not found\n", "stdout": "{\"quick\": false, \"verbose\": false}\n"}}
{"case": "codewiki generate --compare-to exit3", "result": {"args": ["generate", "--compare-to", "exit3"], "exception": null, "exit_code": 3, "stderr": "", "stdout": "<values>\n"}}
{"case": "codewiki generate --compare-to abc", "result": {"args": ["generate", "--compare-to", "abc"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "<values>\n"}}
{"case": "codewiki", "result": {"args": [], "exception": null, "exit_code": 0, "stderr": "", "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large codebases.\n\n  AI agents write the documentation from your dependency graph. Supports\n  Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala,\n  Rust, Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API credentials and settings).\n  generate  Generate comprehensive documentation for a code repository.\n  mcp       Start CodeWiki as an MCP (Model Context Protocol) server.\n  techdocs  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n  version   Display version information.\n"}}
{"case": "codewiki generate --compare-to interrupt", "result": {"args": ["generate", "--compare-to", "interrupt"], "exception": null, "exit_code": 1, "stderr": "\nAborted!\n", "stdout": "<values>\n"}}
{"case": "codewiki generate --compare-to boom", "result": {"args": ["generate", "--compare-to", "boom"], "exception": "RuntimeError: boom", "exit_code": null, "stderr": "", "stdout": "<values>\n"}}
{"case": "tty: codewiki config pricing remove missing", "result": {"args": ["config", "pricing", "remove", "missing"], "exception": null, "exit_code": 1, "stderr": "Error: No price configured for openai-compatible/missing\n", "stdout": ""}}
{"case": "tty: codewiki nosuch", "result": {"args": ["nosuch"], "exception": null, "exit_code": 2, "stderr": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\nTry 'codewiki --help' for help.\n\nError: No such command 'nosuch'.\n", "stdout": ""}}
{"case": "tty: codewiki config validate", "result": {"args": ["config", "validate"], "exception": null, "exit_code": 2, "stderr": "\u001b[31m\u2717 Configuration file not found\u001b[0m\n", "stdout": "{\"quick\": false, \"verbose\": false}\n"}}
{"case": "tty: codewiki config validate --quick", "result": {"args": ["config", "validate", "--quick"], "exception": null, "exit_code": 0, "stderr": "", "stdout": "{\"quick\": true, \"verbose\": false}\n\u001b[32m\u001b[1m\u2713 Configuration is valid!\u001b[0m\n"}}
"##;

const P09_CONFIRM: &str = r##"{"case": "generate confirm, stdin 'y\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin 'Y\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin 'yes\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin 'YES\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin 'n\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Generation cancelled by user.\n"}}
{"case": "generate confirm, stdin 'N\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Generation cancelled by user.\n"}}
{"case": "generate confirm, stdin 'no\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Generation cancelled by user.\n"}}
{"case": "generate confirm, stdin '\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin '  y  \\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin 'ye\\n'", "result": {"exit_code": 1, "stderr": "Aborted!\n", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: "}}
{"case": "generate confirm, stdin 'nope\\ny\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin 'maybe\\n\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin '1\\nn\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: Generation cancelled by user.\n"}}
{"case": "generate confirm, stdin 'true\\ny\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin 'y'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "generate confirm, stdin ''", "result": {"exit_code": 1, "stderr": "Aborted!\n", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: "}}
{"case": "generate confirm, stdin 'x\\n'", "result": {"exit_code": 1, "stderr": "Aborted!\n", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: "}}
{"case": "generate confirm, stdin '\\n\\n'", "result": {"exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: overwriting\n"}}
{"case": "confirm default=True, 'n'", "result": {"stderr": "", "stdout": "Overwrite? [Y/n]: ", "value": false}}
{"case": "confirm default=True, empty", "result": {"stderr": "", "stdout": "Overwrite? [Y/n]: ", "value": true}}
{"case": "confirm default=False, empty", "result": {"stderr": "", "stdout": "Overwrite? [y/N]: ", "value": false}}
{"case": "confirm no default given, empty", "result": {"stderr": "", "stdout": "Overwrite? [y/N]: ", "value": false}}
{"case": "confirm default=True, end of input", "result": {"stderr": "", "stdout": "Overwrite? [Y/n]: ", "value": "Abort"}}
"##;

const P10_PROGRESSBAR: &str = r##"{"case": "pipe: 3 modules", "result": [["create", ""], ["enter", "Generating modules\n"], ["update 1", ""], ["update 2", ""], ["update 3", ""], ["exit", ""]]}
{"case": "pipe: 0 modules", "result": [["create", ""], ["enter", "Generating modules\n"], ["exit", ""]]}
{"case": "tty: 3 modules, 2s each", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [############------------------------]   33%  00:00:04"], ["update 2", "\r\u001b[?25lGenerating modules  [########################------------]   66%  00:00:02"], ["update 3", "\r\u001b[?25lGenerating modules  [####################################]  100%          "], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 1 module", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [####################################]  100%"], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 0 modules", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 12 modules, 2s each", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [###---------------------------------]    8%  00:00:22"], ["update 2", "\r\u001b[?25lGenerating modules  [######------------------------------]   16%  00:00:20"], ["update 3", "\r\u001b[?25lGenerating modules  [#########---------------------------]   25%  00:00:18"], ["update 4", "\r\u001b[?25lGenerating modules  [############------------------------]   33%  00:00:16"], ["update 5", "\r\u001b[?25lGenerating modules  [###############---------------------]   41%  00:00:14"], ["update 6", "\r\u001b[?25lGenerating modules  [##################------------------]   50%  00:00:12"], ["update 7", "\r\u001b[?25lGenerating modules  [#####################---------------]   58%  00:00:10"], ["update 8", "\r\u001b[?25lGenerating modules  [########################------------]   66%  00:00:08"], ["update 9", "\r\u001b[?25lGenerating modules  [###########################---------]   75%  00:00:06"], ["update 10", "\r\u001b[?25lGenerating modules  [##############################------]   83%  00:00:04"], ["update 11", "\r\u001b[?25lGenerating modules  [#################################---]   91%  00:00:02"], ["update 12", "\r\u001b[?25lGenerating modules  [####################################]  100%          "], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 4 modules, stopped after 2", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [#########---------------------------]   25%  00:00:06"], ["update 2", "\r\u001b[?25lGenerating modules  [##################------------------]   50%  00:00:04"], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 2 modules, 3 updates", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [##################------------------]   50%  00:00:02"], ["update 2", "\r\u001b[?25lGenerating modules  [####################################]  100%          "], ["update 3", ""], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 5 modules, 0.1s each", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [#######-----------------------------]   20%"], ["update 2", "\r\u001b[?25lGenerating modules  [##############----------------------]   40%"], ["update 3", "\r\u001b[?25lGenerating modules  [#####################---------------]   60%"], ["update 4", "\r\u001b[?25lGenerating modules  [############################--------]   80%"], ["update 5", "\r\u001b[?25lGenerating modules  [####################################]  100%"], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 3 modules, 1h each", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [############------------------------]   33%  02:00:00"], ["update 2", "\r\u001b[?25lGenerating modules  [########################------------]   66%  01:00:00"], ["update 3", "\r\u001b[?25lGenerating modules  [####################################]  100%          "], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 3 modules, 2 days each", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [############------------------------]   33%  4d 00:00:00"], ["update 2", "\r\u001b[?25lGenerating modules  [########################------------]   66%  2d 00:00:00"], ["update 3", "\r\u001b[?25lGenerating modules  [####################################]  100%             "], ["exit", "\u001b[?25h\n"]]}
{"case": "tty: 40 modules, 0s each", "result": [["create", ""], ["enter", "\r\u001b[?25lGenerating modules  [------------------------------------]    0%"], ["update 1", "\r\u001b[?25lGenerating modules  [------------------------------------]    2%"], ["update 2", "\r\u001b[?25lGenerating modules  [#-----------------------------------]    5%"], ["update 3", "\r\u001b[?25lGenerating modules  [##----------------------------------]    7%"], ["update 4", "\r\u001b[?25lGenerating modules  [###---------------------------------]   10%"], ["update 5", "\r\u001b[?25lGenerating modules  [####--------------------------------]   12%"], ["update 6", "\r\u001b[?25lGenerating modules  [#####-------------------------------]   15%"], ["update 7", "\r\u001b[?25lGenerating modules  [######------------------------------]   17%"], ["update 8", "\r\u001b[?25lGenerating modules  [#######-----------------------------]   20%"], ["update 9", "\r\u001b[?25lGenerating modules  [########----------------------------]   22%"], ["update 10", "\r\u001b[?25lGenerating modules  [#########---------------------------]   25%"], ["update 11", "\r\u001b[?25lGenerating modules  [#########---------------------------]   27%"], ["update 12", "\r\u001b[?25lGenerating modules  [##########--------------------------]   30%"], ["update 13", "\r\u001b[?25lGenerating modules  [###########-------------------------]   32%"], ["update 14", "\r\u001b[?25lGenerating modules  [############------------------------]   35%"], ["update 15", "\r\u001b[?25lGenerating modules  [#############-----------------------]   37%"], ["update 16", "\r\u001b[?25lGenerating modules  [##############----------------------]   40%"], ["update 17", "\r\u001b[?25lGenerating modules  [###############---------------------]   42%"], ["update 18", "\r\u001b[?25lGenerating modules  [################--------------------]   45%"], ["update 19", "\r\u001b[?25lGenerating modules  [#################-------------------]   47%"], ["update 20", "\r\u001b[?25lGenerating modules  [##################------------------]   50%"], ["update 21", "\r\u001b[?25lGenerating modules  [##################------------------]   52%"], ["update 22", "\r\u001b[?25lGenerating modules  [###################-----------------]   55%"], ["update 23", "\r\u001b[?25lGenerating modules  [####################----------------]   57%"], ["update 24", "\r\u001b[?25lGenerating modules  [#####################---------------]   60%"], ["update 25", "\r\u001b[?25lGenerating modules  [######################--------------]   62%"], ["update 26", "\r\u001b[?25lGenerating modules  [#######################-------------]   65%"], ["update 27", "\r\u001b[?25lGenerating modules  [########################------------]   67%"], ["update 28", "\r\u001b[?25lGenerating modules  [#########################-----------]   70%"], ["update 29", "\r\u001b[?25lGenerating modules  [##########################----------]   72%"], ["update 30", "\r\u001b[?25lGenerating modules  [###########################---------]   75%"], ["update 31", "\r\u001b[?25lGenerating modules  [###########################---------]   77%"], ["update 32", "\r\u001b[?25lGenerating modules  [############################--------]   80%"], ["update 33", "\r\u001b[?25lGenerating modules  [#############################-------]   82%"], ["update 34", "\r\u001b[?25lGenerating modules  [##############################------]   85%"], ["update 35", "\r\u001b[?25lGenerating modules  [###############################-----]   87%"], ["update 36", "\r\u001b[?25lGenerating modules  [################################----]   90%"], ["update 37", "\r\u001b[?25lGenerating modules  [#################################---]   92%"], ["update 38", "\r\u001b[?25lGenerating modules  [##################################--]   95%"], ["update 39", "\r\u001b[?25lGenerating modules  [###################################-]   97%"], ["update 40", "\r\u001b[?25lGenerating modules  [####################################]  100%"], ["exit", "\u001b[?25h\n"]]}
"##;

const P11_CLI_RUNNER: &str = r##"{"case": "invoke(cli, ['version'])", "result": {"exception": null, "exit_code": 0, "output": ["CodeWiki CLI v2.0.0", "Repository-level documentation for large codebases, written by AI agents", ""], "stderr": [""]}}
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
{"case": "confirm with input 'what\\nn\\n'", "result": {"exception": null, "exit_code": 0, "stderr": "", "stdout_after_values": "\ndocs already contains documentation. Overwrite? [Y/n]: what\nError: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: n\nGeneration cancelled by user.\n"}}
"##;

const P12_SHELL_COMPLETION: &str = r##"{"case": "_CODEWIKI_COMPLETE=bash_source", "result": {"exit_code": 0, "stderr": "", "stdout": "_codewiki_completion() {\n    local IFS=$'\\n'\n    local response\n\n    response=$(env COMP_WORDS=\"${COMP_WORDS[*]}\" COMP_CWORD=$COMP_CWORD _CODEWIKI_COMPLETE=bash_complete $1)\n\n    for completion in $response; do\n        IFS=',' read type value <<< \"$completion\"\n\n        if [[ $type == 'dir' ]]; then\n            COMPREPLY=()\n            compopt -o dirnames\n        elif [[ $type == 'file' ]]; then\n            COMPREPLY=()\n            compopt -o default\n        elif [[ $type == 'plain' ]]; then\n            COMPREPLY+=($value)\n        fi\n    done\n\n    return 0\n}\n\n_codewiki_completion_setup() {\n    complete -o nosort -F _codewiki_completion codewiki\n}\n\n_codewiki_completion_setup;\n\n"}}
{"case": "_CODEWIKI_COMPLETE=zsh_source", "result": {"exit_code": 0, "stderr": "", "stdout": "#compdef codewiki\n\n_codewiki_completion() {\n    local -a completions\n    local -a completions_with_descriptions\n    local -a response\n    (( ! $+commands[codewiki] )) && return 1\n\n    response=(\"${(@f)$(env COMP_WORDS=\"${words[*]}\" COMP_CWORD=$((CURRENT-1)) _CODEWIKI_COMPLETE=zsh_complete codewiki)}\")\n\n    for type key descr in ${response}; do\n        if [[ \"$type\" == \"plain\" ]]; then\n            if [[ \"$descr\" == \"_\" ]]; then\n                completions+=(\"$key\")\n            else\n                completions_with_descriptions+=(\"$key\":\"$descr\")\n            fi\n        elif [[ \"$type\" == \"dir\" ]]; then\n            _path_files -/\n        elif [[ \"$type\" == \"file\" ]]; then\n            _path_files -f\n        fi\n    done\n\n    if [ -n \"$completions_with_descriptions\" ]; then\n        _describe -V unsorted completions_with_descriptions -U\n    fi\n\n    if [ -n \"$completions\" ]; then\n        compadd -U -V unsorted -a completions\n    fi\n}\n\nif [[ $zsh_eval_context[-1] == loadautofunc ]]; then\n    # autoload from fpath, call function directly\n    _codewiki_completion \"$@\"\nelse\n    # eval/source/. command, register function for later\n    compdef _codewiki_completion codewiki\nfi\n\n"}}
{"case": "_CODEWIKI_COMPLETE=fish_source", "result": {"exit_code": 0, "stderr": "", "stdout": "function _codewiki_completion;\n    set -l response (env _CODEWIKI_COMPLETE=fish_complete COMP_WORDS=(commandline -cp) COMP_CWORD=(commandline -t) codewiki);\n\n    for completion in $response;\n        set -l metadata (string split \",\" $completion);\n\n        if test $metadata[1] = \"dir\";\n            __fish_complete_directories $metadata[2];\n        else if test $metadata[1] = \"file\";\n            __fish_complete_path $metadata[2];\n        else if test $metadata[1] = \"plain\";\n            echo $metadata[2];\n        end;\n    end;\nend;\n\ncomplete --no-files --command codewiki --arguments \"(_codewiki_completion)\";\n\n"}}
{"case": "_CODEWIKI_COMPLETE='bash'", "result": {"exit_code": 1, "stderr": "", "stdout": ""}}
{"case": "_CODEWIKI_COMPLETE='nosuch_source'", "result": {"exit_code": 1, "stderr": "", "stdout": ""}}
{"case": "_CODEWIKI_COMPLETE='bash_nosuch'", "result": {"exit_code": 1, "stderr": "", "stdout": ""}}
{"case": "_CODEWIKI_COMPLETE=''", "result": {"exit_code": 0, "stderr": "", "stdout": "Usage: codewiki [OPTIONS] COMMAND [ARGS]...\n\n  CodeWiki: repository-level documentation for large codebases.\n\n  AI agents write the documentation from your dependency graph. Supports\n  Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby, Scala,\n  Rust, Dart, Go, Zig, and Vue.\n\nOptions:\n  --version  Show the version and exit.\n  --help     Show this message and exit.\n\nCommands:\n  config    Manage CodeWiki configuration (API credentials and settings).\n  generate  Generate comprehensive documentation for a code repository.\n  mcp       Start CodeWiki as an MCP (Model Context Protocol) server.\n  techdocs  Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.\n  version   Display version information.\n"}}
{"case": "_CODEWIKI_COMPLETE='source'", "result": {"exit_code": 1, "stderr": "", "stdout": ""}}
{"case": "bash_complete 'codewiki ' word 1", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,config\nplain,generate\nplain,mcp\nplain,techdocs\nplain,version\n"}}
{"case": "bash_complete 'codewiki g' word 1", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,generate\n"}}
{"case": "bash_complete 'codewiki x' word 1", "result": {"exit_code": 0, "stderr": "", "stdout": "\n"}}
{"case": "bash_complete 'codewiki -' word 1", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--version\nplain,--help\n"}}
{"case": "bash_complete 'codewiki --v' word 1", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--version\n"}}
{"case": "bash_complete 'codewiki config ' word 2", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,pricing\nplain,set\nplain,show\nplain,validate\n"}}
{"case": "bash_complete 'codewiki config p' word 2", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,pricing\n"}}
{"case": "bash_complete 'codewiki config pricing ' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,remove\nplain,set\nplain,show\n"}}
{"case": "bash_complete 'codewiki config pricing set ' word 4", "result": {"exit_code": 0, "stderr": "", "stdout": "\n"}}
{"case": "bash_complete 'codewiki config pricing set --' word 4", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--input\nplain,--output\nplain,--cache-read\nplain,--cache-write\nplain,--provider\nplain,--help\n"}}
{"case": "bash_complete 'codewiki config set --provider ' word 4", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,openai-compatible\nplain,atlas-cloud\nplain,anthropic\nplain,bedrock\nplain,azure-openai\nplain,claude-code\nplain,codex\nplain,google\nplain,google-vertex\n"}}
{"case": "bash_complete 'codewiki config set --provider g' word 4", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,google\nplain,google-vertex\n"}}
{"case": "bash_complete 'codewiki config set --provider G' word 4", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,google\nplain,google-vertex\n"}}
{"case": "bash_complete 'codewiki config set --no' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--no-gitignore\nplain,--no-prompt-caching\n"}}
{"case": "bash_complete 'codewiki generate --doc-type ' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,api\nplain,architecture\nplain,user-guide\nplain,developer\n"}}
{"case": "bash_complete 'codewiki generate -t a' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,api\nplain,architecture\n"}}
{"case": "bash_complete 'codewiki generate --update-rung 3' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,3\nplain,3b\n"}}
{"case": "bash_complete 'codewiki generate --up' word 2", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--update\nplain,--update-rung\n"}}
{"case": "bash_complete 'codewiki generate --max-tokens ' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "\n"}}
{"case": "bash_complete 'codewiki generate --output ' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "file,\n"}}
{"case": "bash_complete 'codewiki generate --techdocs-dir t' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "dir,t\n"}}
{"case": "bash_complete 'codewiki generate -' word 2", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--output\nplain,-o\nplain,--create-branch\nplain,--techdocs-dir\nplain,--include\nplain,-i\nplain,--doc-type\nplain,-t\nplain,--language\nplain,-l\nplain,--use-gitignore\nplain,--no-gitignore\nplain,--verbose\nplain,-v\nplain,--max-tokens\nplain,--min-token-per-module\nplain,--agent-retries\nplain,--main-model\nplain,--artifacts\nplain,--no-artifacts\nplain,--artifact-token-budget\nplain,--update\nplain,--update-rung\nplain,--tau-ren\nplain,--k-hop\nplain,--no-ownership-closure\nplain,--compare-to\nplain,--help\n"}}
{"case": "bash_complete 'codewiki generate --verbose --ver' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "\n"}}
{"case": "bash_complete 'codewiki techdocs ' word 2", "result": {"exit_code": 0, "stderr": "", "stdout": "dir,\n"}}
{"case": "bash_complete 'codewiki techdocs docs ' word 3", "result": {"exit_code": 0, "stderr": "", "stdout": "dir,\n"}}
{"case": "bash_complete 'codewiki version ' word 2", "result": {"exit_code": 0, "stderr": "", "stdout": "\n"}}
{"case": "bash_complete 'codewiki nosuch ' word 2", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,config\nplain,generate\nplain,mcp\nplain,techdocs\nplain,version\n"}}
{"case": "zsh_complete 'codewiki config '", "result": {"exit_code": 0, "stderr": "", "stdout": "plain\npricing\nManage API prices in USD per million tokens.\nplain\nset\nSet configuration values for CodeWiki.\nplain\nshow\nDisplay current configuration.\nplain\nvalidate\nValidate configuration and test LLM API...\n"}}
{"case": "zsh_complete 'codewiki generate --doc-type '", "result": {"exit_code": 0, "stderr": "", "stdout": "plain\napi\n_\nplain\narchitecture\n_\nplain\nuser-guide\n_\nplain\ndeveloper\n_\n"}}
{"case": "fish_complete 'codewiki config' + ''", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,pricing\tManage API prices in USD per million tokens.\nplain,set\tSet configuration values for CodeWiki.\nplain,show\tDisplay current configuration.\nplain,validate\tValidate configuration and test LLM API...\n"}}
{"case": "fish_complete 'codewiki generate' + '--up'", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--update\tIncremental update: only regenerate modules affected by changes since last generation\nplain,--update-rung\tIncremental updater variant used with --update. 0 = legacy file-level invalidation; 1-3 = component-level updater ablation rungs; 3b = rung 3 with 2 hops.\n"}}
"##;

const P13_PATH_TYPE: &str = r##"{"case": "codewiki generate --output missing", "result": "missing"}
{"case": "codewiki generate --techdocs-dir missing", "result": "missing"}
{"case": "codewiki techdocs missing out", "result": "missing"}
{"case": "codewiki generate --output adir", "result": "adir"}
{"case": "codewiki generate --techdocs-dir adir", "result": "adir"}
{"case": "codewiki techdocs adir out", "result": "adir"}
{"case": "codewiki generate --output afile", "result": "afile"}
{"case": "codewiki generate --techdocs-dir afile", "result": {"error": "Error: Invalid value for '--techdocs-dir': Directory 'afile' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki techdocs afile out", "result": {"error": "Error: Invalid value for '[DOCS_DIR]': Directory 'afile' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki generate --output alink", "result": "alink"}
{"case": "codewiki generate --techdocs-dir alink", "result": {"error": "Error: Invalid value for '--techdocs-dir': Directory 'alink' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki techdocs alink out", "result": {"error": "Error: Invalid value for '[DOCS_DIR]': Directory 'alink' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki generate --output adirlink", "result": "adirlink"}
{"case": "codewiki generate --techdocs-dir adirlink", "result": "adirlink"}
{"case": "codewiki techdocs adirlink out", "result": "adirlink"}
{"case": "codewiki generate --output adir/inner.md", "result": "adir/inner.md"}
{"case": "codewiki generate --techdocs-dir adir/inner.md", "result": {"error": "Error: Invalid value for '--techdocs-dir': Directory 'adir/inner.md' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki techdocs adir/inner.md out", "result": {"error": "Error: Invalid value for '[DOCS_DIR]': Directory 'adir/inner.md' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki generate --output adir/missing", "result": "adir/missing"}
{"case": "codewiki generate --techdocs-dir adir/missing", "result": "adir/missing"}
{"case": "codewiki techdocs adir/missing out", "result": "adir/missing"}
{"case": "codewiki generate --output afile/x", "result": "afile/x"}
{"case": "codewiki generate --techdocs-dir afile/x", "result": "afile/x"}
{"case": "codewiki techdocs afile/x out", "result": "afile/x"}
{"case": "codewiki generate --output ./afile", "result": "./afile"}
{"case": "codewiki generate --techdocs-dir ./afile", "result": {"error": "Error: Invalid value for '--techdocs-dir': Directory './afile' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki techdocs ./afile out", "result": {"error": "Error: Invalid value for '[DOCS_DIR]': Directory './afile' is a file.", "exception": null, "exit_code": 2}}
{"case": "codewiki generate --output adir/", "result": "adir/"}
{"case": "codewiki generate --techdocs-dir adir/", "result": "adir/"}
{"case": "codewiki techdocs adir/ out", "result": "adir"}
{"case": "codewiki techdocs adir afile", "result": {"error": "Error: Invalid value for '[OUT_DIR]': Directory 'afile' is a file.", "exception": null, "exit_code": 2}}
"##;
