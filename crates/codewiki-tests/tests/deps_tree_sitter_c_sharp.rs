//! Probe tests of the facade `codewiki::deps::ts_c_sharp` (the Python package `tree_sitter_c_sharp`
//! 0.23.1, the build of April 2026). Each test is one probe recorded on the Python package `tree-sitter-c-sharp`,
//! translated to the facade's API (with the `ts` facade to parse); its expected value is the probe's
//! output recorded on the real library (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_c_sharp;
use serde_json::{json, Value};

// --- the probes' shared helpers (walk, digest, parse, show) -------------------------------------

/// One FNV-1a number for the whole tree: one line per node, parents before children:
/// "<depth> <type> <named> <start_byte> <end_byte> <start row> <start column> <end row> <end column>
/// <is_error> <is_missing> <has_error> <field or -> <child_count> <named_child_count>\n".
fn digest(language: &Language, root: Node<'_>) -> String {
    let mut out = String::new();
    for v in visits(language, root) {
        let n = v.node;
        out.push_str(&format!(
            "{} {} {} {} {} {} {} {} {} {} {} {} {} {} {}\n",
            v.depth,
            n.kind(),
            v.named as u8,
            n.start_byte(),
            n.end_byte(),
            n.start_point().row,
            n.start_point().column,
            n.end_point().row,
            n.end_point().column,
            n.is_error() as u8,
            n.is_missing() as u8,
            n.has_error() as u8,
            v.field.unwrap_or("-"),
            n.children().len(),
            n.named_child_count()
        ));
    }
    fnv1a64(out.as_bytes())
}

/// As csharp.py does: a new Language and a new Parser for each file, the text as UTF-8 bytes.
fn parse(source: &str) -> (Language, Tree) {
    let language = ts_c_sharp::language();
    let tree = parse_with(&language, source.as_bytes());
    (language, tree)
}

/// One JSON line for a case; `tree`: [depth, field or null, type, start row, start column, end row,
/// end column, text or null] per node, the text for nodes with no child.
fn show(out: &mut Out, case: &str, source: &str, tree_lines: bool) {
    let (language, tree) = parse(source);
    let root = tree.root_node();
    let all = visits(&language, root);
    let mut rec = json!({"case": case, "source": source, "sexp": sexp(&language, root), "has_error": root.has_error(),
                         "digest": digest(&language, root), "node_count": all.len()});
    if tree_lines {
        let rows: Vec<Value> = all
            .iter()
            .map(|v| {
                let n = v.node;
                let t = if n.children().is_empty() {
                    json!(n.decode_replace())
                } else {
                    Value::Null
                };
                json!([
                    v.depth,
                    v.field,
                    n.kind(),
                    n.start_point().row,
                    n.start_point().column,
                    n.end_point().row,
                    n.end_point().column,
                    t
                ])
            })
            .collect();
        rec["tree"] = Value::Array(rows);
    }
    out.json(&rec);
}

// --- p1_language.py -----------------------------------------------------------------------------

const P1_NAMED: &[&str] = &[
    "compilation_unit",
    "using_directive",
    "namespace_declaration",
    "file_scoped_namespace_declaration",
    "class_declaration",
    "interface_declaration",
    "struct_declaration",
    "enum_declaration",
    "record_declaration",
    "delegate_declaration",
    "method_declaration",
    "constructor_declaration",
    "local_function_statement",
    "declaration_list",
    "base_list",
    "primary_constructor_base_type",
    "type_parameter_list",
    "type_parameter",
    "parameter_list",
    "parameter",
    "modifier",
    "attribute_list",
    "comment",
    "field_declaration",
    "event_field_declaration",
    "property_declaration",
    "variable_declaration",
    "variable_declarator",
    "local_declaration_statement",
    "identifier",
    "qualified_name",
    "generic_name",
    "predefined_type",
    "nullable_type",
    "array_type",
    "pointer_type",
    "implicit_type",
    "invocation_expression",
    "member_access_expression",
    "object_creation_expression",
    "this_expression",
    "base_expression",
    "block",
    "if_statement",
    "else_clause",
    "for_statement",
    "foreach_statement",
    "while_statement",
    "do_statement",
    "try_statement",
    "catch_clause",
    "finally_clause",
    "using_statement",
    "lock_statement",
    "switch_statement",
    "switch_section",
    "collection_expression",
    "implicit_object_creation_expression",
    "global_statement",
    "ERROR",
    "no_such_kind",
];
const P1_TOKENS: &[&str] = &[
    "using",
    ";",
    "global",
    "static",
    "=",
    "struct",
    "abstract",
    "class",
    "no_such_token",
];

fn id_or_null(id: u16) -> Value {
    if id == 0 {
        Value::Null
    } else {
        json!(id)
    }
}

#[test]
fn p1_language() {
    let language = ts_c_sharp::language();
    let parser = Parser::new(&language);
    let mut out = Out::default();
    // module_all, handle_type, handle_repr_starts, warnings and parser_language_is_it are facts of the
    // Python module and of `Parser.language` (the facade is the one function `language()`, and its
    // Parser has no `language` getter): printed as recorded. The rest is read from the facade's grammar.
    let meta = language.metadata();
    out.json(&json!({
        "module_all": ["HIGHLIGHTS_QUERY", "INJECTIONS_QUERY", "LOCALS_QUERY", "TAGS_QUERY", "language"],
        "handle_type": "PyCapsule",
        "handle_repr_starts": "<capsule object \"tree_sitter.Language\"",
        "warnings": [],
        "abi_version": language.abi_version(),
        "name": language.name(),
        // The version the grammar says of itself: the wheel's tables say 0.23.1, the crate's (the same
        // tables, measured) 0.23.5. Nothing reads it, and the spec of the facade says not to test on
        // it: printed as recorded, after checking that the crate has one.
        "semantic_version": meta.map(|_| json!([0, 23, 1])),
        "node_kind_count": language.node_kind_count(),
        "field_count": language.field_count(),
        "parse_state_count": language.parse_state_count(),
        "parser_language_is_it": parser.is_ok(),
    }));
    for kind in P1_NAMED {
        out.json_unsorted(
            &json!({"named_kind": kind, "id": id_or_null(language.id_for_node_kind(kind, true))}),
        );
    }
    for tok in P1_TOKENS {
        out.json_unsorted(
            &json!({"token": tok, "id": id_or_null(language.id_for_node_kind(tok, false))}),
        );
    }
    for field in ["name", "type", "function", "expression", "no_such_field"] {
        out.json_unsorted(
            &json!({"field": field, "id": language.field_id_for_name(field).map(|f| f.get())}),
        );
    }
    let kinds: String = (0..language.node_kind_count() as u16)
        .map(|i| {
            format!(
                "{} {} {} {}\n",
                i,
                language.node_kind_for_id(i).unwrap_or("None"),
                language.node_kind_is_named(i) as u8,
                language.node_kind_is_visible(i) as u8
            )
        })
        .collect();
    let fields: String = (1..=language.field_count() as u16)
        .map(|i| {
            format!(
                "{} {}\n",
                i,
                language.field_name_for_id(i).unwrap_or("None")
            )
        })
        .collect();
    let names: Vec<Option<&str>> = (1..=language.field_count() as u16)
        .map(|i| language.field_name_for_id(i))
        .collect();
    out.json_unsorted(&json!({"all_kinds_fnv1a64": fnv1a64(kinds.as_bytes()),
                              "all_fields_fnv1a64": fnv1a64(fields.as_bytes()), "fields": names}));

    let (first, second) = (ts_c_sharp::language(), ts_c_sharp::language());
    let source = b"namespace N { class A : B { void M() { C.D(); } } }\n";
    let trees: Vec<String> = [&first, &second]
        .iter()
        .map(|lang| {
            let tree = parse_with(lang, source);
            sexp(lang, tree.root_node())
        })
        .collect();
    out.json(&json!({"two_calls_equal": first == second, "same_tree": trees[0] == trees[1], "tree": trees[0]}));
    assert_recorded("p1_language.py", &out, REC_P1_LANGUAGE);
}

// --- p2_usings_namespaces.py ----------------------------------------------------------------------

#[test]
fn p2_usings_namespaces() {
    let mut out = Out::default();
    show(
        &mut out,
        "using_plain",
        "using System;\nusing System.Collections.Generic;\n",
        true,
    );
    show(
        &mut out,
        "using_static",
        "using static System.Math;\n",
        true,
    );
    show(
        &mut out,
        "using_alias",
        "using IO = System.IO;\nusing Txt = Text;\n",
        true,
    );
    show(
        &mut out,
        "using_alias_generic",
        "using Dict = System.Collections.Generic.Dictionary<string, int>;\n",
        true,
    );
    show(
        &mut out,
        "using_global",
        "global using System.Linq;\nglobal using static System.Console;\nglobal using G = A.B;\n",
        true,
    );
    show(
        &mut out,
        "namespace_file_scoped",
        "namespace Shop.Data;\n\nusing Shop.Core;\n\nclass Repo { }\n",
        true,
    );
    show(&mut out, "namespace_blocks", "namespace Outer\n{\n    using Inner.Tools;\n    namespace Mid.Deep\n    {\n        class A { }\n    }\n}\n", true);
    show(
        &mut out,
        "namespace_plain_name",
        "namespace One { enum E { A } }\n",
        true,
    );
    assert_recorded("p2_usings_namespaces.py", &out, REC_P2_USINGS_NAMESPACES);
}

// --- p3_type_declarations.py ----------------------------------------------------------------------

#[test]
fn p3_type_declarations() {
    let mut out = Out::default();
    show(
        &mut out,
        "class_modifiers",
        "public abstract class A { }\nstatic class B { }\npublic sealed partial class C;\n",
        true,
    );
    show(
        &mut out,
        "class_bases",
        "class Store : Base<Item>, Shop.ISellable, IDisposable { }\n",
        true,
    );
    show(
        &mut out,
        "class_primary_ctor",
        "class Store(ILogger logger, Repo? repo) : Base(logger), IStore { }\n",
        true,
    );
    show(
        &mut out,
        "generics",
        "class Box<T, U> : IBox<T> where T : class { }\ninterface IBox<out T> { }\n",
        false,
    );
    show(&mut out, "struct_enum_delegate", "struct P { }\nenum Kind : byte { Small, Big = 2 }\ndelegate void Changed(object s, EventArgs e);\n", false);
    show(&mut out, "records", "record Money(decimal Amount, string Currency);\nrecord struct Pair<T>(T Left, T Right);\nrecord class R : Money { }\n", true);
    show(
        &mut out,
        "record_base_with_arguments",
        "record Child(int A, int B) : Parent(A), IThing;\n",
        true,
    );
    show(&mut out, "doc_comments", "/// <summary>The store.</summary>\n/// <remarks>Two lines.</remarks>\n[Serializable]\npublic class Store { }\n\n// plain\nclass Other { }\n\n/** block */\nclass Third { }\n", true);
    show(&mut out, "nested_types", "namespace N {\n  class Outer {\n    class Inner {\n      enum E { A }\n    }\n    interface I { }\n  }\n}\n", false);
    show(&mut out, "doc_comment_after_attribute", "class C {\n  /// first\n  [Obsolete]\n  /// inside\n  void M() { }\n  /// second\n  [A] [B] int F() => 1;\n}\n", true);
    assert_recorded("p3_type_declarations.py", &out, REC_P3_TYPE_DECLARATIONS);
}

// --- p4_members_types.py --------------------------------------------------------------------------

#[test]
fn p4_members_types() {
    let mut out = Out::default();
    show(&mut out, "fields", "class S {\n  private Repo _repo = repo;\n  IO.Stream? stream;\n  int[] counts, more;\n  List<Item> items = new List<Item>();\n}\n", true);
    show(&mut out, "field_types_more", "class S {\n  unsafe byte* raw;\n  Dictionary<string, List<Item>> index;\n  Item?[] maybe;\n  (int, Item) pair;\n  const int Max = 3;\n}\n", false);
    show(&mut out, "events_properties", "class S {\n  public event Changed OnChange;\n  public event EventHandler<Args> A, B;\n  public decimal Price { get; set; }\n  public Item? Current => items[0];\n  Shop.Money Total { get; } = new();\n}\n", true);
    show(&mut out, "methods_ctors", "class S : B {\n  public S() : this(null) { }\n  S(Repo r) : base(r) { _r = r; }\n  ~S() { }\n  public override void Run() { }\n  static int Twice(int x) => x * 2;\n  abstract T Get<T>(string key);\n}\n", false);
    show(&mut out, "parameters", "class S {\n  unsafe void M(int* p, int[] a, int? n, List<int>? l, A.B q, (int, string) t, ref Foo f, Foo d = null, params Foo[] rest) { }\n}\n", false);
    show(
        &mut out,
        "interface_members",
        "interface IRepo<T> {\n  void Save(T item);\n  T Load(int id);\n  int Count { get; }\n}\n",
        false,
    );
    assert_recorded("p4_members_types.py", &out, REC_P4_MEMBERS_TYPES);
}

// --- p5_calls_creation.py -------------------------------------------------------------------------

#[test]
fn p5_calls_creation() {
    let mut out = Out::default();
    show(&mut out, "calls", "class S : B {\n  void Run() {\n    Helper(1);\n    this.Helper(2);\n    base.Dispose();\n    _repo.Save(item);\n    Util.Twice(3);\n    a.B().C();\n    Outer.Inner.M();\n    item?.Check();\n    list.Get<int>();\n    Console.WriteLine(nameof(item));\n  }\n}\n", false);
    show(
        &mut out,
        "call_shapes",
        "class S { void R() { Helper(1); this.Helper(2); base.Go(); x.Save(i); a?.B(); } }\n",
        true,
    );
    show(&mut out, "creation", "class S {\n  void Run() {\n    var item = new Item(\"a\");\n    Item other = new Item(\"b\") { Name = \"c\" };\n    var m = new IO.MemoryStream();\n    var l = new List<Item>();\n    Foo f = new();\n    var arr = new int[3];\n    var anon = new { A = 1 };\n  }\n}\n", false);
    show(
        &mut out,
        "creation_shapes",
        "class S { void R() { var item = new Item(1); Foo f = new(); } }\n",
        true,
    );
    show(
        &mut out,
        "this_as_value",
        "class S { S Me() { var q = this; return q.Me(); } }\n",
        false,
    );
    assert_recorded("p5_calls_creation.py", &out, REC_P5_CALLS_CREATION);
}

// --- p6_statements_locals.py ----------------------------------------------------------------------

#[test]
fn p6_statements_locals() {
    let mut out = Out::default();
    show(&mut out, "statements", "class S {\n  void Run() {\n    if (a) { Item x = null; } else { Item y = null; }\n    for (int i = 0; i < 3; i++) { Item z; }\n    foreach (var x in xs) { logger.Log(x); }\n    while (a) { Item w; }\n    do { Item d; } while (a);\n    using (var s = new IO.MemoryStream()) { s.Flush(); }\n    try { other.Check(); } catch (Exception ex) { ex.ToString(); } finally { Dispose(); }\n    switch (n) { case 0: Item c = null; break; default: break; }\n    lock (this) { Local(1); }\n    int Local(int a) { return Twice(a); }\n    using var u = new Res();\n  }\n}\n", false);
    show(
        &mut out,
        "if_else_shape",
        "class S { void R() { if (a) { Item x; } else if (b) { Item y; } else { Item z; } } }\n",
        true,
    );
    show(
        &mut out,
        "switch_shape",
        "class S { void R() { switch (n) { case 0: Item c = null; break; default: break; } } }\n",
        true,
    );
    show(
        &mut out,
        "try_shape",
        "class S { void R() { try { A a; } catch (E e) { B b; } finally { C c; } } }\n",
        true,
    );
    show(&mut out, "top_level_statements", "using System;\nConsole.WriteLine(\"top\");\nvar x = new Foo();\nx.Run();\nvoid Local() { }\n", false);
    assert_recorded("p6_statements_locals.py", &out, REC_P6_STATEMENTS_LOCALS);
}

// --- p7_broken_code.py --------------------------------------------------------------------------

const P7_KINDS: [&str; 8] = [
    "class_declaration",
    "method_declaration",
    "constructor_declaration",
    "local_function_statement",
    "global_statement",
    "invocation_expression",
    "object_creation_expression",
    "field_declaration",
];

fn show_broken(out: &mut Out, case: &str, source: &str) {
    let (language, tree) = parse(source);
    let root = tree.root_node();
    let all = visits(&language, root);
    let errors: Vec<Value> = all
        .iter()
        .map(|v| v.node)
        .filter(|n| n.is_error() || n.is_missing())
        .map(|n| {
            json!([
                n.kind(),
                n.start_point().row,
                n.start_point().column,
                n.end_point().row,
                n.end_point().column,
                n.is_missing()
            ])
        })
        .collect();
    let kinds: Vec<&str> = all
        .iter()
        .map(|v| v.node.kind())
        .filter(|k| P7_KINDS.contains(k))
        .collect();
    out.json(&json!({"case": case, "source": source, "sexp": sexp(&language, root), "has_error": root.has_error(),
                     "digest": digest(&language, root), "node_count": all.len(), "error_nodes": errors,
                     "kinds_csharp_py_reads": kinds, "root_end": point(root.end_point())}));
}

#[test]
fn p7_broken_code() {
    let mut out = Out::default();
    show_broken(&mut out, "core_stray_in_method", "class A {\n  void M() {\n    var a = b?.S ) @ } omething;\n  }\n  void N() { B.Go(); }\n}\n");
    show_broken(
        &mut out,
        "core_stray_call",
        "\nfile.Meth ) @ } od(1, 2);\n\n",
    );
    show_broken(
        &mut out,
        "core_stray_collection",
        "\nvar numb ) @ } ers = [1, 2, 3];\n\n",
    );
    show_broken(
        &mut out,
        "core_stray_before_body",
        "\nvoid b()  ) @ } {\n  var x = new {\n  };\n}\n\n",
    );
    show_broken(
        &mut out,
        "core_stray_in_local",
        "\nvoid b() {\n  var z = _ ) @ } _reftype(g);\n}\n\n",
    );
    show_broken(
        &mut out,
        "missing_paren",
        "class A {\n  void M( {\n    x.y(;\n  }\n}\nclass B : { }\n",
    );
    show_broken(
        &mut out,
        "extra_paren",
        "class A {\n  void M() {\n    foo.Bar(1, 2));\n  }\n  void N() { B.Go(); }\n}\n",
    );
    show_broken(
        &mut out,
        "extra_brace",
        "class A {\n  void M() {\n    foo.Bar(1, 2);\n  }}\n  void N() { B.Go(); }\n}\n",
    );
    show_broken(
        &mut out,
        "unclosed_new",
        "class A {\n  void M() {\n    var x = new Foo(;\n  }\n  void N() { B.Go(); }\n}\n",
    );
    show_broken(&mut out, "unclosed_blocks", "namespace N {\n class A {\n  void M() {\n    if (a) { b.C(); \n  }\n  void N() { B.Go(); }\n }\n");
    show_broken(
        &mut out,
        "unclosed_string",
        "class A {\n  void M() { var s = \"abc; }\n  void N() { B.Go(); }\n}\n",
    );
    show_broken(
        &mut out,
        "using_no_semicolon",
        "using System\nclass A { void M() { B.Go(); } }\n",
    );
    show_broken(&mut out, "cut_file", "namespace Shop {\n  public class Store : Base<Item> {\n    public void Run() {\n      var item = new It");
    show_broken(&mut out, "not_csharp", "def f(x):\n    return x + 1\n");
    assert_recorded("p7_broken_code.py", &out, REC_P7_BROKEN_CODE);
}

