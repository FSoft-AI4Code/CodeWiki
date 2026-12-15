//! The scanner of `dotenv/parser.py`: text in, a list of bindings out.
//!
//! Each regular expression of parser.py is one small method of `Reader` that either matches at the
//! current position and moves past what it matched, or fails and moves nothing. Positions count chars,
//! as Python's `str` does. White space is Python's `\s` (`py::text::is_space`).

use crate::py::text::is_space;

/// parser.Binding with what the facade reads of it: `line` is `original.line`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Binding {
    pub key: Option<String>,
    pub value: Option<String>,
    pub line: usize,
    pub error: bool,
}

/// parser.parse_stream on the whole text (the Reader reads the stream at once).
pub(super) fn parse_stream(text: &str) -> Vec<Binding> {
    let mut reader = Reader::new(text);
    let mut bindings = Vec::new();
    while reader.has_next() {
        bindings.push(parse_binding(&mut reader));
    }
    bindings
}

/// A pattern did not match at the current position (parser.Error).
struct NoMatch;

/// `[^\S\r\n]`: white space that does not end a line.
fn is_line_space(c: char) -> bool {
    c != '\r' && c != '\n' && is_space(c)
}

/// parser.Reader with parser.Position: a char position, its line, and the mark.
struct Reader {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    mark_line: usize,
}

impl Reader {
    fn new(text: &str) -> Reader {
        Reader {
            chars: text.chars().collect(),
            pos: 0,
            line: 1,
            mark_line: 1,
        }
    }

    fn has_next(&self) -> bool {
        self.pos < self.chars.len()
    }

    fn set_mark(&mut self) {
        self.mark_line = self.line;
    }

    /// `peek(1)`: the next char, `None` at the end of the text.
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn char_at(&self, at: usize) -> Option<char> {
        self.chars.get(at).copied()
    }

    fn text(&self, from: usize, to: usize) -> String {
        self.chars[from..to].iter().collect()
    }

    /// Position.advance: moves to `to` and counts the line ends (`\r\n`, `\n`, `\r`) passed over.
    fn advance_to(&mut self, to: usize) {
        let mut i = self.pos;
        while i < to {
            match self.chars[i] {
                '\r' => {
                    self.line += 1;
                    if i + 1 < to && self.chars[i + 1] == '\n' {
                        i += 1;
                    }
                }
                '\n' => self.line += 1,
                _ => {}
            }
            i += 1;
        }
        self.pos = to;
    }

    /// The first position at or after `from` whose char does not pass `keep`.
    fn skip_from(&self, from: usize, keep: impl Fn(char) -> bool) -> usize {
        let mut i = from;
        while i < self.chars.len() && keep(self.chars[i]) {
            i += 1;
        }
        i
    }

    /// `_multiline_whitespace`: `\s*`
    fn multiline_whitespace(&mut self) {
        let end = self.skip_from(self.pos, is_space);
        self.advance_to(end);
    }

    /// `_whitespace`: `[^\S\r\n]*`
    fn whitespace(&mut self) {
        let end = self.skip_from(self.pos, is_line_space);
        self.advance_to(end);
    }

    /// `_export`: `(?:export[^\S\r\n]+)?`
    fn export(&mut self) {
        let word: Vec<char> = "export".chars().collect();
        let after = self.pos + word.len();
        if after > self.chars.len() || self.chars[self.pos..after] != word[..] {
            return;
        }
        if !self.char_at(after).is_some_and(is_line_space) {
            return;
        }
        let end = self.skip_from(after, is_line_space);
        self.advance_to(end);
    }

    /// `_single_quoted_key`: `'([^']+)'`
    fn single_quoted_key(&mut self) -> Result<String, NoMatch> {
        let start = self.pos + 1;
        let close = self.skip_from(start, |c| c != '\'');
        if close >= self.chars.len() || close == start {
            return Err(NoMatch);
        }
        let key = self.text(start, close);
        self.advance_to(close + 1);
        Ok(key)
    }

    /// `_unquoted_key`: `([^=\#\s]+)`
    fn unquoted_key(&mut self) -> Result<String, NoMatch> {
        let end = self.skip_from(self.pos, |c| c != '=' && c != '#' && !is_space(c));
        if end == self.pos {
            return Err(NoMatch);
        }
        let key = self.text(self.pos, end);
        self.advance_to(end);
        Ok(key)
    }

