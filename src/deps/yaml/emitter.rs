//! `yaml.safe_dump` of PyYAML 6.0.2 (representer, serializer, emitter).
//!
//! The options are fixed as the source passes them: `allow_unicode=True`, `sort_keys=False`,
//! `width=1000`, and the defaults of `safe_dump` (block style, indent 2, line break `\n`, no `---`, no
//! `...` unless a plain scalar is the root). PyYAML builds a list of events and runs a state machine
//! over them; here a walk over the tree calls the same writers in the same order, and keeps the same
//! state the writers share (`column`, `whitespace`, `indention`, `indent` and its stack, `open_ended`).
//! Every length and column is a count of characters, as Python counts them.

use super::resolver::{resolve, Implicit};
use super::Yaml;
use crate::py::text::is_escaped_byte;

/// `best_indent` (indent=None gives 2).
const BEST_INDENT: usize = 2;
/// `best_width` (width=1000).
const BEST_WIDTH: usize = 1000;

/// The line breaks of PyYAML: `\n`, U+0085, U+2028, U+2029.
fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `'\0 \t\r\n\x85  '`: the white space of `followed_by_whitespace` / `preceded_by_whitespace`.
fn is_space_or_break(c: char) -> bool {
    matches!(c, '\0' | ' ' | '\t' | '\r') || is_break(c)
}

/// The code point Python sees for `c`: a character that stands for a byte of a name that is not UTF-8
/// (U+10DC80..=U+10DCFF, decision `text`) is the lone surrogate U+DC80..=U+DCFF to Python.
fn code_point(c: char) -> u32 {
    if is_escaped_byte(c) {
        c as u32 - 0x10_0000
    } else {
        c as u32
    }
}

/// `yaml.safe_dump(data, allow_unicode=True, sort_keys=False, width=1000)`.
pub fn safe_dump(data: &super::Yaml) -> String {
    let mut emitter = Emitter::new();
    // DocumentStart: the first document is implicit (no `---`).
    emitter.expect_node(
        data,
        Context {
            root: true,
            ..Context::default()
        },
    );
    // DocumentEnd (not explicit).
    emitter.write_indent();
    // StreamEnd.
    if emitter.open_ended {
        emitter.write_indicator("...", true, false, false);
        emitter.write_indent();
    }
    emitter.out
}

/// The context flags `expect_node` sets for the node it writes. (`sequence_context` is set by PyYAML
/// too, but nothing on the block path reads it.)
#[derive(Debug, Clone, Copy, Default)]
struct Context {
    root: bool,
    mapping: bool,
    simple_key: bool,
}

/// A scalar as the representer and the serializer give it: the short form of its tag (`prepare_tag`),
/// its text, and the two `implicit` flags of its `ScalarEvent`.
struct Scalar {
    tag: &'static str,
    value: Vec<char>,
    /// The resolver gives the plain text the node's own tag.
    implicit_plain: bool,
    /// The resolver gives a quoted text the node's own tag (only `str` has it).
    implicit_quoted: bool,
}

impl Scalar {
    /// `SafeRepresenter.represent_*` of a scalar, then the `implicit` pair of `Serializer.serialize_node`.
    /// `None` for a list or a map.
    fn of(node: &Yaml) -> Option<Scalar> {
        let (tag, kind, text) = match node {
            Yaml::Null => ("!!null", Implicit::Null, "null".to_string()),
            Yaml::Bool(b) => (
                "!!bool",
                Implicit::Bool,
                if *b { "true" } else { "false" }.to_string(),
            ),
            Yaml::Int(n) => ("!!int", Implicit::Int, n.to_string()),
            Yaml::Float(x) => ("!!float", Implicit::Float, float_text(*x)),
            Yaml::Str(s) => ("!!str", Implicit::Str, s.clone()),
            Yaml::Seq(_) | Yaml::Map(_) => return None,
        };
        Some(Scalar {
            tag,
            implicit_plain: resolve(&text) == kind,
            implicit_quoted: kind == Implicit::Str,
            value: text.chars().collect(),
        })
    }
}

/// `SafeRepresenter.represent_float`: `.nan`, `.inf`, `-.inf`, else `repr(x).lower()` with `.0` put
/// before the `e` when the text has no `.` (`1e+20` -> `1.0e+20`).
fn float_text(x: f64) -> String {
    if x.is_nan() {
        return ".nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { ".inf" } else { "-.inf" }.to_string();
    }
    let value = crate::py::fmt::float_repr(x).to_lowercase();
    if !value.contains('.') && value.contains('e') {
        value.replacen('e', ".0e", 1)
    } else {
        value
    }
}

/// `ScalarAnalysis` (only the fields the fixed options read).
struct Analysis {
    empty: bool,
    multiline: bool,
    allow_block_plain: bool,
    allow_single_quoted: bool,
}

/// The style `choose_scalar_style` picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    Single,
    Double,
}

