//! Facade for the part of Python's standard module `ast` that CodeWiki uses (`ast.parse`, the
//! `NodeVisitor` walk, `lineno` / `end_lineno`, `ast.get_docstring`, `ast.literal_eval`), on top of
//! the crates `ruff_python_parser`, `ruff_python_ast` and `ruff_text_size` (all `=0.0.23`). No other
//! file of the program names them. The reference is CPython 3.12.
//!
//! What the facade adds to the crate:
//! 1. it refuses every text CPython 3.12 refuses (the crate always gives a tree, and has none of the
//!    limits of CPython's tokenizer);
//! 2. it gives the children of a node in CPython's field order, and all of them (`children`);
//! 3. it gives line numbers as CPython does (a decorated `def` starts at `def`);
//! 4. it has `get_docstring` with `inspect.cleandoc`, and `literal_eval`;
//! 5. it parses and drops a tree of any depth without a stack overflow.
//!
//! Pure: no file, no environment, no log, no static state.

mod literal;
mod nodes;

pub use literal::{literal_eval, LiteralError, PyValue};
pub use nodes::{children, is_constant, N};

/// The crate's node types, under their own names. Callers read their fields; they never write
/// `ruff_python_ast::`. The type of `Identifier::id` and `ExprName::id` (the crate's `Name`) is not
/// re-exported: callers only call `.as_str()` on it.
pub use ruff_python_ast::{
    Alias, Arguments, Decorator, ElifElseClause, Expr, ExprAttribute, ExprCall, ExprName,
    Identifier, Keyword, Parameter, ParameterWithDefault, Parameters, Pattern, Stmt, StmtAnnAssign,
    StmtAssign, StmtClassDef, StmtFunctionDef, StmtImport, StmtImportFrom,
};

use ruff_python_ast::token::{Token, TokenKind, Tokens};
use ruff_python_ast::{self as ast, ModModule, PythonVersion};
use ruff_python_parser::{parse_unchecked, Mode, ParseOptions, Parsed};
use ruff_text_size::{Ranged, TextSize};

use crate::py::text;

/// `ast.parse` raised. The analyzer then has no node, no call and no import root for the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseFailure {
    /// `SyntaxError`, also where Python raises its children `IndentationError` and `TabError`.
    /// Holds `str(e)`: `<message> (<unknown>, line N)`, or the message alone where CPython gives
    /// no place (a NUL character).
    Syntax(String),
}

