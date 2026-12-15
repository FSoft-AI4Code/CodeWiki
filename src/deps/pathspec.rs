//! Facade for the Python library `pathspec` 0.12.1: the slice CodeWiki uses,
//! `GitIgnoreSpec.from_lines(lines)` and `spec.check_file(path).include`. The answers are pathspec's,
//! not Git's.
//!
//! Translated line for line from pathspec (`patterns/gitwildmatch.py`: `pattern_to_regex`,
//! `_translate_segment_glob`; `gitignore.py`: `_match_file`; `pattern.py`: `RegexPattern`;
//! `util.py`: `normalize_file`). Each line is written twice, side by side: once as pathspec's regex
//! text (Python's `re` syntax, what `pattern_to_regex` returns) and once in the syntax of the crate
//! `regex`, which runs the match. The crate is named in this file only.

use crate::py;

/// pathspec's `_DIR_MARK`: the group that takes the "/" of a folder match.
const DIR_MARK: &str = "ps_d";

/// `pathspec.GitIgnoreSpec`: the compiled lines of ONE .gitignore file, in file order.
/// Lines that do nothing (comments, blanks, a lone "/") are not kept.
#[derive(Debug, Clone)]
pub struct GitIgnoreSpec {
    /// One compiled pattern per active line, in file order.
    patterns: Vec<Pattern>,
}

impl GitIgnoreSpec {
    /// `GitIgnoreSpec.from_lines(lines)` with the default pattern class (GitWildMatchPattern).
    /// An empty line is dropped; the first bad line fails the whole call (no partial spec).
    pub fn from_lines<I, S>(lines: I) -> Result<GitIgnoreSpec, SpecError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut patterns = Vec::new();
        for line in lines {
            let line = line.as_ref();
            if line.is_empty() {
                continue;
            }
            if let Some(pattern) = compile_line(line)? {
                patterns.push(pattern);
            }
        }
        Ok(GitIgnoreSpec { patterns })
    }

    /// `spec.check_file(file).include`: `Some(true)` ignored, `Some(false)` un-ignored, `None` no match.
    /// pathspec's order rule (`GitIgnoreSpec._match_file`), not "the last matching line wins".
    pub fn check_file(&self, file: &str) -> Option<bool> {
        let file = normalize_file(file);
        let mut out_include: Option<bool> = None;
        let mut out_priority = 0;
        for pattern in &self.patterns {
            let Some(kind) = pattern.match_file(file) else {
                continue;
            };
            let dir_mark = kind == MatchKind::Directory;
            let priority = if dir_mark { 1 } else { 2 };
            if pattern.include && dir_mark {
                out_include = Some(pattern.include);
                out_priority = priority;
            } else if priority >= out_priority {
                out_include = Some(pattern.include);
                out_priority = priority;
            }
        }
        out_include
    }
}

/// `GitWildMatchPattern.pattern_to_regex(line)`: the regex text (Python `re` syntax) and `include`.
/// `Ok(None)`: the line does nothing. A backwards range is `Ok` here (only `re.compile` fails on it).
pub fn pattern_to_regex(line: &str) -> Result<Option<(String, bool)>, SpecError> {
    Ok(translate(line)?.map(|t| (t.py, t.include)))
}

/// How one line matched one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    /// The line matched the path itself (priority 2).
    File,
    /// The line matched a folder: the regex group `ps_d` took the "/" (priority 1).
    Directory,
}

/// `GitWildMatchPattern(line).match_file(file)`: ONE line against ONE path, not normalised.
pub fn match_line(line: &str, file: &str) -> Result<Option<MatchKind>, SpecError> {
    Ok(compile_line(line)?.and_then(|pattern| pattern.match_file(file)))
}

/// Why `from_lines` failed. The `String` of each variant is the whole message, Python's `str(e)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecError {
    /// pathspec's `GitWildMatchPatternError` (a `ValueError`): `Invalid git pattern: '<line>'`.
    InvalidPattern(String),
    /// Python's `re.error` for a backwards range in a bracket expression (not a `ValueError`):
    /// `bad character range z-a at position 10`.
    BadCharacterRange(String),
}

impl SpecError {
    /// `isinstance(e, ValueError)`.
    pub fn is_value_error(&self) -> bool {
        matches!(self, SpecError::InvalidPattern(_))
    }

    /// `GitWildMatchPatternError(f"Invalid git pattern: {original_pattern!r}")`.
    fn invalid(original: &str) -> SpecError {
        SpecError::InvalidPattern(format!(
            "Invalid git pattern: {}",
            py::fmt::repr_str(original)
        ))
    }
}

