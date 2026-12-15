//! `click.Context`, `Command`, `Group` and `main` (click/core.py).
//!
//! A port of click 8.2.1's `Context`, `Command` and `Group` for the shapes the program declares: the
//! same order of checks (the parser reads the whole line, then the parameters are handled eager ones
//! first, then in the order they stood on the line, then the rest in declaration order, then the extra
//! arguments), the same help layout and the same arms of `Command.main` in standalone mode.

use std::sync::Arc;

use super::exceptions::{ClickError, UsageContext};
use super::formatting::{cleandoc, make_default_short_help, HelpFormatter};
use super::params::{EagerAction, Opt, Param, Params};
use super::parser::{split_opt, OptionParser};
use super::streams::{self, Stream};
use super::termui::echo_to;
use super::types::Value;
use crate::py;
use crate::py::exceptions::{format_exc, format_exc_raised, Raised};

#[cfg(test)]
pub(crate) mod test_mirror;

#[cfg(test)]
mod recorded;

/// The callback of a command. `@click.pass_context` or not, every callback gets the context.
pub type Callback = Box<dyn for<'c> Fn(&mut Context<'c>, &Params) -> Result<(), ClickError>>;

/// `Command.options_metavar`.
const OPTIONS_METAVAR: &str = "[OPTIONS]";
/// `Group.subcommand_metavar`.
const SUBCOMMAND_METAVAR: &str = "COMMAND [ARGS]...";
/// `Context.help_option_names`.
const HELP_OPTION_NAMES: &[&str] = &["--help"];
/// `Context.max_content_width` is None: `HelpFormatter`'s `max_width` of 80.
const MAX_WIDTH: usize = 80;

/// How a run ends inside this file: an error of click's family with the context click's
/// `augment_usage_errors` gave it (the usage line it prints), or `NoArgsIsHelpError`.
enum Failure {
    Click(ClickError, Option<UsageContext>),
    /// `NoArgsIsHelpError`: a UsageError whose `show` prints the whole help (the text here) on stderr.
    NoArgsIsHelp(String),
}

impl From<ClickError> for Failure {
    /// An error with no context: click prints no usage line for it.
    fn from(error: ClickError) -> Self {
        Failure::Click(error, None)
    }
}

/// `click.Context`, as the callbacks use it.
pub struct Context<'a> {
    command: &'a Command,
    name: String,
    command_path: String,
    args: Vec<String>,
    protected_args: Vec<String>,
    invoked_subcommand: Option<String>,
    params: Params,
    object: Option<serde_json::Map<String, serde_json::Value>>,
    resilient_parsing: bool,
}

impl<'a> Context<'a> {
    /// `Context.__init__` and `command_path`: the path is the parent's (with its arguments' usage
    /// pieces, as the caller gives it), a space and the name this command was called by, stripped on
    /// the left.
    fn new(
        command: &'a Command,
        info_name: &str,
        parent_path: Option<&str>,
        resilient_parsing: bool,
        object: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Context<'a> {
        let command_path = match parent_path {
            Some(parent) => py::text::lstrip(&format!("{parent} {info_name}")).to_string(),
            None => py::text::lstrip(info_name).to_string(),
        };
        Context {
            command,
            name: info_name.to_string(),
            command_path,
            args: Vec::new(),
            protected_args: Vec::new(),
            invoked_subcommand: None,
            params: Params::default(),
            object,
            resilient_parsing,
        }
    }

    /// `ctx.ensure_object(dict)`: the object of this context, made empty when there is none.
    pub fn ensure_object(&mut self) -> &mut serde_json::Map<String, serde_json::Value> {
        self.object.get_or_insert_with(serde_json::Map::new)
    }

    /// `ctx.invoked_subcommand`.
    pub fn invoked_subcommand(&self) -> Option<&str> {
        self.invoked_subcommand.as_deref()
    }

    /// `ctx.get_help()`: the whole help text of this command, no newline at the end.
    pub fn get_help(&self) -> String {
        let mut formatter = self.make_formatter();
        self.command.format_help(self, &mut formatter);
        py::text::rstrip_chars(&formatter.getvalue(), "\n").to_string()
    }

    /// `ctx.get_usage()`: the usage line(s), no newline at the end.
    pub fn get_usage(&self) -> String {
        let mut formatter = self.make_formatter();
        self.command.format_usage(self, &mut formatter);
        py::text::rstrip_chars(&formatter.getvalue(), "\n").to_string()
    }

    /// `ctx.command_path`.
    pub fn command_path(&self) -> &str {
        &self.command_path
    }

    /// `ctx.info_name`.
    pub fn info_name(&self) -> &str {
        &self.name
    }

    /// `ctx.exit(code)`: the value to return.
    pub fn exit(&self, code: i32) -> ClickError {
        ClickError::Exit(code)
    }

