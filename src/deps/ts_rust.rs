//! Facade of the Python package `tree_sitter_rust`, on the crate `tree-sitter-rust` =0.23.2.
//!
//! The source uses one name of the package, once per Rust file (rust.py `_analyze`):
//! `Language(tree_sitter_rust.language())`. Here the two Python steps (the capsule, then
//! `Language(capsule)`) are one call, [`language`]. Parsing is the `ts` facade's work.
//!
//! The pins, and why they are exact:
//! - The grammar: `tree-sitter-rust = "=0.23.2"`, the release requirements.txt pins. The release is
//!   behaviour: the analyzer finds components and edges by the node kinds, fields and child order of
//!   this grammar. The 0.24 line (and already 0.23.3) wraps every generic parameter in a
//!   `type_parameter` node with a `name` field, where 0.23.2 gives a bare `type_identifier` for `T`
//!   and a `constrained_type_parameter` for `T: Bound`: other trees, other edges.
//! - The library under it: `tree-sitter = "=0.26.11"`. The releases 0.26.12 and 0.26.13 recover from
//!   some errors another way than Python's tree-sitter 0.26.0. The test
//!   `library_release_recovers_as_python_does` holds this pin.
//! - One copy of the Rust grammar in the program: it is C code with one global name, so two releases
//!   in one build do not give two grammars. Nothing else in the build may bring a Rust grammar.

