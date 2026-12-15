//! `yaml.load(text, Loader=_MkDocsLoader)`: builds the `Yaml` tree from the events of the parser.
//!
//! PyYAML's composer and `SafeConstructor` in one pass over the events of `yaml-rust2` (the only file of
//! the facade that names the crate). Plain scalars are typed by PyYAML's YAML 1.1 resolver
//! (`resolver::resolve`) and the null, bool, int and float constructors of `yaml/constructor.py`; quoted
//! scalars are strings. The tests' loader adds one rule: a node tagged `!!python/name:<suffix>` is the
//! string `<suffix>`. Every other tag with no constructor is an error, as in PyYAML.

use std::collections::HashMap;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, ScanError, TScalarStyle};

use super::resolver::{resolve, Implicit};
use super::{Yaml, YamlError, YamlErrorKind};

/// The prefix PyYAML gives to the handle `!!`.
const YAML_NS: &str = "tag:yaml.org,2002:";
/// The multi-constructor of the tests' `_MkDocsLoader`: the node is the text after this prefix.
const PYTHON_NAME: &str = "tag:yaml.org,2002:python/name:";

/// What the tag of a node asks for.
#[derive(Debug, Clone, PartialEq)]
enum Tagged {
    /// No tag: a plain scalar is resolved, a quoted one is a string, a collection is itself.
    None,
    /// The non-specific tag `!`: a scalar is resolved as if it were plain, also when it is quoted.
    NonSpecific,
    /// `!!python/name:<suffix>` on any node: the string `<suffix>`.
    Name(String),
    /// A tag of `SafeConstructor` (`str`, `int`, `seq`, ...): the part after `tag:yaml.org,2002:`.
    Standard(String),
    /// A tag no constructor of the loader knows: the full name.
    Unknown(String),
}

/// The tags `SafeConstructor` registers (`yaml/constructor.py`, the `add_constructor` calls).
const STANDARD: [&str; 12] = [
    "null",
    "bool",
    "int",
    "float",
    "binary",
    "timestamp",
    "omap",
    "pairs",
    "set",
    "str",
    "seq",
    "map",
];

fn read_tag(tag: Option<Tag>) -> Tagged {
    let Some(Tag { handle, suffix }) = tag else {
        return Tagged::None;
    };
    if handle.is_empty() && suffix == "!" {
        return Tagged::NonSpecific;
    }
    let full = format!("{handle}{suffix}");
    if let Some(rest) = full.strip_prefix(PYTHON_NAME) {
        return Tagged::Name(rest.to_string());
    }
    match full.strip_prefix(YAML_NS) {
        Some(rest) if STANDARD.contains(&rest) => Tagged::Standard(rest.to_string()),
        _ => Tagged::Unknown(full),
    }
}

/// PyYAML's words for a tag no constructor knows.
fn no_constructor(full: &str) -> String {
    format!("could not determine a constructor for the tag '{full}'")
}

/// A failure found while building the tree: the kind and the words, without the place.
type Fail = (YamlErrorKind, String);

fn constructor_fail(message: impl Into<String>) -> Fail {
    (YamlErrorKind::Constructor, message.into())
}

/// `YamlError` at a place of the text (`line()` counts from 1, `col()` from 0).
fn error_at(kind: YamlErrorKind, message: String, mark: Marker) -> YamlError {
    YamlError {
        kind,
        message,
        line: mark.line(),
        column: mark.col() + 1,
    }
}

// ---------------------------------------------------------------------------------------------------
// The scalar constructors of `SafeConstructor` (yaml/constructor.py).
// ---------------------------------------------------------------------------------------------------