    /// `_equal_sign`: `(=[^\S\r\n]*)`, called at a `=`.
    fn equal_sign(&mut self) -> Result<(), NoMatch> {
        if self.peek() != Some('=') {
            return Err(NoMatch);
        }
        let end = self.skip_from(self.pos + 1, is_line_space);
        self.advance_to(end);
        Ok(())
    }

    /// `_single_quoted_value` / `_double_quoted_value`: `q((?:\\q|[^q])*)q` with Python's backtracking.
    /// The reader is at the opening quote `q`.
    fn quoted_value(&mut self, q: char) -> Result<String, NoMatch> {
        let start = self.pos + 1;
        let mut i = start;
        let mut last_pair: Option<usize> = None;
        loop {
            match self.char_at(i) {
                None => break,
                Some(c) if c == q => {
                    let value = self.text(start, i);
                    self.advance_to(i + 1);
                    return Ok(value);
                }
                Some('\\') if self.char_at(i + 1) == Some(q) => {
                    last_pair = Some(i);
                    i += 2;
                }
                Some(_) => i += 1,
            }
        }
        // No closing quote: the last `\q` pair is read again as a backslash and the closing quote.
        match last_pair {
            Some(at) => {
                let value = self.text(start, at + 1);
                self.advance_to(at + 2);
                Ok(value)
            }
            None => Err(NoMatch),
        }
    }

    /// `_unquoted_value`: `([^\r\n]*)`
    fn unquoted_value(&mut self) -> String {
        let end = self.skip_from(self.pos, |c| c != '\r' && c != '\n');
        let part = self.text(self.pos, end);
        self.advance_to(end);
        part
    }

    /// `_comment`: `(?:[^\S\r\n]*#[^\r\n]*)?`
    fn comment(&mut self) {
        let hash = self.skip_from(self.pos, is_line_space);
        if self.char_at(hash) != Some('#') {
            return;
        }
        let end = self.skip_from(hash, |c| c != '\r' && c != '\n');
        self.advance_to(end);
    }

    /// `_end_of_line`: `[^\S\r\n]*(?:\r\n|\n|\r|$)`
    fn end_of_line(&mut self) -> Result<(), NoMatch> {
        let at = self.skip_from(self.pos, is_line_space);
        let end = match (self.char_at(at), self.char_at(at + 1)) {
            (None, _) => at,
            (Some('\r'), Some('\n')) => at + 2,
            (Some('\r'), _) | (Some('\n'), _) => at + 1,
            _ => return Err(NoMatch),
        };
        self.advance_to(end);
        Ok(())
    }

    /// `_rest_of_line`: `[^\r\n]*(?:\r|\n|\r\n)?` (of `\r\n` only the `\r` is taken).
    fn rest_of_line(&mut self) {
        let mut end = self.skip_from(self.pos, |c| c != '\r' && c != '\n');
        if end < self.chars.len() {
            end += 1;
        }
        self.advance_to(end);
    }
}

/// parser.parse_binding
fn parse_binding(reader: &mut Reader) -> Binding {
    reader.set_mark();
    match parse_statement(reader) {
        Ok((key, value)) => Binding {
            key,
            value,
            line: reader.mark_line,
            error: false,
        },
        Err(NoMatch) => {
            reader.rest_of_line();
            Binding {
                key: None,
                value: None,
                line: reader.mark_line,
                error: true,
            }
        }
    }
}

/// The `try` body of parser.parse_binding: the key and the value of one statement.
fn parse_statement(reader: &mut Reader) -> Result<(Option<String>, Option<String>), NoMatch> {
    reader.multiline_whitespace();
    if !reader.has_next() {
        return Ok((None, None));
    }
    reader.export();
    let key = parse_key(reader)?;
    reader.whitespace();
    let value = if reader.peek() == Some('=') {
        reader.equal_sign()?;
        Some(parse_value(reader)?)
    } else {
        None
    };
    reader.comment();
    reader.end_of_line()?;
    Ok((key, value))
}

/// parser.parse_key
fn parse_key(reader: &mut Reader) -> Result<Option<String>, NoMatch> {
    match reader.peek() {
        Some('#') => Ok(None),
        Some('\'') => reader.single_quoted_key().map(Some),
        _ => reader.unquoted_key().map(Some),
    }
}

/// parser.parse_value
fn parse_value(reader: &mut Reader) -> Result<String, NoMatch> {
    match reader.peek() {
        Some('\'') => Ok(decode_escapes(&reader.quoted_value('\'')?, "\\'")),
        Some('"') => Ok(decode_escapes(&reader.quoted_value('"')?, "\\'\"abfnrtv")),
        None | Some('\n') | Some('\r') => Ok(String::new()),
        Some(_) => Ok(parse_unquoted_value(reader)),
    }
}

