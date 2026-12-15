//! Lean 4 analyzer (`analyzers/lean.py`): a header scanner for structure, tree-sitter for references.
//!
//! The tree-sitter Lean grammar (`lean` of the language pack) fails on many commands and notations and
//! gives `end` as a flat node, so this analyzer uses two layers:
//!
//! 1. **Structure, from a header scanner.** Comments and strings are masked, and the Lean commands are
//!    read line by line: declarations, the `namespace`/`section`/`mutual`/`end` stack, `variable`,
//!    scoped/restricted `open` (also `open X in`), `export`, `import`, `/-- -/` docstrings and spans.
//! 2. **References, from tree-sitter.** Every `identifier` node in a declaration's lines is a reference
//!    candidate, also inside `ERROR` nodes. Text that an `ERROR` node does not cover with child nodes is
//!    tokenized from the masked source. Local names are removed, and so is a dotted name whose first
//!    part is local (`p.x`).
//!
//! Each declaration is keyed by its fully qualified name (FQN). The analyzer emits each reference as
//! written; `CallGraphAnalyzer` resolves it with `LeanNameResolver`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::analysis::utils::file_selection::is_skipped_lean_file;
use crate::analysis::utils::grammars::get_pack_parser;
use crate::deps::ts;
use crate::py;
use crate::py::logging::Logger;
use crate::py::re::{self as re, Pattern};

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.lean");

/// `component_type` per declaration keyword (the rest are "function"); `node_type` keeps the keyword.
pub static COMPONENT_TYPES: LazyLock<IndexMap<&'static str, &'static str>> = LazyLock::new(|| {
    let mut m = IndexMap::new();
    m.insert("structure", "struct");
    m.insert("class", "interface");
    m.insert("inductive", "class");
    m.insert("class inductive", "class");
    m
});

/// The Lean identifier pattern (Python `re` syntax, for `py::re`), the source's text exactly.
pub const IDENT: &str =
    r"(?:«[^»\n]*»|[^\W\d][\w'!?₀-₉ₐ-ₜ]*)(?:\.(?:(?:«[^»\n]*»|[^\W\d][\w'!?₀-₉ₐ-ₜ]*)|\d+))*";

const MODIFIERS: &str =
    r"(?:private|protected|noncomputable|partial|unsafe|nonrec|scoped|local|public|meta)";
const ATTRS: &str = r"(?:@\[[^\]\n]*\]\s*)*";

fn pat(text: &str) -> Pattern {
    re::pattern(text, re::NONE)
}

static IDENT_RE: LazyLock<Pattern> = LazyLock::new(|| pat(IDENT));
static DECL_RE: LazyLock<Pattern> = LazyLock::new(|| {
    pat(&format!(
        r"^(?P<indent>\s*){ATTRS}(?P<mods>(?:{MODIFIERS}\s+)*)(?P<kind>class\s+inductive|def|theorem|lemma|abbrev|instance|structure|class|inductive|axiom|opaque|example)\b(?P<rest>.*)$"
    ))
});
static ATTR_ONLY_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"^\s*@\[[^\]\n]*\]\s*$"));
static IMPORT_RE: LazyLock<Pattern> =
    LazyLock::new(|| pat(r"^\s*(?:(?:public|meta|private)\s+)*import\s+(?P<mods>.+)$"));
static NAMESPACE_RE: LazyLock<Pattern> =
    LazyLock::new(|| pat(&format!(r"^\s*namespace\s+(?P<name>{IDENT})")));
static SECTION_RE: LazyLock<Pattern> = LazyLock::new(|| {
    pat(&format!(
        r"^\s*(?:noncomputable\s+)?section\b\s*(?P<name>{IDENT})?"
    ))
});
static MUTUAL_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"^\s*mutual\b"));
static END_RE: LazyLock<Pattern> =
    LazyLock::new(|| pat(&format!(r"^\s*end\b\s*(?P<name>{IDENT})?\s*$")));
static OPEN_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"^\s*open\b\s*(?P<body>.*)$"));
static EXPORT_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"^\s*export\b\s*(?P<body>.*)$"));
static VARIABLE_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"^\s*variable\b\s*(?P<body>.*)$"));
/// Commands that end the span of the declaration before them.
static COMMAND_RE: LazyLock<Pattern> = LazyLock::new(|| {
    pat(concat!(
        r"^\s*(?:@\[|#|(?:",
        r"import|namespace|section|end|open|export|mutual|attribute|variable|universe|set_option",
        r"|notation|infix|infixl|infixr|prefix|postfix|macro|macro_rules|syntax|elab|elab_rules",
        r"|deriving|initialize|builtin_initialize|declare_syntax_cat|add_decl_doc|omit|include",
        r"|run_cmd",
        r")\b)"
    ))
});
static NAME_AFTER_KIND_RE: LazyLock<Pattern> =
    LazyLock::new(|| pat(&format!(r"^\s*(?P<name>{IDENT})")));
static INSTANCE_NAME_RE: LazyLock<Pattern> = LazyLock::new(|| {
    pat(&format!(
        r"^\s*(?:\(\s*priority\s*:=[^)]*\)\s*)?(?P<name>{IDENT})?\s*"
    ))
});
static EXTENDS_RE: LazyLock<Pattern> =
    LazyLock::new(|| pat(r"\bextends\s+(?P<bases>[^:=]*?)(?:\bwhere\b|:=|:|$)"));
static STRUCT_CTOR_RE: LazyLock<Pattern> =
    LazyLock::new(|| pat(&format!(r"^\s*(?P<name>{IDENT})\s*::\s*$")));
static FIELD_RE: LazyLock<Pattern> = LazyLock::new(|| {
    pat(&format!(
        r"^\s*\(?\s*(?P<names>{IDENT}(?:\s+{IDENT})*)\s*(?::(?!=)|:=)"
    ))
});
static WHITESPACE_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"\s+"));

/// Local names introduced in a declaration's text. Tree rules cover the parsed parts; these also
/// cover `ERROR` regions and tactic blocks.
static LOCAL_RES: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    vec![
        pat(&format!(r"\blet\s+(?:mut\s+|rec\s+)?(?P<names>{IDENT})")),
        pat(&format!(r"\bhave\s+(?P<names>{IDENT})\s*:")),
        pat(&format!(r"\bfor\s+(?P<names>{IDENT})\s+in\b")),
        pat(&format!(r"\(\s*(?P<names>{IDENT})\s*:=")),
        pat(
            r"\b(?:intro|intros|rintro|rename_i|next|case|obtain|rcases|cases'|induction')\s+(?P<names>[^\n:=]*)",
        ),
        pat(&format!(r"(?P<names>{IDENT})\s*←")),
    ]
});

const KEYWORDS: &[&str] = &[
    "fun", "let", "have", "show", "from", "by", "do", "then", "else", "if", "match", "with", "at",
    "in", "for", "return", "where", "deriving", "mut", "rec", "Type", "Sort", "Prop", "true",
    "false", "True", "False", "this", "_", "sorry", "calc", "suffices", "using",
];

fn is_keyword(name: &str) -> bool {
    KEYWORDS.contains(&name)
}

