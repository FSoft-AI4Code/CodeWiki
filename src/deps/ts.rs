//! Facade of the Python package `tree_sitter` (0.26.0), on the crate `tree-sitter` =0.26.11.
//!
//! The pin is exact (the root `Cargo.toml`): 0.26.12, 0.26.13 and 0.27 give other trees for broken code.
//! This is the only file of the program that names the crate. What it adds to the crate:
//! the source bytes stay with the tree (`node.text`), lists are `Vec`, Python's error texts, the parse
//! limit (`parse_timeout`) through the library's progress callback, and Python's `repr`.

use std::ops::ControlFlow;

use crate::analysis::parse_timeout::{self, ParseTimeout};
use crate::py::exceptions::BuiltinError;
use crate::py::text::{decode_utf8, Errors};

/// `tree_sitter.Language`: a grammar (the library's own type).
pub use tree_sitter::Language;

/// `Node.start_point` / `Node.end_point`: `row` is `[0]`, `column` (UTF-8 bytes) is `[1]`.
pub use tree_sitter::Point;

/// `tree_sitter.LANGUAGE_VERSION`: the newest grammar ABI the library reads (15).
pub const LANGUAGE_VERSION: usize = tree_sitter::LANGUAGE_VERSION;
/// `tree_sitter.MIN_COMPATIBLE_LANGUAGE_VERSION`: the oldest grammar ABI the library reads (13).
pub const MIN_COMPATIBLE_LANGUAGE_VERSION: usize = tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION;

/// Python's `ValueError` for a grammar whose ABI the library does not read.
fn incompatible(abi: usize) -> BuiltinError {
    BuiltinError::ValueError(format!(
        "Incompatible Language version {abi}. Must be between {MIN_COMPATIBLE_LANGUAGE_VERSION} and {LANGUAGE_VERSION}"
    ))
}

/// `tree_sitter.Parser`: a parser with its grammar set.
pub struct Parser {
    inner: tree_sitter::Parser,
}

impl Parser {
    /// `Parser(language)`.
    pub fn new(language: &Language) -> Result<Parser, BuiltinError> {
        let mut inner = tree_sitter::Parser::new();
        inner
            .set_language(language)
            .map_err(|_| incompatible(language.abi_version()))?;
        Ok(Parser { inner })
    }

    /// `parser.parse(bytes)`: the tree of `source` and a copy of it; `Err(ParseTimeout)` when the
    /// calling thread's deadline passed during the parse or by its end (the parser is then set back).
    pub fn parse(&mut self, source: &[u8]) -> Result<Tree, ParseTimeout> {
        let len = source.len();
        let mut read = |i: usize, _: Point| -> &[u8] {
            if i < len {
                &source[i..]
            } else {
                &[]
            }
        };
        let mut stopped: Option<ParseTimeout> = None;
        let mut progress = |_: &tree_sitter::ParseState| -> ControlFlow<()> {
            match parse_timeout::check() {
                Ok(()) => ControlFlow::Continue(()),
                Err(t) => {
                    stopped = Some(t);
                    ControlFlow::Break(())
                }
            }
        };
        let options = tree_sitter::ParseOptions::new().progress_callback(&mut progress);
        let parsed = self
            .inner
            .parse_with_options(&mut read, None, Some(options));
        match parsed {
            Some(tree) => {
                parse_timeout::check()?;
                Ok(Tree {
                    inner: tree,
                    source: source.to_vec(),
                })
            }
            None => {
                // Without this the library goes on with the stopped text at the next parse.
                self.inner.reset();
                Err(stopped.expect("a parser made by Parser::new has a language"))
            }
        }
    }
}

/// `tree_sitter.Tree`: the tree and the bytes it was parsed from.
pub struct Tree {
    inner: tree_sitter::Tree,
    source: Vec<u8>,
}

impl Tree {
    /// `tree.root_node`.
    pub fn root_node(&self) -> Node<'_> {
        Node {
            inner: self.inner.root_node(),
            source: &self.source,
        }
    }
}

/// `tree_sitter.Node`: one node of a `Tree`, with the tree's source bytes.
#[derive(Clone, Copy)]
pub struct Node<'tree> {
    inner: tree_sitter::Node<'tree>,
    source: &'tree [u8],
}

impl<'tree> Node<'tree> {
    /// A node of the same tree.
    fn wrap(&self, inner: tree_sitter::Node<'tree>) -> Node<'tree> {
        Node {
            inner,
            source: self.source,
        }
    }

    /// `node.type`.
    pub fn kind(&self) -> &'static str {
        self.inner.kind()
    }

