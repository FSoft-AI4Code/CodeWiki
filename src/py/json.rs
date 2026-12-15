//! Python's json module on serde_json values (built with `preserve_order`).
//!
//! `dumps` writes what `json.dumps` writes, byte for byte; `loads` is a port of CPython's decoder, with
//! its messages and positions (in code points). Both walk the value with a stack of their own, not by
//! calling themselves, so deep input cannot overflow the native stack.
use crate::py::exceptions::{AnyError, PyException};
use serde_json::{Map, Number, Value};

/// The keyword arguments of json.dumps. Default = json.dumps(x): no indent, ensure_ascii, `", "` and
/// `": "`.
#[derive(Debug, Clone, PartialEq)]
pub struct DumpOptions {
    pub indent: Option<usize>,
    pub ensure_ascii: bool,
    pub sort_keys: bool,
    pub separators: Option<(String, String)>,
}

impl Default for DumpOptions {
    fn default() -> Self {
        DumpOptions {
            indent: None,
            ensure_ascii: true,
            sort_keys: false,
            separators: None,
        }
    }
}

impl DumpOptions {
    /// json.dumps(x, indent=n)
    pub fn indent(n: usize) -> DumpOptions {
        DumpOptions {
            indent: Some(n),
            ..DumpOptions::default()
        }
    }
    /// ensure_ascii=False
    pub fn unicode(self) -> DumpOptions {
        DumpOptions {
            ensure_ascii: false,
            ..self
        }
    }
    /// sort_keys=True
    pub fn sorted(self) -> DumpOptions {
        DumpOptions {
            sort_keys: true,
            ..self
        }
    }
    /// separators=(",", ":")
    pub fn compact(self) -> DumpOptions {
        DumpOptions {
            separators: Some((",".to_string(), ":".to_string())),
            ..self
        }
    }

    /// (item separator, key separator) as JSONEncoder picks them.
    fn separators(&self) -> (&str, &str) {
        match (&self.separators, self.indent) {
            (Some((item, key)), _) => (item.as_str(), key.as_str()),
            (None, Some(_)) => (",", ": "),
            (None, None) => (", ", ": "),
        }
    }
}

/// The code point U+10DCNN that stands for Python's lone surrogate U+DCNN (decision `text`), as the
/// surrogate's number; None for any other character.
fn escaped_surrogate(c: char) -> Option<u32> {
    let cp = c as u32;
    (0x10DC80..=0x10DCFF)
        .contains(&cp)
        .then(|| cp - 0x10DC80 + 0xDC80)
}

