//! Python's `str` methods where Rust's nearest method gives another result, and the UTF-8 / latin-1
//! codecs with CPython's error rules and texts.
//!
//! Lengths and positions here count code points, as Python's `str` does.

use crate::py::exceptions::BuiltinError;

mod tables;

/// True when `c` lies in one of the inclusive ranges of `table` (sorted, not overlapping).
fn in_table(table: &[(u32, u32)], c: char) -> bool {
    let cp = c as u32;
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < cp {
                std::cmp::Ordering::Less
            } else if lo > cp {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

// ---- one character, as CPython 3.12 sees it

/// `c.isspace()`: Rust's White_Space plus `\x1c`..`\x1f`.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() != in_table(tables::SPACE_FLIP, c)
}

fn char_is_alpha(c: char) -> bool {
    c.is_alphabetic() != in_table(tables::ALPHA_FLIP, c)
}

fn char_is_alnum(c: char) -> bool {
    c.is_alphanumeric() != in_table(tables::ALNUM_FLIP, c)
}

fn char_is_digit(c: char) -> bool {
    c.is_numeric() != in_table(tables::DIGIT_FLIP, c)
}

fn char_is_upper(c: char) -> bool {
    c.is_uppercase() != in_table(tables::UPPER_FLIP, c)
}

fn char_is_lower(c: char) -> bool {
    c.is_lowercase() != in_table(tables::LOWER_FLIP, c)
}

fn char_is_title(c: char) -> bool {
    in_table(tables::TITLE, c)
}

fn char_is_xid_start(c: char) -> bool {
    c.is_alphabetic() != in_table(tables::XID_START_FLIP, c)
}

fn char_is_xid_continue(c: char) -> bool {
    c.is_alphanumeric() != in_table(tables::XID_CONTINUE_FLIP, c)
}

/// `c.isprintable()` of one character (what `repr()` writes as it is). An escaped byte of a file name
/// (`is_escaped_byte`) stands for a surrogate, which is not printable.
pub fn is_printable(c: char) -> bool {
    !is_escaped_byte(c) && !in_table(tables::NOT_PRINTABLE, c)
}

// ---- strip

/// `s.strip()`
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `s.lstrip()`
pub fn lstrip(s: &str) -> &str {
    s.trim_start_matches(is_space)
}

/// `s.rstrip()`
pub fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

/// `s.strip(chars)`
pub fn strip_chars<'a>(s: &'a str, chars: &str) -> &'a str {
    s.trim_matches(|c: char| chars.contains(c))
}

/// `s.lstrip(chars)`
pub fn lstrip_chars<'a>(s: &'a str, chars: &str) -> &'a str {
    s.trim_start_matches(|c: char| chars.contains(c))
}

/// `s.rstrip(chars)`
pub fn rstrip_chars<'a>(s: &'a str, chars: &str) -> &'a str {
    s.trim_end_matches(|c: char| chars.contains(c))
}

// ---- split

/// `s.split()`: runs of white space (Python's list) separate the words; no empty words.
pub fn split_whitespace(s: &str) -> Vec<&str> {
    s.split(is_space).filter(|w| !w.is_empty()).collect()
}

/// `s.split(sep)` / `s.split(sep, maxsplit)`. Python refuses an empty `sep` (`ValueError: empty
/// separator`); no caller passes one, and here it gives `[s]`.
pub fn split<'a>(s: &'a str, sep: &str, maxsplit: Option<usize>) -> Vec<&'a str> {
    if sep.is_empty() {
        return vec![s];
    }
    match maxsplit {
        None => s.split(sep).collect(),
        Some(n) => s.splitn(n.saturating_add(1), sep).collect(),
    }
}

/// `s.rsplit(sep)` / `s.rsplit(sep, maxsplit)`, the parts in reading order. An empty `sep` gives `[s]`
/// (Python: `ValueError`).
pub fn rsplit<'a>(s: &'a str, sep: &str, maxsplit: Option<usize>) -> Vec<&'a str> {
    if sep.is_empty() {
        return vec![s];
    }
    let mut parts: Vec<&str> = match maxsplit {
        None => s.rsplit(sep).collect(),
        Some(n) => s.rsplitn(n.saturating_add(1), sep).collect(),
    };
    parts.reverse();
    parts
}

