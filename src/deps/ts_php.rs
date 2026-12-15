//! Facade of the Python package `tree_sitter_php`, on the crate `tree-sitter-php` =0.25.2.
//! The grammar's version is behaviour (node kinds, child order, error recovery), so the pin is
//! exact; the library under it is pinned too (`tree-sitter` =0.26.11 in the root manifest).

/// `Language(tree_sitter_php.language_php())`: the grammar for PHP mixed with HTML, release 0.25.2,
/// ready for `crate::deps::ts::Parser::new`. One call stands for the two Python steps.
/// Never fails, takes no argument, reads nothing, prints nothing, keeps no state.
pub fn language() -> crate::deps::ts::Language {
    // `LANGUAGE_PHP` is the mixed PHP/HTML grammar (`language_php`), never `LANGUAGE_PHP_ONLY`.
    tree_sitter_php::LANGUAGE_PHP.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    fn parse(source: &[u8]) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language())
            .expect("the PHP grammar loads");
        parser.parse(source, None).expect("a language is set")
    }

    /// The probes' `dump`: one line per node, a node before its children, anonymous tokens too.
    fn dump(name: &str, source: &str) -> String {
        let bytes = source.as_bytes();
        let tree = parse(bytes);
        let root = tree.root_node();
        let has_error = if root.has_error() { "True" } else { "False" };
        let mut out = format!("## {name} bytes={} has_error={has_error}\n", bytes.len());
        let mut stack = vec![(root, 0usize)];
        while let Some((node, depth)) = stack.pop() {
            let start = node.start_position();
            let end = node.end_position();
            out.push_str(&format!(
                "{depth} {} [{},{}]-[{},{}] {}-{}",
                node.kind(),
                start.row,
                start.column,
                end.row,
                end.column,
                node.start_byte(),
                node.end_byte()
            ));
            if !node.is_named() {
                out.push_str(" anon");
            }
            if node.is_error() {
                out.push_str(" error");
            }
            if node.is_missing() {
                out.push_str(" missing");
            }
            if node.is_named() && node.child_count() == 0 {
                let text = node.utf8_text(bytes).expect("the source is UTF-8");
                out.push_str(&format!(" '{text}'"));
            }
            out.push('\n');
            let mut cursor = node.walk();
            let children: Vec<_> = node.children(&mut cursor).collect();
            for child in children.into_iter().rev() {
                stack.push((child, depth + 1));
            }
        }
        out
    }

    #[test]
    fn grammar_is_release_0_25_2() {
        let lang = language();
        assert_eq!(lang.abi_version(), 15);
        assert_eq!(lang.node_kind_count(), 433);
        assert_eq!(lang.field_count(), 31);
        assert_eq!(lang.name(), Some("php"));
    }

    #[test]
    fn kinds_php_py_compares_with() {
        let lang = language();
        let present = [
            "namespace_definition",
            "namespace_name",
            "namespace_use_declaration",
            "namespace_use_group",
            "namespace_use_clause",
            "qualified_name",
            "name",
            "class_declaration",
            "abstract_modifier",
            "interface_declaration",
            "trait_declaration",
            "enum_declaration",
            "function_definition",
            "method_declaration",
            "base_clause",
            "class_interface_clause",
            "object_creation_expression",
            "scoped_call_expression",
            "property_promotion_parameter",
            "type_list",
            "named_type",
            "comment",
            "formal_parameters",
            "simple_parameter",
            "variadic_parameter",
            "variable_name",
            "primitive_type",
            "program",
        ];
        assert_eq!(present.len(), 28);
        for kind in present {
            assert_ne!(
                lang.id_for_node_kind(kind, true),
                0,
                "kind {kind} is in the grammar"
            );
        }
        for kind in [
            "modifier",
            "namespace_aliasing_clause",
            "namespace_use_group_clause",
        ] {
            assert_eq!(
                lang.id_for_node_kind(kind, true),
                0,
                "kind {kind} is not in the grammar"
            );
        }
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert!(language() == language());
        let expected =
            "(program (php_tag) (class_declaration name: (name) body: (declaration_list)))";
        let first = parse(b"<?php\nclass A {}\n").root_node().to_sexp();
        let second = parse(b"<?php\nclass A {}\n").root_node().to_sexp();
        assert_eq!(first, expected);
        assert_eq!(second, expected);
    }

    #[test]
    fn it_is_the_grammar_for_php_mixed_with_html() {
        let tree = parse(b"<h1>x</h1>\n<?php echo 1; ?>\n<p>y</p>\n");
        assert_eq!(
            tree.root_node().to_sexp(),
            "(program (text) (php_tag) (echo_statement (integer)) (text_interpolation (php_end_tag) (text)))"
        );
        let tree = parse(b"class A {}\n");
        assert_eq!(tree.root_node().to_sexp(), "(program (text))");
        assert!(!tree.root_node().has_error());
        assert_eq!(
            dump("empty", ""),
            "## empty bytes=0 has_error=False\n0 program [0,0]-[0,0] 0-0 ''\n"
        );
    }

    const USE_ALIAS: &str = r"## use_alias bytes=32 has_error=False
