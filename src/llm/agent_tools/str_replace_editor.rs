//! The file tool of the agents (source `codewiki/src/be/agent_tools/str_replace_editor.py`): view,
//! create, str_replace, insert and undo_edit on the repository and the docs folder.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::Value;

use crate::llm::agent_tools::deps::{CodeWikiDeps, SharedDeps};
use crate::llm::agent_tools::tool_args::ArgReader;
use crate::llm::backend::Dict;
use crate::py::exceptions::{AnyError, BuiltinError, OsError};
use crate::py::fs::{Encoding, Newline};
use crate::py::patch::Patch;
use crate::py::path::{from_text, pure, to_text};
use crate::py::text::Errors;

/// `_coerce_json_string`: a text that is JSON becomes its value; anything else is unchanged.
pub fn coerce_json_string(value: Value) -> Value {
    match &value {
        Value::String(text) => crate::py::json::loads(text).unwrap_or(value),
        _ => value,
    }
}
/// The `ViewRange` type: takes `view_range` from the arguments.
pub fn validate_view_range(args: &mut ArgReader) -> Option<Vec<i64>> {
    args.take_opt_int_list("view_range", true)
}
/// The `InsertLine` type: takes `insert_line` from the arguments.
pub fn validate_insert_line(args: &mut ArgReader) -> Option<i64> {
    args.take_opt_int("insert_line", true)
}

pub const TRUNCATED_MESSAGE: &str = "<response clipped><NOTE>To save on context only part of this file has been shown to you. You should retry this tool after you have searched inside the file with `grep -n` in order to find the line numbers of what you are looking for.</NOTE>";
pub const MAX_RESPONSE_LEN: usize = 16000;
pub const MAX_WINDOW_EXPANSION_VIEW: i64 = 0;
pub const MAX_WINDOW_EXPANSION_EDIT_CONFIRM: i64 = 0;
pub const USE_FILEMAP: bool = false;
pub const USE_LINTER: bool = false;
pub const SNIPPET_LINES: i64 = 4;
/// The source's text, with `{errors}` where the error list goes.
pub const LINT_WARNING_TEMPLATE: &str = "\n\n<NOTE>Your edits have been applied, but the linter has found syntax errors.</NOTE>\n\n<ERRORS>\n{errors}\n</ERRORS>\n\nPlease review the changes and make sure they are correct.\nIn addition to the above errors, please also check the following:\n\n1. The edited file is correctly indented\n2. The edited file does not contain duplicate lines\n3. The edit does not break existing functionality\n\n<IMPORTANT>In rare cases, the linter errors might not actually be errors or caused by your edit. Please use your own judgement.</IMPORTANT>\n\nEdit the file again if necessary.\n";

/// The content, cut after `truncate_after` code points with TRUNCATED_MESSAGE added when it is
/// longer (None or 0: never cut). The source's default is `Some(MAX_RESPONSE_LEN)`.
pub fn maybe_truncate(content: &str, truncate_after: Option<usize>) -> String {
    match truncate_after {
        Some(limit) if limit > 0 && crate::py::text::char_len(content) > limit => {
            let cut = crate::py::text::byte_offset(content, limit);
            format!("{}{}", &content[..cut], TRUNCATED_MESSAGE)
        }
        _ => content.to_string(),
    }
}

// ---- Python's view of a JSON value (the caw path hands the raw arguments on)

/// `type(v).__name__` of a value read from JSON.
fn py_type_name(value: &Value) -> &'static str {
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

/// `bool(v)`: None, False, 0, 0.0, "", [] and {} are false.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => match n.as_i64() {
            Some(i) => i != 0,
            None => n
                .as_u64()
                .map_or_else(|| n.as_f64().is_some_and(|f| f != 0.0), |u| u != 0),
        },
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The value as a Python `int` (a bool is one: `isinstance(True, int)`); None for anything else.
fn py_int(value: &Value) -> Option<i128> {
    match value {
        Value::Bool(b) => Some(i128::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        _ => None,
    }
}

/// `f"{v}"` of a value read from JSON (`str()`; a list shows its items by `repr()`).
fn py_str(value: &Value) -> String {
    crate::py::fmt::str_value(value)
}

/// `int(text)` with base 10: white space around, a sign, `_` between digits.
fn parse_py_int(text: &str) -> Result<i64, BuiltinError> {
    let invalid = || {
        BuiltinError::ValueError(format!(
            "invalid literal for int() with base 10: {}",
            crate::py::fmt::repr_str(text)
        ))
    };
    let body = crate::py::text::strip(text);
    let (negative, digits) = match body.chars().next() {
        Some('-') => (true, &body[1..]),
        Some('+') => (false, &body[1..]),
        _ => (false, body),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return Err(invalid());
    }
    let mut number: i64 = 0;
    for c in digits.chars().filter(|&c| c != '_') {
        let digit = c.to_digit(10).ok_or_else(invalid)?;
        number = number
            .checked_mul(10)
            .and_then(|n| n.checked_add(i64::from(digit)))
            .ok_or_else(invalid)?;
    }
    Ok(if negative { -number } else { number })
}

/// `cmd` run as `subprocess.run(cmd, shell=True, capture_output=True)`: (stdout, stderr) bytes.
fn run_shell(command: &str) -> Result<(Vec<u8>, Vec<u8>), AnyError> {
    let shell = from_text("/bin/sh");
    let mut child = std::process::Command::new(&shell);
    child.arg("-c").arg(from_text(command).into_os_string());
    crate::py::env::apply_to(&mut child);
    let output = child
        .output()
        .map_err(|e| OsError::from_io(&e, Some(&shell)))?;
    Ok((output.stdout, output.stderr))
}

// ---- flake8 (dead while USE_LINTER is false; kept as the source has it)

/// One flake8 error. `==` compares the four fields.
#[derive(Debug, Clone, PartialEq)]
pub struct Flake8Error {
    pub filename: String,
    pub line_number: i64,
    pub col_number: i64,
    pub problem: String,
}
impl Flake8Error {
    pub fn new(filename: &str, line_number: i64, col_number: i64, problem: &str) -> Flake8Error {
        Flake8Error {
            filename: filename.to_string(),
            line_number,
            col_number,
            problem: problem.to_string(),
        }
    }
    /// "<file>:<line>:<col>: <problem>".
    pub fn from_line(line: &str) -> Result<Flake8Error, BuiltinError> {
        let (prefix, problem) = match line.find(": ") {
            Some(i) => (&line[..i], &line[i + 2..]),
            None => (line, ""),
        };
        let fields: Vec<&str> = prefix.split(':').collect();
        let [filename, line_number, col_number] = fields.as_slice() else {
            return Err(BuiltinError::ValueError(format!(
                "Invalid flake8 error line: {line}"
            )));
        };
        Ok(Flake8Error::new(
            filename,
            parse_py_int(line_number)?,
            parse_py_int(col_number)?,
            problem,
        ))
    }
    /// `__repr__`.
    pub fn repr(&self) -> String {
        format!(
            "Flake8Error(filename={}, line_number={}, col_number={}, problem={})",
            self.filename, self.line_number, self.col_number, self.problem
        )
    }
}
/// `_update_previous_errors`: errors above the window stay, errors inside it are dropped, errors
/// below it move by the lines the edit added.
pub fn update_previous_errors(
    previous_errors: &[Flake8Error],
    replacement_window: (i64, i64),
    replacement_n_lines: i64,
) -> Vec<Flake8Error> {
    let (first, last) = replacement_window;
    let lines_added = replacement_n_lines - (last - first + 1);
    let mut updated = Vec::new();
    for error in previous_errors {
        if error.line_number < first {
            updated.push(error.clone());
            continue;
        }
        if first <= error.line_number && error.line_number <= last {
            continue;
        }
        updated.push(Flake8Error::new(
            &error.filename,
            error.line_number + lines_added,
            error.col_number,
            &error.problem,
        ));
    }
    updated
}
/// The keyword arguments of format_flake8_output; `Default` is the source's defaults.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Flake8FormatOptions {
    pub show_line_numbers: bool,
    pub previous_errors_string: String,
    pub replacement_window: Option<(i64, i64)>,
    pub replacement_n_lines: Option<i64>,
}

