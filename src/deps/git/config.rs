//! The read side of `git.config.GitConfigParser` (GitPython 3.2.1, `config.py`): `_read`, `read`,
//! `_included_paths`, `_normalize_name` and the `_OMD` multi-dict.
//!
//! A port of GitPython's own reader, not of Python's `configparser` and not of git's: sections and
//! options keep their first spelling and are found without regard to case (the part before the first
//! `"`), every value of an option is kept and the LAST one is read, quoted values are un-escaped, a value
//! may go on over lines (a backslash at the end, or a quote left open), and `[include]` /
//! `[includeIf "..."]` name more files to read.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;

use super::{store, GitError, Repo};
use crate::py::configparser::ConfigParserError;
use crate::py::path as pypath;
use crate::py::text::{self, is_space, Errors};

/// configparser's `DEFAULTSECT`: the section every other one falls back to.
const DEFAULT_SECTION: &str = "DEFAULT";
/// The option every section of GitPython's reader starts with (`_OMD((("__name__", name),))`).
const NAME_OPTION: &str = "__name__";
/// The UTF-8 byte order mark: dropped at the start of a file.
const BOM: &[u8] = b"\xef\xbb\xbf";

/// `_normalize_name`: the part before the first `"` in lower case, the rest as written.
fn normalize_name(name: &str) -> String {
    match name.find('"') {
        Some(i) => format!("{}{}", name[..i].to_lowercase(), &name[i..]),
        None => name.to_lowercase(),
    }
}

/// An `_OMD`: names in the order they were first set, each with every value it was given. A name is
/// found by its normal form and keeps its first spelling.
#[derive(Debug, Clone, Default)]
struct Options {
    entries: Vec<(String, Vec<Option<String>>)>,
}

impl Options {
    fn position(&self, name: &str) -> Option<usize> {
        let wanted = normalize_name(name);
        self.entries
            .iter()
            .position(|(n, _)| normalize_name(n) == wanted)
    }

    /// `_OMD.add`: a new name, or one more value for a name seen before.
    fn add(&mut self, name: &str, value: Option<String>) {
        match self.position(name) {
            Some(i) => self.entries[i].1.push(value),
            None => self.entries.push((name.to_string(), vec![value])),
        }
    }

    /// `_OMD.__getitem__`: the last value, `None` when the name is not there.
    fn last(&self, name: &str) -> Option<&Option<String>> {
        self.position(name).and_then(|i| self.entries[i].1.last())
    }

    /// The multi-line rule of `_read`: `setlast(name, getlast(name) + text)`.
    fn append_to_last(&mut self, name: &str, text: &str) {
        match self.position(name) {
            Some(i) => match self.entries[i].1.last_mut() {
                Some(Some(value)) => value.push_str(text),
                Some(slot @ None) => *slot = Some(text.to_string()),
                None => self.entries[i].1.push(Some(text.to_string())),
            },
            None => self
                .entries
                .push((name.to_string(), vec![Some(text.to_string())])),
        }
    }
}

/// One section: its name as first written and its options.
#[derive(Debug, Clone, Default)]
struct Section {
    name: String,
    options: Options,
}

/// The section `_read` is filling: the DEFAULT one or one of `sections`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cursor {
    Defaults,
    Section(usize),
}

/// Sections in file order, each with its options; and the DEFAULT section.
#[derive(Debug, Clone, Default)]
pub(super) struct GitConfig {
    sections: Vec<Section>,
    defaults: Options,
}

