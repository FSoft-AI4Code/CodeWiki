//! Port of configparser.RawConfigParser (CPython 3.12), for `.gitmodules` (analysis/repo_analyzer.py).
//!
//! Python's rules, not git's: `[section]` headers (the text between the first `[` and the LAST `]` of the
//! line); `=` or `:` (the first one in the line) between option and value; a line whose first non-blank
//! character is `#` or `;` is a comment, there are no inline comments; a line indented deeper than its
//! option's line continues the value (joined with `\n`; empty lines inside a value are kept, comment
//! lines are skipped); option names are lower-cased, names and values stripped; with strict = false a
//! repeated section or option is merged and the last value wins; `[DEFAULT]` is the fallback of every
//! section and is not in `sections()`; a line with no separator is a ParsingError, and every bad line is
//! collected into ONE ParsingError raised at the end.
use crate::py::exceptions::PyException;
use crate::py::fmt::repr_str;
use crate::py::text;

const DEFAULT_SECTION: &str = "DEFAULT";
const SOURCE: &str = "<string>";

/// configparser.Error and its subclasses. `class_name()` is the variant's name; Display is CPython's
/// text (`str(e)`).
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigParserError {
    MissingSectionHeaderError {
        source: String,
        lineno: usize,
        line: String,
    },
    /// `errors` holds each bad line as it is in the text (with its line end); Display writes its repr.
    ParsingError {
        source: String,
        errors: Vec<(usize, String)>,
    },
    DuplicateSectionError {
        section: String,
        source: String,
        lineno: usize,
    },
    DuplicateOptionError {
        section: String,
        option: String,
        source: String,
        lineno: usize,
    },
    NoSectionError {
        section: String,
    },
    NoOptionError {
        option: String,
        section: String,
    },
}

impl std::fmt::Display for ConfigParserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigParserError::MissingSectionHeaderError {
                source,
                lineno,
                line,
            } => write!(
                f,
                "File contains no section headers.\nfile: {}, line: {}\n{}",
                repr_str(source),
                lineno,
                repr_str(line)
            ),
            ConfigParserError::ParsingError { source, errors } => {
                write!(f, "Source contains parsing errors: {}", repr_str(source))?;
                for (lineno, line) in errors {
                    write!(f, "\n\t[line {:2}]: {}", lineno, repr_str(line))?;
                }
                Ok(())
            }
            ConfigParserError::DuplicateSectionError {
                section,
                source,
                lineno,
            } => write!(
                f,
                "While reading from {} [line {:2}]: section {} already exists",
                repr_str(source),
                lineno,
                repr_str(section)
            ),
            ConfigParserError::DuplicateOptionError {
                section,
                option,
                source,
                lineno,
            } => write!(
                f,
                "While reading from {} [line {:2}]: option {} in section {} already exists",
                repr_str(source),
                lineno,
                repr_str(option),
                repr_str(section)
            ),
            ConfigParserError::NoSectionError { section } => {
                write!(f, "No section: {}", repr_str(section))
            }
            ConfigParserError::NoOptionError { option, section } => write!(
                f,
                "No option {} in section: {}",
                repr_str(option),
                repr_str(section)
            ),
        }
    }
}

impl std::error::Error for ConfigParserError {}