/// The errors of one flake8 output, one per line that is not blank.
fn parse_flake8_lines(text: &str) -> Result<Vec<Flake8Error>, BuiltinError> {
    text.split('\n')
        .map(crate::py::text::strip)
        .filter(|line| !line.is_empty())
        .map(Flake8Error::from_line)
        .collect()
}

/// "- <problem>" (or "- line L col C: <problem>") per error left after the previous errors are
/// taken out.
pub fn format_flake8_output(
    input_string: &str,
    options: &Flake8FormatOptions,
) -> Result<String, BuiltinError> {
    let mut errors = parse_flake8_lines(input_string)?;
    if !options.previous_errors_string.is_empty() {
        let window = options
            .replacement_window
            .ok_or_else(|| BuiltinError::AssertionError(String::new()))?;
        let n_lines = options
            .replacement_n_lines
            .ok_or_else(|| BuiltinError::AssertionError(String::new()))?;
        let previous = parse_flake8_lines(&options.previous_errors_string)?;
        let previous = update_previous_errors(&previous, window, n_lines);
        errors.retain(|error| !previous.contains(error));
        errors.retain(|error| error.line_number >= window.0);
    }
    let lines: Vec<String> = errors
        .iter()
        .map(|error| {
            if options.show_line_numbers {
                format!(
                    "- line {} col {}: {}",
                    error.line_number, error.col_number, error.problem
                )
            } else {
                format!("- {}", error.problem)
            }
        })
        .collect();
    Ok(lines.join("\n"))
}
/// "" for a file that is not `.py`; else the stdout of flake8 run through the shell (the path is
/// not quoted, as in the source), decoded as UTF-8 with replacement.
pub fn flake8(file_path: &str) -> Result<String, AnyError> {
    if crate::py::path::suffix(&from_text(file_path)) != ".py" {
        return Ok(String::new());
    }
    let command =
        format!("flake8 --isolated --select=F821,F822,F831,E111,E112,E113,E999,E902 {file_path}");
    let (stdout, _stderr) = run_shell(&command)?;
    Ok(crate::py::text::decode_utf8(&stdout, Errors::Replace)?)
}

// ---- WindowExpander (both expansion limits are 0: only its asserts are live)

static PY_BLOCK_STARTS: LazyLock<[crate::py::re::Pattern; 3]> = LazyLock::new(|| {
    use crate::py::re::{pattern, Flags};
    [
        pattern(r"^\s*def\s+", Flags(0)),
        pattern(r"^\s*class\s+", Flags(0)),
        pattern(r"^\s*@", Flags(0)),
    ]
});

/// `range(start, stop, step)` of `_find_breakpoints`, step 1 or -1.
struct LineRange {
    start: i64,
    stop: i64,
    step: i64,
}
impl LineRange {
    fn contains(&self, x: i64) -> bool {
        if self.step > 0 {
            self.start <= x && x < self.stop
        } else {
            self.stop < x && x <= self.start
        }
    }
    fn items(&self) -> Vec<i64> {
        let mut out = Vec::new();
        let mut x = self.start;
        while self.contains(x) {
            out.push(x);
            x += self.step;
        }
        out
    }
}

/// Grows a line window to whole blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowExpander {
    pub suffix: String,
}
impl WindowExpander {
    /// Err: AssertionError for a suffix that is not empty and does not start with ".".
    pub fn new(suffix: &str) -> Result<WindowExpander, BuiltinError> {
        if !suffix.is_empty() && !suffix.starts_with('.') {
            return Err(BuiltinError::AssertionError(String::new()));
        }
        Ok(WindowExpander {
            suffix: suffix.to_string(),
        })
    }
    /// `_find_breakpoints`: the 1-based line the window may grow to (still inside the window).
    pub fn find_breakpoints(
        &self,
        lines: &[String],
        current_line: i64,
        direction: i64,
        max_added_lines: i64,
    ) -> Result<i64, BuiltinError> {
        let n_lines = lines.len() as i64;
        if !(1 <= current_line && current_line <= n_lines) || max_added_lines < 0 {
            return Err(BuiltinError::AssertionError(String::new()));
        }
        let range = match direction {
            1 => {
                if current_line == n_lines {
                    return Ok(current_line);
                }
                LineRange {
                    start: current_line,
                    stop: 1 + (current_line + max_added_lines).min(n_lines),
                    step: 1,
                }
            }
            -1 => {
                if current_line == 1 {
                    return Ok(current_line);
                }
                LineRange {
                    start: current_line,
                    stop: -1 + (current_line - max_added_lines).max(1),
                    step: -1,
                }
            }
            _ => {
                return Err(BuiltinError::ValueError(format!(
                    "Invalid direction {direction}"
                )))
            }
        };
        let mut best_score = 0;
        let mut best_breakpoint = current_line;
        for i_line in range.items() {
            let line = &lines[(i_line - 1) as usize];
            let next_line = if range.contains(i_line + direction) {
                Some(&lines[(i_line + direction - 1) as usize])
            } else {
                None
            };
            let mut score = 0;
            if line.is_empty() {
                score = 1;
                if next_line.is_some_and(|l| l.is_empty()) {
                    score = 2;
                }
            }
            if self.suffix == ".py" && PY_BLOCK_STARTS.iter().any(|p| p.match_(line).is_some()) {
                score = 3;
            }
            if score > best_score {
                best_score = score;
                best_breakpoint = i_line;
                if direction == 1 && i_line != current_line {
                    best_breakpoint -= 1;
                }
            }
            if i_line == 1 || i_line == n_lines {
                score = 3;
                if score > best_score {
                    best_score = score;
                    best_breakpoint = i_line;
                }
            }
        }
        if (direction == 1 && best_breakpoint < current_line)
            || (direction == -1 && best_breakpoint > current_line)
        {
            return Ok(current_line);
        }
        Ok(best_breakpoint)
    }
    /// Both ends 1-based and inclusive. Err: AssertionError with the tuple of the failed `assert`
    /// as its text, e.g. "(1, 0, 1)".
    pub fn expand_window(
        &self,
        lines: &[String],
        start: i64,
        stop: i64,
        max_added_lines: i64,
    ) -> Result<(i64, i64), BuiltinError> {
        let n_lines = lines.len() as i64;
        if !(1 <= start && start <= stop && stop <= n_lines) {
            return Err(BuiltinError::AssertionError(format!(
                "({start}, {stop}, {n_lines})"
            )));
        }
        if max_added_lines <= 0 {
            return Ok((start, stop));
        }
        let new_start = self.find_breakpoints(lines, start, -1, max_added_lines)?;
        let new_stop = self.find_breakpoints(lines, stop, 1, max_added_lines)?;
        let checks = [
            (new_start <= new_stop, (new_start, new_stop)),
            (new_start <= start, (new_start, start)),
            (start - new_start <= max_added_lines, (start, new_start)),
            (new_stop >= stop, (new_stop, stop)),
            (new_stop - stop <= max_added_lines, (new_stop, stop)),
        ];
        for (ok, (a, b)) in checks {
            if !ok {
                return Err(BuiltinError::AssertionError(format!("({a}, {b})")));
            }
        }
        Ok((new_start, new_stop))
    }
}

/// `str(path)`: the text of a `Path` (Python normalises `.` parts and doubled `/`).
fn path_str(path: &Path) -> String {
    pure(&to_text(path))
}

/// `Path(..).exists()`: false for every error of the system call.
fn path_exists(path: &Path) -> bool {
    std::fs::metadata(crate::py::env::absolute(path)).is_ok()
}

/// `Path(..).is_dir()`
fn path_is_dir(path: &Path) -> bool {
    std::fs::metadata(crate::py::env::absolute(path)).is_ok_and(|m| m.is_dir())
}

/// `Path(..).parent`
fn path_parent(path: &Path) -> PathBuf {
    let parent = crate::py::path::dirname(&path_str(path));
    from_text(if parent.is_empty() { "." } else { &parent })
}

/// `Path(base) / name` for a `name` that is not absolute.
fn join_path(base: &str, name: &str) -> String {
    if base.is_empty() {
        pure(name)
    } else {
        pure(&format!("{base}/{name}"))
    }
}

/// `f"{[a, b]}"` of two ints.
fn int_pair(a: impl std::fmt::Display, b: impl std::fmt::Display) -> String {
    format!("[{a}, {b}]")
}