    pub(crate) fn command(&self) -> &'a Command {
        self.command
    }

    pub(crate) fn params(&self) -> &Params {
        &self.params
    }

    /// `ctx.args`.
    pub(crate) fn args(&self) -> &[String] {
        &self.args
    }

    /// `ctx._protected_args`.
    pub(crate) fn protected_args(&self) -> &[String] {
        &self.protected_args
    }

    /// `Context.make_formatter`: `HelpFormatter(width=None, max_width=None)`: click's FORCED_WIDTH when
    /// a test set one, else `max(min(columns, 80) - 2, 50)`.
    fn make_formatter(&self) -> HelpFormatter {
        let width = streams::forced_width().unwrap_or_else(|| {
            let columns = streams::terminal_columns(MAX_WIDTH).min(MAX_WIDTH);
            columns.saturating_sub(2).max(50)
        });
        HelpFormatter::new(width)
    }

    /// What `augment_usage_errors(ctx)` gives an error: the usage line and the path of this command.
    fn usage_context(&self) -> UsageContext {
        UsageContext {
            usage: self.get_usage(),
            command_path: self.command_path.clone(),
        }
    }

    /// `augment_usage_errors(ctx)`: an error of the usage family gets this context when it has none.
    fn augment(&self, failure: Failure) -> Failure {
        match failure {
            Failure::Click(error, None) if error.is_usage_error() => {
                let usage = self.usage_context();
                Failure::Click(error, Some(usage))
            }
            other => other,
        }
    }

    /// `ctx.fail(message)`: a UsageError with this context.
    fn fail(&self, message: String) -> Failure {
        Failure::Click(ClickError::usage(message), Some(self.usage_context()))
    }

    /// The path a subcommand's context starts from: this path and the usage pieces of this command's
    /// parameters (`Context.command_path` of the child).
    fn child_parent_path(&self) -> String {
        let mut pieces = vec![self.command_path.clone()];
        for param in self.command.get_params() {
            pieces.extend(param.get_usage_pieces());
        }
        pieces.join(" ")
    }
}

/// `@click.command(name=name)`.
pub struct Command {
    name: String,
    /// The docstring as given (`decorators.command` stores `f.__doc__`); empty: no help text.
    doc: String,
    params: Vec<Param>,
    /// `get_help_option`: made once, as click caches it.
    help_option: Param,
    callback: Option<Callback>,
    subcommands: indexmap::IndexMap<String, Command>,
    is_group: bool,
    invoke_without_command: bool,
}

impl Command {
    pub fn new(name: &str) -> Command {
        Command {
            name: name.to_string(),
            doc: String::new(),
            params: Vec::new(),
            help_option: Param::Opt(Opt::help_option()),
            callback: None,
            subcommands: indexmap::IndexMap::new(),
            is_group: false,
            invoke_without_command: false,
        }
    }

    /// The docstring as written in the Python source.
    pub fn help(mut self, doc: &str) -> Command {
        self.doc = doc.to_string();
        self
    }

    /// One option or argument, in the order the decorators are read.
    pub fn param(mut self, param: impl Into<Param>) -> Command {
        self.params.push(param.into());
        self
    }