impl GitConfig {
    /// `GitConfigParser(files, read_only=True, repo=repo)` read to the end.
    pub(super) fn read(files: &[PathBuf], repo: Option<&Repo>) -> Result<GitConfig, GitError> {
        let mut config = GitConfig::default();
        let mut files_to_read: VecDeque<String> = files
            .iter()
            .map(|p| pypath::abspath(&pypath::to_text(p)))
            .collect();
        let mut seen: HashSet<String> = files_to_read.iter().cloned().collect();

        while let Some(file_path) = files_to_read.pop_front() {
            // `open(file_path, "rb")`: a file that cannot be opened or read is skipped.
            let Ok(data) = crate::py::fs::read_bytes(&pypath::from_text(&file_path)) else {
                continue;
            };
            config.read_file(&data, &file_path)?;

            // Every include path of everything read so far, each put at the head of the queue (so
            // the last one listed is read first). A relative path is taken from the folder of the
            // file just read.
            for include_path in config.included_paths(repo)? {
                let mut include_path = include_path;
                if include_path.starts_with('~') {
                    include_path = pypath::expanduser(&include_path);
                }
                if !pypath::isabs(&include_path) {
                    include_path = pypath::join(&pypath::dirname(&file_path), &[&include_path]);
                }
                let include_path = pypath::normpath(&include_path);
                if seen.contains(&include_path) || !is_readable(&include_path) {
                    continue;
                }
                seen.insert(include_path.clone());
                files_to_read.push_front(include_path);
            }
        }
        Ok(config)
    }

    /// `parser.sections()`: the names as written, in file order.
    pub(super) fn sections(&self) -> Vec<String> {
        self.sections.iter().map(|s| s.name.clone()).collect()
    }

    /// True when the section is there.
    pub(super) fn has_section(&self, section: &str) -> bool {
        self.section_index(section).is_some()
    }

    /// `parser.get(section, option)`: the LAST value.
    pub(super) fn get(&self, section: &str, option: &str) -> Option<&str> {
        // `_unify_values`: the section, then DEFAULT; a missing section other than DEFAULT is an error.
        let own = match self.section_index(section) {
            Some(i) => Some(&self.sections[i].options),
            None if section == DEFAULT_SECTION => None,
            None => return None,
        };
        for options in own.into_iter().chain(std::iter::once(&self.defaults)) {
            if let Some(value) = options.last(option) {
                return value.as_deref();
            }
        }
        None
    }

    fn section_index(&self, name: &str) -> Option<usize> {
        let wanted = normalize_name(name);
        self.sections
            .iter()
            .position(|s| normalize_name(&s.name) == wanted)
    }

    fn options_mut(&mut self, cursor: Cursor) -> &mut Options {
        match cursor {
            Cursor::Defaults => &mut self.defaults,
            Cursor::Section(i) => &mut self.sections[i].options,
        }
    }
}

/// `repo.config_reader("repository")`: `<common_dir>/config` only (with its includes).
pub(super) fn repository_config(repo: &Repo) -> Result<GitConfig, GitError> {
    GitConfig::read(&[repository_config_path(repo)], Some(repo))
}

/// `repo.config_reader()`: `/etc/gitconfig`, `$XDG_CONFIG_HOME/git/config` (else
/// `$HOME/.config/git/config`), `~/.gitconfig`, `<common_dir>/config`, in this order.
pub(super) fn merged_config(repo: &Repo) -> Result<GitConfig, GitError> {
    let config_home = match crate::py::env::var("XDG_CONFIG_HOME") {
        Some(home) if !home.is_empty() => home,
        _ => pypath::join(&crate::py::env::var_or("HOME", "~"), &[".config"]),
    };
    let user = pypath::normpath(&pypath::expanduser(&pypath::join(
        &config_home,
        &["git", "config"],
    )));
    let global = pypath::normpath(&pypath::expanduser("~/.gitconfig"));
    let files = [
        PathBuf::from("/etc/gitconfig"),
        pypath::from_text(&user),
        pypath::from_text(&global),
        repository_config_path(repo),
    ];
    GitConfig::read(&files, Some(repo))
}

/// `Repo._get_config_path("repository")`: `normpath(<common_dir>/config)`.
fn repository_config_path(repo: &Repo) -> PathBuf {
    let common_dir = pypath::to_text(&repo.common_dir);
    pypath::from_text(&pypath::normpath(&pypath::join(&common_dir, &["config"])))
}

/// `os.access(path, os.R_OK)`, as far as it decides here: the file can be opened for reading. (A
/// folder opens too; reading it then fails and it is skipped, as Python skips it at `open`.)
fn is_readable(path: &str) -> bool {
    std::fs::File::open(crate::py::env::absolute(&pypath::from_text(path))).is_ok()
}

