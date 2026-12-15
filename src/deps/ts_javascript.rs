//! Facade of the Python package `tree_sitter_javascript` 0.21.4: the JavaScript grammar.
//!
//! There is no crate for this release that builds with the library crate `tree-sitter` 0.26 (the
//! two ask for two different `cc`), and a later crate is another grammar that gives other trees.
//! So the grammar's own C files of release 0.21.4 are kept, unchanged, in
//! `vendor/tree-sitter-javascript-0.21.4/` (see SOURCES.txt there), and the root `build.rs` compiles
//! them into the program. It renames the C names `tree_sitter_javascript...` to
//! `tree_sitter_javascript_0_21_4...`, which keeps this grammar apart from the pack's JavaScript
//! grammar (the one Vue files get).
//!
//! The grammar's release is behaviour: its node kinds, fields and error recovery decide what the
//! JavaScript analyzer finds. Nothing here repairs a tree. The library under it is pinned too
//! (`tree-sitter` =0.26.11 in the root manifest): 0.26.12 and later read some broken JavaScript
//! another way.

use tree_sitter_language::LanguageFn;

extern "C" {
    /// `tree_sitter_javascript` of the grammar's parser.c, under the name build.rs gives it.
    fn tree_sitter_javascript_0_21_4() -> *const ();
}