/// A line end of `str.splitlines`: `\n`, `\r`, `\v`, `\f`, `\x1c`, `\x1d`, `\x1e`, `\x85`, U+2028, U+2029
/// (`\r\n` is one line end, handled by the caller).
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\x0b'
            | '\x0c'
            | '\x1c'
            | '\x1d'
            | '\x1e'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// `s.splitlines(keepends)`: Python's line ends, `\r\n` as one; no last empty line after a final line end.
pub fn splitlines(s: &str, keepends: bool) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut iter = s.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if !is_line_break(c) {
            continue;
        }
        let mut end = i + c.len_utf8();
        if c == '\r' {
            if let Some(&(_, '\n')) = iter.peek() {
                iter.next();
                end += 1;
            }
        }
        lines.push(if keepends {
            &s[start..end]
        } else {
            &s[start..i]
        });
        start = end;
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// `s.expandtabs(tabsize)`: the column starts again after `\n` and `\r`; a tab size of 0 drops the tabs.
pub fn expandtabs(s: &str, tabsize: usize) -> String {
    let mut out = String::with_capacity(s.len());
    let mut column = 0usize;
    for c in s.chars() {
        match c {
            '\t' => {
                if tabsize > 0 {
                    let pad = tabsize - column % tabsize;
                    out.extend(std::iter::repeat_n(' ', pad));
                    column += pad;
                }
            }
            '\n' | '\r' => {
                out.push(c);
                column = 0;
            }
            _ => {
                out.push(c);
                column += 1;
            }
        }
    }
    out
}

// ---- predicates of a whole string

/// `s.isupper()`: at least one cased character, and none in lower or title case.
pub fn is_upper(s: &str) -> bool {
    let mut cased = false;
    for c in s.chars() {
        if char_is_lower(c) || char_is_title(c) {
            return false;
        }
        if char_is_upper(c) {
            cased = true;
        }
    }
    cased
}

/// `s.islower()`: at least one cased character, and none in upper or title case.
pub fn is_lower(s: &str) -> bool {
    let mut cased = false;
    for c in s.chars() {
        if char_is_upper(c) || char_is_title(c) {
            return false;
        }
        if char_is_lower(c) {
            cased = true;
        }
    }
    cased
}

/// `s.isalnum()`: not empty, every character a letter or a number.
pub fn is_alnum(s: &str) -> bool {
    !s.is_empty() && s.chars().all(char_is_alnum)
}

/// `s.isalpha()`: not empty, every character a letter (categories Lu, Ll, Lt, Lm, Lo).
pub fn is_alpha(s: &str) -> bool {
    !s.is_empty() && s.chars().all(char_is_alpha)
}

/// `s.isdigit()`: not empty, every character a digit (`²` too, `½` not).
pub fn is_digit(s: &str) -> bool {
    !s.is_empty() && s.chars().all(char_is_digit)
}

/// `s.isidentifier()`: XID_Start or `_` first, then XID_Continue (no keyword check, as Python).
pub fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) if char_is_xid_start(first) => chars.all(char_is_xid_continue),
        _ => false,
    }
}

// ---- lengths and positions in code points

/// `len(s)`
pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Python's index of a slice bound: a negative one counts from the end; clipped to `0..=len`.
fn clip_index(index: Option<i64>, len: usize, default: usize) -> usize {
    match index {
        None => default,
        Some(i) if i < 0 => {
            let back = i.unsigned_abs();
            if back >= len as u64 {
                0
            } else {
                len - back as usize
            }
        }
        Some(i) => (i as u64).min(len as u64) as usize,
    }
}

/// `s[start:end]` in code points; negative numbers count from the end; out of range is clipped.
pub fn slice(s: &str, start: Option<i64>, end: Option<i64>) -> &str {
    let len = char_len(s);
    let from = clip_index(start, len, 0);
    let to = clip_index(end, len, len);
    if from >= to {
        return "";
    }
    let begin = byte_offset(s, from);
    let stop = begin + byte_offset(&s[begin..], to - from);
    &s[begin..stop]
}