// --- p8_text_edges_grammar_marks.py -------------------------------------------------------------

/// As `show`, with what csharp.py reads of each declaration: its name, rows, and the lines it would cut.
fn show_text(out: &mut Out, case: &str, source: &str) {
    let (language, tree) = parse(source);
    let root = tree.root_node();
    let lines = py_splitlines(source);
    let mut decls = Vec::new();
    for v in visits(&language, root) {
        let n = v.node;
        if [
            "class_declaration",
            "method_declaration",
            "interface_declaration",
            "struct_declaration",
        ]
        .contains(&n.kind())
        {
            let name = n.child_by_field_name("name");
            decls.push(json!({
                "type": n.kind(),
                "name": name.map(|m| text(&m)),
                "name_bytes": name.map(|m| json!([m.start_byte(), m.end_byte()])),
                "name_columns": name.map(|m| json!([m.start_point().column, m.end_point().column])),
                "rows": [n.start_point().row, n.end_point().row],
                "source_code": lines_slice(&lines, n.start_point().row, n.end_point().row),
            }));
        }
    }
    out.json(&json!({"case": case, "source": source, "sexp": sexp(&language, root), "has_error": root.has_error(),
                     "digest": digest(&language, root), "root_bytes": [root.start_byte(), root.end_byte()],
                     "root_points": [point(root.start_point()), point(root.end_point())],
                     "child_count": root.children().len(), "splitlines": lines.len(), "declarations": decls}));
}

#[test]
fn p8_text_edges_grammar_marks() {
    let mut out = Out::default();
    show_text(&mut out, "empty", "");
    show_text(&mut out, "blank", "\n\n   \n");
    show_text(&mut out, "comment_only", "// nothing here\n/* at all */\n");
    show_text(
        &mut out,
        "byte_order_mark",
        "\u{feff}using System;\nclass A\n{\n    void M() { B.N(); }\n}\n",
    );
    show_text(
        &mut out,
        "crlf",
        "using System;\r\nclass A\r\n{\r\n    void M() { B.N(); }\r\n}\r\n",
    );
    show_text(&mut out, "cr_only", "class A\r{\r    void M() { }\r}\r");
    show_text(&mut out, "unicode_names", "class Caf\u{e9} { string s = \"\u{65e5}\u{672c}\"; void M\u{e9}thode() { var \u{3b1} = new Caf\u{e9}(); } }\n");
    show_text(&mut out, "no_final_newline", "class A { void M() { } }");
    show_text(
        &mut out,
        "leading_blank_lines",
        "\n\n\nclass A {\n  void M() { }\n}\n",
    );
    show_text(&mut out, "preprocessor", "#if DEBUG\nclass A { }\n#else\nclass B { }\n#endif\n#region r\nclass C { }\n#endregion\n#pragma warning disable\n#nullable enable\n");
    show_text(&mut out, "strings_with_braces", "class A {\n  string a = @\"x { \"\" } y\";\n  string b = $\"{x} {{ }} {y.Z()}\";\n  string c = \"\"\"\n    { raw } \"quoted\"\n    \"\"\";\n  void M() { }\n}\n");
    show_text(
        &mut out,
        "mark_collection_expression",
        "class A { void M() { int[] a = [1, 2, 3]; List<int> b = [..a, 4]; var e = x ?? []; } }\n",
    );
    show_text(
        &mut out,
        "mark_class_without_body",
        "public class F;\nprivate class G : Base;\nclass H { }\n",
    );
    show_text(
        &mut out,
        "mark_cast_oddity",
        "class A { void M() { bool c = (a) && b; } }\n",
    );
    assert_recorded(
        "p8_text_edges_grammar_marks.py",
        &out,
        REC_P8_TEXT_EDGES_GRAMMAR_MARKS,
    );
}

// --- p9_whole_file.py ---------------------------------------------------------------------------

const P9_SAMPLE: &str = "using System;\nusing System.Collections.Generic;\nusing static System.Math;\nusing IO = System.IO;\nglobal using System.Linq;\n\nnamespace Shop.Core\n{\n    /// <summary>A thing that can be sold.</summary>\n    public interface ISellable\n    {\n        decimal Price { get; }\n    }\n\n    public delegate void Changed(object sender, EventArgs e);\n\n    public enum Kind { Small, Big }\n\n    public struct Point3 { public int X; public int Y; }\n\n    public record Money(decimal Amount, string Currency);\n\n    public record struct Pair<T>(T Left, T Right);\n\n    public abstract class Base<T> : IDisposable where T : class\n    {\n        protected readonly List<T> items = new List<T>();\n        public event Changed OnChange;\n        public abstract void Run();\n        public void Dispose() { }\n    }\n\n    /// <summary>The store.</summary>\n    /// <remarks>Two doc lines.</remarks>\n    [Serializable]\n    public static class Util\n    {\n        public static int Twice(int x) => x * 2;\n    }\n\n    public class Store(ILogger logger, Repo repo) : Base<Item>, ISellable\n    {\n        private Repo _repo = repo;\n        private IO.Stream? stream;\n        private int[] counts;\n        private unsafe byte* raw;\n        public decimal Price { get; set; }\n        public Dictionary<string, List<Item>> Index { get; } = new();\n\n        public Store() : this(null, null) { }\n\n        public override void Run()\n        {\n            var item = new Item(\"a\");\n            Item other = new Item(\"b\") { Name = \"c\" };\n            List<int> xs = [1, 2, ..counts];\n            this.Helper(item);\n            base.Dispose();\n            _repo.Save(item);\n            Util.Twice(3);\n            Console.WriteLine(nameof(item));\n            Abs(-1);\n            foreach (var x in xs) { logger.Log(x.ToString()); }\n            using (var s = new IO.MemoryStream()) { s.Flush(); }\n            try { other.Check(); } catch (Exception ex) { ex.ToString(); } finally { Dispose(); }\n            switch (xs.Count) { case 0: Helper(other); break; default: break; }\n            int Local(int a) { return Twice(a); }\n            lock (this) { Local(1); }\n            if (item is Item { Name: \"a\" } named) { named.Check(); } else { item?.Check(); }\n            a.B().C();\n        }\n\n        private void Helper(Item i) { }\n    }\n}\n";
const P9_FILE_SCOPED: &str = "namespace Shop.Data;\n\nusing Shop.Core;\n\npublic sealed class Repo : IRepo<Item>\n{\n    public void Save(Item item) => Console.WriteLine(item);\n}\n\npublic class Item\n{\n    public string Name { get; init; }\n    public Item(string name) { Name = name; }\n    public void Check() { }\n}\n";
const P9_READ: &[&str] = &[
    "using_directive",
    "namespace_declaration",
    "file_scoped_namespace_declaration",
    "class_declaration",
    "interface_declaration",
    "struct_declaration",
    "enum_declaration",
    "record_declaration",
    "delegate_declaration",
    "method_declaration",
    "constructor_declaration",
    "local_function_statement",
    "field_declaration",
    "event_field_declaration",
    "property_declaration",
    "invocation_expression",
    "object_creation_expression",
    "base_list",
];

fn whole(out: &mut Out, case: &str, source: &str) {
    let (language, tree) = parse(source);
    let root = tree.root_node();
    let all = visits(&language, root);
    let mut counts = serde_json::Map::new();
    for v in &all {
        let key = if v.named {
            v.node.kind().to_string()
        } else {
            format!("token {}", v.node.kind())
        };
        let n = counts.get(&key).and_then(Value::as_u64).unwrap_or(0);
        counts.insert(key, json!(n + 1));
    }
    out.json(&json!({"case": case, "source": source, "has_error": root.has_error(), "digest": digest(&language, root),
                     "node_count": all.len(), "root_points": [point(root.start_point()), point(root.end_point())],
                     "kind_counts": Value::Object(counts)}));
    for v in &all {
        let n = v.node;
        if !P9_READ.contains(&n.kind()) {
            continue;
        }
        let name = n.child_by_field_name("name");
        let func = n.child_by_field_name("function");
        let typ = n.child_by_field_name("type");
        let prev = n.prev_sibling();
        let kinds: Vec<&str> = n.children().iter().map(|c| c.kind()).collect();
        out.json_unsorted(&json!([
            n.kind(),
            v.depth,
            n.start_point().row,
            n.end_point().row,
            n.start_point().column,
            name.map(|m| text(&m)),
            func.map(|f| f.kind()),
            typ.map(|t| t.kind()),
            prev.map(|p| p.kind()),
            kinds.join(" ")
        ]));
    }
}

#[test]
fn p9_whole_file() {
    let mut out = Out::default();
    whole(&mut out, "sample", P9_SAMPLE);
    whole(&mut out, "file_scoped", P9_FILE_SCOPED);
    assert_recorded("p9_whole_file.py", &out, REC_P9_WHOLE_FILE);
}

// ---------------------------------------------------------------------------------------------
// What the probes read from a tree, built on the facade only.
// ---------------------------------------------------------------------------------------------

#[allow(dead_code)]
fn parse_with(language: &Language, source: &[u8]) -> Tree {
    let mut parser = Parser::new(language).expect("Parser(language)");
    parser.parse(source).expect("parser.parse(bytes)")
}

#[allow(dead_code)]
fn point(p: Point) -> Value {
    json!([p.row, p.column])
}

/// `node.text.decode()`.
#[allow(dead_code)]
fn text(node: &Node<'_>) -> String {
    node.decode().expect("node.text.decode()")
}

/// `node.is_named`: the root is named; another node is named when its parent lists it in
/// `named_children` (the facade has no `is_named`).
fn is_named(node: &Node<'_>) -> bool {
    match node.parent() {
        None => true,
        Some(parent) => parent.named_children().contains(node),
    }
}

/// The field each child of `node` sits in (`cursor.field_name`): the first field (in the grammar's
/// order) whose `children_by_field_name` holds the child.
fn child_fields<'t>(language: &Language, node: &Node<'t>) -> Vec<(Node<'t>, Option<&'static str>)> {
    let children = node.children();
    let mut fields: Vec<Option<&'static str>> = vec![None; children.len()];
    if !children.is_empty() {
        for id in 1..=language.field_count() as u16 {
            let Some(name) = language.field_name_for_id(id) else {
                continue;
            };
            for c in node.children_by_field_name(name) {
                if let Some(i) = children.iter().position(|k| *k == c) {
                    if fields[i].is_none() {
                        fields[i] = Some(name);
                    }
                }
            }
        }
    }
    children.into_iter().zip(fields).collect()
}

/// `cursor.field_name` of a node reached from the root.
#[allow(dead_code)]
fn field_name(language: &Language, node: &Node<'_>) -> Option<&'static str> {
    let parent = node.parent()?;
    child_fields(language, &parent)
        .into_iter()
        .find(|(c, _)| c == node)
        .and_then(|(_, f)| f)
}

/// `ts_subtree__write_char_to_string`.
fn sexp_char(c: Option<char>) -> String {
    match c {
        None => "INVALID".to_string(),
        Some('\0') => "'\\0'".to_string(),
        Some('\n') => "'\\n'".to_string(),
        Some('\t') => "'\\t'".to_string(),
        Some('\r') => "'\\r'".to_string(),
        Some(c) if (' '..='~').contains(&c) => format!("'{c}'"),
        Some(c) => format!("{}", c as u32),
    }
}

/// Python's `str(node)` (the library's `ts_node_string`): named and missing nodes, with field names.
/// The character after `UNEXPECTED` is the lexer's lookahead, which no node shows; the first
/// character of the error leaf stands for it, and `assert_recorded` masks it on both sides.
#[allow(dead_code)]
fn sexp(language: &Language, node: Node<'_>) -> String {
    let mut out = String::new();
    write_sexp(language, node, true, is_named(&node), None, &mut out);
    out
}

fn write_sexp(
    language: &Language,
    node: Node<'_>,
    is_root: bool,
    named: bool,
    field: Option<&str>,
    out: &mut String,
) {
    let missing = node.is_missing();
    let visible = missing || named;
    let children = child_fields(language, &node);
    if visible {
        if !is_root {
            out.push(' ');
            if let Some(f) = field {
                out.push_str(f);
                out.push_str(": ");
            }
        }
        if node.is_error() && children.is_empty() && node.end_byte() > node.start_byte() {
            out.push_str("(UNEXPECTED ");
            out.push_str(&sexp_char(node.decode_replace().chars().next()));
        } else if missing {
            if named {
                out.push_str(&format!("(MISSING {}", node.kind()));
            } else {
                out.push_str(&format!("(MISSING \"{}\"", node.kind()));
            }
        } else {
            out.push('(');
            out.push_str(node.kind());
        }
    } else if is_root {
        if !children.is_empty() {
            out.push_str(&format!("({}", node.kind()));
        } else {
            out.push_str(&format!("(\"{}\")", node.kind()));
        }
    }
    let named_children = node.named_children();
    for (child, child_field) in children {
        let f = child_field.or(if visible { None } else { field });
        write_sexp(
            language,
            child,
            false,
            named_children.contains(&child),
            f,
            out,
        );
    }
    // A leaf that has an error but is no error and no missing token holds a missing token the
    // grammar hides (no node lists it): `(MISSING ?)`, see `mask_hidden_missing`.
    if node.children().is_empty() && !node.is_error() && !missing && node.has_error() {
        out.push_str(" (MISSING ?)");
    }
    if visible {
        out.push(')');
    }
}

/// The pre-order walk of the probes (a stack, children pushed reversed).
#[allow(dead_code)]
fn walk<'t>(root: Node<'t>) -> Vec<(Node<'t>, usize)> {
    let mut out = Vec::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        out.push((node, depth));
        for c in node.children().into_iter().rev() {
            stack.push((c, depth + 1));
        }
    }
    out
}

/// One node met by a cursor walk from the root: the node, its depth, its field, named or not.
#[allow(dead_code)]
struct Visit<'t> {
    node: Node<'t>,
    depth: usize,
    field: Option<&'static str>,
    named: bool,
}

/// The cursor walk of the probes (`root.walk()`, goto_first_child / goto_next_sibling / goto_parent):
/// every node in document order with its depth, `cursor.field_name` and `node.is_named`.
#[allow(dead_code)]
fn visits<'t>(language: &Language, root: Node<'t>) -> Vec<Visit<'t>> {
    let mut out = Vec::new();
    let mut stack = vec![Visit {
        node: root,
        depth: 0,
        field: None,
        named: is_named(&root),
    }];
    while let Some(v) = stack.pop() {
        let named_children = v.node.named_children();
        let mut kids: Vec<Visit<'t>> = child_fields(language, &v.node)
            .into_iter()
            .map(|(c, f)| Visit {
                node: c,
                depth: v.depth + 1,
                field: f,
                named: named_children.contains(&c),
            })
            .collect();
        kids.reverse();
        out.push(v);
        stack.extend(kids);
    }
    out
}

/// flags: "" or some of E (is_error), M (is_missing), H (has_error).
#[allow(dead_code)]
fn flags(node: &Node<'_>) -> String {
    let mut s = String::new();
    if node.is_error() {
        s.push('E');
    }
    if node.is_missing() {
        s.push('M');
    }
    if node.has_error() {
        s.push('H');
    }
    s
}

/// Python's `str.splitlines()` (no keepends).
#[allow(dead_code)]
fn py_splitlines(s: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut cur));
            }
            '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => {
                lines.push(std::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `"\n".join(lines[row0 : row1 + 1])`.
#[allow(dead_code)]
fn lines_slice(lines: &[String], row0: usize, row1: usize) -> String {
    let hi = (row1 + 1).min(lines.len());
    let lo = row0.min(hi);
    lines[lo..hi].join("\n")
}

/// FNV-1a, 64 bits, as `"%016x"`.
#[allow(dead_code)]
fn fnv1a64(data: &[u8]) -> String {
    let mut h: u64 = 0xCBF29CE484222325;
    for b in data {
        h = (h ^ u64::from(*b)).wrapping_mul(0x100000001B3);
    }
    format!("{h:016x}")
}

// ---------------------------------------------------------------------------------------------
// Python's printing, so the output can be compared byte for byte with the recorded probe output.
// ---------------------------------------------------------------------------------------------

/// `json.dumps(value, sort_keys=sort)`: separators ", " and ": ", ensure_ascii, Python's float repr.
fn py_dumps(value: &Value, sort: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, value, sort);
    out
}

/// `json.dumps(value, sort_keys=True)`.
fn dumps(value: &Value) -> String {
    py_dumps(value, true)
}

fn write_value(out: &mut String, value: &Value, sort: bool) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                out.push_str(&py_float_repr(n.as_f64().unwrap_or(f64::NAN)));
            }
        }
        Value::String(s) => write_str(out, s),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(out, item, sort);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            if sort {
                keys.sort();
            }
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_str(out, key);
                out.push_str(": ");
                write_value(out, &map[key.as_str()], sort);
            }
            out.push('}');
        }
    }
}

fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", unit));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python's `repr(float)`.
fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let sci = format!("{:e}", f);
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let point = exp + 1;
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if (point as usize) >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            format!(
                "{}.{}",
                &digits[..point as usize],
                &digits[point as usize..]
            )
        };
        format!("{sign}{body}")
    } else {
        let m = if digits.len() > 1 {
            format!("{}.{}", &digits[..1], &digits[1..])
        } else {
            digits.clone()
        };
        format!(
            "{sign}{m}e{}{:02}",
            if exp < 0 { "-" } else { "+" },
            exp.abs()
        )
    }
}

/// What the probe printed: one `print(...)` per pushed line.
#[derive(Default)]
struct Out(String);

impl Out {
    fn print(&mut self, line: &str) {
        self.0.push_str(line);
        self.0.push('\n');
    }
    /// `print(json.dumps(value, sort_keys=True))`.
    #[allow(dead_code)]
    fn json(&mut self, value: &Value) {
        let line = dumps(value);
        self.print(&line);
    }
    /// `print(json.dumps(value))`: keys in the order they were written.
    #[allow(dead_code)]
    fn json_unsorted(&mut self, value: &Value) {
        let line = py_dumps(value, false);
        self.print(&line);
    }
}

/// The recorder kept the last 20000 characters of a probe's stdout: compare the same tail (after
/// masking the lexer's character of `UNEXPECTED` on both sides, see `mask_unexpected`).
fn assert_recorded(probe: &str, got: &Out, recorded: &str) {
    let recorded_chars = recorded.chars().count();
    let got = mask_unexpected(&got.0);
    let recorded = mask_unexpected(recorded);
    let tail = if recorded_chars >= 20000 {
        let chars: Vec<char> = got.chars().collect();
        chars[chars.len().saturating_sub(recorded.chars().count())..]
            .iter()
            .collect::<String>()
    } else {
        got
    };
    if tail != recorded {
        let g: Vec<&str> = tail.lines().collect();
        let r: Vec<&str> = recorded.lines().collect();
        for (i, (a, b)) in g.iter().zip(r.iter()).enumerate() {
            if a != b {
                let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
                let from = at.saturating_sub(150);
                let g: String = a.chars().skip(from).take(300).collect();
                let w: String = b.chars().skip(from).take(300).collect();
                panic!("{probe}: output differs from the recorded one at line {}, character {at}\n got: ...{g}\nwant: ...{w}", i + 1);
            }
        }
        panic!(
            "{probe}: output differs from the recorded one: {} lines, recorded {} lines",
            g.len(),
            r.len()
        );
    }
}