/// The state the writers of `Emitter` share.
struct Emitter {
    out: String,
    column: usize,
    whitespace: bool,
    indention: bool,
    indent: Option<usize>,
    indents: Vec<Option<usize>>,
    open_ended: bool,
}

impl Emitter {
    fn new() -> Emitter {
        Emitter {
            out: String::new(),
            column: 0,
            whitespace: true,
            indention: true,
            indent: None,
            indents: Vec::new(),
            open_ended: false,
        }
    }

    /// `increase_indent(flow, indentless)`.
    fn increase_indent(&mut self, flow: bool, indentless: bool) {
        self.indents.push(self.indent);
        match self.indent {
            None => self.indent = Some(if flow { BEST_INDENT } else { 0 }),
            Some(indent) if !indentless => self.indent = Some(indent + BEST_INDENT),
            Some(_) => {}
        }
    }

    /// `self.indent = self.indents.pop()`.
    fn pop_indent(&mut self) {
        self.indent = self.indents.pop().flatten();
    }

    /// Write text that holds no line break; the column moves by its characters.
    fn write_text(&mut self, text: &[char]) {
        self.column += text.len();
        self.out.extend(text.iter());
    }

    /// `write_indicator(indicator, need_whitespace, whitespace, indention)`.
    fn write_indicator(
        &mut self,
        indicator: &str,
        need_whitespace: bool,
        whitespace: bool,
        indention: bool,
    ) {
        if !(self.whitespace || !need_whitespace) {
            self.out.push(' ');
            self.column += 1;
        }
        self.whitespace = whitespace;
        self.indention = self.indention && indention;
        self.column += indicator.chars().count();
        self.open_ended = false;
        self.out.push_str(indicator);
    }

    /// `write_indent()`.
    fn write_indent(&mut self) {
        let indent = self.indent.unwrap_or(0);
        if !self.indention || self.column > indent || (self.column == indent && !self.whitespace) {
            self.write_line_break(None);
        }
        if self.column < indent {
            self.whitespace = true;
            self.out
                .extend(std::iter::repeat(' ').take(indent - self.column));
            self.column = indent;
        }
    }

    /// `write_line_break(data)`: `None` is the best line break, `\n`.
    fn write_line_break(&mut self, data: Option<char>) {
        self.whitespace = true;
        self.indention = true;
        self.column = 0;
        self.out.push(data.unwrap_or('\n'));
    }
}

/// The node handlers: `expect_node` and the block and empty-flow collections.
impl Emitter {
    /// `expect_node(root, sequence, mapping, simple_key)`. No anchor is ever written (a tree has no
    /// shared node) and `process_tag` writes nothing for a list or a map (their tag is implicit).
    fn expect_node(&mut self, node: &Yaml, ctx: Context) {
        match node {
            Yaml::Seq(items) if items.is_empty() => self.expect_empty_flow("[", "]"),
            Yaml::Map(pairs) if pairs.is_empty() => self.expect_empty_flow("{", "}"),
            Yaml::Seq(items) => self.expect_block_sequence(items, ctx),
            Yaml::Map(pairs) => self.expect_block_mapping(pairs),
            _ => {
                if let Some(scalar) = Scalar::of(node) {
                    self.expect_scalar(&scalar, ctx);
                }
            }
        }
    }

    /// `expect_flow_sequence` / `expect_flow_mapping` when the next event ends the collection.
    fn expect_empty_flow(&mut self, open: &str, close: &str) {
        self.write_indicator(open, true, true, false);
        self.increase_indent(true, false);
        self.pop_indent();
        self.write_indicator(close, false, false, false);
    }

    /// `expect_block_sequence` and its items.
    fn expect_block_sequence(&mut self, items: &[Yaml], ctx: Context) {
        let indentless = ctx.mapping && !self.indention;
        self.increase_indent(false, indentless);
        for item in items {
            self.write_indent();
            self.write_indicator("-", true, false, true);
            self.expect_node(item, Context::default());
        }
        self.pop_indent();
    }

    /// `expect_block_mapping` and its keys and values.
    fn expect_block_mapping(&mut self, pairs: &[(Yaml, Yaml)]) {
        self.increase_indent(false, false);
        let mapping = Context {
            mapping: true,
            ..Context::default()
        };
        for (key, value) in pairs {
            self.write_indent();
            if check_simple_key(key) {
                self.expect_node(
                    key,
                    Context {
                        simple_key: true,
                        ..mapping
                    },
                );
                self.write_indicator(":", false, false, false);
                self.expect_node(value, mapping);
            } else {
                self.write_indicator("?", true, false, true);
                self.expect_node(key, mapping);
                self.write_indent();
                self.write_indicator(":", true, false, true);
                self.expect_node(value, mapping);
            }
        }
        self.pop_indent();
    }

