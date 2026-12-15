//! click/shell_completion.py: the three shells' scripts and the candidates.
//!
//! A port of click 8.2.1's `shell_complete` for the shapes the program declares: no chained groups,
//! no hidden or repeated options, no custom completion functions, every parameter takes one value.

use std::collections::HashSet;

use super::commands::{Command, Context};
use super::params::Param;
use super::parser::{split_opt, OptionParser};
use super::streams::Stream;
use super::termui::echo_to;
use super::types::{parse_python_int, ParamType};
use crate::py;
use crate::py::exceptions::{format_exc, AnyError, BuiltinError, OsError};

// Only Bash >= 4.4 has the nosort option.
const SOURCE_BASH: &str = r#"%(complete_func)s() {
    local IFS=$'\n'
    local response

    response=$(env COMP_WORDS="${COMP_WORDS[*]}" COMP_CWORD=$COMP_CWORD %(complete_var)s=bash_complete $1)

    for completion in $response; do
        IFS=',' read type value <<< "$completion"

        if [[ $type == 'dir' ]]; then
            COMPREPLY=()
            compopt -o dirnames
        elif [[ $type == 'file' ]]; then
            COMPREPLY=()
            compopt -o default
        elif [[ $type == 'plain' ]]; then
            COMPREPLY+=($value)
        fi
    done

    return 0
}

%(complete_func)s_setup() {
    complete -o nosort -F %(complete_func)s %(prog_name)s
}

%(complete_func)s_setup;
"#;

const SOURCE_ZSH: &str = r#"#compdef %(prog_name)s

%(complete_func)s() {
    local -a completions
    local -a completions_with_descriptions
    local -a response
    (( ! $+commands[%(prog_name)s] )) && return 1

    response=("${(@f)$(env COMP_WORDS="${words[*]}" COMP_CWORD=$((CURRENT-1)) %(complete_var)s=zsh_complete %(prog_name)s)}")

    for type key descr in ${response}; do
        if [[ "$type" == "plain" ]]; then
            if [[ "$descr" == "_" ]]; then
                completions+=("$key")
            else
                completions_with_descriptions+=("$key":"$descr")
            fi
        elif [[ "$type" == "dir" ]]; then
            _path_files -/
        elif [[ "$type" == "file" ]]; then
            _path_files -f
        fi
    done

    if [ -n "$completions_with_descriptions" ]; then
        _describe -V unsorted completions_with_descriptions -U
    fi

    if [ -n "$completions" ]; then
        compadd -U -V unsorted -a completions
    fi
}

if [[ $zsh_eval_context[-1] == loadautofunc ]]; then
    # autoload from fpath, call function directly
    %(complete_func)s "$@"
else
    # eval/source/. command, register function for later
    compdef %(complete_func)s %(prog_name)s
fi
"#;

const SOURCE_FISH: &str = r#"function %(complete_func)s;
    set -l response (env %(complete_var)s=fish_complete COMP_WORDS=(commandline -cp) COMP_CWORD=(commandline -t) %(prog_name)s);

    for completion in $response;
        set -l metadata (string split "," $completion);

        if test $metadata[1] = "dir";
            __fish_complete_directories $metadata[2];
        else if test $metadata[1] = "file";
            __fish_complete_path $metadata[2];
        else if test $metadata[1] = "plain";
            echo $metadata[2];
        end;
    end;
end;

complete --no-files --command %(prog_name)s --arguments "(%(complete_func)s)";
"#;

/// The shells of `_available_shells`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    /// `get_completion_class(shell)`.
    fn from_name(name: &str) -> Option<Shell> {
        match name {
            "bash" => Some(Shell::Bash),
            "zsh" => Some(Shell::Zsh),
            "fish" => Some(Shell::Fish),
            _ => None,
        }
    }

    fn source_template(self) -> &'static str {
        match self {
            Shell::Bash => SOURCE_BASH,
            Shell::Zsh => SOURCE_ZSH,
            Shell::Fish => SOURCE_FISH,
        }
    }
}

/// `CompletionItem`: a candidate, its kind (`plain`, `dir`, `file`) and its help.
#[derive(Debug, Clone, PartialEq)]
struct CompletionItem {
    value: String,
    kind: &'static str,
    help: Option<String>,
}