    /// `node.text`: the source bytes from `start_byte` to `end_byte`.
    pub fn text(&self) -> &'tree [u8] {
        &self.source[self.inner.byte_range()]
    }

    /// `node.text.decode()`: strict UTF-8, CPython's `UnicodeDecodeError` text.
    pub fn decode(&self) -> Result<String, BuiltinError> {
        decode_utf8(self.text(), Errors::Strict)
    }

    /// `node.text.decode("utf8", errors="replace")`.
    pub fn decode_replace(&self) -> String {
        decode_utf8(self.text(), Errors::Replace).unwrap_or_default()
    }

    /// `node.children`.
    pub fn children(&self) -> Vec<Node<'tree>> {
        let mut cursor = self.inner.walk();
        self.inner
            .children(&mut cursor)
            .map(|n| self.wrap(n))
            .collect()
    }

    /// `node.named_children`.
    pub fn named_children(&self) -> Vec<Node<'tree>> {
        let mut cursor = self.inner.walk();
        self.inner
            .named_children(&mut cursor)
            .map(|n| self.wrap(n))
            .collect()
    }

    /// `node.named_child_count`.
    pub fn named_child_count(&self) -> usize {
        self.inner.named_child_count()
    }

    /// `node.parent`.
    pub fn parent(&self) -> Option<Node<'tree>> {
        self.inner.parent().map(|n| self.wrap(n))
    }

    /// `node.prev_sibling`.
    pub fn prev_sibling(&self) -> Option<Node<'tree>> {
        self.inner.prev_sibling().map(|n| self.wrap(n))
    }

    /// `node.prev_named_sibling`.
    pub fn prev_named_sibling(&self) -> Option<Node<'tree>> {
        self.inner.prev_named_sibling().map(|n| self.wrap(n))
    }

    /// `node.child_by_field_name(name)`.
    pub fn child_by_field_name(&self, name: &str) -> Option<Node<'tree>> {
        self.inner.child_by_field_name(name).map(|n| self.wrap(n))
    }

    /// `node.children_by_field_name(name)`.
    pub fn children_by_field_name(&self, name: &str) -> Vec<Node<'tree>> {
        let mut cursor = self.inner.walk();
        self.inner
            .children_by_field_name(name, &mut cursor)
            .map(|n| self.wrap(n))
            .collect()
    }

    /// `node.start_point`.
    pub fn start_point(&self) -> Point {
        self.inner.start_position()
    }

    /// `node.end_point`.
    pub fn end_point(&self) -> Point {
        self.inner.end_position()
    }

    /// `node.start_byte`.
    pub fn start_byte(&self) -> usize {
        self.inner.start_byte()
    }

    /// `node.end_byte`.
    pub fn end_byte(&self) -> usize {
        self.inner.end_byte()
    }

    /// `node.is_error`.
    pub fn is_error(&self) -> bool {
        self.inner.is_error()
    }

    /// `node.is_missing`.
    pub fn is_missing(&self) -> bool {
        self.inner.is_missing()
    }

    /// `node.has_error`.
    pub fn has_error(&self) -> bool {
        self.inner.has_error()
    }

    /// `node.id`: the same for one node however it was reached; compare it inside one parse only.
    pub fn id(&self) -> usize {
        self.inner.id()
    }
}

/// `node == other`: the same node of the same tree.
impl PartialEq for Node<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl Eq for Node<'_> {}

/// `hash(node)`.
impl std::hash::Hash for Node<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.inner.hash(state);
    }
}

/// Python's `repr(node)`: the type in quotes for an anonymous node.
impl std::fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let start = self.start_point();
        let end = self.end_point();
        let kind = if self.inner.is_named() {
            self.kind().to_string()
        } else {
            format!("\"{}\"", self.kind())
        };
        write!(
            f,
            "<Node type={kind}, start_point=({}, {}), end_point=({}, {})>",
            start.row, start.column, end.row, end.column
        )
    }
}

#[cfg(test)]
mod tests {
    //! The expected values are what the Python package printed for the same input.

    use super::*;
    use crate::deps::ts_c;
    use std::collections::HashSet;

    fn c_parser() -> Parser {
        Parser::new(&ts_c::language()).expect("the C grammar is read")
    }

    fn parse_c(source: &[u8]) -> Tree {
        c_parser().parse(source).expect("no deadline")
    }