/// `_make_output`: "Here's the result of running `cat -n` on <descriptor>:\n" + the lines as
/// `{number:6}\t{line}` + "\n"; truncation first, then tabs.
fn cat_n(file_content: &str, file_descriptor: &str, init_line: i64, expand_tabs: bool) -> String {
    let mut content = maybe_truncate(file_content, Some(MAX_RESPONSE_LEN));
    if expand_tabs {
        content = crate::py::text::expandtabs(&content, 8);
    }
    let numbered: Vec<String> = content
        .split('\n')
        .enumerate()
        .map(|(i, line)| format!("{:>6}\t{}", i as i64 + init_line, line))
        .collect();
    format!(
        "Here's the result of running `cat -n` on {}:\n{}\n",
        file_descriptor,
        numbered.join("\n")
    )
}

/// `text.split(sep)[0]`: Err is Python's `ValueError: empty separator`.
fn first_part<'t>(text: &'t str, sep: &str) -> Result<&'t str, BuiltinError> {
    if sep.is_empty() {
        return Err(BuiltinError::ValueError("empty separator".to_string()));
    }
    Ok(text.find(sep).map_or(text, |i| &text[..i]))
}

/// What the source does next with the `None` read_file gives when no encoding decodes the file
/// (it cannot happen: latin-1 takes every byte).
fn unread(attribute: &str) -> AnyError {
    BuiltinError::AttributeError(format!("'NoneType' object has no attribute '{attribute}'")).into()
}

/// Whether an error is the UnicodeDecodeError of a read.
fn is_decode_error(error: &AnyError) -> bool {
    matches!(
        crate::py::exceptions::downcast::<BuiltinError>(error),
        Some(BuiltinError::UnicodeDecodeError(_))
    )
}

/// The keyword arguments of `EditTool.__call__`. `view_range` and `insert_line` are JSON values:
/// the pydantic_ai path gives a checked list / int, the caw path gives whatever the CLI sent.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EditCall {
    pub command: String,
    pub path: String,
    pub file_text: Option<String>,
    pub view_range: Option<Value>,
    pub old_str: Option<String>,
    pub new_str: Option<String>,
    pub insert_line: Option<Value>,
}

/// The file editor (view, create, str_replace, insert, undo_edit). Every answer for the model is a
/// line pushed to `logs`; an `Err` is a Python exception the source lets out of the tool.
pub struct EditTool<'r> {
    pub registry: &'r mut Dict,
    pub logs: Vec<String>,
    pub did_write: bool,
    pub absolute_docs_path: Option<PathBuf>,
    /// `_encoding`: the encoding the last read_file used (None: the system's, UTF-8).
    encoding: Option<String>,
}
impl<'r> EditTool<'r> {
    pub const NAME: &'static str = "str_replace_editor";

