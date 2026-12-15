//! Python's `re` (CPython 3.12) on the crate `fancy-regex`. This is the only module that names the crate.
//!
//! A pattern is written in Python's syntax and turned here, once, into the engine's syntax, so that the
//! rules of Python hold wherever the two engines differ:
//! - `$` without MULTILINE also matches before a final `\n`; `\Z` is the end of the text only;
//! - `\w`, `\W`, `\b`, `\B` use Python's word characters (letters, numbers and `_`); `\s` also takes
//!   `\x1c`..`\x1f`; `.` and the anchors do not depend on the engine's own flags;
//! - VERBOSE keeps white space inside a character class; `[` inside a class and `&&`, `--`, `~~` are
//!   plain characters; a `{` that is not a repeat is a plain character; `(?#..)` is a comment;
//! - the empty-match rule of Python 3.7+ for `finditer`, `findall`, `sub` and `split`;
//! - `lastindex` is the group that closed last.
//!
//! Positions are BYTE offsets into the text (`py::text::char_offset` gives Python's index where a position
//! is output).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use fancy_regex::{Regex, RegexBuilder, RegexInput};

/// re.IGNORECASE | re.MULTILINE | re.DOTALL | re.VERBOSE (`|` joins them; `NONE` is no flag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags(pub u32);
pub const NONE: Flags = Flags(0);
pub const IGNORECASE: Flags = Flags(2);
pub const MULTILINE: Flags = Flags(8);
pub const DOTALL: Flags = Flags(16);
pub const VERBOSE: Flags = Flags(64);
/// re.ASCII (inline `(?a)`): `\w`, `\d`, `\s`, `\b` take ASCII characters only.
const ASCII: Flags = Flags(256);

impl std::ops::BitOr for Flags {
    type Output = Flags;
    fn bitor(self, rhs: Flags) -> Flags {
        Flags(self.0 | rhs.0)
    }
}

impl Flags {
    fn has(self, other: Flags) -> bool {
        self.0 & other.0 != 0
    }
}

/// re.error: an invalid pattern. Display is the message (`bad escape \q at position 3`, or the engine's).
#[derive(Debug, Clone, PartialEq)]
pub struct ReError {
    pub message: String,
    pub pattern: String,
}
impl std::fmt::Display for ReError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ReError {}
impl crate::py::exceptions::PyException for ReError {
    fn class_name(&self) -> &str {
        "error"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

// ---------------------------------------------------------------------------------------------------------
// Translation of Python's syntax into the engine's.

/// The engine's text for Python's word characters (`str.isalnum()` or `_`).
const WORD_UNICODE: &str = r"\p{L}\p{N}_";
const WORD_ASCII: &str = "0-9A-Za-z_";
/// Python's white space: the engine's `\s` and the four separators `\x1c`..`\x1f`.
const SPACE_UNICODE: &str = r"\s\x{1C}-\x{1F}";
const SPACE_ASCII: &str = r"\t\n\x{B}\x{C}\r\x{20}";

/// The state of the flags at one point of the pattern.
#[derive(Debug, Clone, Copy)]
struct Mode {
    ignorecase: bool,
    multiline: bool,
    dotall: bool,
    verbose: bool,
    ascii: bool,
}

impl Mode {
    fn word(&self) -> &'static str {
        if self.ascii {
            WORD_ASCII
        } else {
            WORD_UNICODE
        }
    }
    fn space(&self) -> &'static str {
        if self.ascii {
            SPACE_ASCII
        } else {
            SPACE_UNICODE
        }
    }
    fn digit(&self) -> &'static str {
        if self.ascii {
            "0-9"
        } else {
            r"\d"
        }
    }
}

/// One open group of the pattern while it is translated.
struct Frame {
    /// The mode outside the group, put back at its `)`.
    saved: Mode,
    /// The capture group it is, if it is one.
    capture: Option<usize>,
    /// Where its `(` is in the source.
    open: usize,
}

/// What the translation finds out about the pattern.
struct Translated {
    text: String,
    groups: usize,
    names: Vec<(String, usize)>,
    /// For each group (index 0 unused) the nearest capture group around it.
    parents: Vec<Option<usize>>,
    /// Whether a Unicode `\b` or `\B` was written as look-arounds (see `Inner::ascii_fast`).
    uses_boundary: bool,
}

/// One item of a character class.
enum ClassItem {
    Char(char),
    /// A set such as `\d`: the engine's text inside a class.
    Set(String),
}

struct Translator<'a> {
    src: &'a str,
    chars: Vec<char>,
    pos: usize,
    out: String,
    mode: Mode,
    stack: Vec<Frame>,
    groups: usize,
    names: Vec<(String, usize)>,
    parents: Vec<Option<usize>>,
    /// Write `\b` and `\B` as the engine's own (the same as Python's on ASCII text only).
    native_boundary: bool,
    uses_boundary: bool,
}

fn error_at(src: &str, message: impl Into<String>, pos: usize) -> ReError {
    ReError {
        message: format!("{} at position {}", message.into(), pos),
        pattern: src.to_string(),
    }
}

/// The engine's text for one character: letters and digits as they are, the rest as `\x{..}`.
fn push_literal(out: &mut String, c: char) {
    if c.is_alphanumeric() || c == '_' {
        out.push(c);
    } else {
        out.push_str(&format!("\\x{{{:X}}}", c as u32));
    }
}

fn is_ascii_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
}

fn is_octal(c: char) -> bool {
    ('0'..='7').contains(&c)
}

fn word_boundary(word: &str) -> String {
    format!("(?:(?<=[{w}])(?![{w}])|(?<![{w}])(?=[{w}]))", w = word)
}

fn not_word_boundary(word: &str) -> String {
    // Python's \B never matches in an empty text.
    format!(
        "(?:(?<=[{w}])(?=[{w}])|(?<![{w}])(?![{w}])(?!\\A\\z))",
        w = word
    )
}

