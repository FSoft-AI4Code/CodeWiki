//! Facade of the Python package `tree_sitter_c`, on the crate `tree-sitter-c` =0.21.4.
//!
//! The grammar's version is behaviour, so the pin is exact. The C analyzer names functions from
//! the way this grammar recovers from code it cannot parse (`API T name(...)` leaves the name in an
//! ERROR node; `int API f(void)` becomes a declaration with a missing `;` and then a
//! function_definition whose type is `f`). Measured on 1215 sources, the crate 0.21.4 gives the
//! Python wheel's trees node for node; 0.21.3, 0.23.4 and 0.24.2 give other trees for 46, 88 and 90
//! of them. So `=0.21.4` is not raised with the other grammar crates. The library under it is
//! pinned too (`tree-sitter` =0.26.11 in the root manifest): 0.26.12 and later read a stray `\n`
//! outside a string another way.
//!
//! The grammar reads C only; C++ in a `.h` file, `extern "C"` blocks, K&R parameters and the like
//! give trees with ERROR nodes, as in Python. Nothing here repairs them.

/// `Language(tree_sitter_c.language())`: the C grammar of tree-sitter-c 0.21.4, ready for
/// `crate::deps::ts::Parser::new`. One call stands for the two Python steps (`language()` gives an
/// int, `Language(int)` wraps it).
/// Never fails, takes no argument, reads nothing, prints nothing, keeps no state.
/// Every call gives the same grammar.
pub fn language() -> crate::deps::ts::Language {
    tree_sitter_c::language()
}

#[cfg(test)]
mod tests {
    use super::language;

    #[test]
    fn it_is_the_grammar_of_the_python_package() {
        let lang = language();
        assert_eq!(lang.abi_version(), 14);
        assert_eq!(lang.node_kind_count(), 358);
        assert_eq!(lang.field_count(), 39);
        assert_eq!(lang.parse_state_count(), 1981);
        assert_eq!(lang.name(), None);
    }

    #[test]
    fn the_names_the_analyzer_reads_are_known() {
        let lang = language();
        let kinds: [(&str, u16); 14] = [
            ("translation_unit", 157),
            ("function_definition", 192),
            ("struct_specifier", 245),
            ("type_definition", 195),
            ("declaration", 194),
            ("init_declarator", 236),
            ("identifier", 1),
            ("type_identifier", 357),
            ("pointer_declarator", 222),
            ("call_expression", 295),
            ("function_declarator", 226),
            ("parenthesized_declarator", 215),
            ("attributed_declarator", 219),
            ("ERROR", 65535),
        ];
        for (kind, id) in kinds {
            assert_eq!(lang.id_for_node_kind(kind, true), id, "kind {kind}");
            assert_eq!(lang.node_kind_for_id(id), Some(kind), "id {id}");
        }
        assert_eq!(lang.id_for_node_kind("reference_declarator", true), 0);
        assert_eq!(lang.id_for_node_kind("no_such_kind", true), 0);

        let fields: [(&str, u16); 3] = [("declarator", 10), ("parameters", 28), ("type", 36)];
        for (field, id) in fields {
            assert_eq!(
                lang.field_id_for_name(field).map(|f| f.get()),
                Some(id),
                "field {field}"
            );
        }
        assert_eq!(lang.field_id_for_name("no_such_field"), None);
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language(), language());
    }
}
