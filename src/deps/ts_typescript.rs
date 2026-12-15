//! Facade of the Python package `tree_sitter_typescript`, on the crate `tree-sitter-typescript` =0.21.2:
//! the TypeScript grammar, used for `.ts` and `.tsx` files alike.
//!
//! The source uses one name of the package, once per analysed file (typescript.py):
//! `Language(tree_sitter_typescript.language_typescript())`. This module is that one name, and the only
//! place that names the crate.
//!
//! Why the pin is exact: the grammar's version is behaviour. Which functions, classes and calls the
//! analyzer finds is this parser table's work, also in broken code and in every `.tsx` file. The crate
//! 0.21.2 gives the Python wheel's trees node for node (measured on 8059 sources). The crate 0.23 gives
//! other trees (for example `import.meta.url` becomes a `meta_property`), so the pin is not raised with
//! the other grammar crates.
//!
//! The source never asks for the TSX grammar: `.tsx` files are parsed with this one, and JSX gives
//! ERROR nodes. That quirk is kept, so the crate's TSX grammar is not offered here.

/// `Language(tree_sitter_typescript.language_typescript())`: the TypeScript grammar of
/// tree-sitter-typescript 0.21.2, ready for `crate::deps::ts::Parser::new`. One call stands for the two
/// Python steps (`language_typescript()` gives an int, `Language(int)` wraps it).
///
/// Never fails, takes no argument, reads nothing, prints nothing, keeps no state. Every call gives the
/// same grammar (two results compare equal); the value is cheap to make and to clone.
pub fn language_typescript() -> crate::deps::ts::Language {
    tree_sitter_typescript::language_typescript()
}

#[cfg(test)]
mod tests {
    use super::language_typescript;

    /// p1_language.py: the grammar is the one of the Python wheel 0.21.2.
    #[test]
    fn it_is_the_grammar_of_the_python_package() {
        let language = language_typescript();
        assert_eq!(language.abi_version(), 14);
        assert_eq!(language.node_kind_count(), 384);
        assert_eq!(language.field_count(), 43);
        assert_eq!(language.parse_state_count(), 6485);
        assert_eq!(language.name(), None);
    }

    /// p1_language.py: the names typescript.py compares `node.type` with, as (name, id as a named kind,
    /// id as a keyword); 0 stands for Python's None (the grammar has no such kind).
    #[test]
    fn the_names_the_analyzer_reads_are_known() {
        let language = language_typescript();
        let kinds: [(&str, u16, u16); 50] = [
            ("program", 166, 0),
            ("source_file", 0, 0),
            ("function_declaration", 225, 0),
            ("generator_function_declaration", 227, 0),
            ("arrow_function", 228, 0),
            ("function_expression", 224, 0),
            ("method_definition", 262, 0),
            ("class_declaration", 222, 0),
            ("abstract_class_declaration", 282, 0),
            ("interface_declaration", 288, 0),
            ("type_alias_declaration", 293, 0),
            ("enum_declaration", 290, 0),
            ("variable_declarator", 185, 0),
            ("export_statement", 167, 0),
            ("lexical_declaration", 184, 0),
            ("variable_declaration", 183, 0),
            ("ambient_declaration", 281, 0),
            ("module", 283, 132),
            ("namespace", 0, 9),
            ("internal_module", 284, 0),
            ("statement_block", 186, 0),
            ("string", 248, 136),
            ("identifier", 1, 0),
            ("type_identifier", 383, 0),
            ("property_identifier", 378, 0),
            ("class_body", 257, 0),
            ("formal_parameters", 258, 0),
            ("required_parameter", 296, 0),
            ("optional_parameter", 297, 0),
            ("type_annotation", 302, 0),
            ("type_arguments", 336, 0),
            ("extends_clause", 278, 0),
            ("implements_clause", 280, 0),
            ("call_expression", 232, 0),
            ("new_expression", 233, 0),
            ("member_expression", 235, 0),
            ("default", 0, 5),
            ("new", 0, 58),
            ("arguments", 253, 0),
            ("this", 115, 0),
            ("super", 116, 0),
            ("array", 217, 0),
            ("template_string", 249, 0),
            ("number", 112, 134),
            ("object", 213, 138),
            ("regex", 251, 0),
            ("true", 117, 0),
            ("false", 118, 0),
            ("ERROR", 65535, 0),
            ("no_such_kind", 0, 0),
        ];
        for (name, named, keyword) in kinds {
            assert_eq!(
                language.id_for_node_kind(name, true),
                named,
                "named kind {name}"
            );
            assert_eq!(
                language.id_for_node_kind(name, false),
                keyword,
                "keyword {name}"
            );
            if named != 0 {
                assert_eq!(
                    language.node_kind_for_id(named),
                    Some(name),
                    "name of kind {named}"
                );
                assert!(language.node_kind_is_named(named), "kind {named} is named");
            }
            if keyword != 0 {
                assert_eq!(
                    language.node_kind_for_id(keyword),
                    Some(name),
                    "name of keyword {keyword}"
                );
                assert!(
                    !language.node_kind_is_named(keyword),
                    "keyword {keyword} is not named"
                );
            }
        }
        let fields: [(&str, u16); 13] = [
            ("object", 28),
            ("property", 35),
            ("name", 27),
            ("body", 5),
            ("parameters", 33),
            ("type", 40),
            ("value", 43),
            ("function", 16),
            ("arguments", 4),
            ("constructor", 10),
            ("declaration", 12),
            ("return_type", 36),
            ("pattern", 34),
        ];
        for (name, id) in fields {
            assert_eq!(
                language.field_id_for_name(name).map(|f| f.get()),
                Some(id),
                "field {name}"
            );
        }
        assert_eq!(language.field_id_for_name("no_such_field"), None);
    }

    /// The crate also holds the TSX grammar; this is not it (the wheel's 384 kinds have no `jsx` name,
    /// and `<T>x` is a `type_assertion`, which the TSX grammar does not have).
    #[test]
    fn it_is_not_the_tsx_grammar() {
        let language = language_typescript();
        for kind in [
            "jsx_element",
            "jsx_self_closing_element",
            "jsx_opening_element",
            "jsx_attribute",
        ] {
            assert_eq!(language.id_for_node_kind(kind, true), 0, "kind {kind}");
        }
        assert_eq!(language.id_for_node_kind("type_assertion", true), 273);
    }

    /// p1_language.py: two calls give the same grammar.
    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language_typescript(), language_typescript());
    }
}