impl<'a> Translator<'a> {
    fn new(src: &'a str, flags: Flags, native_boundary: bool) -> Translator<'a> {
        let mode = Mode {
            ignorecase: flags.has(IGNORECASE),
            multiline: flags.has(MULTILINE),
            dotall: flags.has(DOTALL),
            verbose: flags.has(VERBOSE),
            ascii: flags.has(ASCII),
        };
        Translator {
            src,
            chars: src.chars().collect(),
            pos: 0,
            out: String::with_capacity(src.len() * 2),
            mode,
            stack: Vec::new(),
            groups: 0,
            names: Vec::new(),
            parents: vec![None],
            native_boundary,
            uses_boundary: false,
        }
    }

    fn err(&self, message: impl Into<String>, pos: usize) -> ReError {
        error_at(self.src, message, pos)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Up to `max` characters that satisfy `pred`.
    fn take_while(&mut self, max: usize, pred: impl Fn(char) -> bool) -> String {
        let mut s = String::new();
        while s.chars().count() < max {
            match self.peek() {
                Some(c) if pred(c) => {
                    s.push(c);
                    self.pos += 1;
                }
                _ => break,
            }
        }
        s
    }

    fn nearest_capture(&self) -> Option<usize> {
        self.stack.iter().rev().find_map(|f| f.capture)
    }

    fn run(mut self) -> Result<Translated, ReError> {
        // True while nothing but global flags has been read: where `(?i)` and the like may stand.
        let mut at_start = true;
        while let Some(c) = self.next() {
            let start = self.pos - 1;
            if self.mode.verbose && matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}') {
                continue;
            }
            if self.mode.verbose && c == '#' {
                while let Some(c) = self.next() {
                    if c == '\n' {
                        break;
                    }
                }
                continue;
            }
            if c == '(' && self.peek() == Some('?') {
                if self.global_flags(start, at_start)? {
                    continue;
                }
            }
            at_start = false;
            match c {
                '\\' => self.escape(start)?,
                '[' => self.class(start)?,
                '(' => self.group(start)?,
                ')' => {
                    let Some(frame) = self.stack.pop() else {
                        return Err(self.err("unbalanced parenthesis", start));
                    };
                    self.mode = frame.saved;
                    self.out.push(')');
                }
                '.' => self
                    .out
                    .push_str(if self.mode.dotall { "(?s:.)" } else { "[^\\n]" }),
                '^' => self
                    .out
                    .push_str(if self.mode.multiline { "(?m:^)" } else { "\\A" }),
                '$' => self.out.push_str(if self.mode.multiline {
                    "(?m:$)"
                } else {
                    "(?=\\n?\\z)"
                }),
                '{' => self.brace(start)?,
                '*' | '+' | '?' | '|' => self.out.push(c),
                _ => push_literal(&mut self.out, c),
            }
        }
        if let Some(frame) = self.stack.last() {
            return Err(self.err("missing ), unterminated subpattern", frame.open));
        }
        Ok(Translated {
            text: self.out,
            groups: self.groups,
            names: self.names,
            parents: self.parents,
            uses_boundary: self.uses_boundary,
        })
    }

    /// `(?flags)` at the start of the pattern. Returns false when the group is not a global flag group
    /// (nothing is read then).
    fn global_flags(&mut self, start: usize, at_start: bool) -> Result<bool, ReError> {
        let save = self.pos;
        self.pos += 1; // the '?'
        let letters = self.take_while(usize::MAX, |c| "aiLmsux".contains(c));
        if letters.is_empty() || !self.eat(')') {
            self.pos = save;
            return Ok(false);
        }
        if !at_start || !self.stack.is_empty() {
            return Err(self.err("global flags not at the start of the expression", start));
        }
        for c in letters.chars() {
            match c {
                'a' => self.mode.ascii = true,
                'i' => self.mode.ignorecase = true,
                'm' => self.mode.multiline = true,
                's' => self.mode.dotall = true,
                'x' => self.mode.verbose = true,
                'u' => {}
                _ => {
                    return Err(self.err(
                        "bad inline flag: cannot use 'L' flag with a str pattern",
                        start + 2,
                    ))
                }
            }
        }
        if letters.contains('i') {
            self.out.push_str("(?i)");
        }
        Ok(true)
    }

    fn brace(&mut self, start: usize) -> Result<(), ReError> {
        if self.peek() == Some('}') {
            push_literal(&mut self.out, '{');
            return Ok(());
        }
        let save = self.pos;
        let lo = self.take_while(usize::MAX, |c| c.is_ascii_digit());
        let hi = if self.eat(',') {
            Some(self.take_while(usize::MAX, |c| c.is_ascii_digit()))
        } else {
            None
        };
        if !self.eat('}') {
            self.pos = save;
            push_literal(&mut self.out, '{');
            return Ok(());
        }
        let min: u64 = if lo.is_empty() {
            0
        } else {
            lo.parse()
                .map_err(|_| self.err("the repetition number is too large", start + 1))?
        };
        let max: Option<u64> = match &hi {
            None => Some(min),
            Some(h) if h.is_empty() => None,
            Some(h) => Some(
                h.parse()
                    .map_err(|_| self.err("the repetition number is too large", start + 1))?,
            ),
        };
        match max {
            Some(max) if max < min => {
                return Err(self.err("min repeat greater than max repeat", start + 1))
            }
            Some(max) => self.out.push_str(&format!("{{{},{}}}", min, max)),
            None => self.out.push_str(&format!("{{{},}}", min)),
        }
        Ok(())
    }
}

impl<'a> Translator<'a> {
    /// The escapes that stand for one character, in and out of a class (`c` was read after the `\`).
    fn char_escape(&mut self, c: char, start: usize) -> Result<char, ReError> {
        let hex = |t: &mut Self, n: usize, letter: char| -> Result<char, ReError> {
            let digits = t.take_while(n, |d| d.is_ascii_hexdigit());
            if digits.chars().count() != n {
                return Err(t.err(format!("incomplete escape \\{}{}", letter, digits), start));
            }
            let value = u32::from_str_radix(&digits, 16).map_err(|_| t.err("bad escape", start))?;
            char::from_u32(value)
                .ok_or_else(|| t.err(format!("bad escape \\{}{}", letter, digits), start))
        };
        match c {
            'a' => Ok('\u{7}'),
            'f' => Ok('\u{c}'),
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'v' => Ok('\u{b}'),
            'x' => hex(self, 2, 'x'),
            'u' => hex(self, 4, 'u'),
            'U' => hex(self, 8, 'U'),
            'N' => Err(self.err("bad escape \\N: character names are not supported", start)),
            c if is_ascii_letter(c) => Err(self.err(format!("bad escape \\{}", c), start)),
            c => Ok(c),
        }
    }

    /// An octal escape whose first digit `first` was read: up to two more octal digits.
    fn octal(&mut self, first: char, start: usize) -> Result<char, ReError> {
        let mut digits = first.to_string();
        digits.push_str(&self.take_while(2, is_octal));
        let value = u32::from_str_radix(&digits, 8).unwrap_or(0);
        if value > 0o377 {
            return Err(self.err(
                format!("octal escape value \\{} outside of range 0-0o377", digits),
                start,
            ));
        }
        char::from_u32(value).ok_or_else(|| self.err("bad escape", start))
    }

