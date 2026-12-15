//! click's help formatter, text wrapping and short help (formatting.py, _textwrap.py, textwrap, inspect.cleandoc).
//!
//! Pure text: every width is an argument. Lengths count code points, as Python's `len` does; click's
//! `term_len` also leaves out ANSI style codes.

use crate::py::text;

/// Spaces between the two columns of a definition list (`col_spacing`).
const COL_SPACING: usize = 2;
/// The widest first column of a definition list (`col_max`).
const COL_MAX: usize = 30;
/// What `indent` and `dedent` add and take away (`indent_increment`).
const INDENT_INCREMENT: usize = 2;
/// `textwrap.TextWrapper`'s tab size.
const TAB_SIZE: usize = 8;

// ---- lengths

/// `_compat.term_len`: the length in code points of `s` without the ANSI codes
/// `\x1b\[[;?0-9]*[a-zA-Z]` (`_compat._ansi_re`).
fn term_len(s: &str) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut len = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\x1b' && chars.get(i + 1) == Some(&'[') {
            let mut j = i + 2;
            while j < chars.len()
                && (chars[j] == ';' || chars[j] == '?' || chars[j].is_ascii_digit())
            {
                j += 1;
            }
            if j < chars.len() && chars[j].is_ascii_alphabetic() {
                i = j + 1;
                continue;
            }
        }
        len += 1;
        i += 1;
    }
    len
}

/// `n` spaces (`" " * n`, also `f"{'':>{n}}"`).
fn spaces(n: usize) -> String {
    " ".repeat(n)
}

/// `str.strip() == ""`: the chunk is all whitespace as Python sees it.
fn is_blank(s: &str) -> bool {
    text::strip(s).is_empty()
}

// ---- the character classes of textwrap.TextWrapper.wordsep_re

/// `textwrap._whitespace`: `\t\n\x0b\x0c\r ` (the class `whitespace` of the pattern).
fn is_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' ')
}

/// `\w` of Python's `re` on text: `c.isalnum()` or `_`.
fn is_word(c: char) -> bool {
    let mut buf = [0u8; 4];
    c == '_' || text::is_alnum(c.encode_utf8(&mut buf))
}

/// The decimal digits (`str.isdecimal()`, category Nd) of Python 3.12 (Unicode 15.0), as ranges.
const DECIMAL_RANGES: &[(u32, u32)] = &[
    (0x30, 0x39),
    (0x660, 0x669),
    (0x6F0, 0x6F9),
    (0x7C0, 0x7C9),
    (0x966, 0x96F),
    (0x9E6, 0x9EF),
    (0xA66, 0xA6F),
    (0xAE6, 0xAEF),
    (0xB66, 0xB6F),
    (0xBE6, 0xBEF),
    (0xC66, 0xC6F),
    (0xCE6, 0xCEF),
    (0xD66, 0xD6F),
    (0xDE6, 0xDEF),
    (0xE50, 0xE59),
    (0xED0, 0xED9),
    (0xF20, 0xF29),
    (0x1040, 0x1049),
    (0x1090, 0x1099),
    (0x17E0, 0x17E9),
    (0x1810, 0x1819),
    (0x1946, 0x194F),
    (0x19D0, 0x19D9),
    (0x1A80, 0x1A89),
    (0x1A90, 0x1A99),
    (0x1B50, 0x1B59),
    (0x1BB0, 0x1BB9),
    (0x1C40, 0x1C49),
    (0x1C50, 0x1C59),
    (0xA620, 0xA629),
    (0xA8D0, 0xA8D9),
    (0xA900, 0xA909),
    (0xA9D0, 0xA9D9),
    (0xA9F0, 0xA9F9),
    (0xAA50, 0xAA59),
    (0xABF0, 0xABF9),
    (0xFF10, 0xFF19),
    (0x104A0, 0x104A9),
    (0x10D30, 0x10D39),
    (0x11066, 0x1106F),
    (0x110F0, 0x110F9),
    (0x11136, 0x1113F),
    (0x111D0, 0x111D9),
    (0x112F0, 0x112F9),
    (0x11450, 0x11459),
    (0x114D0, 0x114D9),
    (0x11650, 0x11659),
    (0x116C0, 0x116C9),
    (0x11730, 0x11739),
    (0x118E0, 0x118E9),
    (0x11950, 0x11959),
    (0x11C50, 0x11C59),
    (0x11D50, 0x11D59),
    (0x11DA0, 0x11DA9),
    (0x11F50, 0x11F59),
    (0x16A60, 0x16A69),
    (0x16AC0, 0x16AC9),
    (0x16B50, 0x16B59),
    (0x1D7CE, 0x1D7FF),
    (0x1E140, 0x1E149),
    (0x1E2F0, 0x1E2F9),
    (0x1E4F0, 0x1E4F9),
    (0x1E950, 0x1E959),
    (0x1FBF0, 0x1FBF9),
];

