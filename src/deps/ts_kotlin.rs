//! `tree_sitter_kotlin` of Python: the Kotlin grammar, release 1.1.0.
//!
//! The crate is `tree-sitter-kotlin-ng`: the same grammar as the Python package (tree-sitter-grammars).
//! The crate named `tree-sitter-kotlin` is another grammar with other node names. Only this file names the crate.

/// `Language(tree_sitter_kotlin.language())`: the Kotlin grammar of tree-sitter-kotlin 1.1.0 (ABI 14,
/// 289 node kinds, 8 fields), as the finished grammar value. Python's two steps (the capsule, then
/// `Language(capsule)`) are this one call.
/// No argument, no error, no panic. Every call gives the same grammar: two results compare equal.
/// Cheap (a handle to tables built into the program): call it where the source calls it, no cache needed.
/// The value is `Clone + Send + Sync`.
pub fn language() -> crate::deps::ts::Language {
    tree_sitter_kotlin_ng::LANGUAGE.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    fn parse(source: &[u8]) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language())
            .expect("the Kotlin grammar loads");
        parser.parse(source, None).expect("a language is set")
    }

    fn count_parse_errors(tree: &tree_sitter::Tree) -> usize {
        let mut errors = 0;
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.is_error() || node.is_missing() {
                errors += 1;
            }
            stack.extend(node.children(&mut node.walk()));
        }
        errors
    }

    /// Every node, parents first: `(depth, kind, named)`.
    fn kinds(tree: &tree_sitter::Tree) -> Vec<(usize, String, bool)> {
        let mut out = Vec::new();
        let mut stack = vec![(tree.root_node(), 0usize)];
        while let Some((node, depth)) = stack.pop() {
            out.push((depth, node.kind().to_string(), node.is_named()));
            let children: Vec<_> = node.children(&mut node.walk()).collect();
            stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
        }
        out
    }

    #[test]
    fn grammar_is_release_1_1_0() {
        let l = language();
        assert_eq!(l.abi_version(), 14);
        assert_eq!(l.node_kind_count(), 289);
        assert_eq!(l.field_count(), 8);
        assert_eq!(l.parse_state_count(), 11432);
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language(), language());
    }

    #[test]
    fn kind_and_field_ids() {
        let l = language();
        for (kind, id) in [
            ("source_file", 142),
            ("class_declaration", 147),
            ("object_declaration", 148),
            ("function_declaration", 163),
            ("secondary_constructor", 153),
            ("anonymous_initializer", 152),
            ("identifier", 1),
            ("modifiers", 186),
            ("class_modifier", 187),
            ("inheritance_modifier", 191),
            ("visibility_modifier", 190),
            ("delegation_specifiers", 166),
            ("delegation_specifier", 167),
            ("constructor_invocation", 162),
            ("user_type", 201),
            ("nullable_type", 203),
            ("property_declaration", 149),
            ("variable_declaration", 168),
            ("class_parameter", 159),
            ("class_parameters", 158),
            ("primary_constructor", 157),
            ("call_expression", 224),
            ("navigation_expression", 248),
            ("function_value_parameters", 164),
            ("parameter", 165),
            ("function_body", 174),
            ("block", 175),
            ("class_body", 179),
            ("enum_class_body", 181),
            ("line_comment", 134),
            ("block_comment", 137),
            ("companion_object", 151),
            // names of the other Kotlin grammar (fwcd's): no kinds of this one
            ("simple_identifier", 0),
            ("type_identifier", 0),
            ("comment", 0),
            ("multiline_comment", 0),
            ("no_such_kind", 0),
        ] {
            assert_eq!(l.id_for_node_kind(kind, true), id, "{kind}");
        }
        for (kind, id) in [
            ("interface", 15),
            ("class", 13),
            ("object", 16),
            ("fun", 14),
            ("constructor", 23),
            ("init", 22),
            ("abstract", 58),
            ("data", 44),
            ("enum", 41),
            ("annotation", 43),
            ("sealed", 42),
            ("inner", 45),
            ("value", 46),
            ("open", 60),
            ("final", 59),
            ("public", 54),
            ("private", 55),
            ("protected", 56),
            ("internal", 57),
            ("companion", 21),
            ("no_such_token", 0),
        ] {
            assert_eq!(l.id_for_node_kind(kind, false), id, "{kind}");
        }
        for (field, id) in [
            ("name", Some(5)),
            ("type", Some(8)),
            ("no_such_field", None),
        ] {
            assert_eq!(l.field_id_for_name(field).map(|f| f.get()), id, "{field}");
        }
        let fields: Vec<_> = (1..=8).map(|i| l.field_name_for_id(i)).collect();
        assert_eq!(
            fields,
            [
                "argument",
                "condition",
                "label",
                "left",
                "name",
                "operator",
                "right",
                "type"
            ]
            .map(Some)
        );
        assert_eq!(l.node_kind_for_id(153), Some("secondary_constructor"));
    }

    #[test]
    fn parses_a_class_with_a_secondary_constructor() {
        let tree = parse(b"class A(val x: Int) {\n  var v = 0\n  constructor(s: String) : this(s.length) { v = parse(x) }\n  fun parse(x: Int): Int = x\n}\n");
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().to_sexp(), "(source_file (class_declaration name: (identifier) (primary_constructor (class_parameters (class_parameter (identifier) (user_type (identifier))))) (class_body (property_declaration (variable_declaration (identifier)) (number_literal)) (secondary_constructor (function_value_parameters (parameter (identifier) (user_type (identifier)))) (constructor_delegation_call (value_arguments (value_argument (navigation_expression (identifier) (identifier))))) (block (assignment left: (identifier) right: (call_expression (identifier) (value_arguments (value_argument (identifier))))))) (function_declaration name: (identifier) (function_value_parameters (parameter (identifier) (user_type (identifier)))) (user_type (identifier)) (function_body (identifier))))))");
    }

    #[test]
    fn scanner_reads_comments_strings_and_line_ends() {
        let tree = parse(b"/* outer /* nested */ still */\nval c = \"\"\"raw \"q\" ${call()} $x\"\"\"\nval h = a\n    .trim()\nfun j() = a; fun k() = b\n");
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().to_sexp(), "(source_file (block_comment) (property_declaration (variable_declaration (identifier)) (multiline_string_literal (string_content) (interpolation (call_expression (identifier) (value_arguments))) (string_content) (interpolation (identifier)))) (property_declaration (variable_declaration (identifier)) (call_expression (navigation_expression (identifier) (identifier)) (value_arguments))) (function_declaration name: (identifier) (function_value_parameters) (function_body (identifier))) (function_declaration name: (identifier) (function_value_parameters) (function_body (identifier))))");
    }

    #[test]
    fn broken_code_gives_error_nodes_not_a_failure() {
        // Good Kotlin for the compiler; this grammar ends a member at the line end.
        let tree = parse(b"class K { companion object { fun make() = K() } }\nclass L { fun a() = 1 }\nclass M {\n    fun a() = 1\n}\ninterface I { fun f() }\nobject O { fun g() {} }\n");
        assert!(tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 1);
        assert_eq!(tree.root_node().to_sexp(), "(source_file (ERROR (identifier) (function_declaration name: (identifier) (function_value_parameters) (function_body (call_expression (identifier) (value_arguments))))))");

        let tree = parse(b"package a\nclass B { fun f() { g(); \n");
        assert!(tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 1);
        assert_eq!(tree.root_node().to_sexp(), "(source_file (package_header (qualified_identifier (identifier))) (ERROR (identifier) (identifier) (function_value_parameters) (call_expression (identifier) (value_arguments))))");

        let tree = parse(b"");
        assert!(!tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 0);
        assert_eq!(tree.root_node().to_sexp(), "(source_file)");
    }

    #[test]
    fn a_hidden_missing_token_is_no_child() {
        let tree = parse(b"class L { fun a() = 1 }\n");
        assert!(tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 0);
        assert_eq!(tree.root_node().to_sexp(), "(source_file (class_declaration name: (identifier) (class_body (function_declaration name: (identifier) (function_value_parameters) (function_body (number_literal))) (MISSING _class_member_semi))))");
    }

    #[test]
    fn words_are_unnamed_children() {
        let tree =
            parse(b"data class P(val x: Int)\ninterface I\nabstract class S\nprivate object O\n");
        assert!(!tree.root_node().has_error());
        let expected: Vec<(usize, &str, bool)> = vec![
            (0, "source_file", true),
            (1, "class_declaration", true),
            (2, "modifiers", true),
            (3, "class_modifier", true),
            (4, "data", false),
            (2, "class", false),
            (2, "identifier", true),
            (2, "primary_constructor", true),
            (3, "class_parameters", true),
            (4, "(", false),
            (4, "class_parameter", true),
            (5, "val", false),
            (5, "identifier", true),
            (5, ":", false),
            (5, "user_type", true),
            (6, "identifier", true),
            (4, ")", false),
            (1, "class_declaration", true),
            (2, "interface", false),
            (2, "identifier", true),
            (1, "class_declaration", true),
            (2, "modifiers", true),
            (3, "inheritance_modifier", true),
            (4, "abstract", false),
            (2, "class", false),
            (2, "identifier", true),
            (1, "object_declaration", true),
            (2, "modifiers", true),
            (3, "visibility_modifier", true),
            (4, "private", false),
            (2, "object", false),
            (2, "identifier", true),
        ];
        let got = kinds(&tree);
        let got: Vec<(usize, &str, bool)> =
            got.iter().map(|(d, k, n)| (*d, k.as_str(), *n)).collect();
        assert_eq!(got, expected);
    }
}