const LOCAL_BINDER_PARENTS: &[&str] = &["binders"];
const BINDER_TYPES: &[&str] = &[
    "explicit_binder",
    "implicit_binder",
    "inst_binder",
    "strict_implicit_binder",
];
const INTRO_TACTICS: &[&str] = &[
    "intro", "intros", "rintro", "obtain", "rcases", "rename_i", "next", "case",
];

/// `_IDENT_RE.fullmatch(text)` as a test.
fn is_ident(text: &str) -> bool {
    IDENT_RE.fullmatch(text).is_some()
}

/// Python's `seq[start:stop]` for indexes that may be negative or past the end.
fn py_slice<T>(items: &[T], start: i64, stop: i64) -> &[T] {
    let len = items.len() as i64;
    let clip = |i: i64| -> usize {
        let i = if i < 0 { (i + len).max(0) } else { i.min(len) };
        i as usize
    };
    let (a, b) = (clip(start), clip(stop));
    if a >= b {
        &items[0..0]
    } else {
        &items[a..b]
    }
}

// ----------------------------------------------------------------------
// Masking
// ----------------------------------------------------------------------

/// The source's `_Masked`: what `mask_source` gives.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Masked {
    /// The source with comments, strings and char literals blanked by spaces: the same lines and the
    /// same UTF-8 byte offsets as the source.
    pub text: String,
    /// `/-- -/` docstrings: (the line on which the block ends, from 0; the cleaned text), in file order.
    pub docstrings: Vec<(usize, String)>,
}

static RAW_STRING_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r#"r(#*)""#));
static MASK_START_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r#"--|/-|r#*"|"|'"#));
static BLOCK_TOKEN_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"/-|-/"));
static CHAR_RE: LazyLock<Pattern> = LazyLock::new(|| pat(r"'(?:\\[^']*|[^\\'\n])'"));

/// Every UTF-8 byte that is not `\n` becomes one space.
fn blank(text: &str) -> String {
    text.bytes()
        .map(|b| if b == b'\n' { '\n' } else { ' ' })
        .collect()
}

/// `mask_source(source)`. Blanks `--` comments, nested `/- -/` blocks, strings (`"..."` with
/// backslash escapes, raw `r#"..."#`) and char literals with spaces of the same UTF-8 length. A `'`
/// or an `r` right after a name character (`add_comm'`) is not a literal. Docstrings are kept aside.
/// Err: only the parse limit (it checks it in its loop); with no deadline it is always `Ok`.
pub fn mask_source(source: &str) -> AnalyzeResult<Masked> {
    let mut out = String::with_capacity(source.len());
    let mut docstrings = Vec::new();
    let n = source.len();
    let mut i = 0usize;
    // Newlines before `counted`, so line numbers stay linear.
    let (mut line, mut counted) = (0usize, 0usize);

    while i < n {
        parse_timeout::check()?;
        let Some(m) = MASK_START_RE.search_from(source, i) else {
            out.push_str(&source[i..]);
            break;
        };
        let (start, token) = (m.start(), m.as_str());
        out.push_str(&source[i..start]);
        let j;
        if token == "--" {
            j = source[start..].find('\n').map_or(n, |k| start + k);
        } else if token == "/-" {
            let mut depth = 1i64;
            let mut k = start + 2;
            while depth != 0 {
                parse_timeout::check()?;
                let Some(b) = BLOCK_TOKEN_RE.search_from(source, k) else {
                    k = n;
                    break;
                };
                depth += if b.as_str() == "/-" { 1 } else { -1 };
                k = b.end();
            }
            j = k;
            if source[start..].starts_with("/--") {
                line += source[counted..j].bytes().filter(|&b| b == b'\n').count();
                counted = j;
                docstrings.push((line, clean_docstring(&source[start..j])));
            }
        } else if token != "\"" && ident_before(source, start) {
            // `add_comm'` or `r"` after a name: not a literal.
            let c = source[start..].chars().next().unwrap_or(' ');
            out.push(c);
            i = start + c.len_utf8();
            continue;
        } else if token == "'" {
            match CHAR_RE.match_from(source, start) {
                None => {
                    out.push_str(token);
                    i = start + 1;
                    continue;
                }
                Some(c) => j = c.end(),
            }
        } else {
            j = string_end(source, start);
        }
        out.push_str(&blank(&source[start..j]));
        i = j;
    }
    Ok(Masked {
        text: out,
        docstrings,
    })
}

/// The character before byte `i` is a name character.
fn ident_before(source: &str, i: usize) -> bool {
    match source[..i].chars().next_back() {
        None => false,
        Some(c) => {
            let mut buf = [0u8; 4];
            py::text::is_alnum(c.encode_utf8(&mut buf)) || "_'!?»".contains(c)
        }
    }
}

/// The byte after the string literal that starts at byte `i` (or the end of the text).
fn string_end(source: &str, i: usize) -> usize {
    let n = source.len();
    let bytes = source.as_bytes();
    if bytes[i] == b'r' {
        let hashes = RAW_STRING_RE
            .match_from(source, i)
            .and_then(|m| m.group(1).map(str::len))
            .unwrap_or(0);
        let close = format!("\"{}", "#".repeat(hashes));
        let from = (i + 2 + hashes).min(n);
        return match source[from..].find(&close) {
            None => n,
            Some(k) => from + k + close.len(),
        };
    }
    let mut j = i + 1;
    while j < n {
        match bytes[j] {
            b'\\' => {
                // Skip the backslash and the next code point.
                j += 1 + source[j + 1..].chars().next().map_or(1, char::len_utf8);
            }
            b'"' => return j + 1,
            _ => j += 1,
        }
    }
    n
}

/// The text of a `/-- -/` block: the markers removed, every line stripped.
fn clean_docstring(block: &str) -> String {
    let body = if block.ends_with("-/") {
        if block.len() >= 5 {
            &block[3..block.len() - 2]
        } else {
            ""
        }
    } else {
        block.get(3..).unwrap_or("")
    };
    let lines: Vec<&str> = py::text::splitlines(py::text::strip(body), false)
        .into_iter()
        .map(py::text::strip)
        .collect();
    py::text::strip(&lines.join("\n")).to_string()
}

// ----------------------------------------------------------------------
// Header scanner
// ----------------------------------------------------------------------

/// How an `open` command exposes names: `open A` (All), `open scoped A` (Scoped: no ordinary
/// names), `open A (x y)` (Select), `open A hiding x` (Hiding), `open A renaming x → y` (Renaming).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LeanOpenMode {
    #[default]
    All,
    Scoped,
    Select,
    Hiding,
    Renaming,
}

impl LeanOpenMode {
    /// The source's text: "all", "scoped", "select", "hiding", "renaming".
    pub fn as_str(&self) -> &'static str {
        match self {
            LeanOpenMode::All => "all",
            LeanOpenMode::Scoped => "scoped",
            LeanOpenMode::Select => "select",
            LeanOpenMode::Hiding => "hiding",
            LeanOpenMode::Renaming => "renaming",
        }
    }
}

