//! click's `types.py`: the parameter types in use, the values they give, and Python's `int()` / `float()`.

use super::exceptions::ClickError;
use crate::py;

/// `type=` of an option or argument.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamType {
    /// `type=str`, or no type: metavar TEXT.
    String,
    /// `type=int`: metavar INTEGER.
    Int,
    /// `type=float`: metavar FLOAT.
    Float,
    /// The type of a flag (click.BOOL): metavar BOOLEAN.
    Bool,
    /// `click.IntRange(min=.., max=..)`: metavar `INTEGER RANGE`.
    IntRange { min: Option<i64>, max: Option<i64> },
    /// `click.Choice([..], case_sensitive=..)`: metavar `[a|b|c]`.
    Choice {
        choices: Vec<String>,
        case_sensitive: bool,
    },
    /// `click.Path(file_okay=.., dir_okay=.., path_type=Path when as_path)`, exists=False.
    Path {
        file_okay: bool,
        dir_okay: bool,
        as_path: bool,
    },
}

impl ParamType {
    /// `click.Choice(choices, case_sensitive=case_sensitive)`.
    pub fn choice(choices: &[&str], case_sensitive: bool) -> ParamType {
        ParamType::Choice {
            choices: choices.iter().map(|c| c.to_string()).collect(),
            case_sensitive,
        }
    }

    /// `click.IntRange(min=min)`.
    pub fn int_range_min(min: i64) -> ParamType {
        ParamType::IntRange {
            min: Some(min),
            max: None,
        }
    }

    /// `click.Path()`: file_okay, dir_okay, the text unchanged.
    pub fn path() -> ParamType {
        ParamType::Path {
            file_okay: true,
            dir_okay: true,
            as_path: false,
        }
    }