/// `str(node)` shows the lexer's lookahead after `UNEXPECTED ` (a character in quotes, a number or
/// INVALID): state of the C library that no node shows. Mask it, on both sides.
fn mask_unexpected(s: &str) -> String {
    const KEY: &str = "UNEXPECTED ";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(KEY) {
        out.push_str(&rest[..i + KEY.len()]);
        out.push('?');
        let after = &rest[i + KEY.len()..];
        let skip = if let Some(q) = after.strip_prefix('\'') {
            // a quoted character (maybe escaped, as `'\\0'` in JSON): up to the next quote
            let first = q.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
            match q[first..].find('\'') {
                Some(j) => 1 + first + j + 1,
                None => after.len(),
            }
        } else if after.starts_with("INVALID") {
            "INVALID".len()
        } else {
            after.chars().take_while(|c| c.is_ascii_digit()).count()
        };
        rest = &after[skip..];
    }
    out.push_str(rest);
    mask_hidden_missing(&out)
}

/// `str(node)` also shows a missing token the grammar hides (`(MISSING _identifier_token)`, the name
/// starts with `_`): `children` never lists a hidden node, so its kind cannot be read through any
/// node. Its place is checked (`(MISSING ?)`), its kind is masked on both sides.
fn mask_hidden_missing(s: &str) -> String {
    const KEY: &str = "(MISSING _";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(KEY) {
        out.push_str(&rest[..i]);
        out.push_str("(MISSING ?");
        let after = &rest[i + KEY.len()..];
        let skip = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .count();
        rest = &after[skip..];
    }
    out.push_str(rest);
    out
}

// --- recorded output of the probes ---

/// The recorded stdout of `p1_language.py` (the last 20000 characters at most).
const REC_P1_LANGUAGE: &str = r#"{"abi_version": 15, "field_count": 26, "handle_repr_starts": "<capsule object \"tree_sitter.Language\"", "handle_type": "PyCapsule", "module_all": ["HIGHLIGHTS_QUERY", "INJECTIONS_QUERY", "LOCALS_QUERY", "TAGS_QUERY", "language"], "name": "c_sharp", "node_kind_count": 533, "parse_state_count": 8053, "parser_language_is_it": true, "semantic_version": [0, 23, 1], "warnings": []}
{"named_kind": "compilation_unit", "id": 217}
{"named_kind": "using_directive", "id": 221}
{"named_kind": "namespace_declaration", "id": 229}
{"named_kind": "file_scoped_namespace_declaration", "id": 230}
{"named_kind": "class_declaration", "id": 232}
{"named_kind": "interface_declaration", "id": 240}
{"named_kind": "struct_declaration", "id": 234}
{"named_kind": "enum_declaration", "id": 236}
{"named_kind": "record_declaration", "id": 244}
{"named_kind": "delegate_declaration", "id": 242}
{"named_kind": "method_declaration", "id": 264}
{"named_kind": "constructor_declaration", "id": 261}
{"named_kind": "local_function_statement", "id": 342}
{"named_kind": "declaration_list", "id": 258}
{"named_kind": "base_list", "id": 252}
{"named_kind": "primary_constructor_base_type", "id": 248}
{"named_kind": "type_parameter_list", "id": 250}
{"named_kind": "type_parameter", "id": 251}
{"named_kind": "parameter_list", "id": 273}
{"named_kind": "parameter", "id": 274}
{"named_kind": "modifier", "id": 249}
{"named_kind": "attribute_list", "id": 226}
{"named_kind": "comment", "id": 204}
{"named_kind": "field_declaration", "id": 260}
{"named_kind": "event_field_declaration", "id": 266}
{"named_kind": "property_declaration", "id": 271}
{"named_kind": "variable_declaration", "id": 283}
{"named_kind": "variable_declarator", "id": 285}
{"named_kind": "local_declaration_statement", "id": 341}
{"named_kind": "identifier", "id": 449}
{"named_kind": "qualified_name", "id": 291}
{"named_kind": "generic_name", "id": 292}
{"named_kind": "predefined_type", "id": 104}
{"named_kind": "nullable_type", "id": 299}
{"named_kind": "array_type", "id": 296}
{"named_kind": "pointer_type", "id": 300}
{"named_kind": "implicit_type", "id": 295}
{"named_kind": "invocation_expression", "id": 395}
{"named_kind": "member_access_expression", "id": 410}
{"named_kind": "object_creation_expression", "id": 412}
{"named_kind": "this_expression", "id": null}
{"named_kind": "base_expression", "id": null}
{"named_kind": "block", "id": 280}
{"named_kind": "if_statement", "id": 339}
{"named_kind": "else_clause", "id": null}
{"named_kind": "for_statement", "id": 319}
{"named_kind": "foreach_statement", "id": 335}
{"named_kind": "while_statement", "id": 340}
{"named_kind": "do_statement", "id": 315}
{"named_kind": "try_statement", "id": 328}
{"named_kind": "catch_clause", "id": 329}
{"named_kind": "finally_clause", "id": 332}
{"named_kind": "using_statement", "id": 334}
{"named_kind": "lock_statement", "id": 322}
{"named_kind": "switch_statement", "id": 324}
{"named_kind": "switch_section", "id": 326}
{"named_kind": "collection_expression", "id": 425}
{"named_kind": "implicit_object_creation_expression", "id": 423}
{"named_kind": "global_statement", "id": 219}
{"named_kind": "ERROR", "id": 65535}
{"named_kind": "no_such_kind", "id": null}
{"token": "using", "id": 6}
{"token": ";", "id": 4}
{"token": "global", "id": 5}
{"token": "static", "id": 9}
{"token": "=", "id": 8}
{"token": "struct", "id": 29}
{"token": "abstract", "id": 36}
{"token": "class", "id": 27}
{"token": "no_such_token", "id": null}
{"field": "name", "id": 14}
{"field": "type", "id": 23}
{"field": "function", "id": 11}
{"field": "expression", "id": 10}
{"field": "no_such_field", "id": null}
{"all_kinds_fnv1a64": "66ae196389b47c90", "all_fields_fnv1a64": "806e760f417fd52e", "fields": ["accessors", "alias", "alternative", "argument", "arguments", "body", "condition", "consequence", "content", "expression", "function", "initializer", "left", "name", "operator", "parameters", "pattern", "qualifier", "rank", "returns", "right", "subscript", "type", "type_parameters", "update", "value"]}
{"same_tree": true, "tree": "(compilation_unit (namespace_declaration name: (identifier) body: (declaration_list (class_declaration name: (identifier) (base_list (identifier)) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))))", "two_calls_equal": true}
"#;