    fn escape(&mut self, start: usize) -> Result<(), ReError> {
        let Some(c) = self.next() else {
            return Err(self.err("bad escape (end of pattern)", start));
        };
        let mode = self.mode;
        match c {
            'A' => self.out.push_str("\\A"),
            'Z' => self.out.push_str("\\z"),
            'b' | 'B' if !mode.ascii && self.native_boundary => {
                self.out.push('\\');
                self.out.push(c);
            }
            'b' => {
                self.uses_boundary |= !mode.ascii;
                self.out.push_str(&word_boundary(mode.word()));
            }
            'B' => {
                self.uses_boundary |= !mode.ascii;
                self.out.push_str(&not_word_boundary(mode.word()));
            }
            'd' => self.out.push_str(&format!("[{}]", mode.digit())),
            'D' => self.out.push_str(&format!("[^{}]", mode.digit())),
            'w' => self.out.push_str(&format!("[{}]", mode.word())),
            'W' => self.out.push_str(&format!("[^{}]", mode.word())),
            's' => self.out.push_str(&format!("[{}]", mode.space())),
            'S' => self.out.push_str(&format!("[^{}]", mode.space())),
            '0' => {
                let ch = self.octal('0', start)?;
                // `\0` takes at most two more digits after the 0.
                push_literal(&mut self.out, ch);
            }
            '1'..='9' => {
                let mut digits = c.to_string();
                if let Some(d) = self.peek().filter(|d| d.is_ascii_digit()) {
                    self.pos += 1;
                    digits.push(d);
                    if is_octal(c) && is_octal(d) && self.peek().is_some_and(is_octal) {
                        let e = self.next().unwrap_or('0');
                        digits.push(e);
                        let value = u32::from_str_radix(&digits, 8).unwrap_or(0);
                        if value > 0o377 {
                            return Err(self.err(
                                format!("octal escape value \\{} outside of range 0-0o377", digits),
                                start,
                            ));
                        }
                        if let Some(ch) = char::from_u32(value) {
                            push_literal(&mut self.out, ch);
                        }
                        return Ok(());
                    }
                }
                let group: usize = digits.parse().unwrap_or(0);
                if group > self.groups {
                    return Err(self.err(format!("invalid group reference {}", group), start + 1));
                }
                if self.stack.iter().any(|f| f.capture == Some(group)) {
                    return Err(self.err("cannot refer to an open group", start));
                }
                self.out.push_str(&format!("(?:\\{})", group));
            }
            c => {
                let ch = self.char_escape(c, start)?;
                push_literal(&mut self.out, ch);
            }
        }
        Ok(())
    }

    /// One escape inside a class (`\` was read at `start`).
    fn class_escape(&mut self, start: usize) -> Result<ClassItem, ReError> {
        let Some(c) = self.next() else {
            return Err(self.err("unterminated character set", start));
        };
        let mode = self.mode;
        Ok(match c {
            'b' => ClassItem::Char('\u{8}'),
            'd' => ClassItem::Set(mode.digit().to_string()),
            'D' => ClassItem::Set(format!("[^{}]", mode.digit())),
            'w' => ClassItem::Set(mode.word().to_string()),
            'W' => ClassItem::Set(format!("[^{}]", mode.word())),
            's' => ClassItem::Set(mode.space().to_string()),
            'S' => ClassItem::Set(format!("[^{}]", mode.space())),
            '0'..='7' => ClassItem::Char(self.octal(c, start)?),
            '8' | '9' => return Err(self.err(format!("bad escape \\{}", c), start)),
            c => ClassItem::Char(self.char_escape(c, start)?),
        })
    }

    fn class(&mut self, start: usize) -> Result<(), ReError> {
        let negate = self.eat('^');
        let first = self.pos;
        let mut body = String::new();
        loop {
            let Some(c) = self.next() else {
                return Err(self.err("unterminated character set", start));
            };
            if c == ']' && self.pos - 1 != first {
                break;
            }
            let item_start = self.pos - 1;
            let code1 = if c == '\\' {
                self.class_escape(item_start)?
            } else {
                ClassItem::Char(c)
            };
            if self.eat('-') {
                let Some(that) = self.next() else {
                    return Err(self.err("unterminated character set", start));
                };
                if that == ']' {
                    push_class_item(&mut body, &code1);
                    push_literal(&mut body, '-');
                    break;
                }
                let code2 = if that == '\\' {
                    self.class_escape(self.pos - 1)?
                } else {
                    ClassItem::Char(that)
                };
                match (&code1, &code2) {
                    (ClassItem::Char(lo), ClassItem::Char(hi)) => {
                        if hi < lo {
                            let text: String = self.chars[item_start..self.pos].iter().collect();
                            return Err(
                                self.err(format!("bad character range {}", text), item_start)
                            );
                        }
                        push_literal(&mut body, *lo);
                        body.push('-');
                        push_literal(&mut body, *hi);
                    }
                    _ => {
                        let text: String = self.chars[item_start..self.pos].iter().collect();
                        return Err(self.err(format!("bad character range {}", text), item_start));
                    }
                }
            } else {
                push_class_item(&mut body, &code1);
            }
        }
        self.out.push('[');
        if negate {
            self.out.push('^');
        }
        self.out.push_str(&body);
        self.out.push(']');
        Ok(())
    }
}

fn push_class_item(body: &mut String, item: &ClassItem) {
    match item {
        ClassItem::Char(c) => push_literal(body, *c),
        ClassItem::Set(s) => body.push_str(s),
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => chars.all(|c| c.is_alphanumeric() || c == '_'),
        _ => false,
    }
}

impl<'a> Translator<'a> {
    fn push_frame(&mut self, capture: Option<usize>, open: usize) {
        self.stack.push(Frame {
            saved: self.mode,
            capture,
            open,
        });
    }

    /// A name up to `end` (`>` or `)`).
    fn read_name(&mut self, end: char, start: usize) -> Result<String, ReError> {
        let mut name = String::new();
        loop {
            match self.next() {
                Some(c) if c == end => break,
                Some(c) => name.push(c),
                None => {
                    let what = if end == '>' {
                        "missing >, unterminated name"
                    } else {
                        "missing ), unterminated name"
                    };
                    return Err(self.err(what, start));
                }
            }
        }
        if name.is_empty() {
            return Err(self.err("missing group name", start));
        }
        Ok(name)
    }