/// The Python index (in code points) of the byte position `byte_index` (clipped to the end; a position
/// inside a character counts that character as before it).
pub fn char_offset(s: &str, byte_index: usize) -> usize {
    s.char_indices()
        .take_while(|&(i, _)| i < byte_index)
        .count()
}

/// The byte position of the Python index `char_index` (clipped to the end).
pub fn byte_offset(s: &str, char_index: usize) -> usize {
    s.char_indices().nth(char_index).map_or(s.len(), |(i, _)| i)
}

/// `s.find(sub)` as a code point index; `None` for Python's -1.
pub fn find(s: &str, sub: &str) -> Option<usize> {
    s.find(sub).map(|i| char_offset(s, i))
}

/// `s.rfind(sub)` as a code point index; `None` for Python's -1.
pub fn rfind(s: &str, sub: &str) -> Option<usize> {
    s.rfind(sub).map(|i| char_offset(s, i))
}

/// `s.ljust(width)`: spaces added up to `width` code points.
pub fn ljust(s: &str, width: usize) -> String {
    let len = char_len(s);
    let mut out = String::with_capacity(s.len() + width.saturating_sub(len));
    out.push_str(s);
    out.extend(std::iter::repeat_n(' ', width.saturating_sub(len)));
    out
}

/// `shlex.quote(s)`: `''` for an empty text, the text itself when it holds only ASCII word characters
/// and `@%+=:,./-`, else the text in single quotes with each `'` written `'"'"'`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

// ---- codecs

/// The `errors=` rule of `bytes.decode("utf-8", errors=..)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Errors {
    Strict,
    Replace,
    Ignore,
    SurrogateEscape,
}

/// The first code point of the escaped bytes: byte 0xNN is U+10DC00 + 0xNN (Python's U+DC00 + 0xNN).
const ESCAPE_BASE: u32 = 0x10_DC00;

/// The code point that stands for the byte `b` (0x80..=0xFF) of a text that is not UTF-8.
fn escape_byte(b: u8) -> char {
    char::from_u32(ESCAPE_BASE + u32::from(b)).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// The code point Python holds for `c`: an escaped byte is its lone surrogate U+DC80..U+DCFF.
fn python_code_point(c: char) -> u32 {
    if is_escaped_byte(c) {
        c as u32 - ESCAPE_BASE + 0xDC00
    } else {
        c as u32
    }
}

/// How CPython writes one character in the text of a UnicodeEncodeError: `\xNN`, `\uNNNN`, `\UNNNNNNNN`.
fn encode_error_char(c: char) -> String {
    let cp = python_code_point(c);
    if cp <= 0xFF {
        format!("\\x{cp:02x}")
    } else if cp <= 0xFFFF {
        format!("\\u{cp:04x}")
    } else {
        format!("\\U{cp:08x}")
    }
}

/// `UnicodeEncodeError` as CPython words it, for the code points `start..end` of `chars`.
fn encode_error(
    codec: &str,
    chars: &[char],
    start: usize,
    end: usize,
    reason: &str,
) -> BuiltinError {
    let message = if end == start + 1 {
        format!(
            "'{codec}' codec can't encode character '{}' in position {start}: {reason}",
            encode_error_char(chars[start])
        )
    } else {
        format!(
            "'{codec}' codec can't encode characters in position {start}-{}: {reason}",
            end - 1
        )
    };
    BuiltinError::UnicodeEncodeError(message)
}

/// `UnicodeDecodeError` as CPython words it, for the bytes `start..end` of `bytes`.
fn decode_error(bytes: &[u8], start: usize, end: usize, reason: &str) -> BuiltinError {
    let message = if end == start + 1 {
        format!(
            "'utf-8' codec can't decode byte 0x{:02x} in position {start}: {reason}",
            bytes[start]
        )
    } else {
        format!(
            "'utf-8' codec can't decode bytes in position {start}-{}: {reason}",
            end - 1
        )
    };
    BuiltinError::UnicodeDecodeError(message)
}

/// `bytes.decode("utf-8", errors=..)`. A bad sequence is the same "maximal subpart" in both languages.
/// Strict fails with CPython's text (`'utf-8' codec can't decode byte 0xff in position 0: invalid start
/// byte`); Replace writes U+FFFD for each bad sequence; Ignore drops it; SurrogateEscape writes each bad
/// byte 0xNN as U+10DCNN (the form of `py::path::to_text`, see `is_escaped_byte`).
pub fn decode_utf8(bytes: &[u8], errors: Errors) -> Result<String, BuiltinError> {
    if errors == Errors::Strict {
        return match std::str::from_utf8(bytes) {
            Ok(text) => Ok(text.to_string()),
            Err(e) => {
                let start = e.valid_up_to();
                Err(match e.error_len() {
                    None => decode_error(bytes, start, bytes.len(), "unexpected end of data"),
                    Some(len) => {
                        let first = bytes[start];
                        let reason = if (0x80..0xC2).contains(&first) || first > 0xF4 {
                            "invalid start byte"
                        } else {
                            "invalid continuation byte"
                        };
                        decode_error(bytes, start, start + len, reason)
                    }
                })
            }
        };
    }
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        let bad = chunk.invalid();
        if bad.is_empty() {
            continue;
        }
        match errors {
            Errors::Replace => out.push(char::REPLACEMENT_CHARACTER),
            Errors::SurrogateEscape => out.extend(bad.iter().map(|&b| escape_byte(b))),
            Errors::Ignore | Errors::Strict => {}
        }
    }
    Ok(out)
}