/// A string with its quotes, as `encode_basestring_ascii` (ensure_ascii) or `encode_basestring` writes it.
fn encode_string(s: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if !ensure_ascii || (' '..='~').contains(&c) => out.push(c),
            c => {
                let cp = escaped_surrogate(c).unwrap_or(c as u32);
                if cp < 0x10000 {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    let v = cp - 0x10000;
                    let high = 0xD800 | (v >> 10);
                    let low = 0xDC00 | (v & 0x3FF);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// The text of a number: an int as it is, a float as `float.__repr__` writes it.
fn number_text(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        crate::py::fmt::float_repr(n.as_f64().unwrap_or(f64::NAN))
    }
}

/// The text of a scalar (not a list or a dict).
fn scalar_text(v: &Value, ensure_ascii: bool) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(n) => number_text(n),
        Value::String(s) => {
            let mut out = String::with_capacity(s.len() + 2);
            encode_string(s, ensure_ascii, &mut out);
            out
        }
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// The order `sorted(dct.items())` gives: keys by code point, an escaped byte as the surrogate it
/// stands for.
fn sort_key(key: &str) -> Vec<u32> {
    key.chars()
        .map(|c| escaped_surrogate(c).unwrap_or(c as u32))
        .collect()
}

/// What is left to write: a piece of text, or a value (with the text written before it in a list).
enum Task<'a> {
    Chunk(String),
    Value {
        value: &'a Value,
        prefix: Option<String>,
        level: usize,
    },
}

/// Hands the text of `value` to `sink` in the pieces `json.JSONEncoder.iterencode` yields (Python's
/// `_make_iterencode`: json.dump writes each piece with its own `write`, which is where an encoding
/// error is counted).
fn iterencode<E>(
    value: &Value,
    options: &DumpOptions,
    sink: &mut dyn FnMut(String) -> Result<(), E>,
) -> Result<(), E> {
    let (item_sep, key_sep) = options.separators();
    let indent_unit = options.indent.map(|n| " ".repeat(n));
    let newline_indent = |level: usize| -> Option<String> {
        indent_unit
            .as_ref()
            .map(|unit| format!("\n{}", unit.repeat(level)))
    };
    let mut stack: Vec<Task<'_>> = vec![Task::Value {
        value,
        prefix: None,
        level: 0,
    }];
    while let Some(task) = stack.pop() {
        let (value, prefix, level) = match task {
            Task::Chunk(text) => {
                sink(text)?;
                continue;
            }
            Task::Value {
                value,
                prefix,
                level,
            } => (value, prefix, level),
        };
        let is_container = matches!(value, Value::Array(_) | Value::Object(_));
        if !is_container {
            let text = scalar_text(value, options.ensure_ascii);
            sink(match prefix {
                Some(p) => p + &text,
                None => text,
            })?;
            continue;
        }
        if let Some(p) = prefix {
            sink(p)?;
        }
        // the pieces of the container, in writing order, then pushed in reverse
        let mut pieces: Vec<Task<'_>> = Vec::new();
        let inner = newline_indent(level + 1);
        let closing = newline_indent(level);
        match value {
            Value::Array(items) if items.is_empty() => pieces.push(Task::Chunk("[]".to_string())),
            Value::Object(map) if map.is_empty() => pieces.push(Task::Chunk("{}".to_string())),
            Value::Array(items) => {
                let separator = format!("{}{}", item_sep, inner.as_deref().unwrap_or(""));
                for (i, item) in items.iter().enumerate() {
                    let buf = if i == 0 {
                        format!("[{}", inner.as_deref().unwrap_or(""))
                    } else {
                        separator.clone()
                    };
                    pieces.push(Task::Value {
                        value: item,
                        prefix: Some(buf),
                        level: level + 1,
                    });
                }
                if let Some(c) = closing {
                    pieces.push(Task::Chunk(c));
                }
                pieces.push(Task::Chunk("]".to_string()));
            }
            Value::Object(map) => {
                pieces.push(Task::Chunk("{".to_string()));
                if let Some(n) = &inner {
                    pieces.push(Task::Chunk(n.clone()));
                }
                let separator = format!("{}{}", item_sep, inner.as_deref().unwrap_or(""));
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                if options.sort_keys {
                    entries.sort_by_cached_key(|(k, _)| sort_key(k));
                }
                for (i, (key, item)) in entries.into_iter().enumerate() {
                    if i > 0 {
                        pieces.push(Task::Chunk(separator.clone()));
                    }
                    let mut key_text = String::with_capacity(key.len() + 2);
                    encode_string(key, options.ensure_ascii, &mut key_text);
                    pieces.push(Task::Chunk(key_text));
                    pieces.push(Task::Chunk(key_sep.to_string()));
                    pieces.push(Task::Value {
                        value: item,
                        prefix: None,
                        level: level + 1,
                    });
                }
                if let Some(c) = closing {
                    pieces.push(Task::Chunk(c));
                }
                pieces.push(Task::Chunk("}".to_string()));
            }
            _ => {}
        }
        stack.extend(pieces.into_iter().rev());
    }
    Ok(())
}

/// json.dumps: Python's separators (with an indent: `,` at line ends and `": "`), escapes (`\uXXXX` with
/// surrogate pairs under ensure_ascii; control characters always), floats by `fmt::float_repr`, `[]` and
/// `{}` for empty ones, no final newline. An escaped byte of a file name is `\udcNN` under ensure_ascii
/// and stays as it is without (the encoder that writes the text refuses it).
pub fn dumps(value: &Value, options: &DumpOptions) -> String {
    let mut out = String::new();
    let never: Result<(), std::convert::Infallible> = iterencode(value, options, &mut |piece| {
        out.push_str(&piece);
        Ok(())
    });
    match never {
        Ok(()) => out,
        Err(e) => match e {},
    }
}

