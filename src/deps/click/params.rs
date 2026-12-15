//! click's options, arguments and the values a callback gets (`core.py`: Parameter, Option, Argument;
//! `decorators.py`: version_option, the help option of `Command.get_help_option`).

use super::exceptions::ClickError;
use super::formatting::{cleandoc, join_options};
use super::parser::{OptionParser, Raw};
use super::types::{ParamType, Value};
use crate::py;

/// `@click.option(*decls, type=.., default=.., required=.., is_flag=.., show_default=.., help=..)`.
#[derive(Debug, Clone)]
pub struct Opt {
    name: String,
    opts: Vec<String>,
    secondary_opts: Vec<String>,
    ty: ParamType,
    /// `None`: `default=None` (or no default for a value option).
    default: Option<Value>,
    required: bool,
    is_flag: bool,
    show_default: bool,
    help: Option<String>,
    eager: bool,
    expose_value: bool,
    action: Option<EagerAction>,
}

impl Opt {
    /// `Option._parse_decls` and the flag rules of `Option.__init__`.
    pub fn new(decls: &[&str]) -> Opt {
        let mut opts: Vec<String> = Vec::new();
        let mut secondary_opts: Vec<String> = Vec::new();
        let mut name: Option<String> = None;
        let mut possible_names: Vec<(String, String)> = Vec::new();

        for decl in decls {
            if py::text::is_identifier(decl) {
                name = Some(decl.to_string());
                continue;
            }
            let split_char = if decl.starts_with('/') { ';' } else { '/' };
            match decl.split_once(split_char) {
                Some((first, second)) => {
                    let first = py::text::rstrip(first);
                    if !first.is_empty() {
                        possible_names.push(split_opt(first));
                        opts.push(first.to_string());
                    }
                    let second = py::text::lstrip(second);
                    if !second.is_empty() {
                        secondary_opts.push(second.to_string());
                    }
                }
                None => {
                    possible_names.push(split_opt(decl));
                    opts.push(decl.to_string());
                }
            }
        }

        if name.is_none() && !possible_names.is_empty() {
            // group long options first (a stable sort, as Python's)
            possible_names.sort_by_key(|(prefix, _)| std::cmp::Reverse(py::text::char_len(prefix)));
            let guess = possible_names[0].1.replace('-', "_").to_lowercase();
            if py::text::is_identifier(&guess) {
                name = Some(guess);
            }
        }

        let is_flag = !secondary_opts.is_empty();
        Opt {
            name: name.unwrap_or_default(),
            opts,
            secondary_opts,
            ty: if is_flag {
                ParamType::Bool
            } else {
                ParamType::String
            },
            default: None,
            required: false,
            is_flag,
            show_default: false,
            help: None,
            eager: false,
            expose_value: true,
            action: None,
        }
    }

    /// `type=`.
    pub fn ty(mut self, ty: ParamType) -> Opt {
        self.ty = ty;
        self
    }

    /// `default=` (not called for default=None).
    pub fn default(mut self, value: impl Into<Value>) -> Opt {
        let value = value.into();
        self.default = if value.is_none() { None } else { Some(value) };
        self
    }

    /// `required=True`.
    pub fn required(mut self) -> Opt {
        self.required = true;
        if self.is_flag
            && self.secondary_opts.is_empty()
            && self.default == Some(Value::Bool(false))
        {
            // `is_flag and default_is_missing and not self.required`: a required flag gets no default
            self.default = None;
        }
        self
    }

    /// `is_flag=True`: the type is BOOL; with no default and not required, the default is False.
    pub fn flag(mut self) -> Opt {
        self.is_flag = true;
        self.ty = ParamType::Bool;
        if self.default.is_none() && !self.required && self.secondary_opts.is_empty() {
            self.default = Some(Value::Bool(false));
        }
        self
    }

    /// `show_default=True`.
    pub fn show_default(mut self) -> Opt {
        self.show_default = true;
        self
    }

    /// `help=` (the joined text); click cleans it with `inspect.cleandoc`.
    pub fn help(mut self, text: &str) -> Opt {
        self.help = if text.is_empty() {
            None
        } else {
            Some(cleandoc(text))
        };
        self
    }

    /// The destination, when not given in `decls`.
    pub fn dest(mut self, name: &str) -> Opt {
        self.name = name.to_string();
        self
    }

    /// `Command.get_help_option`: `--help`, a flag, eager, not exposed.
    pub(crate) fn help_option() -> Opt {
        let mut opt = Opt::new(&["--help"])
            .flag()
            .help("Show this message and exit.");
        opt.eager = true;
        opt.expose_value = false;
        opt.action = Some(EagerAction::Help);
        opt
    }