    pub fn callback<F>(mut self, f: F) -> Command
    where
        F: for<'c> Fn(&mut Context<'c>, &Params) -> Result<(), ClickError> + 'static,
    {
        self.callback = Some(Box::new(f));
        self
    }

    /// `cmd.name`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `cmd(args, prog_name=prog_name)` in standalone mode; the exit code is returned. An error click
    /// does not know is printed as the last line of its traceback on stderr, and the code is 1.
    pub fn main(&self, args: &[String], prog_name: &str) -> i32 {
        match self.main_standalone(args, prog_name) {
            Ok(code) => code,
            Err(error) => {
                let text = match &error {
                    ClickError::Other(inner) => format_exc(inner.as_ref()),
                    ClickError::Base(base) => format_exc_raised(&Raised::Base(base.clone())),
                    other => format_exc(other),
                };
                echo_to(Stream::Stderr, &text, true);
                1
            }
        }
    }

    /// `main` without its last step: `Ok(code)` for every end click handles itself, `Err(e)` for an
    /// error click does not know, with nothing printed for it.
    pub fn main_standalone(&self, args: &[String], prog_name: &str) -> Result<i32, ClickError> {
        // `_main_shell_completion`
        let complete_name = prog_name.replace('-', "_").replace('.', "_");
        let complete_var = format!("_{complete_name}_COMPLETE").to_uppercase();
        if let Some(instruction) = py::env::var(&complete_var).filter(|v| !v.is_empty()) {
            return Ok(super::shell_completion::shell_complete(
                self,
                prog_name,
                &complete_var,
                &instruction,
            ));
        }

        // Ctrl-C inside the command: `except KeyboardInterrupt` -> an empty line, then `except Abort`.
        let _interrupt = crate::interrupt::enter(Arc::new(|| {
            echo_to(Stream::Stderr, "", true);
            echo_to(Stream::Stderr, "Aborted!", true);
            1
        }));
        streams::take_write_error();

        let result = self.run(args, prog_name);
        let code = match result {
            Ok(()) => 0, // `ctx.exit()` after the invoke
            Err(Failure::NoArgsIsHelp(help)) => {
                echo_to(Stream::Stderr, &help, true);
                2
            }
            Err(Failure::Click(error, usage)) => match error {
                ClickError::Base(py::exceptions::BaseError::KeyboardInterrupt(_)) => {
                    echo_to(Stream::Stderr, "", true);
                    echo_to(Stream::Stderr, "Aborted!", true);
                    1
                }
                ClickError::Abort => {
                    echo_to(Stream::Stderr, "Aborted!", true);
                    1
                }
                ClickError::Exit(code) => code,
                error @ (ClickError::Other(_) | ClickError::Base(_)) => return Err(error),
                error => {
                    error.show(usage.as_ref());
                    error.exit_code()
                }
            },
        };
        // A write that failed: click's `except OSError` arm (EPIPE) ends with 1.
        if streams::take_write_error() && code == 0 {
            return Ok(1);
        }
        Ok(code)
    }

    /// `make_context(prog_name, args)` and `invoke(ctx)`.
    fn run(&self, args: &[String], prog_name: &str) -> Result<(), Failure> {
        let mut ctx = Context::new(self, prog_name, None, false, None);
        self.parse_args(&mut ctx, args)?;
        self.invoke(&mut ctx)
    }

    /// `command.params`: the declared parameters in order, without `--help`.
    pub fn params(&self) -> &[Param] {
        &self.params
    }

    /// The declared parameters, then `--help` (`get_params`; the help option is left out when a
    /// declared parameter already has its name).
    pub fn get_params(&self) -> Vec<&Param> {
        let mut params: Vec<&Param> = self.params.iter().collect();
        let taken = |name: &&str| {
            self.params
                .iter()
                .any(|p| p.opts().iter().chain(p.secondary_opts()).any(|o| o == name))
        };
        if !HELP_OPTION_NAMES.iter().all(|n| taken(n)) {
            params.push(&self.help_option);
        }
        params
    }

    /// `Group.get_command`; a plain command: None.
    pub fn get_command(&self, name: &str) -> Option<&Command> {
        self.subcommands.get(name)
    }

    /// `Group.list_commands`: the names, sorted.
    pub fn list_commands(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.subcommands.keys().map(String::as_str).collect();
        names.sort();
        names
    }

    pub fn is_group(&self) -> bool {
        self.is_group
    }

    /// `Command.get_short_help_str`: the raw docstring shortened by `make_default_short_help`.
    pub(crate) fn get_short_help_str(&self, limit: usize) -> String {
        let text = if self.doc.is_empty() {
            String::new()
        } else {
            make_default_short_help(&self.doc, limit)
        };
        py::text::strip(&text).to_string()
    }

    /// `cmd.make_context(info_name, args, parent=.., resilient_parsing=..)`: parses `args`.
    /// `parent_path` is the parent's command path with its arguments' usage pieces.
    pub(crate) fn make_context<'a>(
        &'a self,
        info_name: &str,
        args: &[String],
        parent_path: Option<&str>,
        resilient_parsing: bool,
    ) -> Result<Context<'a>, ClickError> {
        let mut ctx = Context::new(self, info_name, parent_path, resilient_parsing, None);
        match self.parse_args(&mut ctx, args) {
            Ok(()) => Ok(ctx),
            Err(Failure::Click(error, _)) => Err(error),
            Err(Failure::NoArgsIsHelp(help)) => Err(ClickError::usage(help)),
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Parsing and invoking

impl Command {
    /// `make_parser`: a group's options stop at the first word that is not an option.
    fn make_parser(&self) -> OptionParser {
        let mut parser = OptionParser::new(!self.is_group);
        for param in self.get_params() {
            param.add_to_parser(&mut parser);
        }
        parser
    }

    /// `Command.parse_args` (and `Group.parse_args` for a group).
    fn parse_args(&self, ctx: &mut Context<'_>, args: &[String]) -> Result<(), Failure> {
        let no_args_is_help = self.is_group && !self.invoke_without_command;
        if args.is_empty() && no_args_is_help && !ctx.resilient_parsing {
            return Err(Failure::NoArgsIsHelp(ctx.get_help()));
        }

        let parser = self.make_parser();
        let parsed = if ctx.resilient_parsing {
            parser.parse_args_resilient(args)
        } else {
            match parser.parse_args(args) {
                Ok(parsed) => parsed,
                // The parser gives NoSuchOption its context; BadOptionUsage has none.
                Err(error @ ClickError::NoSuchOption { .. }) => {
                    return Err(ctx.augment(Failure::from(error)))
                }
                Err(error) => return Err(Failure::from(error)),
            }
        };

        for param in iter_params_for_processing(&parsed.order, self.get_params()) {
            self.handle_parse_result(ctx, param, parsed.opts.get(param.name()))?;
        }

        let rest = parsed.largs;
        // A group allows extra arguments (they are its subcommand and the subcommand's words).
        if !rest.is_empty() && !self.is_group && !ctx.resilient_parsing {
            let word = if rest.len() == 1 {
                "argument"
            } else {
                "arguments"
            };
            return Err(ctx.fail(format!("Got unexpected extra {word} ({})", rest.join(" "))));
        }

        if self.is_group {
            if !rest.is_empty() {
                ctx.protected_args = rest[..1].to_vec();
                ctx.args = rest[1..].to_vec();
            } else {
                ctx.args = rest;
            }
        } else {
            ctx.args = rest;
        }
        Ok(())
    }

    /// `Parameter.handle_parse_result`: the value (with the eager option's callback), stored under the
    /// parameter's name when it is exposed. Under `resilient_parsing` a failure is the value None.
    fn handle_parse_result(
        &self,
        ctx: &mut Context<'_>,
        param: &Param,
        raw: Option<&super::parser::Raw>,
    ) -> Result<(), Failure> {
        let value = match param.process(raw) {
            Ok(value) => {
                if !ctx.resilient_parsing && value == Value::Bool(true) {
                    if let Some(action) = param.eager_action() {
                        return Err(ctx.augment(Self::eager(ctx, action)));
                    }
                }
                value
            }
            Err(_) if ctx.resilient_parsing => Value::None,
            Err(error) => return Err(ctx.augment(Failure::from(error))),
        };
        if param.expose_value() {
            ctx.params.insert(param.name(), value);
        }
        Ok(())
    }

    /// The callbacks of `--help` and `--version`: print, then `ctx.exit()`.
    fn eager(ctx: &Context<'_>, action: &EagerAction) -> Failure {
        match action {
            EagerAction::Help => echo_to(Stream::Stdout, &ctx.get_help(), true),
            EagerAction::Version { version, prog_name } => echo_to(
                Stream::Stdout,
                &format!("{prog_name}, version {version}"),
                true,
            ),
        }
        Failure::from(ctx.exit(0))
    }

    /// `Command.invoke` / `Group.invoke`.
    fn invoke(&self, ctx: &mut Context<'_>) -> Result<(), Failure> {
        if !self.is_group {
            return self.invoke_callback(ctx);
        }
        if ctx.protected_args.is_empty() {
            if self.invoke_without_command {
                return self.invoke_callback(ctx);
            }
            return Err(ctx.fail("Missing command.".to_string()));
        }

        let mut args = std::mem::take(&mut ctx.protected_args);
        args.append(&mut ctx.args);

        let (cmd_name, cmd, rest) = self.resolve_command(ctx, &args)?;
        ctx.invoked_subcommand = Some(cmd_name.clone());
        self.invoke_callback(ctx)?;

        let parent_path = ctx.child_parent_path();
        let mut sub_ctx = Context::new(
            cmd,
            &cmd_name,
            Some(&parent_path),
            false,
            ctx.object.clone(),
        );
        cmd.parse_args(&mut sub_ctx, &rest)?;
        cmd.invoke(&mut sub_ctx)
    }

    /// `Context.invoke(self.callback, **ctx.params)` under `augment_usage_errors(ctx)`.
    fn invoke_callback(&self, ctx: &mut Context<'_>) -> Result<(), Failure> {
        let Some(callback) = &self.callback else {
            return Ok(());
        };
        let params = ctx.params.clone();
        callback(ctx, &params).map_err(|error| ctx.augment(Failure::from(error)))
    }

    /// `Group.resolve_command`: the subcommand named by the first word. A first word that is not a
    /// command but looks like an option is parsed again, so that its own error (or `--help`) wins.
    fn resolve_command<'s>(
        &'s self,
        ctx: &mut Context<'_>,
        args: &[String],
    ) -> Result<(String, &'s Command, Vec<String>), Failure> {
        let cmd_name = args[0].clone();
        match self.get_command(&cmd_name) {
            Some(cmd) => Ok((cmd_name, cmd, args[1..].to_vec())),
            None => {
                if !split_opt(&cmd_name).0.is_empty() {
                    self.parse_args(ctx, args)?;
                }
                Err(ctx.fail(format!("No such command {}.", py::fmt::repr_str(&cmd_name))))
            }
        }
    }
}