    /// `process_tag` then `expect_scalar` (`increase_indent(flow=True)`, `process_scalar`, pop).
    fn expect_scalar(&mut self, scalar: &Scalar, ctx: Context) {
        let analysis = analyze_scalar(&scalar.value);
        let style = choose_scalar_style(scalar, &analysis, ctx);
        // process_tag: the tag is written only when the chosen style does not imply it.
        let implicit = match style {
            Style::Plain => scalar.implicit_plain,
            Style::Single | Style::Double => scalar.implicit_quoted,
        };
        if !implicit {
            self.write_indicator(scalar.tag, true, false, false);
        }
        self.increase_indent(true, false);
        let split = !ctx.simple_key;
        match style {
            Style::Double => self.write_double_quoted(&scalar.value, split),
            Style::Single => self.write_single_quoted(&scalar.value, split),
            Style::Plain => self.write_plain(&scalar.value, split, ctx.root),
        }
        self.pop_indent();
    }
}

/// `check_simple_key`: the short tag and the text together under 128 characters, and a scalar that is
/// not empty and has no line break, or an empty list or map.
fn check_simple_key(node: &Yaml) -> bool {
    match node {
        Yaml::Seq(items) => "!!seq".len() < 128 && items.is_empty(),
        Yaml::Map(pairs) => "!!map".len() < 128 && pairs.is_empty(),
        _ => match Scalar::of(node) {
            Some(scalar) => {
                let analysis = analyze_scalar(&scalar.value);
                let length = scalar.tag.len() + scalar.value.len();
                length < 128 && !analysis.empty && !analysis.multiline
            }
            None => false,
        },
    }
}

/// `choose_scalar_style` with `style=None`, `canonical` off and `flow_level` 0.
fn choose_scalar_style(scalar: &Scalar, analysis: &Analysis, ctx: Context) -> Style {
    if scalar.implicit_plain
        && !(ctx.simple_key && (analysis.empty || analysis.multiline))
        && analysis.allow_block_plain
    {
        return Style::Plain;
    }
    if analysis.allow_single_quoted && !(ctx.simple_key && analysis.multiline) {
        return Style::Single;
    }
    Style::Double
}