    fn kinds(nodes: &[Node<'_>]) -> Vec<&'static str> {
        nodes.iter().map(|n| n.kind()).collect()
    }

    fn point(p: Point) -> (usize, usize) {
        (p.row, p.column)
    }

    fn all_nodes(root: Node<'_>) -> Vec<Node<'_>> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            out.push(node);
            stack.extend(node.children().into_iter().rev());
        }
        out
    }

    fn kind_of(node: Option<Node<'_>>) -> &'static str {
        node.map_or("None", |n| n.kind())
    }

    /// Every attribute of every node, in document order (no ids: they are addresses).
    fn describe(tree: &Tree) -> Vec<String> {
        let mut lines = Vec::new();
        let mut stack = vec![(tree.root_node(), 0usize)];
        while let Some((node, depth)) = stack.pop() {
            let kids = node.children();
            lines.push(format!(
                "{depth} {:?} bytes={}..{} text={:?} children={} named={}/{} parent={} prev={} \
                 prev_named={} name={} types={} error={} missing={} has_error={}",
                node,
                node.start_byte(),
                node.end_byte(),
                node.decode_replace(),
                kids.len(),
                node.named_children().len(),
                node.named_child_count(),
                kind_of(node.parent()),
                kind_of(node.prev_sibling()),
                kind_of(node.prev_named_sibling()),
                kind_of(node.child_by_field_name("name")),
                node.children_by_field_name("type").len(),
                node.is_error(),
                node.is_missing(),
                node.has_error(),
            ));
            stack.extend(kids.into_iter().rev().map(|k| (k, depth + 1)));
        }
        lines
    }

    #[test]
    fn library_reads_abi_13_to_15() {
        assert_eq!(LANGUAGE_VERSION, 15);
        assert_eq!(MIN_COMPATIBLE_LANGUAGE_VERSION, 13);
        assert!(Parser::new(&ts_c::language()).is_ok());
        let err = incompatible(12);
        assert!(matches!(&err, BuiltinError::ValueError(_)));
        assert_eq!(
            err.to_string(),
            "Incompatible Language version 12. Must be between 13 and 15"
        );
        assert_eq!(
            incompatible(16).to_string(),
            "Incompatible Language version 16. Must be between 13 and 15"
        );
    }

    #[test]
    fn walk_and_fields_c() {
        let tree = parse_c(b"int add(int a, int b) { return twice(a) + b; }\n");
        let root = tree.root_node();
        assert_eq!(root.kind(), "translation_unit");
        assert!(root.parent().is_none() && root.prev_sibling().is_none() && !root.has_error());
        assert_eq!(point(root.end_point()), (1, 0));
        let function = root.children()[0];
        assert_eq!(
            kinds(&function.children()),
            [
                "primitive_type",
                "function_declarator",
                "compound_statement"
            ]
        );
        let declarator = function.child_by_field_name("declarator").unwrap();
        let name = declarator.child_by_field_name("declarator").unwrap();
        assert_eq!((name.kind(), name.text()), ("identifier", &b"add"[..]));
        assert_eq!(name.decode().unwrap(), "add");
        assert_eq!((name.start_byte(), name.end_byte()), (4, 7));
        assert_eq!(
            (point(name.start_point()), point(name.end_point())),
            ((0, 4), (0, 7))
        );
        assert_eq!(name.parent().unwrap().id(), declarator.id());
        assert_eq!(name.parent().unwrap(), declarator);
        let parameters = declarator.child_by_field_name("parameters").unwrap();
        assert_eq!(
            kinds(&parameters.children()),
            [
                "(",
                "parameter_declaration",
                ",",
                "parameter_declaration",
                ")"
            ]
        );
        assert_eq!(
            kinds(&parameters.named_children()),
            ["parameter_declaration", "parameter_declaration"]
        );
        assert_eq!(parameters.named_child_count(), 2);
        assert_eq!(parameters.prev_sibling().unwrap(), name);
        let second = parameters.named_children()[1];
        assert_eq!(second.prev_sibling().unwrap().kind(), ",");
        assert_eq!(
            second.prev_named_sibling().unwrap().kind(),
            "parameter_declaration"
        );
        assert_eq!(second.decode().unwrap(), "int b");
        // no such child, a name the grammar does not have: None and an empty list
        assert!(function.child_by_field_name("name").is_none());
        assert!(function.child_by_field_name("no_such_field").is_none());
        assert!(function.children_by_field_name("no_such_field").is_empty());
        assert!(name.children().is_empty() && name.named_children().is_empty());
        // Python's repr
        assert_eq!(
            format!("{:?}", name),
            "<Node type=identifier, start_point=(0, 4), end_point=(0, 7)>"
        );
        assert_eq!(
            format!("{:?}", parameters.children()[0]),
            "<Node type=\"(\", start_point=(0, 7), end_point=(0, 8)>"
        );
        // the same node reached two ways is == and found in a set
        let mut seen = HashSet::new();
        seen.insert(name);
        let again = function.children()[1].children()[0];
        assert_eq!(again, name);
        assert!(seen.contains(&again));
        assert!(!seen.contains(&declarator));
    }

    #[test]
    fn children_by_field_name_gives_every_child() {
        let tree = parse_c(b"int a, b = 2, *c;\n");
        let declaration = tree.root_node().children()[0];
        assert_eq!(
            kinds(&declaration.children()),
            [
                "primitive_type",
                "identifier",
                ",",
                "init_declarator",
                ",",
                "pointer_declarator",
                ";"
            ]
        );
        let declarators: Vec<(&str, &[u8], usize, usize)> = declaration
            .children_by_field_name("declarator")
            .iter()
            .map(|n| (n.kind(), n.text(), n.start_byte(), n.end_byte()))
            .collect();
        assert_eq!(
            declarators,
            [
                ("identifier", &b"a"[..], 4, 5),
                ("init_declarator", &b"b = 2"[..], 7, 12),
                ("pointer_declarator", &b"*c"[..], 14, 16)
            ]
        );
        assert_eq!(
            declaration
                .child_by_field_name("declarator")
                .unwrap()
                .text(),
            b"a"
        );
        assert_eq!(
            kinds(&declaration.children_by_field_name("type")),
            ["primitive_type"]
        );
        for field in ["body", "no_such_field", ""] {
            assert!(
                declaration.children_by_field_name(field).is_empty(),
                "{field}"
            );
            assert!(declaration.child_by_field_name(field).is_none(), "{field}");
        }
        let leaf = declaration.children()[1];
        assert!(leaf.children_by_field_name("declarator").is_empty());
    }

    #[test]
    fn errors_and_missing_tokens() {
        // a missing token keeps its type, covers no byte, is_missing; the nodes above it have has_error
        let tree = parse_c(b"int x = 1\nint y = 2;\n");
        let root = tree.root_node();
        assert!(root.has_error() && !root.is_error());
        let nodes = all_nodes(root);
        let missing: Vec<&Node<'_>> = nodes.iter().filter(|n| n.is_missing()).collect();
        assert_eq!(missing.len(), 1);
        let m = missing[0];
        assert_eq!(
            (
                m.kind(),
                m.start_byte(),
                m.end_byte(),
                m.is_error(),
                m.has_error()
            ),
            (";", 9, 9, false, true)
        );
        assert_eq!(m.text(), b"");
        assert_eq!(m.decode().unwrap(), "");
        assert_eq!(
            format!("{:?}", m),
            "<Node type=\";\", start_point=(0, 9), end_point=(0, 9)>"
        );
        assert_eq!(nodes.iter().filter(|n| n.is_error()).count(), 0);

        // an ERROR node with no child has has_error false (library 0.26)
        let tree = parse_c(b"int a; @@ int b; $ }\n");
        let root = tree.root_node();
        assert_eq!(
            kinds(&root.children()),
            ["declaration", "ERROR", "declaration", "ERROR"]
        );
        let flagged: Vec<(String, bool, usize)> = all_nodes(root)
            .iter()
            .filter(|n| n.is_error() || n.is_missing())
            .map(|n| (n.decode().unwrap(), n.has_error(), n.children().len()))
            .collect();
        assert_eq!(
            flagged,
            [
                ("@@".to_string(), true, 1),
                ("@@".to_string(), false, 0),
                ("$ }".to_string(), true, 2)
            ]
        );

        // any bytes give a tree
        let tree = parse_c(b"");
        let root = tree.root_node();
        assert_eq!(
            (
                root.kind(),
                root.children().len(),
                root.has_error(),
                root.end_byte()
            ),
            ("translation_unit", 0, false, 0)
        );
        assert_eq!(root.text(), b"");
    }

    #[test]
    fn rows_count_newlines_and_columns_count_bytes() {
        let tree =
            parse_c("char *s = \"h\u{e9}llo \u{4e16}\u{754c}\"; int caf\u{e9} = 1;\n".as_bytes());
        let second = tree.root_node().children()[1];
        // 22 characters in, 27 bytes
        assert_eq!(
            (second.start_byte(), point(second.start_point())),
            (27, (0, 27))
        );
        assert_eq!(second.decode().unwrap(), "int caf\u{e9} = 1;");

        // "\r" alone starts no row
        let tree = parse_c(b"int a;\rint b;\rint c;\n");
        let rows: Vec<(usize, usize)> = tree
            .root_node()
            .children()
            .iter()
            .map(|n| point(n.start_point()))
            .collect();
        assert_eq!(rows, [(0, 0), (0, 7), (0, 14)]);

        // "\n" does
        let tree = parse_c(b"int a;\nint b;\r\nint c;\n");
        let rows: Vec<(usize, usize)> = tree
            .root_node()
            .children()
            .iter()
            .map(|n| point(n.start_point()))
            .collect();
        assert_eq!(rows, [(0, 0), (1, 0), (2, 0)]);

        // a byte order mark is skipped: the root starts after it
        let tree = parse_c("\u{feff}int a;\nint b;\n".as_bytes());
        let root = tree.root_node();
        assert_eq!(
            (
                root.start_byte(),
                point(root.start_point()),
                root.has_error()
            ),
            (3, (0, 3), false)
        );
    }

    #[test]
    fn one_parser_many_files_and_ids() {
        let sources: [&[u8]; 3] = [
            b"int add(int a, int b) { return a + b; }\n",
            b"struct P { int x; };\nint broken( {\n",
            b"",
        ];
        let mut shared = c_parser();
        for source in sources {
            let reused = shared.parse(source).unwrap();
            let fresh = parse_c(source);
            assert_eq!(describe(&reused), describe(&fresh));
            let nodes = all_nodes(reused.root_node());
            let mut ids: Vec<usize> = nodes.iter().map(|n| n.id()).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), nodes.len()); // two nodes of a tree never share an id
            for node in &nodes {
                for child in node.children() {
                    // the same node by another way: the same id
                    assert_eq!(child.parent().unwrap().id(), node.id());
                }
            }
        }
        let tree = shared.parse(sources[0]).unwrap();
        assert_eq!(all_nodes(tree.root_node()).len(), 25);
    }

