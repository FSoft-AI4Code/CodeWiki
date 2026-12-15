//! Facade of the Python package `tree_sitter_scala`, on the crate `tree-sitter-scala` =0.23.4.
//!
//! It hands out the Scala grammar and nothing else. Parsing is the facade `crate::deps::ts`.
//!
//! The pins are behaviour. The Scala analyzer finds its components by the node kinds, the fields and
//! the error recovery of grammar 0.23.4 (the release requirements.txt pins), run by the library
//! `tree-sitter` =0.26.11. A newer grammar names and nests nodes another way. The library from 0.26.12
//! on recovers from broken code another way: `class Wrong Right&` is then a class named `Wrong`, where
//! Python reads `Right`. The test `broken_code_recovers_as_python_does` holds that pin: never raise
//! either version without running the tests of this file.

/// `Language(tree_sitter_scala.language())`: the Scala grammar of tree-sitter-scala 0.23.4, ready for
/// `crate::deps::ts::Parser::new`. One call stands for the two Python steps. It cannot fail and keeps
/// no state; every call gives the same grammar.
pub fn language() -> crate::deps::ts::Language {
    tree_sitter_scala::LANGUAGE.into()
}

#[cfg(test)]
mod tests {
    use super::language;

    /// `Parser(Language(tree_sitter_scala.language())).parse(source)`, with the library's own parser.
    fn parse(source: &[u8]) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language())
            .expect("the Scala grammar loads");
        parser.parse(source, None).expect("a language is set")
    }

    /// Python's `str(tree.root_node)`.
    fn sexp(source: &[u8]) -> String {
        parse(source).root_node().to_sexp()
    }

    /// Every node, a node before its children, the children in their order, words and brackets too:
    /// `{depth} {kind} [{row},{column}]-[{row},{column}] {start byte}-{end byte}`, then ` anon` for an
    /// unnamed node, ` error` for an ERROR node, ` missing` for a missing token, ` field={name}` for the
    /// field it has in its parent. The first line is `## {name} bytes={n} has_error={true|false}`.
    fn dump(name: &str, source: &[u8]) -> String {
        let tree = parse(source);
        let root = tree.root_node();
        let mut out = format!(
            "## {name} bytes={} has_error={}\n",
            source.len(),
            root.has_error()
        );
        let mut stack: Vec<(tree_sitter::Node, usize, Option<&'static str>)> =
            vec![(root, 0, None)];
        while let Some((node, depth, field)) = stack.pop() {
            let (start, end) = (node.start_position(), node.end_position());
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
            if let Some(field) = field {
                out.push_str(" field=");
                out.push_str(field);
            }
            out.push('\n');
            for index in (0..node.child_count()).rev() {
                let child = node.child(index as u32).expect("a child at each index");
                stack.push((child, depth + 1, node.field_name_for_child(index as u32)));
            }
        }
        out
    }

    /// What scala.py reads of each definition: `{kind} {text of the name field} {first line}-{last line}`
    /// (`<none>` when the node has no `name` field), in the order of the tree.
    fn definitions(source: &[u8]) -> Vec<String> {
        const KINDS: [&str; 7] = [
            "class_definition",
            "trait_definition",
            "object_definition",
            "package_object",
            "enum_definition",
            "function_definition",
            "function_declaration",
        ];
        let tree = parse(source);
        let mut out = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if KINDS.contains(&node.kind()) {
                let name = match node.child_by_field_name("name") {
                    Some(name) => String::from_utf8_lossy(&source[name.byte_range()]).into_owned(),
                    None => "<none>".to_string(),
                };
                out.push(format!(
                    "{} {} {}-{}",
                    node.kind(),
                    name,
                    node.start_position().row + 1,
                    node.end_position().row + 1
                ));
            }
            for index in (0..node.child_count()).rev() {
                stack.push(node.child(index as u32).expect("a child at each index"));
            }
        }
        out
    }

    #[test]
    fn grammar_is_release_0_23_4() {
        let language = language();
        assert_eq!(language.abi_version(), 14);
        assert_eq!(language.node_kind_count(), 344);
        assert_eq!(language.field_count(), 32);
        assert_eq!(language.parse_state_count(), 19568);
        assert_eq!(language.name(), None);
    }

    #[test]
    fn kind_and_field_ids() {
        let language = language();
        // Named kinds: the ones scala.py compares `node.type` with, and some it meets without naming.
        let named: [(&str, u16); 35] = [
            ("compilation_unit", 109),
            ("class_definition", 131),
            ("trait_definition", 135),
            ("object_definition", 129),
            ("package_object", 120),
            ("enum_definition", 111),
            ("function_definition", 165),
            ("function_declaration", 166),
            ("class_parameter", 190),
            ("class_parameters", 187),
            ("parameter", 191),
            ("parameters", 188),
            ("val_definition", 157),
            ("var_definition", 161),
            ("instance_expression", 255),
            ("call_expression", 252),
            ("field_expression", 254),
            ("identifier", 269),
            ("type_identifier", 343),
            ("generic_type", 213),
            ("stable_identifier", 212),
            ("block", 195),
            ("block_comment", 295),
            ("comment", 293),
            ("indented_block", 196),
            ("template_body", 146),
            ("extends_clause", 185),
            ("stable_type_identifier", 211),
            ("val_declaration", 158),
            ("var_declaration", 160),
            ("given_definition", 171),
            ("extension_definition", 170),
            ("enum_case_definitions", 114),
            ("operator_identifier", 77),
            ("ERROR", 65535),
        ];
        for (kind, id) in named {
            assert_eq!(language.id_for_node_kind(kind, true), id, "{kind}");
            assert_eq!(language.node_kind_for_id(id), Some(kind), "{kind}");
        }
        // Words of the language: unnamed kinds.
        let words: [(&str, u16); 12] = [
            ("class", 18),
            ("trait", 19),
            ("object", 10),
            ("enum", 2),
            ("def", 41),
            ("val", 36),
            ("var", 39),
            ("extends", 56),
            ("with", 43),
            ("new", 33),
            ("case", 6),
            ("this", 34),
        ];
        for (word, id) in words {
            assert_eq!(language.id_for_node_kind(word, false), id, "{word}");
        }
        // A name the grammar does not have gives 0 (Python: None), never a failure.
        assert_eq!(language.id_for_node_kind("no_such_kind", true), 0);
        assert_eq!(language.id_for_node_kind("no_such_token", false), 0);
        // The fields scala.py asks for.
        let fields: [(&str, u16); 12] = [
            ("name", 20),
            ("extend", 13),
            ("parameters", 23),
            ("class_parameters", 7),
            ("body", 5),
            ("type", 29),
            ("pattern", 25),
            ("value", 32),
            ("function", 16),
            ("field", 15),
            ("return_type", 26),
            ("arguments", 3),
        ];
        for (field, id) in fields {
            assert_eq!(
                language.field_id_for_name(field).map(|f| f.get()),
                Some(id),
                "{field}"
            );
            assert_eq!(language.field_name_for_id(id), Some(field), "{field}");
        }
        assert_eq!(language.field_id_for_name("no_such_field"), None);
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language(), language());
        // tests/test_scala_analyzer.py, test_curried_method_parameters_are_not_truncated: each call of
        // `parse` asks for the grammar again.
        let source = b"class Curried {\n  def add(x: Int)(y: Int): Int = x + y\n}\n";
        assert_eq!(sexp(source), sexp(source));
        assert_eq!(
            sexp(source),
            r#"(compilation_unit (class_definition name: (identifier) body: (template_body (function_definition name: (identifier) parameters: (parameters (parameter name: (identifier) type: (type_identifier))) parameters: (parameters (parameter name: (identifier) type: (type_identifier))) return_type: (type_identifier) body: (infix_expression left: (identifier) operator: (operator_identifier) right: (identifier))))))"#
        );
    }

    #[test]
    fn shapes_scala_py_reads() {
        // Constructor parameters, base types under one `extends_clause`, two parameter groups, `new`,
        // a call through `.`. The words `class`, `extends`, `with`, `def`, `new` are unnamed children.
        assert_eq!(
            dump("shapes", b"class A(x: Foo) extends B with C { def f(a: Int)(b: Bar): Unit = new D().go() }\n"),
            r#"## shapes bytes=80 has_error=false
0 compilation_unit [0,0]-[1,0] 0-80
1 class_definition [0,0]-[0,79] 0-79
2 class [0,0]-[0,5] 0-5 anon
2 identifier [0,6]-[0,7] 6-7 field=name
2 class_parameters [0,7]-[0,15] 7-15 field=class_parameters
3 ( [0,7]-[0,8] 7-8 anon
3 class_parameter [0,8]-[0,14] 8-14
4 identifier [0,8]-[0,9] 8-9 field=name
4 : [0,9]-[0,10] 9-10 anon
4 type_identifier [0,11]-[0,14] 11-14 field=type
3 ) [0,14]-[0,15] 14-15 anon
2 extends_clause [0,16]-[0,32] 16-32 field=extend
3 extends [0,16]-[0,23] 16-23 anon
3 type_identifier [0,24]-[0,25] 24-25 field=type
3 with [0,26]-[0,30] 26-30 anon field=type
3 type_identifier [0,31]-[0,32] 31-32 field=type
2 template_body [0,33]-[0,79] 33-79 field=body
3 { [0,33]-[0,34] 33-34 anon
3 function_definition [0,35]-[0,77] 35-77
4 def [0,35]-[0,38] 35-38 anon
4 identifier [0,39]-[0,40] 39-40 field=name
4 parameters [0,40]-[0,48] 40-48 field=parameters
5 ( [0,40]-[0,41] 40-41 anon
5 parameter [0,41]-[0,47] 41-47
6 identifier [0,41]-[0,42] 41-42 field=name
6 : [0,42]-[0,43] 42-43 anon
6 type_identifier [0,44]-[0,47] 44-47 field=type
5 ) [0,47]-[0,48] 47-48 anon
4 parameters [0,48]-[0,56] 48-56 field=parameters
5 ( [0,48]-[0,49] 48-49 anon
5 parameter [0,49]-[0,55] 49-55
6 identifier [0,49]-[0,50] 49-50 field=name
6 : [0,50]-[0,51] 50-51 anon
6 type_identifier [0,52]-[0,55] 52-55 field=type
5 ) [0,55]-[0,56] 55-56 anon
4 : [0,56]-[0,57] 56-57 anon
4 type_identifier [0,58]-[0,62] 58-62 field=return_type
4 = [0,63]-[0,64] 63-64 anon
4 call_expression [0,65]-[0,77] 65-77 field=body
5 field_expression [0,65]-[0,75] 65-75 field=function
6 instance_expression [0,65]-[0,72] 65-72 field=value
7 new [0,65]-[0,68] 65-68 anon
7 type_identifier [0,69]-[0,70] 69-70
7 arguments [0,70]-[0,72] 70-72 field=arguments
8 ( [0,70]-[0,71] 70-71 anon
8 ) [0,71]-[0,72] 71-72 anon
6 . [0,72]-[0,73] 72-73 anon
6 identifier [0,73]-[0,75] 73-75 field=field
5 arguments [0,75]-[0,77] 75-77 field=arguments
6 ( [0,75]-[0,76] 75-76 anon
6 ) [0,76]-[0,77] 76-77 anon
3 } [0,78]-[0,79] 78-79 anon
"#
        );
        // A qualified base type is a `stable_type_identifier`; `def this(..)` is a function named `this`;
        // `this` as a receiver is an `identifier`.
        assert_eq!(
            sexp(b"class A extends pkg.Base {\n  def this(x: Int) = this()\n  def f(): Unit = this.g()\n}\n"),
            r#"(compilation_unit (class_definition name: (identifier) extend: (extends_clause type: (stable_type_identifier (identifier) (type_identifier))) body: (template_body (function_definition name: (identifier) parameters: (parameters (parameter name: (identifier) type: (type_identifier))) body: (call_expression function: (identifier) arguments: (arguments))) (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (call_expression function: (field_expression value: (identifier) field: (identifier)) arguments: (arguments))))))"#
        );
        assert_eq!(definitions(b"class A extends pkg.Base {\n  def this(x: Int) = this()\n  def f(): Unit = this.g()\n}\n"), ["class_definition A 1-4", "function_definition this 2-2", "function_definition f 3-3"]);
    }

    #[test]
    fn scanner_reads_indentation_strings_and_nested_comments() {
        // A Scala 3 body under `=` is an `indented_block`, not a `block`; `s"..."` is read by the scanner.
        assert_eq!(
            sexp(b"object Main:\n  def run(s: Service): Unit =\n    val r = s.call()\n    println(s\"got $r ${r.size}\")\n"),
            r#"(compilation_unit (object_definition name: (identifier) body: (template_body (function_definition name: (identifier) parameters: (parameters (parameter name: (identifier) type: (type_identifier))) return_type: (type_identifier) body: (indented_block (val_definition pattern: (identifier) value: (call_expression function: (field_expression value: (identifier) field: (identifier)) arguments: (arguments))) (call_expression function: (identifier) arguments: (arguments (interpolated_string_expression interpolator: (identifier) (interpolated_string (interpolation (identifier)) (interpolation (block (field_expression value: (identifier) field: (identifier)))))))))))))"#
        );
        assert_eq!(definitions(b"object Main:\n  def run(s: Service): Unit =\n    val r = s.call()\n    println(s\"got $r ${r.size}\")\n"), ["object_definition Main 1-5", "function_definition run 2-5"]);
        // A comment in a comment is a `block_comment` child of the outer one.
        assert_eq!(
            sexp(b"/* a /* b */ c */\ntrait T { def f(): Unit }\n"),
            r#"(compilation_unit (block_comment (block_comment)) (trait_definition name: (identifier) body: (template_body (function_declaration name: (identifier) parameters: (parameters) return_type: (type_identifier)))))"#
        );
        // A lone `\r` ends a statement but starts no row.
        assert_eq!(
            dump("cr_only", b"class A {\r  def f(): Unit = ()\r}\r"),
            r#"## cr_only bytes=33 has_error=false
0 compilation_unit [0,0]-[0,33] 0-33
1 class_definition [0,0]-[0,32] 0-32
2 class [0,0]-[0,5] 0-5 anon
2 identifier [0,6]-[0,7] 6-7 field=name
2 template_body [0,8]-[0,32] 8-32 field=body
3 { [0,8]-[0,9] 8-9 anon
3 function_definition [0,12]-[0,30] 12-30
4 def [0,12]-[0,15] 12-15 anon
4 identifier [0,16]-[0,17] 16-17 field=name
4 parameters [0,17]-[0,19] 17-19 field=parameters
5 ( [0,17]-[0,18] 17-18 anon
5 ) [0,18]-[0,19] 18-19 anon
4 : [0,19]-[0,20] 19-20 anon
4 type_identifier [0,21]-[0,25] 21-25 field=return_type
4 = [0,26]-[0,27] 26-27 anon
4 unit [0,28]-[0,30] 28-30 field=body
5 ( [0,28]-[0,29] 28-29 anon
5 ) [0,29]-[0,30] 29-30 anon
3 } [0,31]-[0,32] 31-32 anon
"#
        );
    }

    #[test]
    fn comments_are_siblings_before_a_definition() {
        // `/** .. */` is a `block_comment`, `// ..` a `comment`: each is the child before the definition.
        assert_eq!(
            dump("doc_comments", b"/** Doc. */\nclass A\n// line\nobject B\n"),
            r#"## doc_comments bytes=37 has_error=false
0 compilation_unit [0,0]-[4,0] 0-37
1 block_comment [0,0]-[0,11] 0-11
2 /* [0,0]-[0,2] 0-2 anon
2 */ [0,8]-[0,11] 8-11 anon
1 class_definition [1,0]-[1,7] 12-19
2 class [1,0]-[1,5] 12-17 anon
2 identifier [1,6]-[1,7] 18-19 field=name
1 comment [2,0]-[2,7] 20-27
2 // [2,0]-[2,2] 20-22 anon
1 object_definition [3,0]-[3,8] 28-36
2 object [3,0]-[3,6] 28-34 anon
2 identifier [3,7]-[3,8] 35-36 field=name
"#
        );
    }

    #[test]
    fn broken_code_gives_error_nodes_not_a_failure() {
        assert_eq!(
            dump("broken_unclosed", b"class Broken(x: Int { def f( = \n"),
            r#"## broken_unclosed bytes=32 has_error=true
0 compilation_unit [0,0]-[1,0] 0-32
1 class_definition [0,0]-[0,12] 0-12
2 class [0,0]-[0,5] 0-5 anon
2 identifier [0,6]-[0,12] 6-12 field=name
1 ERROR [0,12]-[1,0] 12-32 error
2 ( [0,12]-[0,13] 12-13 anon
2 identifier [0,13]-[0,14] 13-14
2 : [0,14]-[0,15] 14-15 anon
2 type_identifier [0,16]-[0,19] 16-19
2 { [0,20]-[0,21] 20-21 anon
2 def [0,22]-[0,25] 22-25 anon
2 identifier [0,26]-[0,27] 26-27 field=name
2 ERROR [0,27]-[0,28] 27-28 error
3 ( [0,27]-[0,28] 27-28 anon
2 = [0,29]-[0,30] 29-30 anon
"#
        );
        assert_eq!(
            dump("empty", b""),
            "## empty bytes=0 has_error=false\n0 compilation_unit [0,0]-[0,0] 0-0\n"
        );
        // A NUL byte, bytes that are not UTF-8, a Java file: a tree each time.
        assert_eq!(
            sexp(b"val a = 1\x00\nclass B\n"),
            r#"(compilation_unit (val_definition pattern: (identifier) (ERROR (integer_literal) (UNEXPECTED '\0')) value: (indented_block (class_definition name: (identifier)))))"#
        );
        assert_eq!(
            definitions(b"val a = 1\x00\nclass B\n"),
            ["class_definition B 2-2"]
        );
        assert_eq!(
            sexp(b"val a = 1 // \xff\xfe\nval s = \"\xc3(\"\ndef f(): Unit = ()\n"),
            r#"(compilation_unit (val_definition pattern: (identifier) value: (integer_literal)) (comment) (val_definition pattern: (identifier) value: (string)) (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (unit)))"#
        );
        assert_eq!(
            definitions(b"val a = 1 // \xff\xfe\nval s = \"\xc3(\"\ndef f(): Unit = ()\n"),
            ["function_definition f 3-3"]
        );
        assert_eq!(
            sexp(b"public class Main {\n    public static void main(String[] args) { System.out.println(1); }\n}\n"),
            r#"(compilation_unit (infix_expression left: (identifier) operator: (identifier) right: (call_expression function: (identifier) arguments: (block (infix_expression left: (infix_expression left: (identifier) operator: (identifier) right: (identifier)) operator: (identifier) right: (call_expression function: (parenthesized_expression (postfix_expression (generic_function function: (identifier) type_arguments: (type_arguments (type_identifier (MISSING _alpha_identifier)))) (identifier))) arguments: (block (call_expression function: (field_expression value: (field_expression value: (identifier) field: (identifier)) field: (identifier)) arguments: (arguments (integer_literal))))))))))"#
        );
        assert!(definitions(b"public class Main {\n    public static void main(String[] args) { System.out.println(1); }\n}\n").is_empty());
        // `class extends Base`: the word `extends` is taken for the name of the class.
        assert_eq!(
            sexp(b"class extends Base { def f(): Unit = () }\n"),
            r#"(compilation_unit (class_definition name: (identifier) (ERROR) body: (template_body (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (unit)))))"#
        );
        assert_eq!(
            definitions(b"class extends Base { def f(): Unit = () }\n"),
            ["class_definition extends 1-1", "function_definition f 1-1"]
        );
    }

    #[test]
    fn a_hidden_missing_token_is_no_child() {
        // `def ()`: the function has a `name` field, an `identifier` that covers no byte. The missing
        // token under it is a hidden one, so no node of the children lists is an error or is missing.
        let source = b"def (): Unit = ()\n";
        assert_eq!(
            sexp(source),
            r#"(compilation_unit (function_definition name: (identifier (MISSING _alpha_identifier)) parameters: (parameters) return_type: (type_identifier) body: (unit)))"#
        );
        assert_eq!(definitions(source), ["function_definition  1-1"]);
        let tree = parse(source);
        let root = tree.root_node();
        assert!(root.has_error());
        let function = root.child(0).expect("the function");
        let name = function.child_by_field_name("name").expect("a name field");
        assert_eq!(name.kind(), "identifier");
        assert_eq!((name.start_byte(), name.end_byte()), (3, 3));
        assert_eq!(name.child_count(), 0);
        assert!(name.has_error());
        assert!(!name.is_error());
        assert!(!name.is_missing());
        let marks = dump("def_without_name", source);
        assert!(
            !marks.contains(" error") && !marks.contains(" missing"),
            "{marks}"
        );
        // The same under a type: a parameter with `:` and no type has an empty `type_identifier`.
        assert_eq!(
            sexp(b"def f(x: ) = 1\n"),
            r#"(compilation_unit (function_definition name: (identifier) parameters: (parameters (parameter name: (identifier) type: (type_identifier (MISSING _alpha_identifier)))) body: (integer_literal)))"#
        );
    }

    #[test]
    fn broken_code_recovers_as_python_does() {
        // Probe p3_broken_recovery.py. These trees depend on the release of the library, not only on the
        // grammar: from tree-sitter 0.26.12 on the class is named `Wrong` and the function `first`.
        // class_two_names
        assert_eq!(
            sexp(b"class Wrong Right&"),
            r#"(compilation_unit (class_definition (ERROR) name: (identifier)) (ERROR (UNEXPECTED '&')))"#
        );
        assert_eq!(
            definitions(b"class Wrong Right&"),
            ["class_definition Right 1-1"]
        );
        // def_two_names
        assert_eq!(
            sexp(b"def first. >second."),
            r#"(compilation_unit (function_declaration (ERROR (identifier) (UNEXPECTED 's')) name: (identifier)) (ERROR))"#
        );
        assert_eq!(
            definitions(b"def first. >second."),
            ["function_declaration second 1-1"]
        );
        // stray_bracket
        assert_eq!(
            sexp(b"[p*/s"),
            r#"(compilation_unit (ERROR (ERROR (UNEXPECTED 's'))))"#
        );
        assert!(definitions(b"[p*/s").is_empty());
        // class_two_names_with_body
        assert_eq!(
            sexp(b"class Wrong Right& {\n  def m(): Unit = go()\n}\n"),
            r#"(compilation_unit (class_definition (ERROR) name: (identifier) (ERROR (UNEXPECTED '&')) body: (template_body (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (call_expression function: (identifier) arguments: (arguments))))))"#
        );
        assert_eq!(
            definitions(b"class Wrong Right& {\n  def m(): Unit = go()\n}\n"),
            ["class_definition Right 1-3", "function_definition m 2-2"]
        );
        // def_two_names_in_object
        assert_eq!(
            sexp(b"object O {\n  def first. >second.\n  def ok(): Unit = ()\n}\n"),
            r#"(compilation_unit (object_definition name: (identifier) body: (template_body (function_definition (ERROR (identifier) (UNEXPECTED 's') name: (identifier) (ERROR)) name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (unit)))))"#
        );
        assert_eq!(
            definitions(b"object O {\n  def first. >second.\n  def ok(): Unit = ()\n}\n"),
            ["object_definition O 1-4", "function_definition ok 2-3"]
        );
        // trait_and_object_two_names
        assert_eq!(
            sexp(b"trait Wrong Right&\nobject Wrong Right&\n"),
            r#"(compilation_unit (trait_definition (ERROR (UNEXPECTED '&')) name: (identifier)) (ERROR (UNEXPECTED '&')))"#
        );
        assert_eq!(
            definitions(b"trait Wrong Right&\nobject Wrong Right&\n"),
            ["trait_definition Right 1-2"]
        );
        assert_eq!(
            dump("class_two_names", b"class Wrong Right&"),
            r#"## class_two_names bytes=18 has_error=true
0 compilation_unit [0,0]-[0,18] 0-18
1 class_definition [0,0]-[0,17] 0-17
2 class [0,0]-[0,5] 0-5 anon
2 ERROR [0,6]-[0,11] 6-11 error
2 identifier [0,12]-[0,17] 12-17 field=name
1 ERROR [0,17]-[0,18] 17-18 error
2 ERROR [0,17]-[0,18] 17-18 error
"#
        );
    }
}