/// `analyze_scalar` with `allow_unicode` on.
fn analyze_scalar(scalar: &[char]) -> Analysis {
    if scalar.is_empty() {
        return Analysis {
            empty: true,
            multiline: false,
            allow_block_plain: true,
            allow_single_quoted: true,
        };
    }
    let len = scalar.len();
    let mut block_indicators = false;
    let mut line_breaks = false;
    let mut special_characters = false;
    let mut leading_space = false;
    let mut leading_break = false;
    let mut trailing_space = false;
    let mut trailing_break = false;
    let mut break_space = false;
    let mut space_break = false;

    if scalar.starts_with(&['-', '-', '-']) || scalar.starts_with(&['.', '.', '.']) {
        block_indicators = true;
    }
    let mut preceded_by_whitespace = true;
    let mut followed_by_whitespace = len == 1 || is_space_or_break(scalar[1]);
    let mut previous_space = false;
    let mut previous_break = false;

    for (index, &ch) in scalar.iter().enumerate() {
        if index == 0 {
            if "#,[]{}&*!|>'\"%@`".contains(ch) {
                block_indicators = true;
            }
            if (ch == '?' || ch == ':') && followed_by_whitespace {
                block_indicators = true;
            }
            if ch == '-' && followed_by_whitespace {
                block_indicators = true;
            }
        } else {
            if ch == ':' && followed_by_whitespace {
                block_indicators = true;
            }
            if ch == '#' && preceded_by_whitespace {
                block_indicators = true;
            }
        }

        if is_break(ch) {
            line_breaks = true;
        }
        let cp = code_point(ch);
        if !(ch == '\n' || (0x20..=0x7E).contains(&cp)) {
            let printable = (cp == 0x85
                || (0xA0..=0xD7FF).contains(&cp)
                || (0xE000..=0xFFFD).contains(&cp)
                || (0x10000..0x10FFFF).contains(&cp))
                && cp != 0xFEFF;
            if !printable {
                special_characters = true;
            }
        }

        if ch == ' ' {
            if index == 0 {
                leading_space = true;
            }
            if index == len - 1 {
                trailing_space = true;
            }
            if previous_break {
                break_space = true;
            }
            previous_space = true;
            previous_break = false;
        } else if is_break(ch) {
            if index == 0 {
                leading_break = true;
            }
            if index == len - 1 {
                trailing_break = true;
            }
            if previous_space {
                space_break = true;
            }
            previous_space = false;
            previous_break = true;
        } else {
            previous_space = false;
            previous_break = false;
        }

        preceded_by_whitespace = is_space_or_break(ch);
        followed_by_whitespace = index + 2 >= len || is_space_or_break(scalar[index + 2]);
    }

    let mut allow_block_plain = true;
    let mut allow_single_quoted = true;
    if leading_space || leading_break || trailing_space || trailing_break {
        allow_block_plain = false;
    }
    if break_space {
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if space_break || special_characters {
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if line_breaks || block_indicators {
        allow_block_plain = false;
    }
    Analysis {
        empty: false,
        multiline: line_breaks,
        allow_block_plain,
        allow_single_quoted,
    }
}

/// `Emitter.ESCAPE_REPLACEMENTS`.
fn escape_replacement(ch: char) -> Option<char> {
    Some(match ch {
        '\0' => '0',
        '\x07' => 'a',
        '\x08' => 'b',
        '\x09' => 't',
        '\x0A' => 'n',
        '\x0B' => 'v',
        '\x0C' => 'f',
        '\x0D' => 'r',
        '\x1B' => 'e',
        '"' => '"',
        '\\' => '\\',
        '\u{85}' => 'N',
        '\u{A0}' => '_',
        '\u{2028}' => 'L',
        '\u{2029}' => 'P',
        _ => return None,
    })
}

/// The escape `write_double_quoted` writes for `ch`.
fn escape(ch: char) -> String {
    if let Some(name) = escape_replacement(ch) {
        return format!("\\{name}");
    }
    let cp = code_point(ch);
    if cp <= 0xFF {
        format!("\\x{cp:02X}")
    } else if cp <= 0xFFFF {
        format!("\\u{cp:04X}")
    } else {
        format!("\\U{cp:08X}")
    }
}

/// The scalar writers.
impl Emitter {
    /// The breaks `text[start..end]` of a quoted or plain scalar: an extra line break before a first `\n`,
    /// then each break, then `write_indent`.
    fn write_breaks(&mut self, breaks: &[char]) {
        if breaks.first() == Some(&'\n') {
            self.write_line_break(None);
        }
        for &br in breaks {
            if br == '\n' {
                self.write_line_break(None);
            } else {
                self.write_line_break(Some(br));
            }
        }
        self.write_indent();
    }

    /// `write_plain(text, split)`.
    fn write_plain(&mut self, text: &[char], split: bool, root: bool) {
        if root {
            self.open_ended = true;
        }
        if text.is_empty() {
            return;
        }
        if !self.whitespace {
            self.write_text(&[' ']);
        }
        self.whitespace = false;
        self.indention = false;
        let mut spaces = false;
        let mut breaks = false;
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end && self.column > BEST_WIDTH && split {
                        self.write_indent();
                        self.whitespace = false;
                        self.indention = false;
                    } else {
                        self.write_text(&text[start..end]);
                    }
                    start = end;
                }
            } else if breaks {
                if !ch.is_some_and(is_break) {
                    self.write_breaks(&text[start..end]);
                    self.whitespace = false;
                    self.indention = false;
                    start = end;
                }
            } else if ch.map_or(true, |c| c == ' ' || is_break(c)) {
                self.write_text(&text[start..end]);
                start = end;
            }
            if let Some(c) = ch {
                spaces = c == ' ';
                breaks = is_break(c);
            }
        }
    }

    /// `write_single_quoted(text, split)`.
    fn write_single_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("'", true, false, false);
        let mut spaces = false;
        let mut breaks = false;
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end
                        && self.column > BEST_WIDTH
                        && split
                        && start != 0
                        && end != text.len()
                    {
                        self.write_indent();
                    } else {
                        self.write_text(&text[start..end]);
                    }
                    start = end;
                }
            } else if breaks {
                if !ch.is_some_and(is_break) {
                    self.write_breaks(&text[start..end]);
                    start = end;
                }
            } else if ch.map_or(true, |c| c == ' ' || is_break(c) || c == '\'') && start < end {
                self.write_text(&text[start..end]);
                start = end;
            }
            if ch == Some('\'') {
                self.write_text(&['\'', '\'']);
                start = end + 1;
            }
            if let Some(c) = ch {
                spaces = c == ' ';
                breaks = is_break(c);
            }
        }
        self.write_indicator("'", false, false, false);
    }

    /// `write_double_quoted(text, split)` with `allow_unicode` on.
    fn write_double_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("\"", true, false, false);
        let len = text.len();
        let mut start = 0;
        for end in 0..=len {
            let ch = text.get(end).copied();
            let raw = ch.is_some_and(|c| {
                let cp = code_point(c);
                !matches!(
                    c,
                    '"' | '\\' | '\u{85}' | '\u{2028}' | '\u{2029}' | '\u{FEFF}'
                ) && ((0x20..=0x7E).contains(&cp)
                    || (0xA0..=0xD7FF).contains(&cp)
                    || (0xE000..=0xFFFD).contains(&cp))
            });
            if !raw {
                if start < end {
                    self.write_text(&text[start..end]);
                    start = end;
                }
                if let Some(c) = ch {
                    let data = escape(c);
                    self.column += data.chars().count();
                    self.out.push_str(&data);
                    start = end + 1;
                }
            }
            // `self.column + (end - start)`: `start` can be `end + 1` after an escape.
            if 0 < end
                && end + 1 < len
                && (ch == Some(' ') || start >= end)
                && self.column + end > BEST_WIDTH + start
                && split
            {
                if start < end {
                    self.write_text(&text[start..end]);
                    start = end;
                }
                self.write_text(&['\\']);
                self.write_indent();
                self.whitespace = false;
                self.indention = false;
                if text[start] == ' ' {
                    self.write_text(&['\\']);
                }
            }
        }
        self.write_indicator("\"", false, false, false);
    }
}