    /// `type.name`: `text`, `integer`, `float`, `boolean`, `integer range`, `choice`, `path`, `directory`, `file`.
    pub fn name(&self) -> &'static str {
        match self {
            ParamType::String => "text",
            ParamType::Int => "integer",
            ParamType::Float => "float",
            ParamType::Bool => "boolean",
            ParamType::IntRange { .. } => "integer range",
            ParamType::Choice { .. } => "choice",
            ParamType::Path {
                file_okay,
                dir_okay,
                ..
            } => {
                if *file_okay && !*dir_okay {
                    "file"
                } else if *dir_okay && !*file_okay {
                    "directory"
                } else {
                    "path"
                }
            }
        }
    }

    /// `type.convert(value)`: the typed value, or `BadParameter` (no hint) with click's message.
    pub fn convert(&self, value: &str) -> Result<Value, ClickError> {
        match self {
            ParamType::String => Ok(Value::Str(value.to_string())),
            ParamType::Int => match parse_python_int(value) {
                Some(n) => Ok(Value::Int(n)),
                None => Err(fail(format!(
                    "{} is not a valid integer.",
                    py::fmt::repr_str(value)
                ))),
            },
            ParamType::Float => match parse_python_float(value) {
                Some(x) => Ok(Value::Float(x)),
                None => Err(fail(format!(
                    "{} is not a valid float.",
                    py::fmt::repr_str(value)
                ))),
            },
            ParamType::Bool => {
                let norm = py::text::strip(value).to_lowercase();
                match norm.as_str() {
                    "1" | "true" | "t" | "yes" | "y" | "on" => Ok(Value::Bool(true)),
                    "0" | "false" | "f" | "no" | "n" | "off" => Ok(Value::Bool(false)),
                    _ => Err(fail(format!(
                        "{} is not a valid boolean.",
                        py::fmt::repr_str(value)
                    ))),
                }
            }
            ParamType::IntRange { min, max } => {
                let n = parse_python_int(value).ok_or_else(|| {
                    fail(format!(
                        "{} is not a valid integer range.",
                        py::fmt::repr_str(value)
                    ))
                })?;
                let lt_min = min.is_some_and(|m| n < m);
                let gt_max = max.is_some_and(|m| n > m);
                if lt_min || gt_max {
                    return Err(fail(format!(
                        "{n} is not in the range {}.",
                        describe_range(*min, *max)
                    )));
                }
                Ok(Value::Int(n))
            }
            ParamType::Choice {
                choices,
                case_sensitive,
            } => {
                let normed = normalize_choice(value, *case_sensitive);
                match choices
                    .iter()
                    .find(|c| normalize_choice(c, *case_sensitive) == normed)
                {
                    Some(original) => Ok(Value::Str(original.clone())),
                    None => {
                        let shown = self
                            .normalized_choices()
                            .iter()
                            .map(|c| py::fmt::repr_str(c))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let message = if choices.len() == 1 {
                            format!("{} is not {shown}.", py::fmt::repr_str(value))
                        } else {
                            format!("{} is not one of {shown}.", py::fmt::repr_str(value))
                        };
                        Err(fail(message))
                    }
                }
            }
            ParamType::Path {
                file_okay,
                dir_okay,
                as_path,
            } => {
                check_path(value, *file_okay, *dir_okay, self.name())?;
                if *as_path {
                    Ok(Value::Path(py::path::from_text(&py::path::pure(value))))
                } else {
                    Ok(Value::Str(value.to_string()))
                }
            }
        }
    }

    /// The metavar of an option of this type: TEXT, INTEGER, FLOAT, BOOLEAN, INTEGER RANGE, `[a|b]`, PATH,
    /// DIRECTORY, FILE.
    pub(crate) fn metavar(&self) -> String {
        match self {
            ParamType::Choice { .. } => format!("[{}]", self.normalized_choices().join("|")),
            other => other.name().to_uppercase(),
        }
    }

    /// `Choice.get_metavar` for an argument (`{a|b}` when required, `[a|b]` when not); `None` for every
    /// other type (the argument then shows its name).
    pub(crate) fn argument_metavar(&self, required: bool) -> Option<String> {
        match self {
            ParamType::Choice { .. } => {
                let joined = self.normalized_choices().join("|");
                Some(if required {
                    format!("{{{joined}}}")
                } else {
                    format!("[{joined}]")
                })
            }
            _ => None,
        }
    }

    /// `_describe_range()` of an IntRange: `x>=1`, `x<=5`, `0<=x<=5`; None for other types or no bound.
    pub(crate) fn range_help(&self) -> Option<String> {
        match self {
            ParamType::IntRange { min, max } if min.is_some() || max.is_some() => {
                Some(describe_range(*min, *max))
            }
            _ => None,
        }
    }

    /// `get_missing_message`: a Choice's `Choose from:\n\ta,\n\tb`; empty for every other type.
    pub(crate) fn missing_message(&self) -> String {
        match self {
            ParamType::Choice { .. } => format!(
                "Choose from:\n\t{}",
                self.normalized_choices().join(",\n\t")
            ),
            _ => String::new(),
        }
    }

    /// A declared default as the type gives it: a `Value::Str` goes through `convert`; an Int default of
    /// a Float type becomes a Float; anything else as it is.
    pub(crate) fn convert_default(&self, value: &Value) -> Result<Value, ClickError> {
        match (self, value) {
            (_, Value::Str(text)) => self.convert(text),
            (ParamType::Float, Value::Int(n)) => Ok(Value::Float(*n as f64)),
            _ => Ok(value.clone()),
        }
    }

    /// The choices as the command line must give them (`normalize_choice`).
    fn normalized_choices(&self) -> Vec<String> {
        match self {
            ParamType::Choice {
                choices,
                case_sensitive,
            } => choices
                .iter()
                .map(|c| normalize_choice(c, *case_sensitive))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// `Choice.normalize_choice`: lower case when not case sensitive (click: `casefold()`).
fn normalize_choice(value: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        value.to_string()
    } else {
        value.to_lowercase()
    }
}

/// `ParamType.fail`: a BadParameter whose hint the parameter adds.
fn fail(message: String) -> ClickError {
    ClickError::BadParameter {
        message,
        param_hint: None,
    }
}

/// `_NumberRangeBase._describe_range` with closed bounds.
fn describe_range(min: Option<i64>, max: Option<i64>) -> String {
    match (min, max) {
        (None, Some(hi)) => format!("x<={hi}"),
        (None, None) => "x<=None".to_string(),
        (Some(lo), None) => format!("x>={lo}"),
        (Some(lo), Some(hi)) => format!("{lo}<=x<={hi}"),
    }
}

/// `format_filename(value)`: the escaped bytes of a file name (U+10DCNN) become U+FFFD as Python's
/// `encode("utf-8", "surrogateescape").decode("utf-8", "replace")` gives them.
fn format_filename(value: &str) -> String {
    if !value.chars().any(py::text::is_escaped_byte) {
        return value.to_string();
    }
    let mut bytes = Vec::with_capacity(value.len());
    let mut buf = [0u8; 4];
    for c in value.chars() {
        if py::text::is_escaped_byte(c) {
            bytes.push((c as u32 - 0x10_DC00) as u8);
        } else {
            bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    }
    py::text::decode_utf8(&bytes, py::text::Errors::Replace).unwrap_or_else(|_| value.to_string())
}

/// `Path.convert` with exists=False, readable=True, writable=False, resolve_path=False, allow_dash=False.
fn check_path(value: &str, file_okay: bool, dir_okay: bool, name: &str) -> Result<(), ClickError> {
    if value.is_empty() {
        // os.stat("") fails: a path that is not there passes.
        return Ok(());
    }
    let path = py::env::absolute(&py::path::from_text(value));
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    let title = title_case(name);
    let shown = py::fmt::repr_str(&format_filename(value));
    if !file_okay && meta.is_file() {
        return Err(fail(format!("{title} {shown} is a file.")));
    }
    if !dir_okay && meta.is_dir() {
        return Err(fail(format!("{title} {shown} is a directory.")));
    }
    if !is_readable(&path, &meta) {
        return Err(fail(format!("{title} {shown} is not readable.")));
    }
    Ok(())
}

/// `os.access(path, os.R_OK)`, as std can ask it: a file is opened for reading, a folder is listed. Other
/// kinds (a pipe, a device) are taken as readable: opening one could block.
fn is_readable(path: &std::path::Path, meta: &std::fs::Metadata) -> bool {
    if meta.is_file() {
        std::fs::File::open(path).is_ok()
    } else if meta.is_dir() {
        std::fs::read_dir(path).is_ok()
    } else {
        true
    }
}

/// `str.title()` of the one-word type names.
fn title_case(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A parsed parameter value, and a declared default.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Path(std::path::PathBuf),
}

impl Value {
    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }
    /// Float; an Int as a float too.
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Value::Float(x) => Some(*x),
            Value::Int(n) => Some(*n as f64),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_path(&self) -> Option<&std::path::Path> {
        match self {
            Value::Path(p) => Some(p),
            _ => None,
        }
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}
impl From<i32> for Value {
    fn from(v: i32) -> Self {
        Value::Int(i64::from(v))
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Float(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::Str(v.to_string())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::Str(v)
    }
}
impl From<std::path::PathBuf> for Value {
    fn from(v: std::path::PathBuf) -> Self {
        Value::Path(v)
    }
}

/// Splits one leading `+` or `-` off.
fn split_sign(text: &str) -> (&str, &str) {
    match text.as_bytes().first() {
        Some(b'+') | Some(b'-') => text.split_at(1),
        _ => ("", text),
    }
}

/// ASCII digits with single `_` between digits (Python's rule for a number literal); the digits alone.
fn digits_with_underscores(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            out.push(b as char);
        } else if b == b'_' {
            let prev_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_digit = bytes.get(i + 1).is_some_and(|n| n.is_ascii_digit());
            if !(prev_digit && next_digit) {
                return None;
            }
        } else {
            return None;
        }
    }
    Some(out)
}

/// `int(text)`: None where Python raises (and beyond i64).
pub(crate) fn parse_python_int(text: &str) -> Option<i64> {
    let (sign, rest) = split_sign(py::text::strip(text));
    let digits = digits_with_underscores(rest)?;
    format!("{sign}{digits}").parse::<i64>().ok()
}

/// `float(text)`: None where Python raises.
pub(crate) fn parse_python_float(text: &str) -> Option<f64> {
    let (sign, rest) = split_sign(py::text::strip(text));
    let negative = sign == "-";
    let lower = rest.to_ascii_lowercase();
    if lower == "inf" || lower == "infinity" {
        return Some(if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if lower == "nan" {
        return Some(f64::NAN);
    }
    // mantissa [exponent]
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let (int_part, frac_part) = match mantissa.find('.') {
        Some(i) => (&mantissa[..i], Some(&mantissa[i + 1..])),
        None => (mantissa, None),
    };
    let int_digits = if int_part.is_empty() {
        String::new()
    } else {
        digits_with_underscores(int_part)?
    };
    let frac_digits = match frac_part {
        Some(f) if !f.is_empty() => digits_with_underscores(f)?,
        _ => String::new(),
    };
    if int_digits.is_empty() && frac_digits.is_empty() {
        return None;
    }
    let int_text = if int_digits.is_empty() {
        "0"
    } else {
        int_digits.as_str()
    };
    let frac_text = if frac_digits.is_empty() {
        "0"
    } else {
        frac_digits.as_str()
    };
    let mut cleaned = format!("{sign}{int_text}.{frac_text}");
    if let Some(exp) = exponent {
        let (exp_sign, exp_rest) = split_sign(exp);
        let exp_digits = digits_with_underscores(exp_rest)?;
        cleaned.push('e');
        cleaned.push_str(exp_sign);
        cleaned.push_str(&exp_digits);
    }
    cleaned.parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message after `Invalid value for ..: ` of a refused value.
    fn message(ty: &ParamType, text: &str) -> String {
        match ty.convert(text) {
            Err(ClickError::BadParameter {
                message,
                param_hint: None,
            }) => message,
            other => panic!("{text:?} was not refused with a BadParameter: {other:?}"),
        }
    }

    #[test]
    fn python_numbers_match_recorded() {
        // p07_parsed_numbers: --max-tokens (type=int)
        let int = ParamType::Int;
        let ints: &[(&str, i64)] = &[
            ("16384", 16384),
            ("0", 0),
            ("-5", -5),
            ("+7", 7),
            (" 12 ", 12),
            ("\t12\n", 12),
            ("1_000", 1000),
            ("007", 7),
            ("-0", 0),
            ("9223372036854775807", i64::MAX),
            ("-9223372036854775808", i64::MIN),
        ];
        for (text, want) in ints {
            assert_eq!(int.convert(text).ok(), Some(Value::Int(*want)), "{text:?}");
        }
        let bad_ints: &[(&str, &str)] = &[
            ("1__000", "'1__000' is not a valid integer."),
            ("_1", "'_1' is not a valid integer."),
            ("1_", "'1_' is not a valid integer."),
            ("0x10", "'0x10' is not a valid integer."),
            ("1e3", "'1e3' is not a valid integer."),
            ("1.0", "'1.0' is not a valid integer."),
            ("", "'' is not a valid integer."),
            (" ", "' ' is not a valid integer."),
            ("- 5", "'- 5' is not a valid integer."),
            ("--5", "'--5' is not a valid integer."),
            ("abc", "'abc' is not a valid integer."),
        ];
        for (text, want) in bad_ints {
            assert_eq!(message(&int, text), *want);
        }

        // --tau-ren (type=float)
        let float = ParamType::Float;
        let floats: &[(&str, f64)] = &[
            ("0.95", 0.95),
            ("1", 1.0),
            ("1e-3", 0.001),
            ("1E3", 1000.0),
            (".5", 0.5),
            ("5.", 5.0),
            ("+2.5", 2.5),
            ("inf", f64::INFINITY),
            ("-inf", f64::NEG_INFINITY),
            ("Infinity", f64::INFINITY),
            ("INF", f64::INFINITY),
            (" 2.5 ", 2.5),
            ("1_0.5", 10.5),
            ("1e400", f64::INFINITY),
            ("-1e400", f64::NEG_INFINITY),
            ("1e-400", 0.0),
            ("0.1e1_0", 1000000000.0),
        ];
        for (text, want) in floats {
            assert_eq!(
                float.convert(text).ok(),
                Some(Value::Float(*want)),
                "{text:?}"
            );
        }
        match float.convert("-0.0") {
            Ok(Value::Float(x)) => assert!(x == 0.0 && x.is_sign_negative()),
            other => panic!("-0.0: {other:?}"),
        }
        for text in ["NaN", "nan"] {
            assert!(
                matches!(float.convert(text), Ok(Value::Float(x)) if x.is_nan()),
                "{text:?}"
            );
        }
        let bad_floats: &[(&str, &str)] = &[
            ("0x1p3", "'0x1p3' is not a valid float."),
            ("1,5", "'1,5' is not a valid float."),
            ("", "'' is not a valid float."),
            ("1e", "'1e' is not a valid float."),
            ("e3", "'e3' is not a valid float."),
            ("infinit", "'infinit' is not a valid float."),
            ("high", "'high' is not a valid float."),
        ];
        for (text, want) in bad_floats {
            assert_eq!(message(&float, text), *want);
        }

        // --min-token-per-module (IntRange(min=1)), --agent-retries (IntRange(min=0))
        let min1 = ParamType::int_range_min(1);
        for (text, want) in [("1", 1), ("2000", 2000), (" 5 ", 5), ("1_0", 10)] {
            assert_eq!(min1.convert(text).ok(), Some(Value::Int(want)), "{text:?}");
        }
        let bad_min1: &[(&str, &str)] = &[
            ("0", "0 is not in the range x>=1."),
            ("-3", "-3 is not in the range x>=1."),
            ("x", "'x' is not a valid integer range."),
            ("1.5", "'1.5' is not a valid integer range."),
            ("", "'' is not a valid integer range."),
        ];
        for (text, want) in bad_min1 {
            assert_eq!(message(&min1, text), *want);
        }
        let min0 = ParamType::int_range_min(0);
        for (text, want) in [("0", 0), ("3", 3), ("+0", 0)] {
            assert_eq!(min0.convert(text).ok(), Some(Value::Int(want)), "{text:?}");
        }
        assert_eq!(message(&min0, "-1"), "-1 is not in the range x>=0.");
        assert_eq!(
            message(&min0, "many"),
            "'many' is not a valid integer range."
        );

        // the stated differences (`beyond:`): click's error instead of Python's big int / other digits
        assert_eq!(
            message(&int, "9223372036854775808"),
            "'9223372036854775808' is not a valid integer."
        );
        assert_eq!(parse_python_int("１２"), None);

        // the helpers themselves
        assert_eq!(parse_python_int("0_7"), Some(7));
        assert_eq!(parse_python_float("1.e5"), Some(100000.0));
        assert_eq!(parse_python_float("1._5"), None);
        assert_eq!(parse_python_float("1e+_5"), None);
        assert_eq!(parse_python_float("."), None);
    }

    #[test]
    fn path_type_matches_recorded() {
        // p13: the files of the probe in a new folder, named relative to it as the probe does
        let work = crate::py::fs::mkdtemp("click_probe_").expect("a temp folder");
        std::fs::create_dir(work.join("adir")).expect("adir");
        std::fs::write(work.join("afile"), "x").expect("afile");
        std::fs::write(work.join("adir").join("inner.md"), "x").expect("inner.md");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("afile", work.join("alink")).expect("alink");
            std::os::unix::fs::symlink("adir", work.join("adirlink")).expect("adirlink");
        }
        let _env = crate::py::env::isolate();
        crate::py::env::chdir(&work).expect("chdir");

        let output = ParamType::path();
        let techdocs_dir = ParamType::Path {
            file_okay: false,
            dir_okay: true,
            as_path: false,
        };
        let docs_dir = ParamType::Path {
            file_okay: false,
            dir_okay: true,
            as_path: true,
        };

        let mut names = vec![
            "missing",
            "adir",
            "afile",
            "adir/inner.md",
            "adir/missing",
            "afile/x",
            "./afile",
            "adir/",
        ];
        if cfg!(unix) {
            names.extend(["alink", "adirlink"]);
        }
        // --output (Path()): every value passes unchanged
        for name in &names {
            assert_eq!(
                output.convert(name).ok(),
                Some(Value::Str(name.to_string())),
                "{name}"
            );
        }
        // --techdocs-dir (Path(file_okay=False)) and the techdocs argument (path_type=Path)
        let refused = ["afile", "alink", "adir/inner.md", "./afile"];
        for name in &names {
            if refused.contains(name) {
                let want = format!("Directory '{name}' is a file.");
                assert_eq!(message(&techdocs_dir, name), want);
                assert_eq!(message(&docs_dir, name), want);
            } else {
                assert_eq!(
                    techdocs_dir.convert(name).ok(),
                    Some(Value::Str(name.to_string())),
                    "{name}"
                );
            }
        }
        assert_eq!(
            docs_dir.convert("adir/").ok(),
            Some(Value::Path(std::path::PathBuf::from("adir")))
        );
        assert_eq!(
            docs_dir.convert("missing").ok(),
            Some(Value::Path(std::path::PathBuf::from("missing")))
        );
        assert_eq!(
            docs_dir.convert("adir").ok(),
            Some(Value::Path(std::path::PathBuf::from("adir")))
        );

        // the other names of the type (Path.__init__): FILE refuses a folder
        let file = ParamType::Path {
            file_okay: true,
            dir_okay: false,
            as_path: false,
        };
        assert_eq!(message(&file, "adir"), "File 'adir' is a directory.");
        assert_eq!(
            file.convert("afile").ok(),
            Some(Value::Str("afile".to_string()))
        );
        // an empty text names nothing: it passes
        assert_eq!(
            techdocs_dir.convert("").ok(),
            Some(Value::Str(String::new()))
        );

        assert_eq!(output.metavar(), "PATH");
        assert_eq!(techdocs_dir.metavar(), "DIRECTORY");
        assert_eq!(file.metavar(), "FILE");

        drop(_env);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn choice_and_range_messages_match_click() {
        // p06: --doc-type, case_sensitive=False
        let doc_type =
            ParamType::choice(&["api", "architecture", "user-guide", "developer"], false);
        assert_eq!(
            message(&doc_type, "API2"),
            "'API2' is not one of 'api', 'architecture', 'user-guide', 'developer'."
        );
        assert_eq!(
            message(&doc_type, "apis"),
            "'apis' is not one of 'api', 'architecture', 'user-guide', 'developer'."
        );
        assert_eq!(
            doc_type.convert("API").ok(),
            Some(Value::Str("api".to_string()))
        );
        assert_eq!(
            doc_type.convert("User-Guide").ok(),
            Some(Value::Str("user-guide".to_string()))
        );
        assert_eq!(
            doc_type.metavar(),
            "[api|architecture|user-guide|developer]"
        );

        // --update-rung is case sensitive
        let rung = ParamType::choice(&["0", "1", "2", "3", "3b"], true);
        assert_eq!(
            message(&rung, "9"),
            "'9' is not one of '0', '1', '2', '3', '3b'."
        );
        assert_eq!(
            message(&rung, "3B"),
            "'3B' is not one of '0', '1', '2', '3', '3b'."
        );
        assert_eq!(rung.convert("3b").ok(), Some(Value::Str("3b".to_string())));
        assert_eq!(rung.metavar(), "[0|1|2|3|3b]");

        // --provider of config set, given empty
        let provider = ParamType::choice(
            &[
                "openai-compatible",
                "atlas-cloud",
                "anthropic",
                "bedrock",
                "azure-openai",
                "claude-code",
                "codex",
                "google",
                "google-vertex",
            ],
            false,
        );
        assert_eq!(
            message(&provider, ""),
            "'' is not one of 'openai-compatible', 'atlas-cloud', 'anthropic', 'bedrock', 'azure-openai', \
             'claude-code', 'codex', 'google', 'google-vertex'."
        );
        assert_eq!(
            message(&provider, "openai").split(" is not").next(),
            Some("'openai'")
        );

        // one choice: `is not 'a'.`; the missing message lists the choices
        let one = ParamType::choice(&["a"], true);
        assert_eq!(message(&one, "b"), "'b' is not 'a'.");
        assert_eq!(
            rung.missing_message(),
            "Choose from:\n\t0,\n\t1,\n\t2,\n\t3,\n\t3b"
        );
        assert_eq!(ParamType::Int.missing_message(), "");
        assert_eq!(
            rung.argument_metavar(true),
            Some("{0|1|2|3|3b}".to_string())
        );

        // ranges and metavars
        assert_eq!(
            ParamType::int_range_min(1).range_help(),
            Some("x>=1".to_string())
        );
        assert_eq!(
            ParamType::IntRange {
                min: Some(0),
                max: Some(5)
            }
            .range_help(),
            Some("0<=x<=5".to_string())
        );
        assert_eq!(
            ParamType::IntRange {
                min: None,
                max: Some(5)
            }
            .range_help(),
            Some("x<=5".to_string())
        );
        assert_eq!(ParamType::Int.range_help(), None);
        assert_eq!(
            message(
                &ParamType::IntRange {
                    min: Some(0),
                    max: Some(5)
                },
                "6"
            ),
            "6 is not in the range 0<=x<=5."
        );
        assert_eq!(ParamType::int_range_min(1).metavar(), "INTEGER RANGE");
        assert_eq!(ParamType::String.metavar(), "TEXT");
        assert_eq!(ParamType::Int.metavar(), "INTEGER");
        assert_eq!(ParamType::Float.metavar(), "FLOAT");
        assert_eq!(ParamType::Bool.metavar(), "BOOLEAN");

        // defaults: a text goes through the type, an int default of a float type becomes a float
        assert_eq!(
            rung.convert_default(&Value::from("3")).ok(),
            Some(Value::Str("3".to_string()))
        );
        assert_eq!(
            ParamType::Float.convert_default(&Value::Int(2)).ok(),
            Some(Value::Float(2.0))
        );
        assert_eq!(
            ParamType::Int.convert_default(&Value::Int(200000)).ok(),
            Some(Value::Int(200000))
        );
        assert_eq!(
            ParamType::Bool.convert_default(&Value::Bool(false)).ok(),
            Some(Value::Bool(false))
        );

        // BOOL from text
        assert_eq!(
            ParamType::Bool.convert(" Yes ").ok(),
            Some(Value::Bool(true))
        );
        assert_eq!(
            ParamType::Bool.convert("off").ok(),
            Some(Value::Bool(false))
        );
        assert_eq!(
            message(&ParamType::Bool, "maybe"),
            "'maybe' is not a valid boolean."
        );
    }
}