    /// `decorators.version_option`: `--version`, a flag, eager, not exposed.
    pub(crate) fn version_option(version: &str, prog_name: &str) -> Opt {
        let mut opt = Opt::new(&["--version"])
            .flag()
            .help("Show the version and exit.");
        opt.eager = true;
        opt.expose_value = false;
        opt.action = Some(EagerAction::Version {
            version: version.to_string(),
            prog_name: prog_name.to_string(),
        });
        opt
    }

    /// `is_bool_flag`: every flag here has the BOOL type.
    fn is_bool_flag(&self) -> bool {
        self.is_flag && self.ty == ParamType::Bool
    }

    /// `flag_value`: `not default` for a flag of one name (True unless the default is truthy).
    fn flag_value(&self) -> bool {
        !self.default.as_ref().is_some_and(truthy)
    }

    /// `Option.get_help_record` with `get_help_extra`.
    fn help_record(&self) -> (String, String) {
        let mut any_prefix_is_slash = false;
        let mut write_opts = |opts: &[String]| -> String {
            let (mut rv, any_slashes) = join_options(opts);
            if any_slashes {
                any_prefix_is_slash = true;
            }
            if !self.is_flag {
                rv.push(' ');
                rv.push_str(&self.ty.metavar());
            }
            rv
        };
        let mut rv = vec![write_opts(&self.opts)];
        if !self.secondary_opts.is_empty() {
            rv.push(write_opts(&self.secondary_opts));
        }

        let help = self.help.clone().unwrap_or_default();
        let mut extra_items: Vec<String> = Vec::new();
        if let Some(default) = self.default_string() {
            extra_items.push(format!("default: {default}"));
        }
        if let Some(range) = self.ty.range_help() {
            extra_items.push(range);
        }
        if self.required {
            extra_items.push("required".to_string());
        }
        let help = if extra_items.is_empty() {
            help
        } else {
            let extra = extra_items.join("; ");
            if help.is_empty() {
                format!("[{extra}]")
            } else {
                format!("{help}  [{extra}]")
            }
        };
        let sep = if any_prefix_is_slash { "; " } else { " / " };
        (rv.join(sep), help)
    }

    /// The `default` extra of `get_help_extra`: only with `show_default` and a default that is not None;
    /// `None` when the text would be empty.
    fn default_string(&self) -> Option<String> {
        if !self.show_default {
            return None;
        }
        let default = self.default.as_ref()?;
        let text = if self.is_bool_flag() && !self.secondary_opts.is_empty() {
            let names = if truthy(default) {
                &self.opts
            } else {
                &self.secondary_opts
            };
            names.first().map(|n| split_opt(n).1).unwrap_or_default()
        } else if self.is_bool_flag() && !truthy(default) {
            String::new()
        } else if matches!(default, Value::Str(s) if s.is_empty()) {
            "\"\"".to_string()
        } else {
            python_str(default)
        };
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }
}

/// `@click.argument(name, type=.., default=..)`: required with no default, optional with one.
#[derive(Debug, Clone)]
pub struct Arg {
    /// The declaration as written (`param.opts` of an argument is `[decl]`).
    decl: String,
    name: String,
    ty: ParamType,
    default: Option<Value>,
}

impl Arg {
    /// `Argument._parse_decls`: the destination is the name with `-` as `_`, in lower case.
    pub fn new(name: &str) -> Arg {
        Arg {
            decl: name.to_string(),
            name: name.replace('-', "_").to_lowercase(),
            ty: ParamType::String,
            default: None,
        }
    }

    pub fn ty(mut self, ty: ParamType) -> Arg {
        self.ty = ty;
        self
    }

    pub fn default(mut self, value: impl Into<Value>) -> Arg {
        let value = value.into();
        self.default = if value.is_none() { None } else { Some(value) };
        self
    }

    /// `required` of `Argument.__init__`: true when there is no default.
    fn required(&self) -> bool {
        self.default.is_none()
    }

    /// `Argument.make_metavar`.
    fn make_metavar(&self) -> String {
        let required = self.required();
        let var = self
            .ty
            .argument_metavar(required)
            .unwrap_or_else(|| self.name.to_uppercase());
        if required {
            var
        } else {
            format!("[{var}]")
        }
    }
}

/// One parameter of a command, as `Command::param` takes it.
#[derive(Debug, Clone)]
pub enum Param {
    Opt(Opt),
    Arg(Arg),
}