    fn group(&mut self, start: usize) -> Result<(), ReError> {
        if !self.eat('?') {
            self.groups += 1;
            let parent = self.nearest_capture();
            self.parents.push(parent);
            self.push_frame(Some(self.groups), start);
            self.out.push('(');
            return Ok(());
        }
        let Some(c) = self.next() else {
            return Err(self.err("unexpected end of pattern", start + 1));
        };
        match c {
            ':' => {
                self.push_frame(None, start);
                self.out.push_str("(?:");
            }
            '=' | '!' => {
                self.push_frame(None, start);
                self.out.push_str("(?");
                self.out.push(c);
            }
            '>' => {
                self.push_frame(None, start);
                self.out.push_str("(?>");
            }
            '<' => match self.next() {
                Some(d @ ('=' | '!')) => {
                    self.push_frame(None, start);
                    self.out.push_str("(?<");
                    self.out.push(d);
                }
                Some(d) => return Err(self.err(format!("unknown extension ?<{}", d), start + 1)),
                None => return Err(self.err("unexpected end of pattern", start + 2)),
            },
            '#' => loop {
                match self.next() {
                    Some(')') => break,
                    Some(_) => {}
                    None => return Err(self.err("missing ), unterminated comment", start)),
                }
            },
            'P' => match self.next() {
                Some('<') => {
                    let name_start = self.pos;
                    let name = self.read_name('>', name_start)?;
                    if !is_identifier(&name) {
                        return Err(self.err(
                            format!("bad character in group name '{}'", name),
                            name_start,
                        ));
                    }
                    self.groups += 1;
                    if let Some((_, old)) = self.names.iter().find(|(n, _)| *n == name) {
                        return Err(self.err(
                            format!(
                                "redefinition of group name '{}' as group {}; was group {}",
                                name, self.groups, old
                            ),
                            name_start,
                        ));
                    }
                    self.names.push((name.clone(), self.groups));
                    let parent = self.nearest_capture();
                    self.parents.push(parent);
                    self.push_frame(Some(self.groups), start);
                    self.out.push_str(&format!("(?P<{}>", name));
                }
                Some('=') => {
                    let name_start = self.pos;
                    let name = self.read_name(')', name_start)?;
                    if !is_identifier(&name) {
                        return Err(self.err(
                            format!("bad character in group name '{}'", name),
                            name_start,
                        ));
                    }
                    let Some(&(_, index)) = self.names.iter().find(|(n, _)| *n == name) else {
                        return Err(self.err(format!("unknown group name '{}'", name), name_start));
                    };
                    if self.stack.iter().any(|f| f.capture == Some(index)) {
                        return Err(self.err("cannot refer to an open group", name_start));
                    }
                    self.out.push_str(&format!("(?:\\{})", index));
                }
                Some(d) => return Err(self.err(format!("unknown extension ?P{}", d), start + 1)),
                None => return Err(self.err("unexpected end of pattern", start + 2)),
            },
            '(' => {
                let name_start = self.pos;
                let name = self.read_name(')', name_start)?;
                self.push_frame(None, start);
                if name.chars().all(|d| d.is_ascii_digit()) {
                    let index: usize = name.parse().unwrap_or(0);
                    if index == 0 || index > self.groups {
                        return Err(
                            self.err(format!("invalid group reference {}", index), name_start)
                        );
                    }
                    self.out.push_str(&format!("(?({})", index));
                } else {
                    let Some(&(_, index)) = self.names.iter().find(|(n, _)| *n == name) else {
                        return Err(self.err(format!("unknown group name '{}'", name), name_start));
                    };
                    self.out.push_str(&format!("(?({})", index));
                }
            }
            c if "aiLmsux-".contains(c) => {
                self.pos -= 1;
                self.scoped_flags(start)?;
            }
            c => return Err(self.err(format!("unknown extension ?{}", c), start + 1)),
        }
        Ok(())
    }

