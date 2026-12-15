//! Facade of the Python package `tree_sitter_java`, on the crate `tree-sitter-java` =0.23.5.
//!
//! The grammar's version is behaviour (node kinds, error recovery), so the pin is exact.
//! requirements.txt pins `tree-sitter-java==0.23.5`, and crates.io has the same release. Measured on
//! 2794 Java sources (clean and broken), the crate gives the Python wheel's trees node for node. The
//! library under it is pinned too (`tree-sitter` =0.26.11 in the root manifest): 0.26.12 and later
//! recover from broken Java another way, and give other trees (and so other components).
//!
//! The parser never fails: broken Java, text that is not Java and an empty file all give a tree.
//! What the recovery gives is the old program's behaviour; nothing here repairs it. The grammar has
//! no node kind `modifier` (the kind is `modifiers`), which the Java analyzer must keep as a quirk.

/// `Language(tree_sitter_java.language())`: the Java grammar of tree-sitter-java 0.23.5, ready for
/// `crate::deps::ts::Parser::new`. One call stands for the two Python steps (`language()` gives a
/// capsule, `Language(capsule)` wraps it).
/// Never fails, takes no argument, reads nothing, prints nothing, keeps no state.
/// Every call gives the same grammar (two results compare equal).
pub fn language() -> crate::deps::ts::Language {
    tree_sitter_java::LANGUAGE.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    #[test]
    fn it_is_the_grammar_of_the_python_package() {
        let lang = language();
        assert_eq!(lang.abi_version(), 14);
        assert_eq!(lang.node_kind_count(), 321);
        assert_eq!(lang.field_count(), 40);
        assert_eq!(lang.parse_state_count(), 1385);
        assert_eq!(lang.name(), None);
    }

    #[test]
    fn the_names_the_analyzer_reads_are_known() {
        let lang = language();
        let kinds: [(&str, u16); 30] = [
            ("program", 138),
            ("class_declaration", 233),
            ("interface_declaration", 255),
            ("enum_declaration", 229),
            ("record_declaration", 250),
            ("annotation_type_declaration", 251),
            ("method_declaration", 279),
            ("constructor_declaration", 244),
            ("compact_constructor_declaration", 280),
            ("modifiers", 234),
            ("identifier", 1),
            ("superclass", 238),
            ("super_interfaces", 239),
            ("type_list", 240),
            ("type_identifier", 320),
            ("generic_type", 267),
            ("field_declaration", 249),
            ("method_invocation", 167),
            ("object_creation_expression", 162),
            ("type_parameters", 235),
            ("type_parameter", 236),
            ("block", 186),
            ("constructor_body", 246),
            ("formal_parameters", 273),
            ("formal_parameter", 274),
            ("spread_parameter", 276),
            ("class_body", 242),
            ("variable_declarator", 260),
            ("local_variable_declaration", 278),
            ("ERROR", 65535),
        ];
        for (kind, id) in kinds {
            assert_eq!(lang.id_for_node_kind(kind, true), id, "kind {kind}");
            assert_eq!(lang.node_kind_for_id(id), Some(kind), "id {id}");
        }
        assert_eq!(lang.id_for_node_kind("modifier", true), 0);
        assert_eq!(lang.id_for_node_kind("no_such_kind", true), 0);

        let fields: [(&str, u16); 10] = [
            ("name", 20),
            ("body", 4),
            ("superclass", 33),
            ("interfaces", 14),
            ("type_parameters", 38),
            ("parameters", 25),
            ("type", 36),
            ("declarator", 8),
            ("object", 21),
            ("arguments", 2),
        ];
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