// ---- the rules of one line (`_read` and its inner functions)

/// `string_decode`: a trailing backslash is cut, then `\b \n \r \t \" \\` are un-escaped; any other
/// escape stays as written (`re.sub(r"\\(.)", ..)`: `.` does not take a line feed).
fn string_decode(v: &str) -> String {
    let v = v.strip_suffix('\\').unwrap_or(v);
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some(next) if next != '\n' => {
                chars.next();
                match next {
                    'b' => out.push('\u{8}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            _ => out.push('\\'),
        }
    }
    out
}

/// `is_line_continuation`: the value ends with an escaping backslash (an odd number of them), and no
/// unquoted `#` or `;` comes before.
fn is_line_continuation(value: &str) -> bool {
    let (mut quoted, mut escaped) = (false, false);
    for c in value.chars() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if (c == '#' || c == ';') && !quoted {
            return false;
        }
    }
    escaped
}

/// `strip_inline_comment`: the value up to an unquoted `#` or `;`, and whether a quote is left open.
fn strip_inline_comment(value: &str) -> (&str, bool) {
    let (mut quoted, mut escaped) = (false, false);
    for (i, c) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if (c == '#' || c == ';') && !quoted {
            return (&value[..i], false);
        }
    }
    (value, quoted)
}

/// `parse_value`: the value of continued lines, as git reads it (quotes dropped, escapes un-escaped,
/// blanks outside quotes squeezed to the ones between words, an unquoted comment cut).
fn parse_value(value: &str) -> String {
    let mut parsed = String::with_capacity(value.len());
    let mut whitespace = String::new();
    let (mut quoted, mut escaped) = (false, false);
    for c in value.chars() {
        if escaped {
            match c {
                'b' => parsed.push('\u{8}'),
                'n' => parsed.push('\n'),
                't' => parsed.push('\t'),
                '"' => parsed.push('"'),
                '\\' => parsed.push('\\'),
                other => {
                    parsed.push('\\');
                    parsed.push(other);
                }
            }
            escaped = false;
            continue;
        }
        if is_space(c) && !quoted {
            if !parsed.is_empty() {
                whitespace.push(c);
            }
            continue;
        }
        if (c == '#' || c == ';') && !quoted {
            break;
        }
        parsed.push_str(&whitespace);
        whitespace.clear();
        if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else {
            parsed.push(c);
        }
    }
    parsed
}

/// `re.search(r'(?:^|[^\\])(?:\\\\)*"', s)`: a `"` after an even number of backslashes.
fn has_unescaped_quote(s: &str) -> bool {
    let mut backslashes = 0usize;
    for c in s.chars() {
        match c {
            '"' if backslashes % 2 == 0 => return true,
            '\\' => backslashes += 1,
            _ => backslashes = 0,
        }
    }
    false
}

/// `re_comment.match(line)`: `^\s*[#;]`.
fn is_comment(line: &str) -> bool {
    matches!(text::lstrip(line).chars().next(), Some('#' | ';'))
}

/// `SECTCRE.match(stripped)`: `\[(?P<header>.+)\]` at the start; greedy, so up to the LAST `]`.
fn section_header(stripped: &str) -> Option<&str> {
    let rest = stripped.strip_prefix('[')?;
    let close = rest.rfind(']')?;
    let header = &rest[..close];
    // `.+`: at least one character, and none of them a line feed.
    if header.is_empty() || header.contains('\n') {
        return None;
    }
    Some(header)
}

/// A character of `[^:=#;]`.
fn is_name_char(c: char) -> bool {
    !matches!(c, ':' | '=' | '#' | ';')
}

/// `\s*(?P<option>[^:=\s#;][^:=#;]*)`: the text after the leading blanks, when it can start a name.
fn option_start(line: &str) -> Option<&str> {
    let rest = text::lstrip(line);
    match rest.chars().next() {
        Some(c) if is_name_char(c) && !is_space(c) => Some(rest),
        _ => None,
    }
}