    /// `(?flags-flags:...)`: the flags hold inside the group only.
    fn scoped_flags(&mut self, start: usize) -> Result<(), ReError> {
        let on = self.take_while(usize::MAX, |c| "aiLmsux".contains(c));
        let off = if self.eat('-') {
            let off = self.take_while(usize::MAX, |c| "aiLmsux".contains(c));
            if off.is_empty() {
                return Err(self.err("missing flag", self.pos));
            }
            if off.chars().any(|c| "aLu".contains(c)) {
                return Err(self.err(
                    "bad inline flag: cannot turn off flags 'a', 'u' and 'L'",
                    self.pos,
                ));
            }
            off
        } else {
            String::new()
        };
        match self.next() {
            Some(':') => {}
            Some(')') => {
                return Err(self.err("global flags not at the start of the expression", start))
            }
            Some(c) => {
                let what = if c.is_alphabetic() {
                    "unknown flag"
                } else {
                    "missing -, : or )"
                };
                return Err(self.err(what, self.pos - 1));
            }
            None => return Err(self.err("missing -, : or )", self.pos)),
        }
        if on.contains('L') {
            return Err(self.err(
                "bad inline flag: cannot use 'L' flag with a str pattern",
                start + 2,
            ));
        }
        self.push_frame(None, start);
        let before = self.mode.ignorecase;
        for c in on.chars() {
            match c {
                'a' => self.mode.ascii = true,
                'i' => self.mode.ignorecase = true,
                'm' => self.mode.multiline = true,
                's' => self.mode.dotall = true,
                'x' => self.mode.verbose = true,
                _ => {}
            }
        }
        for c in off.chars() {
            match c {
                'i' => self.mode.ignorecase = false,
                'm' => self.mode.multiline = false,
                's' => self.mode.dotall = false,
                'x' => self.mode.verbose = false,
                _ => {}
            }
        }
        match (before, self.mode.ignorecase) {
            (false, true) => self.out.push_str("(?i:"),
            (true, false) => self.out.push_str("(?-i:"),
            _ => self.out.push_str("(?:"),
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------
// Compiled patterns.

#[derive(Debug)]
struct Inner {
    source: String,
    flags: Flags,
    /// The pattern in the engine's syntax.
    translated: String,
    ignorecase: bool,
    regex: Regex,
    /// The same pattern with the engine's own `\b` and `\B`, which are Python's on a text that is ASCII
    /// and not empty, and much faster than the look-arounds that are Python's on every text.
    ascii_fast: Option<Regex>,
    groups: usize,
    names: Vec<(String, usize)>,
    parents: Vec<Option<usize>>,
    /// The same pattern that only takes a match that is not empty (Python's `must_advance`); `None` when
    /// the pattern can only match the empty text.
    not_empty: OnceLock<Option<Regex>>,
    /// The pattern followed by the end of the text (`fullmatch`).
    full: OnceLock<Option<Regex>>,
}

/// A compiled pattern (`re.Pattern`): `Send + Sync`, cheap to clone.
#[derive(Debug, Clone)]
pub struct Pattern {
    inner: Arc<Inner>,
}

fn build(text: &str, ignorecase: bool, not_empty: bool) -> Result<Regex, fancy_regex::Error> {
    let mut builder = RegexBuilder::new(text);
    // Python's engine has no limit on backtracking.
    builder.backtrack_limit(usize::MAX);
    builder.case_insensitive(ignorecase);
    if not_empty {
        builder.find_not_empty(true);
    }
    builder.build()
}

/// re.compile. The pattern is Python's syntax; the differences from the engine are settled here, once:
/// `$` without MULTILINE also matches before a final `\n`; `\Z` is the end of the text; `(?P<n>..)`,
/// `(?P=n)`; `\s` `\d` `\w` `\b` are Unicode-aware; alternatives are tried left to right.
pub fn compile(pattern: &str, flags: Flags) -> Result<Pattern, ReError> {
    let translated = Translator::new(pattern, flags, false).run()?;
    let regex = build(&translated.text, flags.has(IGNORECASE), false).map_err(|e| ReError {
        message: e.to_string(),
        pattern: pattern.to_string(),
    })?;
    let ascii_fast = if translated.uses_boundary {
        Translator::new(pattern, flags, true)
            .run()
            .ok()
            .and_then(|fast| build(&fast.text, flags.has(IGNORECASE), false).ok())
    } else {
        None
    };
    Ok(Pattern {
        inner: Arc::new(Inner {
            source: pattern.to_string(),
            flags,
            ignorecase: flags.has(IGNORECASE),
            translated: translated.text,
            regex,
            ascii_fast,
            groups: translated.groups,
            names: translated.names,
            parents: translated.parents,
            not_empty: OnceLock::new(),
            full: OnceLock::new(),
        }),
    })
}

/// For a pattern written in the code (a literal): panics on an invalid one, which is a bug of the program.
/// Module-level patterns are `static X: std::sync::LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"..", re::NONE));`
pub fn pattern(pattern: &str, flags: Flags) -> Pattern {
    match compile(pattern, flags) {
        Ok(p) => p,
        Err(e) => panic!("invalid regular expression {:?}: {}", pattern, e),
    }
}

/// The patterns the module-level functions compiled (Python's `re._cache`, 512 entries).
static CACHE: LazyLock<Mutex<HashMap<(String, u32), Pattern>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const CACHE_MAX: usize = 512;

/// re.compile through the module's cache (what `re.search(pattern, ..)` and `fnmatch` do).
pub(crate) fn compile_cached(pattern: &str, flags: Flags) -> Result<Pattern, ReError> {
    let key = (pattern.to_string(), flags.0);
    if let Some(p) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(p.clone());
    }
    let compiled = compile(pattern, flags)?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= CACHE_MAX {
        cache.clear();
    }
    cache.insert(key, compiled.clone());
    Ok(compiled)
}

fn cached(pattern: &str, flags: Flags) -> Pattern {
    match compile_cached(pattern, flags) {
        Ok(p) => p,
        Err(e) => panic!("invalid regular expression {:?}: {}", pattern, e),
    }
}

/// `pos` made a valid place in `text`: at most its length, moved forward to the start of a character.
fn clamp(text: &str, pos: usize) -> usize {
    let mut pos = pos.min(text.len());
    while !text.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

/// One piece of a replacement template.
enum Piece {
    Text(String),
    Group(usize),
}

impl Pattern {
    fn captures<'t>(
        &self,
        regex: &Regex,
        input: RegexInput<'t, str>,
        text: &'t str,
    ) -> Option<Match<'t>> {
        // A failure of the engine at run time (its stack) is taken as no match.
        let caps = regex.captures_input(input).ok()??;
        let spans = (0..=self.inner.groups)
            .map(|i| caps.get(i).map(|m| (m.start(), m.end())))
            .collect();
        Some(Match {
            text,
            spans,
            pattern: Arc::clone(&self.inner),
        })
    }

    /// The regex for a search in `text`.
    fn regex_for(&self, text: &str) -> &Regex {
        match &self.inner.ascii_fast {
            Some(fast) if !text.is_empty() && text.is_ascii() => fast,
            _ => &self.inner.regex,
        }
    }

    fn not_empty_regex(&self) -> Option<&Regex> {
        self.inner
            .not_empty
            .get_or_init(|| build(&self.inner.translated, self.inner.ignorecase, true).ok())
            .as_ref()
    }

    fn full_regex(&self) -> Option<&Regex> {
        self.inner
            .full
            .get_or_init(|| {
                build(
                    &format!("(?:{})\\z", self.inner.translated),
                    self.inner.ignorecase,
                    false,
                )
                .ok()
            })
            .as_ref()
    }

    /// The matches of `finditer`, `findall`, `sub` and `split`, one after the other.
    fn iter<'p, 't>(&'p self, text: &'t str) -> MatchIter<'p, 't> {
        MatchIter {
            pattern: self,
            regex: self.regex_for(text),
            text,
            pos: 0,
            must_advance: false,
            done: false,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.inner.source
    }

    /// The flags given to `compile` (`.flags` without the ones Python adds itself).
    pub fn flags(&self) -> Flags {
        self.inner.flags
    }

    /// The number of capture groups (`.groups`).
    pub fn groups(&self) -> usize {
        self.inner.groups
    }

    /// The names of the groups and their numbers (`.groupindex`), in the order of the pattern.
    pub fn groupindex(&self) -> Vec<(String, usize)> {
        self.inner.names.clone()
    }

    pub fn search<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.search_from(text, 0)
    }

    /// p.search(text, pos)
    pub fn search_from<'t>(&self, text: &'t str, pos: usize) -> Option<Match<'t>> {
        let pos = clamp(text, pos);
        self.captures(
            self.regex_for(text),
            RegexInput::new(text).from_pos(pos),
            text,
        )
    }

    /// p.match(text): at the start only
    pub fn match_<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.match_from(text, 0)
    }

    /// p.match(text, pos)
    pub fn match_from<'t>(&self, text: &'t str, pos: usize) -> Option<Match<'t>> {
        let pos = clamp(text, pos);
        self.captures(
            self.regex_for(text),
            RegexInput::new(text).from_pos(pos).anchored(true),
            text,
        )
    }

    pub fn fullmatch<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        let regex = self.full_regex()?;
        self.captures(regex, RegexInput::new(text).anchored(true), text)
    }

    /// p.finditer(text): matches that do not overlap, with Python 3.7+'s rule for empty matches.
    pub fn finditer<'t>(&self, text: &'t str) -> Vec<Match<'t>> {
        self.iter(text).collect()
    }

    /// p.findall(text): per match the whole match (no group), group 1 (one group) or all groups
    /// (a group that did not take part is ""), always as a Vec.
    pub fn findall(&self, text: &str) -> Vec<Vec<String>> {
        let groups = self.inner.groups;
        self.iter(text)
            .map(|m| match groups {
                0 => vec![m.as_str().to_string()],
                _ => (1..=groups)
                    .map(|g| m.group(g).unwrap_or("").to_string())
                    .collect(),
            })
            .collect()
    }

    /// p.sub(repl, text, count): `repl` is Python's template (`\1`, `\g<name>`, `\g<1>`, `\n`); count 0 = all.
    pub fn sub(&self, repl: &str, text: &str, count: usize) -> String {
        self.subn(repl, text, count).0
    }

    /// p.sub(function, text, count).
    pub fn sub_with(
        &self,
        repl: &mut dyn FnMut(&Match<'_>) -> String,
        text: &str,
        count: usize,
    ) -> String {
        self.replace(text, count, repl).0
    }

    pub fn subn(&self, repl: &str, text: &str, count: usize) -> (String, usize) {
        let pieces = self.template(repl);
        let mut expand = |m: &Match<'_>| -> String {
            let mut out = String::new();
            for piece in &pieces {
                match piece {
                    Piece::Text(t) => out.push_str(t),
                    Piece::Group(g) => out.push_str(m.group(*g).unwrap_or("")),
                }
            }
            out
        };
        self.replace(text, count, &mut expand)
    }

    fn replace(
        &self,
        text: &str,
        count: usize,
        repl: &mut dyn FnMut(&Match<'_>) -> String,
    ) -> (String, usize) {
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        let mut n = 0;
        let mut matches = self.iter(text);
        while count == 0 || n < count {
            let Some(m) = matches.next() else { break };
            out.push_str(&text[last..m.start()]);
            out.push_str(&repl(&m));
            last = m.end();
            n += 1;
        }
        out.push_str(&text[last..]);
        (out, n)
    }

    /// p.split(text, maxsplit): with groups in the pattern their texts are in the list too (None when the
    /// group did not take part); maxsplit 0 = all.
    pub fn split(&self, text: &str, maxsplit: usize) -> Vec<Option<String>> {
        let mut out = Vec::new();
        let mut last = 0;
        let mut n = 0;
        let mut matches = self.iter(text);
        while maxsplit == 0 || n < maxsplit {
            let Some(m) = matches.next() else { break };
            out.push(Some(text[last..m.start()].to_string()));
            for g in 1..=self.inner.groups {
                out.push(m.group(g).map(str::to_string));
            }
            last = m.end();
            n += 1;
        }
        out.push(Some(text[last..].to_string()));
        out
    }
}