#[cfg(test)]
mod tests {
    //! Rows recorded on the real PyYAML 6.0.2, and other cases
    //! run on the real library, as literals.
    use super::safe_dump;
    use crate::deps::yaml::Yaml;

    fn s(text: &str) -> Yaml {
        Yaml::Str(text.to_string())
    }

    fn map(pairs: Vec<(Yaml, Yaml)>) -> Yaml {
        Yaml::Map(pairs)
    }

    fn seq(items: Vec<Yaml>) -> Yaml {
        Yaml::Seq(items)
    }

    /// The text as a mapping value, as a mapping key and as a list item (the scalar probes).
    fn check_scalar(text: &str, value: &str, key: &str, item: &str) {
        assert_eq!(
            safe_dump(&map(vec![(s("title"), s(text))])),
            value,
            "value {text:?}"
        );
        assert_eq!(
            safe_dump(&map(vec![(s(text), s("x"))])),
            key,
            "key {text:?}"
        );
        assert_eq!(safe_dump(&seq(vec![s(text)])), item, "item {text:?}");
    }

    #[test]
    fn test_dump_block_layout() {
        let data = map(vec![
            (s("nav"), seq(vec![])),
            (s("plugins"), seq(vec![s("techdocs-core")])),
            (s("m"), map(vec![])),
            (s("edit_uri"), s("")),
        ]);
        assert_eq!(
            safe_dump(&data),
            "nav: []\nplugins:\n- techdocs-core\nm: {}\nedit_uri: ''\n"
        );
        let data = map(vec![(
            s("nav"),
            seq(vec![
                map(vec![(
                    s("Auth"),
                    seq(vec![
                        map(vec![(s("Auth"), s("auth.md"))]),
                        map(vec![(s("Login"), s("auth/login.md"))]),
                    ]),
                )]),
                map(vec![(s("E"), s("e.md"))]),
            ]),
        )]);
        assert_eq!(
            safe_dump(&data),
            "nav:\n- Auth:\n  - Auth: auth.md\n  - Login: auth/login.md\n- E: e.md\n"
        );
        let data = seq(vec![
            seq(vec![s("a"), s("b")]),
            seq(vec![seq(vec![s("c")])]),
            seq(vec![]),
            seq(vec![seq(vec![])]),
            seq(vec![map(vec![])]),
        ]);
        assert_eq!(
            safe_dump(&data),
            "- - a\n  - b\n- - - c\n- []\n- - []\n- - {}\n"
        );
        let data = seq(vec![
            map(vec![(s("k"), s("v")), (s("k2"), s("v2"))]),
            map(vec![(
                s("k3"),
                map(vec![(s("k4"), s("v4")), (s("k5"), seq(vec![s("x")]))]),
            )]),
        ]);
        assert_eq!(
            safe_dump(&data),
            "- k: v\n  k2: v2\n- k3:\n    k4: v4\n    k5:\n    - x\n"
        );
        let data = map(vec![(
            s("a"),
            map(vec![(
                s("b"),
                map(vec![(
                    s("c"),
                    seq(vec![
                        s("x"),
                        seq(vec![s("y"), s("z")]),
                        seq(vec![]),
                        map(vec![]),
                        map(vec![(s("k"), seq(vec![s("v")]))]),
                    ]),
                )]),
            )]),
        )]);
        assert_eq!(
            safe_dump(&data),
            "a:\n  b:\n    c:\n    - x\n    - - y\n      - z\n    - []\n    - {}\n    - k:\n      - v\n"
        );
        let data = seq(vec![s("a"), seq(vec![s("b"), seq(vec![])]), map(vec![])]);
        assert_eq!(safe_dump(&data), "- a\n- - b\n  - []\n- {}\n");
        let data = seq(vec![
            seq(vec![map(vec![
                (s("a"), s("b")),
                (s("c"), seq(vec![s("d")])),
            ])]),
            seq(vec![seq(vec![s("x")])]),
        ]);
        assert_eq!(safe_dump(&data), "- - a: b\n    c:\n    - d\n- - - x\n");
    }

