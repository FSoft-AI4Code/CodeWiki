//! Facade of the Python package `tree-sitter-cpp` 0.23.4: the C++ grammar, on the crate
//! `tree-sitter-cpp` =0.23.4 (under `tree-sitter` =0.26.11, pinned in the root manifest).
//!
//! The grammar's release is behaviour: cpp.py finds classes, functions, calls and base classes by
//! the node kinds, the fields and the child order of grammar 0.23.4. With these two pins the trees
//! are Python's node for node, broken code included.
//!
//! Broken code is the usual case, not an error: export macros (`class LIB_API logger {`), macros
//! alone on a line and newer C++ give `ERROR` and `MISSING` nodes, never a failure. The grammar's own
//! scanner (raw strings such as `R"x(...)x"`) is linked in by the crate. `"generic_type"` is no node
//! kind of this grammar: callers compare a node's kind with that text, which is never true, as in
//! Python.

/// `Language(tree_sitter_cpp.language())`: the C++ grammar of tree-sitter-cpp 0.23.4 (ABI 14, 543 node
/// kinds, 50 fields), as the finished grammar value. Python's two steps (the capsule, then
/// `Language(capsule)`) are this one call.
/// No argument, no error, no panic. Every call gives the same grammar: two results compare equal.
/// Cheap (a handle to tables built into the program): call it where the source calls it, no cache
/// needed. The value is `Clone + Send + Sync`.
pub fn language() -> crate::deps::ts::Language {
    tree_sitter_cpp::LANGUAGE.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    /// Parses with the crate's own parser (allowed in this facade's tests only).
    fn parse(source: &[u8]) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language())
            .expect("the C++ grammar loads");
        parser.parse(source, None).expect("a language is set")
    }

    /// cpp.py `_count_parse_errors`: every node that is an error or missing counts one.
    fn count_parse_errors(tree: &tree_sitter::Tree) -> usize {
        fn walk(node: tree_sitter::Node<'_>) -> usize {
            let own = usize::from(node.is_error() || node.is_missing());
            let mut cursor = node.walk();
            own + node.children(&mut cursor).map(walk).sum::<usize>()
        }
        walk(tree.root_node())
    }

    #[test]
    fn grammar_is_release_0_23_4() {
        let lang = language();
        assert_eq!(lang.abi_version(), 14);
        assert_eq!(lang.node_kind_count(), 543);
        assert_eq!(lang.field_count(), 50);
        assert_eq!(lang.parse_state_count(), 8637);
    }

    #[test]
    fn kind_and_field_ids() {
        let lang = language();
        let named: [(&str, u16); 17] = [
            ("translation_unit", 219),
            ("class_specifier", 379),
            ("struct_specifier", 303),
            ("function_definition", 254),
            ("declaration", 255),
            ("alias_declaration", 435),
            ("type_definition", 256),
            ("namespace_definition", 430),
            ("qualified_identifier", 485),
            ("template_type", 426),
            ("call_expression", 350),
            ("field_expression", 361),
            ("new_expression", 451),
            ("reference_declarator", 412),
            ("type_identifier", 542),
            ("generic_type", 0),
            ("no_such_kind", 0),
        ];
        for (kind, id) in named {
            assert_eq!(lang.id_for_node_kind(kind, true), id, "named kind {kind}");
        }
        let anonymous: [(&str, u16); 7] = [
            ("namespace", 196),
            ("class", 98),
            ("struct", 99),
            ("(", 5),
            (";", 42),
            ("::", 49),
            ("no_such_token", 0),
        ];
        for (kind, id) in anonymous {
            assert_eq!(
                lang.id_for_node_kind(kind, false),
                id,
                "anonymous kind {kind}"
            );
        }
        assert_eq!(
            lang.field_id_for_name("declarator").map(u16::from),
            Some(12)
        );
        assert_eq!(
            lang.field_id_for_name("parameters").map(u16::from),
            Some(35)
        );
        assert_eq!(lang.field_id_for_name("type").map(u16::from), Some(48));
        assert_eq!(lang.field_id_for_name("no_such_field"), None);
        assert_eq!(lang.node_kind_for_id(96), Some("primitive_type"));
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language(), language());
    }

    #[test]
    fn parses_a_class_and_a_method() {
        let tree = parse(
            b"class Node {\npublic:\n    Node &parent();\n};\nNode &Node::parent() { return *this; }\n",
        );
        assert!(!tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 0);
        assert_eq!(
            tree.root_node().to_sexp(),
            "(translation_unit (class_specifier name: (type_identifier) body: \
             (field_declaration_list (access_specifier) (field_declaration type: (type_identifier) \
             declarator: (reference_declarator (function_declarator declarator: (field_identifier) \
             parameters: (parameter_list)))))) (function_definition type: (type_identifier) \
             declarator: (reference_declarator (function_declarator declarator: (qualified_identifier \
             scope: (namespace_identifier) name: (identifier)) parameters: (parameter_list))) body: \
             (compound_statement (return_statement (pointer_expression argument: (this))))))"
        );
    }

    #[test]
    fn scanner_reads_raw_strings() {
        let tree = parse(b"const char *b = R\"sql(select \")\" from t)sql\";\n");
        assert!(!tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 0);
        assert_eq!(
            tree.root_node().to_sexp(),
            "(translation_unit (declaration (type_qualifier) type: (primitive_type) declarator: \
             (init_declarator declarator: (pointer_declarator declarator: (identifier)) value: \
             (raw_string_literal delimiter: (raw_string_delimiter) (raw_string_content) \
             (raw_string_delimiter)))))"
        );
    }

    #[test]
    fn broken_code_gives_error_nodes_not_a_failure() {
        let macro_class_export = parse(
            b"class LIB_API logger {\npublic:\n    EXPORT_API void write(const char *msg);\n    \
              VISIBILITY(\"default\") int level() const;\n};\nstruct MY_EXPORT Options { int depth; };\n",
        );
        assert!(macro_class_export.root_node().has_error());
        assert_eq!(count_parse_errors(&macro_class_export), 2);

        let unclosed = parse(b"namespace a { class B { void f() { g(); \n");
        assert_eq!(count_parse_errors(&unclosed), 1);

        let empty = parse(b"");
        assert_eq!(empty.root_node().to_sexp(), "(translation_unit)");
        assert_eq!(count_parse_errors(&empty), 0);
    }
}