    /// EditTool(REGISTRY, absolute_docs_path=None); an empty docs path counts as none.
    pub fn new(registry: &'r mut Dict, absolute_docs_path: Option<&str>) -> EditTool<'r> {
        EditTool {
            registry,
            logs: Vec::new(),
            did_write: false,
            absolute_docs_path: absolute_docs_path
                .filter(|p| !p.is_empty())
                .map(|p| from_text(&pure(p))),
            encoding: None,
        }
    }

    /// `_get_display_path`: relative to the docs folder when the path is absolute and under it.
    pub fn get_display_path(&self, path: &Path) -> String {
        let text = path_str(path);
        if let Some(docs) = &self.absolute_docs_path {
            if crate::py::path::isabs(&text) {
                return match crate::py::path::relative_to(&from_text(&text), docs) {
                    Ok(relative) => path_str(&relative),
                    Err(_) => text,
                };
            }
        }
        text
    }

    /// `_file_history` (getter): path text -> earlier contents, read from the registry (JSON text
    /// or an object). Err: JSONDecodeError for text that is no JSON.
    pub fn file_history(&self) -> Result<indexmap::IndexMap<String, Vec<String>>, AnyError> {
        let loaded;
        let stored = match self.registry.get("file_history") {
            None => {
                loaded = Value::Object(serde_json::Map::new());
                &loaded
            }
            Some(Value::String(text)) => {
                loaded = crate::py::json::loads(text)?;
                &loaded
            }
            Some(other) => other,
        };
        let Value::Object(entries) = stored else {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'items'",
                py_type_name(stored)
            ))
            .into());
        };
        let mut history = indexmap::IndexMap::new();
        for (key, value) in entries {
            let Value::Array(items) = value else {
                return Err(BuiltinError::TypeError(format!(
                    "'{}' object is not a list of earlier contents",
                    py_type_name(value)
                ))
                .into());
            };
            history.insert(pure(key), items.iter().map(py_str).collect());
        }
        Ok(history)
    }

    /// `_file_history` (setter): written back as `json.dumps` text.
    pub fn set_file_history(&mut self, value: &indexmap::IndexMap<String, Vec<String>>) {
        let mut entries = serde_json::Map::new();
        for (key, items) in value {
            let items = items
                .iter()
                .map(|item| Value::String(item.clone()))
                .collect();
            entries.insert(key.clone(), Value::Array(items));
        }
        let text = crate::py::json::dumps(&Value::Object(entries), &Default::default());
        self.registry
            .insert("file_history".to_string(), Value::String(text));
    }

    /// `_remember(path, content)`
    pub fn remember(&mut self, path: &Path, content: &str) -> Result<(), AnyError> {
        let mut history = self.file_history()?;
        history
            .entry(path_str(path))
            .or_default()
            .push(content.to_string());
        self.set_file_history(&history);
        Ok(())
    }

    /// `__call__`: validate_path, then the command; a missing required parameter and an unknown
    /// command are log lines.
    pub fn call(&mut self, call: &EditCall) -> Result<(), AnyError> {
        let path = from_text(&call.path);
        if !self.validate_path(&call.command, &path) {
            return Ok(());
        }
        match call.command.as_str() {
            "view" => self.view(&path, call.view_range.as_ref().filter(|v| !v.is_null())),
            "create" => match &call.file_text {
                None => {
                    self.log("Parameter `file_text` is required for command: create");
                    Ok(())
                }
                Some(file_text) => self.create_file(&path, file_text),
            },
            "str_replace" => match &call.old_str {
                None => {
                    self.log("Parameter `old_str` is required for command: str_replace");
                    Ok(())
                }
                Some(old_str) => self.str_replace(&path, old_str, call.new_str.as_deref()),
            },
            "insert" => {
                let Some(insert_line) = call.insert_line.as_ref().filter(|v| !v.is_null()) else {
                    self.log("Parameter `insert_line` is required for command: insert");
                    return Ok(());
                };
                let Some(new_str) = &call.new_str else {
                    self.log("Parameter `new_str` is required for command: insert");
                    return Ok(());
                };
                self.insert(&path, insert_line, new_str)
            }
            "undo_edit" => self.undo_edit(&path),
            other => {
                self.logs.push(format!(
                    "Unrecognized command {other}. The allowed commands for the {} tool are: \"view\", \"create\", \"str_replace\", \"insert\", \"undo_edit\"",
                    Self::NAME
                ));
                Ok(())
            }
        }
    }

    fn log(&mut self, line: &str) {
        self.logs.push(line.to_string());
    }

    /// False, with a log line, for: a relative path, a path that does not exist (but for create),
    /// an existing path with create, a folder with a command other than view.
    pub fn validate_path(&mut self, command: &str, path: &Path) -> bool {
        let text = path_str(path);
        if !crate::py::path::isabs(&text) {
            let cwd = to_text(&crate::py::env::getcwd());
            let suggested = from_text(&join_path(&cwd, &text));
            let line = format!(
                "The path {} is not an absolute path, it should start with `/`. Maybe you meant {}?",
                self.get_display_path(path),
                self.get_display_path(&suggested)
            );
            self.logs.push(line);
            return false;
        }
        let exists = path_exists(path);
        if !exists && command != "create" {
            let line = format!(
                "The path {} does not exist. Please provide a valid path.",
                self.get_display_path(path)
            );
            self.logs.push(line);
            return false;
        }
        if exists && command == "create" {
            let line = format!(
                "File already exists at: {}. Cannot overwrite files using command `create`.",
                self.get_display_path(path)
            );
            self.logs.push(line);
            return false;
        }
        if path_is_dir(path) && command != "view" {
            let line = format!(
                "The path {} is a directory and only the `view` command can be used on directories",
                self.get_display_path(path)
            );
            self.logs.push(line);
            return false;
        }
        true
    }

    /// Writes a new file; the missing folders of a page inside the docs folder are made first.
    pub fn create_file(&mut self, path: &Path, file_text: &str) -> Result<(), AnyError> {
        let parent = path_parent(path);
        if !path_exists(&parent) && self.inside_docs(path) {
            crate::py::fs::makedirs(&parent, true)?;
        }
        if !path_exists(&parent) {
            let line = format!(
                "The parent directory {} does not exist. Please create it first.",
                self.get_display_path(&parent)
            );
            self.logs.push(line);
            return Ok(());
        }
        if !self.write_file(path, file_text) {
            return Ok(());
        }
        self.remember(path, file_text)?;
        let line = format!(
            "File created successfully at: {}",
            self.get_display_path(path)
        );
        self.logs.push(line);
        Ok(())
    }

    /// `_inside_docs`: the resolved path is under the resolved docs folder.
    pub fn inside_docs(&self, path: &Path) -> bool {
        let Some(docs) = &self.absolute_docs_path else {
            return false;
        };
        let resolved = crate::py::path::resolve(path);
        crate::py::path::relative_to(&resolved, &crate::py::path::resolve(docs)).is_ok()
    }

    /// The view command: a folder's listing (2 levels, no hidden entries but `.github`), or the
    /// file's `cat -n`, whole or the lines of `view_range` (`-1`: up to the end).
    pub fn view(&mut self, path: &Path, view_range: Option<&Value>) -> Result<(), AnyError> {
        let view_range = view_range.filter(|range| py_truthy(range));
        if path_is_dir(path) {
            if view_range.is_some() {
                self.log(
                    "The `view_range` parameter is not allowed when `path` points to a directory.",
                );
                return Ok(());
            }
            let text = path_str(path);
            let command = format!(
                "find {} -maxdepth 2 \\( -not -path '*/.*' -o -name .github -o -path '*/.github/*' \\)",
                crate::py::text::shlex_quote(&text)
            );
            let (stdout, stderr) = run_shell(&command)?;
            let stdout = crate::py::text::decode_utf8(&stdout, Errors::Replace)?;
            let stderr = crate::py::text::decode_utf8(&stderr, Errors::Replace)?;
            if stderr.is_empty() {
                let display = self.get_display_path(path);
                let stdout = stdout.replace(&text, &display);
                self.logs.push(format!(
                    "Here's the files and directories up to 2 levels deep in {display}, excluding hidden items (except .github):\n{stdout}\n"
                ));
            }
            return Ok(());
        }

        let file_content = self.read_file(path)?;
        let (shown, init_line) = match view_range {
            Some(range) => {
                // len(view_range) != 2 or not all(isinstance(i, int) for i in view_range)
                let pair = match range {
                    Value::Array(items) if items.len() == 2 => {
                        match (py_int(&items[0]), py_int(&items[1])) {
                            (Some(first), Some(second)) => {
                                Some((first, second, &items[0], &items[1]))
                            }
                            _ => None,
                        }
                    }
                    Value::Array(_) | Value::String(_) | Value::Object(_) => None,
                    other => {
                        return Err(BuiltinError::TypeError(format!(
                            "object of type '{}' has no len()",
                            py_type_name(other)
                        ))
                        .into())
                    }
                };
                let Some((init_line, mut final_line, first, second)) = pair else {
                    self.log("Invalid `view_range`. It should be a list of two integers.");
                    return Ok(());
                };
                let content = file_content.ok_or_else(|| unread("split"))?;
                let file_lines: Vec<String> = content.split('\n').map(str::to_string).collect();
                let n_lines_file = file_lines.len() as i128;
                let range_text = py_str(range);
                let (first, second) = (py_str(first), py_str(second));
                if init_line < 1 || init_line > n_lines_file {
                    self.logs.push(format!(
                        "Invalid `view_range`: {range_text}. Its first element `{first}` should be within the range of lines of the file: {}",
                        int_pair(1, n_lines_file)
                    ));
                    return Ok(());
                }
                if final_line > n_lines_file {
                    self.logs.push(format!(
                        "Invalid `view_range`: {range_text}. Its second element `{second}` should be smaller than the number of lines in the file: `{n_lines_file}`"
                    ));
                    return Ok(());
                }
                if final_line != -1 && final_line < init_line {
                    self.logs.push(format!(
                        "Invalid `view_range`: {range_text}. Its second element `{second}` should be larger or equal than its first `{first}`"
                    ));
                    return Ok(());
                }
                if final_line == -1 {
                    final_line = n_lines_file;
                }
                // both now lie in 1..=n_lines_file
                let suffix = crate::py::path::suffix(path);
                let (start, stop) = WindowExpander::new(&suffix)?.expand_window(
                    &file_lines,
                    init_line as i64,
                    final_line as i64,
                    MAX_WINDOW_EXPANSION_VIEW,
                )?;
                let shown = file_lines[(start - 1) as usize..stop as usize].join("\n");
                (shown, start)
            }
            None => {
                let content = file_content.ok_or_else(|| {
                    AnyError::from(BuiltinError::TypeError(
                        "object of type 'NoneType' has no len()".to_string(),
                    ))
                })?;
                // The file map of a long `.py` file (USE_FILEMAP) is not carried over; the source
                // shows the plain file when the map fails, and so does this code.
                let _use_filemap = crate::py::path::suffix(path) == ".py"
                    && crate::py::text::char_len(&content) > MAX_RESPONSE_LEN
                    && USE_FILEMAP;
                (content, 1)
            }
        };
        let display = self.get_display_path(path);
        let output = self.make_output(&shown, &display, init_line, true);
        self.logs.push(output);
        Ok(())
    }

    /// The str_replace command: `old_str` must occur once (tabs expanded on all sides); the file
    /// is written with the replacement, its old text remembered, and a snippet shown.
    pub fn str_replace(
        &mut self,
        path: &Path,
        old_str: &str,
        new_str: Option<&str>,
    ) -> Result<(), AnyError> {
        let history_content = self.read_file(path)?.ok_or_else(|| unread("expandtabs"))?;
        let file_content = crate::py::text::expandtabs(&history_content, 8);
        let old_str = crate::py::text::expandtabs(old_str, 8);
        let new_str = new_str.map_or_else(String::new, |s| crate::py::text::expandtabs(s, 8));
        let display = self.get_display_path(path);

        let occurrences = file_content.matches(old_str.as_str()).count();
        if occurrences == 0 {
            self.logs.push(format!(
                "No replacement was performed, old_str `{old_str}` did not appear verbatim in {display}."
            ));
            return Ok(());
        }
        if occurrences > 1 {
            let lines: Vec<String> = file_content
                .split('\n')
                .enumerate()
                .filter(|(_, line)| line.contains(old_str.as_str()))
                .map(|(idx, _)| (idx + 1).to_string())
                .collect();
            self.logs.push(format!(
                "No replacement was performed. Multiple occurrences of old_str `{old_str}` in lines [{}]. Please ensure it is unique",
                lines.join(", ")
            ));
            return Ok(());
        }
        if new_str == old_str {
            self.logs.push(format!(
                "No replacement was performed, old_str `{old_str}` is the same as new_str `{new_str}`."
            ));
            return Ok(());
        }

        let mut pre_edit_lint = String::new();
        if USE_LINTER {
            match flake8(&path_str(path)) {
                Ok(lint) => pre_edit_lint = lint,
                Err(e) => self.logs.push(format!(
                    "Warning: Failed to run pre-edit linter on {}: {e}",
                    path_str(path)
                )),
            }
        }

        let new_file_content = file_content.replace(old_str.as_str(), &new_str);
        if !self.write_file(path, &new_file_content) {
            return Ok(());
        }

        let mut post_edit_lint = String::new();
        if USE_LINTER {
            match flake8(&path_str(path)) {
                Ok(lint) => post_edit_lint = lint,
                Err(e) => self.logs.push(format!(
                    "Warning: Failed to run post-edit linter on {}: {e}",
                    path_str(path)
                )),
            }
        }

        let mut epilogue = String::new();
        if !post_edit_lint.is_empty() {
            let window_start =
                first_part(&file_content, &old_str)?.matches('\n').count() as i64 + 1;
            let replacement_lines = new_str.split('\n').count() as i64;
            let window_end = window_start + replacement_lines - 1;
            let options = Flake8FormatOptions {
                show_line_numbers: false,
                previous_errors_string: pre_edit_lint,
                replacement_window: Some((window_start, window_end)),
                replacement_n_lines: Some(replacement_lines),
            };
            let errors = format_flake8_output(&post_edit_lint, &options)?;
            if !crate::py::text::strip(&errors).is_empty() {
                epilogue = LINT_WARNING_TEMPLATE.replace("{errors}", &errors);
            }
        }

        self.remember(path, &history_content)?;

        let replacement_line = first_part(&file_content, &old_str)?.matches('\n').count() as i64;
        let start_line = (replacement_line - SNIPPET_LINES).max(1);
        let end_line = (replacement_line + SNIPPET_LINES + new_str.matches('\n').count() as i64)
            .min(crate::py::text::splitlines(&new_file_content, false).len() as i64);
        let new_lines: Vec<String> = new_file_content.split('\n').map(str::to_string).collect();
        let (start_line, end_line) = WindowExpander::new(&crate::py::path::suffix(path))?
            .expand_window(
                &new_lines,
                start_line,
                end_line,
                MAX_WINDOW_EXPANSION_EDIT_CONFIRM,
            )?;
        let snippet = new_lines[(start_line - 1) as usize..end_line as usize].join("\n");

        let mut success_msg = format!("The file {display} has been edited. ");
        success_msg += &self.make_output(
            &snippet,
            &format!("a snippet of {display}"),
            start_line,
            true,
        );
        success_msg += "Review the changes and make sure they are as expected. Edit the file again if necessary.";
        success_msg += &epilogue;
        self.logs.push(success_msg);
        Ok(())
    }

    /// The insert command: `new_str` goes after line `insert_line` (0: at the top).
    pub fn insert(
        &mut self,
        path: &Path,
        insert_line: &Value,
        new_str: &str,
    ) -> Result<(), AnyError> {
        let history_content = self.read_file(path)?.ok_or_else(|| unread("expandtabs"))?;
        let file_text = crate::py::text::expandtabs(&history_content, 8);
        let new_str = crate::py::text::expandtabs(new_str, 8);
        let file_text_lines: Vec<&str> = file_text.split('\n').collect();
        let n_lines_file = file_text_lines.len();

        let out_of_range = |this: &mut Self| {
            this.logs.push(format!(
                "Invalid `insert_line` parameter: {}. It should be within the range of lines of the file: {}",
                py_str(insert_line),
                int_pair(0, n_lines_file)
            ));
        };
        let line = match (py_int(insert_line), insert_line) {
            (Some(line), _) => {
                if line < 0 || line > n_lines_file as i128 {
                    out_of_range(self);
                    return Ok(());
                }
                line as usize
            }
            (None, Value::Number(number)) => {
                // a float: compared fine, then refused as a slice index
                let x = number.as_f64().unwrap_or(f64::NAN);
                if x < 0.0 || x > n_lines_file as f64 {
                    out_of_range(self);
                    return Ok(());
                }
                return Err(BuiltinError::TypeError(
                    "slice indices must be integers or None or have an __index__ method"
                        .to_string(),
                )
                .into());
            }
            (None, other) => {
                return Err(BuiltinError::TypeError(format!(
                    "'<' not supported between instances of '{}' and 'int'",
                    py_type_name(other)
                ))
                .into())
            }
        };

        let new_str_lines: Vec<&str> = new_str.split('\n').collect();
        let mut new_file_text_lines = file_text_lines[..line].to_vec();
        new_file_text_lines.extend(&new_str_lines);
        new_file_text_lines.extend(&file_text_lines[line..]);
        let snippet_from = line.saturating_sub(SNIPPET_LINES as usize);
        let snippet_to = (line + SNIPPET_LINES as usize).min(n_lines_file);
        let mut snippet_lines = file_text_lines[snippet_from..line].to_vec();
        snippet_lines.extend(&new_str_lines);
        snippet_lines.extend(&file_text_lines[line..snippet_to]);

        let new_file_text = new_file_text_lines.join("\n");
        let snippet = snippet_lines.join("\n");

        if !self.write_file(path, &new_file_text) {
            return Ok(());
        }
        self.remember(path, &history_content)?;

        let display = self.get_display_path(path);
        let mut success_msg = format!("The file {display} has been edited. ");
        success_msg += &self.make_output(
            &snippet,
            "a snippet of the edited file",
            (line as i64 - SNIPPET_LINES + 1).max(1),
            true,
        );
        success_msg += "Review the changes and make sure they are as expected (correct indentation, no duplicate lines, etc). Edit the file again if necessary.";
        self.logs.push(success_msg);
        Ok(())
    }

    /// The undo_edit command: writes the last remembered text back, then forgets it.
    pub fn undo_edit(&mut self, path: &Path) -> Result<(), AnyError> {
        let mut history = self.file_history()?;
        let key = path_str(path);
        let display = self.get_display_path(path);
        let Some(old_text) = history.get(&key).and_then(|items| items.last()).cloned() else {
            self.logs
                .push(format!("No edit history found for {display}."));
            return Ok(());
        };
        if !self.write_file(path, &old_text) {
            return Ok(());
        }
        if let Some(items) = history.get_mut(&key) {
            items.pop();
        }
        self.set_file_history(&history);
        let output = self.make_output(&old_text, &display, 1, true);
        self.logs.push(format!(
            "Last edit to {display} undone successfully. {output}"
        ));
        Ok(())
    }

    /// Tries the encodings of the source in order (the system's, utf-8, latin-1, utf-8 with
    /// replacement), `newline=""`. Ok(None) with a log line when all fail to decode.
    /// Err: OSError (no such file, ..).
    pub fn read_file(&mut self, path: &Path) -> Result<Option<String>, AnyError> {
        let tries = [
            (None, Encoding::Utf8, Errors::Strict),
            (Some("utf-8"), Encoding::Utf8, Errors::Strict),
            (Some("latin-1"), Encoding::Latin1, Errors::Strict),
            (Some("utf-8"), Encoding::Utf8, Errors::Replace),
        ];
        let mut exception = None;
        for (name, encoding, errors) in tries {
            self.encoding = name.map(str::to_string);
            match crate::py::fs::open_read(path, encoding, errors, Newline::Keep) {
                Ok(text) => return Ok(Some(text)),
                Err(e) if is_decode_error(&e) => exception = Some(e),
                Err(e) => return Err(e),
            }
        }
        let exception = exception.map(|e| e.to_string()).unwrap_or_default();
        let line = format!(
            "Ran into UnicodeDecodeError {exception} while trying to read {}",
            self.get_display_path(path)
        );
        self.logs.push(line);
        Ok(None)
    }

    /// Writes with the encoding read_file found (utf-8 when none), `newline=""`; sets did_write.
    /// False, with the log line "Ran into <error> while trying to write to <path>", for any error.
    pub fn write_file(&mut self, path: &Path, file: &str) -> bool {
        let result = match OPEN_WRITE.get() {
            Some(open_write) => open_write(path, file),
            None => {
                let encoding = match self.encoding.as_deref() {
                    Some("latin-1") => Encoding::Latin1,
                    _ => Encoding::Utf8,
                };
                crate::py::fs::open_write(path, file, encoding, Newline::Keep)
            }
        };
        match result {
            Ok(()) => {
                self.did_write = true;
                true
            }
            Err(e) => {
                let line = format!(
                    "Ran into {e} while trying to write to {}",
                    self.get_display_path(path)
                );
                self.logs.push(line);
                false
            }
        }
    }

    /// `_make_output(file_content, file_descriptor, init_line=1, expand_tabs=True)`.
    pub fn make_output(
        &self,
        file_content: &str,
        file_descriptor: &str,
        init_line: i64,
        expand_tabs: bool,
    ) -> String {
        cat_n(file_content, file_descriptor, init_line, expand_tabs)
    }
}