impl From<Opt> for Param {
    fn from(v: Opt) -> Self {
        Param::Opt(v)
    }
}
impl From<Arg> for Param {
    fn from(v: Arg) -> Self {
        Param::Arg(v)
    }
}

/// The callback of an eager option, which `commands.rs` carries out.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EagerAction {
    Help,
    Version { version: String, prog_name: String },
}

impl Param {
    /// The destination.
    pub fn name(&self) -> &str {
        match self {
            Param::Opt(o) => &o.name,
            Param::Arg(a) => &a.name,
        }
    }

    pub(crate) fn is_eager(&self) -> bool {
        match self {
            Param::Opt(o) => o.eager,
            Param::Arg(_) => false,
        }
    }

    pub(crate) fn eager_action(&self) -> Option<&EagerAction> {
        match self {
            Param::Opt(o) => o.action.as_ref(),
            Param::Arg(_) => None,
        }
    }

    /// False for --help and --version.
    pub(crate) fn expose_value(&self) -> bool {
        match self {
            Param::Opt(o) => o.expose_value,
            Param::Arg(_) => true,
        }
    }

    /// The option names; an argument: empty.
    pub fn opts(&self) -> &[String] {
        match self {
            Param::Opt(o) => &o.opts,
            Param::Arg(_) => &[],
        }
    }

    pub fn secondary_opts(&self) -> &[String] {
        match self {
            Param::Opt(o) => &o.secondary_opts,
            Param::Arg(_) => &[],
        }
    }

    /// click's `param.opts`: the option names, or `[decl]` for an argument (`opts` above leaves an
    /// argument out, as the parser and shell completion want).
    pub fn declared_opts(&self) -> Vec<String> {
        match self {
            Param::Opt(o) => o.opts.clone(),
            Param::Arg(a) => vec![a.decl.clone()],
        }
    }

    /// `nargs`: every parameter here takes one value.
    pub fn nargs(&self) -> usize {
        1
    }

    pub fn is_flag(&self) -> bool {
        match self {
            Param::Opt(o) => o.is_flag,
            Param::Arg(_) => false,
        }
    }

    pub fn param_type(&self) -> &ParamType {
        match self {
            Param::Opt(o) => &o.ty,
            Param::Arg(a) => &a.ty,
        }
    }

    /// `required`.
    pub fn is_required(&self) -> bool {
        match self {
            Param::Opt(o) => o.required,
            Param::Arg(a) => a.required(),
        }
    }

    /// `Option.add_to_parser` / `Argument.add_to_parser`.
    pub(crate) fn add_to_parser(&self, parser: &mut OptionParser) {
        match self {
            Param::Opt(o) => {
                if o.is_flag {
                    if o.is_bool_flag() && !o.secondary_opts.is_empty() {
                        parser.add_option(&o.name, &o.opts, false, Some(true));
                        parser.add_option(&o.name, &o.secondary_opts, false, Some(false));
                    } else {
                        parser.add_option(&o.name, &o.opts, false, Some(o.flag_value()));
                    }
                } else {
                    parser.add_option(&o.name, &o.opts, true, None);
                }
            }
            Param::Arg(a) => parser.add_argument(&a.name),
        }
    }

    /// consume_value + process_value: the value given, else the default; converted by the type;
    /// `MissingParameter` when required and missing. A `BadParameter` or `MissingParameter` leaves with
    /// its `param_hint` set to `get_error_hint()`.
    pub(crate) fn process(&self, raw: Option<&Raw>) -> Result<Value, ClickError> {
        self.process_inner(raw).map_err(|e| self.add_hint(e))
    }

    fn process_inner(&self, raw: Option<&Raw>) -> Result<Value, ClickError> {
        let ty = self.param_type();
        let value = match raw {
            Some(Raw::Text(text)) => ty.convert(text)?,
            Some(Raw::Flag(b)) => Value::Bool(*b),
            None => match self.default() {
                Some(default) => ty.convert_default(default)?,
                None => Value::None,
            },
        };
        if self.is_required() && value.is_none() {
            let param_type = match self {
                Param::Opt(_) => "option",
                Param::Arg(_) => "argument",
            };
            return Err(ClickError::MissingParameter {
                message: ty.missing_message(),
                param_hint: None,
                param_type: param_type.to_string(),
            });
        }
        Ok(value)
    }