/// `OPTCRE.match(line)`: the option name (not yet stripped) and the value (the text after the `=` or
/// `:` and the blanks that follow it, without the line end).
fn option_line(line: &str) -> Option<(&str, &str)> {
    let rest = option_start(line)?;
    let end = rest.find(|c: char| !is_name_char(c))?;
    if !matches!(rest[end..].chars().next(), Some(':' | '=')) {
        return None;
    }
    let value = text::lstrip(&rest[end + 1..]);
    // `(?P<value>.*)$`: `.` takes no line feed, `$` may stand before a final one.
    let value = value.strip_suffix('\n').unwrap_or(value);
    if value.contains('\n') {
        return None;
    }
    Some((&rest[..end], value))
}

/// `OPTVALUEONLY.fullmatch(line)`: a line with only a name (not yet stripped).
fn name_only_line(line: &str) -> Option<&str> {
    let rest = option_start(line)?;
    if rest.chars().all(is_name_char) {
        Some(rest)
    } else {
        None
    }
}

/// `line.split(None, 1)[0].lower() == "rem" and line[0] in "rR"`: a `rem` comment.
fn is_rem_line(line: &str) -> bool {
    let first_word = text::split_whitespace(line).first().copied().unwrap_or("");
    first_word.to_lowercase() == "rem" && matches!(line.chars().next(), Some('r' | 'R'))
}

/// Python's `s[1:-1]` / `s[1:]` on code points (the first character is `"` here).
fn without_last_char(s: &str) -> &str {
    match s.char_indices().next_back() {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// `fp.readline()` on a file opened with "rb": the bytes up to and with the next line feed.
struct Lines<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Lines<'a> {
    fn next_line(&mut self) -> Option<&'a [u8]> {
        if self.pos >= self.data.len() {
            return None;
        }
        let rest = &self.data[self.pos..];
        let len = rest
            .iter()
            .position(|&b| b == b'\n')
            .map_or(rest.len(), |i| i + 1);
        self.pos += len;
        Some(&rest[..len])
    }
}