    #[test]
    fn test_dump_plain_or_quoted() {
        check_scalar("Shop", "title: Shop\n", "Shop: x\n", "- Shop\n");
        check_scalar("it's", "title: it's\n", "it's: x\n", "- it's\n");
        check_scalar("a:", "title: 'a:'\n", "'a:': x\n", "- 'a:'\n");
        check_scalar("a #b", "title: 'a #b'\n", "'a #b': x\n", "- 'a #b'\n");
        check_scalar("- a", "title: '- a'\n", "'- a': x\n", "- '- a'\n");
        check_scalar("---x", "title: '---x'\n", "'---x': x\n", "- '---x'\n");
        check_scalar(
            "[WIP] Title",
            "title: '[WIP] Title'\n",
            "'[WIP] Title': x\n",
            "- '[WIP] Title'\n",
        );
        check_scalar("", "title: ''\n", "? ''\n: x\n", "- ''\n");
    }

    #[test]
    fn test_dump_resolver_words_are_quoted() {
        check_scalar("yes", "title: 'yes'\n", "'yes': x\n", "- 'yes'\n");
        check_scalar("017", "title: '017'\n", "'017': x\n", "- '017'\n");
        check_scalar("1:20", "title: '1:20'\n", "'1:20': x\n", "- '1:20'\n");
        check_scalar(
            "2026-11-01",
            "title: '2026-11-01'\n",
            "'2026-11-01': x\n",
            "- '2026-11-01'\n",
        );
        check_scalar("<<", "title: '<<'\n", "'<<': x\n", "- '<<'\n");
        check_scalar("=", "title: '='\n", "'=': x\n", "- '='\n");
        check_scalar("0o17", "title: 0o17\n", "0o17: x\n", "- 0o17\n");
        check_scalar(
            "2026-1-1",
            "title: 2026-1-1\n",
            "2026-1-1: x\n",
            "- 2026-1-1\n",
        );
    }

    #[test]
    fn test_dump_long_and_odd_keys() {
        let k122 = "k".repeat(122);
        let k123 = "k".repeat(123);
        assert_eq!(
            safe_dump(&map(vec![(s(&k122), s("v"))])),
            format!("{k122}: v\n")
        );
        assert_eq!(
            safe_dump(&map(vec![(s(&k123), s("v"))])),
            format!("? {k123}\n: v\n")
        );
        let astral = "\u{1F680}".repeat(123);
        assert_eq!(
            safe_dump(&map(vec![(s(&astral), s("v"))])),
            format!("? {astral}\n: v\n")
        );
        let astral = "\u{1F680}".repeat(122);
        assert_eq!(
            safe_dump(&map(vec![(s(&astral), s("v"))])),
            format!("{astral}: v\n")
        );
        // The escapes written for the tabs are not counted, the tabs are.
        let tabs = "\t".repeat(122);
        assert_eq!(
            safe_dump(&map(vec![(s(&tabs), s("v"))])),
            format!("\"{}\": v\n", "\\t".repeat(122))
        );
        let tabs = "\t".repeat(123);
        assert_eq!(
            safe_dump(&map(vec![(s(&tabs), s("v"))])),
            format!("? \"{}\"\n: v\n", "\\t".repeat(123))
        );
        assert_eq!(
            safe_dump(&map(vec![(s(""), s("v")), (s("b"), s("w"))])),
            "? ''\n: v\nb: w\n"
        );
        assert_eq!(
            safe_dump(&map(vec![(s("a\nb"), s("v")), (s("c"), s("d"))])),
            "? 'a\n\n  b'\n: v\nc: d\n"
        );
        assert_eq!(
            safe_dump(&map(vec![(s(&k123), seq(vec![s("a"), s("b")]))])),
            format!("? {k123}\n: - a\n  - b\n")
        );
        assert_eq!(
            safe_dump(&map(vec![(s(&k123), map(vec![(s("a"), s("b"))]))])),
            format!("? {k123}\n: a: b\n")
        );
        assert_eq!(
            safe_dump(&map(vec![(s(&k123), seq(vec![]))])),
            format!("? {k123}\n: []\n")
        );
        // An empty list or map is a simple key.
        assert_eq!(safe_dump(&map(vec![(seq(vec![]), s("v"))])), "[]: v\n");
    }

    #[test]
    fn test_dump_unicode_and_escapes() {
        check_scalar("\u{e9}", "title: \u{e9}\n", "\u{e9}: x\n", "- \u{e9}\n");
        check_scalar(
            "\u{1F680} launch",
            "title: \u{1F680} launch\n",
            "\u{1F680} launch: x\n",
            "- \u{1F680} launch\n",
        );
        check_scalar(
            "\u{D7FF}",
            "title: \u{D7FF}\n",
            "\u{D7FF}: x\n",
            "- \u{D7FF}\n",
        );
        check_scalar(
            "\u{1F680}\tlaunch",
            "title: \"\\U0001F680\\tlaunch\"\n",
            "\"\\U0001F680\\tlaunch\": x\n",
            "- \"\\U0001F680\\tlaunch\"\n",
        );
        check_scalar(
            "a\x7fb",
            "title: \"a\\x7Fb\"\n",
            "\"a\\x7Fb\": x\n",
            "- \"a\\x7Fb\"\n",
        );
        check_scalar(
            "\u{FEFF}a",
            "title: \"\\uFEFFa\"\n",
            "\"\\uFEFFa\": x\n",
            "- \"\\uFEFFa\"\n",
        );
        check_scalar(
            "\u{10FFFF}",
            "title: \"\\U0010FFFF\"\n",
            "\"\\U0010FFFF\": x\n",
            "- \"\\U0010FFFF\"\n",
        );
        check_scalar(
            "a\\b\tc",
            "title: \"a\\\\b\\tc\"\n",
            "\"a\\\\b\\tc\": x\n",
            "- \"a\\\\b\\tc\"\n",
        );
        check_scalar(
            "a\0b",
            "title: \"a\\0b\"\n",
            "\"a\\0b\": x\n",
            "- \"a\\0b\"\n",
        );
    }