/// `Path.open("w", ..)` of write_file, for the test that makes a write fail: asked first; not
/// set: `py::fs::open_write`.
pub type OpenWriteFn = std::sync::Arc<dyn Fn(&Path, &str) -> Result<(), AnyError> + Send + Sync>;
pub static OPEN_WRITE: Patch<OpenWriteFn> = Patch::new("pathlib.Path.open");

/// None when `allowed` is None or holds the resolved path; else the source's text naming the
/// pages this agent may edit. Both sides are resolved, so links and `..` cannot slip past.
pub fn check_write_allowed(
    absolute_path: &str,
    allowed: Option<&std::collections::HashSet<String>>,
) -> Option<String> {
    let allowed = allowed?;
    let resolve = |text: &str| to_text(&crate::py::path::resolve(&from_text(text)));
    let resolved = resolve(absolute_path);
    let allowed_resolved: std::collections::BTreeSet<String> =
        allowed.iter().map(|a| resolve(a)).collect();
    if allowed_resolved.contains(&resolved) {
        return None;
    }
    let mut names: Vec<String> = allowed_resolved
        .iter()
        .map(|a| crate::py::path::basename(a))
        .collect();
    names.sort();
    Some(format!(
        "Error: {} is not in this agent's write set. You may only edit these pages: {}. Everything else must stay untouched; if it needs a change, say so in your final verdict instead.",
        crate::py::fmt::repr_str(&crate::py::path::basename(absolute_path)),
        crate::py::fmt::repr_str_list(&names)
    ))
}

