//! Probe tests of the facade `codewiki::deps::ts_java` (the Python package `tree_sitter_java`).
//! Each test is one probe recorded on the Python package `tree-sitter-java`, translated to the facade's API (with
//! the `ts` facade to parse); its expected value is the probe's output recorded on the real library
//! (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_java;
use serde_json::{json, Value};

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: &[&str] = &[
    "program",
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
    "annotation_type_declaration",
    "method_declaration",
    "constructor_declaration",
    "compact_constructor_declaration",
    "modifier",
    "modifiers",
    "identifier",
    "superclass",
    "super_interfaces",
    "type_list",
    "type_identifier",
    "generic_type",
    "field_declaration",
    "method_invocation",
    "object_creation_expression",
    "type_parameters",
    "type_parameter",
    "block",
    "constructor_body",
    "formal_parameters",
    "formal_parameter",
    "spread_parameter",
    "class_body",
    "variable_declarator",
    "local_variable_declaration",
    "ERROR",
    "no_such_kind",
];
const P1_FIELDS: &[&str] = &[
    "name",
    "body",
    "superclass",
    "interfaces",
    "type_parameters",
    "parameters",
    "type",
    "declarator",
    "object",
    "arguments",
    "no_such_field",
];

#[test]
fn p1_language() {
    let language = ts_java::language();
    let mut out = Out::default();
    // module_all, handle_type, handle_is_true and warnings are facts of the Python module (its
    // `__all__`, the PyCapsule handle, no warning): the facade is the one function `language()`.
    // They are printed as recorded; the rest is read from the facade's grammar.
    out.json(&json!({
        "module_all": ["HIGHLIGHTS_QUERY", "TAGS_QUERY", "language"],
        "handle_type": "PyCapsule",
        "handle_is_true": true,
        "warnings": [],
        "abi_version": language.abi_version(),
        "name": language.name(),
        "node_kind_count": language.node_kind_count(),
        "field_count": language.field_count(),
        "parse_state_count": language.parse_state_count(),
    }));
    for kind in P1_KINDS {
        let id = language.id_for_node_kind(kind, true);
        out.json(&json!({"kind": kind, "id": if id == 0 { Value::Null } else { json!(id) }}));
    }
    for field in P1_FIELDS {
        out.json(
            &json!({"field": field, "id": language.field_id_for_name(field).map(|f| f.get())}),
        );
    }
    let all_kinds: Vec<Value> = (0..language.node_kind_count() as u16)
        .map(|i| {
            json!([
                i,
                language.node_kind_for_id(i),
                language.node_kind_is_named(i),
                language.node_kind_is_visible(i)
            ])
        })
        .collect();
    out.json_unsorted(&json!({"all_kinds": all_kinds}));
    let all_fields: Vec<Value> = (1..=language.field_count() as u16)
        .map(|i| json!([i, language.field_name_for_id(i)]))
        .collect();
    out.json_unsorted(&json!({"all_fields": all_fields}));

    let (first, second) = (ts_java::language(), ts_java::language());
    let source = b"class A {\n  private int v;\n  A(int x) { v = parse(x); }\n  int parse(int x) { return x; }\n}\n";
    let trees: Vec<String> = [&first, &second]
        .iter()
        .map(|lang| {
            let tree = parse_with(lang, source);
            sexp(lang, tree.root_node())
        })
        .collect();
    out.json(&json!({"two_calls_equal": first == second, "same_tree": trees[0] == trees[1], "tree": trees[0]}));
    // `language()` takes no argument: in Rust a call with one does not compile (the facade's signature
    // is `fn language() -> Language`), Python's TypeError is printed as recorded.
    let _no_argument: fn() -> Language = ts_java::language;
    out.json_unsorted(&json!({"language_with_argument":
        "TypeError: tree_sitter_java._binding.language() takes no arguments (1 given)"}));
    assert_recorded("p1_language.py", &out, REC_P1_LANGUAGE);
}

// --- the shared harness of p2* and p3* (rows, fnv1a64, picked, case) ----------------------------

const DECLARATIONS: [&str; 8] = [
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
    "annotation_type_declaration",
    "method_declaration",
    "constructor_declaration",
    "compact_constructor_declaration",
];

/// One text line per node, in the order of a walk: depth, field or -, type, 1 if named else 0, start
/// byte, end byte, start row, start column, end row, end column, flags or -.
fn rows(language: &Language, root: Node<'_>) -> Vec<String> {
    visits(language, root)
        .into_iter()
        .map(|v| {
            let n = v.node;
            let f = flags(&n);
            format!(
                "{} {} {} {} {} {} {} {} {} {} {}",
                v.depth,
                v.field.unwrap_or("-"),
                n.kind(),
                v.named as u8,
                n.start_byte(),
                n.end_byte(),
                n.start_point().row,
                n.start_point().column,
                n.end_point().row,
                n.end_point().column,
                if f.is_empty() { "-".to_string() } else { f }
            )
        })
        .collect()
}

/// The same walk as java.py: every node, its children in order.
fn picked(
    node: Node<'_>,
    declarations: &mut Vec<Value>,
    calls: &mut Vec<Value>,
    superclasses: &mut Vec<Value>,
) {
    let children = node.children();
    let names: Vec<String> = children
        .iter()
        .filter(|c| c.kind() == "identifier")
        .map(text)
        .collect();
    if DECLARATIONS.contains(&node.kind()) {
        declarations.push(json!([
            node.kind(),
            names.first(),
            node.start_point().row,
            node.end_point().row
        ]));
    }
    if node.kind() == "method_invocation" {
        calls.push(json!([names, node.start_point().row]));
    }
    if node.kind() == "superclass" {
        let types: Vec<String> = children
            .iter()
            .filter(|c| c.kind() == "type_identifier")
            .map(text)
            .collect();
        superclasses.push(json!([types.first(), node.start_point().row]));
    }
    for child in children {
        picked(child, declarations, calls, superclasses);
    }
}

/// One case of the harness: parse with the probe's one parser, print the case's line.
fn case(out: &mut Out, name: &str, source: &str) {
    let language = ts_java::language();
    let tree = parse_with(&language, source.as_bytes());
    let root = tree.root_node();
    let lines = rows(&language, root);
    let (mut declarations, mut calls, mut superclasses) = (Vec::new(), Vec::new(), Vec::new());
    picked(root, &mut declarations, &mut calls, &mut superclasses);
    let joined: String = lines.iter().map(|l| format!("{l}\n")).collect();
    out.json_unsorted(&json!({
        "case": name, "source": source, "sexp": sexp(&language, root), "has_error": root.has_error(),
        "root": [root.start_byte(), root.end_byte(), point(root.start_point()), point(root.end_point())],
        "nodes": lines.len(), "rows_fnv1a64": fnv1a64(joined.as_bytes()),
        "declarations": declarations, "calls": calls, "superclasses": superclasses,
    }));
}

// --- p2a_types.py ---------------------------------------------------------------------------------

#[test]
fn p2a_types() {
    let mut out = Out::default();
    case(&mut out, "constructor_fixture", "class A {\n  private int v;\n  A(int x) { v = parse(x); }\n  int parse(int x) { return x; }\n}\n");
    case(&mut out, "type_kinds", "package com.example.shapes;\n\nimport java.util.List;\nimport java.util.function.*;\nimport static java.lang.Math.max;\n\npublic abstract class Shape<T extends Comparable<T>, U> extends Base<T> implements Drawable, Comparable<Shape<T, U>> {\n}\n\nabstract class Plain {}\n\nfinal class Leaf extends Plain {}\n\npublic interface Drawable extends Runnable, AutoCloseable {\n    void draw();\n    default int layer() { return 0; }\n    static Drawable none() { return null; }\n}\n\nenum Color implements Drawable {\n    RED, GREEN { @Override public void draw() {} }, BLUE(3);\n    private final int weight;\n    Color() { this(0); }\n    Color(int weight) { this.weight = weight; }\n    public void draw() {}\n    public void close() {}\n    public void run() {}\n}\n\nrecord Point(int x, int y) implements Comparable<Point> {\n    Point {\n        if (x < 0) throw new IllegalArgumentException(\"x\");\n    }\n    Point(int both) { this(both, both); }\n    public int compareTo(Point other) { return Integer.compare(x, other.x); }\n    static Point origin() { return new Point(0, 0); }\n}\n\n@interface Marker {\n    String value() default \"\";\n    int[] levels() default {1, 2};\n}\n\nsealed interface Expr permits Num, Add {}\nrecord Num(int n) implements Expr {}\nrecord Add(Expr l, Expr r) implements Expr {}\n");
    case(&mut out, "nested_types", "public class Outer {\n    private Inner inner = new Inner();\n    static class Nested {\n        class Deep {\n            void deepest() { Outer.this.touch(); }\n        }\n        interface Hook { void fire(); }\n        enum Mode { ON, OFF }\n        record Pair(String a, String b) {}\n    }\n    class Inner {\n        Inner() {}\n        void work() { touch(); }\n    }\n    void touch() {\n        class Local { void go() {} }\n        new Local().go();\n        Runnable r = new Runnable() {\n            @Override public void run() { touch(); }\n        };\n        Runnable l = () -> inner.work();\n        r.run();\n        l.run();\n    }\n}\n");
    assert_recorded("p2a_types.py", &out, REC_P2A_TYPES);
}

// --- p2b_fields.py --------------------------------------------------------------------------------

#[test]
fn p2b_fields() {
    let mut out = Out::default();
    case(&mut out, "fields_and_locals", "class Store {\n    private Repo repo;\n    private final List<Item> items = new ArrayList<>();\n    protected Map<String, List<Item>> index, backup;\n    static int count = 0, total;\n    Item[] array;\n    java.util.Date stamp;\n    Outer.Inner link;\n    @Deprecated volatile Repo old;\n    public static final String NAME = \"store\";\n\n    void fill(Repo given, List<Item> more, final Item... rest) {\n        Repo local = given;\n        List<Item> copy = new ArrayList<>(more);\n        var guessed = new Item();\n        int n = 1;\n        Item[] many = rest;\n        java.util.Date now = new java.util.Date();\n        final Repo fixed = repo;\n        {\n            Item inner = new Item();\n            inner.touch();\n        }\n        for (Item each : more) { each.touch(); }\n        for (int i = 0; i < n; i++) { many[i].touch(); }\n        try (Repo res = open()) { res.save(); } catch (IllegalStateException | RuntimeException e) { e.printStackTrace(); }\n        local.save(); copy.size(); guessed.touch(); fixed.save();\n    }\n    Repo open() { return repo; }\n}\n");
    case(&mut out, "modern_syntax", "@SuppressWarnings({\"unchecked\", \"rawtypes\"})\npublic final class Modern<T> {\n    static { setup(); }\n    { reset(); }\n\n    public <E extends Exception> Modern(Class<E> type) throws E {}\n\n    @SafeVarargs\n    public static <A, B> Map<A, B> pairs(Map.Entry<? extends A, ? super B>... entries) { return null; }\n\n    String describe(Object o) {\n        String text = \"\"\"\n            Hello,\n              \"World\"\n            \"\"\";\n        if (o instanceof Modern<?> m && m.ready()) { return text; }\n        return switch (o) {\n            case Integer i when i > 0 -> \"pos\" + i;\n            case String s -> { yield s.trim(); }\n            case null, default -> o == null ? \"null\" : String.valueOf((Object) o);\n        };\n    }\n    boolean ready() { outer: for (;;) { break outer; } return true; }\n    static void setup() {}\n    void reset() {}\n    native int raw();\n    abstract static class Part { abstract void go(); }\n}\n");
    assert_recorded("p2b_fields.py", &out, REC_P2B_FIELDS);
}

// --- p2c_calls.py ---------------------------------------------------------------------------------