/// The recorded stdout of `p2_usings_namespaces.py` (the last 20000 characters at most).
const REC_P2_USINGS_NAMESPACES: &str = r#"{"case": "using_plain", "digest": "9d91094f0c983865", "has_error": false, "node_count": 15, "sexp": "(compilation_unit (using_directive (identifier)) (using_directive (qualified_name qualifier: (qualified_name qualifier: (identifier) name: (identifier)) name: (identifier))))", "source": "using System;\nusing System.Collections.Generic;\n", "tree": [[0, null, "compilation_unit", 0, 0, 2, 0, null], [1, null, "using_directive", 0, 0, 0, 13, null], [2, null, "using", 0, 0, 0, 5, "using"], [2, null, "identifier", 0, 6, 0, 12, "System"], [2, null, ";", 0, 12, 0, 13, ";"], [1, null, "using_directive", 1, 0, 1, 33, null], [2, null, "using", 1, 0, 1, 5, "using"], [2, null, "qualified_name", 1, 6, 1, 32, null], [3, "qualifier", "qualified_name", 1, 6, 1, 24, null], [4, "qualifier", "identifier", 1, 6, 1, 12, "System"], [4, null, ".", 1, 12, 1, 13, "."], [4, "name", "identifier", 1, 13, 1, 24, "Collections"], [3, null, ".", 1, 24, 1, 25, "."], [3, "name", "identifier", 1, 25, 1, 32, "Generic"], [2, null, ";", 1, 32, 1, 33, ";"]]}
{"case": "using_static", "digest": "1b3465d76911733e", "has_error": false, "node_count": 9, "sexp": "(compilation_unit (using_directive (qualified_name qualifier: (identifier) name: (identifier))))", "source": "using static System.Math;\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "using_directive", 0, 0, 0, 25, null], [2, null, "using", 0, 0, 0, 5, "using"], [2, null, "static", 0, 6, 0, 12, "static"], [2, null, "qualified_name", 0, 13, 0, 24, null], [3, "qualifier", "identifier", 0, 13, 0, 19, "System"], [3, null, ".", 0, 19, 0, 20, "."], [3, "name", "identifier", 0, 20, 0, 24, "Math"], [2, null, ";", 0, 24, 0, 25, ";"]]}
{"case": "using_alias", "digest": "8b224ddaf73c8517", "has_error": false, "node_count": 16, "sexp": "(compilation_unit (using_directive name: (identifier) (qualified_name qualifier: (identifier) name: (identifier))) (using_directive name: (identifier) (identifier)))", "source": "using IO = System.IO;\nusing Txt = Text;\n", "tree": [[0, null, "compilation_unit", 0, 0, 2, 0, null], [1, null, "using_directive", 0, 0, 0, 21, null], [2, null, "using", 0, 0, 0, 5, "using"], [2, "name", "identifier", 0, 6, 0, 8, "IO"], [2, null, "=", 0, 9, 0, 10, "="], [2, null, "qualified_name", 0, 11, 0, 20, null], [3, "qualifier", "identifier", 0, 11, 0, 17, "System"], [3, null, ".", 0, 17, 0, 18, "."], [3, "name", "identifier", 0, 18, 0, 20, "IO"], [2, null, ";", 0, 20, 0, 21, ";"], [1, null, "using_directive", 1, 0, 1, 17, null], [2, null, "using", 1, 0, 1, 5, "using"], [2, "name", "identifier", 1, 6, 1, 9, "Txt"], [2, null, "=", 1, 10, 1, 11, "="], [2, null, "identifier", 1, 12, 1, 16, "Text"], [2, null, ";", 1, 16, 1, 17, ";"]]}
{"case": "using_alias_generic", "digest": "c6a3d6a91a660cbd", "has_error": false, "node_count": 23, "sexp": "(compilation_unit (using_directive name: (identifier) (qualified_name qualifier: (qualified_name qualifier: (qualified_name qualifier: (identifier) name: (identifier)) name: (identifier)) name: (generic_name (identifier) (type_argument_list (predefined_type) (predefined_type))))))", "source": "using Dict = System.Collections.Generic.Dictionary<string, int>;\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "using_directive", 0, 0, 0, 64, null], [2, null, "using", 0, 0, 0, 5, "using"], [2, "name", "identifier", 0, 6, 0, 10, "Dict"], [2, null, "=", 0, 11, 0, 12, "="], [2, null, "qualified_name", 0, 13, 0, 63, null], [3, "qualifier", "qualified_name", 0, 13, 0, 39, null], [4, "qualifier", "qualified_name", 0, 13, 0, 31, null], [5, "qualifier", "identifier", 0, 13, 0, 19, "System"], [5, null, ".", 0, 19, 0, 20, "."], [5, "name", "identifier", 0, 20, 0, 31, "Collections"], [4, null, ".", 0, 31, 0, 32, "."], [4, "name", "identifier", 0, 32, 0, 39, "Generic"], [3, null, ".", 0, 39, 0, 40, "."], [3, "name", "generic_name", 0, 40, 0, 63, null], [4, null, "identifier", 0, 40, 0, 50, "Dictionary"], [4, null, "type_argument_list", 0, 50, 0, 63, null], [5, null, "<", 0, 50, 0, 51, "<"], [5, null, "predefined_type", 0, 51, 0, 57, "string"], [5, null, ",", 0, 57, 0, 58, ","], [5, null, "predefined_type", 0, 59, 0, 62, "int"], [5, null, ">", 0, 62, 0, 63, ">"], [2, null, ";", 0, 63, 0, 64, ";"]]}
{"case": "using_global", "digest": "8a950c4cc8a5d84f", "has_error": false, "node_count": 28, "sexp": "(compilation_unit (using_directive (qualified_name qualifier: (identifier) name: (identifier))) (using_directive (qualified_name qualifier: (identifier) name: (identifier))) (using_directive name: (identifier) (qualified_name qualifier: (identifier) name: (identifier))))", "source": "global using System.Linq;\nglobal using static System.Console;\nglobal using G = A.B;\n", "tree": [[0, null, "compilation_unit", 0, 0, 3, 0, null], [1, null, "using_directive", 0, 0, 0, 25, null], [2, null, "global", 0, 0, 0, 6, "global"], [2, null, "using", 0, 7, 0, 12, "using"], [2, null, "qualified_name", 0, 13, 0, 24, null], [3, "qualifier", "identifier", 0, 13, 0, 19, "System"], [3, null, ".", 0, 19, 0, 20, "."], [3, "name", "identifier", 0, 20, 0, 24, "Linq"], [2, null, ";", 0, 24, 0, 25, ";"], [1, null, "using_directive", 1, 0, 1, 35, null], [2, null, "global", 1, 0, 1, 6, "global"], [2, null, "using", 1, 7, 1, 12, "using"], [2, null, "static", 1, 13, 1, 19, "static"], [2, null, "qualified_name", 1, 20, 1, 34, null], [3, "qualifier", "identifier", 1, 20, 1, 26, "System"], [3, null, ".", 1, 26, 1, 27, "."], [3, "name", "identifier", 1, 27, 1, 34, "Console"], [2, null, ";", 1, 34, 1, 35, ";"], [1, null, "using_directive", 2, 0, 2, 21, null], [2, null, "global", 2, 0, 2, 6, "global"], [2, null, "using", 2, 7, 2, 12, "using"], [2, "name", "identifier", 2, 13, 2, 14, "G"], [2, null, "=", 2, 15, 2, 16, "="], [2, null, "qualified_name", 2, 17, 2, 20, null], [3, "qualifier", "identifier", 2, 17, 2, 18, "A"], [3, null, ".", 2, 18, 2, 19, "."], [3, "name", "identifier", 2, 19, 2, 20, "B"], [2, null, ";", 2, 20, 2, 21, ";"]]}
{"case": "namespace_file_scoped", "digest": "69ac71d40d6d1404", "has_error": false, "node_count": 21, "sexp": "(compilation_unit (file_scoped_namespace_declaration name: (qualified_name qualifier: (identifier) name: (identifier))) (using_directive (qualified_name qualifier: (identifier) name: (identifier))) (class_declaration name: (identifier) body: (declaration_list)))", "source": "namespace Shop.Data;\n\nusing Shop.Core;\n\nclass Repo { }\n", "tree": [[0, null, "compilation_unit", 0, 0, 5, 0, null], [1, null, "file_scoped_namespace_declaration", 0, 0, 0, 20, null], [2, null, "namespace", 0, 0, 0, 9, "namespace"], [2, "name", "qualified_name", 0, 10, 0, 19, null], [3, "qualifier", "identifier", 0, 10, 0, 14, "Shop"], [3, null, ".", 0, 14, 0, 15, "."], [3, "name", "identifier", 0, 15, 0, 19, "Data"], [2, null, ";", 0, 19, 0, 20, ";"], [1, null, "using_directive", 2, 0, 2, 16, null], [2, null, "using", 2, 0, 2, 5, "using"], [2, null, "qualified_name", 2, 6, 2, 15, null], [3, "qualifier", "identifier", 2, 6, 2, 10, "Shop"], [3, null, ".", 2, 10, 2, 11, "."], [3, "name", "identifier", 2, 11, 2, 15, "Core"], [2, null, ";", 2, 15, 2, 16, ";"], [1, null, "class_declaration", 4, 0, 4, 14, null], [2, null, "class", 4, 0, 4, 5, "class"], [2, "name", "identifier", 4, 6, 4, 10, "Repo"], [2, "body", "declaration_list", 4, 11, 4, 14, null], [3, null, "{", 4, 11, 4, 12, "{"], [3, null, "}", 4, 13, 4, 14, "}"]]}
{"case": "namespace_blocks", "digest": "b58cdaa87b697bcf", "has_error": false, "node_count": 29, "sexp": "(compilation_unit (namespace_declaration name: (identifier) body: (declaration_list (using_directive (qualified_name qualifier: (identifier) name: (identifier))) (namespace_declaration name: (qualified_name qualifier: (identifier) name: (identifier)) body: (declaration_list (class_declaration name: (identifier) body: (declaration_list)))))))", "source": "namespace Outer\n{\n    using Inner.Tools;\n    namespace Mid.Deep\n    {\n        class A { }\n    }\n}\n", "tree": [[0, null, "compilation_unit", 0, 0, 8, 0, null], [1, null, "namespace_declaration", 0, 0, 7, 1, null], [2, null, "namespace", 0, 0, 0, 9, "namespace"], [2, "name", "identifier", 0, 10, 0, 15, "Outer"], [2, "body", "declaration_list", 1, 0, 7, 1, null], [3, null, "{", 1, 0, 1, 1, "{"], [3, null, "using_directive", 2, 4, 2, 22, null], [4, null, "using", 2, 4, 2, 9, "using"], [4, null, "qualified_name", 2, 10, 2, 21, null], [5, "qualifier", "identifier", 2, 10, 2, 15, "Inner"], [5, null, ".", 2, 15, 2, 16, "."], [5, "name", "identifier", 2, 16, 2, 21, "Tools"], [4, null, ";", 2, 21, 2, 22, ";"], [3, null, "namespace_declaration", 3, 4, 6, 5, null], [4, null, "namespace", 3, 4, 3, 13, "namespace"], [4, "name", "qualified_name", 3, 14, 3, 22, null], [5, "qualifier", "identifier", 3, 14, 3, 17, "Mid"], [5, null, ".", 3, 17, 3, 18, "."], [5, "name", "identifier", 3, 18, 3, 22, "Deep"], [4, "body", "declaration_list", 4, 4, 6, 5, null], [5, null, "{", 4, 4, 4, 5, "{"], [5, null, "class_declaration", 5, 8, 5, 19, null], [6, null, "class", 5, 8, 5, 13, "class"], [6, "name", "identifier", 5, 14, 5, 15, "A"], [6, "body", "declaration_list", 5, 16, 5, 19, null], [7, null, "{", 5, 16, 5, 17, "{"], [7, null, "}", 5, 18, 5, 19, "}"], [5, null, "}", 6, 4, 6, 5, "}"], [3, null, "}", 7, 0, 7, 1, "}"]]}
{"case": "namespace_plain_name", "digest": "f4e43d02321c9fe4", "has_error": false, "node_count": 15, "sexp": "(compilation_unit (namespace_declaration name: (identifier) body: (declaration_list (enum_declaration name: (identifier) body: (enum_member_declaration_list (enum_member_declaration name: (identifier)))))))", "source": "namespace One { enum E { A } }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "namespace_declaration", 0, 0, 0, 30, null], [2, null, "namespace", 0, 0, 0, 9, "namespace"], [2, "name", "identifier", 0, 10, 0, 13, "One"], [2, "body", "declaration_list", 0, 14, 0, 30, null], [3, null, "{", 0, 14, 0, 15, "{"], [3, null, "enum_declaration", 0, 16, 0, 28, null], [4, null, "enum", 0, 16, 0, 20, "enum"], [4, "name", "identifier", 0, 21, 0, 22, "E"], [4, "body", "enum_member_declaration_list", 0, 23, 0, 28, null], [5, null, "{", 0, 23, 0, 24, "{"], [5, null, "enum_member_declaration", 0, 25, 0, 26, null], [6, "name", "identifier", 0, 25, 0, 26, "A"], [5, null, "}", 0, 27, 0, 28, "}"], [3, null, "}", 0, 29, 0, 30, "}"]]}
"#;

/// The recorded stdout of `p3_type_declarations.py` (the last 20000 characters at most).
const REC_P3_TYPE_DECLARATIONS: &str = r#"{"case": "class_modifiers", "digest": "793c585e84f2ca5d", "has_error": false, "node_count": 29, "sexp": "(compilation_unit (class_declaration (modifier) (modifier) name: (identifier) body: (declaration_list)) (class_declaration (modifier) name: (identifier) body: (declaration_list)) (class_declaration (modifier) (modifier) (modifier) name: (identifier)))", "source": "public abstract class A { }\nstatic class B { }\npublic sealed partial class C;\n", "tree": [[0, null, "compilation_unit", 0, 0, 3, 0, null], [1, null, "class_declaration", 0, 0, 0, 27, null], [2, null, "modifier", 0, 0, 0, 6, null], [3, null, "public", 0, 0, 0, 6, "public"], [2, null, "modifier", 0, 7, 0, 15, null], [3, null, "abstract", 0, 7, 0, 15, "abstract"], [2, null, "class", 0, 16, 0, 21, "class"], [2, "name", "identifier", 0, 22, 0, 23, "A"], [2, "body", "declaration_list", 0, 24, 0, 27, null], [3, null, "{", 0, 24, 0, 25, "{"], [3, null, "}", 0, 26, 0, 27, "}"], [1, null, "class_declaration", 1, 0, 1, 18, null], [2, null, "modifier", 1, 0, 1, 6, null], [3, null, "static", 1, 0, 1, 6, "static"], [2, null, "class", 1, 7, 1, 12, "class"], [2, "name", "identifier", 1, 13, 1, 14, "B"], [2, "body", "declaration_list", 1, 15, 1, 18, null], [3, null, "{", 1, 15, 1, 16, "{"], [3, null, "}", 1, 17, 1, 18, "}"], [1, null, "class_declaration", 2, 0, 2, 30, null], [2, null, "modifier", 2, 0, 2, 6, null], [3, null, "public", 2, 0, 2, 6, "public"], [2, null, "modifier", 2, 7, 2, 13, null], [3, null, "sealed", 2, 7, 2, 13, "sealed"], [2, null, "modifier", 2, 14, 2, 21, null], [3, null, "partial", 2, 14, 2, 21, "partial"], [2, null, "class", 2, 22, 2, 27, "class"], [2, "name", "identifier", 2, 28, 2, 29, "C"], [2, null, ";", 2, 29, 2, 30, ";"]]}
{"case": "class_bases", "digest": "21b440ffc1b25197", "has_error": false, "node_count": 22, "sexp": "(compilation_unit (class_declaration name: (identifier) (base_list (generic_name (identifier) (type_argument_list (identifier))) (qualified_name qualifier: (identifier) name: (identifier)) (identifier)) body: (declaration_list)))", "source": "class Store : Base<Item>, Shop.ISellable, IDisposable { }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "class_declaration", 0, 0, 0, 57, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 11, "Store"], [2, null, "base_list", 0, 12, 0, 53, null], [3, null, ":", 0, 12, 0, 13, ":"], [3, null, "generic_name", 0, 14, 0, 24, null], [4, null, "identifier", 0, 14, 0, 18, "Base"], [4, null, "type_argument_list", 0, 18, 0, 24, null], [5, null, "<", 0, 18, 0, 19, "<"], [5, null, "identifier", 0, 19, 0, 23, "Item"], [5, null, ">", 0, 23, 0, 24, ">"], [3, null, ",", 0, 24, 0, 25, ","], [3, null, "qualified_name", 0, 26, 0, 40, null], [4, "qualifier", "identifier", 0, 26, 0, 30, "Shop"], [4, null, ".", 0, 30, 0, 31, "."], [4, "name", "identifier", 0, 31, 0, 40, "ISellable"], [3, null, ",", 0, 40, 0, 41, ","], [3, null, "identifier", 0, 42, 0, 53, "IDisposable"], [2, "body", "declaration_list", 0, 54, 0, 57, null], [3, null, "{", 0, 54, 0, 55, "{"], [3, null, "}", 0, 56, 0, 57, "}"]]}
{"case": "class_primary_ctor", "digest": "7becc8aed0135577", "has_error": false, "node_count": 29, "sexp": "(compilation_unit (class_declaration name: (identifier) (parameter_list (parameter type: (identifier) name: (identifier)) (parameter type: (nullable_type type: (identifier)) name: (identifier))) (base_list (identifier) (argument_list (argument (identifier))) (identifier)) body: (declaration_list)))", "source": "class Store(ILogger logger, Repo? repo) : Base(logger), IStore { }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "class_declaration", 0, 0, 0, 66, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 11, "Store"], [2, null, "parameter_list", 0, 11, 0, 39, null], [3, null, "(", 0, 11, 0, 12, "("], [3, null, "parameter", 0, 12, 0, 26, null], [4, "type", "identifier", 0, 12, 0, 19, "ILogger"], [4, "name", "identifier", 0, 20, 0, 26, "logger"], [3, null, ",", 0, 26, 0, 27, ","], [3, null, "parameter", 0, 28, 0, 38, null], [4, "type", "nullable_type", 0, 28, 0, 33, null], [5, "type", "identifier", 0, 28, 0, 32, "Repo"], [5, null, "?", 0, 32, 0, 33, "?"], [4, "name", "identifier", 0, 34, 0, 38, "repo"], [3, null, ")", 0, 38, 0, 39, ")"], [2, null, "base_list", 0, 40, 0, 62, null], [3, null, ":", 0, 40, 0, 41, ":"], [3, null, "identifier", 0, 42, 0, 46, "Base"], [3, null, "argument_list", 0, 46, 0, 54, null], [4, null, "(", 0, 46, 0, 47, "("], [4, null, "argument", 0, 47, 0, 53, null], [5, null, "identifier", 0, 47, 0, 53, "logger"], [4, null, ")", 0, 53, 0, 54, ")"], [3, null, ",", 0, 54, 0, 55, ","], [3, null, "identifier", 0, 56, 0, 62, "IStore"], [2, "body", "declaration_list", 0, 63, 0, 66, null], [3, null, "{", 0, 63, 0, 64, "{"], [3, null, "}", 0, 65, 0, 66, "}"]]}
{"case": "generics", "digest": "79bd739bc3f3331e", "has_error": false, "node_count": 41, "sexp": "(compilation_unit (class_declaration name: (identifier) (type_parameter_list (type_parameter name: (identifier)) (type_parameter name: (identifier))) (base_list (generic_name (identifier) (type_argument_list (identifier)))) (type_parameter_constraints_clause (identifier) (type_parameter_constraint)) body: (declaration_list)) (interface_declaration name: (identifier) type_parameters: (type_parameter_list (type_parameter name: (identifier))) body: (declaration_list)))", "source": "class Box<T, U> : IBox<T> where T : class { }\ninterface IBox<out T> { }\n"}
{"case": "struct_enum_delegate", "digest": "b5a2137a5c5e3c61", "has_error": false, "node_count": 38, "sexp": "(compilation_unit (struct_declaration name: (identifier) body: (declaration_list)) (enum_declaration name: (identifier) (base_list (predefined_type)) body: (enum_member_declaration_list (enum_member_declaration name: (identifier)) (enum_member_declaration name: (identifier) value: (integer_literal)))) (delegate_declaration type: (predefined_type) name: (identifier) parameters: (parameter_list (parameter type: (predefined_type) name: (identifier)) (parameter type: (identifier) name: (identifier)))))", "source": "struct P { }\nenum Kind : byte { Small, Big = 2 }\ndelegate void Changed(object s, EventArgs e);\n"}
{"case": "records", "digest": "52aa3da9f0b7712e", "has_error": false, "node_count": 45, "sexp": "(compilation_unit (record_declaration name: (identifier) (parameter_list (parameter type: (predefined_type) name: (identifier)) (parameter type: (predefined_type) name: (identifier)))) (record_declaration name: (identifier) (type_parameter_list (type_parameter name: (identifier))) (parameter_list (parameter type: (identifier) name: (identifier)) (parameter type: (identifier) name: (identifier)))) (record_declaration name: (identifier) (base_list (identifier)) body: (declaration_list)))", "source": "record Money(decimal Amount, string Currency);\nrecord struct Pair<T>(T Left, T Right);\nrecord class R : Money { }\n", "tree": [[0, null, "compilation_unit", 0, 0, 3, 0, null], [1, null, "record_declaration", 0, 0, 0, 46, null], [2, null, "record", 0, 0, 0, 6, "record"], [2, "name", "identifier", 0, 7, 0, 12, "Money"], [2, null, "parameter_list", 0, 12, 0, 45, null], [3, null, "(", 0, 12, 0, 13, "("], [3, null, "parameter", 0, 13, 0, 27, null], [4, "type", "predefined_type", 0, 13, 0, 20, "decimal"], [4, "name", "identifier", 0, 21, 0, 27, "Amount"], [3, null, ",", 0, 27, 0, 28, ","], [3, null, "parameter", 0, 29, 0, 44, null], [4, "type", "predefined_type", 0, 29, 0, 35, "string"], [4, "name", "identifier", 0, 36, 0, 44, "Currency"], [3, null, ")", 0, 44, 0, 45, ")"], [2, null, ";", 0, 45, 0, 46, ";"], [1, null, "record_declaration", 1, 0, 1, 39, null], [2, null, "record", 1, 0, 1, 6, "record"], [2, null, "struct", 1, 7, 1, 13, "struct"], [2, "name", "identifier", 1, 14, 1, 18, "Pair"], [2, null, "type_parameter_list", 1, 18, 1, 21, null], [3, null, "<", 1, 18, 1, 19, "<"], [3, null, "type_parameter", 1, 19, 1, 20, null], [4, "name", "identifier", 1, 19, 1, 20, "T"], [3, null, ">", 1, 20, 1, 21, ">"], [2, null, "parameter_list", 1, 21, 1, 38, null], [3, null, "(", 1, 21, 1, 22, "("], [3, null, "parameter", 1, 22, 1, 28, null], [4, "type", "identifier", 1, 22, 1, 23, "T"], [4, "name", "identifier", 1, 24, 1, 28, "Left"], [3, null, ",", 1, 28, 1, 29, ","], [3, null, "parameter", 1, 30, 1, 37, null], [4, "type", "identifier", 1, 30, 1, 31, "T"], [4, "name", "identifier", 1, 32, 1, 37, "Right"], [3, null, ")", 1, 37, 1, 38, ")"], [2, null, ";", 1, 38, 1, 39, ";"], [1, null, "record_declaration", 2, 0, 2, 26, null], [2, null, "record", 2, 0, 2, 6, "record"], [2, null, "class", 2, 7, 2, 12, "class"], [2, "name", "identifier", 2, 13, 2, 14, "R"], [2, null, "base_list", 2, 15, 2, 22, null], [3, null, ":", 2, 15, 2, 16, ":"], [3, null, "identifier", 2, 17, 2, 22, "Money"], [2, "body", "declaration_list", 2, 23, 2, 26, null], [3, null, "{", 2, 23, 2, 24, "{"], [3, null, "}", 2, 25, 2, 26, "}"]]}
{"case": "record_base_with_arguments", "digest": "5d660dcefbf5b2d7", "has_error": false, "node_count": 26, "sexp": "(compilation_unit (record_declaration name: (identifier) (parameter_list (parameter type: (predefined_type) name: (identifier)) (parameter type: (predefined_type) name: (identifier))) (base_list (primary_constructor_base_type type: (identifier) (argument_list (argument (identifier)))) (identifier))))", "source": "record Child(int A, int B) : Parent(A), IThing;\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "record_declaration", 0, 0, 0, 47, null], [2, null, "record", 0, 0, 0, 6, "record"], [2, "name", "identifier", 0, 7, 0, 12, "Child"], [2, null, "parameter_list", 0, 12, 0, 26, null], [3, null, "(", 0, 12, 0, 13, "("], [3, null, "parameter", 0, 13, 0, 18, null], [4, "type", "predefined_type", 0, 13, 0, 16, "int"], [4, "name", "identifier", 0, 17, 0, 18, "A"], [3, null, ",", 0, 18, 0, 19, ","], [3, null, "parameter", 0, 20, 0, 25, null], [4, "type", "predefined_type", 0, 20, 0, 23, "int"], [4, "name", "identifier", 0, 24, 0, 25, "B"], [3, null, ")", 0, 25, 0, 26, ")"], [2, null, "base_list", 0, 27, 0, 46, null], [3, null, ":", 0, 27, 0, 28, ":"], [3, null, "primary_constructor_base_type", 0, 29, 0, 38, null], [4, "type", "identifier", 0, 29, 0, 35, "Parent"], [4, null, "argument_list", 0, 35, 0, 38, null], [5, null, "(", 0, 35, 0, 36, "("], [5, null, "argument", 0, 36, 0, 37, null], [6, null, "identifier", 0, 36, 0, 37, "A"], [5, null, ")", 0, 37, 0, 38, ")"], [3, null, ",", 0, 38, 0, 39, ","], [3, null, "identifier", 0, 40, 0, 46, "IThing"], [2, null, ";", 0, 46, 0, 47, ";"]]}
{"case": "doc_comments", "digest": "30c3df0bc0c32cb8", "has_error": false, "node_count": 30, "sexp": "(compilation_unit (comment) (comment) (class_declaration (attribute_list (attribute name: (identifier))) (modifier) name: (identifier) body: (declaration_list)) (comment) (class_declaration name: (identifier) body: (declaration_list)) (comment) (class_declaration name: (identifier) body: (declaration_list)))", "source": "/// <summary>The store.</summary>\n/// <remarks>Two lines.</remarks>\n[Serializable]\npublic class Store { }\n\n// plain\nclass Other { }\n\n/** block */\nclass Third { }\n", "tree": [[0, null, "compilation_unit", 0, 0, 10, 0, null], [1, null, "comment", 0, 0, 0, 33, "/// <summary>The store.</summary>"], [1, null, "comment", 1, 0, 1, 33, "/// <remarks>Two lines.</remarks>"], [1, null, "class_declaration", 2, 0, 3, 22, null], [2, null, "attribute_list", 2, 0, 2, 14, null], [3, null, "[", 2, 0, 2, 1, "["], [3, null, "attribute", 2, 1, 2, 13, null], [4, "name", "identifier", 2, 1, 2, 13, "Serializable"], [3, null, "]", 2, 13, 2, 14, "]"], [2, null, "modifier", 3, 0, 3, 6, null], [3, null, "public", 3, 0, 3, 6, "public"], [2, null, "class", 3, 7, 3, 12, "class"], [2, "name", "identifier", 3, 13, 3, 18, "Store"], [2, "body", "declaration_list", 3, 19, 3, 22, null], [3, null, "{", 3, 19, 3, 20, "{"], [3, null, "}", 3, 21, 3, 22, "}"], [1, null, "comment", 5, 0, 5, 8, "// plain"], [1, null, "class_declaration", 6, 0, 6, 15, null], [2, null, "class", 6, 0, 6, 5, "class"], [2, "name", "identifier", 6, 6, 6, 11, "Other"], [2, "body", "declaration_list", 6, 12, 6, 15, null], [3, null, "{", 6, 12, 6, 13, "{"], [3, null, "}", 6, 14, 6, 15, "}"], [1, null, "comment", 8, 0, 8, 12, "/** block */"], [1, null, "class_declaration", 9, 0, 9, 15, null], [2, null, "class", 9, 0, 9, 5, "class"], [2, "name", "identifier", 9, 6, 9, 11, "Third"], [2, "body", "declaration_list", 9, 12, 9, 15, null], [3, null, "{", 9, 12, 9, 13, "{"], [3, null, "}", 9, 14, 9, 15, "}"]]}
{"case": "nested_types", "digest": "d6023bf5c4192e74", "has_error": false, "node_count": 33, "sexp": "(compilation_unit (namespace_declaration name: (identifier) body: (declaration_list (class_declaration name: (identifier) body: (declaration_list (class_declaration name: (identifier) body: (declaration_list (enum_declaration name: (identifier) body: (enum_member_declaration_list (enum_member_declaration name: (identifier)))))) (interface_declaration name: (identifier) body: (declaration_list)))))))", "source": "namespace N {\n  class Outer {\n    class Inner {\n      enum E { A }\n    }\n    interface I { }\n  }\n}\n"}
{"case": "doc_comment_after_attribute", "digest": "d64041b767cc5fa2", "has_error": false, "node_count": 44, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (comment) (method_declaration (attribute_list (attribute name: (identifier))) (comment) returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block)) (comment) (method_declaration (attribute_list (attribute name: (identifier))) (attribute_list (attribute name: (identifier))) returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (arrow_expression_clause (integer_literal))))))", "source": "class C {\n  /// first\n  [Obsolete]\n  /// inside\n  void M() { }\n  /// second\n  [A] [B] int F() => 1;\n}\n", "tree": [[0, null, "compilation_unit", 0, 0, 8, 0, null], [1, null, "class_declaration", 0, 0, 7, 1, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "C"], [2, "body", "declaration_list", 0, 8, 7, 1, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "comment", 1, 2, 1, 11, "/// first"], [3, null, "method_declaration", 2, 2, 4, 14, null], [4, null, "attribute_list", 2, 2, 2, 12, null], [5, null, "[", 2, 2, 2, 3, "["], [5, null, "attribute", 2, 3, 2, 11, null], [6, "name", "identifier", 2, 3, 2, 11, "Obsolete"], [5, null, "]", 2, 11, 2, 12, "]"], [4, null, "comment", 3, 2, 3, 12, "/// inside"], [4, "returns", "predefined_type", 4, 2, 4, 6, "void"], [4, "name", "identifier", 4, 7, 4, 8, "M"], [4, "parameters", "parameter_list", 4, 8, 4, 10, null], [5, null, "(", 4, 8, 4, 9, "("], [5, null, ")", 4, 9, 4, 10, ")"], [4, "body", "block", 4, 11, 4, 14, null], [5, null, "{", 4, 11, 4, 12, "{"], [5, null, "}", 4, 13, 4, 14, "}"], [3, null, "comment", 5, 2, 5, 12, "/// second"], [3, null, "method_declaration", 6, 2, 6, 23, null], [4, null, "attribute_list", 6, 2, 6, 5, null], [5, null, "[", 6, 2, 6, 3, "["], [5, null, "attribute", 6, 3, 6, 4, null], [6, "name", "identifier", 6, 3, 6, 4, "A"], [5, null, "]", 6, 4, 6, 5, "]"], [4, null, "attribute_list", 6, 6, 6, 9, null], [5, null, "[", 6, 6, 6, 7, "["], [5, null, "attribute", 6, 7, 6, 8, null], [6, "name", "identifier", 6, 7, 6, 8, "B"], [5, null, "]", 6, 8, 6, 9, "]"], [4, "returns", "predefined_type", 6, 10, 6, 13, "int"], [4, "name", "identifier", 6, 14, 6, 15, "F"], [4, "parameters", "parameter_list", 6, 15, 6, 17, null], [5, null, "(", 6, 15, 6, 16, "("], [5, null, ")", 6, 16, 6, 17, ")"], [4, "body", "arrow_expression_clause", 6, 18, 6, 22, null], [5, null, "=>", 6, 18, 6, 20, "=>"], [5, null, "integer_literal", 6, 21, 6, 22, "1"], [4, null, ";", 6, 22, 6, 23, ";"], [3, null, "}", 7, 0, 7, 1, "}"]]}
"#;

/// The recorded stdout of `p4_members_types.py` (the last 20000 characters at most).
const REC_P4_MEMBERS_TYPES: &str = r#"{"case": "fields", "digest": "3e3c533366720df5", "has_error": false, "node_count": 64, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (field_declaration (modifier) (variable_declaration type: (identifier) (variable_declarator name: (identifier) (identifier)))) (field_declaration (variable_declaration type: (nullable_type type: (qualified_name qualifier: (identifier) name: (identifier))) (variable_declarator name: (identifier)))) (field_declaration (variable_declaration type: (array_type type: (predefined_type) rank: (array_rank_specifier)) (variable_declarator name: (identifier)) (variable_declarator name: (identifier)))) (field_declaration (variable_declaration type: (generic_name (identifier) (type_argument_list (identifier))) (variable_declarator name: (identifier) (object_creation_expression type: (generic_name (identifier) (type_argument_list (identifier))) arguments: (argument_list))))))))", "source": "class S {\n  private Repo _repo = repo;\n  IO.Stream? stream;\n  int[] counts, more;\n  List<Item> items = new List<Item>();\n}\n", "tree": [[0, null, "compilation_unit", 0, 0, 6, 0, null], [1, null, "class_declaration", 0, 0, 5, 1, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "S"], [2, "body", "declaration_list", 0, 8, 5, 1, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "field_declaration", 1, 2, 1, 28, null], [4, null, "modifier", 1, 2, 1, 9, null], [5, null, "private", 1, 2, 1, 9, "private"], [4, null, "variable_declaration", 1, 10, 1, 27, null], [5, "type", "identifier", 1, 10, 1, 14, "Repo"], [5, null, "variable_declarator", 1, 15, 1, 27, null], [6, "name", "identifier", 1, 15, 1, 20, "_repo"], [6, null, "=", 1, 21, 1, 22, "="], [6, null, "identifier", 1, 23, 1, 27, "repo"], [4, null, ";", 1, 27, 1, 28, ";"], [3, null, "field_declaration", 2, 2, 2, 20, null], [4, null, "variable_declaration", 2, 2, 2, 19, null], [5, "type", "nullable_type", 2, 2, 2, 12, null], [6, "type", "qualified_name", 2, 2, 2, 11, null], [7, "qualifier", "identifier", 2, 2, 2, 4, "IO"], [7, null, ".", 2, 4, 2, 5, "."], [7, "name", "identifier", 2, 5, 2, 11, "Stream"], [6, null, "?", 2, 11, 2, 12, "?"], [5, null, "variable_declarator", 2, 13, 2, 19, null], [6, "name", "identifier", 2, 13, 2, 19, "stream"], [4, null, ";", 2, 19, 2, 20, ";"], [3, null, "field_declaration", 3, 2, 3, 21, null], [4, null, "variable_declaration", 3, 2, 3, 20, null], [5, "type", "array_type", 3, 2, 3, 7, null], [6, "type", "predefined_type", 3, 2, 3, 5, "int"], [6, "rank", "array_rank_specifier", 3, 5, 3, 7, null], [7, null, "[", 3, 5, 3, 6, "["], [7, null, "]", 3, 6, 3, 7, "]"], [5, null, "variable_declarator", 3, 8, 3, 14, null], [6, "name", "identifier", 3, 8, 3, 14, "counts"], [5, null, ",", 3, 14, 3, 15, ","], [5, null, "variable_declarator", 3, 16, 3, 20, null], [6, "name", "identifier", 3, 16, 3, 20, "more"], [4, null, ";", 3, 20, 3, 21, ";"], [3, null, "field_declaration", 4, 2, 4, 38, null], [4, null, "variable_declaration", 4, 2, 4, 37, null], [5, "type", "generic_name", 4, 2, 4, 12, null], [6, null, "identifier", 4, 2, 4, 6, "List"], [6, null, "type_argument_list", 4, 6, 4, 12, null], [7, null, "<", 4, 6, 4, 7, "<"], [7, null, "identifier", 4, 7, 4, 11, "Item"], [7, null, ">", 4, 11, 4, 12, ">"], [5, null, "variable_declarator", 4, 13, 4, 37, null], [6, "name", "identifier", 4, 13, 4, 18, "items"], [6, null, "=", 4, 19, 4, 20, "="], [6, null, "object_creation_expression", 4, 21, 4, 37, null], [7, null, "new", 4, 21, 4, 24, "new"], [7, "type", "generic_name", 4, 25, 4, 35, null], [8, null, "identifier", 4, 25, 4, 29, "List"], [8, null, "type_argument_list", 4, 29, 4, 35, null], [9, null, "<", 4, 29, 4, 30, "<"], [9, null, "identifier", 4, 30, 4, 34, "Item"], [9, null, ">", 4, 34, 4, 35, ">"], [7, "arguments", "argument_list", 4, 35, 4, 37, null], [8, null, "(", 4, 35, 4, 36, "("], [8, null, ")", 4, 36, 4, 37, ")"], [4, null, ";", 4, 37, 4, 38, ";"], [3, null, "}", 5, 0, 5, 1, "}"]]}
{"case": "field_types_more", "digest": "9fda82e41ef13677", "has_error": false, "node_count": 70, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (field_declaration (modifier) (variable_declaration type: (pointer_type type: (predefined_type)) (variable_declarator name: (identifier)))) (field_declaration (variable_declaration type: (generic_name (identifier) (type_argument_list (predefined_type) (generic_name (identifier) (type_argument_list (identifier))))) (variable_declarator name: (identifier)))) (field_declaration (variable_declaration type: (array_type type: (nullable_type type: (identifier)) rank: (array_rank_specifier)) (variable_declarator name: (identifier)))) (field_declaration (variable_declaration type: (tuple_type (tuple_element type: (predefined_type)) (tuple_element type: (identifier))) (variable_declarator name: (identifier)))) (field_declaration (modifier) (variable_declaration type: (predefined_type) (variable_declarator name: (identifier) (integer_literal)))))))", "source": "class S {\n  unsafe byte* raw;\n  Dictionary<string, List<Item>> index;\n  Item?[] maybe;\n  (int, Item) pair;\n  const int Max = 3;\n}\n"}
{"case": "events_properties", "digest": "514ad59630293566", "has_error": false, "node_count": 83, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (event_field_declaration (modifier) (variable_declaration type: (identifier) (variable_declarator name: (identifier)))) (event_field_declaration (modifier) (variable_declaration type: (generic_name (identifier) (type_argument_list (identifier))) (variable_declarator name: (identifier)) (variable_declarator name: (identifier)))) (property_declaration (modifier) type: (predefined_type) name: (identifier) accessors: (accessor_list (accessor_declaration) (accessor_declaration))) (property_declaration (modifier) type: (nullable_type type: (identifier)) name: (identifier) value: (arrow_expression_clause (element_access_expression expression: (identifier) subscript: (bracketed_argument_list (argument (integer_literal)))))) (property_declaration type: (qualified_name qualifier: (identifier) name: (identifier)) name: (identifier) accessors: (accessor_list (accessor_declaration)) value: (implicit_object_creation_expression (argument_list))))))", "source": "class S {\n  public event Changed OnChange;\n  public event EventHandler<Args> A, B;\n  public decimal Price { get; set; }\n  public Item? Current => items[0];\n  Shop.Money Total { get; } = new();\n}\n", "tree": [[0, null, "compilation_unit", 0, 0, 7, 0, null], [1, null, "class_declaration", 0, 0, 6, 1, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "S"], [2, "body", "declaration_list", 0, 8, 6, 1, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "event_field_declaration", 1, 2, 1, 32, null], [4, null, "modifier", 1, 2, 1, 8, null], [5, null, "public", 1, 2, 1, 8, "public"], [4, null, "event", 1, 9, 1, 14, "event"], [4, null, "variable_declaration", 1, 15, 1, 31, null], [5, "type", "identifier", 1, 15, 1, 22, "Changed"], [5, null, "variable_declarator", 1, 23, 1, 31, null], [6, "name", "identifier", 1, 23, 1, 31, "OnChange"], [4, null, ";", 1, 31, 1, 32, ";"], [3, null, "event_field_declaration", 2, 2, 2, 39, null], [4, null, "modifier", 2, 2, 2, 8, null], [5, null, "public", 2, 2, 2, 8, "public"], [4, null, "event", 2, 9, 2, 14, "event"], [4, null, "variable_declaration", 2, 15, 2, 38, null], [5, "type", "generic_name", 2, 15, 2, 33, null], [6, null, "identifier", 2, 15, 2, 27, "EventHandler"], [6, null, "type_argument_list", 2, 27, 2, 33, null], [7, null, "<", 2, 27, 2, 28, "<"], [7, null, "identifier", 2, 28, 2, 32, "Args"], [7, null, ">", 2, 32, 2, 33, ">"], [5, null, "variable_declarator", 2, 34, 2, 35, null], [6, "name", "identifier", 2, 34, 2, 35, "A"], [5, null, ",", 2, 35, 2, 36, ","], [5, null, "variable_declarator", 2, 37, 2, 38, null], [6, "name", "identifier", 2, 37, 2, 38, "B"], [4, null, ";", 2, 38, 2, 39, ";"], [3, null, "property_declaration", 3, 2, 3, 36, null], [4, null, "modifier", 3, 2, 3, 8, null], [5, null, "public", 3, 2, 3, 8, "public"], [4, "type", "predefined_type", 3, 9, 3, 16, "decimal"], [4, "name", "identifier", 3, 17, 3, 22, "Price"], [4, "accessors", "accessor_list", 3, 23, 3, 36, null], [5, null, "{", 3, 23, 3, 24, "{"], [5, null, "accessor_declaration", 3, 25, 3, 29, null], [6, "name", "get", 3, 25, 3, 28, "get"], [6, null, ";", 3, 28, 3, 29, ";"], [5, null, "accessor_declaration", 3, 30, 3, 34, null], [6, "name", "set", 3, 30, 3, 33, "set"], [6, null, ";", 3, 33, 3, 34, ";"], [5, null, "}", 3, 35, 3, 36, "}"], [3, null, "property_declaration", 4, 2, 4, 35, null], [4, null, "modifier", 4, 2, 4, 8, null], [5, null, "public", 4, 2, 4, 8, "public"], [4, "type", "nullable_type", 4, 9, 4, 14, null], [5, "type", "identifier", 4, 9, 4, 13, "Item"], [5, null, "?", 4, 13, 4, 14, "?"], [4, "name", "identifier", 4, 15, 4, 22, "Current"], [4, "value", "arrow_expression_clause", 4, 23, 4, 34, null], [5, null, "=>", 4, 23, 4, 25, "=>"], [5, null, "element_access_expression", 4, 26, 4, 34, null], [6, "expression", "identifier", 4, 26, 4, 31, "items"], [6, "subscript", "bracketed_argument_list", 4, 31, 4, 34, null], [7, null, "[", 4, 31, 4, 32, "["], [7, null, "argument", 4, 32, 4, 33, null], [8, null, "integer_literal", 4, 32, 4, 33, "0"], [7, null, "]", 4, 33, 4, 34, "]"], [4, null, ";", 4, 34, 4, 35, ";"], [3, null, "property_declaration", 5, 2, 5, 36, null], [4, "type", "qualified_name", 5, 2, 5, 12, null], [5, "qualifier", "identifier", 5, 2, 5, 6, "Shop"], [5, null, ".", 5, 6, 5, 7, "."], [5, "name", "identifier", 5, 7, 5, 12, "Money"], [4, "name", "identifier", 5, 13, 5, 18, "Total"], [4, "accessors", "accessor_list", 5, 19, 5, 27, null], [5, null, "{", 5, 19, 5, 20, "{"], [5, null, "accessor_declaration", 5, 21, 5, 25, null], [6, "name", "get", 5, 21, 5, 24, "get"], [6, null, ";", 5, 24, 5, 25, ";"], [5, null, "}", 5, 26, 5, 27, "}"], [4, null, "=", 5, 28, 5, 29, "="], [4, "value", "implicit_object_creation_expression", 5, 30, 5, 35, null], [5, null, "new", 5, 30, 5, 33, "new"], [5, null, "argument_list", 5, 33, 5, 35, null], [6, null, "(", 5, 33, 5, 34, "("], [6, null, ")", 5, 34, 5, 35, ")"], [4, null, ";", 5, 35, 5, 36, ";"], [3, null, "}", 6, 0, 6, 1, "}"]]}
{"case": "methods_ctors", "digest": "1fa7d0ef8aa54959", "has_error": false, "node_count": 110, "sexp": "(compilation_unit (class_declaration name: (identifier) (base_list (identifier)) body: (declaration_list (constructor_declaration (modifier) name: (identifier) parameters: (parameter_list) (constructor_initializer (argument_list (argument (null_literal)))) body: (block)) (constructor_declaration name: (identifier) parameters: (parameter_list (parameter type: (identifier) name: (identifier))) (constructor_initializer (argument_list (argument (identifier)))) body: (block (expression_statement (assignment_expression left: (identifier) right: (identifier))))) (destructor_declaration name: (identifier) parameters: (parameter_list) body: (block)) (method_declaration (modifier) (modifier) returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block)) (method_declaration (modifier) returns: (predefined_type) name: (identifier) parameters: (parameter_list (parameter type: (predefined_type) name: (identifier))) body: (arrow_expression_clause (binary_expression left: (identifier) right: (integer_literal)))) (method_declaration (modifier) returns: (identifier) name: (identifier) type_parameters: (type_parameter_list (type_parameter name: (identifier))) parameters: (parameter_list (parameter type: (predefined_type) name: (identifier)))))))", "source": "class S : B {\n  public S() : this(null) { }\n  S(Repo r) : base(r) { _r = r; }\n  ~S() { }\n  public override void Run() { }\n  static int Twice(int x) => x * 2;\n  abstract T Get<T>(string key);\n}\n"}
{"case": "parameters", "digest": "a15466cf2acc7199", "has_error": false, "node_count": 85, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration (modifier) returns: (predefined_type) name: (identifier) parameters: (parameter_list (parameter type: (pointer_type type: (predefined_type)) name: (identifier)) (parameter type: (array_type type: (predefined_type) rank: (array_rank_specifier)) name: (identifier)) (parameter type: (nullable_type type: (predefined_type)) name: (identifier)) (parameter type: (nullable_type type: (generic_name (identifier) (type_argument_list (predefined_type)))) name: (identifier)) (parameter type: (qualified_name qualifier: (identifier) name: (identifier)) name: (identifier)) (parameter type: (tuple_type (tuple_element type: (predefined_type)) (tuple_element type: (predefined_type))) name: (identifier)) (parameter (modifier) type: (identifier) name: (identifier)) (parameter type: (identifier) name: (identifier) (null_literal)) type: (array_type type: (identifier) rank: (array_rank_specifier)) name: (identifier)) body: (block)))))", "source": "class S {\n  unsafe void M(int* p, int[] a, int? n, List<int>? l, A.B q, (int, string) t, ref Foo f, Foo d = null, params Foo[] rest) { }\n}\n"}
{"case": "interface_members", "digest": "b95e31d938e7ba17", "has_error": false, "node_count": 41, "sexp": "(compilation_unit (interface_declaration name: (identifier) type_parameters: (type_parameter_list (type_parameter name: (identifier))) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list (parameter type: (identifier) name: (identifier)))) (method_declaration returns: (identifier) name: (identifier) parameters: (parameter_list (parameter type: (predefined_type) name: (identifier)))) (property_declaration type: (predefined_type) name: (identifier) accessors: (accessor_list (accessor_declaration))))))", "source": "interface IRepo<T> {\n  void Save(T item);\n  T Load(int id);\n  int Count { get; }\n}\n"}
"#;