/// Python's empty-match rule (3.7+): after an empty match at `pos` the next one may start at `pos` only
/// when it is not empty; else the search goes on from the next character.
struct MatchIter<'p, 't> {
    pattern: &'p Pattern,
    /// The regex chosen once for the whole text.
    regex: &'p Regex,
    text: &'t str,
    pos: usize,
    must_advance: bool,
    done: bool,
}

impl<'p, 't> MatchIter<'p, 't> {
    fn search(&self, pos: usize) -> Option<Match<'t>> {
        self.pattern.captures(
            self.regex,
            RegexInput::new(self.text).from_pos(pos),
            self.text,
        )
    }
}

impl<'p, 't> Iterator for MatchIter<'p, 't> {
    type Item = Match<'t>;
    fn next(&mut self) -> Option<Match<'t>> {
        if self.done {
            return None;
        }
        let (text, pos) = (self.text, self.pos);
        let found = if self.must_advance {
            let here = self.pattern.not_empty_regex().and_then(|regex| {
                self.pattern.captures(
                    regex,
                    RegexInput::new(text).from_pos(pos).anchored(true),
                    text,
                )
            });
            match here {
                Some(m) => Some(m),
                None => match text[pos..].chars().next() {
                    Some(c) => self.search(pos + c.len_utf8()),
                    None => None,
                },
            }
        } else {
            self.search(pos)
        };
        match found {
            Some(m) => {
                self.must_advance = m.start() == m.end();
                self.pos = m.end();
                Some(m)
            }
            None => {
                self.done = true;
                None
            }
        }
    }
}

impl Pattern {
    fn group_index(&self, name: &str) -> Option<usize> {
        self.inner
            .names
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, i)| *i)
    }

    /// Python's replacement template. A part Python would refuse (a bad escape, an unknown group) is kept
    /// as written: the templates are literals of the program.
    fn template(&self, repl: &str) -> Vec<Piece> {
        let chars: Vec<char> = repl.chars().collect();
        let mut pieces = Vec::new();
        let mut text = String::new();
        let mut i = 0;
        let flush = |text: &mut String, pieces: &mut Vec<Piece>| {
            if !text.is_empty() {
                pieces.push(Piece::Text(std::mem::take(text)));
            }
        };
        while i < chars.len() {
            let c = chars[i];
            if c != '\\' || i + 1 >= chars.len() {
                text.push(c);
                i += 1;
                continue;
            }
            let d = chars[i + 1];
            let start = i;
            i += 2;
            match d {
                'g' => {
                    let close = if chars.get(i) == Some(&'<') {
                        chars[i + 1..]
                            .iter()
                            .position(|&x| x == '>')
                            .map(|p| i + 1 + p)
                    } else {
                        None
                    };
                    let index = close.and_then(|end| {
                        let name: String = chars[i + 1..end].iter().collect();
                        let index = if !name.is_empty() && name.chars().all(|x| x.is_ascii_digit())
                        {
                            name.parse::<usize>().ok()
                        } else {
                            self.group_index(&name)
                        };
                        index.filter(|g| *g <= self.inner.groups).map(|g| (g, end))
                    });
                    match index {
                        Some((g, end)) => {
                            flush(&mut text, &mut pieces);
                            pieces.push(Piece::Group(g));
                            i = end + 1;
                        }
                        None => text.extend(&chars[start..i]),
                    }
                }
                '0' => {
                    let mut digits = String::new();
                    while digits.len() < 2 && chars.get(i).is_some_and(|x| is_octal(*x)) {
                        digits.push(chars[i]);
                        i += 1;
                    }
                    let value = u32::from_str_radix(&digits, 8).unwrap_or(0) & 0xff;
                    text.extend(char::from_u32(value));
                }
                '1'..='9' => {
                    let mut digits = d.to_string();
                    if let Some(&e) = chars.get(i).filter(|x| x.is_ascii_digit()) {
                        if is_octal(d)
                            && is_octal(e)
                            && chars.get(i + 1).is_some_and(|x| is_octal(*x))
                        {
                            digits.push(e);
                            digits.push(chars[i + 1]);
                            i += 2;
                            let value = u32::from_str_radix(&digits, 8).unwrap_or(0);
                            match char::from_u32(value).filter(|_| value <= 0o377) {
                                Some(ch) => text.push(ch),
                                None => text.extend(&chars[start..i]),
                            }
                            continue;
                        }
                        digits.push(e);
                        i += 1;
                    }
                    let g: usize = digits.parse().unwrap_or(usize::MAX);
                    if g <= self.inner.groups {
                        flush(&mut text, &mut pieces);
                        pieces.push(Piece::Group(g));
                    } else {
                        text.extend(&chars[start..i]);
                    }
                }
                'a' => text.push('\u{7}'),
                'b' => text.push('\u{8}'),
                'f' => text.push('\u{c}'),
                'n' => text.push('\n'),
                'r' => text.push('\r'),
                't' => text.push('\t'),
                'v' => text.push('\u{b}'),
                '\\' => text.push('\\'),
                other => {
                    // Not an escape of the template: both characters stay.
                    text.push('\\');
                    text.push(other);
                }
            }
        }
        flush(&mut text, &mut pieces);
        pieces
    }
}

