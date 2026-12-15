//! Facade for the Python library `python-dotenv` 1.2.2, as CodeWiki uses it: `load_dotenv()` at program
//! start and `dotenv_values(path)`. A translation of `dotenv/main.py` (the load path) and
//! `dotenv/variables.py`; the scanner of `dotenv/parser.py` is in `parser`. Std only.

mod parser;

use std::path::{Path, PathBuf};

use crate::py::exceptions::{downcast, AnyError, BuiltinError, OsError, OsErrorClass, PyException};
use crate::py::logging::Logger;
use crate::py::text::Errors;

/// `logging.getLogger("dotenv.main")`
static LOGGER: Logger = Logger::new("dotenv.main");

/// The words of PYTHON_DOTENV_DISABLED that switch loading off (after case folding).
const DISABLED_WORDS: [&str; 5] = ["1", "true", "t", "yes", "y"];

/// `load_dotenv()` with no argument: searches from the folder of the running program.
pub fn load_dotenv() -> Result<bool, DotenvError> {
    if load_dotenv_disabled() {
        log_disabled();
        return Ok(false);
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(_) => return Ok(false),
    };
    let Some(dir) = exe.parent() else {
        return Ok(false);
    };
    match find_dotenv(dir, ".env") {
        Some(path) => set_as_environment_variables(read_values(&path, false)?),
        None => Ok(false),
    }
}

/// `load_dotenv(dotenv_path)`: sets each name of the file that is not yet in the environment.
pub fn load_dotenv_file(path: &Path) -> Result<bool, DotenvError> {
    if load_dotenv_disabled() {
        log_disabled();
        return Ok(false);
    }
    set_as_environment_variables(read_values(path, false)?)
}

/// `find_dotenv(filename)` with the start folder given by the caller.
pub fn find_dotenv(start_dir: &Path, filename: &str) -> Option<PathBuf> {
    let meta = std::fs::metadata(crate::py::env::absolute(start_dir)).ok()?;
    let mut start = crate::py::path::to_text(start_dir);
    if meta.is_file() {
        start = crate::py::path::dirname(&start);
    }
    let mut current = crate::py::path::abspath(&start);
    loop {
        let candidate = crate::py::path::join(&current, &[filename]);
        let candidate = crate::py::path::from_text(&candidate);
        if is_file_or_fifo(&candidate) {
            return Some(candidate);
        }
        let parent = crate::py::path::abspath(&crate::py::path::join(&current, &[".."]));
        if parent == current {
            return None;
        }
        current = parent;
    }
}

/// `dotenv_values(path)`: the pairs of the file in file order.
pub fn dotenv_values(path: &Path) -> Result<DotenvValues, DotenvError> {
    Ok(DotenvValues {
        pairs: read_values(path, true)?,
    })
}

/// The dict `dotenv_values` returns: the pairs in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DotenvValues {
    pairs: Vec<(String, Option<String>)>,
}

impl DotenvValues {
    fn find(&self, key: &str) -> Option<&(String, Option<String>)> {
        self.pairs.iter().find(|(k, _)| k == key)
    }

    /// `env.get(key)`
    pub fn get(&self, key: &str) -> Option<&str> {
        self.find(key).and_then(|(_, v)| v.as_deref())
    }
    /// `env[key]`
    pub fn item(&self, key: &str) -> Result<Option<&str>, BuiltinError> {
        match self.find(key) {
            Some((_, v)) => Ok(v.as_deref()),
            None => Err(BuiltinError::KeyError(key.to_string())),
        }
    }
    /// `key in env`
    pub fn contains_key(&self, key: &str) -> bool {
        self.find(key).is_some()
    }
    /// `env.items()`, in file order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, Option<&str>)> + '_ {
        self.pairs.iter().map(|(k, v)| (k.as_str(), v.as_deref()))
    }
    /// The same pairs as a slice.
    pub fn pairs(&self) -> &[(String, Option<String>)] {
        &self.pairs
    }
    /// `len(env)`
    pub fn len(&self) -> usize {
        self.pairs.len()
    }
    /// `not env`
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

/// Any failure of a call of this module: the built-in exception it holds.
#[derive(Debug, Clone, PartialEq)]
pub enum DotenvError {
    /// `open()` or `read()` failed.
    Os(OsError),
    /// `UnicodeDecodeError` or `ValueError`.
    Builtin(BuiltinError),
}

impl From<OsError> for DotenvError {
    fn from(e: OsError) -> Self {
        DotenvError::Os(e)
    }
}

impl From<BuiltinError> for DotenvError {
    fn from(e: BuiltinError) -> Self {
        DotenvError::Builtin(e)
    }
}

impl From<AnyError> for DotenvError {
    fn from(e: AnyError) -> Self {
        if let Some(os) = downcast::<OsError>(&e) {
            DotenvError::Os(os.clone())
        } else if let Some(builtin) = downcast::<BuiltinError>(&e) {
            DotenvError::Builtin(builtin.clone())
        } else {
            DotenvError::Builtin(BuiltinError::Exception(e.to_string()))
        }
    }
}