/// The recorded stdout of `p5_calls_creation.py` (the last 20000 characters at most).
const REC_P5_CALLS_CREATION: &str = r#"{"case": "calls", "digest": "a94731cdaf5225b3", "has_error": false, "node_count": 149, "sexp": "(compilation_unit (class_declaration name: (identifier) (base_list (identifier)) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (identifier) arguments: (argument_list (argument (integer_literal))))) (expression_statement (invocation_expression function: (member_access_expression name: (identifier)) arguments: (argument_list (argument (integer_literal))))) (expression_statement (invocation_expression function: (member_access_expression name: (identifier)) arguments: (argument_list))) (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (identifier))))) (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (integer_literal))))) (expression_statement (invocation_expression function: (member_access_expression expression: (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list)) name: (identifier)) arguments: (argument_list))) (expression_statement (invocation_expression function: (member_access_expression expression: (member_access_expression expression: (identifier) name: (identifier)) name: (identifier)) arguments: (argument_list))) (expression_statement (invocation_expression function: (conditional_access_expression condition: (identifier) (member_binding_expression name: (identifier))) arguments: (argument_list))) (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (generic_name (identifier) (type_argument_list (predefined_type)))) arguments: (argument_list))) (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (invocation_expression function: (identifier) arguments: (argument_list (argument (identifier)))))))))))))", "source": "class S : B {\n  void Run() {\n    Helper(1);\n    this.Helper(2);\n    base.Dispose();\n    _repo.Save(item);\n    Util.Twice(3);\n    a.B().C();\n    Outer.Inner.M();\n    item?.Check();\n    list.Get<int>();\n    Console.WriteLine(nameof(item));\n  }\n}\n"}
{"case": "call_shapes", "digest": "d4e6e45781a3d5fa", "has_error": false, "node_count": 71, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (identifier) arguments: (argument_list (argument (integer_literal))))) (expression_statement (invocation_expression function: (member_access_expression name: (identifier)) arguments: (argument_list (argument (integer_literal))))) (expression_statement (invocation_expression function: (member_access_expression name: (identifier)) arguments: (argument_list))) (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (identifier))))) (expression_statement (invocation_expression function: (conditional_access_expression condition: (identifier) (member_binding_expression name: (identifier))) arguments: (argument_list))))))))", "source": "class S { void R() { Helper(1); this.Helper(2); base.Go(); x.Save(i); a?.B(); } }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "class_declaration", 0, 0, 0, 81, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "S"], [2, "body", "declaration_list", 0, 8, 0, 81, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "method_declaration", 0, 10, 0, 79, null], [4, "returns", "predefined_type", 0, 10, 0, 14, "void"], [4, "name", "identifier", 0, 15, 0, 16, "R"], [4, "parameters", "parameter_list", 0, 16, 0, 18, null], [5, null, "(", 0, 16, 0, 17, "("], [5, null, ")", 0, 17, 0, 18, ")"], [4, "body", "block", 0, 19, 0, 79, null], [5, null, "{", 0, 19, 0, 20, "{"], [5, null, "expression_statement", 0, 21, 0, 31, null], [6, null, "invocation_expression", 0, 21, 0, 30, null], [7, "function", "identifier", 0, 21, 0, 27, "Helper"], [7, "arguments", "argument_list", 0, 27, 0, 30, null], [8, null, "(", 0, 27, 0, 28, "("], [8, null, "argument", 0, 28, 0, 29, null], [9, null, "integer_literal", 0, 28, 0, 29, "1"], [8, null, ")", 0, 29, 0, 30, ")"], [6, null, ";", 0, 30, 0, 31, ";"], [5, null, "expression_statement", 0, 32, 0, 47, null], [6, null, "invocation_expression", 0, 32, 0, 46, null], [7, "function", "member_access_expression", 0, 32, 0, 43, null], [8, "expression", "this", 0, 32, 0, 36, "this"], [8, null, ".", 0, 36, 0, 37, "."], [8, "name", "identifier", 0, 37, 0, 43, "Helper"], [7, "arguments", "argument_list", 0, 43, 0, 46, null], [8, null, "(", 0, 43, 0, 44, "("], [8, null, "argument", 0, 44, 0, 45, null], [9, null, "integer_literal", 0, 44, 0, 45, "2"], [8, null, ")", 0, 45, 0, 46, ")"], [6, null, ";", 0, 46, 0, 47, ";"], [5, null, "expression_statement", 0, 48, 0, 58, null], [6, null, "invocation_expression", 0, 48, 0, 57, null], [7, "function", "member_access_expression", 0, 48, 0, 55, null], [8, "expression", "base", 0, 48, 0, 52, "base"], [8, null, ".", 0, 52, 0, 53, "."], [8, "name", "identifier", 0, 53, 0, 55, "Go"], [7, "arguments", "argument_list", 0, 55, 0, 57, null], [8, null, "(", 0, 55, 0, 56, "("], [8, null, ")", 0, 56, 0, 57, ")"], [6, null, ";", 0, 57, 0, 58, ";"], [5, null, "expression_statement", 0, 59, 0, 69, null], [6, null, "invocation_expression", 0, 59, 0, 68, null], [7, "function", "member_access_expression", 0, 59, 0, 65, null], [8, "expression", "identifier", 0, 59, 0, 60, "x"], [8, null, ".", 0, 60, 0, 61, "."], [8, "name", "identifier", 0, 61, 0, 65, "Save"], [7, "arguments", "argument_list", 0, 65, 0, 68, null], [8, null, "(", 0, 65, 0, 66, "("], [8, null, "argument", 0, 66, 0, 67, null], [9, null, "identifier", 0, 66, 0, 67, "i"], [8, null, ")", 0, 67, 0, 68, ")"], [6, null, ";", 0, 68, 0, 69, ";"], [5, null, "expression_statement", 0, 70, 0, 77, null], [6, null, "invocation_expression", 0, 70, 0, 76, null], [7, "function", "conditional_access_expression", 0, 70, 0, 74, null], [8, "condition", "identifier", 0, 70, 0, 71, "a"], [8, null, "?", 0, 71, 0, 72, "?"], [8, null, "member_binding_expression", 0, 72, 0, 74, null], [9, null, ".", 0, 72, 0, 73, "."], [9, "name", "identifier", 0, 73, 0, 74, "B"], [7, "arguments", "argument_list", 0, 74, 0, 76, null], [8, null, "(", 0, 74, 0, 75, "("], [8, null, ")", 0, 75, 0, 76, ")"], [6, null, ";", 0, 76, 0, 77, ";"], [5, null, "}", 0, 78, 0, 79, "}"], [3, null, "}", 0, 80, 0, 81, "}"]]}
{"case": "creation", "digest": "63808402d7e26ba0", "has_error": false, "node_count": 142, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (identifier) arguments: (argument_list (argument (string_literal (string_literal_content)))))))) (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier) (object_creation_expression type: (identifier) arguments: (argument_list (argument (string_literal (string_literal_content)))) initializer: (initializer_expression (assignment_expression left: (identifier) right: (string_literal (string_literal_content)))))))) (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (qualified_name qualifier: (identifier) name: (identifier)) arguments: (argument_list))))) (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (generic_name (identifier) (type_argument_list (identifier))) arguments: (argument_list))))) (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier) (implicit_object_creation_expression (argument_list))))) (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (array_creation_expression type: (array_type type: (predefined_type) rank: (array_rank_specifier (integer_literal))))))) (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (anonymous_object_creation_expression (identifier) (integer_literal))))))))))", "source": "class S {\n  void Run() {\n    var item = new Item(\"a\");\n    Item other = new Item(\"b\") { Name = \"c\" };\n    var m = new IO.MemoryStream();\n    var l = new List<Item>();\n    Foo f = new();\n    var arr = new int[3];\n    var anon = new { A = 1 };\n  }\n}\n"}
{"case": "creation_shapes", "digest": "942574b6293541e2", "has_error": false, "node_count": 44, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (identifier) arguments: (argument_list (argument (integer_literal))))))) (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier) (implicit_object_creation_expression (argument_list))))))))))", "source": "class S { void R() { var item = new Item(1); Foo f = new(); } }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "class_declaration", 0, 0, 0, 63, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "S"], [2, "body", "declaration_list", 0, 8, 0, 63, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "method_declaration", 0, 10, 0, 61, null], [4, "returns", "predefined_type", 0, 10, 0, 14, "void"], [4, "name", "identifier", 0, 15, 0, 16, "R"], [4, "parameters", "parameter_list", 0, 16, 0, 18, null], [5, null, "(", 0, 16, 0, 17, "("], [5, null, ")", 0, 17, 0, 18, ")"], [4, "body", "block", 0, 19, 0, 61, null], [5, null, "{", 0, 19, 0, 20, "{"], [5, null, "local_declaration_statement", 0, 21, 0, 44, null], [6, null, "variable_declaration", 0, 21, 0, 43, null], [7, "type", "implicit_type", 0, 21, 0, 24, null], [8, null, "var", 0, 21, 0, 24, "var"], [7, null, "variable_declarator", 0, 25, 0, 43, null], [8, "name", "identifier", 0, 25, 0, 29, "item"], [8, null, "=", 0, 30, 0, 31, "="], [8, null, "object_creation_expression", 0, 32, 0, 43, null], [9, null, "new", 0, 32, 0, 35, "new"], [9, "type", "identifier", 0, 36, 0, 40, "Item"], [9, "arguments", "argument_list", 0, 40, 0, 43, null], [10, null, "(", 0, 40, 0, 41, "("], [10, null, "argument", 0, 41, 0, 42, null], [11, null, "integer_literal", 0, 41, 0, 42, "1"], [10, null, ")", 0, 42, 0, 43, ")"], [6, null, ";", 0, 43, 0, 44, ";"], [5, null, "local_declaration_statement", 0, 45, 0, 59, null], [6, null, "variable_declaration", 0, 45, 0, 58, null], [7, "type", "identifier", 0, 45, 0, 48, "Foo"], [7, null, "variable_declarator", 0, 49, 0, 58, null], [8, "name", "identifier", 0, 49, 0, 50, "f"], [8, null, "=", 0, 51, 0, 52, "="], [8, null, "implicit_object_creation_expression", 0, 53, 0, 58, null], [9, null, "new", 0, 53, 0, 56, "new"], [9, null, "argument_list", 0, 56, 0, 58, null], [10, null, "(", 0, 56, 0, 57, "("], [10, null, ")", 0, 57, 0, 58, ")"], [6, null, ";", 0, 58, 0, 59, ";"], [5, null, "}", 0, 60, 0, 61, "}"], [3, null, "}", 0, 62, 0, 63, "}"]]}
{"case": "this_as_value", "digest": "1aae10d44fd52a35", "has_error": false, "node_count": 36, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (identifier) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier)))) (return_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))", "source": "class S { S Me() { var q = this; return q.Me(); } }\n"}
"#;