/// `\d` of Python's `re` on text: a decimal digit (`²` is not one).
fn is_decimal(c: char) -> bool {
    let cp = c as u32;
    DECIMAL_RANGES
        .iter()
        .any(|&(lo, hi)| (lo..=hi).contains(&cp))
}

/// `letter = [^\d\W]`: a word character that is not a decimal digit.
fn is_letter(c: char) -> bool {
    is_word(c) && !is_decimal(c)
}

/// `word_punct = [\w!"\'&.,?]`.
fn is_word_punct(c: char) -> bool {
    is_word(c) || matches!(c, '!' | '"' | '\'' | '&' | '.' | ',' | '?')
}

/// The length of the run of hyphens at `at` when it is two or more long and a word character follows
/// it (`-{2,}(?=\w)`, also the look-ahead `(?=-{2,}\w)`).
fn em_dash_at(t: &[char], at: usize) -> Option<usize> {
    let mut end = at;
    while end < t.len() && t[end] == '-' {
        end += 1;
    }
    (end - at >= 2 && end < t.len() && is_word(t[end])).then_some(end - at)
}

/// The hyphen at `at` ends a word part of a hyphenated word:
/// `-(?: (?<=lt{2}-) | (?<=lt-lt-)) (?= lt -? lt)`.
fn breaks_after_hyphen(t: &[char], at: usize) -> bool {
    if t.get(at) != Some(&'-') {
        return false;
    }
    let letter = |i: usize| t.get(i).is_some_and(|&c| is_letter(c));
    let behind = (at >= 2 && letter(at - 2) && letter(at - 1))
        || (at >= 3 && letter(at - 3) && t[at - 2] == '-' && letter(at - 1));
    let ahead =
        letter(at + 1) && (letter(at + 2) || (t.get(at + 2) == Some(&'-') && letter(at + 3)));
    behind && ahead
}

/// The end of the match of `wordsep_re` that starts at `i` (`t[i]` exists). Every position matches
/// one of the three branches, so `re.split` with this pattern cuts the whole text into its matches.
fn wordsep_match_end(t: &[char], i: usize) -> usize {
    let n = t.len();
    // any whitespace
    if is_ws(t[i]) {
        let mut j = i;
        while j < n && is_ws(t[j]) {
            j += 1;
        }
        return j;
    }
    // em-dash between words: (?<=wp) -{2,} (?=\w)
    if i > 0 && is_word_punct(t[i - 1]) {
        if let Some(run) = em_dash_at(t, i) {
            return i + run;
        }
    }
    // word, possibly hyphenated: nws+? followed by one of the three endings
    let mut e = i + 1;
    loop {
        if breaks_after_hyphen(t, e) {
            return e + 1;
        }
        if e == n || is_ws(t[e]) {
            return e;
        }
        if is_word_punct(t[e - 1]) && em_dash_at(t, e).is_some() {
            return e;
        }
        e += 1;
    }
}

/// `TextWrapper._split` with `break_on_hyphens`: the chunks of `wordsep_re.split(text)`, empty ones
/// left out.
fn split_chunks(s: &str) -> Vec<String> {
    let t: Vec<char> = s.chars().collect();
    let mut chunks = Vec::new();
    let mut i = 0;
    while i < t.len() {
        let end = wordsep_match_end(&t, i);
        chunks.push(t[i..end].iter().collect());
        i = end;
    }
    chunks
}

// ---- click._textwrap.TextWrapper