/// `bytes.decode("latin-1")`: each byte is the code point of the same number; never fails.
pub fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// True for U+10DC80..=U+10DCFF: the code points that stand for Python's lone surrogates U+DC80..U+DCFF,
/// which `py::path::to_text` writes for the bytes of a name that is not UTF-8 (decision `text`).
pub fn is_escaped_byte(c: char) -> bool {
    (ESCAPE_BASE + 0x80..=ESCAPE_BASE + 0xFF).contains(&(c as u32))
}

/// `s.encode("utf-8")`, strict: an escaped byte is a surrogate to Python, which UTF-8 refuses
/// (`'utf-8' codec can't encode character '\udcfe' in position 4: surrogates not allowed`, or
/// `can't encode characters in position 2-3: ..` for a run of them; positions in code points).
pub fn encode_utf8(s: &str) -> Result<Vec<u8>, BuiltinError> {
    if !s.chars().any(is_escaped_byte) {
        return Ok(s.as_bytes().to_vec());
    }
    let chars: Vec<char> = s.chars().collect();
    let start = chars.iter().position(|&c| is_escaped_byte(c)).unwrap_or(0);
    let run = chars[start..]
        .iter()
        .take_while(|&&c| is_escaped_byte(c))
        .count();
    Err(encode_error(
        "utf-8",
        &chars,
        start,
        start + run,
        "surrogates not allowed",
    ))
}