impl PyException for ConfigParserError {
    fn class_name(&self) -> &str {
        match self {
            ConfigParserError::MissingSectionHeaderError { .. } => "MissingSectionHeaderError",
            ConfigParserError::ParsingError { .. } => "ParsingError",
            ConfigParserError::DuplicateSectionError { .. } => "DuplicateSectionError",
            ConfigParserError::DuplicateOptionError { .. } => "DuplicateOptionError",
            ConfigParserError::NoSectionError { .. } => "NoSectionError",
            ConfigParserError::NoOptionError { .. } => "NoOptionError",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// One option list: names in the order they were first set (a dict of Python).
type Options = Vec<(String, String)>;

fn set_option(options: &mut Options, name: &str, value: String) {
    match options.iter_mut().find(|(n, _)| n == name) {
        Some(slot) => slot.1 = value,
        None => options.push((name.to_string(), value)),
    }
}

fn find_option<'a>(options: &'a Options, name: &str) -> Option<&'a String> {
    options.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

/// Where the parser puts what it reads: the DEFAULT section or one of `sections` by index.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Defaults,
    Section(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawConfigParser {
    strict: bool,
    sections: Vec<(String, Options)>,
    defaults: Options,
}

impl RawConfigParser {
    /// `RawConfigParser(strict=..)`
    pub fn new(strict: bool) -> RawConfigParser {
        RawConfigParser {
            strict,
            sections: Vec::new(),
            defaults: Vec::new(),
        }
    }

    fn options_mut(&mut self, target: Target) -> &mut Options {
        match target {
            Target::Defaults => &mut self.defaults,
            Target::Section(i) => &mut self.sections[i].1,
        }
    }

    fn section_index(&self, name: &str) -> Option<usize> {
        self.sections.iter().position(|(n, _)| n == name)
    }
}

/// `SECTCRE.match(value)`: `\[(?P<header>.+)\]` on a stripped line: the text between the first `[` and
/// the last `]`, at least one character.
fn match_section(value: &str) -> Option<&str> {
    let rest = value.strip_prefix('[')?;
    let close = rest.rfind(']')?;
    if close == 0 {
        return None;
    }
    Some(&rest[..close])
}

/// `_optcre.match(value)` (delimiters `=` and `:`): the option (before the first delimiter) and the
/// value after it.
fn match_option(value: &str) -> Option<(&str, &str)> {
    let p = value.find(['=', ':'])?;
    Some((&value[..p], &value[p + 1..]))
}

/// The index (in code points) of the first character of `line` that is not white space.
fn indent_of(line: &str) -> usize {
    line.chars().position(|c| !text::is_space(c)).unwrap_or(0)
}

impl RawConfigParser {
    /// `config.read_string(text)`: the source name in messages is `<string>`. Lines are what
    /// `io.StringIO(text)` gives: split after each `\n` only (a lone `\r` does not end a line).
    pub fn read_string(&mut self, text_in: &str) -> Result<(), ConfigParserError> {
        let result = self.read_lines(text_in);
        // `finally: self._join_multiline_values()`
        self.join_multiline_values();
        result
    }

    fn read_lines(&mut self, input: &str) -> Result<(), ConfigParserError> {
        let mut sections_added: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut options_added: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        let mut cursect: Option<Target> = None;
        let mut sectname: Option<String> = None;
        let mut optname: Option<String> = None;
        let mut indent_level: usize = 0;
        let mut bad_lines: Vec<(usize, String)> = Vec::new();

        for (index, line) in input.split_inclusive('\n').enumerate() {
            let lineno = index + 1;
            let stripped = text::strip(line);
            let is_comment = stripped.starts_with('#') || stripped.starts_with(';');
            let value = if is_comment { "" } else { stripped };
            let current_option = optname.as_deref().filter(|o| !o.is_empty());
            if value.is_empty() {
                // empty_lines_in_values: an empty line (not a comment) is part of the value
                if let (false, Some(target), Some(name)) = (is_comment, cursect, current_option) {
                    let name = name.to_string();
                    if let Some(slot) = self
                        .options_mut(target)
                        .iter_mut()
                        .find(|(n, _)| *n == name)
                    {
                        slot.1.push('\n');
                    }
                }
                continue;
            }
            let cur_indent_level = indent_of(line);
            if let (Some(target), Some(name), true) =
                (cursect, current_option, cur_indent_level > indent_level)
            {
                let name = name.to_string();
                if let Some(slot) = self
                    .options_mut(target)
                    .iter_mut()
                    .find(|(n, _)| *n == name)
                {
                    slot.1.push('\n');
                    slot.1.push_str(value);
                }
                continue;
            }
            indent_level = cur_indent_level;
            if let Some(header) = match_section(value) {
                if let Some(i) = self.section_index(header) {
                    if self.strict && sections_added.contains(header) {
                        return Err(ConfigParserError::DuplicateSectionError {
                            section: header.to_string(),
                            source: SOURCE.to_string(),
                            lineno,
                        });
                    }
                    cursect = Some(Target::Section(i));
                    sections_added.insert(header.to_string());
                } else if header == DEFAULT_SECTION {
                    cursect = Some(Target::Defaults);
                } else {
                    self.sections.push((header.to_string(), Vec::new()));
                    cursect = Some(Target::Section(self.sections.len() - 1));
                    sections_added.insert(header.to_string());
                }
                sectname = Some(header.to_string());
                // so sections can't start with a continuation line
                optname = None;
                continue;
            }
            let Some(target) = cursect else {
                return Err(ConfigParserError::MissingSectionHeaderError {
                    source: SOURCE.to_string(),
                    lineno,
                    line: line.to_string(),
                });
            };
            match match_option(value) {
                Some((option, optval)) => {
                    if option.is_empty() {
                        bad_lines.push((lineno, line.to_string()));
                    }
                    let name = text::rstrip(option).to_lowercase();
                    let section = sectname.clone().unwrap_or_default();
                    if self.strict && options_added.contains(&(section.clone(), name.clone())) {
                        return Err(ConfigParserError::DuplicateOptionError {
                            section,
                            option: name,
                            source: SOURCE.to_string(),
                            lineno,
                        });
                    }
                    options_added.insert((section, name.clone()));
                    set_option(
                        self.options_mut(target),
                        &name,
                        text::strip(optval).to_string(),
                    );
                    optname = Some(name);
                }
                None => bad_lines.push((lineno, line.to_string())),
            }
        }
        if bad_lines.is_empty() {
            Ok(())
        } else {
            Err(ConfigParserError::ParsingError {
                source: SOURCE.to_string(),
                errors: bad_lines,
            })
        }
    }

    /// `_join_multiline_values`: the lines of a value were joined with `\n` as they came; the end of
    /// each value is stripped (a value already joined is left as it is).
    fn join_multiline_values(&mut self) {
        let all =
            std::iter::once(&mut self.defaults).chain(self.sections.iter_mut().map(|(_, o)| o));
        for options in all {
            for (_, value) in options.iter_mut() {
                let kept = text::rstrip(value).len();
                value.truncate(kept);
            }
        }
    }

    /// `config.sections()`: in file order, without DEFAULT.
    pub fn sections(&self) -> Vec<String> {
        self.sections.iter().map(|(n, _)| n.clone()).collect()
    }

    /// `config.has_section(section)` (DEFAULT is not one).
    pub fn has_section(&self, section: &str) -> bool {
        self.section_index(section).is_some()
    }

    /// `config.get(section, option)`: the section's value, else the DEFAULT one; Err NoSectionError /
    /// NoOptionError (with the option in lower case, as optionxform gives it).
    pub fn get(&self, section: &str, option: &str) -> Result<String, ConfigParserError> {
        let own = match self.section_index(section) {
            Some(i) => Some(&self.sections[i].1),
            None if section == DEFAULT_SECTION => None,
            None => {
                return Err(ConfigParserError::NoSectionError {
                    section: section.to_string(),
                })
            }
        };
        let option = option.to_lowercase();
        own.and_then(|o| find_option(o, &option))
            .or_else(|| find_option(&self.defaults, &option))
            .cloned()
            .ok_or_else(|| ConfigParserError::NoOptionError {
                option,
                section: section.to_string(),
            })
    }

    /// `config.get(section, option, fallback=..)`: the fallback where `get` would fail.
    pub fn get_or(&self, section: &str, option: &str, fallback: &str) -> String {
        self.get(section, option)
            .unwrap_or_else(|_| fallback.to_string())
    }

    /// `config.items(section)`: the DEFAULT options first (in their order, with the section's value
    /// where it has one), then the section's own.
    pub fn items(&self, section: &str) -> Result<Vec<(String, String)>, ConfigParserError> {
        let mut merged = self.defaults.clone();
        match self.section_index(section) {
            Some(i) => {
                for (name, value) in &self.sections[i].1 {
                    set_option(&mut merged, name, value.clone());
                }
            }
            None if section == DEFAULT_SECTION => {}
            None => {
                return Err(ConfigParserError::NoSectionError {
                    section: section.to_string(),
                })
            }
        }
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> RawConfigParser {
        let mut p = RawConfigParser::new(false);
        p.read_string(text).unwrap();
        p
    }

    #[test]
    fn test_gitmodules_sections_and_paths() {
        let p = parsed("[submodule \"lib/a\"]\n\tpath = lib/a\n\turl = https://h/x.git\n[submodule \"b\"]\n  PATH: vendor/b  \n");
        assert_eq!(p.sections(), ["submodule \"lib/a\"", "submodule \"b\""]);
        assert_eq!(p.get("submodule \"lib/a\"", "path").unwrap(), "lib/a");
        assert_eq!(p.get("submodule \"b\"", "Path").unwrap(), "vendor/b");
        assert_eq!(p.get_or("submodule \"b\"", "branch", ""), "");
        assert_eq!(p.get_or("nope", "path", "fb"), "fb");
        assert!(p.has_section("submodule \"b\"") && !p.has_section("DEFAULT"));
    }

    #[test]
    fn test_python_rules_not_gits() {
        // continuation lines, empty lines inside a value, comments skipped, merge of repeated names
        let p = parsed("[a]\nk = one\n  two\n\n  three\n# c\n  four\n\nnext=2\n[DEFAULT]\nd = x\n[a]\nk = last\nj = a = b\n[x] y ]z\n");
        assert_eq!(p.sections(), ["a", "x] y "]);
        assert_eq!(p.get("a", "k").unwrap(), "last");
        assert_eq!(p.get("a", "j").unwrap(), "a = b");
        assert_eq!(p.get("a", "d").unwrap(), "x");
        assert_eq!(p.get("DEFAULT", "d").unwrap(), "x");
        let items = p.items("a").unwrap();
        let names: Vec<&str> = items.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["d", "k", "next", "j"]);
        let p = parsed("[a]\nk = one\n  two\n\n  three\n# c\n  four\n\n");
        assert_eq!(p.get("a", "k").unwrap(), "one\ntwo\n\nthree\nfour");
        // only `\n` ends a line, as io.StringIO gives them
        let p = parsed("[a]\rx=1\r[b]\ny=2\n");
        assert_eq!(p.sections(), ["a]\rx=1\r[b"]);
    }

    #[test]
    fn test_errors_as_python() {
        let mut p = RawConfigParser::new(false);
        let e = p.read_string("path = x\n").unwrap_err();
        assert_eq!(e.class_name(), "MissingSectionHeaderError");
        assert_eq!(
            e.to_string(),
            "File contains no section headers.\nfile: '<string>', line: 1\n'path = x\\n'"
        );

        let mut p = RawConfigParser::new(false);
        let e = p.read_string("[a]\nnovalue\nz=1\n=v\n").unwrap_err();
        assert_eq!(e.class_name(), "ParsingError");
        assert_eq!(e.to_string(), "Source contains parsing errors: '<string>'\n\t[line  2]: 'novalue\\n'\n\t[line  4]: '=v\\n'");
        // what was read before and after the bad lines is kept
        assert_eq!(p.get("a", "z").unwrap(), "1");

        let mut p = RawConfigParser::new(true);
        let e = p.read_string("[a]\nk=1\n[a]\n").unwrap_err();
        assert_eq!(
            e.to_string(),
            "While reading from '<string>' [line  3]: section 'a' already exists"
        );
        let mut p = RawConfigParser::new(true);
        let e = p.read_string("[a]\nk=1\nK=2\n").unwrap_err();
        assert_eq!(e.class_name(), "DuplicateOptionError");
        assert_eq!(
            e.to_string(),
            "While reading from '<string>' [line  3]: option 'k' in section 'a' already exists"
        );

        let p = parsed("[a]\nk=1\n");
        assert_eq!(p.get("b", "k").unwrap_err().to_string(), "No section: 'b'");
        let e = p.get("a", "PATH").unwrap_err();
        assert_eq!(e.class_name(), "NoOptionError");
        assert_eq!(e.to_string(), "No option 'path' in section: 'a'");
        assert_eq!(p.items("b").unwrap_err().class_name(), "NoSectionError");
    }
}