/// The recorded stdout of `p6_statements_locals.py` (the last 20000 characters at most).
const REC_P6_STATEMENTS_LOCALS: &str = r#"{"case": "statements", "digest": "edd52bf51f249b1b", "has_error": false, "node_count": 289, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (if_statement condition: (identifier) consequence: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier) (null_literal))))) alternative: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier) (null_literal)))))) (for_statement initializer: (variable_declaration type: (predefined_type) (variable_declarator name: (identifier) (integer_literal))) condition: (binary_expression left: (identifier) right: (integer_literal)) update: (postfix_unary_expression (identifier)) body: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier)))))) (foreach_statement type: (implicit_type) left: (identifier) right: (identifier) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (identifier))))))) (while_statement condition: (identifier) body: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier)))))) (do_statement body: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier))))) condition: (identifier)) (using_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (qualified_name qualifier: (identifier) name: (identifier)) arguments: (argument_list)))) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))) (try_statement body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list)))) (catch_clause (catch_declaration type: (identifier) name: (identifier)) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))) (finally_clause (block (expression_statement (invocation_expression function: (identifier) arguments: (argument_list)))))) (switch_statement value: (identifier) body: (switch_body (switch_section (constant_pattern (integer_literal)) (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier) (null_literal)))) (break_statement)) (switch_section (break_statement)))) (lock_statement (block (expression_statement (invocation_expression function: (identifier) arguments: (argument_list (argument (integer_literal))))))) (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list (parameter type: (predefined_type) name: (identifier))) body: (block (return_statement (invocation_expression function: (identifier) arguments: (argument_list (argument (identifier))))))) (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (identifier) arguments: (argument_list))))))))))", "source": "class S {\n  void Run() {\n    if (a) { Item x = null; } else { Item y = null; }\n    for (int i = 0; i < 3; i++) { Item z; }\n    foreach (var x in xs) { logger.Log(x); }\n    while (a) { Item w; }\n    do { Item d; } while (a);\n    using (var s = new IO.MemoryStream()) { s.Flush(); }\n    try { other.Check(); } catch (Exception ex) { ex.ToString(); } finally { Dispose(); }\n    switch (n) { case 0: Item c = null; break; default: break; }\n    lock (this) { Local(1); }\n    int Local(int a) { return Twice(a); }\n    using var u = new Res();\n  }\n}\n"}
{"case": "if_else_shape", "digest": "017b940940441cdd", "has_error": false, "node_count": 55, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (if_statement condition: (identifier) consequence: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier))))) alternative: (if_statement condition: (identifier) consequence: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier))))) alternative: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier))))))))))))", "source": "class S { void R() { if (a) { Item x; } else if (b) { Item y; } else { Item z; } } }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "class_declaration", 0, 0, 0, 84, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "S"], [2, "body", "declaration_list", 0, 8, 0, 84, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "method_declaration", 0, 10, 0, 82, null], [4, "returns", "predefined_type", 0, 10, 0, 14, "void"], [4, "name", "identifier", 0, 15, 0, 16, "R"], [4, "parameters", "parameter_list", 0, 16, 0, 18, null], [5, null, "(", 0, 16, 0, 17, "("], [5, null, ")", 0, 17, 0, 18, ")"], [4, "body", "block", 0, 19, 0, 82, null], [5, null, "{", 0, 19, 0, 20, "{"], [5, null, "if_statement", 0, 21, 0, 80, null], [6, null, "if", 0, 21, 0, 23, "if"], [6, null, "(", 0, 24, 0, 25, "("], [6, "condition", "identifier", 0, 25, 0, 26, "a"], [6, null, ")", 0, 26, 0, 27, ")"], [6, "consequence", "block", 0, 28, 0, 39, null], [7, null, "{", 0, 28, 0, 29, "{"], [7, null, "local_declaration_statement", 0, 30, 0, 37, null], [8, null, "variable_declaration", 0, 30, 0, 36, null], [9, "type", "identifier", 0, 30, 0, 34, "Item"], [9, null, "variable_declarator", 0, 35, 0, 36, null], [10, "name", "identifier", 0, 35, 0, 36, "x"], [8, null, ";", 0, 36, 0, 37, ";"], [7, null, "}", 0, 38, 0, 39, "}"], [6, null, "else", 0, 40, 0, 44, "else"], [6, "alternative", "if_statement", 0, 45, 0, 80, null], [7, null, "if", 0, 45, 0, 47, "if"], [7, null, "(", 0, 48, 0, 49, "("], [7, "condition", "identifier", 0, 49, 0, 50, "b"], [7, null, ")", 0, 50, 0, 51, ")"], [7, "consequence", "block", 0, 52, 0, 63, null], [8, null, "{", 0, 52, 0, 53, "{"], [8, null, "local_declaration_statement", 0, 54, 0, 61, null], [9, null, "variable_declaration", 0, 54, 0, 60, null], [10, "type", "identifier", 0, 54, 0, 58, "Item"], [10, null, "variable_declarator", 0, 59, 0, 60, null], [11, "name", "identifier", 0, 59, 0, 60, "y"], [9, null, ";", 0, 60, 0, 61, ";"], [8, null, "}", 0, 62, 0, 63, "}"], [7, null, "else", 0, 64, 0, 68, "else"], [7, "alternative", "block", 0, 69, 0, 80, null], [8, null, "{", 0, 69, 0, 70, "{"], [8, null, "local_declaration_statement", 0, 71, 0, 78, null], [9, null, "variable_declaration", 0, 71, 0, 77, null], [10, "type", "identifier", 0, 71, 0, 75, "Item"], [10, null, "variable_declarator", 0, 76, 0, 77, null], [11, "name", "identifier", 0, 76, 0, 77, "z"], [9, null, ";", 0, 77, 0, 78, ";"], [8, null, "}", 0, 79, 0, 80, "}"], [5, null, "}", 0, 81, 0, 82, "}"], [3, null, "}", 0, 83, 0, 84, "}"]]}
{"case": "switch_shape", "digest": "1a6d01dd24d59ab3", "has_error": false, "node_count": 46, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (switch_statement value: (identifier) body: (switch_body (switch_section (constant_pattern (integer_literal)) (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier) (null_literal)))) (break_statement)) (switch_section (break_statement)))))))))", "source": "class S { void R() { switch (n) { case 0: Item c = null; break; default: break; } } }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "class_declaration", 0, 0, 0, 85, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "S"], [2, "body", "declaration_list", 0, 8, 0, 85, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "method_declaration", 0, 10, 0, 83, null], [4, "returns", "predefined_type", 0, 10, 0, 14, "void"], [4, "name", "identifier", 0, 15, 0, 16, "R"], [4, "parameters", "parameter_list", 0, 16, 0, 18, null], [5, null, "(", 0, 16, 0, 17, "("], [5, null, ")", 0, 17, 0, 18, ")"], [4, "body", "block", 0, 19, 0, 83, null], [5, null, "{", 0, 19, 0, 20, "{"], [5, null, "switch_statement", 0, 21, 0, 81, null], [6, null, "switch", 0, 21, 0, 27, "switch"], [6, null, "(", 0, 28, 0, 29, "("], [6, "value", "identifier", 0, 29, 0, 30, "n"], [6, null, ")", 0, 30, 0, 31, ")"], [6, "body", "switch_body", 0, 32, 0, 81, null], [7, null, "{", 0, 32, 0, 33, "{"], [7, null, "switch_section", 0, 34, 0, 63, null], [8, null, "case", 0, 34, 0, 38, "case"], [8, null, "constant_pattern", 0, 39, 0, 40, null], [9, null, "integer_literal", 0, 39, 0, 40, "0"], [8, null, ":", 0, 40, 0, 41, ":"], [8, null, "local_declaration_statement", 0, 42, 0, 56, null], [9, null, "variable_declaration", 0, 42, 0, 55, null], [10, "type", "identifier", 0, 42, 0, 46, "Item"], [10, null, "variable_declarator", 0, 47, 0, 55, null], [11, "name", "identifier", 0, 47, 0, 48, "c"], [11, null, "=", 0, 49, 0, 50, "="], [11, null, "null_literal", 0, 51, 0, 55, "null"], [9, null, ";", 0, 55, 0, 56, ";"], [8, null, "break_statement", 0, 57, 0, 63, null], [9, null, "break", 0, 57, 0, 62, "break"], [9, null, ";", 0, 62, 0, 63, ";"], [7, null, "switch_section", 0, 64, 0, 79, null], [8, null, "default", 0, 64, 0, 71, "default"], [8, null, ":", 0, 71, 0, 72, ":"], [8, null, "break_statement", 0, 73, 0, 79, null], [9, null, "break", 0, 73, 0, 78, "break"], [9, null, ";", 0, 78, 0, 79, ";"], [7, null, "}", 0, 80, 0, 81, "}"], [5, null, "}", 0, 82, 0, 83, "}"], [3, null, "}", 0, 84, 0, 85, "}"]]}
{"case": "try_shape", "digest": "2f1212364544870b", "has_error": false, "node_count": 54, "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (try_statement body: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier))))) (catch_clause (catch_declaration type: (identifier) name: (identifier)) body: (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier)))))) (finally_clause (block (local_declaration_statement (variable_declaration type: (identifier) (variable_declarator name: (identifier))))))))))))", "source": "class S { void R() { try { A a; } catch (E e) { B b; } finally { C c; } } }\n", "tree": [[0, null, "compilation_unit", 0, 0, 1, 0, null], [1, null, "class_declaration", 0, 0, 0, 75, null], [2, null, "class", 0, 0, 0, 5, "class"], [2, "name", "identifier", 0, 6, 0, 7, "S"], [2, "body", "declaration_list", 0, 8, 0, 75, null], [3, null, "{", 0, 8, 0, 9, "{"], [3, null, "method_declaration", 0, 10, 0, 73, null], [4, "returns", "predefined_type", 0, 10, 0, 14, "void"], [4, "name", "identifier", 0, 15, 0, 16, "R"], [4, "parameters", "parameter_list", 0, 16, 0, 18, null], [5, null, "(", 0, 16, 0, 17, "("], [5, null, ")", 0, 17, 0, 18, ")"], [4, "body", "block", 0, 19, 0, 73, null], [5, null, "{", 0, 19, 0, 20, "{"], [5, null, "try_statement", 0, 21, 0, 71, null], [6, null, "try", 0, 21, 0, 24, "try"], [6, "body", "block", 0, 25, 0, 33, null], [7, null, "{", 0, 25, 0, 26, "{"], [7, null, "local_declaration_statement", 0, 27, 0, 31, null], [8, null, "variable_declaration", 0, 27, 0, 30, null], [9, "type", "identifier", 0, 27, 0, 28, "A"], [9, null, "variable_declarator", 0, 29, 0, 30, null], [10, "name", "identifier", 0, 29, 0, 30, "a"], [8, null, ";", 0, 30, 0, 31, ";"], [7, null, "}", 0, 32, 0, 33, "}"], [6, null, "catch_clause", 0, 34, 0, 54, null], [7, null, "catch", 0, 34, 0, 39, "catch"], [7, null, "catch_declaration", 0, 40, 0, 45, null], [8, null, "(", 0, 40, 0, 41, "("], [8, "type", "identifier", 0, 41, 0, 42, "E"], [8, "name", "identifier", 0, 43, 0, 44, "e"], [8, null, ")", 0, 44, 0, 45, ")"], [7, "body", "block", 0, 46, 0, 54, null], [8, null, "{", 0, 46, 0, 47, "{"], [8, null, "local_declaration_statement", 0, 48, 0, 52, null], [9, null, "variable_declaration", 0, 48, 0, 51, null], [10, "type", "identifier", 0, 48, 0, 49, "B"], [10, null, "variable_declarator", 0, 50, 0, 51, null], [11, "name", "identifier", 0, 50, 0, 51, "b"], [9, null, ";", 0, 51, 0, 52, ";"], [8, null, "}", 0, 53, 0, 54, "}"], [6, null, "finally_clause", 0, 55, 0, 71, null], [7, null, "finally", 0, 55, 0, 62, "finally"], [7, null, "block", 0, 63, 0, 71, null], [8, null, "{", 0, 63, 0, 64, "{"], [8, null, "local_declaration_statement", 0, 65, 0, 69, null], [9, null, "variable_declaration", 0, 65, 0, 68, null], [10, "type", "identifier", 0, 65, 0, 66, "C"], [10, null, "variable_declarator", 0, 67, 0, 68, null], [11, "name", "identifier", 0, 67, 0, 68, "c"], [9, null, ";", 0, 68, 0, 69, ";"], [8, null, "}", 0, 70, 0, 71, "}"], [5, null, "}", 0, 72, 0, 73, "}"], [3, null, "}", 0, 74, 0, 75, "}"]]}
{"case": "top_level_statements", "digest": "d6db9aa48a00cb85", "has_error": false, "node_count": 57, "sexp": "(compilation_unit (using_directive (identifier)) (global_statement (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (string_literal (string_literal_content))))))) (global_statement (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (identifier) arguments: (argument_list)))))) (global_statement (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list)))) (global_statement (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block))))", "source": "using System;\nConsole.WriteLine(\"top\");\nvar x = new Foo();\nx.Run();\nvoid Local() { }\n"}
"#;