/// One namespace an `open` command opens, as it stands at its command. A frozen dataclass.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LeanOpen {
    /// The namespace as written, guillemets removed.
    pub namespace: String,
    /// The command's line.
    pub line: i64,
    /// The namespace in force at the command (dotted, "" at the root).
    pub context: String,
    /// Indexes (into `LeanFile::opens`) of the opens in force before this one, also the earlier
    /// opens of the same command.
    pub preceding: Vec<usize>,
    pub mode: LeanOpenMode,
    /// Select: the selected names; Hiding: the hidden names; else empty.
    pub names: Vec<String>,
    /// Renaming: (source name, new name) pairs; else empty.
    pub renames: Vec<(String, String)>,
}

/// `export A (x y)`. A frozen dataclass.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LeanExport {
    /// The namespace named after `export`, guillemets removed.
    pub namespace: String,
    pub names: Vec<String>,
    /// The namespace in force at the command: the exported names get it as prefix.
    pub destination: String,
    pub line: i64,
    /// The opens in force at the command (indexes into `LeanFile::opens`).
    pub opens: Vec<usize>,
}

/// One declaration of the header scan (the 14 fields of the dataclass, in its order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeanDecl {
    /// The fully qualified name: namespaces + name, `_root_.` removed, guillemets removed.
    pub fqn: String,
    /// The keyword, white space made one space.
    pub kind: String,
    /// The line of the first attribute line before the keyword line, else the keyword line.
    pub start: i64,
    pub keyword_line: i64,
    /// The last line, inclusive. -1 while the scan has not closed it; never -1 in a result.
    pub end: i64,
    /// Code points of white space before the keyword (or its attributes).
    pub indent: usize,
    pub private: bool,
    /// The prefixes of `fqn`, innermost first: `A.B.f` -> ["A.B", "A"].
    pub namespaces: Vec<String>,
    /// The opens in force (indexes into `LeanFile::opens`): the scopes' opens, then an `open .. in`.
    pub opens: Vec<usize>,
    pub protected: bool,
    /// The `variable` binder names in force.
    pub variables: BTreeSet<String>,
    /// The `/-- -/` docstring right before `start` (blank lines may be between), else "".
    pub docstring: String,
    /// Constructor and field FQNs of a structure, class or inductive type; else empty.
    pub aliases: Vec<String>,
    /// The names after `extends` of a structure or class.
    pub bases: Vec<String>,
}

/// What the header scan found in one file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LeanFile {
    pub declarations: Vec<LeanDecl>,
    /// Module names, guillemets removed, in file order.
    pub imports: Vec<String>,
    pub opens: Vec<LeanOpen>,
    pub exports: Vec<LeanExport>,
    /// (line, the dotted namespace now open), one per part of every `namespace A.B` command.
    pub namespaces: Vec<(i64, String)>,
}

/// Where a declaration stands: its namespaces (innermost first), the indexes of the `open` commands
/// in force, and its keyword line (from 0).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LeanScope {
    pub namespaces: Vec<String>,
    pub opens: Vec<usize>,
    pub line: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Namespace,
    Section,
    Mutual,
}

/// The source's `_Scope`.
#[derive(Debug, Clone)]
struct Scope {
    kind: ScopeKind,
    name: String,
    opens: Vec<usize>,
    variables: HashSet<String>,
}

impl Scope {
    fn new(kind: ScopeKind, name: impl Into<String>) -> Scope {
        Scope {
            kind,
            name: name.into(),
            opens: Vec::new(),
            variables: HashSet::new(),
        }
    }
}

pub(crate) fn qualify(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}.{name}")
    }
}

fn strip_guillemets(name: &str) -> String {
    name.replace(['«', '»'], "")
}

static TOKEN_RE: LazyLock<Pattern> = LazyLock::new(|| pat(&format!(r"{IDENT}|:=|=>|->|[^\s]")));

/// The closing token of an opening delimiter.
fn closer(token: &str) -> Option<&'static str> {
    match token {
        "(" => Some(")"),
        "{" => Some("}"),
        "⦃" => Some("⦄"),
        "[" => Some("]"),
        _ => None,
    }
}

fn tokens(text: &str) -> Vec<String> {
    TOKEN_RE
        .finditer(text)
        .iter()
        .map(|m| m.as_str().to_string())
        .collect()
}

/// Index after a balanced group, or the end of an incomplete group.
fn group_end(tokens: &[String], start: usize) -> usize {
    let mut stack: Vec<&'static str> = closer(&tokens[start]).into_iter().collect();
    for (i, token) in tokens.iter().enumerate().skip(start + 1) {
        if let Some(close) = closer(token) {
            stack.push(close);
        } else if stack.last() == Some(&token.as_str()) {
            stack.pop();
            if stack.is_empty() {
                return i + 1;
            }
        }
    }
    tokens.len()
}

/// Read binder names, never identifiers in their types or defaults.
fn binder_names(tokens: &[String]) -> AnalyzeResult<HashSet<String>> {
    parse_timeout::frame(|| {
        let mut names = HashSet::new();
        let mut i = 0;
        while i < tokens.len() {
            parse_timeout::check()?;
            let token = tokens[i].as_str();
            if matches!(
                token,
                ":" | ":=" | "=>" | "," | "where" | "extends" | "deriving" | "|"
            ) {
                break;
            }
            if closer(token).is_some() {
                let end = group_end(tokens, i);
                let body = py_slice(tokens, i as i64 + 1, end as i64 - 1);
                // `[Class α]` binds an anonymous instance, not `Class` or `α`.
                if token != "[" || (body.len() > 1 && is_ident(&body[0]) && body[1] == ":") {
                    names.extend(binder_names(body)?);
                }
                i = end;
                continue;
            }
            if is_ident(token) && !token.contains('.') {
                names.insert(strip_guillemets(token));
            }
            i += 1;
        }
        names.retain(|n| !is_keyword(n));
        Ok(names)
    })
}

/// What `_parse_open` reads of one opening; the line, context and preceding ids are added by the
/// caller at the time the opening is recorded.
struct ParsedOpen {
    namespace: String,
    mode: LeanOpenMode,
    names: Vec<String>,
    renames: Vec<(String, String)>,
}

