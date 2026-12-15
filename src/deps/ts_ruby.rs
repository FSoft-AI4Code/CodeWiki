//! `tree_sitter_ruby` of Python: the Ruby grammar, release 0.23.1.
//!
//! The crate is `tree-sitter-ruby`, pinned to `=0.23.1`: the release of the Python package, so the same
//! parser tables and the same scanner, and the same trees node for node. Another release may name or nest
//! nodes another way, and the Ruby analyzer would then find other components. Only this file names the crate.

/// `Language(tree_sitter_ruby.language())`: the Ruby grammar.
pub fn language() -> crate::deps::ts::Language {
    tree_sitter_ruby::LANGUAGE.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    fn parse(source: &[u8]) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language())
            .expect("the Ruby grammar loads");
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
    fn grammar_is_release_0_23_1() {
        let l = language();
        assert_eq!(l.abi_version(), 14);
        assert_eq!(l.node_kind_count(), 351);
        assert_eq!(l.field_count(), 32);
        assert_eq!(l.parse_state_count(), 5989);
        assert_eq!(l.name(), None);
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language(), language());
    }

    #[test]
    fn kind_and_field_ids() {
        let l = language();
        // The kinds ruby.py compares `node.type` with (named nodes).
        for (kind, id) in [
            ("program", 157),
            ("class", 181),
            ("module", 184),
            ("singleton_class", 183),
            ("method", 163),
            ("singleton_method", 164),
            ("call", 265),
            ("body_statement", 249),
            ("comment", 107),
            ("constant", 117),
            ("scope_resolution", 260),
            ("identifier", 1),
            ("self", 114),
            ("assignment", 276),
            ("string", 314),
            ("string_content", 138),
            ("optional_parameter", 180),
            ("keyword_parameter", 179),
            ("splat_parameter", 175),
            ("hash_splat_parameter", 176),
            ("block_parameter", 178),
            ("method_parameters", 169),
            ("argument_list", 267),
            ("superclass", 182),
            ("destructured_parameter", 349),
            ("forward_parameter", 174),
            ("hash_splat_nil", 177),
            ("ERROR", 65535),
            ("no_such_kind", 0),
        ] {
            assert_eq!(l.id_for_node_kind(kind, true), id, "{kind}");
        }
        // The same words as keyword tokens: `class` and `module` are both, `self` is a named node only.
        for (kind, id) in [
            ("class", 25),
            ("module", 27),
            ("self", 0),
            ("def", 8),
            ("end", 13),
            ("<", 26),
            ("::", 12),
            (".", 11),
            ("&.", 59),
            ("(", 9),
            ("no_such_token", 0),
        ] {
            assert_eq!(l.id_for_node_kind(kind, false), id, "{kind}");
        }
        for (field, id) in [
            ("name", Some(21)),
            ("body", Some(7)),
            ("superclass", Some(30)),
            ("object", Some(22)),
            ("parameters", Some(25)),
            ("method", Some(20)),
            ("receiver", Some(27)),
            ("arguments", Some(4)),
            ("left", Some(18)),
            ("right", Some(28)),
            ("no_such_field", None),
        ] {
            assert_eq!(l.field_id_for_name(field).map(|f| f.get()), id, "{field}");
        }
        let fields: Vec<_> = (1..=32).map(|i| l.field_name_for_id(i)).collect();
        assert_eq!(
            fields,
            [
                "alias",
                "alternative",
                "alternatives",
                "arguments",
                "begin",
                "block",
                "body",
                "class",
                "clauses",
                "condition",
                "consequence",
                "else",
                "end",
                "exceptions",
                "guard",
                "handler",
                "key",
                "left",
                "locals",
                "method",
                "name",
                "object",
                "operand",
                "operator",
                "parameters",
                "pattern",
                "receiver",
                "right",
                "scope",
                "superclass",
                "value",
                "variable"
            ]
            .map(Some)
        );
        assert_eq!(l.node_kind_for_id(181), Some("class"));
        assert_eq!(l.node_kind_for_id(25), Some("class"));
        assert!(l.node_kind_is_named(181));
        assert!(!l.node_kind_is_named(25));
        assert_eq!(l.node_kind_for_id(350), Some("lambda_parameters"));
    }

    #[test]
    fn parses_a_class_with_a_method() {
        let tree = parse(
            b"# A stack.\nclass Stack < Base\n  def push(item)\n    @items << item\n  end\nend\n",
        );
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().to_sexp(), "(program (comment) (class name: (constant) superclass: (superclass (constant)) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (binary left: (instance_variable) right: (identifier)))))))");
    }

    #[test]
    fn class_and_module_are_a_node_and_a_word() {
        let tree = parse(b"module M\n  class C < B\n    def self.make; new; end\n  end\nend\n");
        assert!(!tree.root_node().has_error());
        let expected: Vec<(usize, &str, bool)> = vec![
            (0, "program", true),
            (1, "module", true),
            (2, "module", false),
            (2, "constant", true),
            (2, "body_statement", true),
            (3, "class", true),
            (4, "class", false),
            (4, "constant", true),
            (4, "superclass", true),
            (5, "<", false),
            (5, "constant", true),
            (4, "body_statement", true),
            (5, "singleton_method", true),
            (6, "def", false),
            (6, "self", true),
            (6, ".", false),
            (6, "identifier", true),
            (6, ";", false),
            (6, "body_statement", true),
            (7, "identifier", true),
            (7, ";", false),
            (6, "end", false),
            (4, "end", false),
            (2, "end", false),
        ];
        let got = kinds(&tree);
        let got: Vec<(usize, &str, bool)> =
            got.iter().map(|(d, k, n)| (*d, k.as_str(), *n)).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn scanner_reads_heredocs_comments_and_end_data() {
        // A `def` inside a heredoc is text, not a method.
        let tree = parse(b"def f\n  a = <<~EOS\n    def not_code; end\n  EOS\nend\n");
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().to_sexp(), "(program (method name: (identifier) body: (body_statement (assignment left: (identifier) right: (heredoc_beginning)) (heredoc_body (heredoc_content) (heredoc_end)))))");

        // A `=begin` block is one comment; what comes after `__END__` is not parsed.
        let tree = parse(b"=begin\ndef hidden_in_comment; end\n=end\nBEGIN { setup }\ndef visible; end\n__END__\ndef after_end; end\nclass AfterEnd; end\n");
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().to_sexp(), "(program (comment) (begin_block (identifier)) (method name: (identifier)) (uninterpreted))");
    }

    #[test]
    fn broken_code_gives_error_nodes_not_a_failure() {
        // No `end`: the root is an ERROR node, with no `class`, `module` or `method` node under it.
        let tree = parse(b"module A\n  class B < C\n    def f(x)\n      g(x)\n");
        assert!(tree.root_node().has_error());
        assert_eq!(tree.root_node().kind(), "ERROR");
        assert_eq!(count_parse_errors(&tree), 1);
        assert_eq!(tree.root_node().to_sexp(), "(ERROR (constant) (constant) (superclass (constant)) (identifier) (method_parameters (identifier)) (call method: (identifier) arguments: (argument_list (identifier))))");

        let tree = parse(b"class A\n  def f; end }\n  def g) ; end\nend\n@@ $ ]\ndef h; end\n");
        assert!(tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 4);
        assert_eq!(tree.root_node().to_sexp(), "(program (class name: (constant) (ERROR (method name: (identifier))) body: (body_statement (method name: (identifier) (ERROR)))) (ERROR (UNEXPECTED ' ')) (method name: (identifier)))");

        let tree = parse(b"");
        assert!(!tree.root_node().has_error());
        assert_eq!(count_parse_errors(&tree), 0);
        assert_eq!(tree.root_node().to_sexp(), "(program)");
    }

    #[test]
    fn shapes_the_analyzer_leans_on() {
        // An empty class has no `body`; an endless method's body is the expression; `private def` puts the
        // method in an argument list; a bare word is an identifier, not a call; `obj.()` has no `method`;
        // `||=` is an operator_assignment.
        let tree = parse(
            b"class E; end\ndef f(x) = x * 2\nprivate def x; end\nhelper\nobj.()\nw ||= X.new\n",
        );
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().to_sexp(), "(program (class name: (constant)) (method name: (identifier) parameters: (method_parameters (identifier)) body: (binary left: (identifier) right: (integer))) (call method: (identifier) arguments: (argument_list (method name: (identifier)))) (identifier) (call receiver: (identifier) arguments: (argument_list)) (operator_assignment left: (identifier) right: (call receiver: (constant) method: (identifier))))");
    }
}