impl GitConfig {
    /// `GitConfigParser._read(fp, fpname)`: one file, added to what was read before.
    fn read_file(&mut self, data: &[u8], fpname: &str) -> Result<(), GitError> {
        let mut lines = Lines { data, pos: 0 };
        let mut cursor: Option<Cursor> = None;
        let mut optname: Option<String> = None;
        let mut lineno = 0usize;
        let mut is_multi_line = false;
        let mut errors: Vec<(usize, String)> = Vec::new();

        while let Some(mut raw_line) = lines.next_line() {
            if lineno == 0 && raw_line.starts_with(BOM) {
                raw_line = &raw_line[BOM.len()..];
            }
            let line = text::decode_utf8(raw_line, Errors::Strict)?;
            lineno += 1;
            if text::strip(&line).is_empty() || is_comment(&line) {
                continue;
            }
            if is_rem_line(&line) {
                continue;
            }

            let header = section_header(text::strip(&line));
            if let (false, Some(header)) = (is_multi_line, header) {
                let sectname = text::strip(header);
                cursor = Some(match self.section_index(sectname) {
                    Some(i) => Cursor::Section(i),
                    None if sectname == DEFAULT_SECTION => Cursor::Defaults,
                    None => {
                        let mut options = Options::default();
                        options.add(NAME_OPTION, Some(sectname.to_string()));
                        self.sections.push(Section {
                            name: sectname.to_string(),
                            options,
                        });
                        Cursor::Section(self.sections.len() - 1)
                    }
                });
                optname = None;
                continue;
            }
            let Some(current) = cursor else {
                return Err(ConfigParserError::MissingSectionHeaderError {
                    source: fpname.to_string(),
                    lineno,
                    line,
                }
                .into());
            };

            if is_multi_line {
                let mut part = text::rstrip(&line);
                if let Some(cut) = part.strip_suffix('"') {
                    is_multi_line = false;
                    part = cut;
                }
                let decoded = string_decode(part);
                if let Some(name) = &optname {
                    self.options_mut(current).append_to_last(name, &decoded);
                }
                continue;
            }

            if let Some((name, value)) = option_line(&line) {
                let name = text::rstrip(name).to_string();
                let (cut, quote_open) = strip_inline_comment(value);
                let mut optval = text::strip(cut).to_string();

                if optval.chars().count() < 2 || !optval.starts_with('"') {
                    // Does not open quoting: an odd number of backslashes at the end goes on over the
                    // next line, which is read raw (no comment rule, no section rule).
                    let mut continued = false;
                    while is_line_continuation(&optval) {
                        optval.pop();
                        match lines.next_line() {
                            None => break,
                            Some(next) => {
                                lineno += 1;
                                let joined = text::decode_utf8(next, Errors::Strict)?;
                                optval.push_str(joined.trim_end_matches(['\n', '\r']));
                                continued = true;
                            }
                        }
                    }
                    if continued {
                        optval = parse_value(&optval);
                    }
                } else if quote_open {
                    // Opens quoting and does not close it: a value over several lines.
                    is_multi_line = true;
                    optval = string_decode(&optval[1..]);
                } else if has_unescaped_quote(without_last_char(&optval[1..])) {
                    // A value holding more quotes than the two around it stays as written.
                } else {
                    optval = string_decode(without_last_char(&optval[1..]));
                }
                self.options_mut(current).add(&name, Some(optval));
                optname = Some(name);
            } else if let Some(name) = name_only_line(&line) {
                // A name with no value is an implicit boolean true, not an empty value.
                let name = text::rstrip(name).to_string();
                self.options_mut(current).add(&name, None);
                optname = Some(name);
            } else {
                errors.push((lineno, line));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(ConfigParserError::ParsingError {
                source: fpname.to_string(),
                errors,
            }
            .into())
        }
    }
}

// ---- includes (`_included_paths`)

/// The keywords of `CONDITIONAL_INCLUDE_REGEXP`, in the order of its alternation.
const INCLUDE_IF_KEYWORDS: [&str; 4] = ["gitdir", "gitdir/i", "onbranch", "hasconfig:remote.*.url"];

/// `CONDITIONAL_INCLUDE_REGEXP.search(name)`:
/// `(?<=includeif )"(gitdir|gitdir/i|onbranch|hasconfig:remote\.\*\.url):(.+)"`; the keyword and the
/// pattern (greedy: up to the last `"`).
fn conditional_include(name: &str) -> Option<(&'static str, &str)> {
    for (p, _) in name.match_indices('"') {
        if !name[..p].ends_with("includeif ") {
            continue;
        }
        let rest = &name[p + 1..];
        for keyword in INCLUDE_IF_KEYWORDS {
            let Some(body) = rest.strip_prefix(keyword).and_then(|r| r.strip_prefix(':')) else {
                continue;
            };
            // `(.+)"`: `.` takes no line feed.
            let line = body.split('\n').next().unwrap_or("");
            if let Some(q) = line.rfind('"') {
                if q > 0 {
                    return Some((keyword, &line[..q]));
                }
            }
        }
    }
    None
}

/// `gitdir/i`: each ASCII letter becomes the class of its two cases, written as GitPython writes it
/// (`f"[{c.lower()!r}{c.upper()!r}]"`, so `a` is `['a''A']`).
fn case_insensitive_pattern(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() * 4);
    for c in pattern.chars() {
        if c.is_ascii_alphabetic() {
            out.push_str(&format!(
                "['{}''{}']",
                c.to_ascii_lowercase(),
                c.to_ascii_uppercase()
            ));
        } else {
            out.push(c);
        }
    }
    out
}