/// `Language(tree_sitter_javascript.language())`: the JavaScript grammar of tree-sitter-javascript
/// 0.21.4, ready for `crate::deps::ts::Parser::new`. One call stands for the two Python steps
/// (`language()` gives an int, `Language(int)` wraps it).
/// Never fails, takes no argument, reads nothing, prints nothing, keeps no state.
/// Every call gives the same grammar (two results compare equal).
pub fn language() -> crate::deps::ts::Language {
    // SAFETY: the function is the grammar's entry point, compiled into this program by build.rs.
    // It takes no argument and returns a pointer to the grammar's constant table, which lives as
    // long as the program.
    let grammar = unsafe { LanguageFn::from_raw(tree_sitter_javascript_0_21_4) };
    grammar.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    /// Parses `source` with the library crate's own parser (the test module only).
    fn parse(source: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language())
            .expect("the grammar (ABI 14) loads in the library");
        parser
            .parse(source.as_bytes(), None)
            .expect("a parser with a language gives a tree")
    }

    #[test]
    fn it_is_the_grammar_of_the_python_package() {
        let lang = language();
        assert_eq!(lang.abi_version(), 14);
        assert_eq!(lang.node_kind_count(), 269);
        assert_eq!(lang.field_count(), 38);
        assert_eq!(lang.parse_state_count(), 1694);
        assert_eq!(lang.name(), None);
    }

    #[test]
    fn the_names_the_analyzer_reads_are_known() {
        let lang = language();
        let kinds: [(&str, u16); 24] = [
            ("program", 136),
            ("class_declaration", 201),
            ("function_declaration", 204),
            ("generator_function_declaration", 206),
            ("export_statement", 137),
            ("lexical_declaration", 154),
            ("variable_declarator", 155),
            ("class_body", 233),
            ("method_definition", 239),
            ("field_definition", 234),
            ("class_heritage", 202),
            ("arrow_function", 207),
            ("function_expression", 203),
            ("formal_parameters", 235),
            ("call_expression", 208),
            ("new_expression", 209),
            ("await_expression", 210),
            ("member_expression", 211),
            ("identifier", 1),
            ("property_identifier", 265),
            ("comment", 112),
            ("this", 121),
            ("super", 122),
            ("ERROR", 65535),
        ];
        for (kind, id) in kinds {
            assert_eq!(lang.id_for_node_kind(kind, true), id, "kind {kind}");
            assert_eq!(lang.node_kind_for_id(id), Some(kind), "id {id}");
        }
        // TypeScript names and made-up names: Python gives None, the library crate gives 0.
        for kind in [
            "abstract_class_declaration",
            "interface_declaration",
            "type_identifier",
            "no_such_kind",
        ] {
            assert_eq!(lang.id_for_node_kind(kind, true), 0, "kind {kind}");
            assert_eq!(lang.id_for_node_kind(kind, false), 0, "kind {kind}");
        }
        assert_eq!(lang.id_for_node_kind("meta", false), 0);
        assert_eq!(lang.field_id_for_name("object").map(|f| f.get()), Some(27));
        assert_eq!(
            lang.field_id_for_name("property").map(|f| f.get()),
            Some(34)
        );
        assert_eq!(lang.field_id_for_name("no_such_field"), None);
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language(), language());
    }

    #[test]
    fn it_gives_the_trees_of_the_python_package() {
        // (case, source, `str(root_node)` of Python, `root_node.has_error` of Python),
        // from the probes p2a, p2e and p4c, p4d (recorded on the Python package).
        let cases: [(&str, &str, &str, bool); 7] = [
            (
                "empty",
                "",
                "(program)",
                false,
            ),
            (
                "constructor_fixture",
                "class A {\n  constructor(x) { this.v = parse(x); }\n}\nfunction parse(x) { return x; }\n",
                "(program (class_declaration name: (identifier) body: (class_body member: (method_definition name: (property_identifier) parameters: (formal_parameters (identifier)) body: (statement_block (expression_statement (assignment_expression left: (member_expression object: (this) property: (property_identifier)) right: (call_expression function: (identifier) arguments: (arguments (identifier))))))))) (function_declaration name: (identifier) parameters: (formal_parameters (identifier)) body: (statement_block (return_statement (identifier)))))",
                false,
            ),
            (
                "for_header_jsdoc",
                "class Foo {}\nfunction f() {\n  for (/** @type {Foo} */ i = g(); i < 2; i++) {}\n}\n",
                "(program (class_declaration name: (identifier) body: (class_body)) (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block (for_statement (comment) initializer: (expression_statement (assignment_expression left: (identifier) right: (call_expression function: (identifier) arguments: (arguments)))) condition: (expression_statement (binary_expression left: (identifier) right: (number))) increment: (update_expression argument: (identifier)) body: (statement_block)))))",
                false,
            ),
            (
                "for_of_newlines",
                "function f() {\n  for (const x\n    of list()) { use(x); }\n  for (const y\n    in obj) { use(y); }\n  for (\n    const z of more()\n  ) { use(z); }\n}\n",
                "(program (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block (for_statement initializer: (lexical_declaration (variable_declarator name: (identifier))) condition: (expression_statement (identifier) (MISSING \";\")) increment: (call_expression function: (identifier) arguments: (arguments)) body: (statement_block (expression_statement (call_expression function: (identifier) arguments: (arguments (identifier)))))) (for_in_statement left: (identifier) right: (identifier) body: (statement_block (expression_statement (call_expression function: (identifier) arguments: (arguments (identifier)))))) (for_in_statement left: (identifier) right: (call_expression function: (identifier) arguments: (arguments)) body: (statement_block (expression_statement (call_expression function: (identifier) arguments: (arguments (identifier)))))))))",
                true,
            ),
            (
                "import_meta",
                "const here = import.meta.url;\nfunction f() { import.meta.resolve('x'); import.meta.env.MODE.trim(); return new URL('.', import.meta.url); }\n",
                "(program (lexical_declaration (variable_declarator name: (identifier) value: (member_expression object: (member_expression object: (import) property: (property_identifier)) property: (property_identifier)))) (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block (expression_statement (call_expression function: (member_expression object: (member_expression object: (import) property: (property_identifier)) property: (property_identifier)) arguments: (arguments (string (string_fragment))))) (expression_statement (call_expression function: (member_expression object: (member_expression object: (member_expression object: (member_expression object: (import) property: (property_identifier)) property: (property_identifier)) property: (property_identifier)) property: (property_identifier)) arguments: (arguments))) (return_statement (new_expression constructor: (identifier) arguments: (arguments (string (string_fragment)) (member_expression object: (member_expression object: (import) property: (property_identifier)) property: (property_identifier))))))))",
                false,
            ),
            (
                "newline_before_template",
                "function f() {\n  const a = tag\n  `text`\n  go()\n  `more ${x}`.trim()\n}\n",
                "(program (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block (lexical_declaration (variable_declarator name: (identifier) value: (identifier))) (expression_statement (template_string (string_fragment))) (expression_statement (call_expression function: (identifier) arguments: (arguments))) (expression_statement (call_expression function: (member_expression object: (template_string (string_fragment) (template_substitution (identifier))) property: (property_identifier)) arguments: (arguments))))))",
                false,
            ),
            (
                "new_member_template",
                "function f() {\n  new a.B`x`;\n}\n",
                "(program (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block (expression_statement (call_expression function: (new_expression constructor: (member_expression object: (identifier) property: (property_identifier))) arguments: (template_string (string_fragment)))))))",
                false,
            ),
        ];
        for (case, source, sexp, has_error) in cases {
            let tree = parse(source);
            let root = tree.root_node();
            assert_eq!(root.to_sexp(), sexp, "case {case}");
            assert_eq!(root.has_error(), has_error, "case {case}");
        }
    }

    #[test]
    fn a_jsx_child_after_a_line_break_starts_on_the_row_before() {
        // Case `jsx_comment_jsdoc` of probe p4b: the `{` after the line break starts right after
        // the `<b>x</b>` before it (a later grammar: byte 72, row 5).
        let source = "class Foo {}\nfunction App() {\n  return (\n    <div>\n      <b>x</b>\n      {/** @type {Foo} */}\n      <i>y</i>\n    </div>\n  );\n}\n";
        let tree = parse(source);
        let mut found = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.kind() == "jsx_expression" {
                found.push(node);
            }
            let mut cursor = node.walk();
            stack.extend(node.children(&mut cursor));
        }
        assert_eq!(found.len(), 1);
        let node = found[0];
        assert_eq!(node.start_byte(), 65);
        assert_eq!(node.end_byte(), 92);
        assert_eq!(node.start_position().row, 4);
        assert_eq!(node.start_position().column, 14);
    }

    #[test]
    fn broken_code_is_read_as_the_python_library_reads_it() {
        // Case `only_garbage` of probe p3b.
        let tree = parse(")]}'\n@@@ ### $$$\n");
        let root = tree.root_node();
        assert_eq!(
            root.to_sexp(),
            "(program (ERROR decorator: (decorator (ERROR (UNEXPECTED '#')) (identifier))))"
        );
        assert!(root.has_error());
    }
}