#[test]
fn p2c_calls() {
    let mut out = Out::default();
    case(&mut out, "calls_and_new", "class Caller extends Base {\n    private Helper helper;\n    private static final Logger LOG = Logger.getLogger(\"x\");\n\n    Caller() { super(); init(); }\n    Caller(Helper h) { this(); this.helper = h; }\n\n    <R extends Number> R run(Helper other, R value) {\n        plain();\n        this.plain();\n        super.plain();\n        helper.assist();\n        other.assist(1, \"two\");\n        Helper.create();\n        LOG.info(\"msg\");\n        System.out.println(value);\n        this.helper.assist();\n        helper.chain().assist();\n        new Helper().assist();\n        \"text\".length();\n        ((Helper) other).assist();\n        other.<String>typed(\"s\");\n        Caller.super.plain();\n        java.util.Objects.requireNonNull(other);\n        Helper made = new Helper();\n        List<Helper> list = new ArrayList<Helper>();\n        Object qualified = new java.util.ArrayList<String>();\n        Object inner = other.new Part();\n        Object arr = new Helper[2];\n        Object anon = new Helper() { void assist() { plain(); } };\n        Function<Helper, Helper> ref = Helper::chain;\n        Supplier<Helper> ctor = Helper::new;\n        list.forEach(x -> x.assist());\n        list.stream().map(Helper::chain).forEach(this::accept);\n        return value;\n    }\n    void plain() {}\n    void accept(Helper h) { h.equals(this); h.toString(); hashCode(); }\n}\n");
    case(&mut out, "non_ascii", "/** Caf\u{e9} \u{2014} \u{65e5}\u{672c}\u{8a9e} javadoc */\nclass \u{c9}t\u{e9} {\n    String na\u{ef}ve = \"\u{fc}ber \\\"quoted\\\" // not a comment\"; // \u{2603} trailing\n    void \u{6e2c}\u{8a66}() { na\u{ef}ve.length(); } /* \u{1f600} */ void after() { \u{6e2c}\u{8a66}(); }\n}\n");
    assert_recorded("p2c_calls.py", &out, REC_P2C_CALLS);
}

// --- p2d_file_edges.py ----------------------------------------------------------------------------

#[test]
fn p2d_file_edges() {
    let mut out = Out::default();
    case(&mut out, "module_info", "module com.example.app {\n    requires java.base;\n    requires transitive java.sql;\n    exports com.example.app.api;\n    opens com.example.app.model to com.fasterxml.jackson.databind;\n    uses com.example.spi.Plugin;\n    provides com.example.spi.Plugin with com.example.app.DefaultPlugin;\n}\n");
    case(
        &mut out,
        "package_info",
        "/** Docs. */\n@NonNullApi\npackage com.example.app;\n\nimport org.example.NonNullApi;\n",
    );
    case(&mut out, "empty", "");
    case(
        &mut out,
        "blank_lines_then_code",
        "\n\n  \n\tclass Late {}\n",
    );
    case(&mut out, "comment_only", "// nothing here\n/* at all */\n");
    case(&mut out, "no_final_newline", "class Last { void end() {} }");
    case(&mut out, "byte_order_mark", "\u{feff}class Bom {}\n");
    case(
        &mut out,
        "carriage_returns",
        "class Cr {\r\n    void a() {}\r\n    void b() { a(); }\r\n}\r\n",
    );
    case(
        &mut out,
        "lone_carriage_return",
        "class Lone {\r    void a() {}\r    void b() { a(); }\r}\r",
    );
    case(
        &mut out,
        "tabs_and_form_feed",
        "class Tabs {\n\tvoid a() {}\n\u{c}\tvoid b() {\ta();\t}\n}\n",
    );
    assert_recorded("p2d_file_edges.py", &out, REC_P2D_FILE_EDGES);
}

// --- p3a_cut.py -----------------------------------------------------------------------------------