impl std::fmt::Display for DotenvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DotenvError::Os(e) => e.fmt(f),
            DotenvError::Builtin(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for DotenvError {}

impl PyException for DotenvError {
    fn class_name(&self) -> &str {
        match self {
            DotenvError::Os(e) => e.class_name(),
            DotenvError::Builtin(e) => e.class_name(),
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

// ---- main.py

/// main._load_dotenv_disabled: the value, case folded, is one of the five words (no trimming).
fn load_dotenv_disabled() -> bool {
    match crate::py::env::var("PYTHON_DOTENV_DISABLED") {
        // U+017F (long s) is the one char outside ASCII whose casefold gives one of the words' letters.
        Some(value) => {
            let folded = value.replace('\u{17f}', "s");
            DISABLED_WORDS
                .iter()
                .any(|w| folded.eq_ignore_ascii_case(w))
        }
        None => false,
    }
}

fn log_disabled() {
    LOGGER.debug(
        "python-dotenv: .env loading disabled by PYTHON_DOTENV_DISABLED environment variable",
    );
}

/// main._is_file_or_fifo: a regular file or a FIFO, links followed; any error is false.
fn is_file_or_fifo(path: &Path) -> bool {
    match std::fs::metadata(crate::py::env::absolute(path)) {
        Ok(meta) => meta.is_file() || is_fifo(&meta),
        Err(_) => false,
    }
}

#[cfg(unix)]
fn is_fifo(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    meta.file_type().is_fifo()
}

#[cfg(not(unix))]
fn is_fifo(_meta: &std::fs::Metadata) -> bool {
    false
}

/// DotEnv._get_stream + DotEnv.parse + with_warn_for_invalid_lines + DotEnv.dict: read the file,
/// parse it, warn for each bad statement, resolve the variables.
fn read_values(path: &Path, file_wins: bool) -> Result<Vec<(String, Option<String>)>, DotenvError> {
    let text = if path.as_os_str().is_empty() || !is_file_or_fifo(path) {
        String::new()
    } else {
        crate::py::fs::read_text(path, Errors::Strict)?
    };
    let mut raw = Vec::new();
    for binding in parser::parse_stream(&text) {
        if binding.error {
            LOGGER.warning(&format!(
                "python-dotenv could not parse statement starting at line {}",
                binding.line
            ));
        }
        if let Some(key) = binding.key {
            raw.push((key, binding.value));
        }
    }
    Ok(resolve_variables(raw, file_wins))
}

/// `name in os.environ`: a name the system cannot hold is in no environment.
fn env_var(name: &str) -> Option<String> {
    if name.is_empty() || name.contains('=') || name.contains('\0') {
        return None;
    }
    crate::py::env::var(name)
}

/// main.resolve_variables: `file_wins` is `override=True` (dotenv_values), false is load_dotenv's.
/// A key given twice keeps the place of the first and takes the new value.
fn resolve_variables(
    raw: Vec<(String, Option<String>)>,
    file_wins: bool,
) -> Vec<(String, Option<String>)> {
    let mut done: Vec<(String, Option<String>)> = Vec::new();
    for (name, value) in raw {
        let result = value.map(|value| {
            parse_variables(&value)
                .into_iter()
                .map(|atom| match atom {
                    Atom::Literal(text) => text,
                    Atom::Variable { name, default } => {
                        let in_file = || {
                            done.iter()
                                .find(|(k, _)| *k == name)
                                .map(|(_, v)| v.clone())
                        };
                        // The dict both lookups read: Some(None) is a name with no value.
                        let found: Option<Option<String>> = if file_wins {
                            in_file().or_else(|| env_var(&name).map(Some))
                        } else {
                            env_var(&name).map(Some).or_else(in_file)
                        };
                        match found {
                            Some(v) => v.unwrap_or_default(),
                            None => default.unwrap_or_default(),
                        }
                    }
                })
                .collect::<String>()
        });
        match done.iter_mut().find(|(k, _)| *k == name) {
            Some(slot) => slot.1 = result,
            None => done.push((name, result)),
        }
    }
    done
}

/// DotEnv.set_as_environment_variables with override=False.
fn set_as_environment_variables(pairs: Vec<(String, Option<String>)>) -> Result<bool, DotenvError> {
    if pairs.is_empty() {
        return Ok(false);
    }
    for (name, value) in pairs {
        if env_var(&name).is_some() {
            continue;
        }
        if let Some(value) = value {
            check_putenv(&name, &value)?;
            crate::py::env::set(&name, &value);
        }
    }
    Ok(true)
}

/// What `os.environ[name] = value` raises before the system is asked, in CPython's order.
fn check_putenv(name: &str, value: &str) -> Result<(), DotenvError> {
    if name.contains('\0') || value.contains('\0') {
        return Err(BuiltinError::ValueError("embedded null byte".to_string()).into());
    }
    if name.contains('=') {
        return Err(
            BuiltinError::ValueError("illegal environment variable name".to_string()).into(),
        );
    }
    if name.is_empty() {
        return Err(OsError {
            class: OsErrorClass::OSError,
            errno: Some(22),
            strerror: "Invalid argument".to_string(),
            filename: None,
            filename2: None,
        }
        .into());
    }
    Ok(())
}

// ---- variables.py

/// variables.Atom
#[derive(Debug, Clone, PartialEq, Eq)]
enum Atom {
    Literal(String),
    Variable {
        name: String,
        default: Option<String>,
    },
}

/// variables.parse_variables: `finditer` of `\$\{([^}:]*)(?::-([^}]*))?\}` over the value.
fn parse_variables(value: &str) -> Vec<Atom> {
    let chars: Vec<char> = value.chars().collect();
    let mut atoms = Vec::new();
    let mut cursor = 0;
    let mut i = 0;
    while i < chars.len() {
        match match_variable(&chars, i) {
            Some((end, name, default)) => {
                if i > cursor {
                    atoms.push(Atom::Literal(chars[cursor..i].iter().collect()));
                }
                atoms.push(Atom::Variable { name, default });
                cursor = end;
                i = end;
            }
            None => i += 1,
        }
    }
    if cursor < chars.len() {
        atoms.push(Atom::Literal(chars[cursor..].iter().collect()));
    }
    atoms
}

/// One match of `_posix_variable` at `start`: its end, the name and the default.
fn match_variable(chars: &[char], start: usize) -> Option<(usize, String, Option<String>)> {
    if chars.get(start) != Some(&'$') || chars.get(start + 1) != Some(&'{') {
        return None;
    }
    let name_start = start + 2;
    let mut i = name_start;
    while i < chars.len() && chars[i] != '}' && chars[i] != ':' {
        i += 1;
    }
    let name: String = chars[name_start..i].iter().collect();
    match chars.get(i) {
        Some('}') => Some((i + 1, name, None)),
        Some(':') if chars.get(i + 1) == Some(&'-') => {
            let default_start = i + 2;
            let close = default_start + chars[default_start..].iter().position(|&c| c == '}')?;
            let default: String = chars[default_start..close].iter().collect();
            Some((close + 1, name, Some(default)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::logging::{capture, Capture, DEBUG};

    /// A folder of `py::fs::mkdtemp`, removed at the drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(crate::py::fs::mkdtemp("dotenv-test-").expect("mkdtemp"))
        }
        fn file(&self, rel: &str, data: &[u8]) -> PathBuf {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create folders");
            }
            crate::py::fs::write_bytes(&path, data).expect("write file");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.0, true);
        }
    }

    /// The environment of probes p1 and p2.
    fn probe_env() -> crate::py::env::EnvGuard {
        let guard = crate::py::env::isolate();
        for (name, _) in crate::py::env::vars() {
            if name.starts_with("PROBE") || name == "PYTHON_DOTENV_DISABLED" {
                crate::py::env::remove(&name);
            }
        }
        crate::py::env::set("PROBE_SET", "from-env");
        crate::py::env::set("PROBE_EMPTY", "");
        guard
    }

    /// The records of `dotenv.main` as the probes print them: `LEVEL:name:message`.
    fn logged(cap: &Capture) -> Vec<String> {
        cap.records()
            .into_iter()
            .filter(|r| r.name == "dotenv.main")
            .map(|r| format!("{}:{}:{}", r.levelname, r.name, r.message))
            .collect()
    }

    fn warning(line: usize) -> String {
        format!(
            "WARNING:dotenv.main:python-dotenv could not parse statement starting at line {line}"
        )
    }

    fn owned(pairs: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
            .collect()
    }

    fn values_of(dir: &TempDir, text: &str) -> Vec<(String, Option<String>)> {
        let path = dir.file(".env", text.as_bytes());
        dotenv_values(&path)
            .expect("dotenv_values")
            .pairs()
            .to_vec()
    }
    /// Probe p1 (recorded on python-dotenv): text, pairs, lines of the warnings logged.
    #[allow(clippy::type_complexity)]
    const P1: &[(&str, &str, &[(&str, Option<&str>)], &[usize])] = &[
        ("smoke_env", "BASE_URL=https://api.example.com/v1\nAPI_KEY=sk-test-123\nMAIN_MODEL=gpt-4o-mini\nFALLBACK_MODEL=gpt-4o\n", &[("BASE_URL", Some("https://api.example.com/v1")), ("API_KEY", Some("sk-test-123")), ("MAIN_MODEL", Some("gpt-4o-mini")), ("FALLBACK_MODEL", Some("gpt-4o"))], &[]),
        ("smoke_env_missing_and_empty", "BASE_URL=\nAPI_KEY\nMAIN_MODEL=''\n", &[("BASE_URL", Some("")), ("API_KEY", None), ("MAIN_MODEL", Some(""))], &[]),
        ("config_py_names", "MAIN_MODEL=claude-sonnet-4\nFALLBACK_MODEL_1=glm-4p5\nCLUSTER_MODEL=${MAIN_MODEL}\nLLM_BASE_URL=http://0.0.0.0:4000/\nLLM_API_KEY=sk-1234\n", &[("MAIN_MODEL", Some("claude-sonnet-4")), ("FALLBACK_MODEL_1", Some("glm-4p5")), ("CLUSTER_MODEL", Some("claude-sonnet-4")), ("LLM_BASE_URL", Some("http://0.0.0.0:4000/")), ("LLM_API_KEY", Some("sk-1234"))], &[]),
        ("empty_file", "", &[], &[]),
        ("only_comments_and_blanks", "# a comment\n\n   \n# another\n", &[], &[]),
        ("no_final_newline", "A=1\nB=2", &[("A", Some("1")), ("B", Some("2"))], &[]),
        ("spaces_around_equal", "A = 1\nB= 2\nC =3\n  D=4  \n", &[("A", Some("1")), ("B", Some("2")), ("C", Some("3")), ("D", Some("4"))], &[]),
        ("tabs_around_equal", "A\t=\t1\t\n", &[("A", Some("1"))], &[]),
        ("export_prefix", "export A=1\nexport   B=2\nexport=3\nexportC=4\nexport D\n", &[("A", Some("1")), ("B", Some("2")), ("export", Some("3")), ("exportC", Some("4")), ("D", None)], &[]),
        ("inline_comment_unquoted", "A=1 # note\nB=1# not a comment\nC=#x\nD= # only comment\nE=a b  #c #d\n", &[("A", Some("1")), ("B", Some("1# not a comment")), ("C", Some("#x")), ("D", Some("# only comment")), ("E", Some("a b"))], &[]),
        ("inline_comment_quoted", "A='1 # kept' # note\nB=\"2 # kept\"   # note\nC='x'#tight\n", &[("A", Some("1 # kept")), ("B", Some("2 # kept")), ("C", Some("x"))], &[]),
        ("hash_in_url", "URL=http://host/path#frag\nURL2=http://host/path #frag\n", &[("URL", Some("http://host/path#frag")), ("URL2", Some("http://host/path"))], &[]),
        ("value_with_equal_signs", "A=b=c\nTOKEN=abc==\n", &[("A", Some("b=c")), ("TOKEN", Some("abc=="))], &[]),
        ("empty_values", "A=\nB=''\nC=\"\"\nD=   \n", &[("A", Some("")), ("B", Some("")), ("C", Some("")), ("D", Some(""))], &[]),
        ("key_without_value", "A\nB \nC=1\n", &[("A", None), ("B", None), ("C", Some("1"))], &[]),
        ("single_quotes", "A='it''s'\nB='a\\'b'\nC='a\\nb'\nD='a\\\\b'\nE='a\"b'\n", &[("B", Some("a'b")), ("C", Some("a\\nb")), ("D", Some("a\\b")), ("E", Some("a\"b"))], &[1]),
        ("double_quotes", "A=\"a\\nb\"\nB=\"a\\\"b\"\nC=\"a\\tb\\\\c\"\nD=\"a'b\"\nE=\"\\a\\b\\f\\r\\v\"\nF=\"\\x41\\u0041\\d\\$\"\n", &[("A", Some("a\nb")), ("B", Some("a\"b")), ("C", Some("a\tb\\c")), ("D", Some("a'b")), ("E", Some("\u{7}\u{8}\u{c}\r\u{b}")), ("F", Some("\\x41\\u0041\\d\\$"))], &[]),
        ("quote_inside_unquoted", "A=a'b'c\nB=a\"b\"c\nC=it's\n", &[("A", Some("a'b'c")), ("B", Some("a\"b\"c")), ("C", Some("it's"))], &[]),
        ("quoted_then_text", "A='a'b\nB=2\n", &[("B", Some("2"))], &[1]),
        ("unclosed_quote", "A='abc\nB=2\n", &[("B", Some("2"))], &[1]),
        ("unclosed_double_quote_eats_lines", "A=\"abc\nB=2\nC=\"3\"\nD=4\n", &[("D", Some("4"))], &[1]),
        ("multiline_double", "A=\"line1\nline2\"\nB=2\n", &[("A", Some("line1\nline2")), ("B", Some("2"))], &[]),
        ("multiline_single", "A='line1\nline2'\nB=2\n", &[("A", Some("line1\nline2")), ("B", Some("2"))], &[]),
        ("single_quote_ends_with_backslash", "A='a\\'\nB=2\n", &[("A", Some("a\\")), ("B", Some("2"))], &[]),
        ("single_escaped_quote_then_no_close", "A='a\\'b\nB=2\n", &[("B", Some("2"))], &[1]),
        ("single_escaped_quote_close_on_next_line", "A='x\\'y\nB='z'\nC=3\n", &[("C", Some("3"))], &[1]),
        ("double_quote_ends_with_backslash", "A=\"a\\\"\nB=2\n", &[("A", Some("a\\")), ("B", Some("2"))], &[]),
        ("double_escaped_quote_then_no_close", "A=\"a\\\"b\nB=2\n", &[("B", Some("2"))], &[1]),
        ("double_backslash_before_close", "A=\"a\\\\\"\nB='b\\\\'\n", &[("A", Some("a\\")), ("B", Some("b\\"))], &[]),
        ("quoted_value_then_spaces_and_comment", "A='a'   \nB=\"b\"\t# c\nC='c' d\n", &[("A", Some("a")), ("B", Some("b"))], &[3]),
        ("space_before_quoted_value", "A= 'a b' \nB=  \"c d\"\n", &[("A", Some("a b")), ("B", Some("c d"))], &[]),
        ("quoted_key_over_two_lines", "'A\nB'=1\nC=2\n", &[("A\nB", Some("1")), ("C", Some("2"))], &[]),
        ("quoted_keys", "'A B'=1\n'C=D'=2\n\"E\"=3\n''=4\n", &[("A B", Some("1")), ("C=D", Some("2")), ("\"E\"", Some("3"))], &[4]),
        ("odd_keys", "A.B=1\nA-B=2\n1A=3\nA B=4\nkey:x=5\n", &[("A.B", Some("1")), ("A-B", Some("2")), ("1A", Some("3")), ("key:x", Some("5"))], &[4]),
        ("bad_lines", "A=1\n=novalue\nB=2\n???\nC=3\n", &[("A", Some("1")), ("B", Some("2")), ("???", None), ("C", Some("3"))], &[2]),
        ("bad_line_after_blank_lines", "A=1\n\n\n=bad\nB=2\n", &[("A", Some("1")), ("B", Some("2"))], &[2]),
        ("bad_last_line_no_newline", "A=1\n=bad", &[("A", Some("1"))], &[2]),
        ("only_equal", "=\n", &[], &[1]),
        ("yaml_like", "key: value\nother: 2\n", &[], &[1, 2]),
        ("shell_like", "set -e\nA=1\n. ./other.env\nB=2\n", &[("A", Some("1")), ("B", Some("2"))], &[1, 3]),
        ("duplicate_key", "A=1\nB=2\nA=3\n", &[("A", Some("3")), ("B", Some("2"))], &[]),
        ("crlf", "A=1\r\nB=two words\r\nC=\"x\r\ny\"\r\n", &[("A", Some("1")), ("B", Some("two words")), ("C", Some("x\ny"))], &[]),
        ("lone_cr", "A=1\rB=2\r", &[("A", Some("1")), ("B", Some("2"))], &[]),
        ("cr_inside_value", "A=one\rtwo\nB=2\n", &[("A", Some("one")), ("two", None), ("B", Some("2"))], &[]),
        ("form_feed_and_vtab", "A=1\u{b}\nB=2\u{c}\n\u{c}C=3\nD\u{b}=4\n", &[("A", Some("1")), ("B", Some("2")), ("C", Some("3")), ("D", Some("4"))], &[]),
        ("nbsp_and_unicode_spaces", "A=1\u{a0}\nB\u{a0}=2\nC=\u{3000}3\u{3000}\nD=a\u{2028}b\n", &[("A", Some("1")), ("B", Some("2")), ("C", Some("3")), ("D", Some("a\u{2028}b"))], &[]),
        ("info_separators", "A=1\u{1f}\nB\u{1c}=2\nC=a\u{1d}b\n", &[("A", Some("1")), ("B", Some("2")), ("C", Some("a\u{1d}b"))], &[]),
        ("nul_char", "A=a\u{0}b\n", &[("A", Some("a\u{0}b"))], &[]),
        ("unicode", "NAME=Nguyễn\nEMOJI=\"☃ snow\"\nKLÉ=v\n", &[("NAME", Some("Nguyễn")), ("EMOJI", Some("☃ snow")), ("KLÉ", Some("v"))], &[]),
        ("bom", "\u{feff}A=1\nB=2\n", &[("\u{feff}A", Some("1")), ("B", Some("2"))], &[]),
        ("interp_basic", "A=1\nB=${A}2\nC=${B}${A}\n", &[("A", Some("1")), ("B", Some("12")), ("C", Some("121"))], &[]),
        ("interp_env", "A=${PROBE_SET}\nB=${PROBE_EMPTY}x\nC=${PROBE_UNSET}x\n", &[("A", Some("from-env")), ("B", Some("x")), ("C", Some("x"))], &[]),
        ("interp_file_wins_over_env", "PROBE_SET=from-file\nA=${PROBE_SET}\n", &[("PROBE_SET", Some("from-file")), ("A", Some("from-file"))], &[]),
        ("interp_before_definition", "A=${B}\nB=2\nC=${B}\n", &[("A", Some("")), ("B", Some("2")), ("C", Some("2"))], &[]),
        ("interp_default", "A=${PROBE_UNSET:-dflt}\nB=${PROBE_SET:-dflt}\nC=${PROBE_EMPTY:-dflt}\nD=${PROBE_UNSET:-}\nE=${PROBE_UNSET:-a b:-c}\n", &[("A", Some("dflt")), ("B", Some("from-env")), ("C", Some("")), ("D", Some("")), ("E", Some("a b:-c"))], &[]),
        ("interp_not_a_variable", "A=$PROBE_SET\nB=$(PROBE_SET)\nC=${PROBE_SET\nD=${PROBE_SET:x}\nE=$${PROBE_SET}\nF=${}\nG=${:-d}\n", &[("A", Some("$PROBE_SET")), ("B", Some("$(PROBE_SET)")), ("C", Some("${PROBE_SET")), ("D", Some("${PROBE_SET:x}")), ("E", Some("$from-env")), ("F", Some("")), ("G", Some("d"))], &[]),
        ("interp_nested", "A=${PROBE_UNSET:-${PROBE_SET}}\nB=${A:${PROBE_SET}}\n", &[("A", Some("${PROBE_SET}")), ("B", Some("${A:from-env}"))], &[]),
        ("interp_in_quotes", "A='${PROBE_SET}'\nB=\"${PROBE_SET}\"\nC=\"\\${PROBE_SET}\"\n", &[("A", Some("from-env")), ("B", Some("from-env")), ("C", Some("\\from-env"))], &[]),
        ("interp_key_without_value", "A\nB=${A}x\nC=${A:-d}x\n", &[("A", None), ("B", Some("x")), ("C", Some("x"))], &[]),
        ("interp_self", "A=${A}x\nPROBE_SET=${PROBE_SET}+more\n", &[("A", Some("x")), ("PROBE_SET", Some("from-env+more"))], &[]),
        ("interp_over_two_lines", "A=\"${PROBE_\nSET}\"\nB=\"${PROBE_UNSET:-two\nlines}\"\n", &[("A", Some("")), ("B", Some("two\nlines"))], &[]),
        ("interp_many_in_one_value", "A=${PROBE_SET}/${PROBE_UNSET:-x}/${PROBE_SET}$\n", &[("A", Some("from-env/x/from-env$"))], &[]),
        ("interp_name_is_case_sensitive", "A=${probe_set}|${Probe_Set:-d}\n", &[("A", Some("|d"))], &[]),
        ("interp_name_with_spaces", "A=${ PROBE_SET }\nB=${PROBE_SET }\n", &[("A", Some("")), ("B", Some(""))], &[]),
    ];

    #[test]
    fn probe_p1_all_cases() {
        let _env = probe_env();
        let dir = TempDir::new();
        for (case, text, pairs, lines) in P1 {
            let cap = capture();
            let got = values_of(&dir, text);
            assert_eq!(got, owned(pairs), "case {case}");
            let want: Vec<String> = lines.iter().map(|l| warning(*l)).collect();
            assert_eq!(logged(&cap), want, "case {case}");
        }
    }

    #[test]
    fn interpolation_patterns() {
        let atoms = parse_variables("a${B}c${D:-e}$${F}${G:x}${H:-${I}}");
        assert_eq!(
            atoms,
            vec![
                Atom::Literal("a".into()),
                Atom::Variable {
                    name: "B".into(),
                    default: None
                },
                Atom::Literal("c".into()),
                Atom::Variable {
                    name: "D".into(),
                    default: Some("e".into())
                },
                Atom::Literal("$".into()),
                Atom::Variable {
                    name: "F".into(),
                    default: None
                },
                Atom::Literal("${G:x}".into()),
                Atom::Variable {
                    name: "H".into(),
                    default: Some("${I".into())
                },
                Atom::Literal("}".into()),
            ]
        );
        assert_eq!(parse_variables(""), vec![]);
        assert_eq!(parse_variables("${"), vec![Atom::Literal("${".into())]);
        assert_eq!(
            parse_variables("${}"),
            vec![Atom::Variable {
                name: String::new(),
                default: None
            }]
        );
        assert_eq!(
            parse_variables("${:-d}"),
            vec![Atom::Variable {
                name: String::new(),
                default: Some("d".into())
            }]
        );
        assert_eq!(
            parse_variables("${A:-b"),
            vec![Atom::Literal("${A:-b".into())]
        );
        assert_eq!(
            parse_variables("${A${B}"),
            vec![Atom::Variable {
                name: "A${B".into(),
                default: None
            }]
        );

        let _env = probe_env();
        let dir = TempDir::new();
        assert_eq!(
            values_of(&dir, "A=${PROBE_UNSET:-dflt}\nB=${PROBE_SET:-dflt}\nC=${PROBE_EMPTY:-dflt}\nD=${PROBE_UNSET:-}\n"),
            owned(&[("A", Some("dflt")), ("B", Some("from-env")), ("C", Some("")), ("D", Some(""))])
        );
        assert_eq!(
            values_of(&dir, "A\nB=${A}x\nC=${A:-d}x\nD=${D}y\nE=${ PROBE_SET }\n"),
            owned(&[
                ("A", None),
                ("B", Some("x")),
                ("C", Some("x")),
                ("D", Some("y")),
                ("E", Some(""))
            ])
        );
    }

    #[test]
    fn values_file_wins_over_environment() {
        let _env = probe_env();
        let dir = TempDir::new();
        let text = "PROBE_SET=from-file\nA=${PROBE_SET}\nB=${PROBE_EMPTY}x\n";
        let path = dir.file("v.env", text.as_bytes());
        let values = dotenv_values(&path).expect("values");
        assert_eq!(values.get("A"), Some("from-file"));
        assert_eq!(values.get("B"), Some("x"));
        // the environment is not changed
        assert_eq!(
            crate::py::env::var("PROBE_SET").as_deref(),
            Some("from-env")
        );
        assert_eq!(crate::py::env::var("A"), None);
        // the same file loaded: the environment wins
        let loaded = dir.file("l.env", b"PROBE_SET=from-file\nPROBE_A=${PROBE_SET}\n");
        assert_eq!(load_dotenv_file(&loaded), Ok(true));
        assert_eq!(crate::py::env::var("PROBE_A").as_deref(), Some("from-env"));
        assert_eq!(
            crate::py::env::var("PROBE_SET").as_deref(),
            Some("from-env")
        );

        // the dict surface
        let values = dotenv_values(&dir.file("d.env", b"A=1\nB\nA=3\nC=\n")).expect("values");
        assert_eq!(values.len(), 3);
        assert!(!values.is_empty());
        assert_eq!(values.get("A"), Some("3"));
        assert_eq!(values.get("B"), None);
        assert_eq!(values.item("B"), Ok(None));
        assert_eq!(values.item("C"), Ok(Some("")));
        assert_eq!(values.item("Z"), Err(BuiltinError::KeyError("Z".into())));
        assert!(values.contains_key("B"));
        assert!(!values.contains_key("Z"));
        let items: Vec<(&str, Option<&str>)> = values.iter().collect();
        assert_eq!(items, vec![("A", Some("3")), ("B", None), ("C", Some(""))]);
        assert_eq!(
            values.pairs(),
            owned(&[("A", Some("3")), ("B", None), ("C", Some(""))]).as_slice()
        );
    }

    #[test]
    fn values_of_a_path_that_is_no_file() {
        let _env = probe_env();
        let dir = TempDir::new();
        let cap = capture();
        assert!(dotenv_values(&dir.0.join("missing.env"))
            .expect("missing")
            .is_empty());
        assert!(dotenv_values(&dir.0).expect("folder").is_empty());
        assert!(dotenv_values(Path::new("")).expect("empty path").is_empty());
        assert_eq!(load_dotenv_file(&dir.0.join("missing.env")), Ok(false));
        assert_eq!(load_dotenv_file(&dir.0), Ok(false));
        assert_eq!(load_dotenv_file(Path::new("")), Ok(false));
        assert!(logged(&cap).is_empty());
        // a link to a file is read
        #[cfg(unix)]
        {
            let target = dir.file(
                "real.env",
                b"BASE_URL=http://localhost:4000/v1\nAPI_KEY=sk-x\n",
            );
            let link = dir.0.join("link.env");
            std::os::unix::fs::symlink(&target, &link).expect("symlink");
            let values = dotenv_values(&link).expect("link");
            assert_eq!(values.get("API_KEY"), Some("sk-x"));
        }
    }

    #[test]
    fn load_sets_only_missing_names() {
        let _env = probe_env();
        let dir = TempDir::new();
        let path = dir.file(
            "a.env",
            b"PROBE_SET=from-file\nPROBE_EMPTY=from-file\nPROBE_A=1\nPROBE_B=two words\nPROBE_C\nPROBE_D=\nPROBE_A=2\n'PROBE Q'=1\nPROBE_E=Nguy\xe1\xbb\x85n \xe2\x98\x83\n",
        );
        assert_eq!(load_dotenv_file(&path), Ok(true));
        let env = |n: &str| crate::py::env::var(n);
        assert_eq!(env("PROBE_SET").as_deref(), Some("from-env"));
        assert_eq!(env("PROBE_EMPTY").as_deref(), Some(""));
        assert_eq!(env("PROBE_A").as_deref(), Some("2"));
        assert_eq!(env("PROBE_B").as_deref(), Some("two words"));
        assert_eq!(env("PROBE_C"), None);
        assert_eq!(env("PROBE_D").as_deref(), Some(""));
        assert_eq!(env("PROBE Q").as_deref(), Some("1"));
        assert_eq!(env("PROBE_E").as_deref(), Some("Nguy\u{1ec5}n \u{2603}"));

        // all names exist: still true; loaded again after a change: the change stays
        crate::py::env::set("PROBE_A", "changed-by-program");
        assert_eq!(load_dotenv_file(&path), Ok(true));
        assert_eq!(env("PROBE_A").as_deref(), Some("changed-by-program"));

        // no pair: false
        for text in ["", "# nothing\n\n", "=x\n"] {
            let p = dir.file("none.env", text.as_bytes());
            assert_eq!(load_dotenv_file(&p), Ok(false), "text {text:?}");
        }
        // only a key with no value: true, nothing set
        let p = dir.file("k.env", b"PROBE_K\n");
        assert_eq!(load_dotenv_file(&p), Ok(true));
        assert_eq!(env("PROBE_K"), None);
        // the environment first, then the names above in the file, then the default
        let p = dir.file(
            "i.env",
            b"PROBE_F=${PROBE_G}\nPROBE_G=2\nPROBE_H=${PROBE_G}3\nPROBE_I=[${PROBE_UNSET:-dflt}]\n",
        );
        assert_eq!(load_dotenv_file(&p), Ok(true));
        assert_eq!(env("PROBE_F").as_deref(), Some(""));
        assert_eq!(env("PROBE_H").as_deref(), Some("23"));
        assert_eq!(env("PROBE_I").as_deref(), Some("[dflt]"));
    }

    #[test]
    fn load_disabled_switch() {
        let dir = TempDir::new();
        let path = dir.file("s.env", b"PROBE_A=1\n");
        let disabled = "DEBUG:dotenv.main:python-dotenv: .env loading disabled by PYTHON_DOTENV_DISABLED environment variable";
        for (value, off) in [
            ("1", true),
            ("TRUE", true),
            ("t", true),
            ("Yes", true),
            ("y", true),
            ("Y\u{17f}", false),
            ("ye\u{17f}", true),
            ("on", false),
            ("0", false),
            ("", false),
            (" 1", false),
        ] {
            let _env = probe_env();
            crate::py::env::set("PYTHON_DOTENV_DISABLED", value);
            let cap = capture();
            cap.set_level(DEBUG, "dotenv.main");
            assert_eq!(load_dotenv_file(&path), Ok(!off), "value {value:?}");
            assert_eq!(
                crate::py::env::var("PROBE_A").is_some(),
                !off,
                "value {value:?}"
            );
            let want: Vec<String> = if off {
                vec![disabled.to_string()]
            } else {
                vec![]
            };
            assert_eq!(logged(&cap), want, "value {value:?}");
            // dotenv_values does not read the switch
            assert_eq!(
                dotenv_values(&path).expect("values").get("PROBE_A"),
                Some("1")
            );
        }
        // the switch inside the file does nothing
        let _env = probe_env();
        let p = dir.file("in.env", b"PYTHON_DOTENV_DISABLED=1\nPROBE_A=1\n");
        assert_eq!(load_dotenv_file(&p), Ok(true));
        assert_eq!(crate::py::env::var("PROBE_A").as_deref(), Some("1"));
    }

    #[test]
    fn load_refuses_bad_names_and_values() {
        let dir = TempDir::new();
        {
            let _env = probe_env();
            let p = dir.file("eq.env", b"PROBE_A=1\n'PROBE_Q=x'=2\nPROBE_B=3\n");
            let err = load_dotenv_file(&p).expect_err("bad name");
            assert_eq!(
                err,
                DotenvError::Builtin(BuiltinError::ValueError(
                    "illegal environment variable name".into()
                ))
            );
            assert_eq!(crate::py::env::var("PROBE_A").as_deref(), Some("1"));
            assert_eq!(crate::py::env::var("PROBE_B"), None);
        }
        {
            let _env = probe_env();
            let p = dir.file("nul.env", b"PROBE_A=1\nPROBE_N=a\x00b\nPROBE_B=3\n");
            let err = load_dotenv_file(&p).expect_err("nul");
            assert_eq!(
                err,
                DotenvError::Builtin(BuiltinError::ValueError("embedded null byte".into()))
            );
            assert_eq!(crate::py::env::var("PROBE_A").as_deref(), Some("1"));
            assert_eq!(crate::py::env::var("PROBE_B"), None);
        }
        // the checks in CPython's order
        assert_eq!(
            check_putenv("A=\u{0}", "x"),
            Err(DotenvError::Builtin(BuiltinError::ValueError(
                "embedded null byte".into()
            )))
        );
        let empty = check_putenv("", "x").expect_err("empty name");
        assert_eq!(empty.to_string(), "[Errno 22] Invalid argument");
        assert_eq!(empty.class_name(), "OSError");
        assert_eq!(check_putenv("A B", "x"), Ok(()));
    }

    #[test]
    fn bad_statements_are_logged_on_dotenv_main() {
        let _env = probe_env();
        let dir = TempDir::new();
        let p = dir.file("bad.env", b"=x\nPROBE_A=1\n???\n\n\nkey: v\nPROBE_B=2\n");
        let cap = capture();
        assert_eq!(load_dotenv_file(&p), Ok(true));
        assert_eq!(logged(&cap), vec![warning(1), warning(4)]);
        let records = cap.records();
        assert!(records
            .iter()
            .all(|r| r.levelno == crate::py::logging::WARNING));
        assert_eq!(crate::py::env::var("PROBE_A").as_deref(), Some("1"));
        assert_eq!(crate::py::env::var("PROBE_B").as_deref(), Some("2"));
        cap.clear();
        // each bad statement is warned once per call
        let values = dotenv_values(&p).expect("values");
        assert_eq!(values.len(), 3);
        assert_eq!(logged(&cap), vec![warning(1), warning(4)]);
    }

    #[test]
    fn file_not_utf8_is_unicode_decode_error() {
        let _env = probe_env();
        let dir = TempDir::new();
        let p = dir.file("u.env", b"A=caf\xe9\n");
        let err = dotenv_values(&p).expect_err("not utf-8");
        assert_eq!(err.class_name(), "UnicodeDecodeError");
        assert_eq!(
            err.to_string(),
            "'utf-8' codec can't decode byte 0xe9 in position 5: invalid continuation byte"
        );
        let p = dir.file("w.env", b"PROBE_WHERE=caf\xe9\n");
        let err = load_dotenv_file(&p).expect_err("not utf-8");
        assert_eq!(
            crate::py::exceptions::format_exc(&err),
            "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xe9 in position 15: invalid continuation byte"
        );
        assert_eq!(crate::py::env::var("PROBE_WHERE"), None);
        let p = dir.file("x.env", b"\xff\xfeP\x00");
        let err = load_dotenv_file(&p).expect_err("utf-16");
        assert_eq!(
            err.to_string(),
            "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
        );
    }

    #[test]
    fn find_dotenv_walks_up() {
        let dir = TempDir::new();
        let root = dir.0.clone();
        let src = root.join("proj/pkg/src");
        std::fs::create_dir_all(&src).expect("folders");
        let name = ".probe_env";
        assert_eq!(find_dotenv(&src, name), None);
        dir.file(&format!("proj/{name}"), b"PROBE_WHERE=proj\n");
        assert_eq!(find_dotenv(&src, name), Some(root.join("proj").join(name)));
        // a folder with the name is skipped
        std::fs::create_dir_all(root.join("proj/pkg").join(name)).expect("folder");
        assert_eq!(find_dotenv(&src, name), Some(root.join("proj").join(name)));
        // the nearest wins, also when it is empty
        dir.file(&format!("proj/pkg/src/{name}"), b"");
        assert_eq!(find_dotenv(&src, name), Some(src.join(name)));
        // a file as the start stands for its folder
        let file = dir.file("proj/pkg/src/config.py", b"");
        assert_eq!(find_dotenv(&file, name), Some(src.join(name)));
        // no start folder: nothing
        assert_eq!(find_dotenv(&root.join("nope"), name), None);
        #[cfg(unix)]
        {
            // a dangling link is skipped, a link to a file is taken
            let other = root.join("other/deep");
            std::fs::create_dir_all(&other).expect("folders");
            std::os::unix::fs::symlink(root.join("gone"), root.join("other/deep").join(name))
                .expect("link");
            dir.file(&format!("other/{name}"), b"");
            assert_eq!(
                find_dotenv(&other, name),
                Some(root.join("other").join(name))
            );
            std::fs::remove_file(root.join("other").join(name)).expect("remove");
            std::os::unix::fs::symlink(root.join("proj").join(name), root.join("other").join(name))
                .expect("link");
            assert_eq!(
                find_dotenv(&other, name),
                Some(root.join("other").join(name))
            );
            // a folder reached through a link: the walk goes up the path as written
            let elsewhere = root.join("b/parent");
            std::fs::create_dir_all(&elsewhere).expect("folders");
            std::os::unix::fs::symlink(&src, elsewhere.join("link")).expect("link");
            std::fs::remove_file(src.join(name)).expect("remove");
            std::fs::remove_dir(root.join("proj/pkg").join(name)).expect("remove");
            dir.file(&format!("b/{name}"), b"");
            assert_eq!(
                find_dotenv(&elsewhere.join("link"), name),
                Some(root.join("b").join(name))
            );
        }
    }

    #[test]
    fn error_is_a_py_exception() {
        let e: DotenvError = BuiltinError::ValueError("embedded null byte".into()).into();
        assert_eq!(e.class_name(), "ValueError");
        assert_eq!(e.to_string(), "embedded null byte");
        let any: AnyError = Box::new(e.clone());
        assert_eq!(downcast::<DotenvError>(&any), Some(&e));
        assert_eq!(
            crate::py::exceptions::format_exc(any.as_ref()),
            "ValueError: embedded null byte"
        );

        let os = OsError::from_io(
            &std::io::Error::from_raw_os_error(13),
            Some(Path::new("/p/.env")),
        );
        let e: DotenvError = os.clone().into();
        assert_eq!(e, DotenvError::Os(os));
        assert_eq!(e.class_name(), "PermissionError");
        assert_eq!(e.to_string(), "[Errno 13] Permission denied: '/p/.env'");

        // an AnyError of the file reader keeps its class
        let any: AnyError = Box::new(BuiltinError::UnicodeDecodeError("x".into()));
        assert_eq!(
            DotenvError::from(any),
            DotenvError::Builtin(BuiltinError::UnicodeDecodeError("x".into()))
        );
        let any: AnyError = Box::new(OsError::with_message(
            OsErrorClass::FileNotFoundError,
            "gone",
        ));
        assert_eq!(DotenvError::from(any).class_name(), "FileNotFoundError");
    }
}