fn parse_open(body: &str) -> Vec<ParsedOpen> {
    let mut tokens = tokens(body);
    let mut mode = LeanOpenMode::All;
    if tokens.first().map(String::as_str) == Some("scoped") {
        tokens.remove(0);
        mode = LeanOpenMode::Scoped;
    }
    if tokens.is_empty() || !is_ident(&tokens[0]) {
        return Vec::new();
    }
    if tokens.len() > 1 && matches!(tokens[1].as_str(), "(" | "hiding" | "renaming") {
        let namespace = strip_guillemets(&tokens[0]);
        let mut names = Vec::new();
        let mut renames = Vec::new();
        match tokens[1].as_str() {
            "(" => {
                mode = LeanOpenMode::Select;
                if tokens.last().map(String::as_str) != Some(")") {
                    return Vec::new();
                }
                names = py_slice(&tokens, 2, -1)
                    .iter()
                    .filter(|t| is_ident(t))
                    .map(|t| strip_guillemets(t))
                    .collect();
            }
            "hiding" => {
                mode = LeanOpenMode::Hiding;
                names = tokens[2..]
                    .iter()
                    .filter(|t| is_ident(t))
                    .map(|t| strip_guillemets(t))
                    .collect();
            }
            _ => {
                mode = LeanOpenMode::Renaming;
                let mut rest = &tokens[2..];
                while !rest.is_empty() {
                    if rest.len() < 3
                        || !is_ident(&rest[0])
                        || !matches!(rest[1].as_str(), "→" | "->")
                        || !is_ident(&rest[2])
                    {
                        return Vec::new();
                    }
                    renames.push((strip_guillemets(&rest[0]), strip_guillemets(&rest[2])));
                    rest = &rest[3..];
                    if !rest.is_empty() {
                        if rest[0] != "," {
                            return Vec::new();
                        }
                        rest = &rest[1..];
                    }
                }
            }
        }
        return vec![ParsedOpen {
            namespace,
            mode,
            names,
            renames,
        }];
    }
    if tokens.iter().any(|t| !is_ident(t)) {
        return Vec::new();
    }
    tokens
        .iter()
        .map(|t| ParsedOpen {
            namespace: strip_guillemets(t),
            mode,
            names: Vec::new(),
            renames: Vec::new(),
        })
        .collect()
}

/// `scan_headers(masked)`: the declarations and the imports of the header scan.
/// Err: the parse limit; `RecursionError` for binder brackets nested deeper than Python's limit.
pub fn scan_headers(masked: &Masked) -> AnalyzeResult<(Vec<LeanDecl>, Vec<String>)> {
    parse_timeout::frame(|| {
        let scanned = scan_file(masked)?;
        Ok((scanned.declarations, scanned.imports))
    })
}

/// The state of `_scan_file`: its local variables and nested functions.
struct Scanner<'a> {
    lines: Vec<&'a str>,
    /// End line -> docstring; a later docstring with the same end line wins.
    docs: HashMap<usize, String>,
    scanned: LeanFile,
    stack: Vec<Scope>,
    root_scope: Scope,
}

impl<'a> Scanner<'a> {
    fn namespace(&self) -> String {
        self.stack
            .iter()
            .filter(|s| s.kind == ScopeKind::Namespace)
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join(".")
    }

    fn active_opens(&self) -> Vec<usize> {
        let mut opens = self.root_scope.opens.clone();
        for scope in &self.stack {
            opens.extend_from_slice(&scope.opens);
        }
        opens
    }

    /// The innermost scope, or the root scope.
    fn top_mut(&mut self) -> &mut Scope {
        match self.stack.last_mut() {
            Some(scope) => scope,
            None => &mut self.root_scope,
        }
    }

    fn add_decl(&mut self, m: &re::Match<'_>, idx: usize, start: usize, extra_opens: &[usize]) {
        if let Some(mut decl) = decl_from_match(m, idx, start, &self.namespace(), extra_opens) {
            let mut opens = self.active_opens();
            opens.extend_from_slice(&decl.opens);
            decl.opens = opens;
            let mut variables: BTreeSet<String> =
                self.root_scope.variables.iter().cloned().collect();
            for scope in &self.stack {
                variables.extend(scope.variables.iter().cloned());
            }
            decl.variables = variables;
            decl.docstring = docstring_before(&self.docs, &self.lines, start);
            self.scanned.declarations.push(decl);
        }
    }

    /// The last line of the open declaration: the line before `line_idx`, trailing blank lines left out.
    fn close_last_at(&mut self, line_idx: i64) {
        let lines = &self.lines;
        if let Some(last) = self.scanned.declarations.last_mut() {
            let mut end = line_idx - 1;
            while end > last.keyword_line && line_is_blank(lines, end) {
                end -= 1;
            }
            last.end = end;
        }
    }

    fn close_previous(&mut self, line_idx: usize, indent: usize) {
        if let Some(last) = self.scanned.declarations.last() {
            if last.end < 0 && indent <= last.indent {
                self.close_last_at(line_idx as i64);
            }
        }
    }

    fn close_scope(&mut self, name: Option<&str>) {
        if self.stack.is_empty() {
            LOGGER.warning(&format!("Unmatched Lean end {}", name.unwrap_or("")));
            return;
        }
        match name {
            None => {
                if self.stack.last().is_some_and(|s| s.name.is_empty()) {
                    self.stack.pop();
                    return;
                }
            }
            Some(name) => {
                let stripped = strip_guillemets(name);
                let parts: Vec<&str> = stripped.split('.').collect();
                let kind = self.stack[self.stack.len() - 1].kind;
                if self.stack.len() >= parts.len() {
                    let tail = &self.stack[self.stack.len() - parts.len()..];
                    if tail.iter().all(|s| s.kind == kind)
                        && tail
                            .iter()
                            .map(|s| s.name.as_str())
                            .eq(parts.iter().copied())
                    {
                        let keep = self.stack.len() - parts.len();
                        self.stack.truncate(keep);
                        return;
                    }
                }
            }
        }
        LOGGER.warning(&format!(
            "Mismatched Lean end {}; retaining scope",
            name.unwrap_or("")
        ));
    }