#[test]
fn p3a_cut() {
    let mut out = Out::default();
    // case('good', GOOD)
    case(&mut out, "good", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    // case('cut_in_method_body', GOOD[:GOOD.index('return item')])
    case(&mut out, "cut_in_method_body", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        ");
    // case('cut_in_parameters', GOOD[:GOOD.index('String id') + 6])
    case(&mut out, "cut_in_parameters", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String");
    case(
        &mut out,
        "cut_in_string",
        "class S {\n    String a = \"never closed;\n    void after() { a.length(); }\n}\n",
    );
    case(
        &mut out,
        "cut_in_comment",
        "class C {\n    void before() {}\n    /* never closed\n    void after() {}\n}\n",
    );
    case(
        &mut out,
        "cut_in_text_block",
        "class T {\n    String a = \"\"\"\n        open\n    void after() {}\n}\n",
    );
    case(&mut out, "merge_conflict", "class Merge {\n<<<<<<< HEAD\n    void ours() { left(); }\n=======\n    void theirs() { right(); }\n>>>>>>> branch\n    void both() { ours(); }\n}\n");
    case(
        &mut out,
        "not_java",
        "def main():\n    print('hello')\n\nif __name__ == '__main__':\n    main()\n",
    );
    case(&mut out, "only_garbage", "}}}} ))) ;;; @ # \\ `\n");
    case(
        &mut out,
        "nul_byte",
        "class N {\n    void a() {}\0\n    void b() { a(); }\n}\n",
    );
    // case('deep_blocks', 'class D { void f() ' + '{' * 200 + ' g(); ' + '}' * 200 + ' }\n')
    case(&mut out, "deep_blocks", "class D { void f() {{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{ g(); }}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}} }\n");
    // case('deep_unclosed_parens', 'class P { int f() { return ' + '(' * 60 + '1; } void g() { f(); } }\n')
    case(&mut out, "deep_unclosed_parens", "class P { int f() { return ((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1; } void g() { f(); } }\n");
    assert_recorded("p3a_cut.py", &out, REC_P3A_CUT);
}

// --- p3b_brackets.py ------------------------------------------------------------------------------

#[test]
fn p3b_brackets() {
    let mut out = Out::default();
    // case('missing_close_brace_of_method', GOOD.replace('return item.copy();\n    }', 'return item.copy();\n'))
    case(&mut out, "missing_close_brace_of_method", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    // case('missing_close_brace_of_class', GOOD.replace('repo.store(item); }\n}', 'repo.store(item); }\n'))
    case(&mut out, "missing_close_brace_of_class", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    // case('extra_close_brace', GOOD.replace('this.repo = repo; }', 'this.repo = repo; } }'))
    case(&mut out, "extra_close_brace", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; } }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    // case('missing_open_paren', GOOD.replace('repo.find(id)', 'repo.find id)'))
    case(&mut out, "missing_open_paren", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    // case('missing_semicolon', GOOD.replace('Item item = repo.find(id);', 'Item item = repo.find(id)'))
    case(&mut out, "missing_semicolon", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id)\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    assert_recorded("p3b_brackets.py", &out, REC_P3B_BRACKETS);
}

// --- p3c_library_release.py -----------------------------------------------------------------------

#[test]
fn p3c_library_release() {
    let mut out = Out::default();
    // case('stray_tokens', GOOD.replace('private Repo repo;', 'private Repo repo; @@ ### $$ ]'))
    case(&mut out, "stray_tokens", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo; @@ ### $$ ]\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    // case('stray_hash_in_header', GOOD.replace('implements Api', 'implem # ents Api'))
    case(&mut out, "stray_hash_in_header", "package demo;\n\npublic class Service extends Base implem # ents Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    // case('stray_tokens_no_semicolon', GOOD.replace('private Repo repo;', 'private Repo repo @@ ### $$ ]'))
    case(&mut out, "stray_tokens_no_semicolon", "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo @@ ### $$ ]\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n");
    case(
        &mut out,
        "not_java_stray_quote",
        "def main():\n    print('hello' ' )\n\nif __name__ == '__main__':\n    main()\n",
    );
    assert_recorded("p3c_library_release.py", &out, REC_P3C_LIBRARY_RELEASE);
}

// --- p3d_odd_code.py ------------------------------------------------------------------------------

#[test]
fn p3d_odd_code() {
    let mut out = Out::default();
    case(
        &mut out,
        "method_at_top_level",
        "void main() { helper(); }\n\nint helper() { return 1; }\n",
    );
    case(
        &mut out,
        "statements_at_top_level",
        "int x = 1;\nSystem.out.println(x);\nfoo.bar();\n",
    );
    case(
        &mut out,
        "field_at_top_level",
        "private Repo repo;\nclass After { void m() { repo.find(); } }\n",
    );
    case(
        &mut out,
        "string_template",
        "class St { String s(String n) { return STR.\"Hi \\{n.trim()}!\"; } }\n",
    );
    case(&mut out, "unnamed_pattern", "class Up { int f(Object o) { return switch (o) { case Box(var _) -> 1; default -> 0; }; } }\n");
    case(&mut out, "record_pattern", "class Rp { int f(Object o) { if (o instanceof Point(int x, int y)) { return use(x, y); } return 0; } }\n");
    case(
        &mut out,
        "contextual_keywords",
        "class Kw { int record = 1; int var = 2; int yield() { return sealed(permits); } }\n",
    );
    case(
        &mut out,
        "generic_call_without_receiver",
        "class G { void f() { <String>g(); List.<String>of(); } }\n",
    );
    case(
        &mut out,
        "class_without_name",
        "class { void orphan() { call(); } }\n",
    );
    case(
        &mut out,
        "class_without_body",
        "class NoBody\nclass Next { void ok() {} }\n",
    );
    case(
        &mut out,
        "method_without_body",
        "class Mb { void open( { } void fine() { open(); } }\n",
    );
    case(
        &mut out,
        "annotation_broken",
        "class An { @Override( void f() {} void g() { f(); } }\n",
    );
    case(
        &mut out,
        "unbalanced_generics",
        "class Ug { Map<String, List<Item> items; void f() { items.clear(); } }\n",
    );
    case(
        &mut out,
        "kotlin_like",
        "class K(val x: Int) { fun f(): Int = x }\n",
    );
    assert_recorded("p3d_odd_code.py", &out, REC_P3D_ODD_CODE);
}

// --- p4_depth.py --------------------------------------------------------------------------------

/// The sources of the shapes, for n.
fn p4_shape(shape: &str, n: usize) -> String {
    match shape {
        // String s = "a" + "a" + ... (n strings)
        "concat" => format!(
            "class C {{ String s = {}; }}\n",
            vec!["\"a\""; n].join(" + ")
        ),
        // b.x().x()... (n calls)
        "call_chain" => format!("class C {{ void f() {{ b{}; }} }}\n", ".x()".repeat(n)),
        // {{{ ... }}} (n blocks)
        "blocks" => format!(
            "class C {{ void f() {}{} }}\n",
            "{".repeat(n),
            "}".repeat(n)
        ),
        // ((( 1 ))) (n pairs)
        "parens" => format!(
            "class C {{ int v = {}1{}; }}\n",
            "(".repeat(n),
            ")".repeat(n)
        ),
        // if (a) {} else if (a) {} else ... (n ifs)
        "else_if" => format!(
            "class C {{ void f() {{ {}{{}} }} }}\n",
            "if (a) {} else ".repeat(n)
        ),
        // class C0 { class C1 { ... } } (n classes inside each other)
        "nested_classes" => {
            let open: String = (0..n).map(|i| format!("class C{i} {{ ")).collect();
            format!("{}{}\n", open, "}".repeat(n))
        }
        _ => unreachable!(),
    }
}

/// The number of nodes, the depth of the deepest node, and the kinds from the root to the first one.
fn deepest(root: Node<'_>) -> (usize, usize, Vec<&'static str>) {
    let mut count = 0;
    let mut best: Option<usize> = None;
    let mut best_path: Vec<&'static str> = Vec::new();
    let mut path: Vec<&'static str> = Vec::new();
    // (node, depth), pre-order
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        path.truncate(depth);
        path.push(node.kind());
        count += 1;
        if best.map_or(true, |b| depth > b) {
            best = Some(depth);
            best_path = path.clone();
        }
        for c in node.children().into_iter().rev() {
            stack.push((c, depth + 1));
        }
    }
    (count, best.unwrap_or(0), best_path)
}

fn folded(path: &[&str]) -> Vec<String> {
    let mut runs: Vec<(&str, usize)> = Vec::new();
    for kind in path {
        match runs.last_mut() {
            Some((k, n)) if k == kind => *n += 1,
            _ => runs.push((kind, 1)),
        }
    }
    let names: Vec<String> = runs
        .iter()
        .map(|(k, n)| {
            if *n == 1 {
                k.to_string()
            } else {
                format!("{k}*{n}")
            }
        })
        .collect();
    if names.len() <= 16 {
        names
    } else {
        let mut v = names[..8].to_vec();
        v.push("...".to_string());
        v.extend_from_slice(&names[names.len() - 3..]);
        v
    }
}

#[test]
fn p4_depth() {
    let language = ts_java::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for shape in [
        "concat",
        "call_chain",
        "blocks",
        "parens",
        "else_if",
        "nested_classes",
    ] {
        for n in [1, 2, 3, 10, 100, 500, 1000, 3000] {
            let tree = parser.parse(p4_shape(shape, n).as_bytes()).expect("parse");
            let root = tree.root_node();
            let (nodes, depth, path) = deepest(root);
            out.json_unsorted(
                &json!({"shape": shape, "n": n, "nodes": nodes, "depth": depth,
                                      "has_error": root.has_error(), "path": folded(&path)}),
            );
        }
    }
    assert_recorded("p4_depth.py", &out, REC_P4_DEPTH);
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
const REC_P1_LANGUAGE: &str = r#"{"abi_version": 14, "field_count": 40, "handle_is_true": true, "handle_type": "PyCapsule", "module_all": ["HIGHLIGHTS_QUERY", "TAGS_QUERY", "language"], "name": null, "node_kind_count": 321, "parse_state_count": 1385, "warnings": []}
{"id": 138, "kind": "program"}
{"id": 233, "kind": "class_declaration"}
{"id": 255, "kind": "interface_declaration"}
{"id": 229, "kind": "enum_declaration"}
{"id": 250, "kind": "record_declaration"}
{"id": 251, "kind": "annotation_type_declaration"}
{"id": 279, "kind": "method_declaration"}
{"id": 244, "kind": "constructor_declaration"}
{"id": 280, "kind": "compact_constructor_declaration"}
{"id": null, "kind": "modifier"}
{"id": 234, "kind": "modifiers"}
{"id": 1, "kind": "identifier"}
{"id": 238, "kind": "superclass"}
{"id": 239, "kind": "super_interfaces"}
{"id": 240, "kind": "type_list"}
{"id": 320, "kind": "type_identifier"}
{"id": 267, "kind": "generic_type"}
{"id": 249, "kind": "field_declaration"}
{"id": 167, "kind": "method_invocation"}
{"id": 162, "kind": "object_creation_expression"}
{"id": 235, "kind": "type_parameters"}
{"id": 236, "kind": "type_parameter"}
{"id": 186, "kind": "block"}
{"id": 246, "kind": "constructor_body"}
{"id": 273, "kind": "formal_parameters"}
{"id": 274, "kind": "formal_parameter"}
{"id": 276, "kind": "spread_parameter"}
{"id": 242, "kind": "class_body"}
{"id": 260, "kind": "variable_declarator"}
{"id": 278, "kind": "local_variable_declaration"}
{"id": 65535, "kind": "ERROR"}
{"id": null, "kind": "no_such_kind"}
{"field": "name", "id": 20}
{"field": "body", "id": 4}
{"field": "superclass", "id": 33}
{"field": "interfaces", "id": 14}
{"field": "type_parameters", "id": 38}
{"field": "parameters", "id": 25}
{"field": "type", "id": 36}
{"field": "declarator", "id": 8}
{"field": "object", "id": 21}
{"field": "arguments", "id": 2}
{"field": "no_such_field", "id": null}
{"all_kinds": [[0, "end", false, false], [1, "identifier", true, true], [2, "decimal_integer_literal", true, true], [3, "hex_integer_literal", true, true], [4, "octal_integer_literal", true, true], [5, "binary_integer_literal", true, true], [6, "decimal_floating_point_literal", true, true], [7, "hex_floating_point_literal", true, true], [8, "true", true, true], [9, "false", true, true], [10, "character_literal", true, true], [11, "\"", false, true], [12, "\"\"\"", false, true], [13, "string_fragment", true, true], [14, "_multiline_string_fragment_token1", false, false], [15, "_multiline_string_fragment_token2", false, false], [16, "\\{", false, true], [17, "}", false, true], [18, "_escape_sequence_token1", false, false], [19, "escape_sequence", true, true], [20, "null_literal", true, true], [21, "(", false, true], [22, ")", false, true], [23, "&", false, true], [24, "=", false, true], [25, "+=", false, true], [26, "-=", false, true], [27, "*=", false, true], [28, "/=", false, true], [29, "&=", false, true], [30, "|=", false, true], [31, "^=", false, true], [32, "%=", false, true], [33, "<<=", false, true], [34, ">>=", false, true], [35, ">>>=", false, true], [36, ">", false, true], [37, "<", false, true], [38, ">=", false, true], [39, "<=", false, true], [40, "==", false, true], [41, "!=", false, true], [42, "&&", false, true], [43, "||", false, true], [44, "+", false, true], [45, "-", false, true], [46, "*", false, true], [47, "/", false, true], [48, "|", false, true], [49, "^", false, true], [50, "%", false, true], [51, "<<", false, true], [52, ">>", false, true], [53, ">>>", false, true], [54, "instanceof", false, true], [55, "final", false, true], [56, "->", false, true], [57, ",", false, true], [58, "?", false, true], [59, ":", false, true], [60, "!", false, true], [61, "~", false, true], [62, "++", false, true], [63, "--", false, true], [64, "new", false, true], [65, "[", false, true], [66, "]", false, true], [67, ".", false, true], [68, "class", false, true], [69, "::", false, true], [70, "extends", false, true], [71, "switch", false, true], [72, "{", false, true], [73, "case", false, true], [74, "default", false, true], [75, "underscore_pattern", true, true], [76, "when", false, true], [77, ";", false, true], [78, "assert", false, true], [79, "do", false, true], [80, "while", false, true], [81, "break", false, true], [82, "continue", false, true], [83, "return", false, true], [84, "yield", false, true], [85, "synchronized", false, true], [86, "throw", false, true], [87, "try", false, true], [88, "catch", false, true], [89, "finally", false, true], [90, "if", false, true], [91, "else", false, true], [92, "for", false, true], [93, "@", false, true], [94, "open", false, true], [95, "module", false, true], [96, "requires", false, true], [97, "transitive", false, true], [98, "static", false, true], [99, "exports", false, true], [100, "to", false, true], [101, "opens", false, true], [102, "uses", false, true], [103, "provides", false, true], [104, "with", false, true], [105, "package", false, true], [106, "import", false, true], [107, "enum", false, true], [108, "public", false, true], [109, "protected", false, true], [110, "private", false, true], [111, "abstract", false, true], [112, "strictfp", false, true], [113, "native", false, true], [114, "transient", false, true], [115, "volatile", false, true], [116, "sealed", false, true], [117, "non-sealed", false, true], [118, "implements", false, true], [119, "permits", false, true], [120, "record", false, true], [121, "@interface", false, true], [122, "interface", false, true], [123, "byte", false, true], [124, "short", false, true], [125, "int", false, true], [126, "long", false, true], [127, "char", false, true], [128, "float", false, true], [129, "double", false, true], [130, "boolean_type", true, true], [131, "void_type", true, true], [132, "...", false, true], [133, "throws", false, true], [134, "this", true, true], [135, "super", true, true], [136, "line_comment", true, true], [137, "block_comment", true, true], [138, "program", true, true], [139, "_toplevel_statement", false, false], [140, "_literal", false, false], [141, "string_literal", true, true], [142, "_string_literal", false, false], [143, "_multiline_string_literal", false, false], [144, "multiline_string_fragment", true, true], [145, "string_interpolation", true, true], [146, "_escape_sequence", false, false], [147, "expression", false, false], [148, "cast_expression", true, true], [149, "assignment_expression", true, true], [150, "binary_expression", true, true], [151, "instanceof_expression", true, true], [152, "lambda_expression", true, true], [153, "inferred_parameters", true, true], [154, "ternary_expression", true, true], [155, "unary_expression", true, true], [156, "update_expression", true, true], [157, "primary_expression", false, false], [158, "array_creation_expression", true, true], [159, "dimensions_expr", true, true], [160, "parenthesized_expression", true, true], [161, "class_literal", true, true], [162, "object_creation_expression", true, true], [163, "_unqualified_object_creation_expression", false, false], [164, "field_access", true, true], [165, "template_expression", true, true], [166, "array_access", true, true], [167, "method_invocation", true, true], [168, "argument_list", true, true], [169, "method_reference", true, true], [170, "type_arguments", true, true], [171, "wildcard", true, true], [172, "_wildcard_bounds", false, false], [173, "dimensions", true, true], [174, "switch_expression", true, true], [175, "switch_block", true, true], [176, "switch_block_statement_group", true, true], [177, "switch_rule", true, true], [178, "switch_label", true, true], [179, "pattern", true, true], [180, "type_pattern", true, true], [181, "record_pattern", true, true], [182, "record_pattern_body", true, true], [183, "record_pattern_component", true, true], [184, "guard", true, true], [185, "statement", false, false], [186, "block", true, true], [187, "expression_statement", true, true], [188, "labeled_statement", true, true], [189, "assert_statement", true, true], [190, "do_statement", true, true], [191, "break_statement", true, true], [192, "continue_statement", true, true], [193, "return_statement", true, true], [194, "yield_statement", true, true], [195, "synchronized_statement", true, true], [196, "throw_statement", true, true], [197, "try_statement", true, true], [198, "catch_clause", true, true], [199, "catch_formal_parameter", true, true], [200, "catch_type", true, true], [201, "finally_clause", true, true], [202, "try_with_resources_statement", true, true], [203, "resource_specification", true, true], [204, "resource", true, true], [205, "if_statement", true, true], [206, "while_statement", true, true], [207, "for_statement", true, true], [208, "enhanced_for_statement", true, true], [209, "_annotation", false, false], [210, "marker_annotation", true, true], [211, "annotation", true, true], [212, "annotation_argument_list", true, true], [213, "element_value_pair", true, true], [214, "_element_value", false, false], [215, "element_value_array_initializer", true, true], [216, "declaration", false, false], [217, "module_declaration", true, true], [218, "module_body", true, true], [219, "module_directive", false, false], [220, "requires_module_directive", true, true], [221, "requires_modifier", true, true], [222, "exports_module_directive", true, true], [223, "opens_module_directive", true, true], [224, "uses_module_directive", true, true], [225, "provides_module_directive", true, true], [226, "package_declaration", true, true], [227, "import_declaration", true, true], [228, "asterisk", true, true], [229, "enum_declaration", true, true], [230, "enum_body", true, true], [231, "enum_body_declarations", true, true], [232, "enum_constant", true, true], [233, "class_declaration", true, true], [234, "modifiers", true, true], [235, "type_parameters", true, true], [236, "type_parameter", true, true], [237, "type_bound", true, true], [238, "superclass", true, true], [239, "super_interfaces", true, true], [240, "type_list", true, true], [241, "permits", true, true], [242, "class_body", true, true], [243, "static_initializer", true, true], [244, "constructor_declaration", true, true], [245, "_constructor_declarator", false, false], [246, "constructor_body", true, true], [247, "explicit_constructor_invocation", true, true], [248, "scoped_identifier", true, true], [249, "field_declaration", true, true], [250, "record_declaration", true, true], [251, "annotation_type_declaration", true, true], [252, "annotation_type_body", true, true], [253, "annotation_type_element_declaration", true, true], [254, "_default_value", false, false], [255, "interface_declaration", true, true], [256, "extends_interfaces", true, true], [257, "interface_body", true, true], [258, "constant_declaration", true, true], [259, "_variable_declarator_list", false, false], [260, "variable_declarator", true, true], [261, "_variable_declarator_id", false, false], [262, "array_initializer", true, true], [263, "_type", false, false], [264, "_unannotated_type", false, false], [265, "annotated_type", true, true], [266, "scoped_type_identifier", true, true], [267, "generic_type", true, true], [268, "array_type", true, true], [269, "integral_type", true, true], [270, "floating_point_type", true, true], [271, "_method_header", false, false], [272, "_method_declarator", false, false], [273, "formal_parameters", true, true], [274, "formal_parameter", true, true], [275, "receiver_parameter", true, true], [276, "spread_parameter", true, true], [277, "throws", true, true], [278, "local_variable_declaration", true, true], [279, "method_declaration", true, true], [280, "compact_constructor_declaration", true, true], [281, "_reserved_identifier", false, false], [282, "program_repeat1", false, false], [283, "_string_literal_repeat1", false, false], [284, "_multiline_string_literal_repeat1", false, false], [285, "cast_expression_repeat1", false, false], [286, "inferred_parameters_repeat1", false, false], [287, "array_creation_expression_repeat1", false, false], [288, "array_creation_expression_repeat2", false, false], [289, "argument_list_repeat1", false, false], [290, "type_arguments_repeat1", false, false], [291, "dimensions_repeat1", false, false], [292, "switch_block_repeat1", false, false], [293, "switch_block_repeat2", false, false], [294, "switch_block_statement_group_repeat1", false, false], [295, "switch_block_statement_group_repeat2", false, false], [296, "record_pattern_body_repeat1", false, false], [297, "try_statement_repeat1", false, false], [298, "catch_type_repeat1", false, false], [299, "resource_specification_repeat1", false, false], [300, "for_statement_repeat1", false, false], [301, "for_statement_repeat2", false, false], [302, "annotation_argument_list_repeat1", false, false], [303, "element_value_array_initializer_repeat1", false, false], [304, "module_body_repeat1", false, false], [305, "requires_module_directive_repeat1", false, false], [306, "exports_module_directive_repeat1", false, false], [307, "provides_module_directive_repeat1", false, false], [308, "enum_body_repeat1", false, false], [309, "enum_body_declarations_repeat1", false, false], [310, "modifiers_repeat1", false, false], [311, "type_parameters_repeat1", false, false], [312, "type_bound_repeat1", false, false], [313, "type_list_repeat1", false, false], [314, "annotation_type_body_repeat1", false, false], [315, "interface_body_repeat1", false, false], [316, "_variable_declarator_list_repeat1", false, false], [317, "array_initializer_repeat1", false, false], [318, "formal_parameters_repeat1", false, false], [319, "receiver_parameter_repeat1", false, false], [320, "type_identifier", true, true]]}
{"all_fields": [[1, "alternative"], [2, "arguments"], [3, "array"], [4, "body"], [5, "condition"], [6, "consequence"], [7, "constructor"], [8, "declarator"], [9, "dimensions"], [10, "element"], [11, "field"], [12, "index"], [13, "init"], [14, "interfaces"], [15, "key"], [16, "left"], [17, "modifiers"], [18, "module"], [19, "modules"], [20, "name"], [21, "object"], [22, "operand"], [23, "operator"], [24, "package"], [25, "parameters"], [26, "pattern"], [27, "permits"], [28, "provided"], [29, "provider"], [30, "resources"], [31, "right"], [32, "scope"], [33, "superclass"], [34, "template_argument"], [35, "template_processor"], [36, "type"], [37, "type_arguments"], [38, "type_parameters"], [39, "update"], [40, "value"]]}
{"same_tree": true, "tree": "(program (class_declaration name: (identifier) body: (class_body (field_declaration (modifiers) type: (integral_type) declarator: (variable_declarator name: (identifier))) (constructor_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (identifier) right: (method_invocation name: (identifier) arguments: (argument_list (identifier))))))) (method_declaration type: (integral_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier))) body: (block (return_statement (identifier)))))))", "two_calls_equal": true}
{"language_with_argument": "TypeError: tree_sitter_java._binding.language() takes no arguments (1 given)"}
"#;

/// The recorded stdout of `p2a_types.py` (the last 20000 characters at most).
const REC_P2A_TYPES: &str = r#"{"case": "constructor_fixture", "source": "class A {\n  private int v;\n  A(int x) { v = parse(x); }\n  int parse(int x) { return x; }\n}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (field_declaration (modifiers) type: (integral_type) declarator: (variable_declarator name: (identifier))) (constructor_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (identifier) right: (method_invocation name: (identifier) arguments: (argument_list (identifier))))))) (method_declaration type: (integral_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier))) body: (block (return_statement (identifier)))))))", "has_error": false, "root": [0, 91, [0, 0], [5, 0]], "nodes": 56, "rows_fnv1a64": "ac279117daa3648d", "declarations": [["class_declaration", "A", 0, 4], ["constructor_declaration", "A", 2, 2], ["method_declaration", "parse", 3, 3]], "calls": [[["parse"], 2]], "superclasses": []}
{"case": "type_kinds", "source": "package com.example.shapes;\n\nimport java.util.List;\nimport java.util.function.*;\nimport static java.lang.Math.max;\n\npublic abstract class Shape<T extends Comparable<T>, U> extends Base<T> implements Drawable, Comparable<Shape<T, U>> {\n}\n\nabstract class Plain {}\n\nfinal class Leaf extends Plain {}\n\npublic interface Drawable extends Runnable, AutoCloseable {\n    void draw();\n    default int layer() { return 0; }\n    static Drawable none() { return null; }\n}\n\nenum Color implements Drawable {\n    RED, GREEN { @Override public void draw() {} }, BLUE(3);\n    private final int weight;\n    Color() { this(0); }\n    Color(int weight) { this.weight = weight; }\n    public void draw() {}\n    public void close() {}\n    public void run() {}\n}\n\nrecord Point(int x, int y) implements Comparable<Point> {\n    Point {\n        if (x < 0) throw new IllegalArgumentException(\"x\");\n    }\n    Point(int both) { this(both, both); }\n    public int compareTo(Point other) { return Integer.compare(x, other.x); }\n    static Point origin() { return new Point(0, 0); }\n}\n\n@interface Marker {\n    String value() default \"\";\n    int[] levels() default {1, 2};\n}\n\nsealed interface Expr permits Num, Add {}\nrecord Num(int n) implements Expr {}\nrecord Add(Expr l, Expr r) implements Expr {}\n", "sexp": "(program (package_declaration (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier))) (import_declaration (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier))) (import_declaration (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) (asterisk)) (import_declaration (scoped_identifier scope: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) name: (identifier))) (class_declaration (modifiers) name: (identifier) type_parameters: (type_parameters (type_parameter (type_identifier) (type_bound (generic_type (type_identifier) (type_arguments (type_identifier))))) (type_parameter (type_identifier))) superclass: (superclass (generic_type (type_identifier) (type_arguments (type_identifier)))) interfaces: (super_interfaces (type_list (type_identifier) (generic_type (type_identifier) (type_arguments (generic_type (type_identifier) (type_arguments (type_identifier) (type_identifier))))))) body: (class_body)) (class_declaration (modifiers) name: (identifier) body: (class_body)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) body: (class_body)) (interface_declaration (modifiers) name: (identifier) (extends_interfaces (type_list (type_identifier) (type_identifier))) body: (interface_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters)) (method_declaration (modifiers) type: (integral_type) name: (identifier) parameters: (formal_parameters) body: (block (return_statement (decimal_integer_literal)))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters) body: (block (return_statement (null_literal)))))) (enum_declaration name: (identifier) interfaces: (super_interfaces (type_list (type_identifier))) body: (enum_body (enum_constant name: (identifier)) (enum_constant name: (identifier) body: (class_body (method_declaration (modifiers (marker_annotation name: (identifier))) type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)))) (enum_constant name: (identifier) arguments: (argument_list (decimal_integer_literal))) (enum_body_declarations (field_declaration (modifiers) type: (integral_type) declarator: (variable_declarator name: (identifier))) (constructor_declaration name: (identifier) parameters: (formal_parameters) body: (constructor_body (explicit_constructor_invocation constructor: (this) arguments: (argument_list (decimal_integer_literal))))) (constructor_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration (modifiers) type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration (modifiers) type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block))))) (record_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier)) (formal_parameter type: (integral_type) name: (identifier))) interfaces: (super_interfaces (type_list (generic_type (type_identifier) (type_arguments (type_identifier))))) body: (class_body (compact_constructor_declaration name: (identifier) body: (block (if_statement condition: (parenthesized_expression (binary_expression left: (identifier) right: (decimal_integer_literal))) consequence: (throw_statement (object_creation_expression type: (type_identifier) arguments: (argument_list (string_literal (string_fragment)))))))) (constructor_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier))) body: (constructor_body (explicit_constructor_invocation constructor: (this) arguments: (argument_list (identifier) (identifier))))) (method_declaration (modifiers) type: (integral_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier) (field_access object: (identifier) field: (identifier))))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters) body: (block (return_statement (object_creation_expression type: (type_identifier) arguments: (argument_list (decimal_integer_literal) (decimal_integer_literal)))))))) (annotation_type_declaration name: (identifier) body: (annotation_type_body (annotation_type_element_declaration type: (type_identifier) name: (identifier) value: (string_literal)) (annotation_type_element_declaration type: (array_type element: (integral_type) dimensions: (dimensions)) name: (identifier) value: (element_value_array_initializer (decimal_integer_literal) (decimal_integer_literal))))) (interface_declaration (modifiers) name: (identifier) permits: (permits (type_list (type_identifier) (type_identifier))) body: (interface_body)) (record_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (integral_type) name: (identifier))) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body)) (record_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier)) (formal_parameter type: (type_identifier) name: (identifier))) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body)))", "has_error": false, "root": [0, 1265, [0, 0], [46, 0]], "nodes": 503, "rows_fnv1a64": "b5bbffb17f1526ae", "declarations": [["class_declaration", "Shape", 6, 7], ["class_declaration", "Plain", 9, 9], ["class_declaration", "Leaf", 11, 11], ["interface_declaration", "Drawable", 13, 17], ["method_declaration", "draw", 14, 14], ["method_declaration", "layer", 15, 15], ["method_declaration", "none", 16, 16], ["enum_declaration", "Color", 19, 27], ["method_declaration", "draw", 20, 20], ["constructor_declaration", "Color", 22, 22], ["constructor_declaration", "Color", 23, 23], ["method_declaration", "draw", 24, 24], ["method_declaration", "close", 25, 25], ["method_declaration", "run", 26, 26], ["record_declaration", "Point", 29, 36], ["compact_constructor_declaration", "Point", 30, 32], ["constructor_declaration", "Point", 33, 33], ["method_declaration", "compareTo", 34, 34], ["method_declaration", "origin", 35, 35], ["annotation_type_declaration", "Marker", 38, 41], ["interface_declaration", "Expr", 43, 43], ["record_declaration", "Num", 44, 44], ["record_declaration", "Add", 45, 45]], "calls": [[["Integer", "compare"], 34]], "superclasses": [[null, 6], ["Plain", 11]]}
{"case": "nested_types", "source": "public class Outer {\n    private Inner inner = new Inner();\n    static class Nested {\n        class Deep {\n            void deepest() { Outer.this.touch(); }\n        }\n        interface Hook { void fire(); }\n        enum Mode { ON, OFF }\n        record Pair(String a, String b) {}\n    }\n    class Inner {\n        Inner() {}\n        void work() { touch(); }\n    }\n    void touch() {\n        class Local { void go() {} }\n        new Local().go();\n        Runnable r = new Runnable() {\n            @Override public void run() { touch(); }\n        };\n        Runnable l = () -> inner.work();\n        r.run();\n        l.run();\n    }\n}\n", "sexp": "(program (class_declaration (modifiers) name: (identifier) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (type_identifier) arguments: (argument_list)))) (class_declaration (modifiers) name: (identifier) body: (class_body (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (field_access object: (identifier) field: (this)) name: (identifier) arguments: (argument_list))))))) (interface_declaration name: (identifier) body: (interface_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters)))) (enum_declaration name: (identifier) body: (enum_body (enum_constant name: (identifier)) (enum_constant name: (identifier)))) (record_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier)) (formal_parameter type: (type_identifier) name: (identifier))) body: (class_body)))) (class_declaration name: (identifier) body: (class_body (constructor_declaration name: (identifier) parameters: (formal_parameters) body: (constructor_body)) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)))) (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list)) name: (identifier) arguments: (argument_list))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (type_identifier) arguments: (argument_list) (class_body (method_declaration (modifiers (marker_annotation name: (identifier))) type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (lambda_expression parameters: (formal_parameters) body: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))))))", "has_error": false, "root": [0, 630, [0, 0], [25, 0]], "nodes": 238, "rows_fnv1a64": "622a5f5335596981", "declarations": [["class_declaration", "Outer", 0, 24], ["class_declaration", "Nested", 2, 9], ["class_declaration", "Deep", 3, 5], ["method_declaration", "deepest", 4, 4], ["interface_declaration", "Hook", 6, 6], ["method_declaration", "fire", 6, 6], ["enum_declaration", "Mode", 7, 7], ["record_declaration", "Pair", 8, 8], ["class_declaration", "Inner", 10, 13], ["constructor_declaration", "Inner", 11, 11], ["method_declaration", "work", 12, 12], ["method_declaration", "touch", 14, 23], ["class_declaration", "Local", 15, 15], ["method_declaration", "go", 15, 15], ["method_declaration", "run", 18, 18]], "calls": [[["touch"], 4], [["touch"], 12], [["go"], 16], [["touch"], 18], [["inner", "work"], 20], [["r", "run"], 21], [["l", "run"], 22]], "superclasses": []}
"#;

/// The recorded stdout of `p2b_fields.py` (the last 20000 characters at most).
const REC_P2B_FIELDS: &str = r#"{"case": "fields_and_locals", "source": "class Store {\n    private Repo repo;\n    private final List<Item> items = new ArrayList<>();\n    protected Map<String, List<Item>> index, backup;\n    static int count = 0, total;\n    Item[] array;\n    java.util.Date stamp;\n    Outer.Inner link;\n    @Deprecated volatile Repo old;\n    public static final String NAME = \"store\";\n\n    void fill(Repo given, List<Item> more, final Item... rest) {\n        Repo local = given;\n        List<Item> copy = new ArrayList<>(more);\n        var guessed = new Item();\n        int n = 1;\n        Item[] many = rest;\n        java.util.Date now = new java.util.Date();\n        final Repo fixed = repo;\n        {\n            Item inner = new Item();\n            inner.touch();\n        }\n        for (Item each : more) { each.touch(); }\n        for (int i = 0; i < n; i++) { many[i].touch(); }\n        try (Repo res = open()) { res.save(); } catch (IllegalStateException | RuntimeException e) { e.printStackTrace(); }\n        local.save(); copy.size(); guessed.touch(); fixed.save();\n    }\n    Repo open() { return repo; }\n}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (field_declaration (modifiers) type: (generic_type (type_identifier) (type_arguments (type_identifier))) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (generic_type (type_identifier) (type_arguments)) arguments: (argument_list)))) (field_declaration (modifiers) type: (generic_type (type_identifier) (type_arguments (type_identifier) (generic_type (type_identifier) (type_arguments (type_identifier))))) declarator: (variable_declarator name: (identifier)) declarator: (variable_declarator name: (identifier))) (field_declaration (modifiers) type: (integral_type) declarator: (variable_declarator name: (identifier) value: (decimal_integer_literal)) declarator: (variable_declarator name: (identifier))) (field_declaration type: (array_type element: (type_identifier) dimensions: (dimensions)) declarator: (variable_declarator name: (identifier))) (field_declaration type: (scoped_type_identifier (scoped_type_identifier (type_identifier) (type_identifier)) (type_identifier)) declarator: (variable_declarator name: (identifier))) (field_declaration type: (scoped_type_identifier (type_identifier) (type_identifier)) declarator: (variable_declarator name: (identifier))) (field_declaration (modifiers (marker_annotation name: (identifier))) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (string_literal (string_fragment)))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier)) (formal_parameter type: (generic_type (type_identifier) (type_arguments (type_identifier))) name: (identifier)) (spread_parameter (modifiers) (type_identifier) (variable_declarator name: (identifier)))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (identifier))) (local_variable_declaration type: (generic_type (type_identifier) (type_arguments (type_identifier))) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (generic_type (type_identifier) (type_arguments)) arguments: (argument_list (identifier))))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (type_identifier) arguments: (argument_list)))) (local_variable_declaration type: (integral_type) declarator: (variable_declarator name: (identifier) value: (decimal_integer_literal))) (local_variable_declaration type: (array_type element: (type_identifier) dimensions: (dimensions)) declarator: (variable_declarator name: (identifier) value: (identifier))) (local_variable_declaration type: (scoped_type_identifier (scoped_type_identifier (type_identifier) (type_identifier)) (type_identifier)) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (scoped_type_identifier (scoped_type_identifier (type_identifier) (type_identifier)) (type_identifier)) arguments: (argument_list)))) (local_variable_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (identifier))) (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (type_identifier) arguments: (argument_list)))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list)))) (enhanced_for_statement type: (type_identifier) name: (identifier) value: (identifier) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (for_statement init: (local_variable_declaration type: (integral_type) declarator: (variable_declarator name: (identifier) value: (decimal_integer_literal))) condition: (binary_expression left: (identifier) right: (identifier)) update: (update_expression (identifier)) body: (block (expression_statement (method_invocation object: (array_access array: (identifier) index: (identifier)) name: (identifier) arguments: (argument_list))))) (try_with_resources_statement resources: (resource_specification (resource type: (type_identifier) name: (identifier) value: (method_invocation name: (identifier) arguments: (argument_list)))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list)))) (catch_clause (catch_formal_parameter (catch_type (type_identifier) (type_identifier)) name: (identifier)) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list)))))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (type_identifier) name: (identifier) parameters: (formal_parameters) body: (block (return_statement (identifier)))))))", "has_error": false, "root": [0, 1056, [0, 0], [30, 0]], "nodes": 424, "rows_fnv1a64": "042122da3803c405", "declarations": [["class_declaration", "Store", 0, 29], ["method_declaration", "fill", 11, 27], ["method_declaration", "open", 28, 28]], "calls": [[["inner", "touch"], 21], [["each", "touch"], 23], [["touch"], 24], [["open"], 25], [["res", "save"], 25], [["e", "printStackTrace"], 25], [["local", "save"], 26], [["copy", "size"], 26], [["guessed", "touch"], 26], [["fixed", "save"], 26]], "superclasses": []}
{"case": "modern_syntax", "source": "@SuppressWarnings({\"unchecked\", \"rawtypes\"})\npublic final class Modern<T> {\n    static { setup(); }\n    { reset(); }\n\n    public <E extends Exception> Modern(Class<E> type) throws E {}\n\n    @SafeVarargs\n    public static <A, B> Map<A, B> pairs(Map.Entry<? extends A, ? super B>... entries) { return null; }\n\n    String describe(Object o) {\n        String text = \"\"\"\n            Hello,\n              \"World\"\n            \"\"\";\n        if (o instanceof Modern<?> m && m.ready()) { return text; }\n        return switch (o) {\n            case Integer i when i > 0 -> \"pos\" + i;\n            case String s -> { yield s.trim(); }\n            case null, default -> o == null ? \"null\" : String.valueOf((Object) o);\n        };\n    }\n    boolean ready() { outer: for (;;) { break outer; } return true; }\n    static void setup() {}\n    void reset() {}\n    native int raw();\n    abstract static class Part { abstract void go(); }\n}\n", "sexp": "(program (class_declaration (modifiers (annotation name: (identifier) arguments: (annotation_argument_list (element_value_array_initializer (string_literal (string_fragment)) (string_literal (string_fragment)))))) name: (identifier) type_parameters: (type_parameters (type_parameter (type_identifier))) body: (class_body (static_initializer (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))) (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list)))) (constructor_declaration (modifiers) type_parameters: (type_parameters (type_parameter (type_identifier) (type_bound (type_identifier)))) name: (identifier) parameters: (formal_parameters (formal_parameter type: (generic_type (type_identifier) (type_arguments (type_identifier))) name: (identifier))) (throws (type_identifier)) body: (constructor_body)) (method_declaration (modifiers (marker_annotation name: (identifier))) type_parameters: (type_parameters (type_parameter (type_identifier)) (type_parameter (type_identifier))) type: (generic_type (type_identifier) (type_arguments (type_identifier) (type_identifier))) name: (identifier) parameters: (formal_parameters (spread_parameter (generic_type (scoped_type_identifier (type_identifier) (type_identifier)) (type_arguments (wildcard (type_identifier)) (wildcard (super) (type_identifier)))) (variable_declarator name: (identifier)))) body: (block (return_statement (null_literal)))) (method_declaration type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (string_literal (multiline_string_fragment) (multiline_string_fragment) (multiline_string_fragment)))) (if_statement condition: (parenthesized_expression (binary_expression left: (instanceof_expression left: (identifier) right: (generic_type (type_identifier) (type_arguments (wildcard))) name: (identifier)) right: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list)))) consequence: (block (return_statement (identifier)))) (return_statement (switch_expression condition: (parenthesized_expression (identifier)) body: (switch_block (switch_rule (switch_label (pattern (type_pattern (type_identifier) (identifier))) (guard (binary_expression left: (identifier) right: (decimal_integer_literal)))) (expression_statement (binary_expression left: (string_literal (string_fragment)) right: (identifier)))) (switch_rule (switch_label (pattern (type_pattern (type_identifier) (identifier)))) (block (yield_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (switch_rule (switch_label (null_literal) (identifier)) (expression_statement (ternary_expression condition: (binary_expression left: (identifier) right: (null_literal)) consequence: (string_literal (string_fragment)) alternative: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (cast_expression type: (type_identifier) value: (identifier)))))))))))) (method_declaration type: (boolean_type) name: (identifier) parameters: (formal_parameters) body: (block (labeled_statement (identifier) (for_statement body: (block (break_statement (identifier))))) (return_statement (true)))) (method_declaration (modifiers) type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration (modifiers) type: (integral_type) name: (identifier) parameters: (formal_parameters)) (class_declaration (modifiers) name: (identifier) body: (class_body (method_declaration (modifiers) type: (void_type) name: (identifier) parameters: (formal_parameters)))))))", "has_error": false, "root": [0, 917, [0, 0], [28, 0]], "nodes": 360, "rows_fnv1a64": "99d8e39806a51c62", "declarations": [["class_declaration", "Modern", 0, 27], ["constructor_declaration", "Modern", 5, 5], ["method_declaration", "pairs", 7, 8], ["method_declaration", "describe", 10, 21], ["method_declaration", "ready", 22, 22], ["method_declaration", "setup", 23, 23], ["method_declaration", "reset", 24, 24], ["method_declaration", "raw", 25, 25], ["class_declaration", "Part", 26, 26], ["method_declaration", "go", 26, 26]], "calls": [[["setup"], 2], [["reset"], 3], [["m", "ready"], 15], [["s", "trim"], 18], [["String", "valueOf"], 19]], "superclasses": []}
"#;

/// The recorded stdout of `p2c_calls.py` (the last 20000 characters at most).
const REC_P2C_CALLS: &str = r#"{"case": "calls_and_new", "source": "class Caller extends Base {\n    private Helper helper;\n    private static final Logger LOG = Logger.getLogger(\"x\");\n\n    Caller() { super(); init(); }\n    Caller(Helper h) { this(); this.helper = h; }\n\n    <R extends Number> R run(Helper other, R value) {\n        plain();\n        this.plain();\n        super.plain();\n        helper.assist();\n        other.assist(1, \"two\");\n        Helper.create();\n        LOG.info(\"msg\");\n        System.out.println(value);\n        this.helper.assist();\n        helper.chain().assist();\n        new Helper().assist();\n        \"text\".length();\n        ((Helper) other).assist();\n        other.<String>typed(\"s\");\n        Caller.super.plain();\n        java.util.Objects.requireNonNull(other);\n        Helper made = new Helper();\n        List<Helper> list = new ArrayList<Helper>();\n        Object qualified = new java.util.ArrayList<String>();\n        Object inner = other.new Part();\n        Object arr = new Helper[2];\n        Object anon = new Helper() { void assist() { plain(); } };\n        Function<Helper, Helper> ref = Helper::chain;\n        Supplier<Helper> ctor = Helper::new;\n        list.forEach(x -> x.assist());\n        list.stream().map(Helper::chain).forEach(this::accept);\n        return value;\n    }\n    void plain() {}\n    void accept(Helper h) { h.equals(this); h.toString(); hashCode(); }\n}\n", "sexp": "(program (class_declaration name: (identifier) superclass: (superclass (type_identifier)) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (string_literal (string_fragment)))))) (constructor_declaration name: (identifier) parameters: (formal_parameters) body: (constructor_body (explicit_constructor_invocation constructor: (super) arguments: (argument_list)) (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))) (constructor_declaration name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (explicit_constructor_invocation constructor: (this) arguments: (argument_list)) (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration type_parameters: (type_parameters (type_parameter (type_identifier) (type_bound (type_identifier)))) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier)) (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (this) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (super) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (decimal_integer_literal) (string_literal (string_fragment))))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (string_literal (string_fragment))))) (expression_statement (method_invocation object: (field_access object: (identifier) field: (identifier)) name: (identifier) arguments: (argument_list (identifier)))) (expression_statement (method_invocation object: (field_access object: (this) field: (identifier)) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list)) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list)) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (string_literal (string_fragment)) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (parenthesized_expression (cast_expression type: (type_identifier) value: (identifier))) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (identifier) type_arguments: (type_arguments (type_identifier)) name: (identifier) arguments: (argument_list (string_literal (string_fragment))))) (expression_statement (method_invocation object: (identifier) (super) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation object: (field_access object: (field_access object: (identifier) field: (identifier)) field: (identifier)) name: (identifier) arguments: (argument_list (identifier)))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (type_identifier) arguments: (argument_list)))) (local_variable_declaration type: (generic_type (type_identifier) (type_arguments (type_identifier))) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (generic_type (type_identifier) (type_arguments (type_identifier))) arguments: (argument_list)))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (generic_type (scoped_type_identifier (scoped_type_identifier (type_identifier) (type_identifier)) (type_identifier)) (type_arguments (type_identifier))) arguments: (argument_list)))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression (identifier) type: (type_identifier) arguments: (argument_list)))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (array_creation_expression type: (type_identifier) dimensions: (dimensions_expr (decimal_integer_literal))))) (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (object_creation_expression type: (type_identifier) arguments: (argument_list) (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))) (local_variable_declaration type: (generic_type (type_identifier) (type_arguments (type_identifier) (type_identifier))) declarator: (variable_declarator name: (identifier) value: (method_reference (identifier) (identifier)))) (local_variable_declaration type: (generic_type (type_identifier) (type_arguments (type_identifier))) declarator: (variable_declarator name: (identifier) value: (method_reference (identifier)))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (lambda_expression parameters: (identifier) body: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list)))))) (expression_statement (method_invocation object: (method_invocation object: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list)) name: (identifier) arguments: (argument_list (method_reference (identifier) (identifier)))) name: (identifier) arguments: (argument_list (method_reference (this) (identifier))))) (return_statement (identifier)))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (this)))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": false, "root": [0, 1346, [0, 0], [39, 0]], "nodes": 552, "rows_fnv1a64": "8aadd2736de0ef8d", "declarations": [["class_declaration", "Caller", 0, 38], ["constructor_declaration", "Caller", 4, 4], ["constructor_declaration", "Caller", 5, 5], ["method_declaration", "run", 7, 35], ["method_declaration", "assist", 29, 29], ["method_declaration", "plain", 36, 36], ["method_declaration", "accept", 37, 37]], "calls": [[["Logger", "getLogger"], 2], [["init"], 4], [["plain"], 8], [["plain"], 9], [["plain"], 10], [["helper", "assist"], 11], [["other", "assist"], 12], [["Helper", "create"], 13], [["LOG", "info"], 14], [["println"], 15], [["assist"], 16], [["assist"], 17], [["helper", "chain"], 17], [["assist"], 18], [["length"], 19], [["assist"], 20], [["other", "typed"], 21], [["Caller", "plain"], 22], [["requireNonNull"], 23], [["plain"], 29], [["list", "forEach"], 32], [["x", "assist"], 32], [["forEach"], 33], [["map"], 33], [["list", "stream"], 33], [["h", "equals"], 37], [["h", "toString"], 37], [["hashCode"], 37]], "superclasses": [["Base", 0]]}
{"case": "non_ascii", "source": "/** Caf\u00e9 \u2014 \u65e5\u672c\u8a9e javadoc */\nclass \u00c9t\u00e9 {\n    String na\u00efve = \"\u00fcber \\\"quoted\\\" // not a comment\"; // \u2603 trailing\n    void \u6e2c\u8a66() { na\u00efve.length(); } /* \ud83d\ude00 */ void after() { \u6e2c\u8a66(); }\n}\n", "sexp": "(program (block_comment) (class_declaration name: (identifier) body: (class_body (field_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (string_literal (string_fragment) (escape_sequence) (string_fragment) (escape_sequence) (string_fragment)))) (line_comment) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (block_comment) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": false, "root": [0, 201, [0, 0], [5, 0]], "nodes": 58, "rows_fnv1a64": "2f28eb68979694d1", "declarations": [["class_declaration", "\u00c9t\u00e9", 1, 4], ["method_declaration", "\u6e2c\u8a66", 3, 3], ["method_declaration", "after", 3, 3]], "calls": [[["na\u00efve", "length"], 3], [["\u6e2c\u8a66"], 3]], "superclasses": []}
"#;

/// The recorded stdout of `p2d_file_edges.py` (the last 20000 characters at most).
const REC_P2D_FILE_EDGES: &str = r#"{"case": "module_info", "source": "module com.example.app {\n    requires java.base;\n    requires transitive java.sql;\n    exports com.example.app.api;\n    opens com.example.app.model to com.fasterxml.jackson.databind;\n    uses com.example.spi.Plugin;\n    provides com.example.spi.Plugin with com.example.app.DefaultPlugin;\n}\n", "sexp": "(program (module_declaration name: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) body: (module_body (requires_module_directive module: (scoped_identifier scope: (identifier) name: (identifier))) (requires_module_directive modifiers: (requires_modifier) module: (scoped_identifier scope: (identifier) name: (identifier))) (exports_module_directive package: (scoped_identifier scope: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) name: (identifier))) (opens_module_directive package: (scoped_identifier scope: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) name: (identifier)) modules: (scoped_identifier scope: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) name: (identifier))) (uses_module_directive type: (scoped_identifier scope: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) name: (identifier))) (provides_module_directive provided: (scoped_identifier scope: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) name: (identifier)) (scoped_identifier scope: (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier)) name: (identifier))))))", "has_error": false, "root": [0, 290, [0, 0], [8, 0]], "nodes": 103, "rows_fnv1a64": "f3ea88e43261794a", "declarations": [], "calls": [], "superclasses": []}
{"case": "package_info", "source": "/** Docs. */\n@NonNullApi\npackage com.example.app;\n\nimport org.example.NonNullApi;\n", "sexp": "(program (block_comment) (package_declaration (marker_annotation name: (identifier)) (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier))) (import_declaration (scoped_identifier scope: (scoped_identifier scope: (identifier) name: (identifier)) name: (identifier))))", "has_error": false, "root": [0, 82, [0, 0], [5, 0]], "nodes": 25, "rows_fnv1a64": "b120618586161eeb", "declarations": [], "calls": [], "superclasses": []}
{"case": "empty", "source": "", "sexp": "(program)", "has_error": false, "root": [0, 0, [0, 0], [0, 0]], "nodes": 1, "rows_fnv1a64": "0ffa327429b3e2be", "declarations": [], "calls": [], "superclasses": []}
{"case": "blank_lines_then_code", "source": "\n\n  \n\tclass Late {}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body)))", "has_error": false, "root": [6, 20, [3, 1], [4, 0]], "nodes": 7, "rows_fnv1a64": "08985b1c1cb8a2f6", "declarations": [["class_declaration", "Late", 3, 3]], "calls": [], "superclasses": []}
{"case": "comment_only", "source": "// nothing here\n/* at all */\n", "sexp": "(program (line_comment) (block_comment))", "has_error": false, "root": [0, 29, [0, 0], [2, 0]], "nodes": 3, "rows_fnv1a64": "c56bf0bb83cb3576", "declarations": [], "calls": [], "superclasses": []}
{"case": "no_final_newline", "source": "class Last { void end() {} }", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)))))", "has_error": false, "root": [0, 28, [0, 0], [0, 28]], "nodes": 16, "rows_fnv1a64": "86f6416132a287f7", "declarations": [["class_declaration", "Last", 0, 0], ["method_declaration", "end", 0, 0]], "calls": [], "superclasses": []}
{"case": "byte_order_mark", "source": "\ufeffclass Bom {}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body)))", "has_error": false, "root": [3, 16, [0, 3], [1, 0]], "nodes": 7, "rows_fnv1a64": "ad812932ec884df4", "declarations": [["class_declaration", "Bom", 0, 0]], "calls": [], "superclasses": []}
{"case": "carriage_returns", "source": "class Cr {\r\n    void a() {}\r\n    void b() { a(); }\r\n}\r\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": false, "root": [0, 55, [0, 0], [4, 0]], "nodes": 32, "rows_fnv1a64": "703b76f0b31b2663", "declarations": [["class_declaration", "Cr", 0, 3], ["method_declaration", "a", 1, 1], ["method_declaration", "b", 2, 2]], "calls": [[["a"], 2]], "superclasses": []}
{"case": "lone_carriage_return", "source": "class Lone {\r    void a() {}\r    void b() { a(); }\r}\r", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": false, "root": [0, 53, [0, 0], [0, 53]], "nodes": 32, "rows_fnv1a64": "227b02501589b039", "declarations": [["class_declaration", "Lone", 0, 0], ["method_declaration", "a", 0, 0], ["method_declaration", "b", 0, 0]], "calls": [[["a"], 0]], "superclasses": []}
{"case": "tabs_and_form_feed", "source": "class Tabs {\n\tvoid a() {}\n\f\tvoid b() {\ta();\t}\n}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": false, "root": [0, 48, [0, 0], [4, 0]], "nodes": 32, "rows_fnv1a64": "275b62aa760de3fc", "declarations": [["class_declaration", "Tabs", 0, 3], ["method_declaration", "a", 1, 1], ["method_declaration", "b", 2, 2]], "calls": [[["a"], 2]], "superclasses": []}
"#;

/// The recorded stdout of `p3a_cut.py` (the last 20000 characters at most).
const REC_P3A_CUT: &str = r#"{"case": "good", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))))", "has_error": false, "root": [0, 359, [0, 0], [16, 0]], "nodes": 140, "rows_fnv1a64": "22f352f581df3043", "declarations": [["class_declaration", "Service", 2, 13], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
{"case": "cut_in_method_body", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        ", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (MISSING \"}\"))) (MISSING \"}\"))))", "has_error": true, "root": [0, 220, [0, 0], [9, 8]], "nodes": 77, "rows_fnv1a64": "cd1ca282baa9dbb4", "declarations": [["class_declaration", "Service", 2, 8], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 8]], "calls": [[["repo", "find"], 8]], "superclasses": [["Base", 2]]}
{"case": "cut_in_parameters", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String", "sexp": "(program (package_declaration (identifier)) (ERROR (modifiers) (identifier) (superclass (type_identifier)) (super_interfaces (type_list (type_identifier))) (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (modifiers) (type_identifier) (identifier) (identifier)))", "has_error": true, "root": [0, 170, [0, 0], [7, 27]], "nodes": 53, "rows_fnv1a64": "7a07e8faec294795", "declarations": [["constructor_declaration", "Service", 5, 5]], "calls": [], "superclasses": [["Base", 2]]}
{"case": "cut_in_string", "source": "class S {\n    String a = \"never closed;\n    void after() { a.length(); }\n}\n", "sexp": "(program (ERROR (identifier) (type_identifier) name: (identifier) (string_fragment)))", "has_error": true, "root": [0, 75, [0, 0], [4, 0]], "nodes": 10, "rows_fnv1a64": "14a44761dd71603d", "declarations": [], "calls": [], "superclasses": []}
{"case": "cut_in_comment", "source": "class C {\n    void before() {}\n    /* never closed\n    void after() {}\n}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (ERROR) (field_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier)) (MISSING \";\")) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)))))", "has_error": true, "root": [0, 73, [0, 0], [5, 0]], "nodes": 33, "rows_fnv1a64": "435643384d9dd939", "declarations": [["class_declaration", "C", 0, 4], ["method_declaration", "before", 1, 1], ["method_declaration", "after", 3, 3]], "calls": [], "superclasses": []}
{"case": "cut_in_text_block", "source": "class T {\n    String a = \"\"\"\n        open\n    void after() {}\n}\n", "sexp": "(program (ERROR (identifier) (type_identifier) name: (identifier) (multiline_string_fragment)))", "has_error": true, "root": [0, 64, [0, 0], [5, 0]], "nodes": 10, "rows_fnv1a64": "20721b9bf0128278", "declarations": [], "calls": [], "superclasses": []}
{"case": "merge_conflict", "source": "class Merge {\n<<<<<<< HEAD\n    void ours() { left(); }\n=======\n    void theirs() { right(); }\n>>>>>>> branch\n    void both() { ours(); }\n}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (ERROR) (method_declaration type_parameters: (type_parameters (type_parameter (type_identifier)) (MISSING \">\")) type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))) (ERROR) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))) (ERROR) (method_declaration type: (type_identifier) (ERROR (identifier)) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": true, "root": [0, 139, [0, 0], [8, 0]], "nodes": 75, "rows_fnv1a64": "489361537e4d90e1", "declarations": [["class_declaration", "Merge", 0, 7], ["method_declaration", "ours", 1, 2], ["method_declaration", "theirs", 4, 4], ["method_declaration", "both", 5, 6]], "calls": [[["left"], 2], [["right"], 4], [["ours"], 6]], "superclasses": []}
{"case": "not_java", "source": "def main():\n    print('hello')\n\nif __name__ == '__main__':\n    main()\n", "sexp": "(program (method_declaration type: (type_identifier) (ERROR name: (identifier) parameters: (formal_parameters) name: (identifier) parameters: (formal_parameters (ERROR (character_literal))) (identifier) (identifier) (character_literal)) name: (identifier) parameters: (formal_parameters) (MISSING \";\")))", "has_error": true, "root": [0, 70, [0, 0], [5, 0]], "nodes": 25, "rows_fnv1a64": "60adf98cc5667dd9", "declarations": [["method_declaration", "main", 0, 4]], "calls": [], "superclasses": []}
{"case": "only_garbage", "source": "}}}} ))) ;;; @ # \\ `\n", "sexp": "(program (ERROR) (ERROR (UNEXPECTED '#')))", "has_error": true, "root": [0, 21, [0, 0], [1, 0]], "nodes": 15, "rows_fnv1a64": "b7abdcd93537996f", "declarations": [], "calls": [], "superclasses": []}
{"case": "nul_byte", "source": "class N {\n    void a() {}\u0000\n    void b() { a(); }\n}\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)) (ERROR (UNEXPECTED '\\0')) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": true, "root": [0, 51, [0, 0], [4, 0]], "nodes": 34, "rows_fnv1a64": "eb7140913e4a6763", "declarations": [["class_declaration", "N", 0, 3], ["method_declaration", "a", 1, 1], ["method_declaration", "b", 2, 2]], "calls": [[["a"], 2]], "superclasses": []}
{"case": "deep_blocks", "source": "class D { void f() {{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{ g(); }}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}} }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list)))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))", "has_error": false, "root": [0, 428, [0, 0], [1, 0]], "nodes": 620, "rows_fnv1a64": "695972d1c3997744", "declarations": [["class_declaration", "D", 0, 0], ["method_declaration", "f", 0, 0]], "calls": [[["g"], 0]], "superclasses": []}
{"case": "deep_unclosed_parens", "source": "class P { int f() { return ((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1; } void g() { f(); } }\n", "sexp": "(ERROR (identifier) type: (integral_type) name: (identifier) parameters: (formal_parameters) (ERROR (decimal_integer_literal) (formal_parameter type: (void_type) name: (identifier)) (formal_parameters)) (method_invocation name: (identifier) arguments: (argument_list)))", "has_error": true, "root": [0, 112, [0, 0], [1, 0]], "nodes": 91, "rows_fnv1a64": "b55af5216f08dfda", "declarations": [], "calls": [[["f"], 0]], "superclasses": []}
"#;

/// The recorded stdout of `p3b_brackets.py` (the last 20000 characters at most).
const REC_P3B_BRACKETS: &str = r#"{"case": "missing_close_brace_of_method", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (local_variable_declaration type: (void_type) declarator: (variable_declarator name: (identifier)) (MISSING \";\")) (ERROR (formal_parameters (formal_parameter type: (type_identifier) name: (identifier)))) (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))) (MISSING \"}\"))))", "has_error": true, "root": [0, 354, [0, 0], [16, 0]], "nodes": 143, "rows_fnv1a64": "a1adbceb8b314c0b", "declarations": [["class_declaration", "Service", 2, 15], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 13], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
{"case": "missing_close_brace_of_class", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))) (MISSING \"}\"))))", "has_error": true, "root": [0, 358, [0, 0], [16, 0]], "nodes": 140, "rows_fnv1a64": "4d0ad48687e98992", "declarations": [["class_declaration", "Service", 2, 15], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
{"case": "extra_close_brace", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; } }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))) (ERROR) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))))", "has_error": true, "root": [0, 361, [0, 0], [16, 0]], "nodes": 142, "rows_fnv1a64": "559b65d94c9320b3", "declarations": [["class_declaration", "Service", 2, 5], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
{"case": "missing_open_paren", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier)) (ERROR (scoped_type_identifier (type_identifier) (type_identifier)) (identifier))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))))", "has_error": true, "root": [0, 359, [0, 0], [16, 0]], "nodes": 139, "rows_fnv1a64": "6f49fcd3eb3b2267", "declarations": [["class_declaration", "Service", 2, 13], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
{"case": "missing_semicolon", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id)\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))) (MISSING \";\")) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))))", "has_error": true, "root": [0, 358, [0, 0], [16, 0]], "nodes": 140, "rows_fnv1a64": "677f1cbb438910c4", "declarations": [["class_declaration", "Service", 2, 13], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
"#;

/// The recorded stdout of `p3c_library_release.py` (the last 20000 characters at most).
const REC_P3C_LIBRARY_RELEASE: &str = r#"{"case": "stray_tokens", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo; @@ ### $$ ]\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (ERROR) (constructor_declaration (modifiers (marker_annotation (ERROR (UNEXPECTED '#')) name: (identifier)) (ERROR)) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))))", "has_error": true, "root": [0, 371, [0, 0], [16, 0]], "nodes": 149, "rows_fnv1a64": "156ab15b1d6bc096", "declarations": [["class_declaration", "Service", 2, 13], ["constructor_declaration", "Service", 3, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
{"case": "stray_hash_in_header", "source": "package demo;\n\npublic class Service extends Base implem # ents Api {\n    private Repo repo;\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (ERROR (type_identifier)) (type_identifier)) (ERROR (UNEXPECTED '#') (identifier) (identifier)) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (constructor_declaration (modifiers) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (constructor_body (expression_statement (assignment_expression left: (field_access object: (this) field: (identifier)) right: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))))", "has_error": true, "root": [0, 362, [0, 0], [16, 0]], "nodes": 142, "rows_fnv1a64": "8ae3a73a311f5d8b", "declarations": [["class_declaration", "Service", 2, 13], ["constructor_declaration", "Service", 5, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["implem", 2]]}
{"case": "stray_tokens_no_semicolon", "source": "package demo;\n\npublic class Service extends Base implements Api {\n    private Repo repo @@ ### $$ ]\n\n    public Service(Repo repo) { this.repo = repo; }\n\n    public Item load(String id) {\n        Item item = repo.find(id);\n        return item.copy();\n    }\n\n    void save(Item item) { repo.store(item); }\n}\n\nclass Other { void ping() { new Service(null).save(null); } }\n", "sexp": "(program (package_declaration (identifier)) (class_declaration (modifiers) name: (identifier) superclass: (superclass (type_identifier)) interfaces: (super_interfaces (type_list (type_identifier))) body: (class_body (field_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier) (ERROR (annotation (ERROR (UNEXPECTED '#')) name: (identifier) (ERROR (identifier)) arguments: (annotation_argument_list (identifier) (ERROR (identifier)))) (this) (identifier)) value: (identifier))))) (method_declaration (modifiers) type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (local_variable_declaration type: (type_identifier) declarator: (variable_declarator name: (identifier) value: (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier))))) (return_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list (identifier)))))) (ERROR) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (object_creation_expression type: (type_identifier) arguments: (argument_list (null_literal))) name: (identifier) arguments: (argument_list (null_literal)))))))))", "has_error": true, "root": [0, 370, [0, 0], [16, 0]], "nodes": 143, "rows_fnv1a64": "d52657b2af814660", "declarations": [["class_declaration", "Service", 2, 5], ["method_declaration", "load", 7, 10], ["method_declaration", "save", 12, 12], ["class_declaration", "Other", 15, 15], ["method_declaration", "ping", 15, 15]], "calls": [[["repo", "find"], 8], [["item", "copy"], 9], [["repo", "store"], 12], [["save"], 15]], "superclasses": [["Base", 2]]}
{"case": "not_java_stray_quote", "source": "def main():\n    print('hello' ' )\n\nif __name__ == '__main__':\n    main()\n", "sexp": "(program (ERROR (type_identifier) (ERROR name: (identifier) parameters: (formal_parameters)) (identifier) (character_literal) (UNEXPECTED '\\n') (binary_expression left: (identifier) right: (character_literal)) (method_invocation name: (identifier) arguments: (argument_list))))", "has_error": true, "root": [0, 73, [0, 0], [5, 0]], "nodes": 24, "rows_fnv1a64": "d2f00b0a4f78c019", "declarations": [], "calls": [[["main"], 4]], "superclasses": []}
"#;

/// The recorded stdout of `p3d_odd_code.py` (the last 20000 characters at most).
const REC_P3D_ODD_CODE: &str = r#"{"case": "method_at_top_level", "source": "void main() { helper(); }\n\nint helper() { return 1; }\n", "sexp": "(program (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))) (method_declaration type: (integral_type) name: (identifier) parameters: (formal_parameters) body: (block (return_statement (decimal_integer_literal)))))", "has_error": false, "root": [0, 54, [0, 0], [3, 0]], "nodes": 31, "rows_fnv1a64": "2a03e04cad8fb1c9", "declarations": [["method_declaration", "main", 0, 0], ["method_declaration", "helper", 2, 2]], "calls": [[["helper"], 0]], "superclasses": []}
{"case": "statements_at_top_level", "source": "int x = 1;\nSystem.out.println(x);\nfoo.bar();\n", "sexp": "(program (local_variable_declaration type: (integral_type) declarator: (variable_declarator name: (identifier) value: (decimal_integer_literal))) (expression_statement (method_invocation object: (field_access object: (identifier) field: (identifier)) name: (identifier) arguments: (argument_list (identifier)))) (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))", "has_error": false, "root": [0, 45, [0, 0], [3, 0]], "nodes": 31, "rows_fnv1a64": "c8113c66c9ed3913", "declarations": [], "calls": [[["println"], 1], [["foo", "bar"], 2]], "superclasses": []}
{"case": "field_at_top_level", "source": "private Repo repo;\nclass After { void m() { repo.find(); } }\n", "sexp": "(program (local_variable_declaration (modifiers) type: (type_identifier) declarator: (variable_declarator name: (identifier))) (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))))))", "has_error": false, "root": [0, 61, [0, 0], [2, 0]], "nodes": 32, "rows_fnv1a64": "798e2cfe03a60d3a", "declarations": [["class_declaration", "After", 1, 1], ["method_declaration", "m", 1, 1]], "calls": [[["repo", "find"], 1]], "superclasses": []}
{"case": "string_template", "source": "class St { String s(String n) { return STR.\"Hi \\{n.trim()}!\"; } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (type_identifier) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (return_statement (template_expression template_processor: (identifier) template_argument: (string_literal (string_fragment) (string_interpolation (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))) (string_fragment)))))))))", "has_error": false, "root": [0, 66, [0, 0], [1, 0]], "nodes": 40, "rows_fnv1a64": "e9330687d6894555", "declarations": [["class_declaration", "St", 0, 0], ["method_declaration", "s", 0, 0]], "calls": [[["n", "trim"], 0]], "superclasses": []}
{"case": "unnamed_pattern", "source": "class Up { int f(Object o) { return switch (o) { case Box(var _) -> 1; default -> 0; }; } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (integral_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (return_statement (switch_expression condition: (parenthesized_expression (identifier)) body: (switch_block (switch_rule (switch_label (pattern (record_pattern (identifier) (record_pattern_body (record_pattern_component (type_identifier) (identifier)))))) (expression_statement (decimal_integer_literal))) (switch_rule (switch_label) (expression_statement (decimal_integer_literal)))))))))))", "has_error": false, "root": [0, 92, [0, 0], [1, 0]], "nodes": 55, "rows_fnv1a64": "fc9df3348eb2c07a", "declarations": [["class_declaration", "Up", 0, 0], ["method_declaration", "f", 0, 0]], "calls": [], "superclasses": []}
{"case": "record_pattern", "source": "class Rp { int f(Object o) { if (o instanceof Point(int x, int y)) { return use(x, y); } return 0; } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (integral_type) name: (identifier) parameters: (formal_parameters (formal_parameter type: (type_identifier) name: (identifier))) body: (block (if_statement condition: (parenthesized_expression (instanceof_expression left: (identifier) pattern: (record_pattern (identifier) (record_pattern_body (record_pattern_component (integral_type) (identifier)) (record_pattern_component (integral_type) (identifier)))))) consequence: (block (return_statement (method_invocation name: (identifier) arguments: (argument_list (identifier) (identifier)))))) (return_statement (decimal_integer_literal)))))))", "has_error": false, "root": [0, 103, [0, 0], [1, 0]], "nodes": 60, "rows_fnv1a64": "0ee25e688da3252b", "declarations": [["class_declaration", "Rp", 0, 0], ["method_declaration", "f", 0, 0]], "calls": [[["use"], 0]], "superclasses": []}
{"case": "contextual_keywords", "source": "class Kw { int record = 1; int var = 2; int yield() { return sealed(permits); } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (field_declaration type: (integral_type) declarator: (variable_declarator name: (identifier) value: (decimal_integer_literal))) (field_declaration type: (integral_type) declarator: (variable_declarator name: (identifier) value: (decimal_integer_literal))) (method_declaration type: (integral_type) name: (identifier) parameters: (formal_parameters) body: (block (return_statement (method_invocation name: (identifier) arguments: (argument_list (identifier)))))))))", "has_error": false, "root": [0, 82, [0, 0], [1, 0]], "nodes": 42, "rows_fnv1a64": "5796ea045654ef1d", "declarations": [["class_declaration", "Kw", 0, 0], ["method_declaration", "yield", 0, 0]], "calls": [[["sealed"], 0]], "superclasses": []}
{"case": "generic_call_without_receiver", "source": "class G { void f() { <String>g(); List.<String>of(); } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (ERROR) (expression_statement (binary_expression left: (identifier) right: (method_invocation name: (identifier) arguments: (argument_list)))) (expression_statement (method_invocation object: (identifier) type_arguments: (type_arguments (type_identifier)) name: (identifier) arguments: (argument_list))))))))", "has_error": true, "root": [0, 57, [0, 0], [1, 0]], "nodes": 41, "rows_fnv1a64": "030b55d0755ba269", "declarations": [["class_declaration", "G", 0, 0], ["method_declaration", "f", 0, 0]], "calls": [[["g"], 0], [["List", "of"], 0]], "superclasses": []}
{"case": "class_without_name", "source": "class { void orphan() { call(); } }\n", "sexp": "(program (ERROR) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))) (ERROR))", "has_error": true, "root": [0, 36, [0, 0], [1, 0]], "nodes": 22, "rows_fnv1a64": "f1bf340e5326679b", "declarations": [["method_declaration", "orphan", 0, 0]], "calls": [[["call"], 0]], "superclasses": []}
{"case": "class_without_body", "source": "class NoBody\nclass Next { void ok() {} }\n", "sexp": "(program (class_declaration name: (identifier) (ERROR (identifier) (identifier)) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block)))))", "has_error": true, "root": [0, 41, [0, 0], [2, 0]], "nodes": 19, "rows_fnv1a64": "1b4aea1930b20a81", "declarations": [["class_declaration", "NoBody", 0, 1], ["method_declaration", "ok", 1, 1]], "calls": [], "superclasses": []}
{"case": "method_without_body", "source": "class Mb { void open( { } void fine() { open(); } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters (MISSING \")\")) body: (block)) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation name: (identifier) arguments: (argument_list))))))))", "has_error": true, "root": [0, 52, [0, 0], [1, 0]], "nodes": 32, "rows_fnv1a64": "d67c70f9dc9f0100", "declarations": [["class_declaration", "Mb", 0, 0], ["method_declaration", "open", 0, 0], ["method_declaration", "fine", 0, 0]], "calls": [[["open"], 0]], "superclasses": []}
{"case": "annotation_broken", "source": "class An { @Override( void f() {} void g() { f(); } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (ERROR (identifier) (ERROR (void_type) (method_invocation name: (identifier) arguments: (argument_list)) (element_value_array_initializer) (identifier) (method_invocation name: (identifier) arguments: (argument_list))) (element_value_array_initializer (method_invocation name: (identifier) arguments: (argument_list)) (ERROR))))))", "has_error": true, "root": [0, 54, [0, 0], [1, 0]], "nodes": 37, "rows_fnv1a64": "48f644562994f068", "declarations": [["class_declaration", "An", 0, 0]], "calls": [[["f"], 0], [["g"], 0], [["f"], 0]], "superclasses": []}
{"case": "unbalanced_generics", "source": "class Ug { Map<String, List<Item> items; void f() { items.clear(); } }\n", "sexp": "(program (class_declaration name: (identifier) body: (class_body (field_declaration type: (generic_type (type_identifier) (type_arguments (type_identifier) (generic_type (type_identifier) (type_arguments (type_identifier))) (MISSING \">\"))) declarator: (variable_declarator name: (identifier))) (method_declaration type: (void_type) name: (identifier) parameters: (formal_parameters) body: (block (expression_statement (method_invocation object: (identifier) name: (identifier) arguments: (argument_list))))))))", "has_error": true, "root": [0, 71, [0, 0], [1, 0]], "nodes": 42, "rows_fnv1a64": "ceb10962ae2cb03e", "declarations": [["class_declaration", "Ug", 0, 0], ["method_declaration", "f", 0, 0]], "calls": [[["items", "clear"], 0]], "superclasses": []}
{"case": "kotlin_like", "source": "class K(val x: Int) { fun f(): Int = x }\n", "sexp": "(program (ERROR (identifier) (formal_parameters (formal_parameter type: (type_identifier) (ERROR (identifier)) name: (identifier))) (type_identifier) (ERROR name: (identifier) parameters: (formal_parameters)) (variable_declarator name: (identifier) value: (identifier))))", "has_error": true, "root": [0, 41, [0, 0], [1, 0]], "nodes": 26, "rows_fnv1a64": "c5a7e4489b74db3c", "declarations": [], "calls": [], "superclasses": []}
"#;

/// The recorded stdout of `p4_depth.py` (the last 20000 characters at most).
const REC_P4_DEPTH: &str = r#"{"shape": "concat", "n": 1, "nodes": 17, "depth": 6, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "string_literal", "\""]}
{"shape": "concat", "n": 2, "nodes": 23, "depth": 7, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "binary_expression", "string_literal", "\""]}
{"shape": "concat", "n": 3, "nodes": 29, "depth": 8, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "binary_expression*2", "string_literal", "\""]}
{"shape": "concat", "n": 10, "nodes": 71, "depth": 15, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "binary_expression*9", "string_literal", "\""]}
{"shape": "concat", "n": 100, "nodes": 611, "depth": 105, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "binary_expression*99", "string_literal", "\""]}
{"shape": "concat", "n": 500, "nodes": 3011, "depth": 505, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "binary_expression*499", "string_literal", "\""]}
{"shape": "concat", "n": 1000, "nodes": 6011, "depth": 1005, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "binary_expression*999", "string_literal", "\""]}
{"shape": "concat", "n": 3000, "nodes": 18011, "depth": 3005, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "binary_expression*2999", "string_literal", "\""]}
{"shape": "call_chain", "n": 1, "nodes": 25, "depth": 8, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation", "argument_list", "("]}
{"shape": "call_chain", "n": 2, "nodes": 31, "depth": 9, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation*2", "argument_list", "("]}
{"shape": "call_chain", "n": 3, "nodes": 37, "depth": 10, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation*3", "argument_list", "("]}
{"shape": "call_chain", "n": 10, "nodes": 79, "depth": 17, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation*10", "argument_list", "("]}
{"shape": "call_chain", "n": 100, "nodes": 619, "depth": 107, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation*100", "argument_list", "("]}
{"shape": "call_chain", "n": 500, "nodes": 3019, "depth": 507, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation*500", "argument_list", "("]}
{"shape": "call_chain", "n": 1000, "nodes": 6019, "depth": 1007, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation*1000", "argument_list", "("]}
{"shape": "call_chain", "n": 3000, "nodes": 18019, "depth": 3007, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "expression_statement", "method_invocation*3000", "argument_list", "("]}
{"shape": "blocks", "n": 1, "nodes": 16, "depth": 5, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "formal_parameters", "("]}
{"shape": "blocks", "n": 2, "nodes": 19, "depth": 6, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block*2", "{"]}
{"shape": "blocks", "n": 3, "nodes": 22, "depth": 7, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block*3", "{"]}
{"shape": "blocks", "n": 10, "nodes": 43, "depth": 14, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block*10", "{"]}
{"shape": "blocks", "n": 100, "nodes": 313, "depth": 104, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block*100", "{"]}
{"shape": "blocks", "n": 500, "nodes": 1513, "depth": 504, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block*500", "{"]}
{"shape": "blocks", "n": 1000, "nodes": 3013, "depth": 1004, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block*1000", "{"]}
{"shape": "blocks", "n": 3000, "nodes": 9013, "depth": 3004, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block*3000", "{"]}
{"shape": "parens", "n": 1, "nodes": 18, "depth": 6, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression", "("]}
{"shape": "parens", "n": 2, "nodes": 21, "depth": 7, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression*2", "("]}
{"shape": "parens", "n": 3, "nodes": 24, "depth": 8, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression*3", "("]}
{"shape": "parens", "n": 10, "nodes": 45, "depth": 15, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression*10", "("]}
{"shape": "parens", "n": 100, "nodes": 315, "depth": 105, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression*100", "("]}
{"shape": "parens", "n": 500, "nodes": 1515, "depth": 505, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression*500", "("]}
{"shape": "parens", "n": 1000, "nodes": 3015, "depth": 1005, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression*1000", "("]}
{"shape": "parens", "n": 3000, "nodes": 9015, "depth": 3005, "has_error": false, "path": ["program", "class_declaration", "class_body", "field_declaration", "variable_declarator", "parenthesized_expression*3000", "("]}
{"shape": "else_if", "n": 1, "nodes": 29, "depth": 7, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement", "parenthesized_expression", "("]}
{"shape": "else_if", "n": 2, "nodes": 39, "depth": 8, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement*2", "parenthesized_expression", "("]}
{"shape": "else_if", "n": 3, "nodes": 49, "depth": 9, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement*3", "parenthesized_expression", "("]}
{"shape": "else_if", "n": 10, "nodes": 119, "depth": 16, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement*10", "parenthesized_expression", "("]}
{"shape": "else_if", "n": 100, "nodes": 1019, "depth": 106, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement*100", "parenthesized_expression", "("]}
{"shape": "else_if", "n": 500, "nodes": 5019, "depth": 506, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement*500", "parenthesized_expression", "("]}
{"shape": "else_if", "n": 1000, "nodes": 10019, "depth": 1006, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement*1000", "parenthesized_expression", "("]}
{"shape": "else_if", "n": 3000, "nodes": 30019, "depth": 3006, "has_error": false, "path": ["program", "class_declaration", "class_body", "method_declaration", "block", "if_statement*3000", "parenthesized_expression", "("]}
{"shape": "nested_classes", "n": 1, "nodes": 7, "depth": 3, "has_error": false, "path": ["program", "class_declaration", "class_body", "{"]}
{"shape": "nested_classes", "n": 2, "nodes": 13, "depth": 5, "has_error": false, "path": ["program", "class_declaration", "class_body", "class_declaration", "class_body", "{"]}
{"shape": "nested_classes", "n": 3, "nodes": 19, "depth": 7, "has_error": false, "path": ["program", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "class_body", "{"]}
{"shape": "nested_classes", "n": 10, "nodes": 61, "depth": 21, "has_error": false, "path": ["program", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "...", "class_declaration", "class_body", "{"]}
{"shape": "nested_classes", "n": 100, "nodes": 601, "depth": 201, "has_error": false, "path": ["program", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "...", "class_declaration", "class_body", "{"]}
{"shape": "nested_classes", "n": 500, "nodes": 3001, "depth": 1001, "has_error": false, "path": ["program", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "...", "class_declaration", "class_body", "{"]}
{"shape": "nested_classes", "n": 1000, "nodes": 6001, "depth": 2001, "has_error": false, "path": ["program", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "...", "class_declaration", "class_body", "{"]}
{"shape": "nested_classes", "n": 3000, "nodes": 18001, "depth": 6001, "has_error": false, "path": ["program", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "class_body", "class_declaration", "...", "class_declaration", "class_body", "{"]}
"#;