    /// `augment_usage_errors(ctx, param=self)`: a parameter's error without a hint gets this one's.
    fn add_hint(&self, error: ClickError) -> ClickError {
        match error {
            ClickError::BadParameter {
                message,
                param_hint: None,
            } => ClickError::BadParameter {
                message,
                param_hint: Some(self.get_error_hint()),
            },
            ClickError::MissingParameter {
                message,
                param_hint: None,
                param_type,
            } => ClickError::MissingParameter {
                message,
                param_hint: Some(self.get_error_hint()),
                param_type,
            },
            other => other,
        }
    }

    /// `default`: None for `default=None` (or no default).
    pub fn default(&self) -> Option<&Value> {
        match self {
            Param::Opt(o) => o.default.as_ref(),
            Param::Arg(a) => a.default.as_ref(),
        }
    }

    /// `Option.get_help_record`; None for an argument.
    pub(crate) fn get_help_record(&self) -> Option<(String, String)> {
        match self {
            Param::Opt(o) => Some(o.help_record()),
            Param::Arg(_) => None,
        }
    }

    /// An argument: its metavar (`MODEL`, `[DOCS_DIR]`); an option: nothing.
    pub(crate) fn get_usage_pieces(&self) -> Vec<String> {
        match self {
            Param::Opt(_) => Vec::new(),
            Param::Arg(a) => vec![a.make_metavar()],
        }
    }

    /// `'--doc-type' / '-t'`, `'MODEL'`, `'[DOCS_DIR]'`.
    pub(crate) fn get_error_hint(&self) -> String {
        match self {
            Param::Opt(o) if !o.opts.is_empty() => o
                .opts
                .iter()
                .map(|x| format!("'{x}'"))
                .collect::<Vec<_>>()
                .join(" / "),
            Param::Opt(o) => format!("'{}'", o.name),
            Param::Arg(a) => format!("'{}'", a.make_metavar()),
        }
    }
}

/// `parser._split_opt`: the prefix (the first character, doubled when the second is the same) and the rest.
fn split_opt(opt: &str) -> (String, String) {
    let mut chars = opt.chars();
    let first = match chars.next() {
        Some(c) => c,
        None => return (String::new(), String::new()),
    };
    if first.is_alphanumeric() {
        return (String::new(), opt.to_string());
    }
    let rest: String = chars.collect();
    if rest.starts_with(first) {
        (
            format!("{first}{first}"),
            rest[first.len_utf8()..].to_string(),
        )
    } else {
        (first.to_string(), rest)
    }
}

/// Python's truth test of a default.
fn truthy(value: &Value) -> bool {
    match value {
        Value::None => false,
        Value::Bool(b) => *b,
        Value::Int(n) => *n != 0,
        Value::Float(x) => *x != 0.0,
        Value::Str(s) => !s.is_empty(),
        Value::Path(_) => true,
    }
}

/// `str(value)` of a default.
fn python_str(value: &Value) -> String {
    match value {
        Value::None => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Int(n) => n.to_string(),
        Value::Float(x) => py::fmt::float_repr(*x),
        Value::Str(s) => s.clone(),
        Value::Path(p) => py::path::to_text(p),
    }
}

/// The values a callback gets, by Python parameter name (`**kwargs`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Params {
    values: Vec<(String, Value)>,
}

impl Params {
    /// The value of `name`. Panics on a name the command does not declare (a bug of the program).
    pub fn get(&self, name: &str) -> &Value {
        match self.values.iter().find(|(k, _)| k == name) {
            Some((_, v)) => v,
            None => panic!("the command has no parameter named {name:?}"),
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.values.iter().any(|(k, _)| k == name)
    }

    /// String, Choice, Path (not as_path).
    pub fn str(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Value::None => None,
            Value::Str(s) => Some(s),
            other => wrong_kind(name, "a text", other),
        }
    }

    /// Int, IntRange.
    pub fn int(&self, name: &str) -> Option<i64> {
        match self.get(name) {
            Value::None => None,
            Value::Int(n) => Some(*n),
            other => wrong_kind(name, "an integer", other),
        }
    }

    /// Float.
    pub fn float(&self, name: &str) -> Option<f64> {
        match self.get(name) {
            Value::None => None,
            Value::Float(x) => Some(*x),
            Value::Int(n) => Some(*n as f64),
            other => wrong_kind(name, "a float", other),
        }
    }