    /// One command (with its continuation lines). Returns the opens of a pending `open .. in` that
    /// apply to the next command.
    fn process_command(
        &mut self,
        command: &str,
        idx: usize,
        start: usize,
        indent: usize,
        temporary_opens: Vec<usize>,
    ) -> AnalyzeResult<Vec<usize>> {
        parse_timeout::frame(|| {
            let mut temporary_opens = temporary_opens;
            let mut command = command.to_string();
            // Peel right-associative `open ... in` wrappers without changing the spelling of the
            // inner command (attributes and quoted names included).
            let mut temporary = !temporary_opens.is_empty();
            while let Some(m) = OPEN_RE.match_(&command) {
                parse_timeout::check()?;
                let body = m.name("body").unwrap_or("");
                let in_token = TOKEN_RE
                    .finditer(body)
                    .into_iter()
                    .find(|t| t.as_str() == "in")
                    .map(|t| (t.start(), t.end()));
                let opening_text = match in_token {
                    Some((s, _)) => &body[..s],
                    None => body,
                };
                let mut preceding = self.active_opens();
                preceding.extend_from_slice(&temporary_opens);
                let context = self.namespace();
                let mut opening_ids = Vec::new();
                for opening in parse_open(opening_text) {
                    let opening_id = self.scanned.opens.len();
                    self.scanned.opens.push(LeanOpen {
                        namespace: opening.namespace,
                        line: idx as i64,
                        context: context.clone(),
                        preceding: preceding.clone(),
                        mode: opening.mode,
                        names: opening.names,
                        renames: opening.renames,
                    });
                    opening_ids.push(opening_id);
                    preceding.push(opening_id);
                }
                let Some((_, in_end)) = in_token else {
                    if !temporary {
                        self.top_mut().opens.extend(opening_ids);
                    }
                    return Ok(Vec::new());
                };
                temporary = true;
                temporary_opens.extend(opening_ids);
                let inner = format!("{}{}", " ".repeat(indent), py::text::strip(&body[in_end..]));
                command = inner;
                if py::text::strip(&command).is_empty() {
                    return Ok(temporary_opens);
                }
            }

            if let Some(m) = DECL_RE.match_(&command) {
                self.add_decl(&m, idx, start, &temporary_opens);
            } else if let Some(m) = IMPORT_RE.match_(&command) {
                let mods = m.name("mods").unwrap_or("");
                for x in IDENT_RE.finditer(mods) {
                    self.scanned.imports.push(strip_guillemets(x.as_str()));
                }
            } else if let Some(m) = NAMESPACE_RE.match_(&command) {
                for name in strip_guillemets(m.name("name").unwrap_or("")).split('.') {
                    self.stack.push(Scope::new(ScopeKind::Namespace, name));
                    let ns = self.namespace();
                    self.scanned.namespaces.push((idx as i64, ns));
                }
                self.top_mut().opens.extend_from_slice(&temporary_opens);
            } else if MUTUAL_RE.match_(&command).is_some() {
                let mut scope = Scope::new(ScopeKind::Mutual, "");
                scope.opens = temporary_opens.clone();
                self.stack.push(scope);
            } else if let Some(m) = END_RE.match_(&command) {
                self.close_scope(m.name("name"));
            } else if let Some(m) = SECTION_RE.match_(&command) {
                for name in m.name("name").unwrap_or("").split('.') {
                    self.stack
                        .push(Scope::new(ScopeKind::Section, strip_guillemets(name)));
                }
                self.top_mut().opens.extend_from_slice(&temporary_opens);
            } else if let Some(m) = VARIABLE_RE.match_(&command) {
                if !temporary {
                    let names = binder_names(&tokens(m.name("body").unwrap_or("")))?;
                    self.top_mut().variables.extend(names);
                }
            } else if let Some(m) = EXPORT_RE.match_(&command) {
                let tokens = tokens(m.name("body").unwrap_or(""));
                if tokens.len() >= 3
                    && is_ident(&tokens[0])
                    && tokens[1] == "("
                    && tokens[tokens.len() - 1] == ")"
                    && tokens[2..tokens.len() - 1].iter().all(|t| is_ident(t))
                {
                    let mut opens = self.active_opens();
                    opens.extend_from_slice(&temporary_opens);
                    let export = LeanExport {
                        namespace: strip_guillemets(&tokens[0]),
                        names: tokens[2..tokens.len() - 1]
                            .iter()
                            .map(|t| strip_guillemets(t))
                            .collect(),
                        destination: self.namespace(),
                        line: idx as i64,
                        opens,
                    };
                    self.scanned.exports.push(export);
                }
            }
            Ok(Vec::new())
        })
    }
}

/// `not lines[i].strip()` for an index the caller knows to be in range (else the line counts as blank).
fn line_is_blank(lines: &[&str], i: i64) -> bool {
    usize::try_from(i)
        .ok()
        .and_then(|i| lines.get(i))
        .is_none_or(|line| py::text::strip(line).is_empty())
}

/// `len(line) - len(line.lstrip())` in code points.
fn indent_of(line: &str) -> usize {
    py::text::char_len(line) - py::text::char_len(py::text::lstrip(line))
}

fn scan_file(masked: &Masked) -> AnalyzeResult<LeanFile> {
    parse_timeout::frame(|| {
        let lines: Vec<&str> = masked.text.split('\n').collect();
        let docs: HashMap<usize, String> = masked.docstrings.iter().cloned().collect();
        let mut sc = Scanner {
            lines: lines.clone(),
            docs,
            scanned: LeanFile::default(),
            stack: Vec::new(),
            root_scope: Scope::new(ScopeKind::Section, ""),
        };
        let mut pending_open_in: Vec<usize> = Vec::new();
        let mut attr_start: Option<usize> = None;
        let mut consumed_until: i64 = -1;

        for (idx, &line) in lines.iter().enumerate() {
            parse_timeout::check()?;
            if idx as i64 <= consumed_until || py::text::strip(line).is_empty() {
                continue;
            }
            let indent = indent_of(line);
            if let Some(last) = sc.scanned.declarations.last() {
                if last.end < 0 && indent > last.indent {
                    continue;
                }
            }
            let decl_m = DECL_RE.match_(line);
            if decl_m.is_none() && COMMAND_RE.match_(line).is_none() {
                continue;
            }
            sc.close_previous(idx, indent);
            if ATTR_ONLY_RE.match_(line).is_some() {
                if attr_start.is_none() {
                    attr_start = Some(idx);
                }
                continue;
            }
            let start = attr_start.take().unwrap_or(idx);
            if let Some(m) = decl_m {
                let pending = std::mem::take(&mut pending_open_in);
                sc.add_decl(&m, idx, start, &pending);
                continue;
            }

            // Gather indented continuations of directives, excluding a following command.
            let mut command = line.to_string();
            if OPEN_RE.match_(line).is_some()
                || EXPORT_RE.match_(line).is_some()
                || VARIABLE_RE.match_(line).is_some()
            {
                let mut end = idx + 1;
                while end < lines.len() {
                    parse_timeout::check()?;
                    let continuation = lines[end];
                    if !py::text::strip(continuation).is_empty()
                        && (indent_of(continuation) <= indent
                            || DECL_RE.match_(continuation).is_some()
                            || COMMAND_RE.match_(continuation).is_some())
                    {
                        break;
                    }
                    command.push(' ');
                    command.push_str(py::text::strip(continuation));
                    consumed_until = end as i64;
                    end += 1;
                }
            }

            let pending = std::mem::take(&mut pending_open_in);
            pending_open_in = sc.process_command(&command, idx, start, indent, pending)?;
        }

        if sc.scanned.declarations.last().is_some_and(|d| d.end < 0) {
            sc.close_last_at(lines.len() as i64);
        }
        for decl in &mut sc.scanned.declarations {
            if matches!(
                decl.kind.as_str(),
                "structure" | "class" | "inductive" | "class inductive"
            ) {
                decl.aliases = member_aliases(decl, &lines);
            }
        }
        Ok(sc.scanned)
    })
}