/// click's `TextWrapper` as `wrap_text` makes it: `textwrap.TextWrapper(width, initial_indent=..,
/// subsequent_indent=.., replace_whitespace=False)`, so tabs are expanded (size 8), other whitespace
/// is kept, words break after hyphens, long words are cut (click's `_handle_long_word`), whitespace
/// at the ends of lines is dropped, and there is no line limit.
struct TextWrapper {
    width: i64,
    initial_indent: String,
    subsequent_indent: String,
}

impl TextWrapper {
    fn new(width: usize, initial_indent: &str, subsequent_indent: &str) -> TextWrapper {
        TextWrapper {
            width: i64::try_from(width).unwrap_or(i64::MAX),
            initial_indent: initial_indent.to_string(),
            subsequent_indent: subsequent_indent.to_string(),
        }
    }

    /// The wrapper inside `with wrapper.extra_indent(indent)`: both indents get `indent` added.
    fn with_extra_indent(&self, indent: &str) -> TextWrapper {
        TextWrapper {
            width: self.width,
            initial_indent: format!("{}{indent}", self.initial_indent),
            subsequent_indent: format!("{}{indent}", self.subsequent_indent),
        }
    }

    /// click's `_handle_long_word` with `break_long_words` on: the last chunk (the next one to place)
    /// is cut so that its head fills the line, at least one character.
    fn handle_long_word(
        reversed_chunks: &mut [String],
        cur_line: &mut Vec<String>,
        cur_len: i64,
        width: i64,
    ) {
        let space_left = usize::try_from((width - cur_len).max(1)).unwrap_or(usize::MAX);
        if let Some(last) = reversed_chunks.last_mut() {
            let split = text::byte_offset(last, space_left);
            let rest = last.split_off(split);
            cur_line.push(std::mem::replace(last, rest));
        }
    }

    /// `TextWrapper._wrap_chunks` (no `max_lines`, `drop_whitespace` on).
    fn wrap_chunks(&self, mut chunks: Vec<String>) -> Vec<String> {
        let len = |s: &str| i64::try_from(text::char_len(s)).unwrap_or(i64::MAX);
        let mut lines: Vec<String> = Vec::new();
        chunks.reverse();
        while !chunks.is_empty() {
            let mut cur_line: Vec<String> = Vec::new();
            let mut cur_len: i64 = 0;
            let indent = if lines.is_empty() {
                &self.initial_indent
            } else {
                &self.subsequent_indent
            };
            let width = self.width - len(indent);

            // A line other than the first does not start with whitespace.
            if !lines.is_empty() && chunks.last().is_some_and(|c| is_blank(c)) {
                chunks.pop();
            }
            // The empty rest of a cut chunk adds nothing to a line. Python keeps it, and loops for ever
            // when the indent of the first line leaves no room (width < 0, no caller does that).
            if chunks.last().is_some_and(|c| c.is_empty()) {
                chunks.pop();
                continue;
            }

            while let Some(chunk) = chunks.last() {
                let l = len(chunk);
                if cur_len + l <= width {
                    cur_len += l;
                    cur_line.extend(chunks.pop());
                } else {
                    break;
                }
            }

            if chunks.last().is_some_and(|c| len(c) > width) {
                Self::handle_long_word(&mut chunks, &mut cur_line, cur_len, width);
            }

            // A line does not end with whitespace.
            if cur_line.last().is_some_and(|c| is_blank(c)) {
                cur_line.pop();
            }

            if !cur_line.is_empty() {
                lines.push(format!("{indent}{}", cur_line.concat()));
            }
        }
        lines
    }

    /// `TextWrapper.wrap`: tabs expanded, the text cut into chunks and wrapped into lines.
    fn wrap(&self, s: &str) -> Vec<String> {
        let munged = text::expandtabs(s, TAB_SIZE);
        self.wrap_chunks(split_chunks(&munged))
    }

    /// `TextWrapper.fill`
    fn fill(&self, s: &str) -> String {
        self.wrap(s).join("\n")
    }