    #[test]
    fn test_dump_line_breaks_in_a_string() {
        check_scalar(
            "a\nb",
            "title: 'a\n\n  b'\n",
            "? 'a\n\n  b'\n: x\n",
            "- 'a\n\n  b'\n",
        );
        check_scalar(
            "a \nb",
            "title: \"a \\nb\"\n",
            "? \"a \\nb\"\n: x\n",
            "- \"a \\nb\"\n",
        );
        check_scalar(
            "a\n b",
            "title: \"a\\n b\"\n",
            "? \"a\\n b\"\n: x\n",
            "- \"a\\n b\"\n",
        );
        check_scalar(
            "a\u{85}b",
            "title: 'a\u{85}  b'\n",
            "? 'a\u{85}  b'\n: x\n",
            "- 'a\u{85}  b'\n",
        );
        let data = map(vec![(s("a"), s("yes\n")), (s("c"), s("x\n"))]);
        assert_eq!(safe_dump(&data), "a: 'yes\n\n  '\nc: 'x\n\n  '\n");
        assert_eq!(safe_dump(&s("a\u{2028}b")), "'a\u{2028}  b'\n");
        assert_eq!(safe_dump(&s("a\u{2028}\u{2028} b")), "\"a\\L\\L b\"\n");
        assert_eq!(
            safe_dump(&map(vec![(s("k"), s("a\n\nb"))])),
            "k: 'a\n\n\n  b'\n"
        );
        assert_eq!(
            safe_dump(&map(vec![(s("k"), s("a\u{85}b \u{2029}c"))])),
            "k: \"a\\Nb \\Pc\"\n"
        );
        assert_eq!(
            safe_dump(&map(vec![(s("line one\nline two"), s("v"))])),
            "? 'line one\n\n  line two'\n: v\n"
        );
    }

