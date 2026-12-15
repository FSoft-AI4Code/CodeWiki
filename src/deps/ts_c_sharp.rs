//! Facade of the Python package `tree_sitter_c_sharp` (the C# grammar), on the crate
//! `tree-sitter-c-sharp` =0.23.5. The Python wheel is named 0.23.1 but holds the tables of
//! the crate 0.23.5 (ABI 15, 533 node kinds, 26 fields, 8053 parse states), so the pin is exact:
//! the crates 0.23.1 and 0.24.0 give other trees. This is the only file that names the crate.

use crate::deps::ts::Language;

/// `Language(tree_sitter_c_sharp.language())`: the C# grammar, ready for `ts::Parser::new(&language)`.
/// It cannot fail. Every call gives an equal value and copies no table: calling it once per file,
/// as csharp.py does, is fine.
pub fn language() -> Language {
    tree_sitter_c_sharp::LANGUAGE.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    /// FNV-1a 64-bit hash, printed as 16 lower-case hex digits.
    fn fnv1a(text: &str) -> String {
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        for byte in text.bytes() {
            h = (h ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3);
        }
        format!("{h:016x}")
    }

    #[test]
    fn grammar_is_the_one_of_the_python_wheel() {
        let lang = language();
        assert_eq!(lang.abi_version(), 15, "ABI of the wheel's grammar");
        assert_eq!(lang.name(), Some("c_sharp"));
        assert_eq!(
            lang.node_kind_count(),
            533,
            "node kinds of the crate 0.23.5"
        );
        assert_eq!(lang.field_count(), 26, "fields of the crate 0.23.5");
        assert_eq!(
            lang.parse_state_count(),
            8053,
            "parse states of the crate 0.23.5"
        );
    }

    #[test]
    fn every_kind_and_field_by_id() {
        let lang = language();
        let mut kinds = String::new();
        for id in 0..lang.node_kind_count() {
            let id = u16::try_from(id).expect("kind id fits u16");
            kinds.push_str(&format!(
                "{} {} {} {}\n",
                id,
                lang.node_kind_for_id(id).unwrap_or(""),
                u8::from(lang.node_kind_is_named(id)),
                u8::from(lang.node_kind_is_visible(id)),
            ));
        }
        assert_eq!(fnv1a(&kinds), "66ae196389b47c90");

        let mut fields = String::new();
        for id in 1..=lang.field_count() {
            let id = u16::try_from(id).expect("field id fits u16");
            fields.push_str(&format!(
                "{} {}\n",
                id,
                lang.field_name_for_id(id).unwrap_or("")
            ));
        }
        assert_eq!(fnv1a(&fields), "806e760f417fd52e");
    }

    #[test]
    fn names_csharp_py_compares_with() {
        let lang = language();
        let named = [
            ("compilation_unit", 217),
            ("class_declaration", 232),
            ("record_declaration", 244),
            ("method_declaration", 264),
            ("invocation_expression", 395),
            ("member_access_expression", 410),
            ("object_creation_expression", 412),
            ("collection_expression", 425),
            ("implicit_object_creation_expression", 423),
            ("identifier", 449),
            ("ERROR", 65535),
            ("this_expression", 0),
            ("base_expression", 0),
            ("else_clause", 0),
            ("no_such_kind", 0),
        ];
        for (name, id) in named {
            assert_eq!(lang.id_for_node_kind(name, true), id, "named kind {name}");
        }
        let tokens = [
            ("using", 6),
            (";", 4),
            ("global", 5),
            ("static", 9),
            ("=", 8),
            ("struct", 29),
            ("abstract", 36),
            ("class", 27),
            ("no_such_token", 0),
        ];
        for (name, id) in tokens {
            assert_eq!(lang.id_for_node_kind(name, false), id, "token {name}");
        }
        let fields = [
            ("name", Some(14)),
            ("type", Some(23)),
            ("function", Some(11)),
            ("expression", Some(10)),
            ("no_such_field", None),
        ];
        for (name, id) in fields {
            assert_eq!(
                lang.field_id_for_name(name).map(u16::from),
                id,
                "field {name}"
            );
        }
    }

    #[test]
    fn two_calls_give_the_same_grammar() {
        assert_eq!(language(), language());
    }
}