/// re.Match.
#[derive(Debug, Clone)]
pub struct Match<'t> {
    text: &'t str,
    /// The span of each group (0: the whole match); `None` when the group did not take part.
    spans: Vec<Option<(usize, usize)>>,
    pattern: Arc<Inner>,
}

impl<'t> Match<'t> {
    /// m.group(0)
    pub fn as_str(&self) -> &'t str {
        let (s, e) = self.spans[0].unwrap_or((0, 0));
        &self.text[s..e]
    }
    /// m.group(i): None when the group did not take part (or there is no such group)
    pub fn group(&self, index: usize) -> Option<&'t str> {
        let (s, e) = self.span(index)?;
        Some(&self.text[s..e])
    }
    /// m.group("name")
    pub fn name(&self, name: &str) -> Option<&'t str> {
        let (s, e) = self.name_span(name)?;
        Some(&self.text[s..e])
    }
    /// m.groups()
    pub fn groups(&self) -> Vec<Option<&'t str>> {
        (1..self.spans.len()).map(|i| self.group(i)).collect()
    }
    /// Of the whole match, in bytes.
    pub fn start(&self) -> usize {
        self.spans[0].map_or(0, |(s, _)| s)
    }
    pub fn end(&self) -> usize {
        self.spans[0].map_or(0, |(_, e)| e)
    }
    /// m.span(i)
    pub fn span(&self, index: usize) -> Option<(usize, usize)> {
        self.spans.get(index).copied().flatten()
    }
    pub fn name_span(&self, name: &str) -> Option<(usize, usize)> {
        let index = self
            .pattern
            .names
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, i)| *i)?;
        self.span(index)
    }
    /// m.lastindex: the group that closed last (an outer group closes after the groups inside it).
    pub fn last_index(&self) -> Option<usize> {
        let max_end = (1..self.spans.len())
            .filter_map(|i| self.span(i).map(|(_, e)| e))
            .max()?;
        let candidates: Vec<usize> = (1..self.spans.len())
            .filter(|&i| self.span(i).is_some_and(|(_, e)| e == max_end))
            .collect();
        let inside = |inner: usize, outer: usize| {
            let mut p = self.pattern.parents.get(inner).copied().flatten();
            while let Some(g) = p {
                if g == outer {
                    return true;
                }
                p = self.pattern.parents.get(g).copied().flatten();
            }
            false
        };
        candidates
            .iter()
            .copied()
            .filter(|&c| !candidates.iter().any(|&o| o != c && inside(c, o)))
            .max()
    }
    /// The text the match was found in (`m.string`).
    pub fn string(&self) -> &'t str {
        self.text
    }
}

// The module-level functions of `re`: they compile and keep the pattern (a cache by pattern and flags, as
// Python has), and panic on an invalid pattern, which is a literal of the code (a pattern built from data
// goes through `compile`).
pub fn search<'t>(pattern: &str, text: &'t str, flags: Flags) -> Option<Match<'t>> {
    cached(pattern, flags).search(text)
}
pub fn match_<'t>(pattern: &str, text: &'t str, flags: Flags) -> Option<Match<'t>> {
    cached(pattern, flags).match_(text)
}
pub fn fullmatch<'t>(pattern: &str, text: &'t str, flags: Flags) -> Option<Match<'t>> {
    cached(pattern, flags).fullmatch(text)
}
pub fn finditer<'t>(pattern: &str, text: &'t str, flags: Flags) -> Vec<Match<'t>> {
    cached(pattern, flags).finditer(text)
}
pub fn findall(pattern: &str, text: &str, flags: Flags) -> Vec<Vec<String>> {
    cached(pattern, flags).findall(text)
}
pub fn sub(pattern: &str, repl: &str, text: &str, count: usize, flags: Flags) -> String {
    cached(pattern, flags).sub(repl, text, count)
}
pub fn split(pattern: &str, text: &str, maxsplit: usize, flags: Flags) -> Vec<Option<String>> {
    cached(pattern, flags).split(text, maxsplit)
}