impl GitConfig {
    /// `_all_items(section)`: every value of the section, option by option (first-set order), the
    /// values of one option together; no `__name__`, no option without a value.
    fn all_items(section: &Section) -> impl Iterator<Item = String> + '_ {
        section
            .options
            .entries
            .iter()
            .filter(|(name, _)| name != NAME_OPTION)
            .flat_map(|(_, values)| values.iter().flatten().cloned())
    }

    /// `_included_paths()`: the include paths of every section read so far, in section order.
    fn included_paths(&self, repo: Option<&Repo>) -> Result<Vec<String>, GitError> {
        let mut paths = Vec::new();
        for section in &self.sections {
            let normalized = normalize_name(&section.name);
            if normalized == "include" {
                paths.extend(Self::all_items(section));
            }
            let (Some((keyword, value)), Some(repo)) = (conditional_include(&normalized), repo)
            else {
                continue;
            };
            let value = text::strip(value);

            match keyword {
                "gitdir" | "gitdir/i" => {
                    let mut pattern = pypath::expanduser(value);
                    let git_dir = pypath::to_text(&repo.git_dir);
                    // `osp.splitdrive` gives no drive on a POSIX system.
                    if !(pattern.starts_with("./") || pattern.starts_with('/')) {
                        pattern = format!("**/{pattern}");
                    }
                    if pattern.ends_with('/') {
                        pattern.push_str("**");
                    }
                    if keyword == "gitdir/i" {
                        pattern = case_insensitive_pattern(&pattern);
                    }
                    if !git_dir.is_empty() && crate::py::fnmatch::fnmatchcase(&git_dir, &pattern) {
                        paths.extend(Self::all_items(section));
                    }
                }
                "onbranch" => {
                    // `repo.active_branch.name`; a detached HEAD (TypeError) skips the section.
                    let branch = match store::head_reference(repo) {
                        Ok(reference) => store::short_name(&reference),
                        Err(e) if e.is_type_error() => continue,
                        Err(e) => return Err(e),
                    };
                    if crate::py::fnmatch::fnmatchcase(&branch, value) {
                        paths.extend(Self::all_items(section));
                    }
                }
                // `hasconfig:remote.*.url:` is not ported: it never holds (a stated limit).
                _ => {}
            }
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    //! The expected values are what GitPython 3.2.1 gives for the same files.
    use super::*;
    use crate::py::exceptions::PyException;
    use std::path::Path;

    /// A temporary folder that is removed at the end of the test.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(crate::py::fs::mkdtemp("gitconfig-").expect("a temporary folder can be made"))
        }

        fn write(&self, name: &str, data: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            if let Some(parent) = path.parent() {
                crate::py::fs::makedirs(parent, true).expect("the folder can be made");
            }
            crate::py::fs::write_bytes(&path, data).expect("the file can be written");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.0, true);
        }
    }

    fn read_one(path: &Path) -> Result<GitConfig, GitError> {
        GitConfig::read(&[path.to_path_buf()], None)
    }

    #[test]
    fn test_sections_options_and_quoted_values() {
        let dir = TempDir::new();
        let path = dir.write(
            "config",
            b"\xef\xbb\xbf# comment\n; other\nrem a remark\n[core]\n\tbare = false\n\
              \tName = \"quoted \\\"x\\\" \\t end\"  # trailing\n\
              [remote \"origin\"]\n\turl = git@example.com:a/b.git\n\
              \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
              [Section \"Sub\"]\n\tflag\n\tmulti = \"first\n  second\\n line\n end\"\n\
              \tcont = one \\\n   two\\\\\n\tsemi = a;b\n\tkeep = \"a\" b\n",
        );
        let config = read_one(&path).expect("the file parses");
        assert_eq!(
            config.sections(),
            ["core", "remote \"origin\"", "Section \"Sub\""]
        );
        assert!(config.has_section("remote \"origin\""));
        assert!(!config.has_section("remote \"Origin\""));
        assert_eq!(config.get("core", "bare"), Some("false"));
        assert_eq!(config.get("core", "name"), Some("quoted \"x\" \t end"));
        assert_eq!(
            config.get("remote \"origin\"", "url"),
            Some("git@example.com:a/b.git")
        );
        assert_eq!(
            config.get("remote \"origin\"", "fetch"),
            Some("+refs/heads/*:refs/remotes/origin/*")
        );
        let sub = "section \"Sub\"";
        assert_eq!(config.get(sub, "flag"), None);
        assert_eq!(config.get(sub, "multi"), Some("first  second\n line end"));
        assert_eq!(config.get(sub, "cont"), Some("one    two\\"));
        assert_eq!(config.get(sub, "semi"), Some("a"));
        assert_eq!(config.get(sub, "keep"), Some("\"a\" b"));
        assert_eq!(config.get("user", "name"), None);
        assert_eq!(config.get("core", "missing"), None);
    }

    #[test]
    fn test_last_value_wins_and_names_ignore_case() {
        let dir = TempDir::new();
        let path = dir.write(
            "config",
            b"[user]\n\tname = First\n[USER]\n\tNAME = Second\n\temail = x@y\n\
              [Remote \"origin\"]\n\turl = u1\n[remote \"Origin\"]\n\turl = other\n\
              [remote \"origin\"]\n\tURL = u2\n",
        );
        let config = read_one(&path).expect("the file parses");
        assert_eq!(
            config.sections(),
            ["user", "Remote \"origin\"", "remote \"Origin\""]
        );
        assert_eq!(config.get("user", "name"), Some("Second"));
        assert_eq!(config.get("User", "Name"), Some("Second"));
        assert_eq!(config.get("user", "email"), Some("x@y"));
        assert_eq!(config.get("remote \"origin\"", "url"), Some("u2"));
        assert_eq!(config.get("Remote \"origin\"", "url"), Some("u2"));
        assert_eq!(config.get("remote \"Origin\"", "url"), Some("other"));

        // A later file comes after an earlier one, so its value wins.
        let second = dir.write("second", b"[user]\n\tname = Third\n");
        let both = GitConfig::read(&[path, second], None).expect("both files parse");
        assert_eq!(both.get("user", "name"), Some("Third"));
        assert_eq!(both.get("user", "email"), Some("x@y"));
    }

    #[test]
    fn test_include_path_is_read() {
        let dir = TempDir::new();
        dir.write(
            "inc/one",
            b"[user]\n\tname = Included\n[include]\n\tpath = ../two\n",
        );
        dir.write("two", b"[user]\n\temail = two@x\n");
        let main = dir.write(
            "main",
            b"[user]\n\tname = Main\n[include]\n\tpath = inc/one\n\tpath = missing\n[user]\n\tlast = yes\n",
        );
        let config = read_one(&main).expect("the files parse");
        assert_eq!(config.sections(), ["user", "include"]);
        assert_eq!(config.get("user", "name"), Some("Included"));
        assert_eq!(config.get("user", "email"), Some("two@x"));
        assert_eq!(config.get("user", "last"), Some("yes"));

        // Without a repository no `includeIf` condition holds.
        let cond = dir.write(
            "cond",
            b"[includeIf \"gitdir:/\"]\n\tpath = two\n[core]\n\tx = 1\n",
        );
        let config = read_one(&cond).expect("the file parses");
        assert_eq!(config.get("user", "email"), None);
    }

    #[test]
    fn test_option_before_a_section_is_an_error() {
        let dir = TempDir::new();
        let path = dir.write("c", b"name = x\n[core]\n");
        let err = read_one(&path).expect_err("an option before a section is refused");
        assert_eq!(err.class_name(), "MissingSectionHeaderError");
        let source = pypath::to_text(&path);
        assert_eq!(
            err.to_string(),
            format!("File contains no section headers.\nfile: '{source}', line: 1\n'name = x\\n'")
        );

        let bad = dir.write("d", b"[core]\n\tok = 1\n=bad\n\tgood = 2\n:also\n");
        let err = read_one(&bad).expect_err("bad lines are refused");
        assert_eq!(err.class_name(), "ParsingError");
        let source = pypath::to_text(&bad);
        assert_eq!(
            err.to_string(),
            format!(
                "Source contains parsing errors: '{source}'\n\t[line  3]: '=bad\\n'\n\t[line  5]: ':also\\n'"
            )
        );

        // A file that does not exist is skipped.
        let none = read_one(&dir.0.join("nothing")).expect("a missing file is no error");
        assert!(none.sections().is_empty());
    }
}