/// `iter_params_for_processing`: the eager parameters first, then by the place they first stood on the
/// line, then the ones not given in declaration order (a stable sort).
fn iter_params_for_processing<'p>(order: &[String], declared: Vec<&'p Param>) -> Vec<&'p Param> {
    let mut params = declared;
    params.sort_by_key(|param| {
        let index = order.iter().position(|name| name == param.name());
        (!param.is_eager(), index.unwrap_or(usize::MAX))
    });
    params
}

// ---------------------------------------------------------------------------------------------------
// Help

impl Command {
    /// `format_help`: usage, help text, options (and a group's commands); no epilog is declared.
    fn format_help(&self, ctx: &Context<'_>, formatter: &mut HelpFormatter) {
        self.format_usage(ctx, formatter);
        self.format_help_text(formatter);
        self.format_options(formatter);
        if self.is_group {
            self.format_commands(formatter);
        }
    }

    /// `format_usage`: `Usage: <command path> <pieces>`.
    fn format_usage(&self, ctx: &Context<'_>, formatter: &mut HelpFormatter) {
        let pieces = self.collect_usage_pieces();
        formatter.write_usage(&ctx.command_path, &pieces.join(" "), None);
    }

    /// `collect_usage_pieces`: `[OPTIONS]`, the arguments, and `COMMAND [ARGS]...` for a group.
    fn collect_usage_pieces(&self) -> Vec<String> {
        let mut rv = vec![OPTIONS_METAVAR.to_string()];
        for param in self.get_params() {
            rv.extend(param.get_usage_pieces());
        }
        if self.is_group {
            rv.push(SUBCOMMAND_METAVAR.to_string());
        }
        rv
    }