impl CompletionItem {
    fn plain(value: &str, help: Option<String>) -> CompletionItem {
        CompletionItem {
            value: value.to_string(),
            kind: "plain",
            help,
        }
    }

    /// `item.help` as Python's truth test sees it.
    fn help_text(&self) -> Option<&str> {
        self.help.as_deref().filter(|h| !h.is_empty())
    }
}

/// click.shell_completion.shell_complete: what `main` does when `complete_var` is set (not empty).
/// `instruction` is `<shell>_<source|complete>`: `bash_source` / `zsh_source` / `fish_source` print the
/// script; `bash_complete` / `zsh_complete` / `fish_complete` read COMP_WORDS and COMP_CWORD
/// and print the candidates; returns 0. Anything else: 1 and no output.
///
/// An error Python would let out of `main` (a missing COMP_WORDS, a COMP_CWORD that is not a number,
/// bash that cannot be run) is printed as the last line of its traceback on stderr, and the code is 1.
pub fn shell_complete(
    cli: &Command,
    prog_name: &str,
    complete_var: &str,
    instruction: &str,
) -> i32 {
    let (shell, instruction) = instruction.split_once('_').unwrap_or((instruction, ""));
    let Some(shell) = Shell::from_name(shell) else {
        return 1;
    };
    let result = match instruction {
        "source" => source(shell, prog_name, complete_var),
        "complete" => complete(shell, cli, prog_name),
        _ => return 1,
    };
    match result {
        Ok(text) => {
            echo_to(Stream::Stdout, &text, true);
            0
        }
        Err(error) => {
            echo_to(Stream::Stderr, &format_exc(error.as_ref()), true);
            1
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// The scripts

/// `ShellComplete.func_name`: `_<prog>_completion`, `-` as `_` and every other non-word character
/// (ASCII rules) left out.
fn func_name(prog_name: &str) -> String {
    let safe_name: String = prog_name
        .replace('-', "_")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    format!("_{safe_name}_completion")
}

/// `source_template % source_vars()`: each `%(name)s` replaced in one pass.
fn format_template(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("%(") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let filled = after.find(")s").and_then(|end| {
            let name = &after[..end];
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (end, *value))
        });
        match filled {
            Some((end, value)) => {
                out.push_str(value);
                rest = &after[end + 2..];
            }
            None => {
                out.push_str("%(");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `ShellComplete.source` (with `BashComplete._check_version` first for bash).
fn source(shell: Shell, prog_name: &str, complete_var: &str) -> Result<String, AnyError> {
    if shell == Shell::Bash {
        check_bash_version()?;
    }
    let complete_func = func_name(prog_name);
    Ok(format_template(
        shell.source_template(),
        &[
            ("complete_func", &complete_func),
            ("complete_var", complete_var),
            ("prog_name", prog_name),
        ],
    ))
}

/// `BashComplete._check_version`: `bash --norc -c 'echo "${BASH_VERSION}"'`; a warning on stderr when
/// bash is older than 4.4 (compared as text, as click does) or its version cannot be read.
fn check_bash_version() -> Result<(), AnyError> {
    let version_re = py::re::pattern(r"^(\d+)\.(\d+)\.\d+", py::re::NONE);
    let output = match py::fs::which("bash") {
        None => None,
        Some(bash_exe) => {
            let exe = py::path::from_text(&bash_exe);
            let mut command = std::process::Command::new(&exe);
            command
                .args(["--norc", "-c", "echo \"${BASH_VERSION}\""])
                .stdin(std::process::Stdio::inherit())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::inherit());
            py::env::apply_to(&mut command);
            let output = command
                .output()
                .map_err(|e| OsError::from_io(&e, Some(&exe)))?;
            Some(py::text::decode_utf8(
                &output.stdout,
                py::text::Errors::Strict,
            )?)
        }
    };
    let version = output.as_deref().and_then(|text| {
        version_re.search(text).map(|m| {
            (
                m.group(1).unwrap_or_default().to_string(),
                m.group(2).unwrap_or_default().to_string(),
            )
        })
    });
    match version {
        Some((major, minor)) => {
            if major.as_str() < "4" || (major == "4" && minor.as_str() < "4") {
                echo_to(
                    Stream::Stderr,
                    "Shell completion is not supported for Bash versions older than 4.4.",
                    true,
                );
            }
        }
        None => echo_to(
            Stream::Stderr,
            "Couldn't detect Bash version, shell completion is not supported.",
            true,
        ),
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// The candidates

/// `os.environ[name]`: a missing variable is `KeyError`.
fn environ(name: &str) -> Result<String, BuiltinError> {
    py::env::var(name).ok_or_else(|| BuiltinError::KeyError(name.to_string()))
}

/// Python's `seq[index]`: a negative index counts from the end; None when out of range.
fn py_index(items: &[String], index: i64) -> Option<&String> {
    let len = items.len() as i64;
    let index = if index < 0 { index + len } else { index };
    usize::try_from(index).ok().and_then(|i| items.get(i))
}

/// Python's `seq[start:end]`.
fn py_slice(items: &[String], start: i64, end: i64) -> Vec<String> {
    let len = items.len() as i64;
    let clamp = |i: i64| {
        let i = if i < 0 { i + len } else { i };
        i.clamp(0, len) as usize
    };
    let (start, end) = (clamp(start), clamp(end));
    if start < end {
        items[start..end].to_vec()
    } else {
        Vec::new()
    }
}

/// `get_completion_args` of each shell: the complete words before the incomplete one, and that one.
fn completion_args(shell: Shell) -> Result<(Vec<String>, String), BuiltinError> {
    let cwords = split_arg_string(&environ("COMP_WORDS")?);
    match shell {
        Shell::Bash | Shell::Zsh => {
            let text = environ("COMP_CWORD")?;
            let cword = parse_python_int(&text).ok_or_else(|| {
                BuiltinError::ValueError(format!(
                    "invalid literal for int() with base 10: {}",
                    py::fmt::repr_str(&text)
                ))
            })?;
            let args = py_slice(&cwords, 1, cword);
            let incomplete = py_index(&cwords, cword).cloned().unwrap_or_default();
            Ok((args, incomplete))
        }
        Shell::Fish => {
            let incomplete = environ("COMP_CWORD")?;
            let mut args = py_slice(&cwords, 1, i64::MAX);
            // Fish stores the partial word in both COMP_WORDS and COMP_CWORD, remove it from
            // complete args.
            if !incomplete.is_empty() && args.last() == Some(&incomplete) {
                args.pop();
            }
            Ok((args, incomplete))
        }
    }
}

/// `ShellComplete.complete`: the candidates, one formatted item per line.
fn complete(shell: Shell, cli: &Command, prog_name: &str) -> Result<String, AnyError> {
    let (args, incomplete) = completion_args(shell)?;
    let completions = get_completions(cli, prog_name, args, &incomplete)?;
    let out: Vec<String> = completions
        .iter()
        .map(|item| format_completion(shell, item))
        .collect();
    Ok(out.join("\n"))
}

/// `format_completion` of each shell.
fn format_completion(shell: Shell, item: &CompletionItem) -> String {
    match shell {
        Shell::Bash => format!("{},{}", item.kind, item.value),
        Shell::Zsh => format!(
            "{}\n{}\n{}",
            item.kind,
            item.value,
            item.help_text().unwrap_or("_")
        ),
        Shell::Fish => match item.help_text() {
            Some(help) => format!("{},{}\t{}", item.kind, item.value, help),
            None => format!("{},{}", item.kind, item.value),
        },
    }
}

/// The context completion ends in, with what click's `Context` keeps of it that this file reads:
/// `_opt_prefixes` (one-character prefixes) and the names whose source is the command line.
struct Resolved<'a> {
    ctx: Context<'a>,
    opt_prefixes: HashSet<String>,
    from_command_line: HashSet<String>,
}

impl Resolved<'_> {
    /// `_start_of_option`.
    fn start_of_option(&self, value: &str) -> bool {
        value
            .chars()
            .next()
            .is_some_and(|c| self.opt_prefixes.contains(&c.to_string()))
    }

    /// `ctx.get_parameter_source(name) is ParameterSource.COMMANDLINE`.
    fn given_on_command_line(&self, name: &str) -> bool {
        self.from_command_line.contains(name)
    }
}

/// `ShellComplete.get_completions`.
fn get_completions(
    cli: &Command,
    prog_name: &str,
    mut args: Vec<String>,
    incomplete: &str,
) -> Result<Vec<CompletionItem>, AnyError> {
    let resolved = resolve_context(cli, prog_name, &args)?;
    let (target, incomplete) = resolve_incomplete(&resolved, &mut args, incomplete);
    Ok(match target {
        Target::Command => command_complete(&resolved, &incomplete),
        Target::Param(param) => param_complete(param, &incomplete),
    })
}

/// What `make_context` adds to a context besides the values: the prefixes of the command's options
/// (`_Option.prefixes`: the first character of each name) and the destinations the parser filled
/// from the line (their source is COMMANDLINE).
fn parse_facts(command: &Command, args: &[String]) -> (HashSet<String>, HashSet<String>) {
    let mut prefixes: HashSet<String> = HashSet::new();
    prefixes.insert("-".to_string());
    let mut parser = OptionParser::new(!command.is_group());
    for param in command.get_params() {
        for opt in param.opts().iter().chain(param.secondary_opts()) {
            let (prefix, _) = split_opt(opt);
            if let Some(c) = prefix.chars().next() {
                prefixes.insert(c.to_string());
            }
        }
        param.add_to_parser(&mut parser);
    }
    let parsed = parser.parse_args_resilient(args);
    (prefixes, parsed.opts.keys().cloned().collect())
}

/// `_resolve_context`: the contexts made with `resilient_parsing`, down through the groups as long as
/// the words name subcommands.
fn resolve_context<'a>(
    cli: &'a Command,
    prog_name: &str,
    args: &[String],
) -> Result<Resolved<'a>, AnyError> {
    let ctx = cli.make_context(prog_name, args, None, true)?;
    let (opt_prefixes, from_command_line) = parse_facts(cli, args);
    let mut resolved = Resolved {
        ctx,
        opt_prefixes,
        from_command_line,
    };
    let mut rest = remaining_args(&resolved.ctx);
    while !rest.is_empty() {
        let command = resolved.ctx.command();
        if !command.is_group() {
            break;
        }
        // `Group.resolve_command` under resilient parsing: no error for an unknown name.
        let name = rest[0].clone();
        let Some(cmd) = command.get_command(&name) else {
            return Ok(resolved);
        };
        let sub_args = rest[1..].to_vec();
        let sub_ctx =
            cmd.make_context(&name, &sub_args, Some(resolved.ctx.command_path()), true)?;
        let (prefixes, from_command_line) = parse_facts(cmd, &sub_args);
        resolved.ctx = sub_ctx;
        // a child context starts from its parent's prefixes
        resolved.opt_prefixes.extend(prefixes);
        resolved.from_command_line = from_command_line;
        rest = remaining_args(&resolved.ctx);
    }
    Ok(resolved)
}

/// `ctx._protected_args + ctx.args`.
fn remaining_args(ctx: &Context<'_>) -> Vec<String> {
    let mut rest = ctx.protected_args().to_vec();
    rest.extend_from_slice(ctx.args());
    rest
}

/// The object that gives the candidates: the command, or one of its parameters.
enum Target<'a> {
    Command,
    Param(&'a Param),
}

/// `_resolve_incomplete`.
fn resolve_incomplete<'a>(
    resolved: &Resolved<'a>,
    args: &mut Vec<String>,
    incomplete: &str,
) -> (Target<'a>, String) {
    // Different shells treat an "=" between a long option name and value differently. Always split
    // and discard the "=" to make completion easier.
    let mut incomplete = incomplete.to_string();
    if incomplete == "=" {
        incomplete.clear();
    } else if incomplete.contains('=') && resolved.start_of_option(&incomplete) {
        let (name, value) = incomplete
            .split_once('=')
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .unwrap_or_default();
        args.push(name);
        incomplete = value;
    }

    // The "--" marker tells Click to stop treating values as options even if they start with the
    // option character.
    if !args.iter().any(|a| a == "--") && resolved.start_of_option(&incomplete) {
        return (Target::Command, incomplete);
    }

    let params = resolved.ctx.command().get_params();

    // If the last complete arg is an option name with an incomplete value, the option will provide
    // value completions.
    if let Some(param) = params
        .iter()
        .copied()
        .find(|param| is_incomplete_option(resolved, args, param))
    {
        return (Target::Param(param), incomplete);
    }

    // It's not an option name or value. The first argument without a parsed value will provide
    // value completions.
    if let Some(param) = params
        .iter()
        .copied()
        .find(|param| is_incomplete_argument(resolved, param))
    {
        return (Target::Param(param), incomplete);
    }

    // There were no unparsed arguments, the command may be a group that will provide command name
    // completions.
    (Target::Command, incomplete)
}

/// `_is_incomplete_argument`: an argument (each takes one value here) not given on the line.
fn is_incomplete_argument(resolved: &Resolved<'_>, param: &Param) -> bool {
    matches!(param, Param::Arg(_)) && !resolved.given_on_command_line(param.name())
}

/// `_is_incomplete_option`: an option that takes a value (one, here) and is the last word.
fn is_incomplete_option(resolved: &Resolved<'_>, args: &[String], param: &Param) -> bool {
    if !matches!(param, Param::Opt(_)) || param.is_flag() {
        return false;
    }
    let nargs = 1;
    let mut last_option: Option<&String> = None;
    for (index, arg) in args.iter().rev().enumerate() {
        if index + 1 > nargs {
            break;
        }
        if resolved.start_of_option(arg) {
            last_option = Some(arg);
        }
    }
    last_option.is_some_and(|opt| param.opts().contains(opt))
}

/// `Group.shell_complete` and `Command.shell_complete`: the subcommands that start with the word
/// (a group's), then, when the word does not start with a letter or digit, the names of the options
/// not given on the line yet.
fn command_complete(resolved: &Resolved<'_>, incomplete: &str) -> Vec<CompletionItem> {
    let command = resolved.ctx.command();
    let mut results: Vec<CompletionItem> = Vec::new();
    if command.is_group() {
        for name in command.list_commands() {
            if name.starts_with(incomplete) {
                if let Some(cmd) = command.get_command(name) {
                    results.push(CompletionItem::plain(
                        name,
                        Some(cmd.get_short_help_str(45)),
                    ));
                }
            }
        }
    }
    let starts_with_symbol = incomplete
        .chars()
        .next()
        .is_some_and(|c| !py::text::is_alnum(&c.to_string()));
    if starts_with_symbol {
        for param in command.get_params() {
            if !matches!(param, Param::Opt(_)) || resolved.given_on_command_line(param.name()) {
                continue;
            }
            let help = option_help(param);
            for name in param.opts().iter().chain(param.secondary_opts()) {
                if name.starts_with(incomplete) {
                    results.push(CompletionItem::plain(name, help.clone()));
                }
            }
        }
    }
    results
}

/// `Parameter.shell_complete`: the type's candidates (`Choice`, `Path`; none for the others).
fn param_complete(param: &Param, incomplete: &str) -> Vec<CompletionItem> {
    match param.param_type() {
        ParamType::Choice {
            choices,
            case_sensitive,
        } => {
            let matched: Vec<&String> = if *case_sensitive {
                choices
                    .iter()
                    .filter(|c| c.starts_with(incomplete))
                    .collect()
            } else {
                let incomplete = incomplete.to_lowercase();
                choices
                    .iter()
                    .filter(|c| c.to_lowercase().starts_with(&incomplete))
                    .collect()
            };
            matched
                .into_iter()
                .map(|c| CompletionItem::plain(c, None))
                .collect()
        }
        ParamType::Path {
            file_okay,
            dir_okay,
            ..
        } => {
            let kind = if *dir_okay && !*file_okay {
                "dir"
            } else {
                "file"
            };
            vec![CompletionItem {
                value: incomplete.to_string(),
                kind,
                help: None,
            }]
        }
        _ => Vec::new(),
    }
}

/// `param.help` of an option: the help text of its help record without the extras click adds after
/// it (`  [default: ..; <range>; required]`, or `[..]` alone when there is no help text).
fn option_help(param: &Param) -> Option<String> {
    let (_, record) = param.get_help_record()?;
    let Some(inner) = record.strip_suffix(']') else {
        return Some(record).filter(|h| !h.is_empty());
    };
    let range = param.param_type().range_help();
    let is_extras = |extras: &str| {
        extras.starts_with("default: ")
            || range.as_deref().is_some_and(|r| extras.starts_with(r))
            || (param.is_required() && extras == "required")
    };
    if let Some(extras) = inner.strip_prefix('[') {
        if is_extras(extras) {
            return None;
        }
    }
    let mut search_end = inner.len();
    while let Some(start) = inner[..search_end].rfind("  [") {
        if is_extras(&inner[start + 3..]) {
            return Some(inner[..start].to_string()).filter(|h| !h.is_empty());
        }
        search_end = start;
    }
    Some(record).filter(|h| !h.is_empty())
}

// ---------------------------------------------------------------------------------------------------
// split_arg_string

/// The state of `shlex.shlex` in posix mode.
#[derive(Debug, Clone, Copy, PartialEq)]
enum LexState {
    /// `' '`: between words.
    Whitespace,
    /// `'a'`: in a word.
    Word,
    /// `'\''` or `'"'`: inside quotes.
    Quote(char),
    /// `'\\'`: after a backslash; the state to go back to.
    Escape(EscapedFrom),
    /// `None`: the end of the text was read.
    End,
}

/// `escapedstate`: where a backslash was read.
#[derive(Debug, Clone, Copy, PartialEq)]
enum EscapedFrom {
    Word,
    Quote(char),
}

const SHLEX_WHITESPACE: &[char] = &[' ', '\t', '\r', '\n'];

/// `split_arg_string`: `shlex.split` (posix, whitespace_split, no comments) that does not fail on an
/// unfinished text: a missing closing quote or a backslash at the end keeps the partial word as it is.
fn split_arg_string(string: &str) -> Vec<String> {
    let mut chars = string.chars();
    let mut state = LexState::Whitespace;
    let mut out: Vec<String> = Vec::new();
    loop {
        // `read_token`
        let mut token = String::new();
        let mut quoted = false;
        let mut failed = false;
        loop {
            let next = chars.next();
            match state {
                LexState::End => break,
                LexState::Whitespace => match next {
                    None => {
                        state = LexState::End;
                        break;
                    }
                    Some(c) if SHLEX_WHITESPACE.contains(&c) => {
                        if !token.is_empty() || quoted {
                            break;
                        }
                    }
                    Some('\\') => state = LexState::Escape(EscapedFrom::Word),
                    Some(c @ ('\'' | '"')) => state = LexState::Quote(c),
                    Some(c) => {
                        token = c.to_string();
                        state = LexState::Word;
                    }
                },
                LexState::Quote(q) => {
                    quoted = true;
                    match next {
                        // "No closing quotation"
                        None => {
                            failed = true;
                            break;
                        }
                        Some(c) if c == q => state = LexState::Word,
                        Some('\\') if q == '"' => state = LexState::Escape(EscapedFrom::Quote(q)),
                        Some(c) => token.push(c),
                    }
                }
                LexState::Escape(from) => match next {
                    // "No escaped character"
                    None => {
                        failed = true;
                        break;
                    }
                    Some(c) => {
                        if let EscapedFrom::Quote(q) = from {
                            if c != '\\' && c != q {
                                token.push('\\');
                            }
                        }
                        token.push(c);
                        state = match from {
                            EscapedFrom::Word => LexState::Word,
                            EscapedFrom::Quote(q) => LexState::Quote(q),
                        };
                    }
                },
                LexState::Word => match next {
                    None => {
                        state = LexState::End;
                        break;
                    }
                    Some(c) if SHLEX_WHITESPACE.contains(&c) => {
                        state = LexState::Whitespace;
                        if !token.is_empty() || quoted {
                            break;
                        }
                    }
                    Some(c @ ('\'' | '"')) => state = LexState::Quote(c),
                    Some('\\') => state = LexState::Escape(EscapedFrom::Word),
                    Some(c) => token.push(c),
                },
            }
        }
        if failed {
            // `except ValueError: out.append(lex.token)`
            out.push(token);
            return out;
        }
        // in posix mode an empty word that was not quoted is the end (`eof` is None)
        if token.is_empty() && !quoted {
            return out;
        }
        out.push(token);
    }
}

#[cfg(test)]
mod tests {
    //! Probe p12 run on the Rust twin of `cli_mirror.py`, each case compared with what click 8.2.1
    //! printed (`recorded.json`), in the probe's order.

    use super::super::commands::test_mirror::{self, RunOptions};
    use super::super::commands::Command;
    use super::*;
    use serde_json::{json, Value as Json};

    /// The stdout of `p12_shell_completion.py` as recorded on click 8.2.1.
    const P12_SHELL_COMPLETION: &str = r####"{"case": "_CODEWIKI_COMPLETE=bash_source", "result": {"exit_code": 0, "stderr": "", "stdout": "_codewiki_completion() {\n    local IFS=$'\\n'\n    local response\n\n    response=$(env COMP_WORDS=\"${COMP_WORDS[*]}\" COMP_CWORD=$COMP_CWORD _CODEWIKI_COMPLETE=bash_complete $1)\n\n    for completion in $response; do\n        IFS=',' read type value <<< \"$completion\"\n\n        if [[ $type == 'dir' ]]; then\n            COMPREPLY=()\n            compopt -o dirnames\n        elif [[ $type == 'file' ]]; then\n            COMPREPLY=()\n            compopt -o default\n        elif [[ $type == 'plain' ]]; then\n            COMPREPLY+=($value)\n        fi\n    done\n\n    return 0\n}\n\n_codewiki_completion_setup() {\n    complete -o nosort -F _codewiki_completion codewiki\n}\n\n_codewiki_completion_setup;\n\n"}}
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
{"case": "fish_complete 'codewiki generate' + '--up'", "result": {"exit_code": 0, "stderr": "", "stdout": "plain,--update\tIncremental update: only regenerate modules affected by changes since last generation\nplain,--update-rung\tIncremental updater variant used with --update. 0 = legacy file-level invalidation; 1-3 = component-level updater ablation rungs; 3b = rung 3 with 2 hops.\n"}}"####;

    /// The recorded cases, by name.
    fn recorded() -> Vec<(String, Json)> {
        P12_SHELL_COMPLETION
            .lines()
            .map(|line| {
                let record: Json = serde_json::from_str(line).expect("a recorded line is JSON");
                let case = record["case"].as_str().expect("a case name").to_string();
                (case, record["result"].clone())
            })
            .collect()
    }

    /// `complete(shell, env)` of the probe: `cli()` with no arguments and `_CODEWIKI_COMPLETE` set.
    fn complete_case(instruction: &str, env: &[(&str, &str)]) -> Json {
        let cli: Command = test_mirror::cli().into();
        let mut vars = vec![("_CODEWIKI_COMPLETE".to_string(), instruction.to_string())];
        vars.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let options = RunOptions {
            env: vars,
            ..RunOptions::default()
        };
        let (code, stdout, stderr, exception) = test_mirror::run(&cli, &[], "codewiki", &options);
        assert_eq!(exception, None, "{instruction}: no exception");
        json!({"exit_code": code, "stdout": stdout, "stderr": stderr})
    }

    /// Each case of `cases` (name, instruction, env) against the recorded result of that name.
    fn check(cases: &[(String, String, Vec<(String, String)>)]) {
        let recorded = recorded();
        let mut failures = Vec::new();
        for (name, instruction, env) in cases {
            let expected = recorded
                .iter()
                .find(|(case, _)| case == name)
                .map(|(_, result)| result.clone())
                .unwrap_or_else(|| panic!("no recorded case {name}"));
            let env: Vec<(&str, &str)> =
                env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let got = complete_case(instruction, &env);
            if got != expected {
                failures.push(format!("{name}:\n  expected {expected}\n  got      {got}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn source_scripts_match_recorded() {
        let mut cases = Vec::new();
        for shell in ["bash_source", "zsh_source", "fish_source"] {
            cases.push((
                format!("_CODEWIKI_COMPLETE={shell}"),
                shell.to_string(),
                Vec::new(),
            ));
        }
        // an instruction click does not know: exit code 1, nothing printed (the empty one is not an
        // instruction at all: `main` runs as usual)
        for shell in ["bash", "nosuch_source", "bash_nosuch", "", "source"] {
            cases.push((
                format!("_CODEWIKI_COMPLETE={}", py::fmt::repr_str(shell)),
                shell.to_string(),
                Vec::new(),
            ));
        }
        check(&cases);
    }

    #[test]
    fn candidates_match_recorded() {
        let bash: &[(&str, i64)] = &[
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
        let env = |words: &str, cword: &str| {
            vec![
                ("COMP_WORDS".to_string(), words.to_string()),
                ("COMP_CWORD".to_string(), cword.to_string()),
            ]
        };
        let mut cases = Vec::new();
        for (words, index) in bash {
            cases.push((
                format!("bash_complete {} word {index}", py::fmt::repr_str(words)),
                "bash_complete".to_string(),
                env(words, &index.to_string()),
            ));
        }
        cases.push((
            "zsh_complete 'codewiki config '".to_string(),
            "zsh_complete".to_string(),
            env("codewiki config ", "2"),
        ));
        cases.push((
            "zsh_complete 'codewiki generate --doc-type '".to_string(),
            "zsh_complete".to_string(),
            env("codewiki generate --doc-type ", "3"),
        ));
        cases.push((
            "fish_complete 'codewiki config' + ''".to_string(),
            "fish_complete".to_string(),
            env("codewiki config", ""),
        ));
        cases.push((
            "fish_complete 'codewiki generate' + '--up'".to_string(),
            "fish_complete".to_string(),
            env("codewiki generate --up", "--up"),
        ));
        check(&cases);
    }

    #[test]
    fn split_arg_string_follows_shlex() {
        let split = |s: &str| split_arg_string(s);
        assert_eq!(split("example 'my file"), vec!["example", "my file"]);
        assert_eq!(split("example my\\"), vec!["example", "my"]);
        assert_eq!(split("a  b\tc\n"), vec!["a", "b", "c"]);
        assert_eq!(split("a '' b"), vec!["a", "", "b"]);
        assert_eq!(split("a\"b c\"d e"), vec!["ab cd", "e"]);
        assert_eq!(split(r#""a\"b\x" 'c\d'"#), vec![r#"a"b\x"#, r"c\d"]);
        assert_eq!(split(r"a\ b"), vec!["a b"]);
        assert_eq!(split(""), Vec::<String>::new());
        assert_eq!(split("a \""), vec!["a", ""]);
    }

    #[test]
    fn python_index_and_slice() {
        let items: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(py_slice(&items, 1, -1), vec!["b"]);
        assert_eq!(py_slice(&items, 1, 10), vec!["b", "c"]);
        assert_eq!(py_slice(&items, 1, 0), Vec::<String>::new());
        assert_eq!(py_index(&items, -1).map(String::as_str), Some("c"));
        assert_eq!(py_index(&items, 3), None);
        assert_eq!(py_index(&items, -4), None);
    }

    #[test]
    fn func_name_keeps_word_characters() {
        assert_eq!(func_name("codewiki"), "_codewiki_completion");
        assert_eq!(func_name("my-tool.py"), "_my_toolpy_completion");
        assert_eq!(func_name("é-x"), "__x_completion");
    }

    #[test]
    fn missing_or_bad_comp_cword_is_an_error() {
        let got = complete_case("bash_complete", &[("COMP_WORDS", "codewiki ")]);
        assert_eq!(got["exit_code"], json!(1));
        assert_eq!(got["stderr"], json!("KeyError: 'COMP_CWORD'\n"));
        let got = complete_case(
            "bash_complete",
            &[("COMP_WORDS", "codewiki "), ("COMP_CWORD", "x")],
        );
        assert_eq!(
            got["stderr"],
            json!("ValueError: invalid literal for int() with base 10: 'x'\n")
        );
    }

    #[test]
    fn option_value_after_equals_is_completed() {
        let got = complete_case(
            "bash_complete",
            &[
                ("COMP_WORDS", "codewiki generate --doc-type=a"),
                ("COMP_CWORD", "2"),
            ],
        );
        assert_eq!(got["stdout"], json!("plain,api\nplain,architecture\n"));
    }

    #[test]
    fn option_help_leaves_out_the_extras() {
        // `--input` and `--output` are required: their help record ends with `  [required]`
        let got = complete_case(
            "fish_complete",
            &[
                ("COMP_WORDS", "codewiki config pricing set --"),
                ("COMP_CWORD", "--"),
            ],
        );
        assert_eq!(
            got["stdout"],
            json!(
                "plain,--input\tUSD per million input tokens.\nplain,--output\tUSD per million output tokens.\n\
                 plain,--cache-read\tDefaults to the input rate.\nplain,--cache-write\tDefaults to the input rate.\n\
                 plain,--provider\tDefaults to the active API provider.\nplain,--help\tShow this message and exit.\n"
            )
        );
    }
}