impl std::fmt::Display for SpecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpecError::InvalidPattern(msg) | SpecError::BadCharacterRange(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for SpecError {}

impl crate::py::exceptions::PyException for SpecError {
    fn class_name(&self) -> &str {
        match self {
            SpecError::InvalidPattern(_) => "GitWildMatchPatternError",
            SpecError::BadCharacterRange(_) => "error",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

// ---- matching

/// One active line: `RegexPattern` with its `include` and compiled regex.
#[derive(Debug, Clone)]
struct Pattern {
    include: bool,
    matcher: regex::Regex,
}

impl Pattern {
    /// `RegexPattern.match_file` + the look at the group `ps_d`: `None` = no match.
    /// Every regex starts with `^`, so a search is Python's `re.match`.
    fn match_file(&self, file: &str) -> Option<MatchKind> {
        let caps = self.matcher.captures(file)?;
        // `groupdict().get(_DIR_MARK)` is truthy: the group took part (it then holds "/").
        let dir_mark = caps.name(DIR_MARK).is_some_and(|m| !m.as_str().is_empty());
        Some(if dir_mark {
            MatchKind::Directory
        } else {
            MatchKind::File
        })
    }
}

/// `RegexPattern.__init__`: one line as a Pattern (translate, then compile). `Ok(None)`: the line
/// does nothing.
fn compile_line(line: &str) -> Result<Option<Pattern>, SpecError> {
    let Some(translated) = translate(line)? else {
        return Ok(None);
    };
    // `re.compile` fails on the first backwards range of the regex.
    if let Some(msg) = translated.bad_range {
        return Err(SpecError::BadCharacterRange(msg));
    }
    // Python's `re` has no size limit; the crate's default refuses very long lines.
    let matcher = regex::RegexBuilder::new(&translated.rx)
        .size_limit(usize::MAX)
        .build()
        .map_err(|_| SpecError::invalid(line))?;
    Ok(Some(Pattern {
        include: translated.include,
        matcher,
    }))
}

/// `util.normalize_file` on POSIX: drop one leading "/", or else one leading "./".
fn normalize_file(file: &str) -> &str {
    if let Some(rest) = file.strip_prefix('/') {
        rest
    } else if let Some(rest) = file.strip_prefix("./") {
        rest
    } else {
        file
    }
}

// ---- translation

/// The characters Python's `re.escape` puts a backslash before (Python 3.7 and later).
const RE_SPECIAL: &str = "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c";

/// The regex of one line, written twice side by side: `py` is pathspec's text (Python's `re` syntax),
/// `rx` the same regex for the crate `regex`. Every piece goes through one method, so the two texts
/// cannot drift apart.
#[derive(Debug, Default)]
struct Out {
    py: String,
    /// The length of `py` in code points (the unit of a `re.error` position).
    py_len: usize,
    rx: String,
    /// The message of the first backwards range of the line (`re.compile`'s error).
    bad_range: Option<String>,
}

impl Out {
    fn push_py(&mut self, c: char) {
        self.py.push(c);
        self.py_len += 1;
    }

    /// A fixed piece of the tables: the same text in both.
    fn fixed(&mut self, text: &str) {
        self.py.push_str(text);
        self.py_len += text.chars().count();
        self.rx.push_str(text);
    }

    /// A literal character: `re.escape(c)` in `py`, `c` or `\x{HEX}` in `rx`.
    fn literal(&mut self, c: char) {
        if RE_SPECIAL.contains(c) {
            self.push_py('\\');
        }
        self.push_py(c);
        if c.is_ascii_alphanumeric() {
            self.rx.push(c);
        } else {
            push_hex(&mut self.rx, c);
        }
    }

    /// A `[` with no closing bracket: `\[`.
    fn open_bracket_literal(&mut self) {
        self.push_py('\\');
        self.push_py('[');
        push_hex(&mut self.rx, '[');
    }

    /// A bracket expression: in `py` as pathspec writes it (`[`, `^` when negated, the body with every
    /// backslash doubled, `]`); in `rx` read the way Python's `re` reads that text, every character
    /// as `\x{HEX}`. A backwards range keeps its `re.error` message in `bad_range` (the first one).
    fn bracket(&mut self, negate: bool, body: &[char]) {
        // Where `re` reports a range: the index of its first character in `py`.
        let mut pos = self.py_len + 1 + usize::from(negate);
        self.push_py('[');
        self.rx.push('[');
        if negate {
            self.push_py('^');
            self.rx.push('^');
        }
        for &c in body {
            if c == '\\' {
                self.push_py('\\');
            }
            self.push_py(c);
        }
        self.push_py(']');

        let width = |c: char| if c == '\\' { 2 } else { 1 };
        let mut k = 0;
        while k < body.len() {
            let lo = body[k];
            k += 1;
            if k < body.len() && body[k] == '-' {
                if k + 1 == body.len() {
                    // "x-]": the two characters are plain.
                    push_hex(&mut self.rx, lo);
                    push_hex(&mut self.rx, '-');
                    break;
                }
                let hi = body[k + 1];
                k += 2;
                if hi < lo {
                    if self.bad_range.is_none() {
                        self.bad_range = Some(format!(
                            "bad character range {}-{} at position {}",
                            re_text(lo),
                            re_text(hi),
                            pos
                        ));
                    }
                } else {
                    push_hex(&mut self.rx, lo);
                    self.rx.push('-');
                    push_hex(&mut self.rx, hi);
                }
                pos += width(lo) + 1 + width(hi);
            } else {
                push_hex(&mut self.rx, lo);
                pos += width(lo);
            }
        }
        self.rx.push(']');
    }

    /// The end mark: Python's `$` also matches before one final "\n", the crate's `$` does not.
    fn end(&mut self) {
        self.push_py('$');
        self.rx.push_str(r"\n?\z");
    }
}

/// One character as `\x{HEX}`: a literal for the crate whatever the character is.
fn push_hex(rx: &mut String, c: char) {
    rx.push_str(&format!("\\x{{{:X}}}", u32::from(c)));
}

/// A character of a bracket body as `re` writes it in a message: a backslash is the pair `\\`.
fn re_text(c: char) -> String {
    if c == '\\' {
        "\\\\".to_string()
    } else {
        c.to_string()
    }
}

/// The two texts of one line and its `include`.
#[derive(Debug)]
struct Translated {
    include: bool,
    py: String,
    rx: String,
    bad_range: Option<String>,
}

/// `GitWildMatchPattern.pattern_to_regex`, with both texts. `Ok(None)`: the line does nothing.
/// Err: `InvalidPattern` only (a backwards range is kept in `bad_range`: `re.compile` fails later).
fn translate(original: &str) -> Result<Option<Translated>, SpecError> {
    // EDGE CASE: a pattern that ends with backslash + space is only stripped on the left.
    let mut pattern = if original.ends_with("\\ ") {
        py::text::lstrip(original)
    } else {
        py::text::strip(original)
    };
    // A comment, a lone "/" (matches nothing, as `git check-ignore`) or a blank line: no operation.
    if pattern.starts_with('#') || pattern == "/" || pattern.is_empty() {
        return Ok(None);
    }
    let include = match pattern.strip_prefix('!') {
        Some(rest) => {
            pattern = rest;
            false
        }
        None => true,
    };

    let mut segs: Vec<&str> = pattern.split('/').collect();
    // Taken before the normalisation below.
    let is_dir_pattern = segs.last().is_some_and(|seg| seg.is_empty());

    // EDGE CASE: a run of "**" segments counts as one.
    for i in (1..segs.len()).rev() {
        if segs[i - 1] == "**" && segs[i] == "**" {
            segs.remove(i);
        }
    }

    if segs.len() == 2 && segs[0] == "**" && segs[1].is_empty() {
        // EDGE CASE: "**/" matches everything except the files at the root (pathspec's override).
        let mut out = Out::default();
        out.fixed(&format!("^.+(?P<{DIR_MARK}>/).*"));
        out.end();
        return Ok(Some(Translated {
            include,
            py: out.py,
            rx: out.rx,
            bad_range: None,
        }));
    }

    if segs.first().is_some_and(|seg| seg.is_empty()) {
        // A leading "/" ties the pattern to the root.
        segs.remove(0);
    } else if (segs.len() == 1 || (segs.len() == 2 && segs[1].is_empty())) && segs[0] != "**" {
        // A single name (also "name/") matches at any depth: "**/name".
        segs.insert(0, "**");
    }

    if segs.is_empty() {
        // Nothing is left of the pattern.
        return Err(SpecError::invalid(original));
    }

    let end = segs.len() - 1;
    if segs[end].is_empty() && segs.len() > 1 {
        // A trailing "/" matches what is under the folder: "name/**".
        segs[end] = "**";
    }

    let tail = format!("(?:(?P<{DIR_MARK}>/).*)?");
    let mut out = Out::default();
    out.fixed("^");
    let mut need_slash = false;
    for (i, seg) in segs.iter().copied().enumerate() {
        if seg == "**" {
            if i == 0 && i == end {
                // Only "**": every path.
                out.fixed("[^/]+(?:/.*)?");
            } else if i == 0 {
                // Any leading folders.
                out.fixed("(?:.+/)?");
                need_slash = false;
            } else if i == end {
                // Anything under the folder.
                if is_dir_pattern {
                    out.fixed(&format!("(?P<{DIR_MARK}>/).*"));
                } else {
                    out.fixed("/.*");
                }
            } else {
                // Zero or more inner folders.
                out.fixed("(?:/.+)?");
                need_slash = true;
            }
            continue;
        }
        if need_slash {
            out.fixed("/");
        }
        if seg == "*" {
            // One whole segment.
            out.fixed("[^/]+");
        } else {
            translate_segment_glob(seg, &mut out).map_err(|()| SpecError::invalid(original))?;
        }
        if i == end {
            // A pattern without a trailing "/" matches a file, or a folder and what is under it.
            out.fixed(&tail);
        }
        need_slash = true;
    }
    out.end();
    Ok(Some(Translated {
        include,
        py: out.py,
        rx: out.rx,
        bad_range: out.bad_range,
    }))
}

/// `GitWildMatchPattern._translate_segment_glob` (after `fnmatch.translate`).
/// `Err(())`: a backslash with nothing after it.
fn translate_segment_glob(seg: &str, out: &mut Out) -> Result<(), ()> {
    let chars: Vec<char> = seg.chars().collect();
    let end = chars.len();
    let mut escape = false;
    let mut i = 0;
    while i < end {
        let c = chars[i];
        i += 1;
        if escape {
            escape = false;
            out.literal(c);
        } else if c == '\\' {
            escape = true;
        } else if c == '*' {
            // Any run of characters but "/".
            out.fixed("[^/]*");
        } else if c == '?' {
            // One character but "/".
            out.fixed("[^/]");
        } else if c == '[' {
            // Find the closing bracket: after an optional "!" or "^", a first "]" is a plain character.
            let mut j = i;
            if j < end && (chars[j] == '!' || chars[j] == '^') {
                j += 1;
            }
            if j < end && chars[j] == ']' {
                j += 1;
            }
            while j < end && chars[j] != ']' {
                j += 1;
            }
            if j < end {
                let negate = chars[i] == '!' || chars[i] == '^';
                let start = i + usize::from(negate);
                out.bracket(negate, &chars[start..j]);
                i = j + 1;
            } else {
                // No closing bracket: the "[" is a plain character.
                out.open_bracket_literal();
            }
        } else {
            out.literal(c);
        }
    }
    if escape {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;

    /// The letter of probe 06 for one answer of `match_line`.
    fn letter(kind: Option<MatchKind>) -> char {
        match kind {
            Some(MatchKind::File) => 'F',
            Some(MatchKind::Directory) => 'D',
            None => '.',
        }
    }

    /// Checks `from_lines(lines).check_file(path)` for every recorded path.
    fn check_results(lines: &[&str], results: &[(&str, Option<bool>)]) {
        let spec = GitIgnoreSpec::from_lines(lines).expect("recorded as a valid spec");
        for &(path, want) in results {
            assert_eq!(
                spec.check_file(path),
                want,
                "lines {lines:?}, path {path:?}"
            );
        }
    }

    /// Checks the recorded answer of probe 04 for these lines.
    fn check_p04(lines: &[&str]) {
        let (_, want) = P04
            .iter()
            .find(|(recorded, _)| *recorded == lines)
            .expect("the lines are a row of probe 04");
        let got = GitIgnoreSpec::from_lines(lines);
        match (want, got) {
            (Ok(patterns), Ok(spec)) => {
                let active: Vec<(bool, &str)> = patterns.iter().flatten().copied().collect();
                assert_eq!(spec.patterns.len(), active.len(), "lines {lines:?}");
                for (line, want) in lines.iter().zip(patterns.iter()) {
                    let got = pattern_to_regex(line).expect("a valid line");
                    let got = got
                        .as_ref()
                        .map(|(text, include)| (*include, text.as_str()));
                    assert_eq!(got, *want, "line {line:?}");
                }
            }
            (Err((class, message, value_error)), Err(e)) => {
                assert_eq!(e.class_name(), *class, "lines {lines:?}");
                assert_eq!(e.to_string(), *message, "lines {lines:?}");
                assert_eq!(e.is_value_error(), *value_error, "lines {lines:?}");
                let variant_ok = match &e {
                    SpecError::InvalidPattern(m) => *value_error && m == message,
                    SpecError::BadCharacterRange(m) => !*value_error && m == message,
                };
                assert!(variant_ok, "lines {lines:?}: {e:?}");
            }
            (want, got) => panic!("lines {lines:?}: recorded {want:?}, got {got:?}"),
        }
    }

    /// The rows of probe 05 of one case.
    fn p05_case(
        case: &str,
    ) -> Vec<&'static (
        &'static str,
        &'static [&'static str],
        usize,
        &'static [(&'static str, Option<bool>)],
    )> {
        let rows: Vec<_> = P05.iter().filter(|row| row.0 == case).collect();
        assert!(!rows.is_empty(), "case {case} is in probe 05");
        rows
    }

    /// Checks every row of one case of probe 05.
    fn check_p05(case: &str) {
        for (_, lines, n_patterns, results) in p05_case(case) {
            let spec = GitIgnoreSpec::from_lines(*lines).expect("recorded as a valid spec");
            assert_eq!(spec.patterns.len(), *n_patterns, "lines {lines:?}");
            check_results(lines, results);
        }
    }

    /// The recorded regex text of one line of probe 01.
    fn p01(line: &str) -> Option<(&'static str, bool)> {
        P01.iter()
            .find(|(recorded, _)| *recorded == line)
            .unwrap_or_else(|| panic!("{line:?} is a row of probe 01"))
            .1
    }

    /// The recorded row of one line of probe 06.
    fn p06(line: &str) -> &'static str {
        P06.iter()
            .find(|(recorded, _)| *recorded == line)
            .unwrap_or_else(|| panic!("{line:?} is a row of probe 06"))
            .1
    }

    /// Checks one row of probe 06: the line against every path of the table.
    fn check_p06_row(line: &str, row: &str) {
        let got: String = P06_PATHS
            .iter()
            .map(|path| letter(match_line(line, path).expect("a valid line")))
            .collect();
        assert_eq!(got, row, "line {line:?}");
    }

    #[test]
    fn test_pattern_to_regex_text() {
        let mut checked = 0;
        for &(line, want) in P01 {
            let got = pattern_to_regex(line).expect("recorded as a valid line");
            let got = got
                .as_ref()
                .map(|(text, include)| (text.as_str(), *include));
            assert_eq!(got, want, "line {line:?}");
            checked += usize::from(want.is_some());
        }
        assert!(checked >= 40);
    }

    #[test]
    fn test_lines_that_do_nothing() {
        for &(line, want) in P01.iter().filter(|(_, want)| want.is_none()) {
            assert_eq!(pattern_to_regex(line), Ok(None), "line {line:?}");
            assert_eq!(want, None);
            assert_eq!(match_line(line, "a"), Ok(None), "line {line:?}");
        }
        for line in ["# Python", "#", "   ", "\t", "/", "  # x", ""] {
            assert_eq!(pattern_to_regex(line), Ok(None), "line {line:?}");
        }
        assert!(p01(r"\#x").is_some());
        assert!(p01(r"\!x").is_some());
        let spec = GitIgnoreSpec::from_lines(["", "# Python", "   ", "/", ""]).expect("valid");
        assert!(spec.patterns.is_empty());
        assert_eq!(spec.check_file("a"), None);
        let none: [&str; 0] = [];
        assert!(GitIgnoreSpec::from_lines(none)
            .expect("valid")
            .patterns
            .is_empty());
        // "" is dropped by from_lines: two patterns of four lines.
        let rows = p05_case("splitlines");
        let (_, lines, n_patterns, _) = rows
            .iter()
            .find(|row| row.1.contains(&""))
            .expect("a row with empty lines");
        assert_eq!(*n_patterns, 2);
        assert_eq!(
            GitIgnoreSpec::from_lines(*lines)
                .expect("valid")
                .patterns
                .len(),
            2
        );
        check_p04(&["/"]);
        check_p04(&[r"#\"]);
    }

    #[test]
    fn test_check_file_basic() {
        for (lines, results) in P02 {
            check_results(lines, results);
        }
    }

    #[test]
    fn test_dir_mark_priority() {
        for (lines, results) in P03 {
            check_results(lines, results);
        }
    }

    #[test]
    fn test_match_matrix_rows() {
        assert_eq!(P06_PATHS.len(), 50);
        for &(line, row) in P06 {
            assert_eq!(row.chars().count(), P06_PATHS.len());
            check_p06_row(line, row);
        }
    }

    #[test]
    fn test_brackets_as_python_re() {
        for line in [
            "a[[]b",
            "a[b&&c]d",
            "[[:alpha:]]x",
            "a[--x]",
            "a[]-]",
            "[a-b-c]",
            r"a[\]]b",
            r"a[\d]",
            "a[!^b]",
            "a[]]b",
            "a[!]]b",
            "a[!]b",
            "x[]",
            "x[!]",
            "x[^]",
            "x[a-",
            "a[/]b",
            "a[-b]",
            "a[b-]",
        ] {
            let got = pattern_to_regex(line).expect("valid line");
            let got = got
                .as_ref()
                .map(|(text, include)| (text.as_str(), *include));
            assert_eq!(got, p01(line), "line {line:?}");
        }
        for line in [
            "a[bx]c",
            "a[!b]c",
            "a[^b]c",
            "a[a-z]c",
            "[a-b]",
            "[!a]",
            "a[]]b",
            "a[!]]b",
            "a[]-]b",
            "a[]",
            r"a[\]b",
            "a[*]b",
            "a[?]b",
            "a[b",
            "a[!^]b",
            "a[^!]b",
            "a[-^]b",
            "a[+--]b",
            "a[[]b",
            "[[]a]",
            "a[.]b",
            "[\u{e0}-\u{ff}]",
            "a[\n]b",
        ] {
            check_p06_row(line, p06(line));
        }
        // `[!x]` can match a "/"; a "/" inside a bracket splits the line first.
        check_p05("question_and_class_vs_slash");
        check_p05("unicode");
    }

    #[test]
    fn test_strip_and_trailing_newline() {
        for line in [" lead", "trail  ", r"trail\ ", r" \ ", "   ", "\t"] {
            let got = pattern_to_regex(line).expect("valid line");
            let got = got
                .as_ref()
                .map(|(text, include)| (text.as_str(), *include));
            assert_eq!(got, p01(line), "line {line:?}");
        }
        // Python's white space also holds U+001C..U+001F.
        for space in [
            '\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}', '\u{85}', '\u{a0}', '\u{3000}',
        ] {
            let line = format!("{space}a.py{space}");
            assert_eq!(
                pattern_to_regex(&line),
                pattern_to_regex("a.py"),
                "line {line:?}"
            );
        }
        let line = "\u{1f}!a\u{1f}";
        assert_eq!(pattern_to_regex(line), pattern_to_regex("!a"));
        check_p05("spaces");
        // Python's `$` also matches before one final "\n".
        check_p05("newline_in_name");
        check_p06_row("a\nb", p06("a\nb"));
        check_p06_row("a", p06("a"));
        check_p05("case");
        check_p05("hidden");
        check_p05("splitlines");
    }

    #[test]
    fn test_normalize_file() {
        assert_eq!(normalize_file("/a.py"), "a.py");
        assert_eq!(normalize_file("./a.py"), "a.py");
        assert_eq!(normalize_file("././a.py"), "./a.py");
        assert_eq!(normalize_file("//a.py"), "/a.py");
        assert_eq!(normalize_file("../a.py"), "../a.py");
        assert_eq!(normalize_file(".//a.py"), "/a.py");
        assert_eq!(normalize_file("./d/x"), "d/x");
        assert_eq!(normalize_file(""), "");
        check_p05("leading_slash_path");
        check_p05("dot_slash_path");
        check_p05("backslash_path");
        check_p05("empty_and_dot");
        check_p05("double_slash_in_path");
        // match_line does not normalise.
        assert_eq!(match_line("/a.py", "/a.py"), Ok(None));
        assert_eq!(match_line("/a.py", "a.py"), Ok(Some(MatchKind::File)));
    }

    #[test]
    fn test_invalid_pattern_error() {
        for lines in [
            &[r"foo\"][..],
            &[r"\"],
            &["!"],
            &[r"!\"],
            &[r"a/b\"],
            &[r"dir\/"],
            &[r"  \  "],
        ] {
            check_p04(lines);
            let line = lines[0];
            let e = pattern_to_regex(line).expect_err("an invalid line");
            assert!(matches!(e, SpecError::InvalidPattern(_)), "line {line:?}");
            assert_eq!(e.class_name(), "GitWildMatchPatternError");
            assert!(e.is_value_error());
            assert_eq!(match_line(line, "foo"), Err(e));
        }
        let e = GitIgnoreSpec::from_lines([r"foo\"]).expect_err("invalid");
        assert_eq!(e.to_string(), r"Invalid git pattern: 'foo\\'");
        assert_eq!(
            e,
            SpecError::InvalidPattern(r"Invalid git pattern: 'foo\\'".to_string())
        );
        let any: crate::py::exceptions::AnyError = e.clone().into();
        assert_eq!(crate::py::exceptions::downcast::<SpecError>(&any), Some(&e));
        // The line as given, written by Python's repr().
        let e = GitIgnoreSpec::from_lines(["it's\\"]).expect_err("invalid");
        assert_eq!(e.to_string(), r#"Invalid git pattern: "it's\\""#);
        for lines in [&["!!"][..], &["!#"], &[r"\ "], &[r"a\ "], &["!/"], &["//"]] {
            check_p04(lines);
        }
    }

    #[test]
    fn test_bad_character_range_error() {
        for lines in [
            &["[z-a]"][..],
            &["x[b-a]y"],
            &[r"a[a-\]z]"],
            &["[!z-a]"],
            &[r"[a-\]"],
        ] {
            check_p04(lines);
            let e = GitIgnoreSpec::from_lines(lines).expect_err("a bad range");
            assert!(matches!(e, SpecError::BadCharacterRange(_)));
            assert_eq!(e.class_name(), "error");
            assert!(!e.is_value_error());
            // pattern_to_regex itself does not fail: only re.compile does.
            assert!(matches!(pattern_to_regex(lines[0]), Ok(Some(_))));
        }
        check_p04(&["[a-a]"]);
        check_p04(&[r"[\-a]"]);
        assert_eq!(match_line("[a-a]", "a"), Ok(Some(MatchKind::File)));
        assert_eq!(match_line(r"[\-a]", "\\"), Ok(Some(MatchKind::File)));
        assert_eq!(match_line(r"[\-a]", "_"), Ok(Some(MatchKind::File)));
        assert_eq!(match_line(r"[\-a]", "b"), Ok(None));
        // The first bad range of the line is the one reported.
        let e = GitIgnoreSpec::from_lines(["[c-b][z-a]"]).expect_err("a bad range");
        assert_eq!(e.to_string(), "bad character range c-b at position 10");
    }

    #[test]
    fn test_first_fault_decides() {
        for lines in [
            &[r"[z-a]x\"][..],
            &[r"[z-a]/y\"],
            &["[z-a]", r"foo\"],
            &[r"foo\", "[z-a]"],
            &["good.py", r"foo\", "other.py"],
            &["good.py", "[z-a]"],
        ] {
            check_p04(lines);
        }
        assert!(matches!(
            pattern_to_regex(r"[z-a]x\"),
            Err(SpecError::InvalidPattern(_))
        ));
        assert!(matches!(
            GitIgnoreSpec::from_lines(["[z-a]", r"foo\"]),
            Err(SpecError::BadCharacterRange(_))
        ));
        assert!(matches!(
            GitIgnoreSpec::from_lines([r"foo\", "[z-a]"]),
            Err(SpecError::InvalidPattern(_))
        ));
    }

    #[test]
    fn test_long_line_compiles() {
        let name: String = "ab.c-[x]".repeat(25_000);
        assert_eq!(name.chars().count(), 200_000);
        let line: String = name.replace('[', r"\[").replace(']', r"\]");
        let spec = GitIgnoreSpec::from_lines([line.as_str()]).expect("a long line compiles");
        assert_eq!(spec.check_file(&name), Some(true));
        assert_eq!(spec.check_file(&format!("sub/{name}/x")), Some(true));
        assert_eq!(spec.check_file(&format!("{name}x")), None);
        assert_eq!(match_line(&line, &name), Ok(Some(MatchKind::File)));
    }

    /// Probe 01: (line, pathspec's regex text and include; None: the line does nothing).
    const P01: &[(&str, Option<(&str, bool)>)] = &[
        (
            "ignored.py",
            Some((r#"^(?:.+/)?ignored\.py(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "secret.py",
            Some((r#"^(?:.+/)?secret\.py(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "!visible.py",
            Some((r#"^(?:.+/)?visible\.py(?:(?P<ps_d>/).*)?$"#, false)),
        ),
        (
            "*.generated.py",
            Some((r#"^(?:.+/)?[^/]*\.generated\.py(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "!keep.generated.py",
            Some((r#"^(?:.+/)?keep\.generated\.py(?:(?P<ps_d>/).*)?$"#, false)),
        ),
        (
            "ignored_dir/",
            Some(("^(?:.+/)?ignored_dir(?P<ps_d>/).*$", true)),
        ),
        (
            "packages/app/ignored.py",
            Some((r#"^packages/app/ignored\.py(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        ("packages/app/", Some(("^packages/app(?P<ps_d>/).*$", true))),
        (
            ".venv",
            Some((r#"^(?:.+/)?\.venv(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        ("venv/", Some(("^(?:.+/)?venv(?P<ps_d>/).*$", true))),
        (
            "__pycache__/",
            Some(("^(?:.+/)?__pycache__(?P<ps_d>/).*$", true)),
        ),
        (
            "*.py[cod]",
            Some((r#"^(?:.+/)?[^/]*\.py[cod](?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "*$py.class",
            Some((r#"^(?:.+/)?[^/]*\$py\.class(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            ".env*",
            Some((r#"^(?:.+/)?\.env[^/]*(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "**/.env",
            Some((r#"^(?:.+/)?\.env(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "**/.env.*",
            Some((r#"^(?:.+/)?\.env\.[^/]*(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        ("*~", Some((r#"^(?:.+/)?[^/]*\~(?:(?P<ps_d>/).*)?$"#, true))),
        ("tests/*", Some(("^tests/[^/]+(?:(?P<ps_d>/).*)?$", true))),
        (
            "!tests/mermaid/",
            Some(("^tests/mermaid(?P<ps_d>/).*$", false)),
        ),
        ("!tests/mermaid/**", Some(("^tests/mermaid/.*$", false))),
        ("src/output/", Some(("^src/output(?P<ps_d>/).*$", true))),
        (
            "docs/.cache/",
            Some((r#"^docs/\.cache(?P<ps_d>/).*$"#, true)),
        ),
        (
            ".DS_Store",
            Some((r#"^(?:.+/)?\.DS_Store(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        ("# Python", None),
        ("#", None),
        ("   ", None),
        ("\u{9}", None),
        (" lead", Some(("^(?:.+/)?lead(?:(?P<ps_d>/).*)?$", true))),
        ("trail  ", Some(("^(?:.+/)?trail(?:(?P<ps_d>/).*)?$", true))),
        (
            r#"trail\ "#,
            Some((r#"^(?:.+/)?trail\ (?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (r#" \ "#, Some((r#"^(?:.+/)?\ (?:(?P<ps_d>/).*)?$"#, true))),
        (r#"\#x"#, Some((r#"^(?:.+/)?\#x(?:(?P<ps_d>/).*)?$"#, true))),
        (r#"\!x"#, Some(("^(?:.+/)?!x(?:(?P<ps_d>/).*)?$", true))),
        ("a b", Some((r#"^(?:.+/)?a\ b(?:(?P<ps_d>/).*)?$"#, true))),
        ("/", None),
        ("//", Some(("^(?P<ps_d>/).*$", true))),
        ("/a", Some(("^a(?:(?P<ps_d>/).*)?$", true))),
        ("/a/", Some(("^a(?P<ps_d>/).*$", true))),
        ("a/", Some(("^(?:.+/)?a(?P<ps_d>/).*$", true))),
        ("a/b", Some(("^a/b(?:(?P<ps_d>/).*)?$", true))),
        ("a/b/", Some(("^a/b(?P<ps_d>/).*$", true))),
        ("a//b", Some(("^a//b(?:(?P<ps_d>/).*)?$", true))),
        ("/a/b/", Some(("^a/b(?P<ps_d>/).*$", true))),
        ("!/", Some(("^(?:(?P<ps_d>/).*)?$", false))),
        ("!/a", Some(("^a(?:(?P<ps_d>/).*)?$", false))),
        ("*", Some(("^(?:.+/)?[^/]+(?:(?P<ps_d>/).*)?$", true))),
        ("/*", Some(("^[^/]+(?:(?P<ps_d>/).*)?$", true))),
        ("*/", Some(("^(?:.+/)?[^/]+(?P<ps_d>/).*$", true))),
        ("!*/", Some(("^(?:.+/)?[^/]+(?P<ps_d>/).*$", false))),
        ("**", Some(("^[^/]+(?:/.*)?$", true))),
        ("**/", Some(("^.+(?P<ps_d>/).*$", true))),
        ("/**", Some(("^[^/]+(?:/.*)?$", true))),
        ("/**/", Some(("^(?:.+/)?(?P<ps_d>/).*$", true))),
        ("**/a", Some(("^(?:.+/)?a(?:(?P<ps_d>/).*)?$", true))),
        ("a/**", Some(("^a/.*$", true))),
        ("a/**/", Some(("^a(?:/.+)?(?P<ps_d>/).*$", true))),
        ("a/**/b", Some(("^a(?:/.+)?/b(?:(?P<ps_d>/).*)?$", true))),
        ("**/a/**", Some(("^(?:.+/)?a/.*$", true))),
        ("**/**/a", Some(("^(?:.+/)?a(?:(?P<ps_d>/).*)?$", true))),
        ("a/**/**/b", Some(("^a(?:/.+)?/b(?:(?P<ps_d>/).*)?$", true))),
        (
            "***",
            Some(("^(?:.+/)?[^/]*[^/]*[^/]*(?:(?P<ps_d>/).*)?$", true)),
        ),
        (
            "a**b",
            Some(("^(?:.+/)?a[^/]*[^/]*b(?:(?P<ps_d>/).*)?$", true)),
        ),
        (
            "a/***/b",
            Some(("^a/[^/]*[^/]*[^/]*/b(?:(?P<ps_d>/).*)?$", true)),
        ),
        (
            "**a",
            Some(("^(?:.+/)?[^/]*[^/]*a(?:(?P<ps_d>/).*)?$", true)),
        ),
        (
            "a**",
            Some(("^(?:.+/)?a[^/]*[^/]*(?:(?P<ps_d>/).*)?$", true)),
        ),
        ("*/a", Some(("^[^/]+/a(?:(?P<ps_d>/).*)?$", true))),
        ("a/*", Some(("^a/[^/]+(?:(?P<ps_d>/).*)?$", true))),
        ("a/*/b", Some(("^a/[^/]+/b(?:(?P<ps_d>/).*)?$", true))),
        ("?", Some(("^(?:.+/)?[^/](?:(?P<ps_d>/).*)?$", true))),
        ("a?c", Some(("^(?:.+/)?a[^/]c(?:(?P<ps_d>/).*)?$", true))),
        (
            r#"a\*b"#,
            Some((r#"^(?:.+/)?a\*b(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            r#"a\?b"#,
            Some((r#"^(?:.+/)?a\?b(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            r#"a\[b"#,
            Some((r#"^(?:.+/)?a\[b(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            r#"a\\b"#,
            Some((r#"^(?:.+/)?a\\b(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "{a,b}",
            Some((r#"^(?:.+/)?\{a,b\}(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        ("a(b", Some((r#"^(?:.+/)?a\(b(?:(?P<ps_d>/).*)?$"#, true))),
        ("a.b", Some((r#"^(?:.+/)?a\.b(?:(?P<ps_d>/).*)?$"#, true))),
        ("a+b", Some((r#"^(?:.+/)?a\+b(?:(?P<ps_d>/).*)?$"#, true))),
        ("a|b", Some((r#"^(?:.+/)?a\|b(?:(?P<ps_d>/).*)?$"#, true))),
        ("a^b", Some((r#"^(?:.+/)?a\^b(?:(?P<ps_d>/).*)?$"#, true))),
        ("a$b", Some((r#"^(?:.+/)?a\$b(?:(?P<ps_d>/).*)?$"#, true))),
        (
            "a\u{9}b",
            Some(("^(?:.+/)?a\\\u{9}b(?:(?P<ps_d>/).*)?$", true)),
        ),
        (
            "\u{e9}*.py",
            Some(("^(?:.+/)?\u{e9}[^/]*\\.py(?:(?P<ps_d>/).*)?$", true)),
        ),
        (
            "\u{feff}*.py",
            Some(("^(?:.+/)?\u{feff}[^/]*\\.py(?:(?P<ps_d>/).*)?$", true)),
        ),
        ("[abc]", Some(("^(?:.+/)?[abc](?:(?P<ps_d>/).*)?$", true))),
        ("[a-z]", Some(("^(?:.+/)?[a-z](?:(?P<ps_d>/).*)?$", true))),
        ("[!a-z]", Some(("^(?:.+/)?[^a-z](?:(?P<ps_d>/).*)?$", true))),
        ("[^a-z]", Some(("^(?:.+/)?[^a-z](?:(?P<ps_d>/).*)?$", true))),
        ("a[]]b", Some(("^(?:.+/)?a[]]b(?:(?P<ps_d>/).*)?$", true))),
        ("a[!]]b", Some(("^(?:.+/)?a[^]]b(?:(?P<ps_d>/).*)?$", true))),
        ("a[]-]", Some(("^(?:.+/)?a[]-](?:(?P<ps_d>/).*)?$", true))),
        (
            "a[!]b",
            Some((r#"^(?:.+/)?a\[!\]b(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        ("x[]", Some((r#"^(?:.+/)?x\[\](?:(?P<ps_d>/).*)?$"#, true))),
        (
            "x[!]",
            Some((r#"^(?:.+/)?x\[!\](?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "x[^]",
            Some((r#"^(?:.+/)?x\[\^\](?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "x[a-",
            Some((r#"^(?:.+/)?x\[a\-(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        ("a[[]b", Some(("^(?:.+/)?a[[]b(?:(?P<ps_d>/).*)?$", true))),
        (
            "a[b&&c]d",
            Some(("^(?:.+/)?a[b&&c]d(?:(?P<ps_d>/).*)?$", true)),
        ),
        ("a[--x]", Some(("^(?:.+/)?a[--x](?:(?P<ps_d>/).*)?$", true))),
        (
            "[[:alpha:]]x",
            Some((r#"^(?:.+/)?[[:alpha:]\]x(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            r#"a[\]]b"#,
            Some((r#"^(?:.+/)?a[\\]\]b(?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            r#"a[\d]"#,
            Some((r#"^(?:.+/)?a[\\d](?:(?P<ps_d>/).*)?$"#, true)),
        ),
        (
            "[a-b-c]",
            Some(("^(?:.+/)?[a-b-c](?:(?P<ps_d>/).*)?$", true)),
        ),
        ("a[!^b]", Some(("^(?:.+/)?a[^^b](?:(?P<ps_d>/).*)?$", true))),
        ("a[b^]", Some(("^(?:.+/)?a[b^](?:(?P<ps_d>/).*)?$", true))),
        ("a[/]b", Some((r#"^a\[/\]b(?:(?P<ps_d>/).*)?$"#, true))),
        ("a[-b]", Some(("^(?:.+/)?a[-b](?:(?P<ps_d>/).*)?$", true))),
        ("a[b-]", Some(("^(?:.+/)?a[b-](?:(?P<ps_d>/).*)?$", true))),
    ];

    /// Probe 02: (lines, [(path, check_file)]).
    const P02: &[(&[&str], &[(&str, Option<bool>)])] = &[
        (
            &[
                "ignored.py",
                "ignored_dir/",
                "*.generated.py",
                "!keep.generated.py",
                "tracked.py",
            ],
            &[
                (".env", None),
                (".env.local", None),
                (".venv", None),
                (".venv/", None),
                (".venv/lib/a.py", None),
                ("Foo$py.class", None),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", None),
                ("a.pyd", None),
                ("a.pyo", None),
                ("a/b/.env", None),
                ("a/b/.env.prod", None),
                ("a/bar", None),
                ("a/bar/b", None),
                ("bar", None),
                ("bar/", None),
                ("build", None),
                ("build/", None),
                ("build/out.js", None),
                ("deep/secret.py", None),
                ("dir/", None),
                ("docs/.cache/", None),
                ("docs/.cache/x", None),
                ("docs/a.md", None),
                ("docs/sub/a.md", None),
                ("drop.generated.py", Some(true)),
                ("foo", None),
                ("foo/", None),
                ("foo/x", None),
                ("ignored.py", Some(true)),
                ("ignored.py/", Some(true)),
                ("ignored_dir", None),
                ("ignored_dir/", Some(true)),
                ("ignored_dir/child.py", Some(true)),
                ("keep.generated.py", Some(false)),
                ("kept.py", None),
                ("lib/src/output/a.py", None),
                ("logs/a/b/debug.log", None),
                ("logs/a/debug.log", None),
                ("logs/debug.log", None),
                ("notes.txt~", None),
                ("output", None),
                ("output/", None),
                ("packages/", None),
                ("packages/app/", None),
                ("packages/app/ignored.py", Some(true)),
                ("packages/app/kept.py", None),
                ("prod.env", None),
                ("secret.py", None),
                ("src/__pycache__/", None),
                ("src/__pycache__/a.cpython-312.pyc", None),
                ("src/output/", None),
                ("src/output/a.py", None),
                ("sub/build/", None),
                ("sub/ignored.py", Some(true)),
                ("sub/keep.generated.py", Some(false)),
                ("tests/", None),
                ("tests/mermaid/", None),
                ("tests/mermaid/a.py", None),
                ("tests/mermaid/node_modules/", None),
                ("tests/mermaid/node_modules/x/index.js", None),
                ("tests/mermaid/sub/a.py", None),
                ("tests/test_branding.py", None),
                ("tests/test_other.py", None),
                ("tracked.py", Some(true)),
                ("venv", None),
                ("venv/", None),
                ("venv/lib/a.py", None),
                ("visible.py", None),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", Some(true)),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", Some(true)),
            ],
        ),
        (
            &["secret.py", "!visible.py"],
            &[
                (".env", None),
                (".env.local", None),
                (".venv", None),
                (".venv/", None),
                (".venv/lib/a.py", None),
                ("Foo$py.class", None),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", None),
                ("a.pyd", None),
                ("a.pyo", None),
                ("a/b/.env", None),
                ("a/b/.env.prod", None),
                ("a/bar", None),
                ("a/bar/b", None),
                ("bar", None),
                ("bar/", None),
                ("build", None),
                ("build/", None),
                ("build/out.js", None),
                ("deep/secret.py", Some(true)),
                ("dir/", None),
                ("docs/.cache/", None),
                ("docs/.cache/x", None),
                ("docs/a.md", None),
                ("docs/sub/a.md", None),
                ("drop.generated.py", None),
                ("foo", None),
                ("foo/", None),
                ("foo/x", None),
                ("ignored.py", None),
                ("ignored.py/", None),
                ("ignored_dir", None),
                ("ignored_dir/", None),
                ("ignored_dir/child.py", None),
                ("keep.generated.py", None),
                ("kept.py", None),
                ("lib/src/output/a.py", None),
                ("logs/a/b/debug.log", None),
                ("logs/a/debug.log", None),
                ("logs/debug.log", None),
                ("notes.txt~", None),
                ("output", None),
                ("output/", None),
                ("packages/", None),
                ("packages/app/", None),
                ("packages/app/ignored.py", None),
                ("packages/app/kept.py", None),
                ("prod.env", None),
                ("secret.py", Some(true)),
                ("src/__pycache__/", None),
                ("src/__pycache__/a.cpython-312.pyc", None),
                ("src/output/", None),
                ("src/output/a.py", None),
                ("sub/build/", None),
                ("sub/ignored.py", None),
                ("sub/keep.generated.py", None),
                ("tests/", None),
                ("tests/mermaid/", None),
                ("tests/mermaid/a.py", None),
                ("tests/mermaid/node_modules/", None),
                ("tests/mermaid/node_modules/x/index.js", None),
                ("tests/mermaid/sub/a.py", None),
                ("tests/test_branding.py", None),
                ("tests/test_other.py", None),
                ("tracked.py", None),
                ("venv", None),
                ("venv/", None),
                ("venv/lib/a.py", None),
                ("visible.py", Some(false)),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", None),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", None),
            ],
        ),
        (
            &["packages/app/ignored.py"],
            &[
                (".env", None),
                (".env.local", None),
                (".venv", None),
                (".venv/", None),
                (".venv/lib/a.py", None),
                ("Foo$py.class", None),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", None),
                ("a.pyd", None),
                ("a.pyo", None),
                ("a/b/.env", None),
                ("a/b/.env.prod", None),
                ("a/bar", None),
                ("a/bar/b", None),
                ("bar", None),
                ("bar/", None),
                ("build", None),
                ("build/", None),
                ("build/out.js", None),
                ("deep/secret.py", None),
                ("dir/", None),
                ("docs/.cache/", None),
                ("docs/.cache/x", None),
                ("docs/a.md", None),
                ("docs/sub/a.md", None),
                ("drop.generated.py", None),
                ("foo", None),
                ("foo/", None),
                ("foo/x", None),
                ("ignored.py", None),
                ("ignored.py/", None),
                ("ignored_dir", None),
                ("ignored_dir/", None),
                ("ignored_dir/child.py", None),
                ("keep.generated.py", None),
                ("kept.py", None),
                ("lib/src/output/a.py", None),
                ("logs/a/b/debug.log", None),
                ("logs/a/debug.log", None),
                ("logs/debug.log", None),
                ("notes.txt~", None),
                ("output", None),
                ("output/", None),
                ("packages/", None),
                ("packages/app/", None),
                ("packages/app/ignored.py", Some(true)),
                ("packages/app/kept.py", None),
                ("prod.env", None),
                ("secret.py", None),
                ("src/__pycache__/", None),
                ("src/__pycache__/a.cpython-312.pyc", None),
                ("src/output/", None),
                ("src/output/a.py", None),
                ("sub/build/", None),
                ("sub/ignored.py", None),
                ("sub/keep.generated.py", None),
                ("tests/", None),
                ("tests/mermaid/", None),
                ("tests/mermaid/a.py", None),
                ("tests/mermaid/node_modules/", None),
                ("tests/mermaid/node_modules/x/index.js", None),
                ("tests/mermaid/sub/a.py", None),
                ("tests/test_branding.py", None),
                ("tests/test_other.py", None),
                ("tracked.py", None),
                ("venv", None),
                ("venv/", None),
                ("venv/lib/a.py", None),
                ("visible.py", None),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", None),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", None),
            ],
        ),
        (
            &["packages/app/"],
            &[
                (".env", None),
                (".env.local", None),
                (".venv", None),
                (".venv/", None),
                (".venv/lib/a.py", None),
                ("Foo$py.class", None),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", None),
                ("a.pyd", None),
                ("a.pyo", None),
                ("a/b/.env", None),
                ("a/b/.env.prod", None),
                ("a/bar", None),
                ("a/bar/b", None),
                ("bar", None),
                ("bar/", None),
                ("build", None),
                ("build/", None),
                ("build/out.js", None),
                ("deep/secret.py", None),
                ("dir/", None),
                ("docs/.cache/", None),
                ("docs/.cache/x", None),
                ("docs/a.md", None),
                ("docs/sub/a.md", None),
                ("drop.generated.py", None),
                ("foo", None),
                ("foo/", None),
                ("foo/x", None),
                ("ignored.py", None),
                ("ignored.py/", None),
                ("ignored_dir", None),
                ("ignored_dir/", None),
                ("ignored_dir/child.py", None),
                ("keep.generated.py", None),
                ("kept.py", None),
                ("lib/src/output/a.py", None),
                ("logs/a/b/debug.log", None),
                ("logs/a/debug.log", None),
                ("logs/debug.log", None),
                ("notes.txt~", None),
                ("output", None),
                ("output/", None),
                ("packages/", None),
                ("packages/app/", Some(true)),
                ("packages/app/ignored.py", Some(true)),
                ("packages/app/kept.py", Some(true)),
                ("prod.env", None),
                ("secret.py", None),
                ("src/__pycache__/", None),
                ("src/__pycache__/a.cpython-312.pyc", None),
                ("src/output/", None),
                ("src/output/a.py", None),
                ("sub/build/", None),
                ("sub/ignored.py", None),
                ("sub/keep.generated.py", None),
                ("tests/", None),
                ("tests/mermaid/", None),
                ("tests/mermaid/a.py", None),
                ("tests/mermaid/node_modules/", None),
                ("tests/mermaid/node_modules/x/index.js", None),
                ("tests/mermaid/sub/a.py", None),
                ("tests/test_branding.py", None),
                ("tests/test_other.py", None),
                ("tracked.py", None),
                ("venv", None),
                ("venv/", None),
                ("venv/lib/a.py", None),
                ("visible.py", None),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", None),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", None),
            ],
        ),
        (
            &[
                "# Python",
                ".venv",
                "venv/",
                "__pycache__/",
                "*.py[cod]",
                "*$py.class",
                "",
                "# Tests",
                "tests/*",
                "!tests/test_branding.py",
                "!tests/mermaid/",
                "!tests/mermaid/**",
                "tests/mermaid/node_modules/",
                "",
                "# Environment variables",
                ".env*",
                "*.env",
                "**/.env",
                "**/.env.*",
                "*~",
                "output/",
                "src/output/",
                "docs/.cache/",
            ],
            &[
                (".env", Some(true)),
                (".env.local", Some(true)),
                (".venv", Some(true)),
                (".venv/", Some(true)),
                (".venv/lib/a.py", Some(true)),
                ("Foo$py.class", Some(true)),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", Some(true)),
                ("a.pyd", Some(true)),
                ("a.pyo", Some(true)),
                ("a/b/.env", Some(true)),
                ("a/b/.env.prod", Some(true)),
                ("a/bar", None),
                ("a/bar/b", None),
                ("bar", None),
                ("bar/", None),
                ("build", None),
                ("build/", None),
                ("build/out.js", None),
                ("deep/secret.py", None),
                ("dir/", None),
                ("docs/.cache/", Some(true)),
                ("docs/.cache/x", Some(true)),
                ("docs/a.md", None),
                ("docs/sub/a.md", None),
                ("drop.generated.py", None),
                ("foo", None),
                ("foo/", None),
                ("foo/x", None),
                ("ignored.py", None),
                ("ignored.py/", None),
                ("ignored_dir", None),
                ("ignored_dir/", None),
                ("ignored_dir/child.py", None),
                ("keep.generated.py", None),
                ("kept.py", None),
                ("lib/src/output/a.py", Some(true)),
                ("logs/a/b/debug.log", None),
                ("logs/a/debug.log", None),
                ("logs/debug.log", None),
                ("notes.txt~", Some(true)),
                ("output", None),
                ("output/", Some(true)),
                ("packages/", None),
                ("packages/app/", None),
                ("packages/app/ignored.py", None),
                ("packages/app/kept.py", None),
                ("prod.env", Some(true)),
                ("secret.py", None),
                ("src/__pycache__/", Some(true)),
                ("src/__pycache__/a.cpython-312.pyc", Some(true)),
                ("src/output/", Some(true)),
                ("src/output/a.py", Some(true)),
                ("sub/build/", None),
                ("sub/ignored.py", None),
                ("sub/keep.generated.py", None),
                ("tests/", None),
                ("tests/mermaid/", Some(false)),
                ("tests/mermaid/a.py", Some(false)),
                ("tests/mermaid/node_modules/", Some(true)),
                ("tests/mermaid/node_modules/x/index.js", Some(true)),
                ("tests/mermaid/sub/a.py", Some(false)),
                ("tests/test_branding.py", Some(false)),
                ("tests/test_other.py", Some(true)),
                ("tracked.py", None),
                ("venv", None),
                ("venv/", Some(true)),
                ("venv/lib/a.py", Some(true)),
                ("visible.py", None),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", None),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", None),
            ],
        ),
        (
            &["*", "!*/", "!*.py"],
            &[
                (".env", Some(true)),
                (".env.local", Some(true)),
                (".venv", Some(true)),
                (".venv/", Some(false)),
                (".venv/lib/a.py", Some(false)),
                ("Foo$py.class", Some(true)),
                ("IGNORED.PY", Some(true)),
                ("a.py", Some(false)),
                ("a.pyc", Some(true)),
                ("a.pyd", Some(true)),
                ("a.pyo", Some(true)),
                ("a/b/.env", Some(true)),
                ("a/b/.env.prod", Some(true)),
                ("a/bar", Some(true)),
                ("a/bar/b", Some(true)),
                ("bar", Some(true)),
                ("bar/", Some(false)),
                ("build", Some(true)),
                ("build/", Some(false)),
                ("build/out.js", Some(true)),
                ("deep/secret.py", Some(false)),
                ("dir/", Some(false)),
                ("docs/.cache/", Some(false)),
                ("docs/.cache/x", Some(true)),
                ("docs/a.md", Some(true)),
                ("docs/sub/a.md", Some(true)),
                ("drop.generated.py", Some(false)),
                ("foo", Some(true)),
                ("foo/", Some(false)),
                ("foo/x", Some(true)),
                ("ignored.py", Some(false)),
                ("ignored.py/", Some(false)),
                ("ignored_dir", Some(true)),
                ("ignored_dir/", Some(false)),
                ("ignored_dir/child.py", Some(false)),
                ("keep.generated.py", Some(false)),
                ("kept.py", Some(false)),
                ("lib/src/output/a.py", Some(false)),
                ("logs/a/b/debug.log", Some(true)),
                ("logs/a/debug.log", Some(true)),
                ("logs/debug.log", Some(true)),
                ("notes.txt~", Some(true)),
                ("output", Some(true)),
                ("output/", Some(false)),
                ("packages/", Some(false)),
                ("packages/app/", Some(false)),
                ("packages/app/ignored.py", Some(false)),
                ("packages/app/kept.py", Some(false)),
                ("prod.env", Some(true)),
                ("secret.py", Some(false)),
                ("src/__pycache__/", Some(false)),
                ("src/__pycache__/a.cpython-312.pyc", Some(true)),
                ("src/output/", Some(false)),
                ("src/output/a.py", Some(false)),
                ("sub/build/", Some(false)),
                ("sub/ignored.py", Some(false)),
                ("sub/keep.generated.py", Some(false)),
                ("tests/", Some(false)),
                ("tests/mermaid/", Some(false)),
                ("tests/mermaid/a.py", Some(false)),
                ("tests/mermaid/node_modules/", Some(false)),
                ("tests/mermaid/node_modules/x/index.js", Some(true)),
                ("tests/mermaid/sub/a.py", Some(false)),
                ("tests/test_branding.py", Some(false)),
                ("tests/test_other.py", Some(false)),
                ("tracked.py", Some(false)),
                ("venv", Some(true)),
                ("venv/", Some(false)),
                ("venv/lib/a.py", Some(false)),
                ("visible.py", Some(false)),
                ("x/foo/y", Some(true)),
                ("x/ignored_dir/child.py", Some(false)),
                ("x/packages/app/", Some(false)),
                ("x/packages/app/ignored.py", Some(false)),
            ],
        ),
        (
            &[
                "/build",
                "/docs/*.md",
                "logs/**/debug.log",
                "foo/**",
                "**/bar",
            ],
            &[
                (".env", None),
                (".env.local", None),
                (".venv", None),
                (".venv/", None),
                (".venv/lib/a.py", None),
                ("Foo$py.class", None),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", None),
                ("a.pyd", None),
                ("a.pyo", None),
                ("a/b/.env", None),
                ("a/b/.env.prod", None),
                ("a/bar", Some(true)),
                ("a/bar/b", Some(true)),
                ("bar", Some(true)),
                ("bar/", Some(true)),
                ("build", Some(true)),
                ("build/", Some(true)),
                ("build/out.js", Some(true)),
                ("deep/secret.py", None),
                ("dir/", None),
                ("docs/.cache/", None),
                ("docs/.cache/x", None),
                ("docs/a.md", Some(true)),
                ("docs/sub/a.md", None),
                ("drop.generated.py", None),
                ("foo", None),
                ("foo/", Some(true)),
                ("foo/x", Some(true)),
                ("ignored.py", None),
                ("ignored.py/", None),
                ("ignored_dir", None),
                ("ignored_dir/", None),
                ("ignored_dir/child.py", None),
                ("keep.generated.py", None),
                ("kept.py", None),
                ("lib/src/output/a.py", None),
                ("logs/a/b/debug.log", Some(true)),
                ("logs/a/debug.log", Some(true)),
                ("logs/debug.log", Some(true)),
                ("notes.txt~", None),
                ("output", None),
                ("output/", None),
                ("packages/", None),
                ("packages/app/", None),
                ("packages/app/ignored.py", None),
                ("packages/app/kept.py", None),
                ("prod.env", None),
                ("secret.py", None),
                ("src/__pycache__/", None),
                ("src/__pycache__/a.cpython-312.pyc", None),
                ("src/output/", None),
                ("src/output/a.py", None),
                ("sub/build/", None),
                ("sub/ignored.py", None),
                ("sub/keep.generated.py", None),
                ("tests/", None),
                ("tests/mermaid/", None),
                ("tests/mermaid/a.py", None),
                ("tests/mermaid/node_modules/", None),
                ("tests/mermaid/node_modules/x/index.js", None),
                ("tests/mermaid/sub/a.py", None),
                ("tests/test_branding.py", None),
                ("tests/test_other.py", None),
                ("tracked.py", None),
                ("venv", None),
                ("venv/", None),
                ("venv/lib/a.py", None),
                ("visible.py", None),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", None),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", None),
            ],
        ),
        (
            &[],
            &[
                (".env", None),
                (".env.local", None),
                (".venv", None),
                (".venv/", None),
                (".venv/lib/a.py", None),
                ("Foo$py.class", None),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", None),
                ("a.pyd", None),
                ("a.pyo", None),
                ("a/b/.env", None),
                ("a/b/.env.prod", None),
                ("a/bar", None),
                ("a/bar/b", None),
                ("bar", None),
                ("bar/", None),
                ("build", None),
                ("build/", None),
                ("build/out.js", None),
                ("deep/secret.py", None),
                ("dir/", None),
                ("docs/.cache/", None),
                ("docs/.cache/x", None),
                ("docs/a.md", None),
                ("docs/sub/a.md", None),
                ("drop.generated.py", None),
                ("foo", None),
                ("foo/", None),
                ("foo/x", None),
                ("ignored.py", None),
                ("ignored.py/", None),
                ("ignored_dir", None),
                ("ignored_dir/", None),
                ("ignored_dir/child.py", None),
                ("keep.generated.py", None),
                ("kept.py", None),
                ("lib/src/output/a.py", None),
                ("logs/a/b/debug.log", None),
                ("logs/a/debug.log", None),
                ("logs/debug.log", None),
                ("notes.txt~", None),
                ("output", None),
                ("output/", None),
                ("packages/", None),
                ("packages/app/", None),
                ("packages/app/ignored.py", None),
                ("packages/app/kept.py", None),
                ("prod.env", None),
                ("secret.py", None),
                ("src/__pycache__/", None),
                ("src/__pycache__/a.cpython-312.pyc", None),
                ("src/output/", None),
                ("src/output/a.py", None),
                ("sub/build/", None),
                ("sub/ignored.py", None),
                ("sub/keep.generated.py", None),
                ("tests/", None),
                ("tests/mermaid/", None),
                ("tests/mermaid/a.py", None),
                ("tests/mermaid/node_modules/", None),
                ("tests/mermaid/node_modules/x/index.js", None),
                ("tests/mermaid/sub/a.py", None),
                ("tests/test_branding.py", None),
                ("tests/test_other.py", None),
                ("tracked.py", None),
                ("venv", None),
                ("venv/", None),
                ("venv/lib/a.py", None),
                ("visible.py", None),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", None),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", None),
            ],
        ),
        (
            &["# only a comment", "", "   "],
            &[
                (".env", None),
                (".env.local", None),
                (".venv", None),
                (".venv/", None),
                (".venv/lib/a.py", None),
                ("Foo$py.class", None),
                ("IGNORED.PY", None),
                ("a.py", None),
                ("a.pyc", None),
                ("a.pyd", None),
                ("a.pyo", None),
                ("a/b/.env", None),
                ("a/b/.env.prod", None),
                ("a/bar", None),
                ("a/bar/b", None),
                ("bar", None),
                ("bar/", None),
                ("build", None),
                ("build/", None),
                ("build/out.js", None),
                ("deep/secret.py", None),
                ("dir/", None),
                ("docs/.cache/", None),
                ("docs/.cache/x", None),
                ("docs/a.md", None),
                ("docs/sub/a.md", None),
                ("drop.generated.py", None),
                ("foo", None),
                ("foo/", None),
                ("foo/x", None),
                ("ignored.py", None),
                ("ignored.py/", None),
                ("ignored_dir", None),
                ("ignored_dir/", None),
                ("ignored_dir/child.py", None),
                ("keep.generated.py", None),
                ("kept.py", None),
                ("lib/src/output/a.py", None),
                ("logs/a/b/debug.log", None),
                ("logs/a/debug.log", None),
                ("logs/debug.log", None),
                ("notes.txt~", None),
                ("output", None),
                ("output/", None),
                ("packages/", None),
                ("packages/app/", None),
                ("packages/app/ignored.py", None),
                ("packages/app/kept.py", None),
                ("prod.env", None),
                ("secret.py", None),
                ("src/__pycache__/", None),
                ("src/__pycache__/a.cpython-312.pyc", None),
                ("src/output/", None),
                ("src/output/a.py", None),
                ("sub/build/", None),
                ("sub/ignored.py", None),
                ("sub/keep.generated.py", None),
                ("tests/", None),
                ("tests/mermaid/", None),
                ("tests/mermaid/a.py", None),
                ("tests/mermaid/node_modules/", None),
                ("tests/mermaid/node_modules/x/index.js", None),
                ("tests/mermaid/sub/a.py", None),
                ("tests/test_branding.py", None),
                ("tests/test_other.py", None),
                ("tracked.py", None),
                ("venv", None),
                ("venv/", None),
                ("venv/lib/a.py", None),
                ("visible.py", None),
                ("x/foo/y", None),
                ("x/ignored_dir/child.py", None),
                ("x/packages/app/", None),
                ("x/packages/app/ignored.py", None),
            ],
        ),
    ];

    /// Probe 03: (lines, [(path, check_file)]).
    const P03: &[(&[&str], &[(&str, Option<bool>)])] = &[
        (
            &["*.py", "!src/"],
            &[
                ("a.py", Some(true)),
                ("src/", Some(false)),
                ("src/a.py", Some(true)),
                ("src/a.txt", Some(false)),
                ("src/sub/a.py", Some(true)),
            ],
        ),
        (
            &["!src/", "*.py"],
            &[
                ("a.py", Some(true)),
                ("src/", Some(false)),
                ("src/a.py", Some(true)),
            ],
        ),
        (
            &["src/", "!*.py"],
            &[
                ("a.py", Some(false)),
                ("src/", Some(true)),
                ("src/a.py", Some(false)),
                ("src/a.txt", Some(true)),
            ],
        ),
        (
            &["!*.py", "src/"],
            &[
                ("src/", Some(true)),
                ("src/a.py", Some(true)),
                ("src/a.txt", Some(true)),
            ],
        ),
        (
            &["src", "!src/a.py"],
            &[
                ("src", Some(true)),
                ("src/", Some(true)),
                ("src/a.py", Some(false)),
                ("src/b.py", Some(true)),
            ],
        ),
        (
            &["src/", "!src/a.py"],
            &[
                ("src/", Some(true)),
                ("src/a.py", Some(false)),
                ("src/b.py", Some(true)),
            ],
        ),
        (
            &["src/*", "!src/a.py"],
            &[
                ("src/", None),
                ("src/a.py", Some(false)),
                ("src/b.py", Some(true)),
                ("src/sub/", Some(true)),
                ("src/sub/a.py", Some(true)),
            ],
        ),
        (
            &["!src/a.py", "src/"],
            &[("src/a.py", Some(true)), ("src/b.py", Some(true))],
        ),
        (
            &["a.py", "!a.py"],
            &[("a.py", Some(false)), ("x/a.py", Some(false))],
        ),
        (
            &["!a.py", "a.py"],
            &[("a.py", Some(true)), ("x/a.py", Some(true))],
        ),
        (&["!a.py"], &[("a.py", Some(false)), ("b.py", None)]),
        (
            &["build", "!build/"],
            &[
                ("build", Some(true)),
                ("build/", Some(false)),
                ("build/x", Some(false)),
            ],
        ),
        (
            &["build/", "!build"],
            &[
                ("build", Some(false)),
                ("build/", Some(false)),
                ("build/x", Some(false)),
            ],
        ),
        (
            &["build", "!build"],
            &[
                ("build", Some(false)),
                ("build/", Some(false)),
                ("build/x", Some(false)),
            ],
        ),
        (
            &["*", "!*/", "!*.py"],
            &[
                ("a.py", Some(false)),
                ("a.txt", Some(true)),
                ("d/", Some(false)),
                ("d/a.py", Some(false)),
                ("d/a.txt", Some(true)),
                ("d/e/", Some(false)),
                ("d/e/a.py", Some(false)),
            ],
        ),
        (
            &["*", "!keep/"],
            &[
                ("keep", Some(true)),
                ("keep/", Some(false)),
                ("keep/a.py", Some(true)),
                ("other/", Some(true)),
                ("other/a.py", Some(true)),
            ],
        ),
        (
            &["logs/", "!logs/keep.log", "logs/*.tmp"],
            &[
                ("logs/", Some(true)),
                ("logs/a.log", Some(true)),
                ("logs/a.tmp", Some(true)),
                ("logs/keep.log", Some(false)),
            ],
        ),
        (
            &["**/", "!a/"],
            &[
                ("a/", Some(false)),
                ("a/b", Some(false)),
                ("b", None),
                ("b/", Some(true)),
            ],
        ),
        (
            &["a/**", "!a/b"],
            &[
                ("a", None),
                ("a/", Some(true)),
                ("a/b", Some(false)),
                ("a/b/", Some(true)),
                ("a/b/c", Some(true)),
                ("a/c", Some(true)),
            ],
        ),
        (
            &["a/**/", "!a/b/c"],
            &[
                ("a/", Some(true)),
                ("a/b/", Some(true)),
                ("a/b/c", Some(false)),
                ("a/b/c/", Some(false)),
                ("a/x", Some(true)),
            ],
        ),
        (
            &["x", "x/", "!x"],
            &[
                ("x", Some(false)),
                ("x/", Some(false)),
                ("x/y", Some(false)),
            ],
        ),
        (
            &["!x/y", "x", "!x/y"],
            &[
                ("x", Some(true)),
                ("x/", Some(true)),
                ("x/y", Some(false)),
                ("x/z", Some(true)),
            ],
        ),
        (
            &["#x", "", "x", "!#x"],
            &[("#x", Some(false)), ("x", Some(true))],
        ),
    ];

    /// Probe 04: (lines, Ok(the regex text of each line, None for a line that does nothing)
    /// or Err((class name, message, is_value_error))).
    #[allow(clippy::type_complexity)]
    const P04: &[(&[&str], Result<&[Option<(bool, &str)>], (&str, &str, bool)>)] = &[
        (
            &[r#"foo\"#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: 'foo\\'"#,
                true,
            )),
        ),
        (
            &[r#"\"#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: '\\'"#,
                true,
            )),
        ),
        (
            &["!"],
            Err(("GitWildMatchPatternError", "Invalid git pattern: '!'", true)),
        ),
        (
            &[r#"!\"#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: '!\\'"#,
                true,
            )),
        ),
        (
            &[r#"a/b\"#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: 'a/b\\'"#,
                true,
            )),
        ),
        (
            &[r#"dir\/"#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: 'dir\\/'"#,
                true,
            )),
        ),
        (
            &["[z-a]"],
            Err(("error", "bad character range z-a at position 10", false)),
        ),
        (
            &["x[b-a]y"],
            Err(("error", "bad character range b-a at position 11", false)),
        ),
        (
            &[r#"a[a-\]z]"#],
            Err(("error", r#"bad character range a-\\ at position 11"#, false)),
        ),
        (
            &["[!z-a]"],
            Err(("error", "bad character range z-a at position 11", false)),
        ),
        (
            &["[a-a]"],
            Ok(&[Some((true, "^(?:.+/)?[a-a](?:(?P<ps_d>/).*)?$"))]),
        ),
        (
            &[r#"[\-a]"#],
            Ok(&[Some((true, r#"^(?:.+/)?[\\-a](?:(?P<ps_d>/).*)?$"#))]),
        ),
        (
            &[r#"[a-\]"#],
            Err(("error", r#"bad character range a-\\ at position 10"#, false)),
        ),
        (
            &["good.py", r#"foo\"#, "other.py"],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: 'foo\\'"#,
                true,
            )),
        ),
        (
            &["good.py", "[z-a]"],
            Err(("error", "bad character range z-a at position 10", false)),
        ),
        (
            &[r#"[z-a]x\"#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: '[z-a]x\\'"#,
                true,
            )),
        ),
        (
            &[r#"[z-a]/y\"#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: '[z-a]/y\\'"#,
                true,
            )),
        ),
        (
            &["[z-a]", r#"foo\"#],
            Err(("error", "bad character range z-a at position 10", false)),
        ),
        (
            &[r#"foo\"#, "[z-a]"],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: 'foo\\'"#,
                true,
            )),
        ),
        (
            &["!!"],
            Ok(&[Some((false, "^(?:.+/)?!(?:(?P<ps_d>/).*)?$"))]),
        ),
        (
            &["!#"],
            Ok(&[Some((false, r#"^(?:.+/)?\#(?:(?P<ps_d>/).*)?$"#))]),
        ),
        (&[r#"#\"#], Ok(&[None])),
        (
            &[r#"  \  "#],
            Err((
                "GitWildMatchPatternError",
                r#"Invalid git pattern: '  \\  '"#,
                true,
            )),
        ),
        (
            &[r#"\ "#],
            Ok(&[Some((true, r#"^(?:.+/)?\ (?:(?P<ps_d>/).*)?$"#))]),
        ),
        (
            &[r#"a\ "#],
            Ok(&[Some((true, r#"^(?:.+/)?a\ (?:(?P<ps_d>/).*)?$"#))]),
        ),
        (&["/"], Ok(&[None])),
        (&["!/"], Ok(&[Some((false, "^(?:(?P<ps_d>/).*)?$"))])),
        (&["//"], Ok(&[Some((true, "^(?P<ps_d>/).*$"))])),
    ];

    /// Probe 05: (case, lines, number of active patterns, [(path, check_file)]).
    #[allow(clippy::type_complexity)]
    const P05: &[(&str, &[&str], usize, &[(&str, Option<bool>)])] = &[
        (
            "splitlines",
            &["a.py", "b.py"],
            2,
            &[
                ("a.py", Some(true)),
                ("b.py", Some(true)),
                ("c.py", None),
                ("\u{feff}a.py", None),
            ],
        ),
        (
            "splitlines",
            &["a.py", "", "", "b.py"],
            2,
            &[
                ("a.py", Some(true)),
                ("b.py", Some(true)),
                ("c.py", None),
                ("\u{feff}a.py", None),
            ],
        ),
        (
            "splitlines",
            &["a.py", "b.py", "c.py"],
            3,
            &[
                ("a.py", Some(true)),
                ("b.py", Some(true)),
                ("c.py", Some(true)),
                ("\u{feff}a.py", None),
            ],
        ),
        (
            "splitlines",
            &["a.py", "b.py", "c.py"],
            3,
            &[
                ("a.py", Some(true)),
                ("b.py", Some(true)),
                ("c.py", Some(true)),
                ("\u{feff}a.py", None),
            ],
        ),
        (
            "splitlines",
            &["\u{feff}a.py", "b.py"],
            2,
            &[
                ("a.py", None),
                ("b.py", Some(true)),
                ("c.py", None),
                ("\u{feff}a.py", Some(true)),
            ],
        ),
        (
            "splitlines",
            &["a.py ", "  b.py", "\u{9}c.py\u{9}"],
            3,
            &[
                ("a.py", Some(true)),
                ("b.py", Some(true)),
                ("c.py", Some(true)),
                ("\u{feff}a.py", None),
            ],
        ),
        (
            "splitlines",
            &["a.py", "b.py"],
            2,
            &[
                ("a.py", Some(true)),
                ("b.py", Some(true)),
                ("c.py", None),
                ("\u{feff}a.py", None),
            ],
        ),
        (
            "leading_slash_path",
            &["/a.py", "d/"],
            2,
            &[
                ("//a.py", None),
                ("/a.py", Some(true)),
                ("/d/", Some(true)),
                ("/d/x", Some(true)),
                ("/x/a.py", None),
                ("a.py", Some(true)),
            ],
        ),
        (
            "dot_slash_path",
            &["/a.py", "d/"],
            2,
            &[
                ("../a.py", None),
                ("././a.py", None),
                (".//a.py", None),
                ("./a.py", Some(true)),
                ("./d/", Some(true)),
                ("./d/x", Some(true)),
            ],
        ),
        (
            "backslash_path",
            &["d/", r#"a\\b"#],
            2,
            &[
                (r#"a\b"#, Some(true)),
                (r#"d\"#, None),
                (r#"d\x"#, None),
                (r#"x/a\b"#, Some(true)),
            ],
        ),
        (
            "empty_and_dot",
            &["*"],
            1,
            &[
                ("", None),
                (".", Some(true)),
                ("..", Some(true)),
                ("./", None),
                ("/", None),
                ("a", Some(true)),
            ],
        ),
        (
            "case",
            &["Makefile", "*.PY"],
            2,
            &[
                ("Makefile", Some(true)),
                ("a.PY", Some(true)),
                ("a.py", None),
                ("makefile", None),
            ],
        ),
        (
            "newline_in_name",
            &["a.py", "d/", "*.txt"],
            3,
            &[
                ("a\u{a}.py", None),
                ("a.py\u{a}", Some(true)),
                ("a.py\u{a}\u{a}", None),
                ("b.txt\u{a}", Some(true)),
                ("d/\u{a}x", None),
                ("d/x\u{a}", Some(true)),
            ],
        ),
        (
            "spaces",
            &[" a.py", "b.py ", r#"c\ "#, "d e"],
            4,
            &[
                (" a.py", None),
                ("a.py", Some(true)),
                ("b.py", Some(true)),
                ("b.py ", None),
                ("c", None),
                ("c ", Some(true)),
                ("d e", Some(true)),
            ],
        ),
        (
            "unicode",
            &["caf\u{e9}/", "*.\u{65e5}\u{672c}", "[\u{e0}-\u{e9}]x"],
            3,
            &[
                ("a.\u{65e5}\u{672c}", Some(true)),
                ("cafe\u{301}/a", None),
                ("caf\u{e9}/a", Some(true)),
                ("ex", None),
                ("\u{e8}x", Some(true)),
                ("\u{1f600}x", None),
            ],
        ),
        (
            "question_and_class_vs_slash",
            &["a?b", "c[/]d", "e[!x]f", "g*h"],
            4,
            &[
                ("a/b", None),
                ("axb", Some(true)),
                ("c/d", None),
                ("e/f", Some(true)),
                ("g/h", None),
                ("gxh", Some(true)),
            ],
        ),
        (
            "double_slash_in_path",
            &["a/b", "c"],
            2,
            &[
                ("a//b", None),
                ("a/b", Some(true)),
                ("c//", Some(true)),
                ("x//c", Some(true)),
            ],
        ),
        (
            "hidden",
            &["*", "!.keep"],
            2,
            &[
                (".git/", Some(true)),
                (".keep", Some(false)),
                ("a", Some(true)),
                ("x/.keep", Some(false)),
            ],
        ),
    ];

    /// Probe 06: the paths of the table (matched as given, not normalised).
    const P06_PATHS: &[&str] = &[
        "a",
        "a/",
        "b",
        "b/",
        "a/b",
        "a/b/",
        "b/a",
        "b/a/",
        "a/b/c",
        "a/b/c/",
        "a/x/b",
        "a/x/y/b",
        "a/x/y/b/",
        "x/a/b",
        "x/a/b/c",
        "c",
        "ab",
        "a.py",
        "a.pyc",
        "x/a.py",
        "x/y/a.py",
        ".env",
        ".env.local",
        "x/.env",
        "a b",
        "a*b",
        "a?b",
        "a[b",
        r#"a\b"#,
        "a]b",
        "a-b",
        "a^b",
        "a!b",
        "#a",
        "!a",
        "A",
        "abc",
        "axc",
        "a/c",
        "[a]",
        "a//b",
        "//",
        "/x",
        "d",
        "d/e/f/",
        "\u{e9}",
        "a\u{a}b",
        "a\u{a}",
        "a.b",
        "aXb",
    ];

    /// Probe 06: (line, one letter per path: F file match, D folder match, . no match).
    const P06: &[(&str, &str)] = &[
        ("a", "FD..DDFDDDDDDDD.......................D.D......F.."),
        ("/a", "FD..DD..DDDDD.........................D.D......F.."),
        ("a/", ".D..DD.DDDDDDDD.......................D.D........."),
        ("/a/", ".D..DD..DDDDD.........................D.D........."),
        ("a/b", "....FD..DD........................................"),
        ("/a/b", "....FD..DD........................................"),
        ("a/b/", ".....D..DD........................................"),
        ("b", "..FDFDDDDDFFDFD.........................F........."),
        ("b/", "...D.DDDDD..D.D..................................."),
        ("*", "FDFDFDFDFDFFDFFFFFFFFFFFFFFFFFFFFFFFFFFFF..FDFFFFF"),
        ("/*", "FDFDDDDDDDDDDDDFFFFDDFFDFFFFFFFFFFFFFFDFD..FDFFFFF"),
        ("*/", ".D.DDDDDDDDDDDD....DD..D..............D.D...D....."),
        ("**", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF..FFFFFFF"),
        ("**/", ".D.DDDDDDDDDDDD....DD..D..............D.DD..D....."),
        ("/**", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF..FFFFFFF"),
        ("/**/", "........................................DDD......."),
        ("a/*", "....FD..DDDDD.........................F..........."),
        ("a/**", ".F..FF..FFFFF.........................F.F........."),
        (
            "a/**/",
            ".D..DD..DDDDD.........................D.D.........",
        ),
        ("a/*/", ".....D..DDDDD....................................."),
        ("*/b", "....FD..DD........................................"),
        ("**/b", "..FDFDDDDDFFDFD.........................F........."),
        (
            "**/b/",
            "...D.DDDDD..D.D...................................",
        ),
        (
            "a/**/b",
            "....FD..DDFFD.....................................",
        ),
        (
            "a/**/b/",
            ".....D..DD..D.....................................",
        ),
        (
            "a/*/b",
            "..........F.......................................",
        ),
        (
            "a/**/**/b",
            "....FD..DDFFD.....................................",
        ),
        (
            "**/a/**",
            ".F..FF.FFFFFFFF.......................F.F.........",
        ),
        (
            "**/a/**/c",
            "........FD....F.......................F...........",
        ),
        ("***", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFDFFFFFFF"),
        ("a**", "FD..DDFDDDDDDDD.FFFFF...FFFFFFFFF...FFD.D.....FFFF"),
        ("**b", "..FDFDDDDDFFDFD.F.......FFFFFFFFF.......F.....F.FF"),
        ("a*", "FD..DDFDDDDDDDD.FFFFF...FFFFFFFFF...FFD.D.....FFFF"),
        ("*a", "FD..DDFDDDDDDDD..................FF...D.D......F.."),
        ("*.py", ".................F.FF............................."),
        (
            "*.py*",
            ".................FFFF.............................",
        ),
        (
            "a.py[cod]",
            "..................F...............................",
        ),
        (
            ".env*",
            ".....................FFF..........................",
        ),
        (
            "**/.env",
            ".....................F.F..........................",
        ),
        (
            "**/.env.*",
            "......................F...........................",
        ),
        ("a?c", "....................................FF............"),
        ("?", "FDFDFDFDFDFFDFFF...DD..D...........F..F.F..FDF.F.."),
        ("??", "................F................FF............F.."),
        (
            "a[bx]c",
            "....................................FF............",
        ),
        (
            "a[!b]c",
            ".....................................FF...........",
        ),
        (
            "a[^b]c",
            ".....................................FF...........",
        ),
        (
            "a[a-z]c",
            "....................................FF............",
        ),
        (
            "[a-b]",
            "FDFDFDFDDDFFDFD.......................D.F......F..",
        ),
        ("[!a]", "..FDFDDDFDFFDFFF...DD..D...........F..F.FD.FDF...."),
        (
            "a[]]b",
            ".............................F....................",
        ),
        (
            "a[!]]b",
            "....FD..DD...FD.........FFFFF.FFF.............F.FF",
        ),
        (
            "a[]-]b",
            ".............................FF...................",
        ),
        ("a[]", ".................................................."),
        (
            r#"a\[b"#,
            "...........................F......................",
        ),
        (
            r#"a\*b"#,
            ".........................F........................",
        ),
        (
            r#"a\?b"#,
            "..........................F.......................",
        ),
        (
            r#"a\\b"#,
            "............................F.....................",
        ),
        (
            r#"a[\]b"#,
            "............................F.....................",
        ),
        (
            "a[*]b",
            ".........................F........................",
        ),
        (
            "a[?]b",
            "..........................F.......................",
        ),
        ("a[b", "...........................F......................"),
        ("a b", "........................F........................."),
        (
            r#"a\ b"#,
            "........................F.........................",
        ),
        (
            r#"\#a"#,
            ".................................F................",
        ),
        (
            r#"\!a"#,
            "..................................F...............",
        ),
        ("#a", ".................................................."),
        (
            "a[!^]b",
            "....FD..DD...FD.........FFFFFFF.F.............F.FF",
        ),
        (
            "a[^!]b",
            "....FD..DD...FD.........FFFFFFFF..............F.FF",
        ),
        (
            "a[-^]b",
            "..............................FF..................",
        ),
        (
            "a[+--]b",
            "..............................F...................",
        ),
        (
            "a[[]b",
            "...........................F......................",
        ),
        (
            "[[]a]",
            ".......................................F..........",
        ),
        (
            "a[.]b",
            "................................................F.",
        ),
        ("a.b", "................................................F."),
        ("a//b", "........................................F........."),
        ("//", ".........................................DD......."),
        ("!/", ".........................................DD......."),
        (
            "\u{e9}",
            ".............................................F....",
        ),
        (
            "[\u{e0}-\u{ff}]",
            ".............................................F....",
        ),
        ("d/e", "............................................D....."),
        (
            "d/**/f",
            "............................................D.....",
        ),
        (
            "d/*/f/",
            "............................................D.....",
        ),
        ("*/*", "....FDFDDDDDDDD....FD..F..............F.....D....."),
        ("*/*/", ".....D.DDDDDDDD.....D.......................D....."),
        (
            "*/*/*",
            "........FDFDDFD.....F.......................D.....",
        ),
        (
            "a[\u{a}]b",
            "..............................................F...",
        ),
        (
            "a\u{a}b",
            "..............................................F...",
        ),
    ];
}