    /// `format_help_text`: the docstring cleaned (`inspect.cleandoc`) and cut at the first form feed.
    fn format_help_text(&self, formatter: &mut HelpFormatter) {
        let cleaned = cleandoc(&self.doc);
        let text = cleaned.split('\x0c').next().unwrap_or_default();
        if !text.is_empty() {
            formatter.write_paragraph();
            formatter.indent();
            formatter.write_text(text);
            formatter.dedent();
        }
    }

    /// `format_options`: the Options table.
    fn format_options(&self, formatter: &mut HelpFormatter) {
        let opts: Vec<(String, String)> = self
            .get_params()
            .iter()
            .filter_map(|param| param.get_help_record())
            .collect();
        if !opts.is_empty() {
            write_section(formatter, "Options", &opts);
        }
    }

    /// `Group.format_commands`: the Commands table, each with its short help cut to fit.
    fn format_commands(&self, formatter: &mut HelpFormatter) {
        let commands: Vec<(&str, &Command)> = self
            .list_commands()
            .into_iter()
            .filter_map(|name| self.get_command(name).map(|cmd| (name, cmd)))
            .collect();
        let Some(longest) = commands
            .iter()
            .map(|(name, _)| py::text::char_len(name))
            .max()
        else {
            return;
        };
        // allow for 3 times the default spacing
        let limit = formatter.width() as i64 - 6 - longest as i64;
        let limit = usize::try_from(limit).unwrap_or(0);
        let rows: Vec<(String, String)> = commands
            .iter()
            .map(|(name, cmd)| (name.to_string(), cmd.get_short_help_str(limit)))
            .collect();
        if !rows.is_empty() {
            write_section(formatter, "Commands", &rows);
        }
    }
}

/// `with formatter.section(name): formatter.write_dl(rows)`.
fn write_section(formatter: &mut HelpFormatter, name: &str, rows: &[(String, String)]) {
    formatter.write_paragraph();
    formatter.write_heading(name);
    formatter.indent();
    formatter.write_dl(rows);
    formatter.dedent();
}

// ---------------------------------------------------------------------------------------------------
// Groups

/// `@click.group(name=name)`.
pub struct Group(Command);

impl Group {
    pub fn new(name: &str) -> Group {
        let mut command = Command::new(name);
        command.is_group = true;
        Group(command)
    }

    pub fn help(self, doc: &str) -> Group {
        Group(self.0.help(doc))
    }

    pub fn param(self, param: impl Into<Param>) -> Group {
        Group(self.0.param(param))
    }