0 program [0,0]-[2,0] 0-32
1 php_tag [0,0]-[0,5] 0-5 '<?php'
1 namespace_use_declaration [1,0]-[1,25] 6-31
2 use [1,0]-[1,3] 6-9 anon
2 namespace_use_clause [1,4]-[1,24] 10-30
3 qualified_name [1,4]-[1,19] 10-25
4 namespace_name [1,4]-[1,14] 10-20
5 name [1,4]-[1,7] 10-13 'App'
5 \ [1,7]-[1,8] 13-14 anon
5 name [1,8]-[1,14] 14-20 'Models'
4 \ [1,14]-[1,15] 20-21 anon
4 name [1,15]-[1,19] 21-25 'User'
3 as [1,20]-[1,22] 26-28 anon
3 name [1,23]-[1,24] 29-30 'U'
2 ; [1,24]-[1,25] 30-31 anon
";

    const USE_GROUP: &str = r"## use_group bytes=40 has_error=False
0 program [0,0]-[2,0] 0-40
1 php_tag [0,0]-[0,5] 0-5 '<?php'
1 namespace_use_declaration [1,0]-[1,33] 6-39
2 use [1,0]-[1,3] 6-9 anon
2 namespace_name [1,4]-[1,14] 10-20
3 name [1,4]-[1,7] 10-13 'App'
3 \ [1,7]-[1,8] 13-14 anon
3 name [1,8]-[1,14] 14-20 'Models'
2 \ [1,14]-[1,15] 20-21 anon
2 namespace_use_group [1,15]-[1,32] 21-38
3 { [1,15]-[1,16] 21-22 anon
3 namespace_use_clause [1,16]-[1,20] 22-26
4 name [1,16]-[1,20] 22-26 'User'
3 , [1,20]-[1,21] 26-27 anon
3 namespace_use_clause [1,22]-[1,31] 28-37
4 name [1,22]-[1,26] 28-32 'Post'
4 as [1,27]-[1,29] 33-35 anon
4 name [1,30]-[1,31] 36-37 'P'
3 } [1,31]-[1,32] 37-38 anon
2 ; [1,32]-[1,33] 38-39 anon
";

    const HEREDOC: &str = r"## heredoc bytes=56 has_error=False
0 program [0,0]-[5,0] 0-56
1 php_tag [0,0]-[0,5] 0-5 '<?php'
1 expression_statement [1,0]-[3,4] 6-41
2 assignment_expression [1,0]-[3,3] 6-40
3 variable_name [1,0]-[1,2] 6-8
4 $ [1,0]-[1,1] 6-7 anon
4 name [1,1]-[1,2] 7-8 's'
3 = [1,3]-[1,4] 9-10 anon
3 heredoc [1,5]-[3,3] 11-40
4 <<< [1,5]-[1,8] 11-14 anon
4 heredoc_start [1,8]-[1,11] 14-17 'EOT'
4 heredoc_body [1,11]-[2,18] 17-36
5 string_content [2,0]-[2,18] 18-36 'class NotAClass {}'
4 heredoc_end [3,0]-[3,3] 37-40 'EOT'
2 ; [3,3]-[3,4] 40-41 anon
1 class_declaration [4,0]-[4,13] 42-55
2 class [4,0]-[4,5] 42-47 anon
2 name [4,6]-[4,10] 48-52 'Real'
2 declaration_list [4,11]-[4,13] 53-55
3 { [4,11]-[4,12] 53-54 anon
3 } [4,12]-[4,13] 54-55 anon
";

    const BROKEN_UNCLOSED: &str = r"## broken_unclosed bytes=44 has_error=True
0 program [0,0]-[3,0] 0-44
1 php_tag [0,0]-[0,5] 0-5 '<?php'
1 ERROR [1,0]-[2,17] 6-43 error
2 class [1,0]-[1,5] 6-11 anon
2 name [1,6]-[1,7] 12-13 'A'
2 base_clause [1,8]-[1,17] 14-23
3 extends [1,8]-[1,15] 14-21 anon
3 name [1,16]-[1,17] 22-23 'B'
2 { [1,18]-[1,19] 24-25 anon
2 function [2,4]-[2,12] 30-38 anon
2 name [2,13]-[2,14] 39-40 'f'
2 ( [2,14]-[2,15] 40-41 anon
2 { [2,16]-[2,17] 42-43 anon
";

    #[test]
    fn use_statements_have_the_shapes_php_py_reads() {
        assert_eq!(
            dump("use_alias", "<?php\nuse App\\Models\\User as U;\n"),
            USE_ALIAS
        );
        assert_eq!(
            dump("use_group", "<?php\nuse App\\Models\\{User, Post as P};\n"),
            USE_GROUP
        );
    }

    #[test]
    fn scanner_reads_heredoc() {
        let source = "<?php\n$s = <<<EOT\nclass NotAClass {}\nEOT;\nclass Real {}\n";
        assert_eq!(dump("heredoc", source), HEREDOC);
    }

    #[test]
    fn broken_code_gives_error_nodes_not_a_failure() {
        let source = "<?php\nclass A extends B {\n    function f( {\n";
        assert_eq!(dump("broken_unclosed", source), BROKEN_UNCLOSED);
    }
}