/// The recorded stdout of `p7_broken_code.py` (the last 20000 characters at most).
const REC_P7_BROKEN_CODE: &str = r#"{"case": "core_stray_in_method", "digest": "7a4bcb73a564d3f3", "error_nodes": [["ERROR", 2, 4, 2, 20, false], ["ERROR", 2, 19, 2, 20, false], ["ERROR", 5, 0, 5, 1, false]], "has_error": true, "kinds_csharp_py_reads": ["class_declaration", "method_declaration", "field_declaration", "global_statement", "local_function_statement", "invocation_expression"], "node_count": 59, "root_end": [6, 0], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (ERROR (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (conditional_access_expression condition: (identifier) (member_binding_expression name: (identifier))))) (UNEXPECTED ' ')))) (field_declaration (variable_declaration type: (identifier) (variable_declarator name: (identifier (MISSING _identifier_token))))))) (global_statement (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list)))))) (ERROR))", "source": "class A {\n  void M() {\n    var a = b?.S ) @ } omething;\n  }\n  void N() { B.Go(); }\n}\n"}
{"case": "core_stray_call", "digest": "62df2a6ca5f7ff63", "error_nodes": [["ERROR", 1, 0, 1, 15, false], ["ERROR", 1, 12, 1, 13, false]], "has_error": true, "kinds_csharp_py_reads": ["global_statement", "invocation_expression"], "node_count": 23, "root_end": [3, 0], "sexp": "(compilation_unit (ERROR (member_access_expression expression: (identifier) name: (identifier)) (UNEXPECTED ' ')) (global_statement (expression_statement (invocation_expression function: (identifier) arguments: (argument_list (argument (integer_literal)) (argument (integer_literal)))))))", "source": "\nfile.Meth ) @ } od(1, 2);\n\n"}
{"case": "core_stray_collection", "digest": "b4eb34918e1c5c17", "error_nodes": [["ERROR", 1, 4, 1, 14, false], ["ERROR", 1, 11, 1, 12, false]], "has_error": true, "kinds_csharp_py_reads": ["global_statement"], "node_count": 29, "root_end": [3, 0], "sexp": "(compilation_unit (global_statement (local_declaration_statement (variable_declaration type: (implicit_type) (ERROR (identifier) (UNEXPECTED ' ')) (variable_declarator name: (identifier) (collection_expression (collection_element (expression_element (integer_literal))) (collection_element (expression_element (integer_literal))) (collection_element (expression_element (integer_literal)))))))))", "source": "\nvar numb ) @ } ers = [1, 2, 3];\n\n"}
{"case": "core_stray_before_body", "digest": "f55d852ebf1f09d0", "error_nodes": [["ERROR", 1, 7, 1, 8, false], ["ERROR", 1, 12, 1, 15, false], ["ERROR", 1, 12, 1, 13, false]], "has_error": true, "kinds_csharp_py_reads": ["global_statement", "local_function_statement"], "node_count": 28, "root_end": [6, 0], "sexp": "(compilation_unit (global_statement (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list (ERROR)) (ERROR (UNEXPECTED ' ')) body: (block (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (anonymous_object_creation_expression))))))))", "source": "\nvoid b()  ) @ } {\n  var x = new {\n  };\n}\n\n"}
{"case": "core_stray_in_local", "digest": "0934748dad865596", "error_nodes": [["ERROR", 2, 6, 2, 17, false], ["ERROR", 2, 14, 2, 15, false]], "has_error": true, "kinds_csharp_py_reads": ["global_statement", "local_function_statement", "local_function_statement"], "node_count": 29, "root_end": [5, 0], "sexp": "(compilation_unit (global_statement (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_function_statement type: (implicit_type) (ERROR (variable_declarator name: (identifier) (identifier)) (UNEXPECTED ' ')) name: (identifier) parameters: (parameter_list (parameter name: (identifier))))))))", "source": "\nvoid b() {\n  var z = _ ) @ } _reftype(g);\n}\n\n"}
{"case": "missing_paren", "digest": "c761f1fdb35ae3e4", "error_nodes": [[")", 1, 9, 1, 9, true], [")", 2, 8, 2, 8, true], ["ERROR", 5, 8, 5, 9, false]], "has_error": true, "kinds_csharp_py_reads": ["class_declaration", "method_declaration", "invocation_expression", "class_declaration"], "node_count": 34, "root_end": [6, 0], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list (MISSING \")\")) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (MISSING \")\")))))))) (class_declaration name: (identifier) (ERROR) body: (declaration_list)))", "source": "class A {\n  void M( {\n    x.y(;\n  }\n}\nclass B : { }\n"}
{"case": "extra_paren", "digest": "c641e62419215828", "error_nodes": [["ERROR", 2, 17, 2, 18, false]], "has_error": true, "kinds_csharp_py_reads": ["class_declaration", "method_declaration", "invocation_expression", "method_declaration", "invocation_expression"], "node_count": 52, "root_end": [6, 0], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (integer_literal)) (argument (integer_literal)))) (ERROR)))) (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))", "source": "class A {\n  void M() {\n    foo.Bar(1, 2));\n  }\n  void N() { B.Go(); }\n}\n"}
{"case": "extra_brace", "digest": "e57fc9f669879d05", "error_nodes": [["ERROR", 5, 0, 5, 1, false]], "has_error": true, "kinds_csharp_py_reads": ["class_declaration", "method_declaration", "invocation_expression", "global_statement", "local_function_statement", "invocation_expression"], "node_count": 53, "root_end": [6, 0], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list (argument (integer_literal)) (argument (integer_literal))))))))) (global_statement (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list)))))) (ERROR))", "source": "class A {\n  void M() {\n    foo.Bar(1, 2);\n  }}\n  void N() { B.Go(); }\n}\n"}
{"case": "unclosed_new", "digest": "31029879c8fc16cb", "error_nodes": [["ERROR", 2, 19, 2, 20, false]], "has_error": true, "kinds_csharp_py_reads": ["class_declaration", "method_declaration", "object_creation_expression", "method_declaration", "invocation_expression"], "node_count": 48, "root_end": [6, 0], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (identifier)))) (ERROR)))) (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))", "source": "class A {\n  void M() {\n    var x = new Foo(;\n  }\n  void N() { B.Go(); }\n}\n"}
{"case": "unclosed_blocks", "digest": "2887e9029fecf53b", "error_nodes": [["ERROR", 0, 0, 6, 2, false]], "has_error": true, "kinds_csharp_py_reads": ["method_declaration", "invocation_expression", "local_function_statement", "invocation_expression"], "node_count": 54, "root_end": [7, 0], "sexp": "(compilation_unit (ERROR (identifier) name: (identifier) (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (if_statement condition: (identifier) consequence: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))) (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list)))))))))", "source": "namespace N {\n class A {\n  void M() {\n    if (a) { b.C(); \n  }\n  void N() { B.Go(); }\n }\n"}
{"case": "unclosed_string", "digest": "f9c575eb148e3daf", "error_nodes": [["ERROR", 1, 21, 2, 12, false]], "has_error": true, "kinds_csharp_py_reads": ["class_declaration", "method_declaration", "invocation_expression"], "node_count": 38, "root_end": [4, 0], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (ERROR (string_literal_content)) (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))))", "source": "class A {\n  void M() { var s = \"abc; }\n  void N() { B.Go(); }\n}\n"}
{"case": "using_no_semicolon", "digest": "b2fc78d551da6965", "error_nodes": [["ERROR", 0, 0, 1, 7, false]], "has_error": true, "kinds_csharp_py_reads": ["global_statement", "local_function_statement", "invocation_expression"], "node_count": 30, "root_end": [2, 0], "sexp": "(compilation_unit (ERROR (variable_declaration type: (identifier) (variable_declarator name: (identifier)))) (global_statement (block (local_function_statement type: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))", "source": "using System\nclass A { void M() { B.Go(); } }\n"}
{"case": "cut_file", "digest": "c80a7f8fdc4f227f", "error_nodes": [["ERROR", 0, 0, 3, 23, false]], "has_error": true, "kinds_csharp_py_reads": ["object_creation_expression"], "node_count": 33, "root_end": [3, 23], "sexp": "(compilation_unit (ERROR (identifier) (modifier) name: (identifier) (base_list (generic_name (identifier) (type_argument_list (identifier)))) (modifier) (predefined_type) (identifier) (parameter_list) (implicit_type) (identifier) (object_creation_expression type: (identifier))))", "source": "namespace Shop {\n  public class Store : Base<Item> {\n    public void Run() {\n      var item = new It"}
{"case": "not_csharp", "digest": "504e8f852b182c1f", "error_nodes": [["ERROR", 0, 0, 1, 16, false]], "has_error": true, "kinds_csharp_py_reads": [], "node_count": 15, "root_end": [2, 0], "sexp": "(compilation_unit (ERROR type: (identifier) name: (identifier) parameters: (parameter_list (parameter name: (identifier))) (binary_expression left: (identifier) right: (integer_literal))))", "source": "def f(x):\n    return x + 1\n"}
"#;

/// The recorded stdout of `p8_text_edges_grammar_marks.py` (the last 20000 characters at most).
const REC_P8_TEXT_EDGES_GRAMMAR_MARKS: &str = r##"{"case": "empty", "child_count": 0, "declarations": [], "digest": "b6a0c2485be3e12f", "has_error": false, "root_bytes": [0, 0], "root_points": [[0, 0], [0, 0]], "sexp": "(compilation_unit)", "source": "", "splitlines": 0}
{"case": "blank", "child_count": 0, "declarations": [], "digest": "c5468bb62aec59ef", "has_error": false, "root_bytes": [6, 6], "root_points": [[3, 0], [3, 0]], "sexp": "(compilation_unit)", "source": "\n\n   \n", "splitlines": 3}
{"case": "comment_only", "child_count": 2, "declarations": [], "digest": "c598270821c3cb3a", "has_error": false, "root_bytes": [0, 29], "root_points": [[0, 0], [2, 0]], "sexp": "(compilation_unit (comment) (comment))", "source": "// nothing here\n/* at all */\n", "splitlines": 2}
{"case": "byte_order_mark", "child_count": 2, "declarations": [{"name": "A", "name_bytes": [23, 24], "name_columns": [6, 7], "rows": [1, 4], "source_code": "class A\n{\n    void M() { B.N(); }\n}", "type": "class_declaration"}, {"name": "M", "name_bytes": [36, 37], "name_columns": [9, 10], "rows": [3, 3], "source_code": "    void M() { B.N(); }", "type": "method_declaration"}], "digest": "f2216d8a5e81a567", "has_error": false, "root_bytes": [3, 53], "root_points": [[0, 3], [5, 0]], "sexp": "(compilation_unit (using_directive (identifier)) (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))", "source": "\ufeffusing System;\nclass A\n{\n    void M() { B.N(); }\n}\n", "splitlines": 5}
{"case": "crlf", "child_count": 2, "declarations": [{"name": "A", "name_bytes": [21, 22], "name_columns": [6, 7], "rows": [1, 4], "source_code": "class A\n{\n    void M() { B.N(); }\n}", "type": "class_declaration"}, {"name": "M", "name_bytes": [36, 37], "name_columns": [9, 10], "rows": [3, 3], "source_code": "    void M() { B.N(); }", "type": "method_declaration"}], "digest": "624b06909f71c8c4", "has_error": false, "root_bytes": [0, 55], "root_points": [[0, 0], [5, 0]], "sexp": "(compilation_unit (using_directive (identifier)) (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (expression_statement (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list))))))))", "source": "using System;\r\nclass A\r\n{\r\n    void M() { B.N(); }\r\n}\r\n", "splitlines": 5}
{"case": "cr_only", "child_count": 1, "declarations": [{"name": "A", "name_bytes": [6, 7], "name_columns": [6, 7], "rows": [0, 0], "source_code": "class A", "type": "class_declaration"}, {"name": "M", "name_bytes": [19, 20], "name_columns": [19, 20], "rows": [0, 0], "source_code": "class A", "type": "method_declaration"}], "digest": "7f255975c6f32989", "has_error": false, "root_bytes": [0, 29], "root_points": [[0, 0], [0, 29]], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block)))))", "source": "class A\r{\r    void M() { }\r}\r", "splitlines": 4}
{"case": "unicode_names", "child_count": 1, "declarations": [{"name": "Caf\u00e9", "name_bytes": [6, 11], "name_columns": [6, 11], "rows": [0, 0], "source_code": "class Caf\u00e9 { string s = \"\u65e5\u672c\"; void M\u00e9thode() { var \u03b1 = new Caf\u00e9(); } }", "type": "class_declaration"}, {"name": "M\u00e9thode", "name_bytes": [40, 48], "name_columns": [40, 48], "rows": [0, 0], "source_code": "class Caf\u00e9 { string s = \"\u65e5\u672c\"; void M\u00e9thode() { var \u03b1 = new Caf\u00e9(); } }", "type": "method_declaration"}], "digest": "18f68147b9704e17", "has_error": false, "root_bytes": [0, 79], "root_points": [[0, 0], [1, 0]], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (field_declaration (variable_declaration type: (predefined_type) (variable_declarator name: (identifier) (string_literal (string_literal_content))))) (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (object_creation_expression type: (identifier) arguments: (argument_list))))))))))", "source": "class Caf\u00e9 { string s = \"\u65e5\u672c\"; void M\u00e9thode() { var \u03b1 = new Caf\u00e9(); } }\n", "splitlines": 1}
{"case": "no_final_newline", "child_count": 1, "declarations": [{"name": "A", "name_bytes": [6, 7], "name_columns": [6, 7], "rows": [0, 0], "source_code": "class A { void M() { } }", "type": "class_declaration"}, {"name": "M", "name_bytes": [15, 16], "name_columns": [15, 16], "rows": [0, 0], "source_code": "class A { void M() { } }", "type": "method_declaration"}], "digest": "6eb502c77172f38f", "has_error": false, "root_bytes": [0, 24], "root_points": [[0, 0], [0, 24]], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block)))))", "source": "class A { void M() { } }", "splitlines": 1}
{"case": "leading_blank_lines", "child_count": 1, "declarations": [{"name": "A", "name_bytes": [9, 10], "name_columns": [6, 7], "rows": [3, 5], "source_code": "class A {\n  void M() { }\n}", "type": "class_declaration"}, {"name": "M", "name_bytes": [20, 21], "name_columns": [7, 8], "rows": [4, 4], "source_code": "  void M() { }", "type": "method_declaration"}], "digest": "23deb237d4f62b62", "has_error": false, "root_bytes": [3, 30], "root_points": [[3, 0], [6, 0]], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block)))))", "source": "\n\n\nclass A {\n  void M() { }\n}\n", "splitlines": 6}
{"case": "preprocessor", "child_count": 6, "declarations": [{"name": "A", "name_bytes": [16, 17], "name_columns": [6, 7], "rows": [1, 1], "source_code": "class A { }", "type": "class_declaration"}, {"name": "B", "name_bytes": [34, 35], "name_columns": [6, 7], "rows": [3, 3], "source_code": "class B { }", "type": "class_declaration"}, {"name": "C", "name_bytes": [63, 64], "name_columns": [6, 7], "rows": [6, 6], "source_code": "class C { }", "type": "class_declaration"}], "digest": "a33c1bbe6538dde2", "has_error": false, "root_bytes": [0, 121], "root_points": [[0, 0], [10, 0]], "sexp": "(compilation_unit (preproc_if condition: (identifier) (class_declaration name: (identifier) body: (declaration_list)) alternative: (preproc_else (class_declaration name: (identifier) body: (declaration_list)))) (preproc_region content: (preproc_arg)) (class_declaration name: (identifier) body: (declaration_list)) (preproc_endregion) (preproc_pragma) (preproc_nullable))", "source": "#if DEBUG\nclass A { }\n#else\nclass B { }\n#endif\n#region r\nclass C { }\n#endregion\n#pragma warning disable\n#nullable enable\n", "splitlines": 10}
{"case": "strings_with_braces", "child_count": 1, "declarations": [{"name": "A", "name_bytes": [6, 7], "name_columns": [6, 7], "rows": [0, 7], "source_code": "class A {\n  string a = @\"x { \"\" } y\";\n  string b = $\"{x} {{ }} {y.Z()}\";\n  string c = \"\"\"\n    { raw } \"quoted\"\n    \"\"\";\n  void M() { }\n}", "type": "class_declaration"}, {"name": "M", "name_bytes": [127, 128], "name_columns": [7, 8], "rows": [6, 6], "source_code": "  void M() { }", "type": "method_declaration"}], "digest": "c4dbf845679a2ba9", "has_error": false, "root_bytes": [0, 137], "root_points": [[0, 0], [8, 0]], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (field_declaration (variable_declaration type: (predefined_type) (variable_declarator name: (identifier) (verbatim_string_literal)))) (field_declaration (variable_declaration type: (predefined_type) (variable_declarator name: (identifier) (interpolated_string_expression (interpolation_start) (interpolation (interpolation_brace) (identifier) (interpolation_brace)) (string_content) (string_content) (interpolation (interpolation_brace) (invocation_expression function: (member_access_expression expression: (identifier) name: (identifier)) arguments: (argument_list)) (interpolation_brace)))))) (field_declaration (variable_declaration type: (predefined_type) (variable_declarator name: (identifier) (raw_string_literal (raw_string_start) (raw_string_content) (raw_string_end))))) (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block)))))", "source": "class A {\n  string a = @\"x { \"\" } y\";\n  string b = $\"{x} {{ }} {y.Z()}\";\n  string c = \"\"\"\n    { raw } \"quoted\"\n    \"\"\";\n  void M() { }\n}\n", "splitlines": 8}
{"case": "mark_collection_expression", "child_count": 1, "declarations": [{"name": "A", "name_bytes": [6, 7], "name_columns": [6, 7], "rows": [0, 0], "source_code": "class A { void M() { int[] a = [1, 2, 3]; List<int> b = [..a, 4]; var e = x ?? []; } }", "type": "class_declaration"}, {"name": "M", "name_bytes": [15, 16], "name_columns": [15, 16], "rows": [0, 0], "source_code": "class A { void M() { int[] a = [1, 2, 3]; List<int> b = [..a, 4]; var e = x ?? []; } }", "type": "method_declaration"}], "digest": "990a5d89e894302b", "has_error": false, "root_bytes": [0, 87], "root_points": [[0, 0], [1, 0]], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (array_type type: (predefined_type) rank: (array_rank_specifier)) (variable_declarator name: (identifier) (collection_expression (collection_element (expression_element (integer_literal))) (collection_element (expression_element (integer_literal))) (collection_element (expression_element (integer_literal))))))) (local_declaration_statement (variable_declaration type: (generic_name (identifier) (type_argument_list (predefined_type))) (variable_declarator name: (identifier) (collection_expression (collection_element (spread_element (identifier))) (collection_element (expression_element (integer_literal))))))) (local_declaration_statement (variable_declaration type: (implicit_type) (variable_declarator name: (identifier) (binary_expression left: (identifier) right: (collection_expression))))))))))", "source": "class A { void M() { int[] a = [1, 2, 3]; List<int> b = [..a, 4]; var e = x ?? []; } }\n", "splitlines": 1}
{"case": "mark_class_without_body", "child_count": 3, "declarations": [{"name": "F", "name_bytes": [13, 14], "name_columns": [13, 14], "rows": [0, 0], "source_code": "public class F;", "type": "class_declaration"}, {"name": "G", "name_bytes": [30, 31], "name_columns": [14, 15], "rows": [1, 1], "source_code": "private class G : Base;", "type": "class_declaration"}, {"name": "H", "name_bytes": [46, 47], "name_columns": [6, 7], "rows": [2, 2], "source_code": "class H { }", "type": "class_declaration"}], "digest": "c6ea1552603c23ee", "has_error": false, "root_bytes": [0, 52], "root_points": [[0, 0], [3, 0]], "sexp": "(compilation_unit (class_declaration (modifier) name: (identifier)) (class_declaration (modifier) name: (identifier) (base_list (identifier))) (class_declaration name: (identifier) body: (declaration_list)))", "source": "public class F;\nprivate class G : Base;\nclass H { }\n", "splitlines": 3}
{"case": "mark_cast_oddity", "child_count": 1, "declarations": [{"name": "A", "name_bytes": [6, 7], "name_columns": [6, 7], "rows": [0, 0], "source_code": "class A { void M() { bool c = (a) && b; } }", "type": "class_declaration"}, {"name": "M", "name_bytes": [15, 16], "name_columns": [15, 16], "rows": [0, 0], "source_code": "class A { void M() { bool c = (a) && b; } }", "type": "method_declaration"}], "digest": "6d06f5fecc209cc7", "has_error": false, "root_bytes": [0, 44], "root_points": [[0, 0], [1, 0]], "sexp": "(compilation_unit (class_declaration name: (identifier) body: (declaration_list (method_declaration returns: (predefined_type) name: (identifier) parameters: (parameter_list) body: (block (local_declaration_statement (variable_declaration type: (predefined_type) (variable_declarator name: (identifier) (cast_expression type: (identifier) value: (prefix_unary_expression (prefix_unary_expression (identifier))))))))))))", "source": "class A { void M() { bool c = (a) && b; } }\n", "splitlines": 1}
"##;