/// The checked arguments of the pydantic_ai tool.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EditorArgs {
    pub working_dir: String,
    pub command: String,
    pub path: Option<String>,
    pub file: Option<String>,
    pub file_text: Option<String>,
    pub view_range: Option<Vec<i64>>,
    pub old_str: Option<String>,
    pub new_str: Option<String>,
    pub insert_line: Option<i64>,
}

/// What the sync part of the tool ends with: a text for the model, or the run of EditTool.
enum EditOutcome {
    Refused(String),
    Ran {
        result: String,
        absolute_path: String,
        did_write: bool,
    },
}

/// The checks of the tool and the run of EditTool, with the deps borrowed for this part only.
fn run_editor(deps: &SharedDeps, args: &EditorArgs, path: &str) -> Result<EditOutcome, AnyError> {
    let mut deps = deps.borrow_mut();
    let docs_path = deps.absolute_docs_path.clone();
    let working_dir = args.working_dir.as_str();
    if crate::py::path::isabs(path) {
        return Ok(EditOutcome::Refused(format!(
            "Error: `path` must be relative to `working_dir` ({}), got absolute path {}.",
            crate::py::fmt::repr_str(working_dir),
            crate::py::fmt::repr_str(path)
        )));
    }
    let base_dir = if working_dir == "docs" {
        docs_path.clone()
    } else {
        deps.absolute_repo_path.clone()
    };
    let absolute_path = join_path(&base_dir, path);
    let resolved = crate::py::path::resolve(&from_text(&absolute_path));
    let base_resolved = crate::py::path::resolve(&from_text(&pure(&base_dir)));
    if crate::py::path::relative_to(&resolved, &base_resolved).is_err() {
        return Ok(EditOutcome::Refused(format!(
            "Error: resolved path {} escapes working_dir={} root {}.",
            crate::py::fmt::repr_str(&absolute_path),
            crate::py::fmt::repr_str(working_dir),
            crate::py::fmt::repr_str(&base_dir)
        )));
    }
    if args.command != "view" && working_dir == "repo" {
        return Ok(EditOutcome::Refused(
            "The `view` command is the only allowed command when `working_dir` is `repo`."
                .to_string(),
        ));
    }
    if args.command != "view" {
        if let Some(denied) = check_write_allowed(&absolute_path, deps.allowed_write_paths.as_ref())
        {
            return Ok(EditOutcome::Refused(denied));
        }
    }
    let call = EditCall {
        command: args.command.clone(),
        path: absolute_path.clone(),
        file_text: args.file_text.clone(),
        view_range: args
            .view_range
            .as_ref()
            .map(|range| Value::Array(range.iter().map(|&n| Value::from(n)).collect())),
        old_str: args.old_str.clone(),
        new_str: args.new_str.clone(),
        insert_line: args.insert_line.map(Value::from),
    };
    let mut tool = EditTool::new(&mut deps.registry, Some(&docs_path));
    tool.call(&call)?;
    Ok(EditOutcome::Ran {
        result: tool.logs.join("\n"),
        absolute_path,
        did_write: tool.did_write,
    })
}

/// The tool body (`ctx.deps` is `deps`). The checks of the source in its order, each an
/// `Error: ..` text as the result: path or file, an absolute path, a path that leaves the folder,
/// repo is view-only, the write guard. Then EditTool; for a written `.md` file the Mermaid check.
/// No borrow of `deps` is kept at the await. Err: what EditTool lets out.
pub async fn str_replace_editor(deps: &SharedDeps, args: EditorArgs) -> Result<String, AnyError> {
    let Some(path) = args.path.clone().or_else(|| args.file.clone()) else {
        return Ok("Error: Either `path` or `file` parameter must be provided.".to_string());
    };
    let (result, absolute_path, did_write) = match run_editor(deps, &args, &path)? {
        EditOutcome::Refused(text) => return Ok(text),
        EditOutcome::Ran {
            result,
            absolute_path,
            did_write,
        } => (result, absolute_path, did_write),
    };
    if did_write && path.ends_with(".md") {
        return mermaid_after_write(result, &args.command, &absolute_path, &path).await;
    }
    Ok(result)
}

/// The shared end of both editor tools, after a write to a file whose `path` ends in ".md": the
/// Mermaid check (`undo_edit`: check only; else check and repair); a repaired file is shown again.
pub async fn mermaid_after_write(
    result: String,
    command: &str,
    absolute_path: &str,
    path: &str,
) -> Result<String, AnyError> {
    let file = from_text(absolute_path);
    let before_validation = crate::py::fs::read_bytes(&file)?;
    let mermaid_validation = if command == "undo_edit" {
        crate::docgen::utils::validate_mermaid_diagrams(absolute_path, path).await
    } else {
        crate::docgen::utils::validate_and_repair_mermaid_diagrams(absolute_path, path).await
    };
    let mut result = result;
    if crate::py::fs::read_bytes(&file)? != before_validation {
        let text = crate::py::fs::read_text(&file, Errors::Strict)?;
        result = format!(
            "File saved with repaired Mermaid labels.\n{}",
            cat_n(&text, path, 1, true)
        );
    }
    Ok(format!(
        "{result}\n---------- Mermaid validation ----------\n{mermaid_validation}"
    ))
}

/// The tool's description (the source's text, stripped).
const DESCRIPTION: &str = "Custom editing tool for viewing, creating and editing files
    * State is persistent across command calls and discussions with the user
    * If `path` is a file, `view` displays the result of applying `cat -n`. If `path` is a directory, `view` lists non-hidden files and directories (plus `.github`) up to 2 levels deep.
    * The `create` command cannot be used if the specified `path` already exists as a file
    * If a `command` generates a long output, it will be truncated and marked with `<response clipped>`
    * The `undo_edit` command will revert the last edit made to the file at `path`
    * Only `view` command is allowed when `working_dir` is `repo`.";

/// An optional text parameter of the schema.
fn optional_text(description: &str) -> Value {
    serde_json::json!({
        "default": null,
        "description": description,
        "anyOf": [{"type": "string"}, {"type": "null"}]
    })
}

/// The schema pydantic-ai makes of the function (probe tool_definitions.py), keys in its order.
fn parameters_schema() -> Value {
    serde_json::json!({
        "additionalProperties": false,
        "properties": {
            "working_dir": {
                "description": "The working directory to use. Choose `repo` to view repository files (source code, and build/CI/container/manifest/config artifacts such as Dockerfile, Makefile, .github/workflows/*.yml, pyproject.toml), or `docs` to work with the generated documentation files.",
                "enum": ["repo", "docs"],
                "type": "string"
            },
            "command": {
                "description": "The command to run. Allowed options are: `view`, `create`, `str_replace`, `insert`, `undo_edit`.",
                "enum": ["view", "create", "str_replace", "insert", "undo_edit"],
                "type": "string"
            },
            "path": optional_text("Path to file or directory, e.g. `./chat_core.md` or `./agents/`"),
            "file": optional_text("Alias for `path` parameter (for compatibility with some models)"),
            "file_text": optional_text("Required parameter of `create` command, with the content of the file to be created."),
            "view_range": {
                "default": null,
                "description": "Optional parameter of `view` command when `path` points to a file. If none is given, the full file is shown. If provided, the file will be shown in the indicated line number range, e.g. [11, 12] will show lines 11 and 12. Indexing at 1 to start. Setting `[start_line, -1]` shows all lines from `start_line` to the end of the file.",
                "anyOf": [{"items": {"type": "integer"}, "type": "array"}, {"type": "null"}]
            },
            "old_str": optional_text("Required parameter of `str_replace` command containing the string in `path` to replace."),
            "new_str": optional_text("Optional parameter of `str_replace` command containing the new string (if not given, no string will be added). Required parameter of `insert` command containing the string to insert."),
            "insert_line": {
                "default": null,
                "anyOf": [{"type": "integer"}, {"type": "null"}]
            }
        },
        "required": ["working_dir", "command"],
        "type": "object"
    })
}