/// re.escape (Python 3.7+ rules): a backslash before each of `()[]{}?*+-|^$\.&~#`, white space
/// `\t\n\r\v\f` and the space.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "()[]{}?*+-|^$\\.&~# \t\n\r\u{b}\u{c}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    //! Expected values come from CPython 3.12 (`re` run on the same input).
    use super::*;

    fn spans(p: &Pattern, t: &str) -> Vec<(usize, usize)> {
        p.finditer(t).iter().map(|m| (m.start(), m.end())).collect()
    }

    #[test]
    fn test_dollar_matches_before_final_newline() {
        let p = pattern(r"\.git$", NONE);
        assert_eq!(p.sub("", "repo.git\n", 0), "repo\n");
        assert!(p.search("repo.git\nx").is_none());
        assert_eq!(sub(r"a$", "X", "a\nba\nca", 0, MULTILINE), "X\nbX\ncX");
        assert_eq!(spans(&pattern("$", NONE), "a\n"), vec![(1, 1), (2, 2)]);
    }

    #[test]
    fn test_backslash_z_is_end_of_text() {
        assert!(search(r"\Aab\Z", "ab\n", NONE).is_none());
        assert!(fullmatch(r"\Aab\Z", "ab", NONE).is_some());
        let m = search(
            r"^console_scripts\s*=\s*$(.*?)(?=^\S|\Z)",
            "[x]\nconsole_scripts =\n  a = b:c\n[y]\n",
            MULTILINE | DOTALL,
        )
        .unwrap();
        assert_eq!(m.group(1), Some("\n  a = b:c\n"));
    }

    #[test]
    fn test_empty_match_rule_of_python_37() {
        let p = pattern("x*", NONE);
        assert_eq!(p.sub("-", "abxd", 0), "-a-b--d-");
        assert_eq!(
            spans(&p, "abxd"),
            vec![(0, 0), (1, 1), (2, 3), (3, 3), (4, 4)]
        );
        assert_eq!(pattern("(?:|a)", NONE).sub("-", "aba", 0), "---b---");
        let parts: Vec<Option<String>> = vec!["", "a", "b", "", "d", ""]
            .into_iter()
            .map(|s| Some(s.to_string()))
            .collect();
        assert_eq!(p.split("abxd", 0), parts);
        assert_eq!(pattern(r"\s*", NONE).sub("-", "a b", 0), "-a--b-");
    }

    #[test]
    fn test_word_classes_follow_python() {
        let words: Vec<String> = findall(r"\w+", "café naïve_x ½ ²3 a\u{301}b", NONE)
            .into_iter()
            .map(|v| v[0].clone())
            .collect();
        assert_eq!(words, vec!["café", "naïve_x", "½", "²3", "a", "b"]);
        assert_eq!(
            sub(r"\s+", "_", "a\x1cb\u{a0}c\u{2003}d\te", 0, NONE),
            "a_b_c_d_e"
        );
        assert_eq!(sub(r"\b", "|", "héllo wörld", 0, NONE), "|héllo| |wörld|");
        assert_eq!(sub(r"\b", "|", "hello world", 0, NONE), "|hello| |world|");
        assert_eq!(sub(r"\B", "|", "ab c", 0, NONE), "a|b c");
        assert!(search(r"\B", "", NONE).is_none());
        assert_eq!(
            findall(r"(?a)\w+", "café", NONE),
            vec![vec!["caf".to_string()]]
        );
    }

    #[test]
    fn test_groups_templates_and_lastindex() {
        let p = pattern(r"(?P<a>x)(?P<b>y)?(?P=a)", NONE);
        assert_eq!(p.sub(r"\g<b>|\g<a>", "xx xyx", 0), "|x y|x");
        let m = p.search("xx").unwrap();
        assert_eq!(m.groups(), vec![Some("x"), None]);
        assert_eq!(m.name("a"), Some("x"));
        assert_eq!(m.last_index(), Some(1));
        assert_eq!(
            search("((a)(b?))", "a", NONE).unwrap().last_index(),
            Some(1)
        );
        assert_eq!(search("(a)|(b)", "b", NONE).unwrap().last_index(), Some(2));
        assert_eq!(
            sub(r"(\w)\1", r"[\1]", "hello aabb", 0, NONE),
            "he[l]o [a][b]"
        );
        assert_eq!(sub("(a)(b)?", r"\2-\1", "a", 0, NONE), "-a");
        assert_eq!(sub("-", r"\-\g<0>", "a-b", 0, NONE), r"a\--b");
        assert_eq!(sub(r"\n", r"\\n\t", "a\nb", 0, NONE), "a\\n\tb");
        assert_eq!(
            findall(r"(a)|(b)", "ab", NONE),
            vec![
                vec!["a".to_string(), String::new()],
                vec![String::new(), "b".to_string()]
            ]
        );
        assert_eq!(
            pattern("(,)", NONE).split("a,b", 0),
            vec![Some("a".into()), Some(",".into()), Some("b".into())]
        );
    }

    #[test]
    fn test_classes_braces_and_verbose() {
        assert_eq!(
            findall(r"[&~[|-]+", "a[&~|-]b", NONE),
            vec![vec!["[&~|-".to_string()]]
        );
        assert_eq!(
            findall(r"[[]&&~~--]+", "x[&&~~--]]]", NONE),
            vec![vec!["[&&~~--]]]".to_string()]]
        );
        assert_eq!(
            findall(r"[]a]+", "]a]b", NONE),
            vec![vec!["]a]".to_string()]]
        );
        assert_eq!(
            sub(r"x{2,}|y{,2}|z{1}|w{}|v{a}", "#", "xxx w{} v{a}", 0, NONE),
            "## ### ###"
        );
        let p = pattern(
            "\n    (\\d+)   # number\n    [ ]x    # space then x\n",
            VERBOSE,
        );
        assert_eq!(p.fullmatch("12 x").unwrap().group(1), Some("12"));
        assert_eq!(sub("a.c", "-", "a\nc abc", 0, NONE), "a\nc -");
        assert_eq!(sub("a.c", "-", "a\nc", 0, DOTALL), "-");
        assert!(search("STRASSE", "straße", IGNORECASE).is_none());
        assert_eq!(sub("[a-z]+", "-", "ABC def", 0, IGNORECASE), "- -");
    }

    #[test]
    fn test_match_fullmatch_and_positions() {
        assert_eq!(fullmatch("a|ab", "ab", NONE).map(|m| m.end()), Some(2));
        assert_eq!(match_("a|ab", "ab", NONE).map(|m| m.end()), Some(1));
        let p = pattern("b", NONE);
        assert!(p.match_("ab").is_none());
        assert_eq!(p.match_from("ab", 1).map(|m| m.start()), Some(1));
        assert!(pattern("^b", NONE).search_from("ab", 1).is_none());
        assert_eq!(
            pattern(r"(?<=a)b", NONE)
                .search_from("ab", 1)
                .map(|m| m.start()),
            Some(1)
        );
        assert_eq!(
            pattern("$", NONE).search_from("ab", 10).map(|m| m.start()),
            Some(2)
        );
    }

    #[test]
    fn test_errors_have_python_text() {
        let cases = [
            ("(a", "missing ), unterminated subpattern at position 0"),
            ("a)", "unbalanced parenthesis at position 1"),
            (r"\q", r"bad escape \q at position 0"),
            ("[a", "unterminated character set at position 0"),
            (r"\2(a)", "invalid group reference 2 at position 1"),
            ("b{3,2}", "min repeat greater than max repeat at position 2"),
            (
                "(?i)a(?m)",
                "global flags not at the start of the expression at position 5",
            ),
            ("[z-a]", "bad character range z-a at position 1"),
        ];
        for (p, text) in cases {
            let e = compile(p, NONE).unwrap_err();
            assert_eq!(e.to_string(), text, "{}", p);
            assert_eq!(crate::py::exceptions::PyException::class_name(&e), "error");
        }
    }

    #[test]
    fn test_escape() {
        assert_eq!(escape("a.b*c d-e_f/g"), r"a\.b\*c\ d\-e_f/g");
        assert!(search(&format!("`{}`", escape("a+b")), "x `a+b` y", NONE).is_some());
    }
}