/// Python's `int(text, base)` for base 2, 8, 10 or 16, on a text with no `_` left: white space around,
/// one optional sign, the base's own prefix (`0b`, `0o`, `0x`, any case) for base 2, 8 and 16, then at
/// least one digit of the base. `None` is Python's ValueError, or a number past `i128`.
fn python_int(text: &str, base: u32) -> Option<i128> {
    let text = text.trim_matches(char::is_whitespace);
    let (negative, digits) = match text.chars().next() {
        Some('-') => (true, &text[1..]),
        Some('+') => (false, &text[1..]),
        _ => (false, text),
    };
    let prefix = match base {
        2 => Some('b'),
        8 => Some('o'),
        16 => Some('x'),
        _ => None,
    };
    let digits = match prefix {
        Some(p) => {
            let mut chars = digits.chars();
            match (chars.next(), chars.next()) {
                (Some('0'), Some(c)) if c.to_ascii_lowercase() == p => &digits[2..],
                _ => digits,
            }
        }
        None => digits,
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i128 = 0;
    for c in digits.chars() {
        let d = c.to_digit(base)?;
        value = value
            .checked_mul(i128::from(base))?
            .checked_add(i128::from(d))?;
    }
    Some(if negative { -value } else { value })
}

/// The text of a number that does not fit the tree's `i64`.
fn too_big(text: &str) -> Fail {
    constructor_fail(format!(
        "the whole number '{text}' does not fit a 64-bit integer"
    ))
}

/// `construct_yaml_int`: drop every `_`, take the sign, then `0`, `0b..`, `0x..`, a leading `0` (base
/// 8), base 60 with `:`, or base 10.
fn construct_yaml_int(text: &str) -> Result<i64, Fail> {
    let invalid = || constructor_fail(format!("invalid literal for int(): '{text}'"));
    let value: String = text.chars().filter(|&c| c != '_').collect();
    let sign: i128 = if value.starts_with('-') { -1 } else { 1 };
    let value = value.strip_prefix(['+', '-']).unwrap_or(&value);
    if value.is_empty() {
        // `value[0]` of an empty text: Python's IndexError.
        return Err(invalid());
    }
    let magnitude = if value == "0" {
        0
    } else if let Some(rest) = value.strip_prefix("0b") {
        python_int(rest, 2).ok_or_else(invalid)?
    } else if let Some(rest) = value.strip_prefix("0x") {
        python_int(rest, 16).ok_or_else(invalid)?
    } else if value.starts_with('0') {
        python_int(value, 8).ok_or_else(invalid)?
    } else if value.contains(':') {
        sexagesimal_int(value).ok_or_else(invalid)?
    } else {
        python_int(value, 10).ok_or_else(invalid)?
    };
    magnitude
        .checked_mul(sign)
        .and_then(|n| i64::try_from(n).ok())
        .ok_or_else(|| too_big(text))
}

/// The base 60 sum of `construct_yaml_int`: the last part counts 1, the one before 60, then 3600...
/// `None` when a part is not a number or the sum is past `i128`.
fn sexagesimal_int(value: &str) -> Option<i128> {
    let mut sum: i128 = 0;
    // `None` once 60 to the power of the place is past `i128`: only a zero part can stand there.
    let mut base: Option<i128> = Some(1);
    for part in value.split(':').rev() {
        let digit = python_int(part, 10)?;
        if digit != 0 {
            sum = sum.checked_add(digit.checked_mul(base?)?)?;
        }
        base = base.and_then(|b| b.checked_mul(60));
    }
    Some(sum)
}

/// Python's `float(text)`: white space around, then a decimal number, `inf`, `infinity` or `nan` (any
/// case, an optional sign). `None` is Python's ValueError.
fn python_float(text: &str) -> Option<f64> {
    let text = text.trim_matches(char::is_whitespace);
    let body = text.strip_prefix(['+', '-']).unwrap_or(text);
    let word = body.to_ascii_lowercase();
    if !matches!(word.as_str(), "inf" | "infinity" | "nan") && !is_decimal(body) {
        return None;
    }
    text.parse::<f64>().ok()
}

/// `digits [. digits] [e [sign] digits]` or `. digits [e ..]`, ASCII digits only: the decimal form both
/// Python's `float` and Rust's parser take.
fn is_decimal(body: &str) -> bool {
    let chars: Vec<char> = body.chars().collect();
    let digits_from = |mut i: usize| {
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        (i, i - start)
    };
    let (mut i, whole) = digits_from(0);
    let mut fraction = 0;
    if i < chars.len() && chars[i] == '.' {
        (i, fraction) = digits_from(i + 1);
    }
    if whole + fraction == 0 {
        return false;
    }
    if i < chars.len() && matches!(chars[i], 'e' | 'E') {
        i += 1;
        if i < chars.len() && matches!(chars[i], '+' | '-') {
            i += 1;
        }
        let (end, exponent) = digits_from(i);
        if exponent == 0 {
            return false;
        }
        i = end;
    }
    i == chars.len()
}

/// `construct_yaml_float`: drop every `_`, lower case, take the sign, then `.inf`, `.nan`, base 60 with
/// `:`, or Python's `float`.
fn construct_yaml_float(text: &str) -> Result<f64, Fail> {
    let invalid = || constructor_fail(format!("could not convert string to float: '{text}'"));
    let value: String = text
        .chars()
        .filter(|&c| c != '_')
        .collect::<String>()
        .to_lowercase();
    let sign = if value.starts_with('-') { -1.0 } else { 1.0 };
    let value = value.strip_prefix(['+', '-']).unwrap_or(&value);
    if value.is_empty() {
        // `value[0]` of an empty text: Python's IndexError.
        return Err(invalid());
    }
    if value == ".inf" {
        Ok(sign * f64::INFINITY)
    } else if value == ".nan" {
        Ok(f64::NAN)
    } else if value.contains(':') {
        let mut sum = 0.0;
        let mut base = 1.0;
        for part in value.split(':').rev() {
            sum += python_float(part).ok_or_else(invalid)? * base;
            base *= 60.0;
        }
        Ok(sign * sum)
    } else {
        Ok(sign * python_float(value).ok_or_else(invalid)?)
    }
}

/// `construct_yaml_bool`: `bool_values[value.lower()]`; a word not in the table is Python's KeyError.
fn construct_yaml_bool(text: &str) -> Result<bool, Fail> {
    match text.to_lowercase().as_str() {
        "yes" | "true" | "on" => Ok(true),
        "no" | "false" | "off" => Ok(false),
        _ => Err(constructor_fail(format!(
            "'{}' is not a boolean word",
            text.to_lowercase()
        ))),
    }
}

/// The value of a scalar node: `construct_object` with the scalar's tag (or the resolved one).
fn construct_scalar(value: String, style: TScalarStyle, tagged: Tagged) -> Result<Yaml, Fail> {
    match tagged {
        Tagged::Name(suffix) => Ok(Yaml::Str(suffix)),
        Tagged::None if style != TScalarStyle::Plain => Ok(Yaml::Str(value)),
        Tagged::None | Tagged::NonSpecific => construct_plain(value),
        Tagged::Standard(kind) => match kind.as_str() {
            "str" => Ok(Yaml::Str(value)),
            "null" => Ok(Yaml::Null),
            "bool" => construct_yaml_bool(&value).map(Yaml::Bool),
            "int" => construct_yaml_int(&value).map(Yaml::Int),
            "float" => construct_yaml_float(&value).map(Yaml::Float),
            "seq" | "map" | "omap" | "pairs" | "set" => {
                let wanted = if kind == "map" || kind == "set" {
                    "mapping"
                } else {
                    "sequence"
                };
                Err(constructor_fail(format!(
                    "expected a {wanted} node, but found scalar"
                )))
            }
            // `binary` (bytes) and `timestamp` (a date): values the tree has no place for.
            _ => Err(cannot_hold(&kind)),
        },
        Tagged::Unknown(full) => Err(constructor_fail(no_constructor(&full))),
    }
}

/// A value PyYAML builds that `Yaml` cannot hold (a date, bytes, a set, a list of pairs).
fn cannot_hold(kind: &str) -> Fail {
    constructor_fail(format!(
        "a value of the tag '{YAML_NS}{kind}' cannot be held by the loaded tree"
    ))
}

/// A plain scalar: the implicit resolver gives the tag, its constructor the value.
fn construct_plain(value: String) -> Result<Yaml, Fail> {
    match resolve(&value) {
        Implicit::Str => Ok(Yaml::Str(value)),
        Implicit::Null => Ok(Yaml::Null),
        Implicit::Bool => construct_yaml_bool(&value).map(Yaml::Bool),
        Implicit::Int => construct_yaml_int(&value).map(Yaml::Int),
        Implicit::Float => construct_yaml_float(&value).map(Yaml::Float),
        Implicit::Timestamp => Err(cannot_hold("timestamp")),
        // `SafeConstructor` has no constructor for these three tags.
        Implicit::Merge => Err(constructor_fail(no_constructor(&format!("{YAML_NS}merge")))),
        Implicit::Value => Err(constructor_fail(no_constructor(&format!("{YAML_NS}value")))),
        Implicit::Yaml => Err(constructor_fail(no_constructor(&format!("{YAML_NS}yaml")))),
    }
}

/// What a list or a map becomes once it is closed, by its tag.
#[derive(Debug)]
enum CollectionTag {
    /// No tag, `!`, or the node's own tag (`!!seq` on a list): the collection itself.
    Itself,
    /// `!!python/name:<suffix>`: the string `<suffix>`, the content is dropped.
    Name(String),
}

/// A list or a map being read.
enum Frame {
    Seq {
        items: Vec<Yaml>,
        anchor: usize,
        tag: CollectionTag,
    },
    Map {
        pairs: Vec<(Yaml, Yaml)>,
        key: Option<Yaml>,
        anchor: usize,
        tag: CollectionTag,
    },
}

/// Builds the tree from the parser's events (PyYAML's composer and constructor in one).
#[derive(Default)]
struct Builder {
    /// The open lists and maps, the innermost last.
    stack: Vec<Frame>,
    /// The anchored nodes, by the parser's anchor id (an alias gives a clone).
    anchors: HashMap<usize, Yaml>,
    /// The documents started so far.
    documents: usize,
    /// The start of the second document: PyYAML's `get_single_node` refuses it.
    second_document: Option<Marker>,
    /// The root node of the first document.
    root: Option<Yaml>,
    /// The first failure; the parser cannot be stopped, so the events go on and it is returned at the end.
    error: Option<YamlError>,
}

impl Builder {
    fn fail(&mut self, (kind, message): Fail, mark: Marker) {
        if self.error.is_none() {
            self.error = Some(error_at(kind, message, mark));
        }
    }

    /// Puts a finished node where it belongs: into the open list, as the key or the value of the open
    /// map, or as the root of the document.
    fn push(&mut self, node: Yaml, anchor: usize, mark: Marker) {
        if anchor > 0 {
            self.anchors.insert(anchor, node.clone());
        }
        let mut unhashable = false;
        match self.stack.last_mut() {
            Some(Frame::Seq { items, .. }) => items.push(node),
            Some(Frame::Map { pairs, key, .. }) => match key.take() {
                // A key met twice keeps its first place and its last value, as a Python dict does.
                Some(k) => match pairs.iter_mut().find(|(have, _)| *have == k) {
                    Some(pair) => pair.1 = node,
                    None => pairs.push((k, node)),
                },
                None => {
                    // A list or a dict cannot be a key of a Python dict.
                    unhashable = matches!(node, Yaml::Seq(_) | Yaml::Map(_));
                    *key = Some(node);
                }
            },
            None => {
                if self.documents == 1 {
                    self.root = Some(node);
                }
            }
        }
        if unhashable {
            self.fail(constructor_fail("found unhashable key"), mark);
        }
    }

    /// The tag of a list or a map; a tag that does not fit it is a failure (the node is then itself).
    fn collection_tag(&mut self, tag: Option<Tag>, own: &str, mark: Marker) -> CollectionTag {
        let fail = match read_tag(tag) {
            Tagged::None | Tagged::NonSpecific => None,
            Tagged::Name(suffix) => return CollectionTag::Name(suffix),
            Tagged::Standard(kind) if kind == own => None,
            Tagged::Standard(kind) => Some(match kind.as_str() {
                "omap" | "pairs" | "set" => cannot_hold(&kind),
                "seq" => constructor_fail(format!("expected a sequence node, but found {own}")),
                "map" => constructor_fail(format!("expected a mapping node, but found {own}")),
                _ => constructor_fail(format!("expected a scalar node, but found {own}")),
            }),
            Tagged::Unknown(full) => Some(constructor_fail(no_constructor(&full))),
        };
        if let Some(fail) = fail {
            self.fail(fail, mark);
        }
        CollectionTag::Itself
    }

    fn close(tag: CollectionTag, node: Yaml) -> Yaml {
        match tag {
            CollectionTag::Itself => node,
            CollectionTag::Name(suffix) => Yaml::Str(suffix),
        }
    }
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, event: Event, mark: Marker) {
        match event {
            Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => {}
            Event::DocumentStart => {
                self.documents += 1;
                if self.documents == 2 {
                    self.second_document = Some(mark);
                }
            }
            Event::Alias(id) => match self.anchors.get(&id).cloned() {
                Some(node) => self.push(node, 0, mark),
                None => {
                    // The parser knows the anchor, so its node is still open: an alias inside its own
                    // anchored list or map. PyYAML builds a list that holds itself; the tree cannot.
                    self.fail(
                        constructor_fail("found recursive alias: the tree cannot hold it"),
                        mark,
                    );
                    self.push(Yaml::Null, 0, mark);
                }
            },
            Event::Scalar(value, style, anchor, tag) => {
                let node = match construct_scalar(value, style, read_tag(tag)) {
                    Ok(node) => node,
                    Err(fail) => {
                        self.fail(fail, mark);
                        Yaml::Null
                    }
                };
                self.push(node, anchor, mark);
            }
            Event::SequenceStart(anchor, tag) => {
                let tag = self.collection_tag(tag, "seq", mark);
                self.stack.push(Frame::Seq {
                    items: Vec::new(),
                    anchor,
                    tag,
                });
            }
            Event::MappingStart(anchor, tag) => {
                let tag = self.collection_tag(tag, "map", mark);
                self.stack.push(Frame::Map {
                    pairs: Vec::new(),
                    key: None,
                    anchor,
                    tag,
                });
            }
            Event::SequenceEnd => {
                if let Some(Frame::Seq { items, anchor, tag }) = self.stack.pop() {
                    self.push(Builder::close(tag, Yaml::Seq(items)), anchor, mark);
                }
            }
            Event::MappingEnd => {
                if let Some(Frame::Map {
                    pairs, anchor, tag, ..
                }) = self.stack.pop()
                {
                    self.push(Builder::close(tag, Yaml::Map(pairs)), anchor, mark);
                }
            }
        }
    }
}