fn decl_from_match(
    m: &re::Match<'_>,
    idx: usize,
    start: usize,
    ns: &str,
    open_in: &[usize],
) -> Option<LeanDecl> {
    let kind = WHITESPACE_RE.sub(" ", m.name("kind").unwrap_or(""), 0);
    let rest = m.name("rest").unwrap_or("");
    let name: String = if kind == "example" {
        return None;
    } else if kind == "instance" {
        let found = INSTANCE_NAME_RE
            .match_(rest)
            .and_then(|nm| nm.name("name"))
            .filter(|name| !is_keyword(name));
        match found {
            Some(name) => name.to_string(),
            None => format!("instance_L{}", idx + 1),
        }
    } else {
        NAME_AFTER_KIND_RE
            .match_(rest)
            .and_then(|nm| nm.name("name"))?
            .to_string()
    };
    if name.is_empty() {
        // `example` and unnamed forms still end the previous declaration.
        return None;
    }
    let name = strip_guillemets(&name);
    let fqn = match name.strip_prefix("_root_.") {
        Some(rest) => rest.to_string(),
        None => qualify(ns, &name),
    };
    let parts: Vec<&str> = fqn.split('.').collect();
    let namespaces = (1..parts.len())
        .rev()
        .map(|k| parts[..k].join("."))
        .collect();
    let mut bases = Vec::new();
    if kind == "structure" || kind == "class" {
        if let Some(em) = EXTENDS_RE.search(rest) {
            bases = IDENT_RE
                .finditer(em.name("bases").unwrap_or(""))
                .iter()
                .map(|b| strip_guillemets(b.as_str()))
                .collect();
        }
    }
    let mods = py::text::split_whitespace(m.name("mods").unwrap_or(""));
    Some(LeanDecl {
        fqn,
        kind,
        start: start as i64,
        keyword_line: idx as i64,
        end: -1,
        indent: py::text::char_len(m.name("indent").unwrap_or("")),
        private: mods.contains(&"private"),
        namespaces,
        opens: open_in.to_vec(),
        protected: mods.contains(&"protected"),
        variables: BTreeSet::new(),
        docstring: String::new(),
        aliases: Vec::new(),
        bases,
    })
}

fn docstring_before(docs: &HashMap<usize, String>, lines: &[&str], start: usize) -> String {
    let mut line = start as i64 - 1;
    while line >= 0 && line_is_blank(lines, line) {
        if let Some(doc) = docs.get(&(line as usize)) {
            return doc.clone();
        }
        line -= 1;
    }
    if line >= 0 {
        docs.get(&(line as usize)).cloned().unwrap_or_default()
    } else {
        String::new()
    }
}

fn member_aliases(decl: &LeanDecl, lines: &[&str]) -> Vec<String> {
    let mut aliases = Vec::new();
    let body = py_slice(lines, decl.keyword_line + 1, decl.end + 1);
    let header = usize::try_from(decl.keyword_line)
        .ok()
        .and_then(|i| lines.get(i))
        .copied()
        .unwrap_or("");
    if decl.kind == "inductive" || decl.kind == "class inductive" {
        // `header.split(" where", 1)[-1]`
        let first = header
            .split_once(" where")
            .map_or(header, |(_, after)| after);
        for line in std::iter::once(first).chain(body.iter().copied()) {
            for chunk in line.split('|').skip(1) {
                if let Some(m) = IDENT_RE.match_(py::text::strip(chunk)) {
                    aliases.push(qualify(&decl.fqn, &strip_guillemets(m.as_str())));
                }
            }
        }
        return aliases;
    }
    let mut ctor = "mk".to_string();
    if header.contains(" where") || py::text::rstrip(header).ends_with("where") {
        for &line in body {
            if py::text::strip(line).starts_with("deriving") {
                break;
            }
            if let Some(m) = STRUCT_CTOR_RE.match_(line) {
                ctor = strip_guillemets(m.name("name").unwrap_or(""));
            } else if let Some(m) = FIELD_RE.match_(line) {
                for name in py::text::split_whitespace(m.name("names").unwrap_or("")) {
                    aliases.push(qualify(&decl.fqn, &strip_guillemets(name)));
                }
            }
        }
    }
    aliases.push(qualify(&decl.fqn, &ctor));
    aliases
}

// ----------------------------------------------------------------------
// References
// ----------------------------------------------------------------------

/// What the tree walk finds: references as (line, name), locals as (line, simple name).
struct TreeNames {
    refs: Vec<(i64, String)>,
    locals: Vec<(i64, String)>,
}

/// The state of `_collect_tree_names`.
struct TreeWalk<'m> {
    masked_bytes: &'m [u8],
    line_starts: Vec<usize>,
    /// Ids of identifier nodes that are not references.
    skip: HashSet<usize>,
    names: TreeNames,
}

impl<'m> TreeWalk<'m> {
    fn mark_local(&mut self, node: ts::Node<'_>) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            for ident in identifiers(node)? {
                self.skip.insert(ident.id());
                let text = ident.decode_replace();
                if !text.contains('.') {
                    self.names
                        .locals
                        .push((ident.start_point().row as i64, text));
                }
            }
            Ok(())
        })
    }

    fn tokens_in(&mut self, start: usize, end: usize) -> AnalyzeResult<()> {
        if end <= start {
            return Ok(());
        }
        let len = self.masked_bytes.len();
        let bytes = &self.masked_bytes[start.min(len)..end.min(len).max(start.min(len))];
        let chunk = py::text::decode_utf8(bytes, py::text::Errors::Replace)?;
        let base_line = self.line_starts.partition_point(|&s| s <= start) as i64 - 1;
        for m in IDENT_RE.finditer(&chunk) {
            parse_timeout::check()?;
            let newlines = chunk[..m.start()].bytes().filter(|&b| b == b'\n').count() as i64;
            self.names
                .refs
                .push((base_line + newlines, m.as_str().to_string()));
        }
        Ok(())
    }
}

fn collect_tree_names(root: ts::Node<'_>, masked_bytes: &[u8]) -> AnalyzeResult<TreeNames> {
    parse_timeout::frame(|| {
        let mut line_starts = vec![0usize];
        line_starts.extend(
            masked_bytes
                .iter()
                .enumerate()
                .filter(|(_, &b)| b == b'\n')
                .map(|(i, _)| i + 1),
        );
        let mut walk = TreeWalk {
            masked_bytes,
            line_starts,
            skip: HashSet::new(),
            names: TreeNames {
                refs: Vec::new(),
                locals: Vec::new(),
            },
        };

        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            parse_timeout::check()?;
            let t = node.kind();
            let children = node.children();
            if LOCAL_BINDER_PARENTS.contains(&t) {
                for &child in &children {
                    if child.kind() == "identifier" {
                        walk.mark_local(child)?;
                    }
                }
            } else if BINDER_TYPES.contains(&t) {
                for &child in &children {
                    if child.kind() == ":" {
                        break;
                    }
                    if child.kind() == "identifier" {
                        walk.mark_local(child)?;
                    }
                }
            } else if t == "let" || t == "have" {
                for &child in children.iter().skip(1) {
                    if child.kind() == "identifier" {
                        walk.mark_local(child)?;
                        break;
                    }
                    if matches!(child.kind(), ":=" | ":" | "←") {
                        break;
                    }
                }
            } else if t == "match_alt" {
                for &child in &children {
                    if child.kind() == "=>" {
                        break;
                    }
                    for ident in identifiers(child)? {
                        if !ident.decode_replace().contains('.') {
                            walk.mark_local(ident)?;
                        }
                    }
                }
            } else if t == "struct_field" || t == "field" {
                for &child in &children {
                    if matches!(child.kind(), ":=" | ":") {
                        break;
                    }
                    if child.kind() == "identifier" {
                        walk.skip.insert(child.id());
                    }
                }
            } else if t == "app" && children.first().is_some_and(|c| c.kind() == "identifier") {
                if INTRO_TACTICS.contains(&children[0].decode_replace().as_str()) {
                    for &child in children.iter().skip(1) {
                        walk.mark_local(child)?;
                    }
                }
            } else if t == "ERROR" {
                let mut covered = 0usize;
                for child in &children {
                    if child.start_byte() > covered {
                        walk.tokens_in(covered.max(node.start_byte()), child.start_byte())?;
                    }
                    covered = covered.max(child.end_byte());
                }
                if covered < node.end_byte() {
                    walk.tokens_in(covered.max(node.start_byte()), node.end_byte())?;
                }
            }
            if t == "identifier" && !walk.skip.contains(&node.id()) {
                walk.names
                    .refs
                    .push((node.start_point().row as i64, node.decode_replace()));
            }
            stack.extend(children.into_iter().rev());
        }
        Ok(walk.names)
    })
}