    /// click's `indent_only`: each line of `s` with the indent in front, not wrapped.
    fn indent_only(&self, s: &str) -> String {
        text::splitlines(s, false)
            .iter()
            .enumerate()
            .map(|(idx, line)| {
                let indent = if idx > 0 {
                    &self.subsequent_indent
                } else {
                    &self.initial_indent
                };
                format!("{indent}{line}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// ---- click.formatting

/// `inspect.cleandoc`: tabs expanded, the indent common to the lines after the first removed, the
/// first line's leading whitespace removed, empty lines at both ends dropped.
pub(crate) fn cleandoc(doc: &str) -> String {
    let expanded = text::expandtabs(doc, TAB_SIZE);
    let mut lines: Vec<&str> = expanded.split('\n').collect();
    let margin = lines
        .iter()
        .skip(1)
        .filter_map(|line| {
            let content = text::char_len(text::lstrip(line));
            (content > 0).then(|| text::char_len(line) - content)
        })
        .min();
    if let Some(first) = lines.first_mut() {
        *first = text::lstrip(first);
    }
    if let Some(margin) = margin {
        for line in lines.iter_mut().skip(1) {
            *line = &line[text::byte_offset(line, margin)..];
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let start = lines
        .iter()
        .position(|l| !l.is_empty())
        .unwrap_or(lines.len());
    lines[start..].join("\n")
}

/// `formatting.wrap_text`: `text` wrapped to `width` columns. With `preserve_paragraphs` the text is
/// cut into paragraphs at empty lines; the first line of a paragraph gives its indent; a paragraph
/// whose first line is `\b` keeps its lines as they are, the others are joined by one space and
/// filled. A width of 0 is taken as 1 (Python refuses it with a ValueError; no caller passes it).
pub(crate) fn wrap_text(
    text: &str,
    width: usize,
    initial_indent: &str,
    subsequent_indent: &str,
    preserve_paragraphs: bool,
) -> String {
    let expanded = text::expandtabs(text, TAB_SIZE);
    let wrapper = TextWrapper::new(width.max(1), initial_indent, subsequent_indent);
    if !preserve_paragraphs {
        return wrapper.fill(&expanded);
    }

    // (indent, raw, text) of each paragraph
    let mut paragraphs: Vec<(usize, bool, String)> = Vec::new();
    let mut buf: Vec<&str> = Vec::new();
    let mut indent: Option<usize> = None;

    let flush = |buf: &mut Vec<&str>,
                 indent: Option<usize>,
                 paragraphs: &mut Vec<(usize, bool, String)>| {
        let Some(first) = buf.first() else { return };
        let indent = indent.unwrap_or(0);
        if text::strip(first) == "\x08" {
            paragraphs.push((indent, true, buf[1..].join("\n")));
        } else {
            paragraphs.push((indent, false, buf.join(" ")));
        }
        buf.clear();
    };

    for line in text::splitlines(&expanded, false) {
        if line.is_empty() {
            flush(&mut buf, indent, &mut paragraphs);
            indent = None;
        } else {
            let mut line = line;
            if indent.is_none() {
                let orig_len = term_len(line);
                line = text::lstrip(line);
                indent = Some(orig_len - term_len(line));
            }
            buf.push(line);
        }
    }
    flush(&mut buf, indent, &mut paragraphs);

    paragraphs
        .iter()
        .map(|(indent, raw, par)| {
            let inner = wrapper.with_extra_indent(&spaces(*indent));
            if *raw {
                inner.indent_only(par)
            } else {
                inner.fill(par)
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `utils.make_default_short_help`: the first sentence of the first paragraph, cut to `max_length`
/// with `...` when it is longer.
pub(crate) fn make_default_short_help(help: &str, max_length: usize) -> String {
    // Consider only the first paragraph.
    let help = help.find("\n\n").map_or(help, |end| &help[..end]);

    // Collapse newlines, tabs, and spaces.
    let mut words = text::split_whitespace(help);
    if words.is_empty() {
        return String::new();
    }

    // The first paragraph started with a "no rewrap" marker, ignore it.
    if words[0] == "\x08" {
        words.remove(0);
    }

    let mut total_length = 0usize;
    let last_index = words.len().checked_sub(1);
    let mut cut_at = None;
    for (i, word) in words.iter().enumerate() {
        total_length += text::char_len(word) + usize::from(i > 0);

        if total_length > max_length {
            // too long, truncate
            cut_at = Some(i);
            break;
        }

        if word.ends_with('.') {
            // sentence end, truncate without "..."
            return words[..=i].join(" ");
        }

        if total_length == max_length && Some(i) != last_index {
            // not at sentence end, truncate with "..."
            cut_at = Some(i);
            break;
        }
    }
    let Some(mut i) = cut_at else {
        // no truncation needed
        return words.join(" ");
    };

    // Account for the length of the suffix.
    total_length += "...".len();

    // remove words until the length is short enough
    while i > 0 {
        total_length -= text::char_len(words[i]) + 1;
        if total_length <= max_length {
            break;
        }
        i -= 1;
    }

    format!("{}...", words[..i].join(" "))
}

/// `parser._split_opt`: the prefix of an option name (`--`, `-`, `/`, or none) and the rest.
fn split_opt(opt: &str) -> (&str, &str) {
    let first = text::slice(opt, Some(0), Some(1));
    if text::is_alnum(first) {
        return ("", opt);
    }
    if text::slice(opt, Some(1), Some(2)) == first {
        let cut = text::byte_offset(opt, 2);
        return (&opt[..cut], &opt[cut..]);
    }
    (first, &opt[first.len()..])
}

/// `formatting.join_options`: the names joined by `, `, the shortest prefix first (a stable sort), and
/// whether one of the prefixes is `/`.
pub(crate) fn join_options(options: &[String]) -> (String, bool) {
    let mut any_prefix_is_slash = false;
    let mut rv: Vec<(usize, &str)> = options
        .iter()
        .map(|opt| {
            let prefix = split_opt(opt).0;
            if prefix == "/" {
                any_prefix_is_slash = true;
            }
            (text::char_len(prefix), opt.as_str())
        })
        .collect();
    rv.sort_by_key(|&(len, _)| len);
    let joined = rv
        .iter()
        .map(|&(_, opt)| opt)
        .collect::<Vec<_>>()
        .join(", ");
    (joined, any_prefix_is_slash)
}

/// `formatting.HelpFormatter` with `indent_increment` 2 and a given width; it writes into memory.
pub(crate) struct HelpFormatter {
    width: usize,
    current_indent: usize,
    buffer: Vec<String>,
}

impl HelpFormatter {
    pub(crate) fn new(width: usize) -> HelpFormatter {
        HelpFormatter {
            width,
            current_indent: 0,
            buffer: Vec::new(),
        }
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    /// Writes a piece of text into the buffer.
    pub(crate) fn write(&mut self, text: &str) {
        self.buffer.push(text.to_string());
    }

    /// Increases the indentation.
    pub(crate) fn indent(&mut self) {
        self.current_indent += INDENT_INCREMENT;
    }

    /// Decreases the indentation (never below 0).
    pub(crate) fn dedent(&mut self) {
        self.current_indent = self.current_indent.saturating_sub(INDENT_INCREMENT);
    }

    /// The usage line: the prefix (`Usage: `), the program and the arguments, wrapped under the
    /// arguments' first column; on the next line, indented, when the prefix leaves less than 20 columns.
    pub(crate) fn write_usage(&mut self, prog: &str, args: &str, prefix: Option<&str>) {
        let prefix = prefix.unwrap_or("Usage: ");
        // f"{prefix:>{self.current_indent}}{prog} "
        let pad = self.current_indent.saturating_sub(text::char_len(prefix));
        let usage_prefix = format!("{}{prefix}{prog} ", spaces(pad));
        let text_width = self.width as i64 - self.current_indent as i64;
        let wrap_width = usize::try_from(text_width).unwrap_or(0);

        if text_width >= term_len(&usage_prefix) as i64 + 20 {
            // The arguments will fit to the right of the prefix.
            let indent = spaces(term_len(&usage_prefix));
            let wrapped = wrap_text(args, wrap_width, &usage_prefix, &indent, false);
            self.write(&wrapped);
        } else {
            // The prefix is too long, put the arguments on the next line.
            self.write(&usage_prefix);
            self.write("\n");
            let indent = spaces(self.current_indent.max(term_len(prefix)) + 4);
            let wrapped = wrap_text(args, wrap_width, &indent, &indent, false);
            self.write(&wrapped);
        }

        self.write("\n");
    }

    /// Writes a heading into the buffer.
    pub(crate) fn write_heading(&mut self, heading: &str) {
        let line = format!("{}{heading}:\n", spaces(self.current_indent));
        self.write(&line);
    }

    /// Writes a paragraph into the buffer: an empty line, unless nothing was written yet.
    pub(crate) fn write_paragraph(&mut self) {
        if !self.buffer.is_empty() {
            self.write("\n");
        }
    }

    /// Writes re-indented text into the buffer; rewraps and keeps paragraphs.
    pub(crate) fn write_text(&mut self, text: &str) {
        let indent = spaces(self.current_indent);
        let wrapped = wrap_text(text, self.width, &indent, &indent, true);
        self.write(&wrapped);
        self.write("\n");
    }

    /// Writes a definition list (options, commands): the second column starts 2 after the longest
    /// first column, at most at 30 + 2; a longer first entry puts its text on the next line.
    /// click raises a TypeError for a list with no rows (no caller passes one); here nothing is written.
    pub(crate) fn write_dl(&mut self, rows: &[(String, String)]) {
        let Some(widest) = rows.iter().map(|(first, _)| term_len(first)).max() else {
            return;
        };
        let first_col = widest.min(COL_MAX) + COL_SPACING;
        let text_width =
            usize::try_from((self.width as i64 - first_col as i64 - 2).max(10)).unwrap_or(10);

        for (first, second) in rows {
            let line = format!("{}{first}", spaces(self.current_indent));
            self.write(&line);
            if second.is_empty() {
                self.write("\n");
                continue;
            }
            let first_len = term_len(first);
            if first_len <= first_col - COL_SPACING {
                self.write(&spaces(first_col - first_len));
            } else {
                self.write("\n");
                self.write(&spaces(first_col + self.current_indent));
            }

            let wrapped = wrap_text(second, text_width, "", "", true);
            let lines = text::splitlines(&wrapped, false);
            match lines.split_first() {
                Some((head, rest)) => {
                    self.write(&format!("{head}\n"));
                    for line in rest {
                        let line = format!("{}{line}\n", spaces(first_col + self.current_indent));
                        self.write(&line);
                    }
                }
                None => self.write("\n"),
            }
        }
    }

    /// The text written so far.
    pub(crate) fn getvalue(&self) -> String {
        self.buffer.concat()
    }
}

#[cfg(test)]
mod recorded;

#[cfg(test)]
mod tests {
    use super::recorded::{CLEANDOC, HELP_CASES, SHORT_HELP, TEXTS, USAGE_CASES};
    use super::*;

    /// One `--help` of the mirror CLI as click 8.2.1 printed it, and what click gave the formatter.
    pub(super) struct HelpCase {
        pub(super) case: &'static str,
        pub(super) width: usize,
        pub(super) prog: &'static str,
        pub(super) args: &'static str,
        /// index into `TEXTS` of the docstring as given
        pub(super) help: Option<usize>,
        /// the help records of the options, in order
        pub(super) options: &'static [(&'static str, &'static str)],
        /// the subcommands, sorted, with the index of their docstring
        pub(super) commands: &'static [(&'static str, Option<usize>)],
        /// `get_help()` and the newline `echo` adds
        pub(super) expected: &'static str,
    }

    /// The usage line of an error, as `get_usage` writes it.
    pub(super) struct UsageCase {
        pub(super) width: usize,
        pub(super) prog: &'static str,
        pub(super) args: &'static str,
        pub(super) expected: &'static str,
    }

    fn rows(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    /// `format_usage` + `format_help_text` of click's Command.
    fn usage_and_text(f: &mut HelpFormatter, case: &HelpCase) {
        f.write_usage(case.prog, case.args, None);
        let text = case.help.map(|i| cleandoc(TEXTS[i])).unwrap_or_default();
        let text = text.split('\x0c').next().unwrap_or_default();
        if !text.is_empty() {
            f.write_paragraph();
            f.indent();
            f.write_text(text);
            f.dedent();
        }
    }

    /// The whole `get_help()` of click's Command / Group, with the newline of `echo`.
    fn full_help(case: &HelpCase) -> String {
        let mut f = HelpFormatter::new(case.width);
        usage_and_text(&mut f, case);
        if !case.options.is_empty() {
            f.write_paragraph();
            f.write_heading("Options");
            f.indent();
            f.write_dl(&rows(case.options));
            f.dedent();
        }
        if !case.commands.is_empty() {
            let longest = case
                .commands
                .iter()
                .map(|(name, _)| name.len())
                .max()
                .unwrap_or(0);
            let limit = f.width() - 6 - longest;
            let table: Vec<(String, String)> = case
                .commands
                .iter()
                .map(|&(name, help)| {
                    let short = help
                        .map(|i| TEXTS[i])
                        .filter(|h| !h.is_empty())
                        .map(|h| make_default_short_help(h, limit))
                        .unwrap_or_default();
                    (name.to_string(), text::strip(&short).to_string())
                })
                .collect();
            f.write_paragraph();
            f.write_heading("Commands");
            f.indent();
            f.write_dl(&table);
            f.dedent();
        }
        format!("{}\n", f.getvalue().trim_end_matches('\n'))
    }

    #[test]
    fn wrap_text_matches_recorded_help_paragraphs() {
        for case in HELP_CASES {
            let mut f = HelpFormatter::new(case.width);
            usage_and_text(&mut f, case);
            let end = case
                .expected
                .find("\nOptions:\n")
                .expect("every recorded help has options");
            assert_eq!(f.getvalue(), &case.expected[..end], "case {}", case.case);
        }
        for case in USAGE_CASES {
            let mut f = HelpFormatter::new(case.width);
            f.write_usage(case.prog, case.args, None);
            assert_eq!(f.getvalue(), case.expected, "usage of {}", case.prog);
        }
        // the hyphen rule of textwrap: break after `LLM-`, not inside `--opt` or `a-b`
        assert_eq!(
            split_chunks("LLM-powered x-y --main-model a--b"),
            ["LLM-", "powered", " ", "x-y", " ", "--main-", "model", " ", "a", "--", "b"]
        );
        // `²` is a word character and not a decimal digit (`[^\d\W]`)
        assert_eq!(
            split_chunks("Ya-b-c²é 9-9-x"),
            ["Ya-", "b-", "c²é", " ", "9-9-x"]
        );
        assert_eq!(
            wrap_text("Look, goof-ball -- use the -b option!", 10, "", "", false),
            "Look,\ngoof-ball\n-- use the\n-b option!"
        );
        // a word longer than the line is cut
        assert_eq!(
            wrap_text("abcdefghijkl mn", 5, "> ", "  ", false),
            "> abc\n  def\n  ghi\n  jkl\n  mn"
        );
        // the `\b` block keeps its lines, the indent of a paragraph's first line is kept
        assert_eq!(
            wrap_text(
                "one\n two\n\n\x08\n  a   b\n  c\n\n    four five six",
                12,
                "",
                "",
                true
            ),
            "one  two\n\n  a   b\n  c\n\n    four\n    five six"
        );
        assert_eq!(wrap_text("", 10, "Usage: ", "", false), "");
        assert_eq!(term_len("\x1b[31mred\x1b[0m"), 3);
    }

    #[test]
    fn write_dl_matches_recorded_tables() {
        for case in HELP_CASES {
            assert_eq!(full_help(case), case.expected, "case {}", case.case);
        }
        let mut f = HelpFormatter::new(40);
        f.indent();
        f.write_dl(&rows(&[
            ("-a", ""),
            ("--a-very-long-option-name-indeed TEXT", "Help."),
            ("-b", ""),
        ]));
        assert_eq!(f.getvalue(), "  -a\n  --a-very-long-option-name-indeed TEXT\n                                  Help.\n  -b\n");
    }

    #[test]
    fn short_help_and_cleandoc_match_python() {
        assert_eq!(TEXTS.len(), CLEANDOC.len());
        for (text, expected) in TEXTS.iter().zip(CLEANDOC) {
            assert_eq!(cleandoc(text), *expected, "cleandoc({text:?})");
        }
        for &(i, limit, expected) in SHORT_HELP {
            assert_eq!(
                make_default_short_help(TEXTS[i], limit),
                expected,
                "short help of {:?} at {limit}",
                TEXTS[i]
            );
        }
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            join_options(&names(&["--output", "-o"])),
            ("-o, --output".to_string(), false)
        );
        assert_eq!(
            join_options(&names(&["--help"])),
            ("--help".to_string(), false)
        );
        assert_eq!(
            join_options(&names(&["/debug", "--debug"])),
            ("/debug, --debug".to_string(), true)
        );
    }
}