impl std::fmt::Display for ParseFailure {
    /// str(e): the held text
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseFailure::Syntax(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ParseFailure {}

impl crate::py::exceptions::PyException for ParseFailure {
    /// "SyntaxError"
    fn class_name(&self) -> &str {
        "SyntaxError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// Up to this many tokens a tree is dropped in place (half the spike's threshold, for the debug
/// build: `deep_tree_is_parsed_and_dropped` drops such a tree on a 2 MiB thread); a bigger one on
/// a thread of its own.
const DROP_IN_PLACE_TOKENS: usize = 4_000;
/// Stack of the drop thread: a base, and this much a token (the crate frees its tree by recursion,
/// one level a token at most; the spike measured 96 bytes a level in a release build).
const DROP_STACK_BASE: usize = 256 * 1024;
const DROP_STACK_PER_TOKEN: usize = 256;

/// A tree and its token count. Its `Drop` frees a big tree on a thread with a stack sized from the
/// token count, so that a tree of any depth is dropped safely.
struct DeepDrop<T: Send>(Option<T>, usize);

impl<T: Send> DeepDrop<T> {
    fn new(tree: T, tokens: usize) -> Self {
        DeepDrop(Some(tree), tokens)
    }

    fn get(&self) -> Option<&T> {
        self.0.as_ref()
    }
}

impl<T: Send> Drop for DeepDrop<T> {
    fn drop(&mut self) {
        let Some(tree) = self.0.take() else {
            return;
        };
        if self.1 <= DROP_IN_PLACE_TOKENS {
            drop(tree);
            return;
        }
        let stack = DROP_STACK_BASE.saturating_add(self.1.saturating_mul(DROP_STACK_PER_TOKEN));
        let mut slot = Some(tree);
        std::thread::scope(|s| {
            let slot = &mut slot;
            let _ = std::thread::Builder::new()
                .name("pyast-drop".to_string())
                .stack_size(stack)
                .spawn_scoped(s, move || drop(slot.take()));
        });
        // The thread could not be started: a leak is better than a dead process.
        if let Some(tree) = slot.take() {
            std::mem::forget(tree);
        }
    }
}

/// The tree of one parsed file. It owns the tree; every node borrows from it.
/// Dropping it is safe for a tree of any depth.
pub struct Module {
    parsed: DeepDrop<Parsed<ModModule>>,
    line_starts: Vec<u32>,
}

impl std::fmt::Debug for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Module")
            .field("statements", &self.body().len())
            .field("lines", &self.line_starts.len())
            .finish()
    }
}

/// `ast.parse(content)` of CPython 3.12 for the text of one file (SyntaxWarnings are never shown).
/// `\r\n` and a lone `\r` count as `\n`, in string literals too.
/// Err for every text CPython 3.12 refuses; a text with an error gives no tree at all.
/// It never overflows the stack, however deep the text nests.
pub fn parse(content: &str) -> Result<Module, ParseFailure> {
    let text = cpython_newlines(content);
    if let Some(msg) = refused_text(&text) {
        return Err(ParseFailure::Syntax(msg));
    }
    let line_starts = line_starts(&text);
    let options = ParseOptions::from(Mode::Module).with_target_version(PythonVersion::PY312);
    let parsed = parse_unchecked(&text, options);
    let tokens = parsed.tokens().len();
    let Some(parsed) = parsed.try_into_module() else {
        return Err(ParseFailure::Syntax("invalid syntax".to_string()));
    };
    let parsed = DeepDrop::new(parsed, tokens);
    let failure = parsed.get().and_then(|p| {
        let roots: Vec<N<'_>> = p.syntax().body.iter().map(N::Stmt).collect();
        refused(&text, p, &line_starts, roots)
    });
    match failure {
        // `parsed` is dropped here, through `DeepDrop`.
        Some(msg) => Err(ParseFailure::Syntax(msg)),
        None => Ok(Module {
            parsed,
            line_starts,
        }),
    }
}

/// Every reason CPython 3.12 has to refuse a parsed text, the first one found: the crate's grammar
/// errors, syntax of a later Python, the limits of CPython's tokenizer, the f-string limit.
fn refused<T>(
    text: &str,
    parsed: &Parsed<T>,
    line_starts: &[u32],
    roots: Vec<N<'_>>,
) -> Option<String> {
    // CPython's tokenizer runs ahead of its parser: of a grammar error and a limit of the
    // tokenizer, the one met first in the text is raised.
    let grammar = match parsed.errors().first() {
        Some(e) => Some((e.location.start(), e.error.to_string())),
        None => parsed
            .unsupported_syntax_errors()
            .first()
            .map(|e| (e.range.start(), e.to_string())),
    };
    let scan = scan_tokens(text, parsed.tokens());
    let first = match (grammar, scan.refused) {
        (Some(g), Some(t)) => Some(if t.0 <= g.0 { t } else { g }),
        (g, t) => t.or(g),
    };
    if let Some((at, msg)) = first {
        return Some(with_line(&msg, line_of(line_starts, at)));
    }
    // The tree is walked only when an f-string can hold what the walk looks for: four brackets
    // open at once, or a backslash.
    if scan.saw_fstring && (scan.max_level >= 4 || text.contains('\\')) {
        return walk_fstrings(text, roots, line_starts, scan.max_level >= 4);
    }
    None
}

/// `<message> (<unknown>, line N)`: `str(e)` of a SyntaxError that `ast.parse` raised.
fn with_line(msg: &str, line: i64) -> String {
    format!("{msg} (<unknown>, line {line})")
}

impl Module {
    fn tokens(&self) -> &[Token] {
        self.parsed.get().map(|p| &p.tokens()[..]).unwrap_or(&[])
    }

    /// `tree.body`: the statements of the file, in order.
    pub fn body(&self) -> &[Stmt] {
        self.parsed
            .get()
            .map(|p| &p.syntax().body[..])
            .unwrap_or(&[])
    }

    /// The `ast.Module` node itself: an `N::Group` whose children are the statements of `body()`.
    pub fn root(&self) -> N<'_> {
        N::Group(self.body().iter().map(N::Stmt).collect())
    }

    /// `node.lineno` of a FunctionDef / AsyncFunctionDef: the 1-based line of `def`, or of `async`.
    /// Decorators come before it and are not counted.
    pub fn function_lineno(&self, node: &StmtFunctionDef) -> i64 {
        self.def_lineno(node.start(), &node.decorator_list)
    }

    /// `node.end_lineno` of a FunctionDef: the line where the last statement of the body ends.
    pub fn function_end_lineno(&self, node: &StmtFunctionDef) -> i64 {
        line_of(&self.line_starts, node.end())
    }

    /// `node.lineno` of a ClassDef: the line of `class`, after the decorators.
    pub fn class_lineno(&self, node: &StmtClassDef) -> i64 {
        self.def_lineno(node.start(), &node.decorator_list)
    }

    /// `node.end_lineno` of a ClassDef.
    pub fn class_end_lineno(&self, node: &StmtClassDef) -> i64 {
        line_of(&self.line_starts, node.end())
    }

    /// `node.lineno` of a Call: the first line of the called expression, an opening parenthesis
    /// before it included.
    pub fn call_lineno(&self, node: &ExprCall) -> i64 {
        line_of(&self.line_starts, node.start())
    }

    /// The crate's node starts at its first decorator, CPython's (3.8 and later) after the last
    /// one: the line of the first `def`, `async` or `class` token there.
    fn def_lineno(&self, node_start: TextSize, decorators: &[Decorator]) -> i64 {
        let from = decorators.last().map(|d| d.end()).unwrap_or(node_start);
        let tokens = self.tokens();
        let first = tokens.partition_point(|t| t.end() <= from);
        tokens[first..]
            .iter()
            .find(|t| {
                matches!(
                    t.kind(),
                    TokenKind::Def | TokenKind::Async | TokenKind::Class
                )
            })
            .map(|t| line_of(&self.line_starts, t.start()))
            .unwrap_or_else(|| line_of(&self.line_starts, node_start))
    }
}

/// CPython's tokenizer reads `\r\n` and a lone `\r` as `\n`, also inside string literals.
fn cpython_newlines(content: &str) -> std::borrow::Cow<'_, str> {
    if content.contains('\r') {
        std::borrow::Cow::Owned(content.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(content)
    }
}

/// The limits of CPython on the raw text: a NUL anywhere, U+FEFF as the first character.
fn refused_text(text: &str) -> Option<String> {
    if text.contains('\0') {
        return Some("source code string cannot contain null bytes".to_string());
    }
    // CodeWiki reads files as utf-8, not utf-8-sig: a byte order mark stays in the text, and
    // `ast.parse` of a str refuses it. The crate skips it.
    if text.starts_with('\u{feff}') {
        return Some(with_line("invalid non-printable character U+FEFF", 1));
    }
    None
}

/// What the token loop found: the first limit of CPython's tokenizer the text passes; whether the
/// text has an f-string, and the most brackets open at once.
struct TokenScan {
    refused: Option<(TextSize, String)>,
    saw_fstring: bool,
    max_level: usize,
}

/// The limits of CPython 3.12's tokenizer the crate does not have: the first one passed, with its
/// place.
fn scan_tokens(text: &str, tokens: &Tokens) -> TokenScan {
    let (mut level, mut indent, mut max_level) = (0usize, 0usize, 0usize);
    let mut after_yield = false;
    let mut saw_fstring = false;
    let refuse = |msg: &str, at: TextSize| TokenScan {
        refused: Some((at, msg.to_string())),
        saw_fstring: false,
        max_level: 0,
    };
    for t in tokens.iter() {
        let kind = t.kind();
        if matches!(kind, TokenKind::Comment | TokenKind::NonLogicalNewline) {
            continue;
        }
        // `yield` takes all that follows it, so CPython cannot read `x = yield, 1`; the crate
        // reads a tuple.
        if after_yield && kind == TokenKind::Comma {
            return refuse("invalid syntax", t.start());
        }
        after_yield = kind == TokenKind::Yield;
        match kind {
            // MAXLEVEL 200: brackets of every kind, the braces of f-string fields too.
            TokenKind::Lpar | TokenKind::Lsqb | TokenKind::Lbrace => {
                level += 1;
                max_level = max_level.max(level);
                if level > 200 {
                    return refuse("too many nested parentheses", t.start());
                }
            }
            TokenKind::Rpar | TokenKind::Rsqb | TokenKind::Rbrace => {
                level = level.saturating_sub(1)
            }
            // MAXINDENT 100: 99 levels are read, the 100th is refused.
            TokenKind::Indent => {
                indent += 1;
                if indent >= 100 {
                    return refuse("too many levels of indentation", t.start());
                }
            }
            TokenKind::Dedent => indent = indent.saturating_sub(1),
            TokenKind::FStringStart => saw_fstring = true,
            TokenKind::Int => {
                // sys.get_int_max_str_digits() is 4300: a longer decimal literal is a
                // SyntaxError. Not for 0x / 0o / 0b, and not for a literal of zeros only (a
                // decimal literal that starts with 0 is zero).
                let b = text.get(t.range().start().to_usize()..t.range().end().to_usize());
                let b = b.unwrap_or("").as_bytes();
                let based = b.len() > 1 && b[0] == b'0' && b[1].is_ascii_alphabetic();
                if !based && b.first().is_some_and(|c| *c != b'0') {
                    let digits = b.iter().filter(|c| c.is_ascii_digit()).count();
                    if digits > 4300 {
                        let msg = format!(
                            "Exceeds the limit (4300 digits) for integer string conversion: \
                             value has {digits} digits; use sys.set_int_max_str_digits() to \
                             increase the limit - Consider hexadecimal for huge integer \
                             literals to avoid decimal conversion limits."
                        );
                        return refuse(&msg, t.start());
                    }
                }
            }
            TokenKind::Identifier => {
                // Unicode 15.1 made these two XID_Continue; CPython 3.12 has Unicode 15.0.
                let name = text
                    .get(t.range().start().to_usize()..t.range().end().to_usize())
                    .unwrap_or("");
                if let Some(c) = name.chars().find(|c| matches!(c, '\u{200c}' | '\u{200d}')) {
                    let msg = format!("invalid non-printable character U+{:04X}", c as u32);
                    return refuse(&msg, t.start());
                }
            }
            _ => {}
        }
    }
    TokenScan {
        refused: None,
        saw_fstring,
        max_level,
    }
}

/// CPython 3.12 refuses a replacement field inside a third format spec: `f"{a:{b:{c:{d}}}}"`.
/// The offending field, if any.
fn fstring_too_deep(
    els: &ast::InterpolatedStringElements,
    spec_depth: u32,
) -> Option<&ast::InterpolatedElement> {
    els.iter().find_map(|el| match el {
        ast::InterpolatedStringElement::Interpolation(i) => {
            if spec_depth >= 3 {
                Some(i)
            } else {
                i.format_spec
                    .as_ref()
                    .and_then(|s| fstring_too_deep(&s.elements, spec_depth + 1))
            }
        }
        ast::InterpolatedStringElement::Literal(_) => None,
    })
}

/// The mark `children` reads on a format spec that CPython makes one `Constant` instead of a
/// `JoinedStr`: a spec of text only, with a `\N{..}` escape (CPython's tokenizer cuts the text
/// there, and its parser joins the pieces into a plain string).
const SPEC_IS_CONSTANT: u32 = 1;

/// Is this format spec marked by `mark_specs` as a `Constant`?
fn spec_is_constant(spec: &ast::InterpolatedStringFormatSpec) -> bool {
    spec.node_index.load().as_u32() == Some(SPEC_IS_CONSTANT)
}

/// The format specs of one f-string part, at every depth: marks a spec of text with a `\N{..}`
/// escape (`SPEC_IS_CONSTANT`), and, in a raw f-string, refuses a text piece of a spec that
/// CPython 3.12 decodes as `unicode_escape` and fails on (its bug: `rf"{a:\N}"`).
fn mark_specs(text: &str, els: &ast::InterpolatedStringElements, raw: bool) -> Result<(), String> {
    for el in els {
        let ast::InterpolatedStringElement::Interpolation(i) = el else {
            continue;
        };
        let Some(spec) = &i.format_spec else {
            continue;
        };
        let source = text.get(spec.range().start().to_usize()..spec.range().end().to_usize());
        let source = source.unwrap_or("");
        let has_field = spec
            .elements
            .iter()
            .any(|e| matches!(e, ast::InterpolatedStringElement::Interpolation(_)));
        if raw {
            for piece in spec.elements.iter() {
                if let ast::InterpolatedStringElement::Literal(l) = piece {
                    let r = l.range();
                    let piece_source = text.get(r.start().to_usize()..r.end().to_usize());
                    if let Some(msg) = unicode_escape_error(piece_source.unwrap_or("")) {
                        return Err(msg);
                    }
                }
            }
        } else if !has_field && source.contains("\\N{") {
            spec.node_index.set(ast::NodeIndex::from(SPEC_IS_CONSTANT));
        }
        mark_specs(text, &spec.elements, raw)?;
    }
    Ok(())
}

/// The error of `codecs.unicode_escape_decode` on the text of a piece, as CPython 3.12 raises it
/// for a format spec of a raw f-string (a character outside ASCII counts 10 bytes there: CPython
/// writes it as `\UXXXXXXXX` first).
fn unicode_escape_error(piece: &str) -> Option<String> {
    let chars: Vec<char> = piece.chars().collect();
    let width = |c: char| if c.is_ascii() { 1usize } else { 10 };
    let (mut i, mut pos) = (0usize, 0usize);
    while i < chars.len() {
        if chars[i] != '\\' || i + 1 >= chars.len() {
            pos += width(chars[i]);
            i += 1;
            continue;
        }
        let digits = match chars[i + 1] {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            'N' => {
                return Some(format!(
                    "'unicodeescape' codec can't decode bytes in position {}-{}: malformed \\N character escape",
                    pos,
                    pos + 1
                ))
            }
            c => {
                pos += 1 + width(c);
                i += 2;
                continue;
            }
        };
        let hex = chars[i + 2..]
            .iter()
            .take(digits)
            .take_while(|c| c.is_ascii_hexdigit())
            .count();
        let end = pos + 1 + hex;
        if hex < digits {
            let what = match chars[i + 1] {
                'x' => "truncated \\xXX escape",
                'u' => "truncated \\uXXXX escape",
                _ => "truncated \\UXXXXXXXX escape",
            };
            return Some(format!(
                "'unicodeescape' codec can't decode bytes in position {pos}-{end}: {what}"
            ));
        }
        let value: String = chars[i + 2..i + 2 + hex].iter().collect();
        if u32::from_str_radix(&value, 16).map_or(true, |v| v > 0x10_FFFF) {
            return Some(format!(
                "'unicodeescape' codec can't decode bytes in position {pos}-{end}: illegal Unicode character"
            ));
        }
        pos = end + 1;
        i += 2 + hex;
    }
    None
}

/// Walks the tree with an explicit stack (never by recursion) and looks at every f-string: the
/// limit of nested format specs (when `check_depth`), and `mark_specs`.
fn walk_fstrings(
    text: &str,
    roots: Vec<N<'_>>,
    line_starts: &[u32],
    check_depth: bool,
) -> Option<String> {
    let mut stack = roots;
    stack.reverse();
    while let Some(node) = stack.pop() {
        if let N::Expr(Expr::FString(f)) = &node {
            for part in f.value.iter() {
                let ast::FStringPartRef::FString(fs) = part else {
                    continue;
                };
                if check_depth {
                    if let Some(field) = fstring_too_deep(&fs.elements, 0) {
                        return Some(with_line(
                            "f-string: expressions nested too deeply",
                            line_of(line_starts, field.start()),
                        ));
                    }
                }
                if let Err(msg) = mark_specs(text, &fs.elements, fs.flags.prefix().is_raw()) {
                    return Some(msg);
                }
            }
        }
        let mut kids = children(&node);
        kids.reverse();
        stack.extend(kids);
    }
    None
}

/// Where each line starts: byte offsets, after `cpython_newlines` (only `\n` ends a line).
fn line_starts(s: &str) -> Vec<u32> {
    let mut v = vec![0u32];
    v.extend(
        s.bytes()
            .enumerate()
            .filter(|(_, b)| *b == b'\n')
            .map(|(i, _)| u32::try_from(i + 1).unwrap_or(u32::MAX)),
    );
    v
}

/// 1-based line of a byte offset.
fn line_of(line_starts: &[u32], offset: TextSize) -> i64 {
    let o: u32 = offset.into();
    match line_starts.binary_search(&o) {
        Ok(i) => i as i64 + 1,
        Err(i) => (i as i64).max(1),
    }
}

/// `node.bases` of a ClassDef: the positional arguments of the class line, `*x` included. Not the
/// keywords (`metaclass=M`). Empty for `class C:` and `class C():`.
pub fn class_bases(node: &StmtClassDef) -> &[Expr] {
    node.arguments.as_ref().map(|a| &a.args[..]).unwrap_or(&[])
}

/// `[arg.arg for arg in node.args.args]`: the names of the plain positional parameters, in order.
/// Not the positional-only ones, not `*args`, not the keyword-only ones, not `**kwargs`.
pub fn function_arg_names(node: &StmtFunctionDef) -> Vec<&str> {
    node.parameters
        .args
        .iter()
        .map(|a| a.parameter.name.id.as_str())
        .collect()
}

/// `ast.get_docstring(node, clean=False)` for the body of a module, class or function: the value of
/// the first statement when it is an expression statement that holds a plain string (one literal or
/// several side by side). `None` for bytes, for an f-string, for an empty body and for any other
/// first statement. Escapes are resolved.
pub fn raw_docstring(body: &[Stmt]) -> Option<&str> {
    match body.first()? {
        Stmt::Expr(e) => match &*e.value {
            Expr::StringLiteral(s) => Some(s.value.to_str()),
            _ => None,
        },
        _ => None,
    }
}

/// `inspect.cleandoc(doc)` of Python 3.12: tabs become spaces (stops every 8 columns); the first
/// line loses its leading white space; the smallest indentation of the other lines that are not
/// blank is cut from each of them; empty lines are dropped at both ends; trailing spaces stay.
pub fn cleandoc(doc: &str) -> String {
    let expanded = text::expandtabs(doc, 8);
    let mut lines: Vec<&str> = expanded.split('\n').collect();
    let mut margin = usize::MAX;
    for line in lines.iter().skip(1) {
        let content = text::char_len(text::lstrip(line));
        if content > 0 {
            margin = margin.min(text::char_len(line) - content);
        }
    }
    if let Some(first) = lines.first_mut() {
        *first = text::lstrip(first);
    }
    if margin < usize::MAX {
        for line in lines.iter_mut().skip(1) {
            let cut = line
                .char_indices()
                .nth(margin)
                .map(|(i, _)| i)
                .unwrap_or(line.len());
            *line = &line[cut..];
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let leading = lines.iter().take_while(|l| l.is_empty()).count();
    lines[leading..].join("\n")
}

/// `ast.get_docstring(node)`: `raw_docstring(body).map(cleandoc)`.
pub fn get_docstring(body: &[Stmt]) -> Option<String> {
    raw_docstring(body).map(cleandoc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;

    fn nest(open: &str, close: &str, n: usize, inner: &str) -> String {
        format!("{}{inner}{}", open.repeat(n), close.repeat(n))
    }

    /// `blocks(n)` of the probe c_limits.py: `n` nested `if x:` and a `pass`.
    fn blocks(n: usize, unit: &str, head: &str) -> String {
        let lines: Vec<String> = (0..n)
            .map(|i| format!("{}{head}", unit.repeat(i)))
            .collect();
        format!("{}\n{}pass\n", lines.join("\n"), unit.repeat(n))
    }

    fn message(src: &str) -> String {
        match parse(src) {
            Ok(_) => panic!("CPython refuses {src:?}"),
            Err(e) => e.to_string(),
        }
    }

    /// Texts and `str(e)` recorded on CPython 3.12.13 (c_limits.py and runs of `ast.parse`).
    #[test]
    fn parse_refuses_what_cpython_refuses() {
        let cases: Vec<(String, &str)> = vec![
            (nest("(", ")", 201, "1"), "too many nested parentheses (<unknown>, line 1)"),
            (format!("x = {}", nest("[", "]", 201, "1")), "too many nested parentheses (<unknown>, line 1)"),
            (format!("x = {}", nest("{", "}", 201, "1")), "too many nested parentheses (<unknown>, line 1)"),
            (format!("f({})", nest("(", ")", 200, "1")), "too many nested parentheses (<unknown>, line 1)"),
            (format!("x = f'{{{}}}'", nest("(", ")", 200, "1")), "too many nested parentheses (<unknown>, line 1)"),
            ("(".repeat(201), "too many nested parentheses (<unknown>, line 1)"),
            (blocks(100, "    ", "if x:"), "too many levels of indentation (<unknown>, line 101)"),
            (blocks(100, " ", "if x:"), "too many levels of indentation (<unknown>, line 101)"),
            (blocks(100, "\t", "if x:"), "too many levels of indentation (<unknown>, line 101)"),
            (blocks(100, " ", "class C:"), "too many levels of indentation (<unknown>, line 101)"),
            (
                format!("1{}", "0".repeat(4300)),
                "Exceeds the limit (4300 digits) for integer string conversion: value has 4301 digits; \
                 use sys.set_int_max_str_digits() to increase the limit - Consider hexadecimal for huge \
                 integer literals to avoid decimal conversion limits. (<unknown>, line 1)",
            ),
            ("\u{feff}x = 1\n".to_string(), "invalid non-printable character U+FEFF (<unknown>, line 1)"),
            ("\u{feff}".to_string(), "invalid non-printable character U+FEFF (<unknown>, line 1)"),
            ("x = 1\x00\n".to_string(), "source code string cannot contain null bytes"),
            ("x = 'a\x00b'\n".to_string(), "source code string cannot contain null bytes"),
            ("# a\x00b\nx = 1\n".to_string(), "source code string cannot contain null bytes"),
            ("def g():\n    x = (yield, 1)".to_string(), "invalid syntax (<unknown>, line 2)"),
            ("x = yield, 1".to_string(), "invalid syntax (<unknown>, line 1)"),
            ("f\"{x:{y:{z:{w}}}}\"".to_string(), "f-string: expressions nested too deeply (<unknown>, line 1)"),
            ("a\u{200c}b = 1".to_string(), "invalid non-printable character U+200C (<unknown>, line 1)"),
            ("a\u{200d}b = 1".to_string(), "invalid non-printable character U+200D (<unknown>, line 1)"),
            (
                "rf\"{a:\\N{b}}\"".to_string(),
                "'unicodeescape' codec can't decode bytes in position 0-1: malformed \\N character escape",
            ),
        ];
        for (src, want) in &cases {
            assert_eq!(&message(src), want, "{:?}", &src[..src.len().min(60)]);
        }
        // The number of digits is counted without the underscores.
        assert!(message(&format!("{}1", "1_".repeat(4300))).contains("value has 4301 digits"));
        assert!(message(&format!("x = -{}", "9".repeat(4301))).starts_with("Exceeds the limit"));
        // Grammar errors: the crate's words, CPython's place.
        for src in [
            "x = [yield, 1]",
            "def f(:",
            "print 'x'",
            "f(a=1, b)",
            "1 = x",
            "x = (1",
            "  x = 1",
            "if x:\npass",
        ] {
            let msg = message(src);
            assert!(msg.contains("(<unknown>, line "), "{src:?}: {msg}");
        }
    }

    /// Each of these is read by CPython 3.12.13 (c_limits.py and a_status_*.py).
    #[test]
    fn parse_reads_what_cpython_reads() {
        let cases: Vec<String> = vec![
            nest("(", ")", 200, "1"),
            format!("x = {}", nest("[", "]", 200, "1")),
            format!("x = {}", nest("{", "}", 200, "1")),
            format!("f({})", nest("(", ")", 199, "1")),
            format!("x = f'{{{}}}'", nest("(", ")", 199, "1")),
            format!("x = [{}]", "(1),".repeat(300)),
            format!(
                "x = {}\ny = {}",
                nest("(", ")", 150, "1"),
                nest("[", "]", 120, "1")
            ),
            format!("x = '{}'", "(".repeat(300)),
            format!("# {}", "(".repeat(300)),
            blocks(99, "    ", "if x:"),
            blocks(99, " ", "if x:"),
            blocks(99, "\t", "if x:"),
            blocks(99, " ", "def f():"),
            format!(
                "{}{}",
                blocks(60, "    ", "if x:"),
                blocks(60, "    ", "if x:")
            ),
            format!(
                "x = (\n{}\n)\n",
                (0..120)
                    .map(|i| format!("{}1,", " ".repeat(i)))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            format!("1{}", "0".repeat(4299)),
            format!("{}1", "1_".repeat(4299)),
            "0".repeat(4301),
            format!("{}0", "0_".repeat(2500)),
            format!("{}.0", "1".repeat(5000)),
            format!("{}e1", "1".repeat(5000)),
            format!("{}j", "1".repeat(5000)),
            format!("0x{}", "f".repeat(5000)),
            format!("0o{}", "7".repeat(5000)),
            format!("0b{}", "1".repeat(5000)),
            format!("x = '{}'", "1".repeat(5000)),
            "x = '\u{feff}'\n".to_string(),
            "# \u{feff}\nx = 1\n".to_string(),
            "x = (yield), 1".to_string(),
            "def g():\n    x = yield a, b\n".to_string(),
            "x = 1\r\ndef f():\r\n    pass\r\n".to_string(),
            "x = 1\rdef f():\r    pass\r".to_string(),
            "x = 1\n\x0c\ndef f():\n    pass\n".to_string(),
            "f\"{x:{y:{z}}}\"".to_string(),
            "f\"{a:\\N{BULLET}}\"".to_string(),
            "return 1".to_string(),
            "await x".to_string(),
            "x = 1 if y else 2".to_string(),
            "match = 1\ncase = 2\ntype = 3".to_string(),
            "class C[T: int, *Ts, **P]: pass".to_string(),
            "type X[T] = list[T]".to_string(),
            "try:\n    pass\nexcept* A:\n    pass".to_string(),
        ];
        for src in &cases {
            if let Err(e) = parse(src) {
                panic!("CPython reads {:?}: {e}", &src[..src.len().min(80)]);
            }
        }
    }

    #[test]
    fn later_python_syntax_is_refused() {
        for src in [
            "try:\n    pass\nexcept A, B:\n    pass\n",
            "def f[T = int](): pass",
            "x = t\"hello {name}\"",
        ] {
            let msg = message(src);
            assert!(msg.ends_with(")"), "{src:?}: {msg}");
        }
        assert!(
            message("try:\n    pass\nexcept A, B:\n    pass\n").ends_with("(<unknown>, line 3)")
        );
    }

    fn first_call<'a>(m: &'a Module) -> Vec<(&'a ExprCall, String)> {
        // Every call of the module in CPython's visiting order, with its function name.
        let mut out = Vec::new();
        let mut stack = vec![m.root()];
        while let Some(n) = stack.pop() {
            if let N::Expr(e) = &n {
                let e: &'a Expr = e;
                if let Expr::Call(c) = e {
                    if let Expr::Name(name) = &*c.func {
                        out.push((c, name.id.as_str().to_string()));
                    }
                }
            }
            let mut kids = children(&n);
            kids.reverse();
            stack.extend(kids);
        }
        out
    }

    /// Recorded on CPython 3.12.13: `lineno` / `end_lineno` of defs, classes and calls.
    #[test]
    fn linenos_match_cpython() {
        let m = parse("@d(a())\ndef f(x=b()):\n    c()\n").unwrap();
        let Stmt::FunctionDef(f) = &m.body()[0] else {
            panic!("a def")
        };
        assert_eq!((m.function_lineno(f), m.function_end_lineno(f)), (2, 3));
        let calls: Vec<(String, i64)> = first_call(&m)
            .into_iter()
            .map(|(c, n)| (n, m.call_lineno(c)))
            .collect();
        let want: Vec<(String, i64)> = [("b", 2), ("c", 3), ("d", 1), ("a", 1)]
            .iter()
            .map(|(n, l)| (n.to_string(), *l))
            .collect();
        assert_eq!(calls, want);

        let m = parse("@a\n@b(\n  1)\nasync def f():\n    pass\n\n# tail\n").unwrap();
        let Stmt::FunctionDef(f) = &m.body()[0] else {
            panic!("a def")
        };
        assert_eq!((m.function_lineno(f), m.function_end_lineno(f)), (4, 5));

        let m =
            parse("@d\n\n# c\nclass C(B, *x, metaclass=M):\n    '''doc'''\n    pass\n").unwrap();
        let Stmt::ClassDef(c) = &m.body()[0] else {
            panic!("a class")
        };
        assert_eq!((m.class_lineno(c), m.class_end_lineno(c)), (4, 6));
        assert_eq!(class_bases(c).len(), 2);

        let m = parse("(\n f\n)(x)").unwrap();
        let calls = first_call(&m);
        assert_eq!(m.call_lineno(calls[0].0), 1);

        // c_limits.py: crlf, cr_only, form_feed_line.
        for (src, want) in [
            ("x = 1\r\ndef f():\r\n    pass\r\n", (2, 3)),
            ("x = 1\rdef f():\r    pass\r", (2, 3)),
            ("x = 1\n\x0c\ndef f():\n    pass\n", (3, 4)),
        ] {
            let m = parse(src).unwrap();
            let Some(Stmt::FunctionDef(f)) = m.body().last() else {
                panic!("a def")
            };
            assert_eq!(
                (m.function_lineno(f), m.function_end_lineno(f)),
                want,
                "{src:?}"
            );
        }

        let m = parse("def f(a, b, /, c, d=1, *e, f, **g):\n    pass").unwrap();
        let Stmt::FunctionDef(f) = &m.body()[0] else {
            panic!("a def")
        };
        assert_eq!(function_arg_names(f), vec!["c", "d"]);
    }

    fn def_doc(src: &str) -> (Option<String>, Option<String>) {
        let m = parse(src).unwrap();
        let body = match &m.body()[0] {
            Stmt::FunctionDef(f) => &f.body,
            Stmt::ClassDef(c) => &c.body,
            _ => panic!("a def"),
        };
        (raw_docstring(body).map(str::to_string), get_docstring(body))
    }

    /// The probe b_events_docstrings.py: raw and cleaned docstrings, recorded on CPython 3.12.13.
    #[test]
    fn docstrings_match_cpython() {
        let s = |x: &str| Some(x.to_string());
        let cases: Vec<(&str, Option<String>, Option<String>)> = vec![
            ("def f():\n    \"a\" \"b\"\n", s("ab"), s("ab")),
            ("def f():\n    (\"doc\")\n", s("doc"), s("doc")),
            ("def f():\n    r\"raw\\n\"\n", s("raw\\n"), s("raw\\n")),
            ("def f():\n    u\"x\"\n", s("x"), s("x")),
            ("def f():\n    b\"x\"\n", None, None),
            ("def f():\n    f\"x\"\n", None, None),
            ("def f():\n    \"a\" f\"b\"\n", None, None),
            (
                "def f():\n    \"\"\"multi\n    line\n      more\n    \"\"\"\n",
                s("multi\n    line\n      more\n    "),
                s("multi\nline\n  more"),
            ),
            (
                "def f():\n    \"\\x41\\u00e9\\N{BULLET}\\101\\\ncontinued\"\n",
                s("A\u{e9}\u{2022}Acontinued"),
                s("A\u{e9}\u{2022}Acontinued"),
            ),
            ("def f():\n    \"\"\n", s(""), s("")),
            ("def f():\n    \"\"\"\n\n\n    \"\"\"\n", s("\n\n\n    "), s("    ")),
            (
                "def f():\n    \"\"\"   lead\n\ttabbed\n\t  more\n    \"\"\"\n",
                s("   lead\n\ttabbed\n\t  more\n    "),
                s("lead\ntabbed\n  more"),
            ),
            ("def f():\n    \"\"\"a\n  b\n      c\n\"\"\"\n", s("a\n  b\n      c\n"), s("a\nb\n    c")),
            (
                "def f():\n    \"\"\"a\n\n    b\n   \n    c   \n\n\"\"\"\n",
                s("a\n\n    b\n   \n    c   \n\n"),
                s("a\n\nb\n\nc   "),
            ),
            (
                "def f():\n    \"\"\"a\tb\n\tc\td\n        e\"\"\"\n",
                s("a\tb\n\tc\td\n        e"),
                s("a       b\nc       d\ne"),
            ),
            (
                "def f():\n    \"\"\"\n    \u{a0}nbsp\n    \u{3000}ideo\n    \u{1c}fs\n    x\"\"\"\n",
                s("\n    \u{a0}nbsp\n    \u{3000}ideo\n    \u{1c}fs\n    x"),
                s("\u{a0}nbsp\n\u{3000}ideo\n\u{1c}fs\nx"),
            ),
            (
                "def f():\n    \"\"\"\x0c\n    ff\n    \x0bvt\"\"\"\n",
                s("\x0c\n    ff\n    \x0bvt"),
                s("ff\n\x0bvt"),
            ),
            ("def f():\n    1\n    \"not doc\"\n", None, None),
            ("def f():\n    pass\n", None, None),
            ("def f(): \"one line\"\n", s("one line"), s("one line")),
            ("class C:\n    \"\"\"C doc.\"\"\"\n    def m(self):\n        '''m doc'''\n", s("C doc."), s("C doc.")),
            ("class C:\n    x = 1\n    \"no\"\n", None, None),
            ("def f():\n    \"\"\"a\\tb\\n    c\"\"\"\n", s("a\tb\n    c"), s("a       b\nc")),
            ("def f():\n    \"%s\" % x\n", None, None),
            ("def f():\n    ...\n", None, None),
            ("def f():\n    \"\"\"\ttab first\"\"\"\n", s("\ttab first"), s("tab first")),
            ("def f():\n    \"\"\" a\n\t b\n         c\"\"\"\n", s(" a\n\t b\n         c"), s("a\nb\nc")),
            // c_limits.py: a raw `\r` in a docstring reads `\n`.
            ("def f():\n    \"\"\"a\rb\r\nc\"\"\"\n", s("a\nb\nc"), s("a\nb\nc")),
        ];
        for (src, raw, clean) in cases {
            assert_eq!(def_doc(src), (raw, clean), "{src:?}");
        }
        let m = parse("# c\n\"\"\"module doc\n  two\n\"\"\"\n").unwrap();
        assert_eq!(get_docstring(m.body()).as_deref(), Some("module doc\ntwo"));
        assert_eq!(get_docstring(&[]), None);
        assert_eq!(cleandoc("  a\n\tb\n\t  c\n    "), "a\nb\n  c");
        assert_eq!(cleandoc("   "), "");
        assert_eq!(cleandoc("a\n      \n  b"), "a\n    \nb");
    }

    fn on_small_stack<F: FnOnce() + Send>(f: F) {
        std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(2 * 1024 * 1024)
                .spawn_scoped(s, f)
                .unwrap()
                .join()
                .unwrap();
        });
    }

    #[test]
    fn deep_tree_is_parsed_and_dropped() {
        on_small_stack(|| {
            let src = format!("x = {}a", "a + ".repeat(100_000));
            let m = parse(&src).unwrap();
            assert_eq!(m.body().len(), 1);
            drop(m);
            // Just under the threshold: dropped in place, on this thread.
            let n = (DROP_IN_PLACE_TOKENS - 10) / 2;
            let src = format!("x = {}a", "a + ".repeat(n));
            let m = parse(&src).unwrap();
            assert!(m.parsed.1 <= DROP_IN_PLACE_TOKENS);
            drop(m);
            // One level a token: the deepest tree a text of that size can give.
            let src = format!("x = {}1", "-".repeat(DROP_IN_PLACE_TOKENS - 10));
            let m = parse(&src).unwrap();
            assert!(m.parsed.1 <= DROP_IN_PLACE_TOKENS);
            drop(m);
            let src = format!("x = {}1", "-".repeat(200_000));
            drop(parse(&src).unwrap());
            // A deep tree with an error is dropped too.
            let src = format!("x = {}", "-".repeat(100_000));
            assert!(parse(&src).is_err());
            let src = format!("x = {}1", "(".repeat(150).repeat(1));
            assert!(parse(&src).is_err());
        });
    }

    #[test]
    fn errors_have_python_class_names() {
        let e = parse("def f(:").unwrap_err();
        assert_eq!(e.class_name(), "SyntaxError");
        assert_eq!(
            ParseFailure::Syntax("invalid syntax (<unknown>, line 1)".to_string()).to_string(),
            "invalid syntax (<unknown>, line 1)"
        );
        let any: crate::py::exceptions::AnyError = e.clone().into();
        assert_eq!(any.class_name(), "SyntaxError");
        assert_eq!(any.to_string(), e.to_string());
        let l = literal_eval("x").unwrap_err();
        assert_eq!(l.class_name(), "ValueError");
        assert_eq!(
            l.to_string(),
            "malformed node or string on line 1: <ast.Name object>"
        );
        assert_eq!(literal_eval("[[1]]").map(|v| v.type_name()), Ok("list"));
        assert_eq!(literal_eval("{[1]}").unwrap_err().class_name(), "TypeError");
        assert_eq!(literal_eval("(").unwrap_err().class_name(), "SyntaxError");
        assert_eq!(
            LiteralError::from(ParseFailure::Syntax("m".to_string())),
            LiteralError::Syntax("m".to_string())
        );
    }
}