    /// An on/off pair (default None: `None`).
    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.get(name) {
            Value::None => None,
            Value::Bool(b) => Some(*b),
            other => wrong_kind(name, "a boolean", other),
        }
    }

    /// is_flag=True: never None.
    pub fn flag(&self, name: &str) -> bool {
        match self.get(name) {
            Value::Bool(b) => *b,
            other => wrong_kind(name, "a flag", other),
        }
    }

    /// Path with as_path.
    pub fn path(&self, name: &str) -> Option<&std::path::Path> {
        match self.get(name) {
            Value::None => None,
            Value::Path(p) => Some(p),
            other => wrong_kind(name, "a path", other),
        }
    }

    /// Every name and value, in the order click filled them.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> + '_ {
        self.values.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// `ctx.params[name] = value`: a name already there keeps its place.
    pub(crate) fn insert(&mut self, name: &str, value: Value) {
        match self.values.iter_mut().find(|(k, _)| k == name) {
            Some(slot) => slot.1 = value,
            None => self.values.push((name.to_string(), value)),
        }
    }
}

/// A typed getter used on a value of another kind: a bug of the program that built the command.
fn wrong_kind(name: &str, wanted: &str, got: &Value) -> ! {
    panic!("parameter {name:?} is not {wanted}: {got:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The options of `generate` in cli_mirror.py, in decorator order.
    fn generate_options() -> Vec<Param> {
        vec![
            Opt::new(&["--output", "-o"])
                .ty(ParamType::path())
                .default("docs")
                .help("Output directory for generated documentation (default: ./docs)")
                .into(),
            Opt::new(&["--create-branch"]).flag().help("Create a new git branch for documentation changes").into(),
            Opt::new(&["--techdocs-dir"])
                .ty(ParamType::Path { file_okay: false, dir_okay: true, as_path: false })
                .default("techdocs")
                .show_default()
                .help("Where --techdocs writes the TechDocs project (outside the --output directory)")
                .into(),
            Opt::new(&["--include", "-i"])
                .ty(ParamType::String)
                .help("Comma-separated file patterns to include (e.g., '*.cs,*.py'). Overrides defaults.")
                .into(),
            Opt::new(&["--doc-type", "-t"])
                .ty(ParamType::choice(&["api", "architecture", "user-guide", "developer"], false))
                .help("Type of documentation to generate")
                .into(),
            Opt::new(&["--use-gitignore/--no-gitignore"])
                .help("Apply Git ignore rules during analysis (default: enabled)")
                .into(),
            Opt::new(&["--verbose", "-v"]).flag().help("Show detailed progress and debug information").into(),
            Opt::new(&["--max-tokens"])
                .ty(ParamType::Int)
                .help("Maximum tokens for LLM response (overrides config)")
                .into(),
            Opt::new(&["--min-token-per-module"])
                .ty(ParamType::int_range_min(1))
                .help("Minimum code tokens per standalone module (default: 1000)")
                .into(),
            Opt::new(&["--agent-retries"])
                .ty(ParamType::int_range_min(0))
                .help("Retries for a failing agent tool call (overrides config)")
                .into(),
            Opt::new(&["--artifacts/--no-artifacts"])
                .default(true)
                .help("Document build, CI, container, packaging, manifest, config, schema and script files as part of the dependency graph (default: enabled)")
                .into(),
            Opt::new(&["--artifact-token-budget"])
                .ty(ParamType::Int)
                .default(200_000)
                .show_default()
                .help("Total token budget for artifact file contents added to the graph")
                .into(),
            Opt::new(&["--update-rung"])
                .ty(ParamType::choice(&["0", "1", "2", "3", "3b"], true))
                .default("3")
                .show_default()
                .help("Incremental updater variant used with --update. 0 = legacy file-level invalidation; 1-3 = component-level updater ablation rungs; 3b = rung 3 with 2 hops.")
                .into(),
            Opt::new(&["--tau-ren"]).ty(ParamType::Float).help("Rename similarity threshold (default 0.95).").into(),
            Opt::new(&["--no-ownership-closure"]).flag().default(false).help("Do not give changed components.").into(),
            Opt::help_option().into(),
        ]
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn declarations_give_names_and_destinations() {
        // (decls, name, opts, secondary_opts, is_flag, type) as cli_mirror.py's tree records them
        let cases: Vec<(Param, &str, Vec<String>, Vec<String>, bool, ParamType)> = vec![
            (
                Opt::new(&["--output", "-o"]).ty(ParamType::path()).into(),
                "output",
                names(&["--output", "-o"]),
                vec![],
                false,
                ParamType::path(),
            ),
            (
                Opt::new(&["--input", "input_rate"])
                    .required()
                    .ty(ParamType::Float)
                    .into(),
                "input_rate",
                names(&["--input"]),
                vec![],
                false,
                ParamType::Float,
            ),
            (
                Opt::new(&["--json", "output_json"]).flag().into(),
                "output_json",
                names(&["--json"]),
                vec![],
                true,
                ParamType::Bool,
            ),
            (
                Opt::new(&["--verbose", "-v"]).flag().into(),
                "verbose",
                names(&["--verbose", "-v"]),
                vec![],
                true,
                ParamType::Bool,
            ),
            (
                Opt::new(&["-v", "--verbose"]).flag().into(),
                "verbose",
                names(&["-v", "--verbose"]),
                vec![],
                true,
                ParamType::Bool,
            ),
            (
                Opt::new(&["--max-tokens"]).ty(ParamType::Int).into(),
                "max_tokens",
                names(&["--max-tokens"]),
                vec![],
                false,
                ParamType::Int,
            ),
            (
                Opt::new(&["--cache-read"]).ty(ParamType::Float).into(),
                "cache_read",
                names(&["--cache-read"]),
                vec![],
                false,
                ParamType::Float,
            ),
            (
                Opt::new(&["--provider"]).into(),
                "provider",
                names(&["--provider"]),
                vec![],
                false,
                ParamType::String,
            ),
            (
                Opt::new(&["--use-gitignore/--no-gitignore"]).into(),
                "use_gitignore",
                names(&["--use-gitignore"]),
                names(&["--no-gitignore"]),
                true,
                ParamType::Bool,
            ),
            (
                Opt::new(&["--prompt-caching/--no-prompt-caching"]).into(),
                "prompt_caching",
                names(&["--prompt-caching"]),
                names(&["--no-prompt-caching"]),
                true,
                ParamType::Bool,
            ),
            (
                Opt::new(&["--artifacts/--no-artifacts"])
                    .default(true)
                    .into(),
                "artifacts",
                names(&["--artifacts"]),
                names(&["--no-artifacts"]),
                true,
                ParamType::Bool,
            ),
            (
                Opt::new(&["--X-Mode"]).into(),
                "x_mode",
                names(&["--X-Mode"]),
                vec![],
                false,
                ParamType::String,
            ),
            (
                Opt::new(&["--anything"]).dest("other").into(),
                "other",
                names(&["--anything"]),
                vec![],
                false,
                ParamType::String,
            ),
            (
                Opt::version_option("2.0.0", "CodeWiki CLI").into(),
                "version",
                names(&["--version"]),
                vec![],
                true,
                ParamType::Bool,
            ),
            (
                Opt::help_option().into(),
                "help",
                names(&["--help"]),
                vec![],
                true,
                ParamType::Bool,
            ),
            (
                Arg::new("model").into(),
                "model",
                vec![],
                vec![],
                false,
                ParamType::String,
            ),
            (
                Arg::new("docs_dir")
                    .ty(ParamType::Path {
                        file_okay: false,
                        dir_okay: true,
                        as_path: true,
                    })
                    .default("docs")
                    .into(),
                "docs_dir",
                vec![],
                vec![],
                false,
                ParamType::Path {
                    file_okay: false,
                    dir_okay: true,
                    as_path: true,
                },
            ),
        ];
        for (param, name, opts, secondary, is_flag, ty) in &cases {
            assert_eq!(param.name(), *name);
            assert_eq!(param.opts(), opts.as_slice(), "{name}");
            assert_eq!(param.secondary_opts(), secondary.as_slice(), "{name}");
            assert_eq!(param.is_flag(), *is_flag, "{name}");
            assert_eq!(param.param_type(), ty, "{name}");
        }

        // defaults, as the tree records them: a flag False, a pair None (or its default), a value None
        let value_of = |p: &Param| p.process(None).ok();
        assert_eq!(value_of(&cases[2].0), Some(Value::Bool(false)));
        assert_eq!(value_of(&cases[8].0), Some(Value::None));
        assert_eq!(value_of(&cases[10].0), Some(Value::Bool(true)));
        assert_eq!(value_of(&cases[5].0), Some(Value::None));
        assert_eq!(
            value_of(&cases[16].0),
            Some(Value::Path(std::path::PathBuf::from("docs")))
        );
        assert_eq!(
            Param::from(Opt::new(&["--k"]).ty(ParamType::Int).default(200_000))
                .process(None)
                .ok(),
            Some(Value::Int(200_000))
        );

        // the eager options
        let help: Param = Opt::help_option().into();
        assert!(help.is_eager() && !help.expose_value());
        assert_eq!(help.eager_action(), Some(&EagerAction::Help));
        let version: Param = Opt::version_option("2.0.0", "CodeWiki CLI").into();
        assert!(version.is_eager() && !version.expose_value());
        assert_eq!(
            version.eager_action(),
            Some(&EagerAction::Version {
                version: "2.0.0".to_string(),
                prog_name: "CodeWiki CLI".to_string()
            })
        );
        assert!(
            !cases[0].0.is_eager()
                && cases[0].0.expose_value()
                && cases[0].0.eager_action().is_none()
        );

        // values from the line: text through the type, a flag as given, an empty text stays empty
        let doc_type: Param = Opt::new(&["--doc-type", "-t"])
            .ty(ParamType::choice(
                &["api", "architecture", "user-guide", "developer"],
                false,
            ))
            .into();
        assert_eq!(
            doc_type.process(Some(&Raw::Text("API".to_string()))).ok(),
            Some(Value::from("api"))
        );
        assert_eq!(
            cases[8].0.process(Some(&Raw::Flag(false))).ok(),
            Some(Value::Bool(false))
        );
        assert_eq!(
            cases[7].0.process(Some(&Raw::Text(String::new()))).ok(),
            Some(Value::from(""))
        );

        // errors leave with the parameter's hint (p06, p13)
        match doc_type.process(Some(&Raw::Text("apis".to_string()))) {
            Err(e) => assert_eq!(
                e.format_message(),
                "Invalid value for '--doc-type' / '-t': 'apis' is not one of 'api', 'architecture', 'user-guide', 'developer'."
            ),
            Ok(v) => panic!("accepted: {v:?}"),
        }
        let missing = |p: &Param| match p.process(None) {
            Err(e) => e.format_message(),
            Ok(v) => panic!("not missing: {v:?}"),
        };
        assert_eq!(missing(&cases[1].0), "Missing option '--input'.");
        assert_eq!(missing(&cases[15].0), "Missing argument 'MODEL'.");
        let required_choice: Param = Opt::new(&["--kind"])
            .ty(ParamType::choice(&["a", "b"], true))
            .required()
            .into();
        assert_eq!(
            missing(&required_choice),
            "Missing option '--kind'. Choose from:\n\ta,\n\tb"
        );

        // hints and usage pieces
        assert_eq!(doc_type.get_error_hint(), "'--doc-type' / '-t'");
        assert_eq!(cases[8].0.get_error_hint(), "'--use-gitignore'");
        assert_eq!(cases[15].0.get_error_hint(), "'MODEL'");
        assert_eq!(cases[16].0.get_error_hint(), "'[DOCS_DIR]'");
        assert_eq!(cases[15].0.get_usage_pieces(), names(&["MODEL"]));
        assert_eq!(cases[16].0.get_usage_pieces(), names(&["[DOCS_DIR]"]));
        assert!(cases[0].0.get_usage_pieces().is_empty());
        assert!(cases[15].0.get_help_record().is_none());

        // Params: order of filling, typed reads
        let mut params = Params::default();
        params.insert("model", Value::from("m"));
        params.insert("rate", Value::Float(1.5));
        params.insert("count", Value::Int(3));
        params.insert("quick", Value::Bool(true));
        params.insert("pair", Value::None);
        params.insert("dir", Value::Path(std::path::PathBuf::from("docs")));
        params.insert("model", Value::from("n"));
        assert_eq!(
            params.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            ["model", "rate", "count", "quick", "pair", "dir"]
        );
        assert_eq!(params.str("model"), Some("n"));
        assert_eq!(params.float("rate"), Some(1.5));
        assert_eq!(params.int("count"), Some(3));
        assert!(params.flag("quick"));
        assert_eq!(params.bool("pair"), None);
        assert_eq!(params.path("dir"), Some(std::path::Path::new("docs")));
        assert!(params.contains("dir") && !params.contains("nope"));
        assert!(std::panic::catch_unwind(|| params.get("nope").clone()).is_err());
    }

    #[test]
    fn help_records_match_recorded() {
        // p04 (`codewiki generate --help`): the rows of the Options table before wrapping
        let want: Vec<(&str, &str)> = vec![
            ("-o, --output PATH", "Output directory for generated documentation (default: ./docs)"),
            ("--create-branch", "Create a new git branch for documentation changes"),
            (
                "--techdocs-dir DIRECTORY",
                "Where --techdocs writes the TechDocs project (outside the --output directory)  [default: techdocs]",
            ),
            ("-i, --include TEXT", "Comma-separated file patterns to include (e.g., '*.cs,*.py'). Overrides defaults."),
            ("-t, --doc-type [api|architecture|user-guide|developer]", "Type of documentation to generate"),
            ("--use-gitignore / --no-gitignore", "Apply Git ignore rules during analysis (default: enabled)"),
            ("-v, --verbose", "Show detailed progress and debug information"),
            ("--max-tokens INTEGER", "Maximum tokens for LLM response (overrides config)"),
            ("--min-token-per-module INTEGER RANGE", "Minimum code tokens per standalone module (default: 1000)  [x>=1]"),
            ("--agent-retries INTEGER RANGE", "Retries for a failing agent tool call (overrides config)  [x>=0]"),
            (
                "--artifacts / --no-artifacts",
                "Document build, CI, container, packaging, manifest, config, schema and script files as part of the dependency graph (default: enabled)",
            ),
            (
                "--artifact-token-budget INTEGER",
                "Total token budget for artifact file contents added to the graph  [default: 200000]",
            ),
            (
                "--update-rung [0|1|2|3|3b]",
                "Incremental updater variant used with --update. 0 = legacy file-level invalidation; 1-3 = component-level updater ablation rungs; 3b = rung 3 with 2 hops.  [default: 3]",
            ),
            ("--tau-ren FLOAT", "Rename similarity threshold (default 0.95)."),
            ("--no-ownership-closure", "Do not give changed components."),
            ("--help", "Show this message and exit."),
        ];
        let got: Vec<(String, String)> = generate_options()
            .iter()
            .map(|p| p.get_help_record().expect("an option has a record"))
            .collect();
        let want: Vec<(String, String)> = want
            .into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        assert_eq!(got, want);

        // p03 / p04: `--version` of the group, `--json` with no help, a required option
        let version: Param = Opt::version_option("2.0.0", "CodeWiki CLI").into();
        assert_eq!(
            version.get_help_record(),
            Some((
                "--version".to_string(),
                "Show the version and exit.".to_string()
            ))
        );
        let json: Param = Opt::new(&["--json", "output_json"]).flag().into();
        assert_eq!(
            json.get_help_record(),
            Some(("--json".to_string(), String::new()))
        );
        let input: Param = Opt::new(&["--input", "input_rate"])
            .required()
            .ty(ParamType::Float)
            .help("USD per million input tokens.")
            .into();
        assert_eq!(
            input.get_help_record(),
            Some((
                "--input FLOAT".to_string(),
                "USD per million input tokens.  [required]".to_string()
            ))
        );
        let prompt: Param = Opt::new(&["--prompt-caching/--no-prompt-caching"])
            .help("Add prompt-cache breakpoints to agentic LLM calls; auto-falls back to normal calls if the provider rejects them (default: enabled)")
            .into();
        assert_eq!(
            prompt.get_help_record().map(|r| r.0),
            Some("--prompt-caching / --no-prompt-caching".to_string())
        );

        // show_default of the other kinds of default (get_help_extra)
        let pair_on: Param = Opt::new(&["--artifacts/--no-artifacts"])
            .default(true)
            .show_default()
            .into();
        assert_eq!(
            pair_on.get_help_record().map(|r| r.1),
            Some("[default: artifacts]".to_string())
        );
        let pair_off: Param = Opt::new(&["--artifacts/--no-artifacts"])
            .default(false)
            .show_default()
            .into();
        assert_eq!(
            pair_off.get_help_record().map(|r| r.1),
            Some("[default: no-artifacts]".to_string())
        );
        let flag_off: Param = Opt::new(&["--quick"])
            .flag()
            .show_default()
            .help("h")
            .into();
        assert_eq!(
            flag_off.get_help_record().map(|r| r.1),
            Some("h".to_string())
        );
        let empty: Param = Opt::new(&["--x"]).default("").show_default().into();
        assert_eq!(
            empty.get_help_record().map(|r| r.1),
            Some("[default: \"\"]".to_string())
        );
        let float: Param = Opt::new(&["--x"])
            .ty(ParamType::Float)
            .default(0.5)
            .show_default()
            .into();
        assert_eq!(
            float.get_help_record().map(|r| r.1),
            Some("[default: 0.5]".to_string())
        );
        let both: Param = Opt::new(&["--n"])
            .ty(ParamType::int_range_min(1))
            .default(3)
            .show_default()
            .required()
            .into();
        assert_eq!(
            both.get_help_record().map(|r| r.1),
            Some("[default: 3; x>=1; required]".to_string())
        );
    }
}