/// parser.parse_unquoted_value: `re.sub(r"\s+#.*", "", part).rstrip()`
fn parse_unquoted_value(reader: &mut Reader) -> String {
    let part: Vec<char> = reader.unquoted_value().chars().collect();
    let mut cut = part.len();
    let mut run_start: Option<usize> = None;
    for (i, &c) in part.iter().enumerate() {
        if is_space(c) {
            run_start.get_or_insert(i);
        } else if c == '#' && run_start.is_some() {
            cut = run_start.unwrap_or(i);
            break;
        } else {
            run_start = None;
        }
    }
    let kept: String = part[..cut].iter().collect();
    crate::py::text::rstrip(&kept).to_string()
}

/// parser.decode_escapes: a backslash followed by one of `escapes` is decoded as `unicode-escape`
/// decodes it; every other char is copied. One pass from the left.
fn decode_escapes(value: &str, escapes: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if escapes.contains(next) {
                    chars.next();
                    out.push(match next {
                        'a' => '\u{07}',
                        'b' => '\u{08}',
                        'f' => '\u{0c}',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'v' => '\u{0b}',
                        other => other,
                    });
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One binding as (key, value, line, error), for short expected tables.
    type Row<'a> = (Option<&'a str>, Option<&'a str>, usize, bool);

    fn rows(text: &str) -> Vec<(Option<String>, Option<String>, usize, bool)> {
        parse_stream(text)
            .into_iter()
            .map(|b| (b.key, b.value, b.line, b.error))
            .collect()
    }

    fn check(text: &str, expected: &[Row<'_>]) {
        let want: Vec<(Option<String>, Option<String>, usize, bool)> = expected
            .iter()
            .map(|(k, v, l, e)| (k.map(str::to_string), v.map(str::to_string), *l, *e))
            .collect();
        assert_eq!(rows(text), want, "text: {text:?}");
    }

    /// The pairs of the bindings with a key.
    fn pairs(text: &str) -> Vec<(String, Option<String>)> {
        parse_stream(text)
            .into_iter()
            .filter_map(|b| b.key.map(|k| (k, b.value)))
            .collect()
    }

    fn check_pairs(text: &str, expected: &[(&str, Option<&str>)]) {
        let want: Vec<(String, Option<String>)> = expected
            .iter()
            .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
            .collect();
        assert_eq!(pairs(text), want, "text: {text:?}");
    }

    #[test]
    fn plain_pairs_export_and_comments() {
        check(
            "A=1\nexport B=2\n# c\nC=3 # note\n",
            &[
                (Some("A"), Some("1"), 1, false),
                (Some("B"), Some("2"), 2, false),
                (None, None, 3, false),
                (Some("C"), Some("3"), 4, false),
            ],
        );
        // the blank tail of a file is one binding with no key
        check(
            "A=1\n\n  \n",
            &[(Some("A"), Some("1"), 1, false), (None, None, 2, false)],
        );
        check("", &[]);
        check_pairs(
            "A = 1\nB= 2\nC =3\n  D=4  \n",
            &[
                ("A", Some("1")),
                ("B", Some("2")),
                ("C", Some("3")),
                ("D", Some("4")),
            ],
        );
        check_pairs("A\t=\t1\t\n", &[("A", Some("1"))]);
        check_pairs(
            "export A=1\nexport   B=2\nexport=3\nexportC=4\nexport D\n",
            &[
                ("A", Some("1")),
                ("B", Some("2")),
                ("export", Some("3")),
                ("exportC", Some("4")),
                ("D", None),
            ],
        );
        check_pairs(
            "A=1 # note\nB=1# not a comment\nC=#x\nD= # only comment\nE=a b  #c #d\n",
            &[
                ("A", Some("1")),
                ("B", Some("1# not a comment")),
                ("C", Some("#x")),
                ("D", Some("# only comment")),
                ("E", Some("a b")),
            ],
        );
        check_pairs(
            "URL=http://host/path#frag\nURL2=http://host/path #frag\n",
            &[
                ("URL", Some("http://host/path#frag")),
                ("URL2", Some("http://host/path")),
            ],
        );
        check_pairs(
            "A=b=c\nTOKEN=abc==\n",
            &[("A", Some("b=c")), ("TOKEN", Some("abc=="))],
        );
        check_pairs(
            "A=\nB=''\nC=\"\"\nD=   \n",
            &[
                ("A", Some("")),
                ("B", Some("")),
                ("C", Some("")),
                ("D", Some("")),
            ],
        );
        check_pairs(
            "A\nB \nC=1\n",
            &[("A", None), ("B", None), ("C", Some("1"))],
        );
        check_pairs("A=1\nB=2", &[("A", Some("1")), ("B", Some("2"))]);
        check_pairs("A=1\rB=2\r", &[("A", Some("1")), ("B", Some("2"))]);
        check_pairs(
            "A=one\rtwo\nB=2\n",
            &[("A", Some("one")), ("two", None), ("B", Some("2"))],
        );
    }

    #[test]
    fn keys_quoted_and_odd() {
        check(
            "'A B'=1\n'C=D'=2\n\"E\"=3\n''=4\n",
            &[
                (Some("A B"), Some("1"), 1, false),
                (Some("C=D"), Some("2"), 2, false),
                (Some("\"E\""), Some("3"), 3, false),
                (None, None, 4, true),
            ],
        );
        check(
            "'A\nB'=1\nC=2\n",
            &[
                (Some("A\nB"), Some("1"), 1, false),
                (Some("C"), Some("2"), 3, false),
            ],
        );
        check_pairs(
            "A.B=1\nA-B=2\n1A=3\nA B=4\nkey:x=5\n",
            &[
                ("A.B", Some("1")),
                ("A-B", Some("2")),
                ("1A", Some("3")),
                ("key:x", Some("5")),
            ],
        );
        check_pairs(
            "\u{feff}A=1\nKL\u{c9}=v\n",
            &[("\u{feff}A", Some("1")), ("KL\u{c9}", Some("v"))],
        );
        // an unclosed single-quoted key fails
        check(
            "'A=1\nB=2\n",
            &[(None, None, 1, true), (Some("B"), Some("2"), 2, false)],
        );
    }

    #[test]
    fn quoted_values_and_escapes() {
        check_pairs(
            "A='it''s'\nB='a\\'b'\nC='a\\nb'\nD='a\\\\b'\nE='a\"b'\n",
            &[
                ("B", Some("a'b")),
                ("C", Some("a\\nb")),
                ("D", Some("a\\b")),
                ("E", Some("a\"b")),
            ],
        );
        check_pairs(
            "A=\"a\\nb\"\nB=\"a\\\"b\"\nC=\"a\\tb\\\\c\"\nD=\"a'b\"\nE=\"\\a\\b\\f\\r\\v\"\nF=\"\\x41\\u0041\\d\\$\"\n",
            &[
                ("A", Some("a\nb")),
                ("B", Some("a\"b")),
                ("C", Some("a\tb\\c")),
                ("D", Some("a'b")),
                ("E", Some("\u{7}\u{8}\u{c}\r\u{b}")),
                ("F", Some("\\x41\\u0041\\d\\$")),
            ],
        );
        check_pairs(
            "A=a'b'c\nB=a\"b\"c\nC=it's\n",
            &[
                ("A", Some("a'b'c")),
                ("B", Some("a\"b\"c")),
                ("C", Some("it's")),
            ],
        );
        check_pairs(
            "A='1 # kept' # note\nB=\"2 # kept\"   # note\nC='x'#tight\n",
            &[
                ("A", Some("1 # kept")),
                ("B", Some("2 # kept")),
                ("C", Some("x")),
            ],
        );
        check_pairs(
            "A=\"line1\nline2\"\nB=2\n",
            &[("A", Some("line1\nline2")), ("B", Some("2"))],
        );
        check_pairs(
            "A='line1\nline2'\nB=2\n",
            &[("A", Some("line1\nline2")), ("B", Some("2"))],
        );
        check_pairs(
            "A= 'a b' \nB=  \"c d\"\n",
            &[("A", Some("a b")), ("B", Some("c d"))],
        );
        check_pairs("A=\"\\${X}\"\n", &[("A", Some("\\${X}"))]);
        // a backslash pair: `\\\\n` is `\\` then `n`
        check_pairs("A=\"\\\\n\"\n", &[("A", Some("\\n"))]);
    }

    #[test]
    fn quote_backtracking_as_python() {
        // the last `\'` is read again as a backslash and the closing quote
        check_pairs("A='a\\'\nB=2\n", &[("A", Some("a\\")), ("B", Some("2"))]);
        check_pairs("A=\"a\\\"\nB=2\n", &[("A", Some("a\\")), ("B", Some("2"))]);
        check_pairs(
            "A=\"a\\\\\"\nB='b\\\\'\n",
            &[("A", Some("a\\")), ("B", Some("b\\"))],
        );
        // the text after the re-read quote is no end of line: the statement is bad
        check(
            "A='a\\'b\nB=2\n",
            &[(None, None, 1, true), (Some("B"), Some("2"), 2, false)],
        );
        check(
            "A=\"a\\\"b\nB=2\n",
            &[(None, None, 1, true), (Some("B"), Some("2"), 2, false)],
        );
        // an escaped quote with a closing quote on a later line takes the lines between
        check(
            "A='x\\'y\nB='z'\nC=3\n",
            &[(None, None, 1, true), (Some("C"), Some("3"), 3, false)],
        );
        check(
            "A=\"abc\nB=2\nC=\"3\"\nD=4\n",
            &[(None, None, 1, true), (Some("D"), Some("4"), 4, false)],
        );
        check(
            "A='abc\nB=2\n",
            &[(None, None, 1, true), (Some("B"), Some("2"), 2, false)],
        );
        check(
            "A='a'b\nB=2\n",
            &[(None, None, 1, true), (Some("B"), Some("2"), 2, false)],
        );
    }

    #[test]
    fn bad_statements_and_line_numbers() {
        check(
            "A=1\n=novalue\nB=2\n???\nC=3\n",
            &[
                (Some("A"), Some("1"), 1, false),
                (None, None, 2, true),
                (Some("B"), Some("2"), 3, false),
                (Some("???"), None, 4, false),
                (Some("C"), Some("3"), 5, false),
            ],
        );
        // the blank lines in front of a statement belong to it
        check(
            "A=1\n\n\n=bad\nB=2\n",
            &[
                (Some("A"), Some("1"), 1, false),
                (None, None, 2, true),
                (Some("B"), Some("2"), 5, false),
            ],
        );
        check(
            "A=1\n=bad",
            &[(Some("A"), Some("1"), 1, false), (None, None, 2, true)],
        );
        check("=\n", &[(None, None, 1, true)]);
        check(
            "key: value\nother: 2\n",
            &[(None, None, 1, true), (None, None, 2, true)],
        );
        check(
            "set -e\nA=1\n. ./other.env\nB=2\n",
            &[
                (None, None, 1, true),
                (Some("A"), Some("1"), 2, false),
                (None, None, 3, true),
                (Some("B"), Some("2"), 4, false),
            ],
        );
        check("A='a' d\n", &[(None, None, 1, true)]);
        // `_rest_of_line` takes only the `\r` of `\r\n`; the `\n` is then a line of its own
        check(
            "=x\r\nA=1\n",
            &[(None, None, 1, true), (Some("A"), Some("1"), 2, false)],
        );
        check(
            "A=1\r\nB=2\r\n",
            &[
                (Some("A"), Some("1"), 1, false),
                (Some("B"), Some("2"), 2, false),
            ],
        );
    }

    #[test]
    fn python_white_space() {
        check_pairs(
            "A=1\u{b}\nB=2\u{c}\n\u{c}C=3\nD\u{b}=4\n",
            &[
                ("A", Some("1")),
                ("B", Some("2")),
                ("C", Some("3")),
                ("D", Some("4")),
            ],
        );
        check_pairs(
            "A=1\u{a0}\nB\u{a0}=2\nC=\u{3000}3\u{3000}\nD=a\u{2028}b\n",
            &[
                ("A", Some("1")),
                ("B", Some("2")),
                ("C", Some("3")),
                ("D", Some("a\u{2028}b")),
            ],
        );
        check_pairs(
            "A=1\u{1f}\nB\u{1c}=2\nC=a\u{1d}b\nD=x\u{a0}#c\n",
            &[
                ("A", Some("1")),
                ("B", Some("2")),
                ("C", Some("a\u{1d}b")),
                ("D", Some("x")),
            ],
        );
        check_pairs("A=a\u{0}b\n", &[("A", Some("a\u{0}b"))]);
        // `export` needs line white space after it: a form feed counts, a line end does not
        check_pairs("export\u{c}A=1\n", &[("A", Some("1"))]);
        check(
            "export\nA=1\n",
            &[
                (Some("export"), None, 1, false),
                (Some("A"), Some("1"), 2, false),
            ],
        );
    }
}