/// The identifier nodes under `node` (itself when it is one), in tree order.
fn identifiers<'t>(node: ts::Node<'t>) -> AnalyzeResult<Vec<ts::Node<'t>>> {
    let mut out = Vec::new();
    collect_identifiers(node, &mut out)?;
    Ok(out)
}

fn collect_identifiers<'t>(node: ts::Node<'t>, out: &mut Vec<ts::Node<'t>>) -> AnalyzeResult<()> {
    parse_timeout::frame(|| {
        if node.kind() == "identifier" {
            out.push(node);
            return Ok(());
        }
        for child in node.children() {
            collect_identifiers(child, out)?;
        }
        Ok(())
    })
}

const DECLARATION_KINDS: &[&str] = &[
    "def",
    "theorem",
    "lemma",
    "abbrev",
    "instance",
    "structure",
    "class",
    "inductive",
    "axiom",
    "opaque",
];

fn text_locals(text: &str) -> AnalyzeResult<HashSet<String>> {
    parse_timeout::frame(|| {
        let mut names = HashSet::new();
        let tokens = tokens(text);
        for (start, token) in tokens.iter().enumerate() {
            parse_timeout::check()?;
            if DECLARATION_KINDS.contains(&token.as_str()) {
                let mut binder_start = start + 1;
                if token == "class"
                    && tokens.get(binder_start).map(String::as_str) == Some("inductive")
                {
                    binder_start += 1;
                }
                if binder_start < tokens.len() && is_ident(&tokens[binder_start]) {
                    binder_start += 1; // the declaration name, if present
                }
                names.extend(binder_names(tokens.get(binder_start..).unwrap_or(&[]))?);
                break;
            }
        }
        for (start, token) in tokens.iter().enumerate() {
            parse_timeout::check()?;
            if !matches!(token.as_str(), "fun" | "λ" | "∀" | "∃" | "Σ" | "Π") {
                continue;
            }
            let mut end = start + 1;
            let terminator = if token == "fun" || token == "λ" {
                "=>"
            } else {
                ","
            };
            while end < tokens.len() {
                parse_timeout::check()?;
                if tokens[end] == terminator {
                    names.extend(binder_names(&tokens[start + 1..end])?);
                    break;
                }
                if closer(&tokens[end]).is_some() {
                    end = group_end(&tokens, end);
                } else {
                    end += 1;
                }
            }
        }
        for regex in LOCAL_RES.iter() {
            for m in regex.finditer(text) {
                parse_timeout::check()?;
                for ident in IDENT_RE.finditer(m.name("names").unwrap_or("")) {
                    if !ident.as_str().contains('.') {
                        names.insert(ident.as_str().to_string());
                    }
                }
            }
        }
        names.retain(|n| !is_keyword(n));
        Ok(names)
    })
}

/// `normalize_reference(name)`: strips leading `@`, guillemets and trailing numeric parts (Python's
/// `str.isdigit`, so `x.₀` is `x`); `None` for an empty name, a name starting with `.`, and a name
/// whose first part is a keyword. `"@Foo.1.2"` -> `Some("Foo")`, `"«a b».c"` -> `Some("a b.c")`.
pub fn normalize_reference(name: &str) -> Option<String> {
    let name = py::text::lstrip_chars(name, "@");
    if name.is_empty() || name.starts_with('.') {
        return None;
    }
    let stripped = strip_guillemets(name);
    let mut parts: Vec<&str> = stripped.split('.').filter(|p| !p.is_empty()).collect();
    while parts.last().is_some_and(|p| py::text::is_digit(p)) {
        parts.pop();
    }
    if parts.first().is_none_or(|p| is_keyword(p)) {
        return None;
    }
    Some(parts.join("."))
}

// ----------------------------------------------------------------------
// Analyzer
// ----------------------------------------------------------------------

/// The analyzer of one Lean file. `new` does the analysis. A skipped file
/// (`is_skipped_lean_file(relative_path)`) gives empty values. An exception in the analysis is logged
/// and what was set before stays (`scan` may be filled and `nodes` only in part): the only `Err` is
/// the parse limit.
pub struct TreeSitterLeanAnalyzer {
    /// One node per declaration with a new fqn, in file order.
    pub nodes: Vec<Node>,
    /// (caller id, normalized name) once each, in the order the references were found.
    pub call_relationships: Vec<CallRelationship>,
    pub relative_path: String,
    pub scan: LeanFile,
    /// Node id -> its scope, in the order of the nodes.
    pub scopes: IndexMap<String, LeanScope>,
    /// The full name of a constructor or a field -> the id of its structure or inductive type.
    pub aliases: IndexMap<String, String>,
    pub private_ids: BTreeSet<String>,
    pub protected_ids: BTreeSet<String>,
    /// `str(Path(file_path))`.
    file_path: String,
    content: String,
}