/// pydantic's check of the arguments object, in the order of the function's parameters.
fn validate_args(args: Dict) -> Result<EditorArgs, Vec<crate::deps::pydantic_ai::ErrorDetails>> {
    let mut reader = ArgReader::new(args);
    let working_dir = reader.take_literal("working_dir", &["repo", "docs"]);
    let command = reader.take_literal(
        "command",
        &["view", "create", "str_replace", "insert", "undo_edit"],
    );
    let path = reader.take_opt_str("path");
    let file = reader.take_opt_str("file");
    let file_text = reader.take_opt_str("file_text");
    let view_range = validate_view_range(&mut reader);
    let old_str = reader.take_opt_str("old_str");
    let new_str = reader.take_opt_str("new_str");
    let insert_line = validate_insert_line(&mut reader);
    reader.finish().map_err(|errors| {
        errors
            .into_iter()
            .map(|e| crate::deps::pydantic_ai::ErrorDetails::new(&e.kind, e.loc, &e.msg, e.input))
            .collect::<Vec<_>>()
    })?;
    Ok(EditorArgs {
        working_dir: working_dir.unwrap_or_default(),
        command: command.unwrap_or_default(),
        path,
        file,
        file_text,
        view_range,
        old_str,
        new_str,
        insert_line,
    })
}