/// json.dumps of any serde value (`serde_json::to_value`, then `dumps`).
pub fn dumps_of<T: serde::Serialize>(value: &T, options: &DumpOptions) -> String {
    let value = serde_json::to_value(value)
        .expect("the program's types serialize to JSON (string keys only)");
    dumps(&value, options)
}

/// json.dump(value, file, ..) to a path opened with "w", encoding utf-8. Err is OsError, or
/// UnicodeEncodeError when ensure_ascii is off and a text holds an escaped byte: the file is created
/// first (with the pieces before the bad one in it), and the position in the message is counted in the
/// piece json.dump writes at that point (a key or a string value with its quotes).
pub fn dump_to_file(
    path: &std::path::Path,
    value: &Value,
    options: &DumpOptions,
) -> Result<(), AnyError> {
    let mut written = String::new();
    let mut failure: Option<AnyError> = None;
    let checked = !options.ensure_ascii;
    let _ = iterencode(value, options, &mut |piece: String| -> Result<(), ()> {
        if checked && piece.chars().any(|c| escaped_surrogate(c).is_some()) {
            if let Err(e) = crate::py::text::encode_utf8(&piece) {
                failure = Some(e.into());
                return Err(());
            }
        }
        written.push_str(&piece);
        Ok(())
    });
    crate::py::fs::write_text(path, &written)?;
    match failure {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// json.JSONDecodeError: Display is Python's `Expecting value: line 1 column 1 (char 0)`.
#[derive(Debug, Clone, PartialEq)]
pub struct JSONDecodeError {
    pub msg: String,
    pub pos: usize,
    pub lineno: usize,
    pub colno: usize,
}

impl JSONDecodeError {
    /// `JSONDecodeError(msg, doc, pos)`: the line and column of `pos` (code points) in `doc`.
    fn at(msg: &str, doc: &[char], pos: usize) -> JSONDecodeError {
        let before = &doc[..pos.min(doc.len())];
        let lineno = before.iter().filter(|&&c| c == '\n').count() + 1;
        let colno = match before.iter().rposition(|&c| c == '\n') {
            Some(nl) => pos - nl,
            None => pos + 1,
        };
        JSONDecodeError {
            msg: msg.to_string(),
            pos,
            lineno,
            colno,
        }
    }
}

impl std::fmt::Display for JSONDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: line {} column {} (char {})",
            self.msg, self.lineno, self.colno, self.pos
        )
    }
}

impl std::error::Error for JSONDecodeError {}