    pub fn callback<F>(self, f: F) -> Group
    where
        F: for<'c> Fn(&mut Context<'c>, &Params) -> Result<(), ClickError> + 'static,
    {
        Group(self.0.callback(f))
    }

    /// `invoke_without_command=True` (and so `no_args_is_help=False`).
    pub fn invoke_without_command(mut self) -> Group {
        self.0.invoke_without_command = true;
        self
    }

    /// `@click.version_option(version=version, prog_name=prog_name)`, placed where this call stands.
    pub fn version_option(self, version: &str, prog_name: &str) -> Group {
        Group(self.0.param(Opt::version_option(version, prog_name)))
    }

    /// `@group.command()`: `cmd` under its own name.
    pub fn command(self, cmd: Command) -> Group {
        self.add_command(cmd, None)
    }

    /// `@group.group()`: `sub` under its own name.
    pub fn group(self, sub: Group) -> Group {
        self.add_command(sub, None)
    }

    /// `group.add_command(cmd, name=name)`.
    pub fn add_command(mut self, cmd: impl Into<Command>, name: Option<&str>) -> Group {
        let cmd = cmd.into();
        let name = name.map_or_else(|| cmd.name.clone(), str::to_string);
        self.0.subcommands.insert(name, cmd);
        self
    }
}

impl std::ops::Deref for Group {
    type Target = Command;
    fn deref(&self) -> &Command {
        &self.0
    }
}

impl From<Group> for Command {
    fn from(group: Group) -> Command {
        group.0
    }
}

#[cfg(test)]
mod tests {
    //! The probes p03 to p08 run on the Rust twin of `cli_mirror.py`, each case compared with what
    //! click 8.2.1 printed (`recorded.rs`), in the probes' order.

    use super::recorded::{
        P03_HELP_GROUPS, P04_HELP_CONFIG_SET, P04_HELP_GENERATE, P05_HELP_WIDTH, P06_USAGE_ERRORS,
        P07_PARSED_COMMANDS, P07_PARSED_OPTIONS, P08_EXCEPTIONS,
    };
    use super::test_mirror::{self, RunOptions, RunOutcome};
    use super::Command;
    use serde_json::{json, Value as Json};

    /// The recorded cases of one probe, in order, and the mismatches found so far.
    struct Probe {
        cases: std::vec::IntoIter<(String, Json)>,
        failures: Vec<String>,
    }

    impl Probe {
        fn new(stdout: &str) -> Probe {
            let cases: Vec<(String, Json)> = stdout
                .lines()
                .map(|line| {
                    let record: Json = serde_json::from_str(line).expect("a recorded line is JSON");
                    let case = record["case"].as_str().expect("a case name").to_string();
                    (case, record["result"].clone())
                })
                .collect();
            Probe {
                cases: cases.into_iter(),
                failures: Vec::new(),
            }
        }

        /// The next recorded case must be `case` with the result `got`.
        fn check(&mut self, case: &str, got: Json) {
            let (recorded_case, expected) = self.cases.next().expect("one more recorded case");
            assert_eq!(
                recorded_case, case,
                "the cases are taken in the probe's order"
            );
            if got != expected {
                self.failures
                    .push(format!("{case}\n  got:      {got}\n  expected: {expected}"));
            }
        }

        /// Every recorded case was checked and matched.
        fn finish(mut self) {
            let rest: Vec<String> = self.cases.by_ref().map(|(case, _)| case).collect();
            assert!(rest.is_empty(), "recorded cases not checked: {rest:?}");
            assert!(
                self.failures.is_empty(),
                "{} case(s) differ:\n{}",
                self.failures.len(),
                self.failures.join("\n")
            );
        }
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn cli() -> Command {
        test_mirror::cli().into()
    }

    fn run_with(
        command: &Command,
        args: &[&str],
        prog_name: &str,
        options: &RunOptions,
    ) -> RunOutcome {
        test_mirror::run(command, &words(args), prog_name, options)
    }

    fn run(args: &[&str]) -> RunOutcome {
        run_with(&cli(), args, "codewiki", &RunOptions::default())
    }

    /// The dict `run` of the probe returns.
    fn full(args: &[&str], outcome: RunOutcome) -> Json {
        let (code, stdout, stderr, exception) = outcome;
        json!({"args": args, "exit_code": code, "stdout": stdout, "stderr": stderr, "exception": exception})
    }

    /// `{"exit_code", "stdout", "stderr"}` of a run.
    fn streams(outcome: RunOutcome) -> Json {
        let (code, stdout, stderr, _) = outcome;
        json!({"exit_code": code, "stdout": stdout, "stderr": stderr})
    }