/// A failure of the parser: bad syntax, or an alias with no anchor (PyYAML's ComposerError).
fn scan_error(e: &ScanError) -> YamlError {
    let kind = if e.info().contains("found unknown anchor") {
        YamlErrorKind::Composer
    } else {
        YamlErrorKind::Syntax
    };
    let message = match kind {
        YamlErrorKind::Composer => "found undefined alias".to_string(),
        _ => e.info().to_string(),
    };
    error_at(kind, message, *e.marker())
}

/// `yaml.load(text, Loader=_MkDocsLoader)` of tests/test_techdocs.py: one document.
///
/// PyYAML first composes the whole document (a syntax error or an undefined alias), then refuses a
/// second document, then constructs the values (a tag with no constructor, a value the tree cannot
/// hold); the first failure of that order is the one returned.
pub fn load(text: &str) -> Result<Yaml, YamlError> {
    let mut builder = Builder::default();
    // keep_tags: a `%TAG` directive stays known for the whole stream, as in PyYAML's parser.
    let mut parser = Parser::new_from_str(text).keep_tags(true);
    let parsed = parser.load(&mut builder, true);
    if let Some(mark) = builder.second_document {
        return Err(error_at(
            YamlErrorKind::Composer,
            "expected a single document in the stream, but found another document".to_string(),
            mark,
        ));
    }
    if let Err(e) = parsed {
        return Err(scan_error(&e));
    }
    if let Some(e) = builder.error {
        return Err(e);
    }
    Ok(builder.root.unwrap_or(Yaml::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One expected value of a row; `E` is "load gives an Err".
    #[derive(Debug)]
    enum Want {
        N,
        B(bool),
        I(i64),
        F(f64),
        S(&'static str),
        E,
    }
    use Want::{B, E, F, I, N, S};

    fn s(text: &str) -> Yaml {
        Yaml::from(text)
    }

    fn map(pairs: Vec<(&str, Yaml)>) -> Yaml {
        Yaml::Map(pairs.into_iter().map(|(k, v)| (s(k), v)).collect())
    }

    fn seq(items: Vec<Yaml>) -> Yaml {
        Yaml::Seq(items)
    }

    /// `yaml.load("v: " + text + "\n")["v"]`, as the probe `load_scalars.py` asks it.
    fn value_of(text: &str) -> Result<Yaml, YamlError> {
        let doc = load(&format!("v: {text}\n"))?;
        Ok(doc.get("v").cloned().expect("the key v"))
    }

    fn check_rows(rows: &[(&str, Want)]) {
        for (text, want) in rows {
            let got = value_of(text);
            let ok = match (want, &got) {
                (E, Err(_)) => true,
                (N, Ok(Yaml::Null)) => true,
                (B(b), Ok(Yaml::Bool(g))) => b == g,
                (I(i), Ok(Yaml::Int(g))) => i == g,
                (F(f), Ok(Yaml::Float(g))) => (f.is_nan() && g.is_nan()) || f == g,
                (S(t), Ok(Yaml::Str(g))) => t == g,
                _ => false,
            };
            assert!(ok, "text {text:?}: want {want:?}, got {got:?}");
        }
    }

    /// The rows of `load_scalars.py` with a plain text and no `outside` field (recorded on PyYAML 6.0.2).
    #[test]
    fn test_load_plain_scalars_by_yaml_1_1() {
        check_rows(&[
            ("Shop", S("Shop")),
            ("index.md", S("index.md")),
            ("auth/login.md", S("auth/login.md")),
            ("Code Wiki", S("Code Wiki")),
            ("a:b", S("a:b")),
            ("a#b", S("a#b")),
            ("it's", S("it's")),
            ("C:\\path", S("C:\\path")),
            ("techdocs-core", S("techdocs-core")),
            ("yes", B(true)),
            ("Yes", B(true)),
            ("YES", B(true)),
            ("yEs", S("yEs")),
            ("no", B(false)),
            ("No", B(false)),
            ("on", B(true)),
            ("ON", B(true)),
            ("off", B(false)),
            ("Off", B(false)),
            ("true", B(true)),
            ("True", B(true)),
            ("TRUE", B(true)),
            ("tRue", S("tRue")),
            ("false", B(false)),
            ("y", S("y")),
            ("Y", S("Y")),
            ("n", S("n")),
            ("N", S("N")),
            ("null", N),
            ("Null", N),
            ("NULL", N),
            ("nULL", S("nULL")),
            ("~", N),
            ("", N),
            ("None", S("None")),
            ("nil", S("nil")),
            ("0", I(0)),
            ("00", I(0)),
            ("1", I(1)),
            ("123", I(123)),
            ("+1", I(1)),
            ("-1", I(-1)),
            ("-0", I(0)),
            ("1_000", I(1000)),
            ("1_", I(1)),
            ("0_", I(0)),
            ("0x1f", I(31)),
            ("0X1F", S("0X1F")),
            ("0xg", S("0xg")),
            ("0b101", I(5)),
            ("0b2", S("0b2")),
            ("0o17", S("0o17")),
            ("017", I(15)),
            ("08", S("08")),
            ("0_7", I(7)),
            ("1:20", I(80)),
            ("1:20:30", I(4830)),
            ("1:60", S("1:60")),
            ("-1:20", I(-80)),
            ("190:20:30", I(685230)),
            ("10:00:00", I(36000)),
            ("1.5", F(1.5)),
            ("-1.5", F(-1.5)),
            ("+1.5", F(1.5)),
            ("1.", F(1.0)),
            (".5", F(0.5)),
            ("+.5", S("+.5")),
            ("-.5", S("-.5")),
            ("1e3", S("1e3")),
            ("1.0e3", S("1.0e3")),
            ("1.0e+3", F(1000.0)),
            ("1.e+3", F(1000.0)),
            ("1.5e-7", F(1.5e-7)),
            (".5e+3", F(500.0)),
            ("1_0.5", F(10.5)),
            ("1._5", F(1.5)),
            ("._5", S("._5")),
            (".", S(".")),
            ("1.5.2", S("1.5.2")),
            ("1:20.5", F(80.5)),
            ("1:20:30.5", F(4830.5)),
            (".inf", F(f64::INFINITY)),
            (".Inf", F(f64::INFINITY)),
            (".INF", F(f64::INFINITY)),
            ("-.inf", F(f64::NEG_INFINITY)),
            ("+.inf", F(f64::INFINITY)),
            (".iNF", S(".iNF")),
            (".nan", F(f64::NAN)),
            (".NaN", F(f64::NAN)),
            (".NAN", F(f64::NAN)),
            ("-.nan", S("-.nan")),
            ("inf", S("inf")),
            ("nan", S("nan")),
            ("2026-1-1", S("2026-1-1")),
            ("2026-11-01T10:00", S("2026-11-01T10:00")),
            ("2026-11", S("2026-11")),
            ("==", S("==")),
            ("<", S("<")),
            ("<<<", S("<<<")),
            ("\u{e9}", S("\u{e9}")),
            ("a\u{a0}b", S("a\u{a0}b")),
            ("\u{1f680} launch", S("\u{1f680} launch")),
            ("a # comment", S("a")),
            ("a  b", S("a  b")),
            ("a   ", S("a")),
        ]);
    }

    /// The rows of `load_scalars.py` with a quoted text and no `outside` field (recorded on PyYAML 6.0.2).
    #[test]
    fn test_load_quoted_scalars_are_strings() {
        check_rows(&[
            ("'yes'", S("yes")),
            ("'123'", S("123")),
            ("''", S("")),
            ("' '", S(" ")),
            ("'it''s'", S("it's")),
            ("'a: b'", S("a: b")),
            ("'#a'", S("#a")),
            ("'a\\tb'", S("a\\tb")),
            ("\"yes\"", S("yes")),
            ("\"123\"", S("123")),
            ("\"\"", S("")),
            ("\"a\\tb\"", S("a\tb")),
            ("\"a\\\\b\"", S("a\\b")),
            ("\"\\\"q\\\"\"", S("\"q\"")),
            ("\"\\x41\\u00e9\\U0001F680\"", S("A\u{e9}\u{1f680}")),
            (
                "\"\\a\\b\\e\\0\\N\\_\\L\\P\"",
                S("\u{7}\u{8}\u{1b}\u{0}\u{85}\u{a0}\u{2028}\u{2029}"),
            ),
            ("\"\\/\"", S("/")),
            ("\"a\\ b\"", S("a b")),
            ("\"\\q\"", E),
            ("'a\n\n  b'", S("a\nb")),
            ("'a\n  b'", S("a b")),
            ("'a\n\n\n  b'", S("a\n\nb")),
            ("\"a\\\n  \\ b\"", S("a b")),
            ("\"a\\\n  b\"", S("ab")),
            ("\"a\n  b\"", S("a b")),
            ("'a' # comment", S("a")),
            ("'2026-11-01'", S("2026-11-01")),
            ("'<<'", S("<<")),
            ("'='", S("=")),
        ]);
    }

    /// The `MERMAID_FENCES` text the source puts after the dumped config.
    const FENCES: &str = "markdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n";

    fn fences() -> Yaml {
        seq(vec![map(vec![(
            "pymdownx.superfences",
            map(vec![(
                "custom_fences",
                seq(vec![map(vec![
                    ("name", s("mermaid")),
                    ("class", s("mermaid")),
                    ("format", s("pymdownx.superfences.fence_code_format")),
                ])]),
            )]),
        )])])
    }

    /// The rows `hierarchical`, `flat`, `empty_nav`, `quoted_titles` and `fences_only` of `load_mkdocs.py`.
    #[test]
    fn test_load_mkdocs_yml() {
        let hierarchical = format!(
            "site_name: Shop\nsite_description: 'Handles users. Sub-page: Login.'\nrepo_url: https://github.com/acme/shop\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Shop Overview: index.md\n- Authentication:\n  - Authentication: auth.md\n  - Login: auth/login.md\n- Payments: payments.md\nplugins:\n- techdocs-core\n{FENCES}"
        );
        let want = map(vec![
            ("site_name", s("Shop")),
            ("site_description", s("Handles users. Sub-page: Login.")),
            ("repo_url", s("https://github.com/acme/shop")),
            ("edit_uri", s("")),
            ("docs_dir", s("docs")),
            (
                "nav",
                seq(vec![
                    map(vec![("Shop Overview", s("index.md"))]),
                    map(vec![(
                        "Authentication",
                        seq(vec![
                            map(vec![("Authentication", s("auth.md"))]),
                            map(vec![("Login", s("auth/login.md"))]),
                        ]),
                    )]),
                    map(vec![("Payments", s("payments.md"))]),
                ]),
            ),
            ("plugins", seq(vec![s("techdocs-core")])),
            ("markdown_extensions", fences()),
        ]);
        assert_eq!(load(&hierarchical), Ok(want));

        let flat = format!(
            "site_name: Code Wiki\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Overview: index.md\n- auth: auth.md\n- Extra: extra.md\nplugins:\n- techdocs-core\n{FENCES}"
        );
        let want = map(vec![
            ("site_name", s("Code Wiki")),
            ("edit_uri", s("")),
            ("docs_dir", s("docs")),
            (
                "nav",
                seq(vec![
                    map(vec![("Overview", s("index.md"))]),
                    map(vec![("auth", s("auth.md"))]),
                    map(vec![("Extra", s("extra.md"))]),
                ]),
            ),
            ("plugins", seq(vec![s("techdocs-core")])),
            ("markdown_extensions", fences()),
        ]);
        assert_eq!(load(&flat), Ok(want));

        let empty_nav =
            format!("site_name: shop\nedit_uri: ''\ndocs_dir: docs\nnav: []\nplugins:\n- techdocs-core\n{FENCES}");
        let config = load(&empty_nav).expect("loads");
        assert_eq!(config.get("nav"), Some(&seq(vec![])));
        assert_eq!(config.get("site_name"), Some(&s("shop")));
        assert_eq!(config.get("markdown_extensions"), Some(&fences()));

        let x = "x".repeat(123);
        let quoted_titles = format!(
            "site_name: 'my repo: v2'\nedit_uri: ''\ndocs_dir: docs\nnav:\n- 'Core: engine':\n  - Parser [fast]: core/parser.md\n  - 'yes': core/yes.md\n  - '100': core/100.md\n- T\u{e0}i li\u{1ec7}u:\n  - T\u{e0}i li\u{1ec7}u: docs_vi.md\n  - \u{1f680} Launch: docs_vi/launch.md\n- \"tab\\there\": tab.md\n- it's: its.md\n- ? {x}\n  : - ? {x}\n      : long.md\n- ? ''\n  : empty.md\n- ? 'two\n\n    lines'\n  : two.md\nplugins:\n- techdocs-core\n{FENCES}"
        );
        let want = map(vec![
            ("site_name", s("my repo: v2")),
            ("edit_uri", s("")),
            ("docs_dir", s("docs")),
            (
                "nav",
                seq(vec![
                    map(vec![(
                        "Core: engine",
                        seq(vec![
                            map(vec![("Parser [fast]", s("core/parser.md"))]),
                            map(vec![("yes", s("core/yes.md"))]),
                            map(vec![("100", s("core/100.md"))]),
                        ]),
                    )]),
                    map(vec![(
                        "T\u{e0}i li\u{1ec7}u",
                        seq(vec![
                            map(vec![("T\u{e0}i li\u{1ec7}u", s("docs_vi.md"))]),
                            map(vec![("\u{1f680} Launch", s("docs_vi/launch.md"))]),
                        ]),
                    )]),
                    map(vec![("tab\there", s("tab.md"))]),
                    map(vec![("it's", s("its.md"))]),
                    map(vec![(
                        x.as_str(),
                        seq(vec![map(vec![(x.as_str(), s("long.md"))])]),
                    )]),
                    map(vec![("", s("empty.md"))]),
                    map(vec![("two\nlines", s("two.md"))]),
                ]),
            ),
            ("plugins", seq(vec![s("techdocs-core")])),
            ("markdown_extensions", fences()),
        ]);
        assert_eq!(load(&quoted_titles), Ok(want));

        assert_eq!(
            load(FENCES),
            Ok(map(vec![("markdown_extensions", fences())]))
        );
    }

    /// `empty_text` and `only_a_comment`: no document is `None`.
    #[test]
    fn test_load_empty_text_is_null() {
        assert_eq!(load(""), Ok(Yaml::Null));
        assert_eq!(load("# nothing\n"), Ok(Yaml::Null));
        assert_eq!(load("\n\n   \n"), Ok(Yaml::Null));
        // An explicit document with nothing in it is also `None`.
        assert_eq!(load("---\n"), Ok(Yaml::Null));
    }

    /// `tag_on_a_value`, `tag_on_a_list_and_a_dict` and `tag_with_no_suffix`.
    #[test]
    fn test_load_python_name_tag() {
        assert_eq!(
            load("a: !!python/name:os.path.join ''\nb: !!python/name:x.y z\n"),
            Ok(map(vec![("a", s("os.path.join")), ("b", s("x.y"))]))
        );
        assert_eq!(
            load("a: !!python/name:m.seq [1, 2]\nb: !!python/name:m.map {k: v}\n"),
            Ok(map(vec![("a", s("m.seq")), ("b", s("m.map"))]))
        );
        assert_eq!(load("a: !!python/name:\n"), Ok(map(vec![("a", s(""))])));
        // Block collections and an anchored node: the alias gives the same string.
        assert_eq!(
            load("a: !!python/name:m.f\n  - 1\nb: &n !!python/name:m.g {}\nc: *n\n"),
            Ok(map(vec![("a", s("m.f")), ("b", s("m.g")), ("c", s("m.g"))]))
        );
        // A tagged list may be a key: it is a string.
        assert_eq!(
            load("? !!python/name:k [1]\n: v\n"),
            Ok(map(vec![("k", s("v"))]))
        );
    }

    /// `standard_tags`, and the constructors on quoted text and on the forms of the resolver.
    #[test]
    fn test_load_standard_tags() {
        assert_eq!(
            load("a: !!str 12\nb: !!int '12'\nc: !!float 1\nd: !!bool yes\ne: !!null ''\nf: !!seq [x]\ng: !!map {k: v}\n"),
            Ok(map(vec![
                ("a", s("12")),
                ("b", Yaml::Int(12)),
                ("c", Yaml::Float(1.0)),
                ("d", Yaml::Bool(true)),
                ("e", Yaml::Null),
                ("f", seq(vec![s("x")])),
                ("g", map(vec![("k", s("v"))])),
            ]))
        );
        check_rows(&[
            ("!!int 1:20", I(80)),
            ("!!float '1:20'", F(80.0)),
            ("!!int 0o17", I(15)),
            ("!!int '-0x1F'", I(-31)),
            ("!!int '-0x1f'", I(-31)),
            ("!!int 0b_101", I(5)),
            ("!!int 9223372036854775807", I(i64::MAX)),
            ("!!int -9223372036854775808", I(i64::MIN)),
            ("!!float 1e3", F(1000.0)),
            ("!!float '-.INF'", F(f64::NEG_INFINITY)),
            ("!!float '-.nan'", F(f64::NAN)),
            ("!!float 1_000.5", F(1000.5)),
            ("!!bool 'OFF'", B(false)),
            ("!!str yes", S("yes")),
            ("!!str", S("")),
            ("!!null whatever", N),
            ("! 12", I(12)),
            ("! '12'", I(12)),
            ("! yes", B(true)),
        ]);
        assert_eq!(
            load("a: ! [1]\n"),
            Ok(map(vec![("a", seq(vec![Yaml::Int(1)]))]))
        );
    }

    /// `duplicate_key` and `anchor_and_alias`.
    #[test]
    fn test_load_duplicate_key_and_alias() {
        assert_eq!(load("a: 1\na: 2\n"), Ok(map(vec![("a", Yaml::Int(2))])));
        // The first place, the last value.
        assert_eq!(
            load("a: 1\nb: 2\na: 3\n"),
            Ok(map(vec![("a", Yaml::Int(3)), ("b", Yaml::Int(2))]))
        );
        assert_eq!(
            load("a: &x [1, 2]\nb: *x\nc: &y text\nd: *y\n"),
            Ok(map(vec![
                ("a", seq(vec![Yaml::Int(1), Yaml::Int(2)])),
                ("b", seq(vec![Yaml::Int(1), Yaml::Int(2)])),
                ("c", s("text")),
                ("d", s("text")),
            ]))
        );
        // Keys of other kinds stay apart from strings.
        assert_eq!(
            load("1: a\n'1': b\n~: c\n"),
            Ok(Yaml::Map(vec![
                (Yaml::Int(1), s("a")),
                (s("1"), s("b")),
                (Yaml::Null, s("c"))
            ]))
        );
    }

    fn kind_of(text: &str) -> YamlErrorKind {
        match load(text) {
            Err(e) => e.kind,
            Ok(v) => panic!("{text:?} loaded as {v:?}"),
        }
    }

    /// The error rows of `load_mkdocs.py`, and the `outside` rows the tree cannot hold.
    #[test]
    fn test_load_errors() {
        use YamlErrorKind::{Composer, Constructor, Syntax};
        let e = load("a: !!python/object:os.system x\n").expect_err("refused");
        assert_eq!(e.kind, Constructor);
        assert_eq!(
            e.message,
            "could not determine a constructor for the tag 'tag:yaml.org,2002:python/object:os.system'"
        );
        assert_eq!(e.line, 1);
        assert_eq!(
            kind_of("a: !!python/object/apply:os.system [ls]\n"),
            Constructor
        );
        let e = load("a: !mine x\n").expect_err("refused");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (
                Constructor,
                "could not determine a constructor for the tag '!mine'"
            )
        );
        assert_eq!(kind_of("a: !mine {k: v}\n"), Constructor);
        assert_eq!(kind_of("a: 1\n---\nb: 2\n"), Composer);
        assert_eq!(kind_of("a: 1\n---\n"), Composer);
        let e = load("a: [1, 2\nb: 3\n").expect_err("refused");
        assert_eq!(e.kind, Syntax);
        assert!(e.line >= 1 && e.column >= 1, "{e:?}");
        assert_eq!(kind_of("nav:\n- A: a.md\n - B: b.md\n"), Syntax);
        assert_eq!(kind_of("nav:\n\t- A: a.md\n"), Syntax);
        assert_eq!(kind_of("v: \"\\q\"\n"), Syntax);
        assert_eq!(kind_of("a: *nope\n"), Composer);
        // Standard tags on the wrong kind of node, and words the constructors cannot read.
        assert_eq!(kind_of("a: !!seq x\n"), Constructor);
        assert_eq!(kind_of("a: !!str [x]\n"), Constructor);
        assert_eq!(kind_of("a: !!map [x]\n"), Constructor);
        assert_eq!(kind_of("a: !!int abc\n"), Constructor);
        assert_eq!(kind_of("a: !!int ''\n"), Constructor);
        assert_eq!(kind_of("a: !!bool maybe\n"), Constructor);
        assert_eq!(kind_of("a: !!float x\n"), Constructor);
        assert_eq!(kind_of("a: !!binary aGk=\n"), Constructor);
        assert_eq!(kind_of("a: !!set {x}\n"), Constructor);
        // A list or a map as a key.
        assert_eq!(kind_of("? [1]\n: v\n"), Constructor);
        assert_eq!(kind_of("{a: 1}: v\n"), Constructor);
        // The `outside` rows: a value the tree cannot hold is an Err, never a wrong value.
        for text in [
            "2026-11-01",
            "2026-11-01T10:00:00",
            "2026-11-01t10:00:00Z",
            "2026-11-01 10:00:00",
            "2026-11-01T10:00:00+00:00",
            "2026-11-01 10:00:00.5 -5",
            "2026-02-30",
            "=",
            "<<",
            "12345678901234567890123",
            "0x_",
        ] {
            assert_eq!(kind_of(&format!("v: {text}\n")), Constructor, "{text}");
        }
        assert_eq!(kind_of("base: &b {k: v}\nitem:\n  <<: *b\n"), Constructor);
        assert_eq!(kind_of("a: !!int 9223372036854775808\n"), Constructor);
        // An alias inside its own anchored list.
        assert!(load("a: &x [*x]\n").is_err());
        // The first failure is kept; a later good value does not hide it.
        assert_eq!(kind_of("a: !mine x\nb: 1\n"), Constructor);
    }
}