/// `str_replace_editor_tool`: name "str_replace_editor", the description of the source
/// (stripped), the schema of probe tool_definitions.py, arguments checked with ArgReader.
pub fn str_replace_editor_tool() -> crate::deps::pydantic_ai::Tool<CodeWikiDeps> {
    crate::deps::pydantic_ai::Tool::new(
        EditTool::NAME,
        DESCRIPTION,
        parameters_schema(),
        validate_args,
        |ctx: crate::deps::pydantic_ai::RunContext<CodeWikiDeps>, args: EditorArgs| async move {
            str_replace_editor(&ctx.deps, args)
                .await
                .map_err(crate::deps::pydantic_ai::ToolError::from)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A fresh folder with a `docs` folder inside; removed at the end of the test.
    struct Workspace {
        root: PathBuf,
        docs: String,
    }
    impl Workspace {
        fn new() -> Workspace {
            let root = crate::py::fs::mkdtemp("editor_test").expect("temp folder");
            let docs = format!("{}/docs", to_text(&root));
            crate::py::fs::makedirs(&from_text(&docs), true).expect("docs folder");
            Workspace { root, docs }
        }
        fn page(&self, name: &str) -> String {
            format!("{}/{}", self.docs, name)
        }
    }
    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.root, true);
        }
    }

    /// Runs one call; the log lines, or "EXC <class> <text>".
    fn run(registry: &mut Dict, docs: &str, call: EditCall) -> Vec<String> {
        let mut tool = EditTool::new(registry, Some(docs));
        match tool.call(&call) {
            Ok(()) => tool.logs,
            Err(e) => vec![format!("EXC {} {}", e.class_name(), e)],
        }
    }

    fn call(command: &str, path: &str) -> EditCall {
        EditCall {
            command: command.to_string(),
            path: path.to_string(),
            ..Default::default()
        }
    }

    fn read(path: &str) -> Vec<u8> {
        std::fs::read(from_text(path)).expect("read")
    }

    #[test]
    fn editor_session_matches_python() {
        let ws = Workspace::new();
        let mut reg = Dict::new();
        let p = ws.page("a.md");
        let docs = ws.docs.clone();
        let created = EditCall {
            file_text: Some("one\n\ttwo\nthree\n".into()),
            ..call("create", &p)
        };
        assert_eq!(
            run(&mut reg, &docs, created),
            ["File created successfully at: a.md"]
        );
        assert_eq!(
            run(&mut reg, &docs, call("view", &p)),
            ["Here's the result of running `cat -n` on a.md:\n     1\tone\n     2\t        two\n     3\tthree\n     4\t\n"]
        );
        let ranged = |range: Value| EditCall {
            view_range: Some(range),
            ..call("view", &p)
        };
        assert_eq!(
            run(&mut reg, &docs, ranged(json!([2, -1]))),
            ["Here's the result of running `cat -n` on a.md:\n     2\t        two\n     3\tthree\n     4\t\n"]
        );
        assert_eq!(
            run(&mut reg, &docs, ranged(json!([0, 2]))),
            ["Invalid `view_range`: [0, 2]. Its first element `0` should be within the range of lines of the file: [1, 4]"]
        );
        assert_eq!(
            run(&mut reg, &docs, ranged(json!([true, 9]))),
            ["Invalid `view_range`: [True, 9]. Its second element `9` should be smaller than the number of lines in the file: `4`"]
        );
        assert_eq!(
            run(&mut reg, &docs, ranged(json!([3, 2]))),
            ["Invalid `view_range`: [3, 2]. Its second element `2` should be larger or equal than its first `3`"]
        );
        assert_eq!(
            run(&mut reg, &docs, ranged(json!(5))),
            ["EXC TypeError object of type 'int' has no len()"]
        );
        assert_eq!(
            run(&mut reg, &docs, ranged(json!("ab"))),
            ["Invalid `view_range`. It should be a list of two integers."]
        );
        let replace = |old: &str, new: &str| EditCall {
            old_str: Some(old.into()),
            new_str: Some(new.into()),
            ..call("str_replace", &p)
        };
        assert_eq!(
            run(&mut reg, &docs, replace("two", "TWO")),
            ["The file a.md has been edited. Here's the result of running `cat -n` on a snippet of a.md:\n     1\tone\n     2\t        TWO\n     3\tthree\nReview the changes and make sure they are as expected. Edit the file again if necessary."]
        );
        assert_eq!(
            run(&mut reg, &docs, replace("e", "E")),
            ["No replacement was performed. Multiple occurrences of old_str `e` in lines [1, 3]. Please ensure it is unique"]
        );
        assert_eq!(
            run(&mut reg, &docs, replace("zzz", "E")),
            ["No replacement was performed, old_str `zzz` did not appear verbatim in a.md."]
        );
        let insert = |line: Value| EditCall {
            insert_line: Some(line),
            new_str: Some("ins".into()),
            ..call("insert", &p)
        };
        assert_eq!(
            run(&mut reg, &docs, insert(json!(1))),
            ["The file a.md has been edited. Here's the result of running `cat -n` on a snippet of the edited file:\n     1\tone\n     2\tins\n     3\t        TWO\n     4\tthree\n     5\t\nReview the changes and make sure they are as expected (correct indentation, no duplicate lines, etc). Edit the file again if necessary."]
        );
        assert_eq!(
            run(&mut reg, &docs, insert(json!(99))),
            ["Invalid `insert_line` parameter: 99. It should be within the range of lines of the file: [0, 5]"]
        );
        assert_eq!(
            run(&mut reg, &docs, insert(json!("x"))),
            ["EXC TypeError '<' not supported between instances of 'str' and 'int'"]
        );
        assert_eq!(
            run(&mut reg, &docs, insert(json!(1.5))),
            ["EXC TypeError slice indices must be integers or None or have an __index__ method"]
        );
        assert_eq!(
            run(&mut reg, &docs, insert(json!(-1.0))),
            ["Invalid `insert_line` parameter: -1.0. It should be within the range of lines of the file: [0, 5]"]
        );
        assert_eq!(
            run(&mut reg, &docs, call("undo_edit", &p)),
            ["Last edit to a.md undone successfully. Here's the result of running `cat -n` on a.md:\n     1\tone\n     2\t        TWO\n     3\tthree\n     4\t\n"]
        );
        assert_eq!(read(&p), b"one\n        TWO\nthree\n");
        let expected_history =
            format!("{{\"{p}\": [\"one\\n\\ttwo\\nthree\\n\", \"one\\n\\ttwo\\nthree\\n\"]}}");
        assert_eq!(
            reg.get("file_history"),
            Some(&Value::String(expected_history))
        );
    }

    #[test]
    fn create_rules_and_path_checks() {
        let ws = Workspace::new();
        let mut reg = Dict::new();
        let docs = ws.docs.clone();
        let nested = EditCall {
            file_text: Some("x".into()),
            ..call("create", &ws.page("sub/b.md"))
        };
        assert_eq!(
            run(&mut reg, &docs, nested),
            ["File created successfully at: sub/b.md"]
        );
        let outside = format!("{}/nope", to_text(&ws.root));
        let lost = EditCall {
            file_text: Some("x".into()),
            ..call("create", &format!("{outside}/b.md"))
        };
        assert_eq!(
            run(&mut reg, &docs, lost),
            [format!(
                "The parent directory {outside} does not exist. Please create it first."
            )]
        );
        let again = EditCall {
            file_text: Some("x".into()),
            ..call("create", &ws.page("sub/b.md"))
        };
        assert_eq!(
            run(&mut reg, &docs, again),
            ["File already exists at: sub/b.md. Cannot overwrite files using command `create`."]
        );
        assert_eq!(
            run(
                &mut reg,
                &docs,
                EditCall {
                    old_str: Some("x".into()),
                    ..call("str_replace", &docs)
                }
            ),
            ["The path . is a directory and only the `view` command can be used on directories"]
        );
        assert_eq!(
            run(&mut reg, &docs, call("bogus", &ws.page("sub/b.md"))),
            ["Unrecognized command bogus. The allowed commands for the str_replace_editor tool are: \"view\", \"create\", \"str_replace\", \"insert\", \"undo_edit\""]
        );
        let relative = run(&mut reg, &docs, call("view", "rel.md"));
        assert!(relative[0].starts_with(
            "The path rel.md is not an absolute path, it should start with `/`. Maybe you meant /"
        ));
        assert!(relative[0].ends_with("/rel.md?"));
        assert_eq!(
            run(&mut reg, &docs, call("view", &ws.page("missing.md"))),
            ["The path missing.md does not exist. Please provide a valid path."]
        );
        assert_eq!(
            run(&mut reg, &docs, call("undo_edit", &ws.page("sub/b.md"))),
            ["Last edit to sub/b.md undone successfully. Here's the result of running `cat -n` on sub/b.md:\n     1\tx\n"]
        );
        assert_eq!(
            run(&mut reg, &docs, call("undo_edit", &ws.page("sub/b.md"))),
            ["No edit history found for sub/b.md."]
        );
    }

    #[test]
    fn replace_to_empty_fails_after_the_write() {
        let ws = Workspace::new();
        let mut reg = Dict::new();
        let q = ws.page("e.md");
        crate::py::fs::write_bytes(&from_text(&q), b"only").expect("write");
        let emptied = EditCall {
            old_str: Some("only".into()),
            new_str: Some(String::new()),
            ..call("str_replace", &q)
        };
        assert_eq!(
            run(&mut reg, &ws.docs, emptied),
            ["EXC AssertionError (1, 0, 1)"]
        );
        assert_eq!(read(&q), b"");
        assert!(reg.contains_key("file_history"));
    }

    #[test]
    fn latin1_file_keeps_its_encoding() {
        let ws = Workspace::new();
        let mut reg = Dict::new();
        let r = ws.page("l.md");
        crate::py::fs::write_bytes(&from_text(&r), b"caf\xe9\r\nx").expect("write");
        let good = EditCall {
            old_str: Some("x".into()),
            new_str: Some("y".into()),
            ..call("str_replace", &r)
        };
        run(&mut reg, &ws.docs, good);
        assert_eq!(read(&r), b"caf\xe9\r\ny");
        let bad = EditCall {
            old_str: Some("y".into()),
            new_str: Some("\u{2603}".into()),
            ..call("str_replace", &r)
        };
        assert_eq!(
            run(&mut reg, &ws.docs, bad),
            ["Ran into 'latin-1' codec can't encode character '\\u2603' in position 6: ordinal not in range(256) while trying to write to l.md"]
        );
        assert_eq!(read(&r), b"");
    }

    #[test]
    fn folder_view_lists_two_levels() {
        let ws = Workspace::new();
        let mut reg = Dict::new();
        crate::py::fs::write_bytes(&from_text(&ws.page("a.md")), b"x").expect("write");
        let out = run(&mut reg, &ws.docs, call("view", &ws.docs));
        // a temp folder under a hidden folder lists nothing, as in Python
        let hidden = ws.docs.contains("/.");
        let listing = if hidden { "" } else { ".\n./a.md\n" };
        assert_eq!(
            out,
            [format!("Here's the files and directories up to 2 levels deep in ., excluding hidden items (except .github):\n{listing}\n")]
        );
        let ranged = EditCall {
            view_range: Some(json!([1, 2])),
            ..call("view", &ws.docs)
        };
        assert_eq!(
            run(&mut reg, &ws.docs, ranged),
            ["The `view_range` parameter is not allowed when `path` points to a directory."]
        );
    }

    #[test]
    fn write_guard() {
        let ws = Workspace::new();
        let page = ws.page("a.md");
        assert_eq!(check_write_allowed(&page, None), None);
        let allowed: std::collections::HashSet<String> = [format!("{}/./a.md", ws.docs)].into();
        assert_eq!(check_write_allowed(&page, Some(&allowed)), None);
        assert_eq!(
            check_write_allowed(&ws.page("b.md"), Some(&allowed)).as_deref(),
            Some("Error: 'b.md' is not in this agent's write set. You may only edit these pages: ['a.md']. Everything else must stay untouched; if it needs a change, say so in your final verdict instead.")
        );
    }

    #[test]
    fn small_helpers() {
        assert_eq!(
            maybe_truncate("abcdef", Some(3)),
            format!("abc{TRUNCATED_MESSAGE}")
        );
        assert_eq!(maybe_truncate("abcdef", Some(0)), "abcdef");
        assert_eq!(maybe_truncate("abc", None), "abc");
        assert_eq!(coerce_json_string(json!("[1, 50]")), json!([1, 50]));
        assert_eq!(coerce_json_string(json!("abc")), json!("abc"));
        assert_eq!(coerce_json_string(json!(3)), json!(3));
        let error = Flake8Error::from_line("f.py:3:5: E999 bad").expect("parse");
        assert_eq!(error, Flake8Error::new("f.py", 3, 5, "E999 bad"));
        assert_eq!(
            error.repr(),
            "Flake8Error(filename=f.py, line_number=3, col_number=5, problem=E999 bad)"
        );
        assert_eq!(
            Flake8Error::from_line("nonsense").map_err(|e| e.to_string()),
            Err("Invalid flake8 error line: nonsense".to_string())
        );
        assert_eq!(
            Flake8Error::from_line("f.py:x:5: E").map_err(|e| e.to_string()),
            Err("invalid literal for int() with base 10: 'x'".to_string())
        );
        let options = Flake8FormatOptions {
            previous_errors_string: "f.py:1:1: old\nf.py:9:1: moved".into(),
            replacement_window: Some((3, 4)),
            replacement_n_lines: Some(3),
            ..Default::default()
        };
        assert_eq!(
            format_flake8_output("f.py:1:1: old\nf.py:10:1: moved\nf.py:3:2: new", &options),
            Ok("- new".to_string())
        );
        let lines: Vec<String> = ["a", "", "def f():", "x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let expander = WindowExpander::new(".py").expect("suffix");
        assert_eq!(expander.expand_window(&lines, 2, 2, 0), Ok((2, 2)));
        assert_eq!(
            expander
                .expand_window(&lines, 3, 2, 0)
                .map_err(|e| e.to_string()),
            Err("(3, 2, 4)".to_string())
        );
        assert_eq!(expander.find_breakpoints(&lines, 4, -1, 30), Ok(4));
        assert_eq!(expander.find_breakpoints(&lines, 1, 1, 30), Ok(1));
        assert_eq!(expander.expand_window(&lines, 2, 3, 5), Ok((1, 3)));
        let lines2: Vec<String> = ["x", "y", "", "", "z", "w", "v"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(expander.find_breakpoints(&lines2, 2, 1, 3), Ok(2));
        assert_eq!(expander.find_breakpoints(&lines2, 6, -1, 2), Ok(4));
        assert!(WindowExpander::new("py").is_err());
    }
}