    #[test]
    fn test_dump_width_1000_plain_and_single_quoted() {
        let words = format!("{}end", "word ".repeat(209));
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&words))])),
            format!(
                "a: {}word\n  {}end\n",
                "word ".repeat(199),
                "word ".repeat(9)
            )
        );
        // A simple key is never cut; a `? key` is.
        assert_eq!(
            safe_dump(&map(vec![(s(&words), s("v"))])),
            format!(
                "? {}word\n  {}end\n: v\n",
                "word ".repeat(199),
                "word ".repeat(9)
            )
        );
        let x = "x".repeat(1100);
        assert_eq!(safe_dump(&map(vec![(s("a"), s(&x))])), format!("a: {x}\n"));
        let doubled = format!("{}end", "word  ".repeat(180));
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&doubled))])),
            format!("a: {doubled}\n")
        );
        let x997 = "x".repeat(997);
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&format!("{x997} y z w")))])),
            format!("a: {x997} y\n  z w\n")
        );
        let x998 = "x".repeat(998);
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&format!("{x998} y z w")))])),
            format!("a: {x998}\n  y z w\n")
        );
        assert_eq!(
            safe_dump(&seq(vec![s(&format!("{x998} y z w"))])),
            format!("- {x998} y\n  z w\n")
        );
        let e = format!("{}{}", "\u{e9}".repeat(5), "x".repeat(990));
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&format!("{e} y z w")))])),
            format!("a: {e} y z\n  w\n")
        );
        let x990 = "x".repeat(990);
        let nested = map(vec![(
            s("nav"),
            seq(vec![map(vec![(
                s("t"),
                seq(vec![map(vec![(s("k"), s(&format!("{x990} y z w")))])]),
            )])]),
        )]);
        assert_eq!(
            safe_dump(&nested),
            format!("nav:\n- t:\n  - k: {x990} y z\n      w\n")
        );
        let single = format!("{}end", "word: ".repeat(179));
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&single))])),
            format!(
                "a: '{}word:\n  {}end'\n",
                "word: ".repeat(166),
                "word: ".repeat(12)
            )
        );
        let quote = format!("#{x990} it's it's a b c");
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&quote))])),
            format!("a: '#{x990} it''s\n  it''s a b c'\n")
        );
        let x996 = "x".repeat(996);
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&format!("#{x996} y z w")))])),
            format!("a: '#{x996}\n  y z w'\n")
        );
    }

    #[test]
    fn test_dump_width_1000_double_quoted() {
        let words = format!("{}end", "word\t ".repeat(149));
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&words))])),
            format!(
                "a: \"{}word\\t\\\n  \\ {}end\"\n",
                "word\\t ".repeat(142),
                "word\\t ".repeat(6)
            )
        );
        let tabs = "\t".repeat(520);
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&tabs))])),
            format!("a: \"{}\\\n  {}\"\n", "\\t".repeat(499), "\\t".repeat(21))
        );
        let x993 = "x".repeat(993);
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&format!("\t{x993} y z w")))])),
            format!("a: \"\\t{x993} y\\\n  \\ z w\"\n")
        );
        let x980 = "x".repeat(980);
        let astral = format!("\t{x980}{} y z w", "\u{1F680}".repeat(4));
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&astral))])),
            format!("a: \"\\t{x980}\\U0001F680\\U0001F680\\\n  \\U0001F680\\U0001F680 y z w\"\n")
        );
        let x1100 = "x".repeat(1100);
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s(&format!("\t{x1100}")))])),
            format!("a: \"\\t{x1100}\"\n")
        );
        assert_eq!(
            safe_dump(&map(vec![(s(&format!("\t{x1100}")), s("v"))])),
            format!("? \"\\t{x1100}\"\n: v\n")
        );
    }

    #[test]
    fn test_dump_escaped_byte_of_a_file_name() {
        // Python's `'x\udcfe.md'` is `x\u{10DCFE}.md` here (decision `text`).
        assert_eq!(
            safe_dump(&map(vec![(s("a"), s("x\u{10DCFE}.md"))])),
            "a: \"x\\uDCFE.md\"\n"
        );
        let nav = map(vec![(
            s("nav"),
            seq(vec![map(vec![(s("p\u{10DC80}"), s("a/\u{10DCFF} b.md"))])]),
        )]);
        assert_eq!(
            safe_dump(&nav),
            "nav:\n- \"p\\uDC80\": \"a/\\uDCFF b.md\"\n"
        );
        assert_eq!(safe_dump(&s("x\u{10DCFE}")), "\"x\\uDCFE\"\n");
    }

    #[test]
    fn test_dump_values_that_are_not_strings() {
        let data = map(vec![
            (s("a"), Yaml::Null),
            (s("b"), Yaml::Bool(true)),
            (s("c"), Yaml::Bool(false)),
            (s("d"), Yaml::Int(5)),
            (s("e"), Yaml::Int(-7)),
            (s("f"), Yaml::Float(1.5)),
            (s("g"), Yaml::Float(1e20)),
            (s("h"), Yaml::Float(f64::INFINITY)),
            (s("i"), Yaml::Float(f64::NEG_INFINITY)),
            (s("j"), Yaml::Float(f64::NAN)),
            (s("k"), Yaml::Float(1e-5)),
            (s("l"), Yaml::Float(0.0)),
            (s("m"), Yaml::Float(100.0)),
            (s("n"), Yaml::Float(-0.0)),
            (s("o"), Yaml::Float(1e16)),
            (s("p"), Yaml::Float(123456789.125)),
        ]);
        assert_eq!(
            safe_dump(&data),
            "a: null\nb: true\nc: false\nd: 5\ne: -7\nf: 1.5\ng: 1.0e+20\nh: .inf\ni: -.inf\nj: .nan\n\
             k: 1.0e-05\nl: 0.0\nm: 100.0\nn: -0.0\no: 1.0e+16\np: 123456789.125\n"
        );
        let keys = map(vec![
            (Yaml::Null, s("a")),
            (Yaml::Int(1), s("c")),
            (Yaml::Float(1.5), s("d")),
        ]);
        assert_eq!(safe_dump(&keys), "null: a\n1: c\n1.5: d\n");
        assert_eq!(
            safe_dump(&map(vec![(s("x"), seq(vec![Yaml::Null, Yaml::Int(1)]))])),
            "x:\n- null\n- 1\n"
        );
    }

    #[test]
    fn test_dump_scalar_at_the_root() {
        assert_eq!(safe_dump(&s("abc")), "abc\n...\n");
        assert_eq!(safe_dump(&s("a: b")), "'a: b'\n");
        assert_eq!(safe_dump(&s("")), "''\n");
        assert_eq!(safe_dump(&seq(vec![])), "[]\n");
        assert_eq!(safe_dump(&map(vec![])), "{}\n");
        assert_eq!(safe_dump(&Yaml::Null), "null\n...\n");
        assert_eq!(safe_dump(&Yaml::Int(5)), "5\n...\n");
        assert_eq!(safe_dump(&Yaml::Float(1.5)), "1.5\n...\n");
        assert_eq!(safe_dump(&Yaml::Bool(true)), "true\n...\n");
    }
}