/// `s.encode("latin-1")`, strict: Err is UnicodeEncodeError (`'latin-1' codec can't encode character
/// '☃' in position 5: ordinal not in range(256)`, or `characters in position 3-4` for a run of
/// characters that do not fit; an escaped byte is written `\udcNN`).
pub fn encode_latin1(s: &str) -> Result<Vec<u8>, BuiltinError> {
    let mut out = Vec::with_capacity(s.len());
    for (i, c) in s.chars().enumerate() {
        match u8::try_from(c as u32) {
            Ok(b) => out.push(b),
            Err(_) => {
                let all: Vec<char> = s.chars().collect();
                let run = all[i..].iter().take_while(|&&c| c as u32 > 0xFF).count();
                return Err(encode_error(
                    "latin-1",
                    &all,
                    i,
                    i + run,
                    "ordinal not in range(256)",
                ));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values are CPython 3.12's.

    #[test]
    fn text_strip_and_split() {
        assert_eq!(strip("\x1c\u{3000} a b \u{85}\u{a0}"), "a b");
        assert_eq!(
            split_whitespace(" a\x1fb  c\u{2028}d "),
            ["a", "b", "c", "d"]
        );
        assert_eq!(rsplit("a.b.c", ".", Some(1)), ["a.b", "c"]);
        assert_eq!(split("a.b.c", ".", Some(1)), ["a", "b.c"]);
        assert_eq!(split("a..b", ".", None), ["a", "", "b"]);
        assert_eq!(split("", ".", None), [""]);
        assert_eq!(strip_chars("xxaxyx", "xy"), "a");
        assert_eq!(rstrip_chars("a/b//", "/"), "a/b");
    }

    #[test]
    fn text_splitlines() {
        assert_eq!(
            splitlines("a\nb\r\nc\rd\x0be\x1cf\u{2028}g\n", false),
            ["a", "b", "c", "d", "e", "f", "g"]
        );
        assert_eq!(
            splitlines("a\nb\r\nc\r\r\n", true),
            ["a\n", "b\r\n", "c\r", "\r\n"]
        );
        assert!(splitlines("", false).is_empty());
        assert_eq!(splitlines("\n", false), [""]);
    }

    #[test]
    fn text_expandtabs() {
        assert_eq!(
            expandtabs("a\tbc\td\n\tx\r12345678\ty", 8),
            "a       bc      d\n        x\r12345678        y"
        );
        assert_eq!(expandtabs("ab\t\tc", 4), "ab      c");
    }

    #[test]
    fn text_predicates() {
        let upper: Vec<bool> = ["ABC", "AB1", "123", "\u{1c5}A", "\u{216b}A"]
            .iter()
            .map(|s| is_upper(s))
            .collect();
        assert_eq!(upper, [true, true, false, false, true]);
        let lower: Vec<bool> = ["\u{1d43}", "\u{aa}", "a\u{1c5}"]
            .iter()
            .map(|s| is_lower(s))
            .collect();
        assert_eq!(lower, [true, true, false]);
        assert!(is_upper("\u{3a3}"));
        let alpha: Vec<bool> = ["abc", "", "\u{345}", "\u{216b}", "\u{915}\u{94d}"]
            .iter()
            .map(|s| is_alpha(s))
            .collect();
        assert_eq!(alpha, [true, false, false, false, false]);
        assert!(is_alnum("ab1"));
        assert!(is_digit("\u{b2}"));
        assert!(!is_digit("\u{bd}"));
        assert!(is_alnum("\u{bd}"));
        assert!(is_digit("\u{661}"));
        let ident: Vec<bool> = [
            "_a1",
            "1a",
            "a-b",
            "\u{fb01}x",
            "a\u{b7}",
            "\u{b7}a",
            "\u{2118}x",
            "",
        ]
        .iter()
        .map(|s| is_identifier(s))
        .collect();
        assert_eq!(ident, [true, false, false, true, true, false, true, false]);
        assert!(is_space('\x1f'));
        assert!(!is_space('\u{200b}'));
    }

    #[test]
    fn text_positions() {
        let s = "h\u{e9}llo";
        assert_eq!(slice(s, Some(1), Some(3)), "\u{e9}l");
        assert_eq!(slice(s, Some(-3), None), "llo");
        assert_eq!(slice(s, None, Some(-10)), "");
        assert_eq!(slice(s, Some(4), Some(2)), "");
        assert_eq!(slice(s, Some(-2), Some(-1)), "l");
        assert_eq!(find(s, "l"), Some(2));
        assert_eq!(rfind(s, "l"), Some(3));
        assert_eq!(find(s, "z"), None);
        assert_eq!(find("ab", ""), Some(0));
        assert_eq!(rfind("ab", ""), Some(2));
        assert_eq!(char_len(s), 5);
        assert_eq!(char_offset(s, 3), 2);
        assert_eq!(byte_offset(s, 2), 3);
        assert_eq!(byte_offset(s, 99), s.len());
        assert_eq!(ljust("\u{e9}", 3), "\u{e9}  ");
    }

    #[test]
    fn text_shlex_quote() {
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("a/b.c"), "a/b.c");
        assert_eq!(shlex_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(shlex_quote("\u{e9}"), "'\u{e9}'");
    }

    /// The text of a codec error (matched here so that the test does not lean on `Display`).
    fn message(e: &BuiltinError) -> String {
        match e {
            BuiltinError::UnicodeDecodeError(m) | BuiltinError::UnicodeEncodeError(m) => m.clone(),
            other => format!("{other:?}"),
        }
    }

    fn decode_err(bytes: &[u8]) -> String {
        message(&decode_utf8(bytes, Errors::Strict).unwrap_err())
    }

    #[test]
    fn text_decode_utf8() {
        assert_eq!(
            decode_err(b"\xff"),
            "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
        );
        assert_eq!(
            decode_err(b"a\xe2\x82"),
            "'utf-8' codec can't decode bytes in position 1-2: unexpected end of data"
        );
        assert_eq!(
            decode_err(b"a\xe2\x82b"),
            "'utf-8' codec can't decode bytes in position 1-2: invalid continuation byte"
        );
        assert_eq!(
            decode_err(b"\xe2a"),
            "'utf-8' codec can't decode byte 0xe2 in position 0: invalid continuation byte"
        );
        assert_eq!(
            decode_err(b"\xed\xa0\x80"),
            "'utf-8' codec can't decode byte 0xed in position 0: invalid continuation byte"
        );
        assert_eq!(
            decode_err(b"\xc3"),
            "'utf-8' codec can't decode byte 0xc3 in position 0: unexpected end of data"
        );
        assert_eq!(
            decode_err(b"ab\x80\x80c"),
            "'utf-8' codec can't decode byte 0x80 in position 2: invalid start byte"
        );
        assert_eq!(
            decode_utf8(b"\xed\xa0\x80", Errors::Replace).unwrap(),
            "\u{fffd}\u{fffd}\u{fffd}"
        );
        assert_eq!(
            decode_utf8(b"a\xe2\x82b", Errors::Replace).unwrap(),
            "a\u{fffd}b"
        );
        assert_eq!(decode_utf8(b"ab\x80\x80c", Errors::Ignore).unwrap(), "abc");
        let escaped = decode_utf8(b"a\xfe\xe2\x82", Errors::SurrogateEscape).unwrap();
        assert_eq!(escaped, "a\u{10dcfe}\u{10dce2}\u{10dc82}");
        assert!(escaped.chars().skip(1).all(is_escaped_byte));
        assert_eq!(decode_latin1(b"a\xe9\xff"), "a\u{e9}\u{ff}");
    }

    #[test]
    fn text_encode() {
        let err = |r: Result<Vec<u8>, BuiltinError>| message(&r.unwrap_err());
        assert_eq!(
            err(encode_utf8("abcd\u{10dcfe}")),
            "'utf-8' codec can't encode character '\\udcfe' in position 4: surrogates not allowed"
        );
        assert_eq!(
            err(encode_utf8("ab\u{10dcfe}\u{10dcff}\u{10dc80}c")),
            "'utf-8' codec can't encode characters in position 2-4: surrogates not allowed"
        );
        assert_eq!(
            err(encode_latin1("hello\u{2603}")),
            "'latin-1' codec can't encode character '\\u2603' in position 5: ordinal not in range(256)"
        );
        assert_eq!(
            err(encode_latin1("abc\u{2603}\u{2603}d")),
            "'latin-1' codec can't encode characters in position 3-4: ordinal not in range(256)"
        );
        assert_eq!(
            err(encode_latin1("a\u{1f600}")),
            "'latin-1' codec can't encode character '\\U0001f600' in position 1: ordinal not in range(256)"
        );
        assert_eq!(
            err(encode_latin1("a\u{10dcfe}")),
            "'latin-1' codec can't encode character '\\udcfe' in position 1: ordinal not in range(256)"
        );
        assert_eq!(encode_latin1("a\u{e9}").unwrap(), b"a\xe9");
        assert_eq!(encode_utf8("\u{e9}").unwrap(), "\u{e9}".as_bytes());
    }
}