    #[test]
    fn text_is_bytes_and_decodes_as_python() {
        let tree = parse_c(b"int caf\xff = 1; char *s = \"\xe9\";\n");
        let root = tree.root_node();
        assert_eq!((root.start_byte(), root.end_byte()), (0, 29));
        assert!(root.has_error());
        let declarator = root.children()[0].children()[1];
        assert_eq!(declarator.text(), b"caf\xff = 1");
        let err = root.decode().expect_err("0xff is not UTF-8");
        assert!(matches!(&err, BuiltinError::UnicodeDecodeError(_)));
        assert_eq!(
            err.to_string(),
            "'utf-8' codec can't decode byte 0xff in position 7: invalid start byte"
        );
        assert_eq!(
            root.decode_replace(),
            "int caf\u{fffd} = 1; char *s = \"\u{fffd}\";\n"
        );
    }

    #[test]
    fn passed_deadline_stops_the_parse_and_the_parser_starts_anew() {
        if !cfg!(unix) {
            return;
        }
        let big: String = (0..2000)
            .map(|i| format!("int f{i}(int a) {{ return a + {i}; }}\n"))
            .collect();
        let _main = crate::rt::as_main_thread();
        let mut parser = c_parser();
        {
            let _far = parse_timeout::timeout(600);
            let tree = parser.parse(big.as_bytes()).expect("far from the deadline");
            assert_eq!(tree.root_node().children().len(), 2000);
            assert_eq!(describe(&tree), describe(&parse_c(big.as_bytes())));
        }
        {
            let _near = parse_timeout::timeout(1);
            std::thread::sleep(std::time::Duration::from_millis(1100));
            assert_eq!(
                parser.parse(big.as_bytes()).err(),
                Some(ParseTimeout { seconds: 1 })
            );
            // a text too short for a progress call: the check at the end
            assert_eq!(
                parser.parse(b"int a;\n").err(),
                Some(ParseTimeout { seconds: 1 })
            );
            assert_eq!(
                parser.parse(big.as_bytes()).err(),
                Some(ParseTimeout { seconds: 1 })
            );
        }
        let next: &[u8] = b"int a;\nint b(void) { return 1; }\n";
        let tree = parser.parse(next).expect("no deadline after the guard");
        assert_eq!(describe(&tree), describe(&parse_c(next)));
    }
}