impl PyException for JSONDecodeError {
    fn class_name(&self) -> &str {
        "JSONDecodeError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// The deepest nesting CPython's decoder reads (run on the old code: 9997 levels are read, 9998 raise).
const MAX_DEPTH: usize = 9997;

/// What the decoder fails with inside: `Stop` is the scanner's StopIteration ("Expecting value" at that
/// place), `Error` a JSONDecodeError with its message.
enum Fail {
    Stop(usize),
    Error(&'static str, usize),
}

/// A list or a dict the decoder is in the middle of.
enum Open {
    Array(Vec<Value>),
    Object(Map<String, Value>, String),
}

/// CPython's decoder (Modules/_json.c, `scan_once_unicode` and the functions it calls) on the text as
/// code points.
struct Decoder<'a> {
    s: &'a [char],
    /// Where the first value a serde_json value cannot hold (NaN, Infinity, a float beyond a double)
    /// is: Python reads it and goes on, so the error is given only when the rest of the text is good.
    not_finite: std::cell::Cell<Option<usize>>,
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

impl<'a> Decoder<'a> {
    fn at(&self, i: usize) -> Option<char> {
        self.s.get(i).copied()
    }

    fn skip_ws(&self, mut i: usize) -> usize {
        while self.at(i).is_some_and(is_ws) {
            i += 1;
        }
        i
    }

    fn has(&self, i: usize, word: &str) -> bool {
        word.chars()
            .enumerate()
            .all(|(k, c)| self.at(i + k) == Some(c))
    }

    /// `scanstring_unicode`: `end` is the index after the opening quote; gives the text and the index
    /// after the closing quote.
    fn scan_string(&self, end: usize) -> Result<(String, usize), Fail> {
        let len = self.s.len();
        let begin = end - 1;
        let mut out = String::new();
        let mut end = end;
        loop {
            // the end of the string or the next escape
            let mut next = end;
            let mut c = '\0';
            while next < len {
                c = self.s[next];
                if c == '"' || c == '\\' {
                    break;
                } else if (c as u32) <= 0x1f {
                    return Err(Fail::Error("Invalid control character at", next));
                }
                next += 1;
            }
            if !(next < len && (c == '"' || c == '\\')) {
                return Err(Fail::Error("Unterminated string starting at", begin));
            }
            out.extend(&self.s[end..next]);
            next += 1;
            if c == '"' {
                return Ok((out, next));
            }
            if next == len {
                return Err(Fail::Error("Unterminated string starting at", begin));
            }
            let esc = self.s[next];
            if esc != 'u' {
                end = next + 1;
                let ch = match esc {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'b' => '\u{08}',
                    'f' => '\u{0c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return Err(Fail::Error("Invalid \\escape", end - 2)),
                };
                out.push(ch);
                continue;
            }
            next += 1;
            end = next + 4;
            if end >= len {
                return Err(Fail::Error("Invalid \\uXXXX escape", next - 1));
            }
            let mut cp = self
                .hex4(next)
                .ok_or(Fail::Error("Invalid \\uXXXX escape", end - 5))?;
            next = end;
            // a surrogate pair
            if (0xD800..=0xDBFF).contains(&cp)
                && end + 6 < len
                && self.at(next) == Some('\\')
                && self.at(next + 1) == Some('u')
            {
                next += 2;
                end += 6;
                let low = self
                    .hex4(next)
                    .ok_or(Fail::Error("Invalid \\uXXXX escape", end - 5))?;
                if (0xDC00..=0xDFFF).contains(&low) {
                    cp = 0x10000 + (((cp - 0xD800) << 10) | (low - 0xDC00));
                } else {
                    end -= 6;
                }
            }
            out.push(code_point(cp));
        }
    }

    fn hex4(&self, i: usize) -> Option<u32> {
        let mut v = 0u32;
        for k in 0..4 {
            v = (v << 4) | self.at(i + k)?.to_digit(16)?;
        }
        Some(v)
    }

    /// `_match_number_unicode`.
    fn scan_number(&self, start: usize) -> Result<(Value, usize), Fail> {
        let len = self.s.len();
        let digit = |i: usize| self.at(i).is_some_and(|c| c.is_ascii_digit());
        let mut idx = start;
        if self.at(idx) == Some('-') {
            idx += 1;
            if idx >= len {
                return Err(Fail::Stop(start));
            }
        }
        match self.at(idx) {
            Some('1'..='9') => {
                idx += 1;
                while digit(idx) {
                    idx += 1;
                }
            }
            Some('0') => idx += 1,
            _ => return Err(Fail::Stop(start)),
        }
        let mut is_float = false;
        if idx + 1 < len && self.s[idx] == '.' && digit(idx + 1) {
            is_float = true;
            idx += 2;
            while digit(idx) {
                idx += 1;
            }
        }
        if idx + 1 < len && (self.s[idx] == 'e' || self.s[idx] == 'E') {
            let e_start = idx;
            idx += 1;
            if idx + 1 < len && (self.s[idx] == '-' || self.s[idx] == '+') {
                idx += 1;
            }
            while digit(idx) {
                idx += 1;
            }
            if digit(idx - 1) {
                is_float = true;
            } else {
                idx = e_start;
            }
        }
        let text: String = self.s[start..idx].iter().collect();
        let value = if is_float {
            self.float_value(&text, start)
        } else if let Ok(i) = text.parse::<i64>() {
            Value::from(i)
        } else if let Ok(u) = text.parse::<u64>() {
            Value::from(u)
        } else {
            // an int beyond 64 bits: Python keeps it exact; here it becomes a float (a stated limit)
            self.float_value(&text, start)
        };
        Ok((value, idx))
    }

    /// A float of the text (`float(numstr)`); one that is not finite cannot be a serde_json value: it
    /// is noted (see `not_finite`) and stands as null meanwhile.
    fn float_value(&self, text: &str, pos: usize) -> Value {
        match text.parse::<f64>().ok().and_then(Number::from_f64) {
            Some(n) => Value::Number(n),
            None => self.note_not_finite(pos),
        }
    }

    fn note_not_finite(&self, pos: usize) -> Value {
        if self.not_finite.get().is_none() {
            self.not_finite.set(Some(pos));
        }
        Value::Null
    }
}

/// Python reads NaN, Infinity, -Infinity and floats too big for a double (as inf); a serde_json value
/// cannot hold them, so the port refuses them with this message (a stated limit).
const NOT_FINITE: &str = "Out of range float values are not JSON compliant";

/// The character of a `\uXXXX` escape: a lone surrogate U+DC80..U+DCFF is the escaped byte that stands
/// for it (decision `text`); any other lone surrogate, which a `String` cannot hold, is U+FFFD.
fn code_point(cp: u32) -> char {
    if (0xDC80..=0xDCFF).contains(&cp) {
        char::from_u32(cp - 0xDC80 + 0x10DC80).unwrap_or('\u{FFFD}')
    } else {
        char::from_u32(cp).unwrap_or('\u{FFFD}')
    }
}

impl<'a> Decoder<'a> {
    /// The key of a dict entry at `idx` (after `{` or `,` and white space), then the `:` and the white
    /// space after it: gives the key and the index of its value.
    fn scan_key(&self, idx: usize) -> Result<(String, usize), Fail> {
        if self.at(idx) != Some('"') {
            return Err(Fail::Error(
                "Expecting property name enclosed in double quotes",
                idx,
            ));
        }
        let (key, after) = self.scan_string(idx + 1)?;
        let idx = self.skip_ws(after);
        if self.at(idx) != Some(':') {
            return Err(Fail::Error("Expecting ':' delimiter", idx));
        }
        Ok((key, self.skip_ws(idx + 1)))
    }

    /// `scan_once_unicode` at `start`, with lists and dicts kept on a stack of their own.
    fn scan_once(&self, start: usize) -> Result<(Value, usize), Fail> {
        let mut stack: Vec<Open> = Vec::new();
        let mut idx = start;
        loop {
            // read one value at idx: a scalar, or the start of a list or a dict
            let (mut value, mut next) = match self.at(idx) {
                None => return Err(Fail::Stop(idx)),
                Some('"') => {
                    let (s, n) = self.scan_string(idx + 1)?;
                    (Value::String(s), n)
                }
                Some(open @ ('{' | '[')) => {
                    if stack.len() >= MAX_DEPTH {
                        let msg = if open == '{' {
                            DEPTH_OBJECT
                        } else {
                            DEPTH_ARRAY
                        };
                        return Err(Fail::Error(msg, idx));
                    }
                    let inner = self.skip_ws(idx + 1);
                    let close = if open == '{' { '}' } else { ']' };
                    if self.at(inner) == Some(close) {
                        let empty = if open == '{' {
                            Value::Object(Map::new())
                        } else {
                            Value::Array(Vec::new())
                        };
                        (empty, inner + 1)
                    } else if open == '{' {
                        let (key, at) = self.scan_key(inner)?;
                        stack.push(Open::Object(Map::new(), key));
                        idx = at;
                        continue;
                    } else {
                        stack.push(Open::Array(Vec::new()));
                        idx = inner;
                        continue;
                    }
                }
                Some('n') if self.has(idx, "null") => (Value::Null, idx + 4),
                Some('t') if self.has(idx, "true") => (Value::Bool(true), idx + 4),
                Some('f') if self.has(idx, "false") => (Value::Bool(false), idx + 5),
                Some('N') if self.has(idx, "NaN") => (self.note_not_finite(idx), idx + 3),
                Some('I') if self.has(idx, "Infinity") => (self.note_not_finite(idx), idx + 8),
                Some('-') if self.has(idx, "-Infinity") => (self.note_not_finite(idx), idx + 9),
                Some(_) => self.scan_number(idx)?,
            };
            // hand the value to the list or dict it is in, closing those that end here
            loop {
                let Some(open) = stack.last_mut() else {
                    return Ok((value, next));
                };
                let at = self.skip_ws(next);
                match open {
                    Open::Array(items) => {
                        items.push(value);
                        match self.at(at) {
                            Some(']') => {}
                            Some(',') => {
                                idx = self.skip_ws(at + 1);
                                break;
                            }
                            _ => return Err(Fail::Error("Expecting ',' delimiter", at)),
                        }
                    }
                    Open::Object(map, key) => {
                        map.insert(std::mem::take(key), value);
                        match self.at(at) {
                            Some('}') => {}
                            Some(',') => {
                                let (k, value_at) = self.scan_key(self.skip_ws(at + 1))?;
                                *key = k;
                                idx = value_at;
                                break;
                            }
                            _ => return Err(Fail::Error("Expecting ',' delimiter", at)),
                        }
                    }
                }
                // the list or dict ends at `at`
                value = match stack.pop() {
                    Some(Open::Array(items)) => Value::Array(items),
                    Some(Open::Object(map, _)) => Value::Object(map),
                    None => Value::Null,
                };
                next = at + 1;
            }
        }
    }
}

const DEPTH_ARRAY: &str =
    "maximum recursion depth exceeded while decoding a JSON array from a unicode string";
const DEPTH_OBJECT: &str =
    "maximum recursion depth exceeded while decoding a JSON object from a unicode string";

/// json.loads: a port of CPython's decoder, so the same texts are refused with the same message and
/// position (`pos`, `colno` count code points). The last of two equal keys wins (at the place of the
/// first). Limits, as errors: NaN / Infinity and floats beyond a double (Python reads them); an integer
/// outside i64 and u64 becomes a float; a text nested deeper than 9997 levels.
pub fn loads(text: &str) -> Result<Value, JSONDecodeError> {
    let doc: Vec<char> = text.chars().collect();
    if doc.first() == Some(&'\u{feff}') {
        return Err(JSONDecodeError::at(
            "Unexpected UTF-8 BOM (decode using utf-8-sig)",
            &doc,
            0,
        ));
    }
    let decoder = Decoder {
        s: &doc,
        not_finite: std::cell::Cell::new(None),
    };
    let start = decoder.skip_ws(0);
    let (value, end) = decoder.scan_once(start).map_err(|fail| match fail {
        Fail::Stop(pos) => JSONDecodeError::at("Expecting value", &doc, pos),
        Fail::Error(msg, pos) => JSONDecodeError::at(msg, &doc, pos),
    })?;
    let end = decoder.skip_ws(end);
    if end != doc.len() {
        return Err(JSONDecodeError::at("Extra data", &doc, end));
    }
    if let Some(pos) = decoder.not_finite.get() {
        return Err(JSONDecodeError::at(NOT_FINITE, &doc, pos));
    }
    Ok(value)
}

/// json.load(open(path, encoding="utf-8")).
pub fn load_file(path: &std::path::Path) -> Result<Value, AnyError> {
    let text = crate::py::fs::read_text(path, crate::py::text::Errors::Strict)?;
    Ok(loads(&text)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn err(text: &str) -> String {
        loads(text).unwrap_err().to_string()
    }

    #[test]
    fn test_dumps_matches_python_spacing_and_escapes() {
        let v = json!({"b": [1, true, null, "é☃😀\n\u{7f}\"\\/"], "a": {}, "c": []});
        assert_eq!(
            dumps(&v, &DumpOptions::default()),
            r#"{"b": [1, true, null, "\u00e9\u2603\ud83d\ude00\n\u007f\"\\/"], "a": {}, "c": []}"#
        );
        assert_eq!(
            dumps(&v, &DumpOptions::indent(2).unicode()),
            "{\n  \"b\": [\n    1,\n    true,\n    null,\n    \"é☃😀\\n\u{7f}\\\"\\\\/\"\n  ],\n  \"a\": {},\n  \"c\": []\n}"
        );
        assert_eq!(
            dumps(&v, &DumpOptions::default().sorted().compact()),
            r#"{"a":{},"b":[1,true,null,"\u00e9\u2603\ud83d\ude00\n\u007f\"\\/"],"c":[]}"#
        );
        assert_eq!(
            dumps(
                &json!("\u{01}\u{08}\u{0c}"),
                &DumpOptions::default().unicode()
            ),
            r#""\u0001\b\f""#
        );
        assert_eq!(
            dumps(&json!([[], {}]), &DumpOptions::indent(0)),
            "[\n[],\n{}\n]"
        );
    }

    #[test]
    fn test_dumps_numbers_as_python() {
        let v = json!([
            0,
            -5,
            18446744073709551615u64,
            -9223372036854775808i64,
            1.0,
            0.1,
            1e16,
            1e-5,
            -0.0
        ]);
        assert_eq!(
            dumps(&v, &DumpOptions::default()),
            "[0, -5, 18446744073709551615, -9223372036854775808, 1.0, 0.1, 1e+16, 1e-05, -0.0]"
        );
    }

    #[test]
    fn test_dumps_escaped_bytes_of_file_names() {
        let name = "bad\u{10dcfe}.py";
        assert_eq!(
            dumps(&json!(name), &DumpOptions::default()),
            r#""bad\udcfe.py""#
        );
        assert_eq!(
            dumps(&json!(name), &DumpOptions::default().unicode()),
            format!("\"{name}\"")
        );
        // sort_keys orders an escaped byte as the surrogate it stands for: before U+E000 and U+10000
        let v = json!({"\u{10dcfe}": 1, "\u{e000}": 2, "\u{1f600}": 3, "a": 4});
        assert_eq!(
            dumps(&v, &DumpOptions::default().sorted()),
            r#"{"a": 4, "\udcfe": 1, "\ue000": 2, "\ud83d\ude00": 3}"#
        );
    }

    #[test]
    fn test_loads_values_and_duplicate_keys() {
        let v = loads(" {\"a\": 1, \"b\": [true, false, null, -0, 2.5e1, \"x\\u00e9\\ud83d\\ude00\\/\"], \"a\": 3}\n").unwrap();
        assert_eq!(
            dumps(&v, &DumpOptions::default().unicode()),
            r#"{"a": 3, "b": [true, false, null, 0, 25.0, "xé😀/"]}"#
        );
        assert_eq!(loads("\"\\udcfe\"").unwrap(), json!("\u{10dcfe}"));
        assert_eq!(
            loads("18446744073709551616").unwrap(),
            json!(18446744073709551616.0)
        );
    }

    #[test]
    fn test_loads_errors_as_python() {
        assert_eq!(err(""), "Expecting value: line 1 column 1 (char 0)");
        assert_eq!(err("  "), "Expecting value: line 1 column 3 (char 2)");
        assert_eq!(err("[1,]"), "Expecting value: line 1 column 4 (char 3)");
        assert_eq!(
            err("{\"a\":1,}"),
            "Expecting property name enclosed in double quotes: line 1 column 8 (char 7)"
        );
        assert_eq!(
            err("\"\\u12\""),
            "Invalid \\uXXXX escape: line 1 column 3 (char 2)"
        );
        assert_eq!(
            err("\"\\u123x\""),
            "Invalid \\uXXXX escape: line 1 column 3 (char 2)"
        );
        assert_eq!(
            err("\"abc"),
            "Unterminated string starting at: line 1 column 1 (char 0)"
        );
        assert_eq!(
            err("\"a\\x\""),
            "Invalid \\escape: line 1 column 3 (char 2)"
        );
        assert_eq!(
            err("\"a\u{01}\""),
            "Invalid control character at: line 1 column 3 (char 2)"
        );
        assert_eq!(err("-"), "Expecting value: line 1 column 1 (char 0)");
        assert_eq!(err("01"), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(err("1."), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(err("1e5x"), "Extra data: line 1 column 4 (char 3)");
        assert_eq!(
            err("\u{feff}1"),
            "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)"
        );
        assert_eq!(
            err("{\"a\" 1}"),
            "Expecting ':' delimiter: line 1 column 6 (char 5)"
        );
        assert_eq!(
            err("{\"a\":1 \"b\"}"),
            "Expecting ',' delimiter: line 1 column 8 (char 7)"
        );
        assert_eq!(
            err("[1 2]"),
            "Expecting ',' delimiter: line 1 column 4 (char 3)"
        );
        assert_eq!(
            err("{\"é\":\n [1,\n  x]}"),
            "Expecting value: line 3 column 3 (char 13)"
        );
        let e = loads("nul").unwrap_err();
        assert_eq!(
            (e.msg.as_str(), e.pos, e.lineno, e.colno),
            ("Expecting value", 0, 1, 1)
        );
        assert_eq!(e.class_name(), "JSONDecodeError");
    }

    #[test]
    fn test_loads_not_finite_is_refused_after_the_other_errors() {
        // Python reads these; a serde_json value cannot hold them
        assert_eq!(
            err("[1e400]"),
            format!("{NOT_FINITE}: line 1 column 2 (char 1)")
        );
        assert_eq!(
            err("{\"a\": NaN}"),
            format!("{NOT_FINITE}: line 1 column 7 (char 6)")
        );
        // where Python fails later in the text, the same error as Python's
        assert_eq!(
            err("[1, Infinity, x]"),
            "Expecting value: line 1 column 15 (char 14)"
        );
        assert_eq!(err("-1e400 x"), "Extra data: line 1 column 8 (char 7)");
    }

    #[test]
    fn test_loads_depth_limit() {
        let ok = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(loads(&ok).is_ok());
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert_eq!(loads(&deep).unwrap_err().msg, DEPTH_ARRAY);
        let deep = format!(
            "{}1{}",
            "{\"a\":".repeat(MAX_DEPTH + 1),
            "}".repeat(MAX_DEPTH + 1)
        );
        assert_eq!(loads(&deep).unwrap_err().msg, DEPTH_OBJECT);
        // a deep value is written without running out of stack
        let v = loads(&ok).unwrap();
        assert_eq!(dumps(&v, &DumpOptions::default()), ok);
    }

    #[test]
    fn test_dump_to_file_and_load_file() {
        let dir = crate::py::fs::mkdtemp("pyjson").unwrap();
        let path = dir.join("graph.json");
        let v = json!({"k": ["é", 1]});
        dump_to_file(&path, &v, &DumpOptions::indent(2).unicode()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\n  \"k\": [\n    \"é\",\n    1\n  ]\n}"
        );
        assert_eq!(load_file(&path).unwrap(), v);

        // ensure_ascii off: an escaped byte fails in the piece json.dump writes, as Python's file does
        let cases = [
            (json!({"bad\u{10dcfe}.py::k": 1}), DumpOptions::default(), "'utf-8' codec can't encode character '\\udcfe' in position 4: surrogates not allowed", "{"),
            (json!(["ok", "x\u{10dcfe}\u{10dcff}"]), DumpOptions::indent(2), "'utf-8' codec can't encode characters in position 6-7: surrogates not allowed", "[\n  \"ok\""),
            (json!({"a": {"b": ["\u{10dc80}"]}}), DumpOptions::indent(4), "'utf-8' codec can't encode character '\\udc80' in position 15: surrogates not allowed", "{\n    \"a\": {\n        \"b\": "),
            (json!("ab\u{10dcfe}"), DumpOptions::default(), "'utf-8' codec can't encode character '\\udcfe' in position 3: surrogates not allowed", ""),
        ];
        for (value, options, message, written) in cases {
            let e = dump_to_file(&path, &value, &options.unicode()).unwrap_err();
            assert_eq!(e.class_name(), "UnicodeEncodeError");
            assert_eq!(e.to_string(), message);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
        }
        // with ensure_ascii the same value is written
        dump_to_file(&path, &json!("ab\u{10dcfe}"), &DumpOptions::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "\"ab\\udcfe\"");

        std::fs::write(&path, "{\"a\": }").unwrap();
        let e = load_file(&path).unwrap_err();
        assert_eq!(e.class_name(), "JSONDecodeError");
        assert_eq!(e.to_string(), "Expecting value: line 1 column 7 (char 6)");
        let e = load_file(&dir.join("missing.json")).unwrap_err();
        assert_eq!(e.class_name(), "FileNotFoundError");
        crate::py::fs::rmtree(&dir, true).unwrap();
    }
}