impl TreeSitterLeanAnalyzer {
    /// `TreeSitterLeanAnalyzer(file_path, content, repo_path)`. `repo_path` `None` and `Some("")`
    /// mean no repository.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        parse_timeout::frame(|| {
            let file_path = py::path::pure(file_path);
            let repo_path = repo_path.unwrap_or("");
            let relative = if repo_path.is_empty() {
                file_path.clone()
            } else {
                py::path::relpath(&file_path, Some(repo_path))
            };
            let relative_path =
                py::path::as_posix(&py::path::from_text(&py::path::pure(&relative)));
            let mut this = TreeSitterLeanAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                relative_path,
                scan: LeanFile::default(),
                scopes: IndexMap::new(),
                aliases: IndexMap::new(),
                private_ids: BTreeSet::new(),
                protected_ids: BTreeSet::new(),
                file_path,
                content: content.to_string(),
            };
            if is_skipped_lean_file(&this.relative_path) {
                return Ok(this);
            }
            // A broken file must not abort the sweep.
            match except_exception(this.analyze())? {
                Ok(()) => {}
                Err(e) => LOGGER.error(&format!(
                    "Error parsing Lean file {}: {}",
                    this.file_path, e
                )),
            }
            Ok(this)
        })
    }

    fn component_id(&self, fqn: &str) -> String {
        format!("{}::{}", self.relative_path, fqn)
    }

    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let masked = mask_source(&self.content)?;
            self.scan = scan_file(&masked)?;
            let decls = self.scan.declarations.clone();
            let content = std::mem::take(&mut self.content);
            let result = self.analyze_decls(&decls, &content, &masked);
            self.content = content;
            result
        })
    }

    fn analyze_decls(
        &mut self,
        decls: &[LeanDecl],
        content: &str,
        masked: &Masked,
    ) -> AnalyzeResult<()> {
        let source_lines: Vec<&str> = content.split('\n').collect();
        let mut by_fqn: HashSet<&str> = HashSet::new();
        // (declaration, index of its node in `self.nodes`)
        let mut owners: Vec<(&LeanDecl, usize)> = Vec::new();
        for decl in decls {
            parse_timeout::check()?;
            if by_fqn.contains(decl.fqn.as_str()) {
                continue;
            }
            let node_index = self.add_node(decl, &source_lines);
            by_fqn.insert(&decl.fqn);
            owners.push((decl, node_index));
            let node_id = self.nodes[node_index].id.clone();
            for alias in &decl.aliases {
                self.aliases
                    .entry(alias.clone())
                    .or_insert_with(|| node_id.clone());
            }
        }
        if owners.is_empty() {
            return Ok(());
        }

        let mut parser = get_pack_parser("lean")?;
        let tree = parser.parse(content.as_bytes())?;
        let masked_bytes = masked.text.as_bytes();
        let TreeNames {
            refs,
            locals: tree_locals,
        } = collect_tree_names(tree.root_node(), masked_bytes)?;
        // line -> index into `owners`; the first owner of a line wins.
        let mut line_owner: HashMap<i64, usize> = HashMap::new();
        for (k, (decl, _)) in owners.iter().enumerate() {
            parse_timeout::check()?;
            for line in decl.keyword_line..decl.end + 1 {
                line_owner.entry(line).or_insert(k);
            }
        }

        let mut locals_by_decl: Vec<HashSet<String>> = Vec::with_capacity(owners.len());
        let masked_lines: Vec<&str> = masked.text.split('\n').collect();
        for (decl, _) in &owners {
            let text = py_slice(&masked_lines, decl.keyword_line, decl.end + 1).join("\n");
            let mut names = text_locals(&text)?;
            names.extend(decl.variables.iter().cloned());
            locals_by_decl.push(names);
        }
        for (line, name) in tree_locals {
            parse_timeout::check()?;
            if let Some(&k) = line_owner.get(&line) {
                locals_by_decl[k].insert(name);
            }
        }

        let mut seen: HashSet<(String, String)> = HashSet::new();
        for (line, raw) in refs {
            parse_timeout::check()?;
            let Some(&k) = line_owner.get(&line) else {
                continue;
            };
            let (decl, node_index) = owners[k];
            let Some(name) = normalize_reference(&raw) else {
                continue;
            };
            let first = name.split('.').next().unwrap_or("");
            if locals_by_decl[k].contains(first) {
                continue;
            }
            if line == decl.keyword_line && Some(name.as_str()) == decl.fqn.split('.').next_back() {
                continue; // the declaration's own name
            }
            let node_id = self.nodes[node_index].id.clone();
            let key = (node_id, name);
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key.clone());
            let (caller, callee) = key;
            self.call_relationships.push(CallRelationship {
                call_line: Some(line + 1),
                is_resolved: false,
                ..CallRelationship::new(caller, callee)
            });
        }
        Ok(())
    }

    /// Makes the node of `decl`; gives its index in `self.nodes`.
    fn add_node(&mut self, decl: &LeanDecl, source_lines: &[&str]) -> usize {
        let component_id = self.component_id(&decl.fqn);
        let component_type = COMPONENT_TYPES
            .get(decl.kind.as_str())
            .copied()
            .unwrap_or("function");
        let node_type = if decl.kind == "lemma" {
            "theorem"
        } else {
            decl.kind.as_str()
        };
        let node = Node {
            source_code: Some(py_slice(source_lines, decl.start, decl.end + 1).join("\n")),
            start_line: decl.start + 1,
            end_line: decl.end + 1,
            has_docstring: !decl.docstring.is_empty(),
            docstring: decl.docstring.clone(),
            node_type: Some(node_type.to_string()),
            base_classes: if decl.bases.is_empty() {
                None
            } else {
                Some(decl.bases.clone())
            },
            display_name: Some(format!("{} {}", node_type, decl.fqn)),
            component_id: Some(component_id.clone()),
            language: Some("lean".to_string()),
            qualified_name: Some(decl.fqn.clone()),
            ..Node::new(
                component_id.clone(),
                decl.fqn.clone(),
                component_type,
                self.file_path.clone(),
                self.relative_path.clone(),
            )
        };
        self.nodes.push(node);
        self.scopes.insert(
            component_id.clone(),
            LeanScope {
                namespaces: decl.namespaces.clone(),
                opens: decl.opens.clone(),
                line: decl.keyword_line,
            },
        );
        if decl.private {
            self.private_ids.insert(component_id.clone());
        }
        if decl.protected {
            self.protected_ids.insert(component_id);
        }
        self.nodes.len() - 1
    }
}

/// `analyze_lean_file(file_path, content, repo_path)`: builds the analyzer and gives its two lists.
/// Same results and errors as `TreeSitterLeanAnalyzer::new`.
pub fn analyze_lean_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterLeanAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_reference() {
        let cases: [(&str, Option<&str>); 9] = [
            ("Foo.bar", Some("Foo.bar")),
            ("@Foo.bar", Some("Foo.bar")),
            ("«weird name».x", Some("weird name.x")),
            ("p.1", Some("p")),
            (".dot", None),
            ("fun", None),
            ("@Foo.1.2", Some("Foo")),
            ("x.₀", Some("x")),
            ("", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(normalize_reference(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn test_string_and_docstring_helpers() {
        // A backslash skips the next code point, whatever its UTF-8 length.
        let source = "\"x\\é\" y";
        assert_eq!(string_end(source, 0), 6);
        assert_eq!(string_end("r##\"a\"#b\"## c", 0), 11);
        assert_eq!(string_end("\"open", 0), 5);
        assert_eq!(blank("aé\nb"), "   \n ");
        assert_eq!(clean_docstring("/--/"), "");
        assert_eq!(clean_docstring("/-- a\n   b  -/"), "a\nb");
        assert!(ident_before("add'", 3));
        assert!(!ident_before(" '", 1));
    }

    #[test]
    fn test_parse_open_modes() {
        let all = parse_open("A B");
        assert_eq!(
            all.iter().map(|o| o.namespace.as_str()).collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert_eq!(parse_open("scoped A")[0].mode, LeanOpenMode::Scoped);
        let select = parse_open("A (x «y»)");
        assert_eq!(select[0].mode, LeanOpenMode::Select);
        assert_eq!(select[0].names, ["x", "y"]);
        assert!(parse_open("A (x").is_empty());
        let renaming = parse_open("A renaming x → y, z -> w");
        assert_eq!(renaming[0].mode.as_str(), "renaming");
        assert_eq!(
            renaming[0].renames,
            [
                ("x".to_string(), "y".to_string()),
                ("z".to_string(), "w".to_string())
            ]
        );
        assert!(parse_open("A renaming x").is_empty());
        assert_eq!(parse_open("A hiding x")[0].names, ["x"]);
        assert!(parse_open("A + B").is_empty());
    }
}