/// `Language(tree_sitter_rust.language())`: the Rust grammar of tree-sitter-rust 0.23.2, ready for
/// `crate::deps::ts::Parser::new`. One call stands for the two Python steps (`language()` gives a
/// capsule, `Language(capsule)` wraps it).
/// Never fails, takes no argument, reads nothing, prints nothing, keeps no state.
/// Every call gives the same grammar (two results compare equal). The value is cheap to make and to
/// clone, and it is `Send + Sync`.
pub fn language() -> crate::deps::ts::Language {
    tree_sitter_rust::LANGUAGE.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    fn parse(source: &[u8]) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language())
            .expect("the Rust grammar loads");
        parser.parse(source, None).expect("a language is set")
    }

    /// The probes' `parse_errors`: every node that is an error node or a missing token counts one.
    fn count_parse_errors(tree: &tree_sitter::Tree) -> usize {
        let mut count = 0;
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.is_error() || node.is_missing() {
                count += 1;
            }
            let mut cursor = node.walk();
            stack.extend(node.children(&mut cursor));
        }
        count
    }

    #[test]
    fn grammar_is_release_0_23_2() {
        let lang = language();
        assert_eq!(lang.abi_version(), 14);
        assert_eq!(lang.node_kind_count(), 350);
        assert_eq!(lang.field_count(), 31);
        assert_eq!(lang.parse_state_count(), 3649);
        assert_eq!(lang.name(), None);
    }

    #[test]
    fn kind_and_field_ids() {
        let lang = language();
        let named: &[(&str, u16)] = &[
            ("source_file", 155),
            ("struct_item", 174),
            ("union_item", 175),
            ("enum_item", 176),
            ("trait_item", 192),
            ("impl_item", 191),
            ("mod_item", 171),
            ("function_item", 186),
            ("function_signature_item", 187),
            ("attribute_item", 168),
            ("inner_attribute_item", 169),
            ("line_comment", 310),
            ("block_comment", 314),
            ("parameter", 211),
            ("self_parameter", 209),
            ("variadic_parameter", 210),
            ("field_declaration", 180),
            ("ordered_field_declaration_list", 181),
            ("struct_expression", 259),
            ("call_expression", 253),
            ("type_identifier", 349),
            ("generic_type", 224),
            ("reference_type", 229),
            ("pointer_type", 230),
            ("scoped_type_identifier", 242),
            ("scoped_identifier", 240),
            ("tuple_type", 221),
            ("array_type", 218),
            ("generic_function", 223),
            ("identifier", 1),
            ("field_expression", 285),
            ("self", 141),
            ("block", 290),
            ("let_declaration", 201),
            ("try_expression", 245),
            ("await_expression", 284),
            ("constrained_type_parameter", 199),
            ("optional_type_parameter", 200),
            ("const_parameter", 198),
            ("lifetime", 217),
            ("ERROR", 65535),
            // Not in this grammar (Python: None).
            ("type_parameter", 0),
            ("lifetime_parameter", 0),
            ("no_such_kind", 0),
        ];
        for &(kind, id) in named {
            assert_eq!(lang.id_for_node_kind(kind, true), id, "named kind {kind}");
            if id != 0 && id != 65535 {
                assert_eq!(lang.node_kind_for_id(id), Some(kind), "kind of id {id}");
                assert!(lang.node_kind_is_named(id), "{kind} is named");
            }
        }
        let anonymous: &[(&str, u16)] = &[
            ("self", 0),
            ("fn", 94),
            ("impl", 98),
            ("mod", 102),
            ("::", 82),
            ("(", 4),
            (";", 2),
            ("no_such_token", 0),
        ];
        for &(kind, id) in anonymous {
            assert_eq!(
                lang.id_for_node_kind(kind, false),
                id,
                "anonymous kind {kind:?}"
            );
        }
        let fields: &[(&str, Option<u16>)] = &[
            ("name", Some(19)),
            ("type", Some(28)),
            ("trait", Some(27)),
            ("parameters", Some(22)),
            ("type_arguments", Some(29)),
            ("type_parameters", Some(30)),
            ("path", Some(23)),
            ("function", Some(13)),
            ("value", Some(31)),
            ("field", Some(12)),
            ("body", Some(5)),
            ("pattern", Some(24)),
            ("left", Some(15)),
            ("no_such_field", None),
        ];
        for &(field, id) in fields {
            assert_eq!(
                lang.field_id_for_name(field).map(|f| f.get()),
                id,
                "field {field}"
            );
        }
        // Every field of the grammar, in its order (probe p1 `all_fields`).
        let all_fields = [
            "alias",
            "alternative",
            "argument",
            "arguments",
            "body",
            "bounds",
            "condition",
            "consequence",
            "default_type",
            "doc",
            "element",
            "field",
            "function",
            "inner",
            "left",
            "length",
            "list",
            "macro",
            "name",
            "operator",
            "outer",
            "parameters",
            "path",
            "pattern",
            "return_type",
            "right",
            "trait",
            "type",
            "type_arguments",
            "type_parameters",
            "value",
        ];
        for (i, name) in all_fields.iter().enumerate() {
            let id = u16::try_from(i + 1).expect("a small id");
            assert_eq!(lang.field_name_for_id(id), Some(*name), "field id {id}");
        }
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language(), language());
        let source: &[u8] = b"/// A store.\npub struct Store<T> { items: Vec<T> }\n";
        assert_eq!(
            parse(source).root_node().to_sexp(),
            parse(source).root_node().to_sexp()
        );
    }

    #[test]
    fn parses_a_struct_and_an_impl() {
        let tree = parse(
            b"/// A store.\npub struct Store<T> { items: Vec<T> }\n\nimpl<T> Store<T> {\n    pub fn new() -> Self { Self { items: Vec::new() } }\n}\n",
        );
        assert!(!tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 0);
        assert_eq!(
            tree.root_node().to_sexp(),
            "(source_file (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (struct_item (visibility_modifier) name: (type_identifier) type_parameters: (type_parameters (type_identifier)) body: (field_declaration_list (field_declaration name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier)))))) (impl_item type_parameters: (type_parameters (type_identifier)) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) body: (declaration_list (function_item (visibility_modifier) name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (block (struct_expression name: (type_identifier) body: (field_initializer_list (field_initializer field: (field_identifier) value: (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments))))))))))"
        );
    }

    #[test]
    fn what_the_analyzer_rests_on() {
        // 1. A doc comment holds the end of its line; a plain comment does not.
        let source: &[u8] = b"/// doc\n// plain\nfn f() {}\n";
        let tree = parse(source);
        let root = tree.root_node();
        assert_eq!(root.kind(), "source_file");
        let doc = root.child(0).expect("a first child");
        assert_eq!(doc.kind(), "line_comment");
        assert_eq!(&source[doc.byte_range()], b"/// doc\n");
        assert_eq!((doc.end_position().row, doc.end_position().column), (1, 0));
        let plain = root.child(1).expect("a second child");
        assert_eq!(plain.kind(), "line_comment");
        assert_eq!(&source[plain.byte_range()], b"// plain");
        assert_eq!(
            (plain.end_position().row, plain.end_position().column),
            (1, 8)
        );

        // 2. The external scanner is linked in: a raw string parses.
        let tree = parse(b"const S: &str = r#\"a \" b\"#;\n");
        assert_eq!(count_parse_errors(&tree), 0);
        assert_eq!(
            tree.root_node().to_sexp(),
            "(source_file (const_item name: (identifier) type: (reference_type type: (primitive_type)) value: (raw_string_literal (string_content))))"
        );

        // 3. `T: Bound` is a `constrained_type_parameter` (field `left`), a bare `T` a `type_identifier`.
        let tree = parse(b"struct W<T: Clone, U> { a: T, b: U }\n");
        assert_eq!(
            tree.root_node().to_sexp(),
            "(source_file (struct_item name: (type_identifier) type_parameters: (type_parameters (constrained_type_parameter left: (type_identifier) bounds: (trait_bounds (type_identifier))) (type_identifier)) body: (field_declaration_list (field_declaration name: (field_identifier) type: (type_identifier)) (field_declaration name: (field_identifier) type: (type_identifier)))))"
        );

        // 4. The root of a badly broken text is an ERROR node.
        let tree = parse(b"mod a { impl B { fn f(&self) { g(); ");
        let root = tree.root_node();
        assert_eq!(root.kind(), "ERROR");
        assert!(root.is_error());
        assert_eq!(count_parse_errors(&tree), 1);
        assert_eq!(
            root.to_sexp(),
            "(ERROR (identifier) (type_identifier) (identifier) (parameters (self_parameter (self))) (expression_statement (call_expression function: (identifier) arguments: (arguments))))"
        );

        // 5. An empty text gives an empty source file.
        let tree = parse(b"");
        assert_eq!(tree.root_node().to_sexp(), "(source_file)");
        assert_eq!(count_parse_errors(&tree), 0);
    }

    /// Probe p9_runtime_recovery.py, recorded on Python's tree-sitter 0.26.0: the first five texts
    /// recover another way on the crate `tree-sitter` 0.26.12 and later.
    #[test]
    fn library_release_recovers_as_python_does() {
        let cases: &[(&str, usize, &str)] = &[
        ("an Hir`.", 3, "(source_file (ERROR (identifier) (identifier) (ERROR (UNEXPECTED '`'))))"),
        ("struct S;\na b`\nfn f() {}\n", 3, "(source_file (struct_item name: (type_identifier)) (expression_statement (identifier) (MISSING \";\")) (ERROR (identifier) (UNEXPECTED '`')) (function_item name: (identifier) parameters: (parameters) body: (block)))"),
        ("fn f() {}\nan Hir`.\nfn g() { h(); }\n", 5, "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)) (expression_statement (identifier) (MISSING \";\")) (expression_statement (call_expression function: (field_expression value: (identifier) (ERROR (UNEXPECTED '`')) field: (field_identifier)) (ERROR (identifier)) arguments: (arguments)) (MISSING \";\")) (expression_statement (block (expression_statement (call_expression function: (identifier) arguments: (arguments))))))"),
        ("fn f() { a b` }\n", 3, "(source_file (function_item name: (identifier) parameters: (parameters) body: (block (ERROR (identifier)) (identifier) (ERROR (UNEXPECTED '`')))))"),
        ("impl S { fn f(&self) {} }\n} a b`. fn g() {}\n", 6, "(source_file (impl_item type: (type_identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters (self_parameter (self))) body: (block)))) (ERROR) (expression_statement (identifier) (MISSING \";\")) (expression_statement (call_expression function: (field_expression value: (identifier) (ERROR (UNEXPECTED '`')) field: (field_identifier)) (ERROR (identifier)) arguments: (arguments)) (MISSING \";\")) (expression_statement (block)))"),
        ("x`.", 3, "(source_file (ERROR (identifier) (ERROR (UNEXPECTED '`'))))"),
        ("mod m { fn f() {} a b` fn g() {} }\n", 2, "(source_file (mod_item name: (identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters) body: (block)) (ERROR (identifier) (identifier) (UNEXPECTED '`')) (function_item name: (identifier) parameters: (parameters) body: (block)))))"),
        ];
        for &(text, errors, sexp) in cases {
            let tree = parse(text.as_bytes());
            assert!(tree.root_node().has_error(), "{text:?} has an error");
            assert_eq!(
                count_parse_errors(&tree),
                errors,
                "parse errors of {text:?}"
            );
            assert_eq!(tree.root_node().to_sexp(), sexp, "tree of {text:?}");
        }
    }
}