    /// `" ".join(["codewiki"] + args)`.
    fn plain_label(args: &[&str]) -> String {
        std::iter::once("codewiki")
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `label(args)` of the probe: an empty word is written `''`.
    fn label(args: &[&str]) -> String {
        std::iter::once("codewiki")
            .chain(args.iter().map(|a| if a.is_empty() { "''" } else { a }))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `values(args)` of the probe: the parsed parameters (the first line printed), or the exit code
    /// and the last line of stderr when click refused the line.
    fn values(args: &[&str]) -> Json {
        let (code, stdout, stderr, exception) = run(args);
        if code != Some(0) || exception.is_some() {
            let trimmed = stderr.trim_end_matches('\n');
            let last = trimmed.split('\n').next_back().unwrap_or_default();
            return json!({"exit_code": code, "error": last, "exception": exception});
        }
        let first = stdout.split('\n').next().unwrap_or_default();
        serde_json::from_str(first).unwrap_or_else(|e| panic!("{first:?} is not JSON: {e}"))
    }

    /// p03 (the groups and small commands: `--help`, the bare command, `--version`, and which of them
    /// wins over the rest of the line) and p04 (the help of `config set` and `generate`).
    #[test]
    fn help_matches_recorded() {
        let mut probe = Probe::new(P03_HELP_GROUPS);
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
            probe.check(&plain_label(args), full(args, run(args)));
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
            let (code, stdout, stderr, _) = run(args);
            let first = stdout.split('\n').next().unwrap_or_default();
            let lines: Vec<&str> = stderr.split('\n').take(4).collect();
            let brief = json!({"exit_code": code, "stdout": first, "stderr": lines});
            probe.check(&format!("order: {}", plain_label(args)), brief);
        }
        probe.finish();

        let mut probe = Probe::new(P04_HELP_CONFIG_SET);
        let args = ["config", "set", "--help"];
        probe.check("codewiki config set --help", full(&args, run(&args)));
        probe.finish();

        let mut probe = Probe::new(P04_HELP_GENERATE);
        let args = ["generate", "--help"];
        probe.check("codewiki generate --help", full(&args, run(&args)));
        let (_, stdout, _, _) = run_with(
            &test_mirror::generate_command(),
            &["--help"],
            "generate",
            &RunOptions::default(),
        );
        let first = stdout.split('\n').next().unwrap_or_default();
        probe.check(
            "generate_command --help, prog name 'generate': first line",
            json!(first),
        );
        probe.finish();
    }

    /// p05: the help and an error's usage line at other terminal widths (COLUMNS).
    #[test]
    fn help_width_matches_recorded() {
        let mut probe = Probe::new(P05_HELP_WIDTH);
        let at = |args: &[&str], columns: &str| {
            let options = RunOptions {
                columns: Some(columns.to_string()),
                ..RunOptions::default()
            };
            full(args, run_with(&cli(), args, "codewiki", &options))
        };
        for columns in ["60", "40", "200"] {
            let args = ["config", "pricing", "set", "--help"];
            probe.check(
                &format!("COLUMNS={columns} codewiki config pricing set --help"),
                at(&args, columns),
            );
            let args = ["techdocs", "--help"];
            probe.check(
                &format!("COLUMNS={columns} codewiki techdocs --help"),
                at(&args, columns),
            );
            probe.check(&format!("COLUMNS={columns} codewiki"), at(&[], columns));
        }
        // (the text COLUMNS gets, the repr the probe's label shows)
        for (columns, shown) in [
            ("abc", "'abc'"),
            ("0", "0"),
            ("", "''"),
            ("81", "81"),
            ("79", "79"),
            ("52", "52"),
            ("51", "51"),
        ] {
            let args = ["config", "validate", "--help"];
            probe.check(
                &format!("COLUMNS={shown} codewiki config validate --help"),
                at(&args, columns),
            );
        }
        let args = ["config", "pricing", "set"];
        probe.check("COLUMNS=40 codewiki config pricing set", at(&args, "40"));
        let args = ["techdocs", "a", "b", "c"];
        probe.check("COLUMNS=40 codewiki techdocs a b c", at(&args, "40"));
        probe.finish();
    }

    /// p06: wrong command lines: the message, the usage line (or none), exit code 2.
    #[test]
    fn usage_errors_match_recorded() {
        let mut probe = Probe::new(P06_USAGE_ERRORS);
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
            probe.check(&plain_label(args), streams(run(args)));
        }
        probe.finish();
    }

    /// p07_parsed_commands and p07_parsed_options: the values the callbacks get for good lines.
    #[test]
    fn parsed_commands_match_recorded() {
        let mut probe = Probe::new(P07_PARSED_COMMANDS);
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
            probe.check(&label(args), values(args));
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
            probe.check(&format!("output: {}", label(args)), streams(run(args)));
        }
        probe.finish();

        let mut probe = Probe::new(P07_PARSED_OPTIONS);
        let base = values(&["generate"]);
        probe.check("codewiki generate", base.clone());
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
                // only the parameters that differ from the bare `codewiki generate`
                let differ: serde_json::Map<String, Json> = got
                    .as_object()
                    .expect("the values are a JSON object")
                    .iter()
                    .filter(|(k, v)| base.get(k.as_str()) != Some(*v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                got = Json::Object(differ);
            }
            probe.check(&label(args), got);
        }
        probe.finish();
    }