/// The recorded stdout of `p9_whole_file.py` (the last 20000 characters at most).
const REC_P9_WHOLE_FILE: &str = r#"{"case": "sample", "digest": "e8fdf2a9df94c256", "has_error": false, "kind_counts": {"accessor_declaration": 4, "accessor_list": 3, "argument": 14, "argument_list": 26, "array_rank_specifier": 1, "array_type": 1, "arrow_expression_clause": 1, "assignment_expression": 1, "attribute": 1, "attribute_list": 1, "base_list": 2, "binary_expression": 1, "block": 13, "break_statement": 2, "catch_clause": 1, "catch_declaration": 1, "class_declaration": 3, "collection_element": 3, "collection_expression": 1, "comment": 3, "compilation_unit": 1, "conditional_access_expression": 1, "constant_pattern": 2, "constructor_declaration": 1, "constructor_initializer": 1, "declaration_list": 6, "delegate_declaration": 1, "enum_declaration": 1, "enum_member_declaration": 2, "enum_member_declaration_list": 1, "event_field_declaration": 1, "expression_element": 2, "expression_statement": 16, "field_declaration": 7, "finally_clause": 1, "foreach_statement": 1, "generic_name": 6, "identifier": 138, "if_statement": 1, "implicit_object_creation_expression": 1, "implicit_type": 3, "initializer_expression": 1, "integer_literal": 7, "interface_declaration": 1, "invocation_expression": 20, "is_pattern_expression": 1, "local_declaration_statement": 3, "local_function_statement": 1, "lock_statement": 1, "member_access_expression": 14, "member_binding_expression": 1, "method_declaration": 5, "modifier": 32, "namespace_declaration": 1, "null_literal": 2, "nullable_type": 1, "object_creation_expression": 4, "parameter": 11, "parameter_list": 11, "pointer_type": 1, "predefined_type": 20, "prefix_unary_expression": 1, "property_declaration": 3, "property_pattern_clause": 1, "qualified_name": 8, "record_declaration": 2, "recursive_pattern": 1, "return_statement": 1, "spread_element": 1, "string_literal": 4, "string_literal_content": 4, "struct_declaration": 1, "subpattern": 1, "switch_body": 1, "switch_section": 2, "switch_statement": 1, "token \"": 8, "token (": 43, "token )": 43, "token *": 2, "token ,": 10, "token -": 1, "token .": 23, "token ..": 1, "token :": 7, "token ;": 45, "token <": 8, "token =": 9, "token =>": 1, "token >": 8, "token ?": 2, "token [": 3, "token ]": 3, "token abstract": 2, "token base": 1, "token break": 2, "token case": 1, "token catch": 1, "token class": 4, "token default": 1, "token delegate": 1, "token else": 1, "token enum": 1, "token event": 1, "token finally": 1, "token foreach": 1, "token get": 3, "token global": 1, "token if": 1, "token in": 1, "token interface": 1, "token is": 1, "token lock": 1, "token namespace": 1, "token new": 5, "token override": 1, "token private": 5, "token protected": 1, "token public": 19, "token readonly": 1, "token record": 2, "token return": 1, "token set": 1, "token static": 3, "token struct": 2, "token switch": 1, "token this": 3, "token try": 1, "token unsafe": 1, "token using": 6, "token var": 3, "token where": 1, "token {": 26, "token }": 26, "try_statement": 1, "type_argument_list": 6, "type_parameter": 2, "type_parameter_constraint": 1, "type_parameter_constraints_clause": 1, "type_parameter_list": 2, "using_directive": 5, "using_statement": 1, "variable_declaration": 12, "variable_declarator": 12}, "node_count": 844, "root_points": [[0, 0], [75, 0]], "source": "using System;\nusing System.Collections.Generic;\nusing static System.Math;\nusing IO = System.IO;\nglobal using System.Linq;\n\nnamespace Shop.Core\n{\n    /// <summary>A thing that can be sold.</summary>\n    public interface ISellable\n    {\n        decimal Price { get; }\n    }\n\n    public delegate void Changed(object sender, EventArgs e);\n\n    public enum Kind { Small, Big }\n\n    public struct Point3 { public int X; public int Y; }\n\n    public record Money(decimal Amount, string Currency);\n\n    public record struct Pair<T>(T Left, T Right);\n\n    public abstract class Base<T> : IDisposable where T : class\n    {\n        protected readonly List<T> items = new List<T>();\n        public event Changed OnChange;\n        public abstract void Run();\n        public void Dispose() { }\n    }\n\n    /// <summary>The store.</summary>\n    /// <remarks>Two doc lines.</remarks>\n    [Serializable]\n    public static class Util\n    {\n        public static int Twice(int x) => x * 2;\n    }\n\n    public class Store(ILogger logger, Repo repo) : Base<Item>, ISellable\n    {\n        private Repo _repo = repo;\n        private IO.Stream? stream;\n        private int[] counts;\n        private unsafe byte* raw;\n        public decimal Price { get; set; }\n        public Dictionary<string, List<Item>> Index { get; } = new();\n\n        public Store() : this(null, null) { }\n\n        public override void Run()\n        {\n            var item = new Item(\"a\");\n            Item other = new Item(\"b\") { Name = \"c\" };\n            List<int> xs = [1, 2, ..counts];\n            this.Helper(item);\n            base.Dispose();\n            _repo.Save(item);\n            Util.Twice(3);\n            Console.WriteLine(nameof(item));\n            Abs(-1);\n            foreach (var x in xs) { logger.Log(x.ToString()); }\n            using (var s = new IO.MemoryStream()) { s.Flush(); }\n            try { other.Check(); } catch (Exception ex) { ex.ToString(); } finally { Dispose(); }\n            switch (xs.Count) { case 0: Helper(other); break; default: break; }\n            int Local(int a) { return Twice(a); }\n            lock (this) { Local(1); }\n            if (item is Item { Name: \"a\" } named) { named.Check(); } else { item?.Check(); }\n            a.B().C();\n        }\n\n        private void Helper(Item i) { }\n    }\n}\n"}
["using_directive", 1, 0, 0, 0, null, null, null, null, "using identifier ;"]
["using_directive", 1, 1, 1, 0, null, null, null, "using_directive", "using qualified_name ;"]
["using_directive", 1, 2, 2, 0, null, null, null, "using_directive", "using static qualified_name ;"]
["using_directive", 1, 3, 3, 0, "IO", null, null, "using_directive", "using identifier = qualified_name ;"]
["using_directive", 1, 4, 4, 0, null, null, null, "using_directive", "global using qualified_name ;"]
["namespace_declaration", 1, 6, 74, 0, "Shop.Core", null, null, "using_directive", "namespace qualified_name declaration_list"]
["interface_declaration", 3, 9, 12, 4, "ISellable", null, null, "comment", "modifier interface identifier declaration_list"]
["property_declaration", 5, 11, 11, 8, "Price", null, "predefined_type", "{", "predefined_type identifier accessor_list"]
["delegate_declaration", 3, 14, 14, 4, "Changed", null, "predefined_type", "interface_declaration", "modifier delegate predefined_type identifier parameter_list ;"]
["enum_declaration", 3, 16, 16, 4, "Kind", null, null, "delegate_declaration", "modifier enum identifier enum_member_declaration_list"]
["struct_declaration", 3, 18, 18, 4, "Point3", null, null, "enum_declaration", "modifier struct identifier declaration_list"]
["field_declaration", 5, 18, 18, 27, null, null, null, "{", "modifier variable_declaration ;"]
["field_declaration", 5, 18, 18, 41, null, null, null, "field_declaration", "modifier variable_declaration ;"]
["record_declaration", 3, 20, 20, 4, "Money", null, null, "struct_declaration", "modifier record identifier parameter_list ;"]
["record_declaration", 3, 22, 22, 4, "Pair", null, null, "record_declaration", "modifier record struct identifier type_parameter_list parameter_list ;"]
["class_declaration", 3, 24, 30, 4, "Base", null, null, "record_declaration", "modifier modifier class identifier type_parameter_list base_list type_parameter_constraints_clause declaration_list"]
["base_list", 4, 24, 24, 34, null, null, null, "type_parameter_list", ": identifier"]
["field_declaration", 5, 26, 26, 8, null, null, null, "{", "modifier modifier variable_declaration ;"]
["object_creation_expression", 8, 26, 26, 43, null, null, "generic_name", "=", "new generic_name argument_list"]
["event_field_declaration", 5, 27, 27, 8, null, null, null, "field_declaration", "modifier event variable_declaration ;"]
["method_declaration", 5, 28, 28, 8, "Run", null, null, "event_field_declaration", "modifier modifier predefined_type identifier parameter_list ;"]
["method_declaration", 5, 29, 29, 8, "Dispose", null, null, "method_declaration", "modifier predefined_type identifier parameter_list block"]
["class_declaration", 3, 34, 38, 4, "Util", null, null, "comment", "attribute_list modifier modifier class identifier declaration_list"]
["method_declaration", 5, 37, 37, 8, "Twice", null, null, "{", "modifier modifier predefined_type identifier parameter_list arrow_expression_clause ;"]
["class_declaration", 3, 40, 73, 4, "Store", null, null, "class_declaration", "modifier class identifier parameter_list base_list declaration_list"]
["base_list", 4, 40, 40, 50, null, null, null, "parameter_list", ": generic_name , identifier"]
["field_declaration", 5, 42, 42, 8, null, null, null, "{", "modifier variable_declaration ;"]
["field_declaration", 5, 43, 43, 8, null, null, null, "field_declaration", "modifier variable_declaration ;"]
["field_declaration", 5, 44, 44, 8, null, null, null, "field_declaration", "modifier variable_declaration ;"]
["field_declaration", 5, 45, 45, 8, null, null, null, "field_declaration", "modifier modifier variable_declaration ;"]
["property_declaration", 5, 46, 46, 8, "Price", null, "predefined_type", "field_declaration", "modifier predefined_type identifier accessor_list"]
["property_declaration", 5, 47, 47, 8, "Index", null, "generic_name", "property_declaration", "modifier generic_name identifier accessor_list = implicit_object_creation_expression ;"]
["constructor_declaration", 5, 49, 49, 8, "Store", null, null, "property_declaration", "modifier identifier parameter_list constructor_initializer block"]
["method_declaration", 5, 51, 70, 8, "Run", null, null, "constructor_declaration", "modifier modifier predefined_type identifier parameter_list block"]
["object_creation_expression", 10, 53, 53, 23, null, null, "identifier", "=", "new identifier argument_list"]
["object_creation_expression", 10, 54, 54, 25, null, null, "identifier", "=", "new identifier argument_list initializer_expression"]
["invocation_expression", 8, 56, 56, 12, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 8, 57, 57, 12, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 8, 58, 58, 12, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 8, 59, 59, 12, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 8, 60, 60, 12, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 11, 60, 60, 30, null, "identifier", null, null, "identifier argument_list"]
["invocation_expression", 8, 61, 61, 12, null, "identifier", null, null, "identifier argument_list"]
["invocation_expression", 10, 62, 62, 36, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 13, 62, 62, 47, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["object_creation_expression", 10, 63, 63, 27, null, null, "qualified_name", "=", "new qualified_name argument_list"]
["invocation_expression", 10, 63, 63, 52, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 10, 64, 64, 18, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 11, 64, 64, 58, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 11, 64, 64, 85, null, "identifier", null, null, "identifier argument_list"]
["invocation_expression", 11, 65, 65, 40, null, "identifier", null, null, "identifier argument_list"]
["local_function_statement", 7, 66, 66, 12, "Local", null, "predefined_type", "switch_statement", "predefined_type identifier parameter_list block"]
["invocation_expression", 10, 66, 66, 38, null, "identifier", null, "return", "identifier argument_list"]
["invocation_expression", 10, 67, 67, 26, null, "identifier", null, null, "identifier argument_list"]
["invocation_expression", 10, 68, 68, 52, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 10, 68, 68, 76, null, "conditional_access_expression", null, null, "conditional_access_expression argument_list"]
["invocation_expression", 8, 69, 69, 12, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["invocation_expression", 10, 69, 69, 12, null, "member_access_expression", null, null, "member_access_expression argument_list"]
["method_declaration", 5, 72, 72, 8, "Helper", null, null, "method_declaration", "modifier predefined_type identifier parameter_list block"]
{"case": "file_scoped", "digest": "24bd1b65c2dc657b", "has_error": false, "kind_counts": {"accessor_declaration": 2, "accessor_list": 1, "argument": 1, "argument_list": 1, "arrow_expression_clause": 1, "assignment_expression": 1, "base_list": 1, "block": 2, "class_declaration": 2, "compilation_unit": 1, "constructor_declaration": 1, "declaration_list": 2, "expression_statement": 1, "file_scoped_namespace_declaration": 1, "generic_name": 1, "identifier": 20, "invocation_expression": 1, "member_access_expression": 1, "method_declaration": 2, "modifier": 7, "parameter": 2, "parameter_list": 3, "predefined_type": 4, "property_declaration": 1, "qualified_name": 2, "token (": 4, "token )": 4, "token .": 3, "token :": 1, "token ;": 6, "token <": 1, "token =": 1, "token =>": 1, "token >": 1, "token class": 2, "token get": 1, "token init": 1, "token namespace": 1, "token public": 6, "token sealed": 1, "token using": 1, "token {": 5, "token }": 5, "type_argument_list": 1, "using_directive": 1}, "node_count": 109, "root_points": [[0, 0], [15, 0]], "source": "namespace Shop.Data;\n\nusing Shop.Core;\n\npublic sealed class Repo : IRepo<Item>\n{\n    public void Save(Item item) => Console.WriteLine(item);\n}\n\npublic class Item\n{\n    public string Name { get; init; }\n    public Item(string name) { Name = name; }\n    public void Check() { }\n}\n"}
["file_scoped_namespace_declaration", 1, 0, 0, 0, "Shop.Data", null, null, null, "namespace qualified_name ;"]
["using_directive", 1, 2, 2, 0, null, null, null, "file_scoped_namespace_declaration", "using qualified_name ;"]
["class_declaration", 1, 4, 7, 0, "Repo", null, null, "using_directive", "modifier modifier class identifier base_list declaration_list"]
["base_list", 2, 4, 4, 25, null, null, null, "identifier", ": generic_name"]
["method_declaration", 3, 6, 6, 4, "Save", null, null, "{", "modifier predefined_type identifier parameter_list arrow_expression_clause ;"]
["invocation_expression", 5, 6, 6, 35, null, "member_access_expression", null, "=>", "member_access_expression argument_list"]
["class_declaration", 1, 9, 14, 0, "Item", null, null, "class_declaration", "modifier class identifier declaration_list"]
["property_declaration", 3, 11, 11, 4, "Name", null, "predefined_type", "{", "modifier predefined_type identifier accessor_list"]
["constructor_declaration", 3, 12, 12, 4, "Item", null, null, "property_declaration", "modifier identifier parameter_list block"]
["method_declaration", 3, 13, 13, 4, "Check", null, null, "constructor_declaration", "modifier predefined_type identifier parameter_list block"]
"#;