    /// p08: how a command ends: ClickException, BadParameter by hand, sys.exit, ctx.exit,
    /// KeyboardInterrupt, an exception click does not know; and the same on a terminal.
    #[test]
    fn exceptions_match_recorded() {
        let mut probe = Probe::new(P08_EXCEPTIONS);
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
            let (code, mut stdout, stderr, exception) = run(args);
            if args.first() == Some(&"generate") {
                // drop the long line of parsed values (see p07)
                let rest = stdout
                    .split_once('\n')
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or_default();
                stdout = format!("<values>\n{rest}");
            }
            probe.check(&label(args), full(args, (code, stdout, stderr, exception)));
        }
        let tty: &[&[&str]] = &[
            &["config", "pricing", "remove", "missing"],
            &["nosuch"],
            &["config", "validate"],
            &["config", "validate", "--quick"],
        ];
        for args in tty {
            let options = RunOptions {
                tty: true,
                ..RunOptions::default()
            };
            let outcome = run_with(&cli(), args, "codewiki", &options);
            probe.check(&format!("tty: {}", label(args)), full(args, outcome));
        }
        probe.finish();
    }

    /// `main`: an error click does not know is printed as `<class>: <text>` with exit code 1; an
    /// Abort from a callback prints `Aborted!`; a CancelledError leaves `main_standalone` as `Err`.
    #[test]
    fn main_prints_what_click_does_not_handle() {
        use crate::deps::click::streams::{Capture, CaptureOptions};
        use crate::py::exceptions::{BaseError, BuiltinError};

        let boom = Command::new("boom").callback(|_ctx, _p| {
            Err(super::ClickError::other(BuiltinError::RuntimeError(
                "boom".to_string(),
            )))
        });
        let capture = Capture::start(CaptureOptions::default());
        assert_eq!(boom.main(&[], "boom"), 1);
        assert_eq!(capture.stderr(), "RuntimeError: boom\n");
        assert_eq!(capture.stdout(), "");
        drop(capture);

        let abort = Command::new("abort").callback(|_ctx, _p| Err(super::ClickError::Abort));
        let capture = Capture::start(CaptureOptions::default());
        assert_eq!(abort.main(&[], "abort"), 1);
        assert_eq!(capture.stderr(), "Aborted!\n");
        drop(capture);

        let cancelled = Command::new("cancelled").callback(|_ctx, _p| {
            Err(super::ClickError::Base(BaseError::CancelledError(
                String::new(),
            )))
        });
        let capture = Capture::start(CaptureOptions::default());
        let result = cancelled.main_standalone(&[], "cancelled");
        assert!(matches!(
            result,
            Err(super::ClickError::Base(BaseError::CancelledError(_)))
        ));
        assert_eq!(capture.output(), "");
        assert_eq!(cancelled.main(&[], "cancelled"), 1);
        assert_eq!(capture.stderr(), "CancelledError\n");
    }

    /// `make_context(.., resilient_parsing=True)` (shell completion): nothing fails, no eager option
    /// acts, and a group keeps the subcommand's words apart.
    #[test]
    fn resilient_context_never_fails() {
        use crate::deps::click::streams::{Capture, CaptureOptions};

        let capture = Capture::start(CaptureOptions::default());
        let cli = cli();
        assert!(cli.is_group());
        let args = words(&["--help", "config", "set", "--bogus"]);
        let ctx = cli
            .make_context("codewiki", &args, None, true)
            .expect("resilient parsing never fails");
        assert_eq!(ctx.protected_args(), ["config".to_string()]);
        assert_eq!(ctx.args(), ["set".to_string(), "--bogus".to_string()]);
        assert_eq!(ctx.command().name(), "cli");
        assert_eq!(ctx.command_path(), "codewiki");
        assert!(
            ctx.params().iter().next().is_none(),
            "--help and --version are not exposed"
        );

        let generate = test_mirror::generate_command();
        let args = words(&["--max-tokens", "abc", "extra", "--output"]);
        let ctx = generate
            .make_context("generate", &args, Some("codewiki"), true)
            .expect("resilient parsing never fails");
        assert_eq!(ctx.command_path(), "codewiki generate");
        assert_eq!(ctx.info_name(), "generate");
        assert!(ctx.params().get("max_tokens").is_none());
        assert_eq!(capture.output(), "", "nothing is printed");

        // not resilient: the parser's error comes back
        let err = generate.make_context("generate", &words(&["--bogus"]), None, false);
        assert!(matches!(err, Err(super::ClickError::NoSuchOption { .. })));
    }
}
