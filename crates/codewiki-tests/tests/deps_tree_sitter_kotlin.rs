//! Probe tests of the facade `codewiki::deps::ts_kotlin` (the Python package `tree_sitter_kotlin`
//! 1.1.0). Each test is one probe recorded on the Python package `tree-sitter-kotlin`, translated to the facade's
//! API (with the `ts` facade to parse); its expected value is the probe's output recorded on the real
//! library (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_kotlin;
use serde_json::{json, Value};

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: &[&str] = &[
    "source_file",
    "class_declaration",
    "object_declaration",
    "function_declaration",
    "secondary_constructor",
    "anonymous_initializer",
    "identifier",
    "modifiers",
    "class_modifier",
    "inheritance_modifier",
    "visibility_modifier",
    "delegation_specifiers",
    "delegation_specifier",
    "constructor_invocation",
    "user_type",
    "nullable_type",
    "property_declaration",
    "variable_declaration",
    "class_parameter",
    "class_parameters",
    "primary_constructor",
    "call_expression",
    "navigation_expression",
    "function_value_parameters",
    "parameter",
    "function_body",
    "block",
    "class_body",
    "enum_class_body",
    "line_comment",
    "block_comment",
    "companion_object",
    "simple_identifier",
    "type_identifier",
    "comment",
    "multiline_comment",
    "ERROR",
    "no_such_kind",
];
const P1_ANONYMOUS: &[&str] = &[
    "interface",
    "class",
    "object",
    "fun",
    "constructor",
    "init",
    "abstract",
    "data",
    "enum",
    "annotation",
    "sealed",
    "inner",
    "value",
    "open",
    "final",
    "public",
    "private",
    "protected",
    "internal",
    "companion",
    "no_such_token",
];
const P1_FIELDS: &[&str] = &["name", "type", "no_such_field"];

/// `language.id_for_node_kind(kind, named)`: None for 0 (no such kind).
fn kind_id(language: &Language, kind: &str, named: bool) -> Value {
    let id = language.id_for_node_kind(kind, named);
    if id == 0 {
        Value::Null
    } else {
        json!(id)
    }
}

#[test]
fn p1_language() {
    let language = ts_kotlin::language();
    let mut out = Out::default();
    // module_all, handle_type, handle_is_true and warnings are facts of the Python module (its
    // `__all__`, the PyCapsule handle, no warning): the facade is the one function `language()`. They
    // are printed as recorded; the rest is read from the facade's grammar.
    out.json(&json!({
        "module_all": ["language"],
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
        out.json(&json!({"kind": kind, "named": true, "id": kind_id(&language, kind, true)}));
    }
    for kind in P1_ANONYMOUS {
        out.json(&json!({"kind": kind, "named": false, "id": kind_id(&language, kind, false)}));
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

    let (first, second) = (ts_kotlin::language(), ts_kotlin::language());
    let source: &[u8] = b"class A(val x: Int) {\n  var v = 0\n  constructor(s: String) : this(s.length) { v = parse(x) }\n  fun parse(x: Int): Int = x\n}\n";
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

// --- p2_parse_kotlin.py -------------------------------------------------------------------------

const P2_CASES: &[(&str, &str)] = &[
    ("test_secondary_constructor", "class A(val x: Int) {\n  var v = 0\n  constructor(s: String) : this(s.length) { v = parse(x) }\n  fun parse(x: Int): Int = x\n}\n"),
    ("test_init_block", "class A(val x: Int) {\n  var v = 0\n  init { v = parse(x) }\n  fun parse(x: Int): Int = x\n}\n"),
    ("class_kinds", "package com.example.shapes\n\nimport kotlin.math.PI\nimport java.util.*\nimport com.example.util.Logger as Log\n\nclass Plain\nopen class Base(val id: Long)\nabstract class Shape : Base(1L) { abstract fun area(): Double }\ndata class Point(val x: Double, val y: Double)\nenum class Color { RED, GREEN, BLUE }\nannotation class Marker(val why: String)\nsealed class Result\nsealed interface Event\ninterface Drawable { fun draw() }\nfun interface Action { fun run() }\nobject Registry { val items = mutableListOf<Shape>() }\ninternal class Hidden private constructor()\nprivate data class Pair2<A, out B>(val first: A, val second: B)\npublic abstract class Service<T : Any> protected constructor(val repo: Repo<T>)\nvalue class Meters(val v: Double)\n@JvmInline value class Id(val raw: String)\ninner class Loose\n"),
    ("members", "class Outer(private val repo: Repository, name: String?, var count: Int = 0) {\n    val logger: Logger = Logger(\"outer\")\n    private var cache: Cache? = null\n    lateinit var engine: Engine\n    val lazyValue by lazy { compute() }\n    var size: Int\n        get() = cache?.size ?: 0\n        set(value) { field = value }\n    const val LIMIT = 10\n\n    constructor(repo: Repository) : this(repo, null)\n    constructor() : this(Repository()) {\n        setup()\n    }\n\n    init {\n        engine = Engine(repo)\n        engine.start()\n    }\n\n    fun load(id: Long): Item? = repo.find(id)\n    suspend fun refresh() { cache = Cache(); cache.clear() }\n    override fun toString(): String = \"Outer($count)\"\n    private fun <T> wrap(item: T): Box<T> = Box(item)\n    operator fun plus(other: Outer): Outer = Outer(repo)\n    infix fun with(other: Outer) = other\n\n    inner class Inner { fun peek() = count }\n    class Nested { fun make() = Outer() }\n    companion object {\n        fun create(): Outer = Outer()\n    }\n    companion object Factory : Maker<Outer> {\n        override fun make(): Outer = Outer()\n    }\n    object Helper { fun help() {} }\n    enum class Mode { ON, OFF }\n    interface Listener { fun onEvent(e: Event) }\n}\n"),
    ("inheritance", "class Circle(val r: Double) : Shape(), Drawable, Comparable<Circle> {\n    override fun area() = PI * r * r\n}\nclass Impl : com.example.Base(), java.io.Serializable\nclass Delegating(inner: List<String>) : List<String> by inner, Closeable\nclass Generic<T> : Container<T>(), Map<String, T>\nobject Singleton : Service<String>(Repo()), Runnable\ninterface Child : Parent, Other<Int>\nenum class Level(val n: Int) : Ranked { LOW(1), HIGH(2) { override fun rank() = 9 }; fun rank() = n }\nclass WithAnnotatedBase : @Suppress(\"x\") Base(2)\nclass Fn : (Int) -> Unit, suspend () -> String\n"),
    ("functions", "fun top() {}\nfun add(a: Int, b: Int = 2): Int { return a + b }\nfun String.shout(): String = uppercase() + \"!\"\nfun <T : Comparable<T>> maxOf(a: T, b: T): T = if (a > b) a else b\nsuspend fun fetch(url: String, vararg headers: Pair<String, String>): Response? { return null }\ninline fun <reified T> cast(v: Any?): T? = v as? T\ntailrec fun loop(n: Int): Int = if (n == 0) 0 else loop(n - 1)\nprivate fun cb(handler: (Int, String) -> Unit, done: suspend () -> Unit) { handler(1, \"a\") }\nfun outer() {\n    fun local(x: Foo) { x.go() }\n    local(Foo())\n    val f = fun(y: Int): Int { return twice(y) }\n    val g = { z: Int -> half(z) }\n}\nexternal fun native(): Long\nfun `with spaces`() = 1\nfun Outer.Companion.ext() = create()\n"),
    ("calls", "class Caller(val svc: Service, private val log: Logger?) {\n    val helper: Helper = Helper()\n    fun run(req: Request, opt: Options?) {\n        val local: Worker = Worker()\n        val inferred = Builder()\n        val plain = build()\n        var later: Queue\n        helper.help()\n        svc.call(req)\n        log?.info(\"x\")\n        req.body.read()\n        req.body.stream.close()\n        opt!!.apply()\n        local.work()\n        inferred.build().send()\n        plain.go()\n        later.push(1)\n        Registry.register(this)\n        Caller.make()\n        this.run(req, opt)\n        super.toString()\n        unknown.thing()\n        println(\"done\")\n        Foo(1)\n        listOf(1, 2).map { it * 2 }.forEach { emit(it) }\n        with(svc) { call(req) }\n        run { nested() }\n        String.format(\"%d\", 1)\n        a.b.c.d()\n        (svc as Other).go()\n        items[0].use()\n        svc::call\n        Foo::class.java.name\n        if (x) { deep.inner() } else { for (i in 1..3) { loop.step(i) } }\n    }\n    companion object { fun make() = Caller(Service(), null) }\n}\nval topLevel = Factory.create()\nfun free(p: Param?) { p?.let { it.use() }; p.go(); Thing().start() }\n"),
    ("property_types", "class Holder {\n    val a: Alpha = Alpha()\n    var b: Beta? = null\n    val c: List<Gamma> = emptyList()\n    val d: Map<String, Delta> = mapOf()\n    val e: (Int) -> Epsilon = { Epsilon() }\n    val f: com.example.Zeta = com.example.Zeta()\n    val g = Eta()\n    val (h, i) = pair()\n    val j: Int = 1\n    val k: Array<Kappa>? = null\n    private lateinit var l: Lambda\n    val m: Mu by inject()\n    val n: Outer.Nested = Outer.Nested()\n    val o: dynamic = 1\n}\nval top: Theta = Theta()\nfun f() { val inner: Iota = Iota() }\n"),
    ("comments_and_annotations", "// line comment before a class\nclass First\n\n/** KDoc of the\n *  second class. */\nclass Second {\n    // before a method\n    fun a() {}\n    /* block */ fun b() {}\n    fun c() {} // trailing\n    fun d() {}\n    /** doc of init */\n    init { a() }\n}\n\n/* outer /* nested */ still a comment */\n@Deprecated(\"old\")\nfun annotated() {}\n\n// first\n\n// second, after a blank line\nfun spaced() {}\n\n#!/usr/bin/env kotlin\n@file:JvmName(\"Tools\")\n@Suppress(\"unused\") @JvmStatic // mixed\nclass Third\n"),
    ("scanner_strings_and_semicolons", "val a = \"plain\"\nval b = \"tpl $name and ${user.name()} and \\$escaped\"\nval c = \"\"\"raw \"quotes\" and\n  lines ${call()} $x\"\"\"\nval d = 'c'; val e = '\\n'; val f = '\\u0041'\nval g = 1_000L + 0x1F + 0b11 + 1.5e3f + 2u\nval h = a\n    .trim()\n    .length\nval i = b +\n    c\nfun j() = a; fun k() = b\nval l = listOf(1,\n    2)\nfun m(): Int {\n    return\n    1\n}\nval n = if (a) b else c\nval o = x ?: return\nval p = a !in b\nval q = a as? String\nval r = !!a\nlabel@ for (s in t) { break@label }\n"),
    ("control_flow", "fun flow(x: Any, items: List<Item>): String {\n    when (x) {\n        is Int -> handleInt(x)\n        is String, is CharSequence -> x.length\n        in 1..3 -> Range.hit()\n        else -> fallback()\n    }\n    val y = when { x == 1 -> One(); else -> Other() }\n    for ((i, item) in items.withIndex()) { item.process(i) }\n    while (cond()) { step() }\n    do { step() } while (cond())\n    try { risky() } catch (e: IOException) { e.report() } finally { cleanup() }\n    items.filter { it.ok }.map(::convert).sortedBy(Item::rank)\n    return object : Runnable { override fun run() { go() } }.toString()\n}\n"),
    ("script_kts", "plugins {\n    kotlin(\"jvm\") version \"1.9.0\"\n    id(\"application\")\n}\nrepositories { mavenCentral() }\ndependencies {\n    implementation(\"org.example:lib:1.0\")\n    testImplementation(kotlin(\"test\"))\n}\ntasks.test { useJUnitPlatform() }\napplication { mainClass.set(\"MainKt\") }\nval greeting = \"hi\"\nprintln(greeting)\nclass Task1 { fun exec() = Runner().run() }\n"),
    ("typealias_generics_misc", "typealias Handler = (Event) -> Unit\ntypealias Table<K> = Map<K, List<Row>>\nclass Box<in T, out R : Any>(val v: R) where T : Comparable<T>\nfun <T> List<T>.second(): T where T : Any = this[1]\nclass C { var x: Int = 0; private set }\nexpect class Platform { fun name(): String }\nactual class PlatformImpl actual constructor() { actual fun name() = \"jvm\" }\ncontext(Scope) fun inScope() {}\ndata object Empty\nenum class E { A, B; companion object { fun of() = A } }\n"),
    ("one_line_bodies", "class K { companion object { fun make() = K() } }\nclass L { fun a() = 1 }\nclass M {\n    fun a() = 1\n}\ninterface I { fun f() }\nobject O { fun g() {} }\n"),
    ("unclosed", "package a\nclass B { fun f() { g(); \n"),
    ("unclosed_string", "class S {\n  val t = \"open\n  fun f() {}\n}\n"),
    ("stray_tokens", "val a = 1 @@ val b = 2 $ }\nclass { ;\nfun (x: ) = \n"),
    ("class_without_name", "class : Base() { fun f() {} }\nobject { fun g() {} }\nfun () {}\n"),
    ("empty", ""),
    ("blank", " \n\t\n"),
    ("only_comment", "// nothing else"),
    ("crlf", "class A {\r\n    fun f() {}\r\n    val x: Foo = Foo()\r\n}\r\nfun g() = A().f()\r\n"),
    ("cr_only", "class A {\r    fun f() {}\r}\r"),
    ("bom_and_non_ascii", "\u{feff}// h\u{e9}llo \u{4e16}\u{754c}\nclass Caf\u{e9}(val \u{fc}: \u{dc}ber) { fun gr\u{fc}\u{df}e() = \"\u{e4}\" }\nfun \u{4e16}\u{754c}() = Caf\u{e9}(\u{dc}ber())\n"),
    ("java_not_kotlin", "public class Main {\n    public static void main(String[] args) { System.out.println(1); }\n}\n"),
];

/// Bytes that are no text (RAW_CASES).
const P2_RAW_CASES: &[(&str, &[u8])] = &[
    (
        "invalid_utf8",
        b"val a = 1 // \xff\xfe\nval s = \"\xc3\x28\"\nfun f() {}\n",
    ),
    ("nul_byte", b"val a = 1\x00\nclass B\n"),
];

fn count_parse_errors(root: Node<'_>) -> usize {
    let mut errors = 0;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            errors += 1;
        }
        stack.extend(node.children());
    }
    errors
}

#[test]
fn p2_parse_kotlin() {
    let language = ts_kotlin::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut all: Vec<(&str, &[u8])> = P2_CASES.iter().map(|(n, s)| (*n, s.as_bytes())).collect();
    all.extend(P2_RAW_CASES.iter().copied());
    let mut out = Out::default();
    for (name, source) in all {
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        let nodes: Vec<Value> = visits(&language, root)
            .into_iter()
            .map(|v| {
                let n = v.node;
                json!([
                    v.depth,
                    n.kind(),
                    v.named,
                    n.start_byte(),
                    n.end_byte(),
                    point(n.start_point()),
                    point(n.end_point()),
                    flags(&n)
                ])
            })
            .collect();
        out.json(&json!({
            "case": name,
            "bytes": source.len(),
            "has_error": root.has_error(),
            "parse_errors": count_parse_errors(root),
            "node_count": nodes.len(),
            "sexp": sexp(&language, root),
        }));
        out.json_unsorted(&json!({"case": name, "nodes": nodes}));
    }
    assert_recorded("p2_parse_kotlin.py", &out, REC_P2_PARSE_KOTLIN);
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
const REC_P1_LANGUAGE: &str = r#"{"abi_version": 14, "field_count": 8, "handle_is_true": true, "handle_type": "PyCapsule", "module_all": ["language"], "name": null, "node_kind_count": 289, "parse_state_count": 11432, "warnings": []}
{"id": 142, "kind": "source_file", "named": true}
{"id": 147, "kind": "class_declaration", "named": true}
{"id": 148, "kind": "object_declaration", "named": true}
{"id": 163, "kind": "function_declaration", "named": true}
{"id": 153, "kind": "secondary_constructor", "named": true}
{"id": 152, "kind": "anonymous_initializer", "named": true}
{"id": 1, "kind": "identifier", "named": true}
{"id": 186, "kind": "modifiers", "named": true}
{"id": 187, "kind": "class_modifier", "named": true}
{"id": 191, "kind": "inheritance_modifier", "named": true}
{"id": 190, "kind": "visibility_modifier", "named": true}
{"id": 166, "kind": "delegation_specifiers", "named": true}
{"id": 167, "kind": "delegation_specifier", "named": true}
{"id": 162, "kind": "constructor_invocation", "named": true}
{"id": 201, "kind": "user_type", "named": true}
{"id": 203, "kind": "nullable_type", "named": true}
{"id": 149, "kind": "property_declaration", "named": true}
{"id": 168, "kind": "variable_declaration", "named": true}
{"id": 159, "kind": "class_parameter", "named": true}
{"id": 158, "kind": "class_parameters", "named": true}
{"id": 157, "kind": "primary_constructor", "named": true}
{"id": 224, "kind": "call_expression", "named": true}
{"id": 248, "kind": "navigation_expression", "named": true}
{"id": 164, "kind": "function_value_parameters", "named": true}
{"id": 165, "kind": "parameter", "named": true}
{"id": 174, "kind": "function_body", "named": true}
{"id": 175, "kind": "block", "named": true}
{"id": 179, "kind": "class_body", "named": true}
{"id": 181, "kind": "enum_class_body", "named": true}
{"id": 134, "kind": "line_comment", "named": true}
{"id": 137, "kind": "block_comment", "named": true}
{"id": 151, "kind": "companion_object", "named": true}
{"id": null, "kind": "simple_identifier", "named": true}
{"id": null, "kind": "type_identifier", "named": true}
{"id": null, "kind": "comment", "named": true}
{"id": null, "kind": "multiline_comment", "named": true}
{"id": 65535, "kind": "ERROR", "named": true}
{"id": null, "kind": "no_such_kind", "named": true}
{"id": 15, "kind": "interface", "named": false}
{"id": 13, "kind": "class", "named": false}
{"id": 16, "kind": "object", "named": false}
{"id": 14, "kind": "fun", "named": false}
{"id": 23, "kind": "constructor", "named": false}
{"id": 22, "kind": "init", "named": false}
{"id": 58, "kind": "abstract", "named": false}
{"id": 44, "kind": "data", "named": false}
{"id": 41, "kind": "enum", "named": false}
{"id": 43, "kind": "annotation", "named": false}
{"id": 42, "kind": "sealed", "named": false}
{"id": 45, "kind": "inner", "named": false}
{"id": 46, "kind": "value", "named": false}
{"id": 60, "kind": "open", "named": false}
{"id": 59, "kind": "final", "named": false}
{"id": 54, "kind": "public", "named": false}
{"id": 55, "kind": "private", "named": false}
{"id": 56, "kind": "protected", "named": false}
{"id": 57, "kind": "internal", "named": false}
{"id": 21, "kind": "companion", "named": false}
{"id": null, "kind": "no_such_token", "named": false}
{"field": "name", "id": 5}
{"field": "type", "id": 8}
{"field": "no_such_field", "id": null}
{"all_kinds": [[0, "end", false, false], [1, "identifier", true, true], [2, "@", false, true], [3, "file", false, true], [4, ":", false, true], [5, "[", false, true], [6, "]", false, true], [7, "package", false, true], [8, ";", false, true], [9, "import", false, true], [10, ".", false, true], [11, "*", false, true], [12, "as", false, true], [13, "class", false, true], [14, "fun", false, true], [15, "interface", false, true], [16, "object", false, true], [17, "val", false, true], [18, "var", false, true], [19, "=", false, true], [20, "typealias", false, true], [21, "companion", false, true], [22, "init", false, true], [23, "constructor", false, true], [24, "this", false, true], [25, "super", false, true], [26, "<", false, true], [27, ",", false, true], [28, ">", false, true], [29, "(", false, true], [30, ")", false, true], [31, "where", false, true], [32, "by", false, true], [33, "get", false, true], [34, "set", false, true], [35, "{", false, true], [36, "}", false, true], [37, "for", false, true], [38, "in", false, true], [39, "while", false, true], [40, "do", false, true], [41, "enum", false, true], [42, "sealed", false, true], [43, "annotation", false, true], [44, "data", false, true], [45, "inner", false, true], [46, "value", false, true], [47, "tailrec", false, true], [48, "operator", false, true], [49, "infix", false, true], [50, "inline", false, true], [51, "external", false, true], [52, "suspend", false, true], [53, "const", false, true], [54, "public", false, true], [55, "private", false, true], [56, "protected", false, true], [57, "internal", false, true], [58, "abstract", false, true], [59, "final", false, true], [60, "open", false, true], [61, "override", false, true], [62, "lateinit", false, true], [63, "vararg", false, true], [64, "noinline", false, true], [65, "crossinline", false, true], [66, "reification_modifier", true, true], [67, "expect", false, true], [68, "actual", false, true], [69, "field", false, true], [70, "property", false, true], [71, "receiver", false, true], [72, "param", false, true], [73, "setparam", false, true], [74, "delegate", false, true], [75, "dynamic", false, true], [76, "?", false, true], [77, "&", false, true], [78, "->", false, true], [79, "+=", false, true], [80, "-=", false, true], [81, "*=", false, true], [82, "/=", false, true], [83, "%=", false, true], [84, "++", false, true], [85, "--", false, true], [86, "+", false, true], [87, "-", false, true], [88, "!", false, true], [89, "!!", false, true], [90, "/", false, true], [91, "%", false, true], [92, "||", false, true], [93, "&&", false, true], [94, "!=", false, true], [95, "!==", false, true], [96, "==", false, true], [97, "===", false, true], [98, ">=", false, true], [99, "<=", false, true], [100, "?:", false, true], [101, "!in", false, true], [102, "is", false, true], [103, "as?", false, true], [104, "..", false, true], [105, "..<", false, true], [106, "this@", false, true], [107, "super@", false, true], [108, "@", false, true], [109, "if", false, true], [110, "else", false, true], [111, "when", false, true], [112, "try", false, true], [113, "catch", false, true], [114, "finally", false, true], [115, "return", false, true], [116, "return@", false, true], [117, "throw", false, true], [118, "::", false, true], [119, "\"", false, true], [120, "string_content", true, true], [121, "string_content", true, true], [122, "$", false, true], [123, "\"\"\"", false, true], [124, "\"\"\"\"", false, true], [125, "${", false, true], [126, "'", false, true], [127, "character_literal_token1", false, false], [128, "escape_sequence", true, true], [129, "number_literal", true, true], [130, "float_literal", true, true], [131, "out", false, true], [132, "label", true, true], [133, "shebang", true, true], [134, "line_comment", true, true], [135, "_semi", false, false], [136, "_class_member_semi", false, false], [137, "block_comment", true, true], [138, "!is", false, true], [139, "in", false, true], [140, "?.", false, true], [141, "string_content", true, true], [142, "source_file", true, true], [143, "file_annotation", true, true], [144, "package_header", true, true], [145, "import", true, true], [146, "declaration", false, false], [147, "class_declaration", true, true], [148, "object_declaration", true, true], [149, "property_declaration", true, true], [150, "type_alias", true, true], [151, "companion_object", true, true], [152, "anonymous_initializer", true, true], [153, "secondary_constructor", true, true], [154, "constructor_delegation_call", true, true], [155, "type_parameters", true, true], [156, "type_parameter", true, true], [157, "primary_constructor", true, true], [158, "class_parameters", true, true], [159, "class_parameter", true, true], [160, "type_constraints", true, true], [161, "type_constraint", true, true], [162, "constructor_invocation", true, true], [163, "function_declaration", true, true], [164, "function_value_parameters", true, true], [165, "parameter", true, true], [166, "delegation_specifiers", true, true], [167, "delegation_specifier", true, true], [168, "variable_declaration", true, true], [169, "multi_variable_declaration", true, true], [170, "property_delegate", true, true], [171, "explicit_delegation", true, true], [172, "getter", true, true], [173, "setter", true, true], [174, "function_body", true, true], [175, "block", true, true], [176, "for_statement", true, true], [177, "while_statement", true, true], [178, "do_while_statement", true, true], [179, "class_body", true, true], [180, "class_member_declaration", false, false], [181, "enum_class_body", true, true], [182, "enum_entry", true, true], [183, "value_arguments", true, true], [184, "value_argument", true, true], [185, "statement", false, false], [186, "modifiers", true, true], [187, "class_modifier", true, true], [188, "function_modifier", true, true], [189, "property_modifier", true, true], [190, "visibility_modifier", true, true], [191, "inheritance_modifier", true, true], [192, "member_modifier", true, true], [193, "parameter_modifiers", true, true], [194, "parameter_modifier", true, true], [195, "platform_modifier", true, true], [196, "type_modifiers", true, true], [197, "annotation", true, true], [198, "use_site_target", true, true], [199, "_unescaped_annotation", false, false], [200, "type", false, false], [201, "user_type", true, true], [202, "_simple_user_type", false, false], [203, "nullable_type", true, true], [204, "non_nullable_type", true, true], [205, "_receiver_type", false, false], [206, "type_arguments", true, true], [207, "type_projection", true, true], [208, "function_type", true, true], [209, "function_type_parameters", true, true], [210, "parenthesized_type", true, true], [211, "assignment", true, true], [212, "expression", false, false], [213, "primary_expression", false, false], [214, "unary_expression", true, true], [215, "annotated_expression", true, true], [216, "labeled_expression", true, true], [217, "binary_expression", true, true], [218, "in_expression", true, true], [219, "is_expression", true, true], [220, "as_expression", true, true], [221, "spread_expression", true, true], [222, "range_expression", true, true], [223, "infix_expression", true, true], [224, "call_expression", true, true], [225, "annotated_lambda", true, true], [226, "lambda_literal", true, true], [227, "lambda_parameters", true, true], [228, "_lambda_parameter", false, false], [229, "anonymous_function", true, true], [230, "index_expression", true, true], [231, "this_expression", true, true], [232, "super_expression", true, true], [233, "if_expression", true, true], [234, "parenthesized_expression", true, true], [235, "collection_literal", true, true], [236, "when_expression", true, true], [237, "when_subject", true, true], [238, "when_entry", true, true], [239, "_when_condition", false, false], [240, "range_test", true, true], [241, "type_test", true, true], [242, "try_expression", true, true], [243, "catch_block", true, true], [244, "finally_block", true, true], [245, "return_expression", true, true], [246, "throw_expression", true, true], [247, "callable_reference", true, true], [248, "navigation_expression", true, true], [249, "object_literal", true, true], [250, "string_literal", true, true], [251, "multiline_string_literal", true, true], [252, "interpolation", true, true], [253, "character_literal", true, true], [254, "variance_modifier", true, true], [255, "type_parameter_modifiers", true, true], [256, "qualified_identifier", true, true], [257, "_reserved_identifier", false, false], [258, "source_file_repeat1", false, false], [259, "source_file_repeat2", false, false], [260, "source_file_repeat3", false, false], [261, "file_annotation_repeat1", false, false], [262, "type_parameters_repeat1", false, false], [263, "class_parameters_repeat1", false, false], [264, "type_constraints_repeat1", false, false], [265, "function_value_parameters_repeat1", false, false], [266, "delegation_specifiers_repeat1", false, false], [267, "delegation_specifier_repeat1", false, false], [268, "multi_variable_declaration_repeat1", false, false], [269, "class_body_repeat1", false, false], [270, "enum_class_body_repeat1", false, false], [271, "value_arguments_repeat1", false, false], [272, "_statements_repeat1", false, false], [273, "modifiers_repeat1", false, false], [274, "parameter_modifiers_repeat1", false, false], [275, "type_modifiers_repeat1", false, false], [276, "user_type_repeat1", false, false], [277, "type_arguments_repeat1", false, false], [278, "type_projection_repeat1", false, false], [279, "function_type_parameters_repeat1", false, false], [280, "lambda_parameters_repeat1", false, false], [281, "index_expression_repeat1", false, false], [282, "when_expression_repeat1", false, false], [283, "when_entry_repeat1", false, false], [284, "try_expression_repeat1", false, false], [285, "string_literal_repeat1", false, false], [286, "multiline_string_literal_repeat1", false, false], [287, "type_parameter_modifiers_repeat1", false, false], [288, "qualified_identifier_repeat1", false, false]]}
{"all_fields": [[1, "argument"], [2, "condition"], [3, "label"], [4, "left"], [5, "name"], [6, "operator"], [7, "right"], [8, "type"]]}
{"same_tree": true, "tree": "(source_file (class_declaration name: (identifier) (primary_constructor (class_parameters (class_parameter (identifier) (user_type (identifier))))) (class_body (property_declaration (variable_declaration (identifier)) (number_literal)) (secondary_constructor (function_value_parameters (parameter (identifier) (user_type (identifier)))) (constructor_delegation_call (value_arguments (value_argument (navigation_expression (identifier) (identifier))))) (block (assignment left: (identifier) right: (call_expression (identifier) (value_arguments (value_argument (identifier))))))) (function_declaration name: (identifier) (function_value_parameters (parameter (identifier) (user_type (identifier)))) (user_type (identifier)) (function_body (identifier))))))", "two_calls_equal": true}
"#;

/// The recorded stdout of `p2_parse_kotlin.py` (the last 20000 characters at most).
const REC_P2_PARSE_KOTLIN: &str = r#", [3, ">", false, 102, 103, [2, 27], [2, 28], ""], [2, "primary_constructor", true, 103, 113, [2, 28], [2, 38], ""], [3, "class_parameters", true, 103, 113, [2, 28], [2, 38], ""], [4, "(", false, 103, 104, [2, 28], [2, 29], ""], [4, "class_parameter", true, 104, 112, [2, 29], [2, 37], ""], [5, "val", false, 104, 107, [2, 29], [2, 32], ""], [5, "identifier", true, 108, 109, [2, 33], [2, 34], ""], [5, ":", false, 109, 110, [2, 34], [2, 35], ""], [5, "user_type", true, 111, 112, [2, 36], [2, 37], ""], [6, "identifier", true, 111, 112, [2, 36], [2, 37], ""], [4, ")", false, 112, 113, [2, 37], [2, 38], ""], [2, "type_constraints", true, 114, 137, [2, 39], [2, 62], ""], [3, "where", false, 114, 119, [2, 39], [2, 44], ""], [3, "type_constraint", true, 120, 137, [2, 45], [2, 62], ""], [4, "identifier", true, 120, 121, [2, 45], [2, 46], ""], [4, ":", false, 122, 123, [2, 47], [2, 48], ""], [4, "user_type", true, 124, 137, [2, 49], [2, 62], ""], [5, "identifier", true, 124, 134, [2, 49], [2, 59], ""], [5, "type_arguments", true, 134, 137, [2, 59], [2, 62], ""], [6, "<", false, 134, 135, [2, 59], [2, 60], ""], [6, "type_projection", true, 135, 136, [2, 60], [2, 61], ""], [7, "user_type", true, 135, 136, [2, 60], [2, 61], ""], [8, "identifier", true, 135, 136, [2, 60], [2, 61], ""], [6, ">", false, 136, 137, [2, 61], [2, 62], ""], [1, "function_declaration", true, 138, 189, [3, 0], [3, 51], ""], [2, "fun", false, 138, 141, [3, 0], [3, 3], ""], [2, "type_parameters", true, 142, 145, [3, 4], [3, 7], ""], [3, "<", false, 142, 143, [3, 4], [3, 5], ""], [3, "type_parameter", true, 143, 144, [3, 5], [3, 6], ""], [4, "identifier", true, 143, 144, [3, 5], [3, 6], ""], [3, ">", false, 144, 145, [3, 6], [3, 7], ""], [2, "user_type", true, 146, 153, [3, 8], [3, 15], ""], [3, "identifier", true, 146, 150, [3, 8], [3, 12], ""], [3, "type_arguments", true, 150, 153, [3, 12], [3, 15], ""], [4, "<", false, 150, 151, [3, 12], [3, 13], ""], [4, "type_projection", true, 151, 152, [3, 13], [3, 14], ""], [5, "user_type", true, 151, 152, [3, 13], [3, 14], ""], [6, "identifier", true, 151, 152, [3, 13], [3, 14], ""], [4, ">", false, 152, 153, [3, 14], [3, 15], ""], [2, ".", false, 153, 154, [3, 15], [3, 16], ""], [2, "identifier", true, 154, 160, [3, 16], [3, 22], ""], [2, "function_value_parameters", true, 160, 162, [3, 22], [3, 24], ""], [3, "(", false, 160, 161, [3, 22], [3, 23], ""], [3, ")", false, 161, 162, [3, 23], [3, 24], ""], [2, ":", false, 162, 163, [3, 24], [3, 25], ""], [2, "user_type", true, 164, 165, [3, 26], [3, 27], ""], [3, "identifier", true, 164, 165, [3, 26], [3, 27], ""], [2, "type_constraints", true, 166, 179, [3, 28], [3, 41], ""], [3, "where", false, 166, 171, [3, 28], [3, 33], ""], [3, "type_constraint", true, 172, 179, [3, 34], [3, 41], ""], [4, "identifier", true, 172, 173, [3, 34], [3, 35], ""], [4, ":", false, 174, 175, [3, 36], [3, 37], ""], [4, "user_type", true, 176, 179, [3, 38], [3, 41], ""], [5, "identifier", true, 176, 179, [3, 38], [3, 41], ""], [2, "function_body", true, 180, 189, [3, 42], [3, 51], ""], [3, "=", false, 180, 181, [3, 42], [3, 43], ""], [3, "index_expression", true, 182, 189, [3, 44], [3, 51], ""], [4, "this_expression", true, 182, 186, [3, 44], [3, 48], ""], [5, "this", false, 182, 186, [3, 44], [3, 48], ""], [4, "[", false, 186, 187, [3, 48], [3, 49], ""], [4, "number_literal", true, 187, 188, [3, 49], [3, 50], ""], [4, "]", false, 188, 189, [3, 50], [3, 51], ""], [1, "ERROR", true, 190, 459, [4, 0], [10, 0], "EH"], [2, "class", false, 190, 195, [4, 0], [4, 5], ""], [2, "identifier", true, 196, 197, [4, 6], [4, 7], ""], [2, "{", false, 198, 199, [4, 8], [4, 9], ""], [2, "property_declaration", true, 200, 214, [4, 10], [4, 24], ""], [3, "var", false, 200, 203, [4, 10], [4, 13], ""], [3, "variable_declaration", true, 204, 210, [4, 14], [4, 20], ""], [4, "identifier", true, 204, 205, [4, 14], [4, 15], ""], [4, ":", false, 205, 206, [4, 15], [4, 16], ""], [4, "user_type", true, 207, 210, [4, 17], [4, 20], ""], [5, "identifier", true, 207, 210, [4, 17], [4, 20], ""], [3, "=", false, 211, 212, [4, 21], [4, 22], ""], [3, "number_literal", true, 213, 214, [4, 23], [4, 24], ""], [2, "visibility_modifier", true, 216, 223, [4, 26], [4, 33], ""], [3, "private", false, 216, 223, [4, 26], [4, 33], ""], [2, "identifier", true, 224, 227, [4, 34], [4, 37], ""]]}
{"bytes": 150, "case": "one_line_bodies", "has_error": true, "node_count": 22, "parse_errors": 1, "sexp": "(source_file (ERROR (identifier) (function_declaration name: (identifier) (function_value_parameters) (function_body (call_expression (identifier) (value_arguments))))))"}
{"case": "one_line_bodies", "nodes": [[0, "source_file", true, 0, 150, [0, 0], [7, 0], "H"], [1, "ERROR", true, 0, 150, [0, 0], [7, 0], "EH"], [2, "class", false, 0, 5, [0, 0], [0, 5], ""], [2, "identifier", true, 6, 7, [0, 6], [0, 7], ""], [2, "{", false, 8, 9, [0, 8], [0, 9], ""], [2, "companion", false, 10, 19, [0, 10], [0, 19], ""], [2, "object", false, 20, 26, [0, 20], [0, 26], ""], [2, "{", false, 27, 28, [0, 27], [0, 28], ""], [2, "function_declaration", true, 29, 45, [0, 29], [0, 45], ""], [3, "fun", false, 29, 32, [0, 29], [0, 32], ""], [3, "identifier", true, 33, 37, [0, 33], [0, 37], ""], [3, "function_value_parameters", true, 37, 39, [0, 37], [0, 39], ""], [4, "(", false, 37, 38, [0, 37], [0, 38], ""], [4, ")", false, 38, 39, [0, 38], [0, 39], ""], [3, "function_body", true, 40, 45, [0, 40], [0, 45], ""], [4, "=", false, 40, 41, [0, 40], [0, 41], ""], [4, "call_expression", true, 42, 45, [0, 42], [0, 45], ""], [5, "identifier", true, 42, 43, [0, 42], [0, 43], ""], [5, "value_arguments", true, 43, 45, [0, 43], [0, 45], ""], [6, "(", false, 43, 44, [0, 43], [0, 44], ""], [6, ")", false, 44, 45, [0, 44], [0, 45], ""], [2, "}", false, 46, 47, [0, 46], [0, 47], ""]]}
{"bytes": 36, "case": "unclosed", "has_error": true, "node_count": 20, "parse_errors": 1, "sexp": "(source_file (package_header (qualified_identifier (identifier))) (ERROR (identifier) (identifier) (function_value_parameters) (call_expression (identifier) (value_arguments))))"}
{"case": "unclosed", "nodes": [[0, "source_file", true, 0, 36, [0, 0], [2, 0], "H"], [1, "package_header", true, 0, 9, [0, 0], [0, 9], ""], [2, "package", false, 0, 7, [0, 0], [0, 7], ""], [2, "qualified_identifier", true, 8, 9, [0, 8], [0, 9], ""], [3, "identifier", true, 8, 9, [0, 8], [0, 9], ""], [1, "ERROR", true, 10, 34, [1, 0], [1, 24], "EH"], [2, "class", false, 10, 15, [1, 0], [1, 5], ""], [2, "identifier", true, 16, 17, [1, 6], [1, 7], ""], [2, "{", false, 18, 19, [1, 8], [1, 9], ""], [2, "fun", false, 20, 23, [1, 10], [1, 13], ""], [2, "identifier", true, 24, 25, [1, 14], [1, 15], ""], [2, "function_value_parameters", true, 25, 27, [1, 15], [1, 17], ""], [3, "(", false, 25, 26, [1, 15], [1, 16], ""], [3, ")", false, 26, 27, [1, 16], [1, 17], ""], [2, "{", false, 28, 29, [1, 18], [1, 19], ""], [2, "call_expression", true, 30, 33, [1, 20], [1, 23], ""], [3, "identifier", true, 30, 31, [1, 20], [1, 21], ""], [3, "value_arguments", true, 31, 33, [1, 21], [1, 23], ""], [4, "(", false, 31, 32, [1, 21], [1, 22], ""], [4, ")", false, 32, 33, [1, 22], [1, 23], ""]]}
{"bytes": 41, "case": "unclosed_string", "has_error": true, "node_count": 11, "parse_errors": 1, "sexp": "(source_file (ERROR (identifier) (variable_declaration (identifier)) (string_content)))"}
{"case": "unclosed_string", "nodes": [[0, "source_file", true, 0, 41, [0, 0], [4, 0], "H"], [1, "ERROR", true, 0, 41, [0, 0], [4, 0], "EH"], [2, "class", false, 0, 5, [0, 0], [0, 5], ""], [2, "identifier", true, 6, 7, [0, 6], [0, 7], ""], [2, "{", false, 8, 9, [0, 8], [0, 9], ""], [2, "val", false, 12, 15, [1, 2], [1, 5], ""], [2, "variable_declaration", true, 16, 17, [1, 6], [1, 7], ""], [3, "identifier", true, 16, 17, [1, 6], [1, 7], ""], [2, "=", false, 18, 19, [1, 8], [1, 9], ""], [2, "\"", false, 20, 21, [1, 10], [1, 11], ""], [2, "string_content", true, 21, 41, [1, 11], [4, 0], ""]]}
{"bytes": 50, "case": "stray_tokens", "has_error": true, "node_count": 15, "parse_errors": 1, "sexp": "(source_file (ERROR (variable_declaration (identifier)) (number_literal) (user_type (type_modifiers (annotation (user_type (identifier)))) (identifier))))"}
{"case": "stray_tokens", "nodes": [[0, "source_file", true, 0, 50, [0, 0], [3, 0], "H"], [1, "ERROR", true, 0, 50, [0, 0], [3, 0], "EH"], [2, "val", false, 0, 3, [0, 0], [0, 3], ""], [2, "variable_declaration", true, 4, 5, [0, 4], [0, 5], ""], [3, "identifier", true, 4, 5, [0, 4], [0, 5], ""], [2, "=", false, 6, 7, [0, 6], [0, 7], ""], [2, "number_literal", true, 8, 9, [0, 8], [0, 9], ""], [2, "@", false, 10, 11, [0, 10], [0, 11], ""], [2, "user_type", true, 11, 18, [0, 11], [0, 18], ""], [3, "type_modifiers", true, 11, 16, [0, 11], [0, 16], ""], [4, "annotation", true, 11, 16, [0, 11], [0, 16], ""], [5, "@", false, 11, 12, [0, 11], [0, 12], ""], [5, "user_type", true, 13, 16, [0, 13], [0, 16], ""], [6, "identifier", true, 13, 16, [0, 13], [0, 16], ""], [3, "identifier", true, 17, 18, [0, 17], [0, 18], ""]]}
{"bytes": 62, "case": "class_without_name", "has_error": true, "node_count": 4, "parse_errors": 1, "sexp": "(source_file (ERROR))"}
{"case": "class_without_name", "nodes": [[0, "source_file", true, 0, 62, [0, 0], [3, 0], "H"], [1, "ERROR", true, 0, 62, [0, 0], [3, 0], "EH"], [2, "class", false, 0, 5, [0, 0], [0, 5], ""], [2, ":", false, 6, 7, [0, 6], [0, 7], ""]]}
{"bytes": 0, "case": "empty", "has_error": false, "node_count": 1, "parse_errors": 0, "sexp": "(source_file)"}
{"case": "empty", "nodes": [[0, "source_file", true, 0, 0, [0, 0], [0, 0], ""]]}
{"bytes": 4, "case": "blank", "has_error": false, "node_count": 1, "parse_errors": 0, "sexp": "(source_file)"}
{"case": "blank", "nodes": [[0, "source_file", true, 4, 4, [2, 0], [2, 0], ""]]}
{"bytes": 15, "case": "only_comment", "has_error": false, "node_count": 2, "parse_errors": 0, "sexp": "(source_file (line_comment))"}
{"case": "only_comment", "nodes": [[0, "source_file", true, 0, 15, [0, 0], [0, 15], ""], [1, "line_comment", true, 0, 15, [0, 0], [0, 15], ""]]}
{"bytes": 73, "case": "crlf", "has_error": false, "node_count": 50, "parse_errors": 0, "sexp": "(source_file (class_declaration name: (identifier) (class_body (function_declaration name: (identifier) (function_value_parameters) (function_body (block))) (property_declaration (variable_declaration (identifier) (user_type (identifier))) (call_expression (identifier) (value_arguments))))) (function_declaration name: (identifier) (function_value_parameters) (function_body (call_expression (navigation_expression (call_expression (identifier) (value_arguments)) (identifier)) (value_arguments)))))"}
{"case": "crlf", "nodes": [[0, "source_file", true, 0, 73, [0, 0], [5, 0], ""], [1, "class_declaration", true, 0, 52, [0, 0], [3, 1], ""], [2, "class", false, 0, 5, [0, 0], [0, 5], ""], [2, "identifier", true, 6, 7, [0, 6], [0, 7], ""], [2, "class_body", true, 8, 52, [0, 8], [3, 1], ""], [3, "{", false, 8, 9, [0, 8], [0, 9], ""], [3, "function_declaration", true, 15, 25, [1, 4], [1, 14], ""], [4, "fun", false, 15, 18, [1, 4], [1, 7], ""], [4, "identifier", true, 19, 20, [1, 8], [1, 9], ""], [4, "function_value_parameters", true, 20, 22, [1, 9], [1, 11], ""], [5, "(", false, 20, 21, [1, 9], [1, 10], ""], [5, ")", false, 21, 22, [1, 10], [1, 11], ""], [4, "function_body", true, 23, 25, [1, 12], [1, 14], ""], [5, "block", true, 23, 25, [1, 12], [1, 14], ""], [6, "{", false, 23, 24, [1, 12], [1, 13], ""], [6, "}", false, 24, 25, [1, 13], [1, 14], ""], [3, "property_declaration", true, 31, 49, [2, 4], [2, 22], ""], [4, "val", false, 31, 34, [2, 4], [2, 7], ""], [4, "variable_declaration", true, 35, 41, [2, 8], [2, 14], ""], [5, "identifier", true, 35, 36, [2, 8], [2, 9], ""], [5, ":", false, 36, 37, [2, 9], [2, 10], ""], [5, "user_type", true, 38, 41, [2, 11], [2, 14], ""], [6, "identifier", true, 38, 41, [2, 11], [2, 14], ""], [4, "=", false, 42, 43, [2, 15], [2, 16], ""], [4, "call_expression", true, 44, 49, [2, 17], [2, 22], ""], [5, "identifier", true, 44, 47, [2, 17], [2, 20], ""], [5, "value_arguments", true, 47, 49, [2, 20], [2, 22], ""], [6, "(", false, 47, 48, [2, 20], [2, 21], ""], [6, ")", false, 48, 49, [2, 21], [2, 22], ""], [3, "}", false, 51, 52, [3, 0], [3, 1], ""], [1, "function_declaration", true, 54, 71, [4, 0], [4, 17], ""], [2, "fun", false, 54, 57, [4, 0], [4, 3], ""], [2, "identifier", true, 58, 59, [4, 4], [4, 5], ""], [2, "function_value_parameters", true, 59, 61, [4, 5], [4, 7], ""], [3, "(", false, 59, 60, [4, 5], [4, 6], ""], [3, ")", false, 60, 61, [4, 6], [4, 7], ""], [2, "function_body", true, 62, 71, [4, 8], [4, 17], ""], [3, "=", false, 62, 63, [4, 8], [4, 9], ""], [3, "call_expression", true, 64, 71, [4, 10], [4, 17], ""], [4, "navigation_expression", true, 64, 69, [4, 10], [4, 15], ""], [5, "call_expression", true, 64, 67, [4, 10], [4, 13], ""], [6, "identifier", true, 64, 65, [4, 10], [4, 11], ""], [6, "value_arguments", true, 65, 67, [4, 11], [4, 13], ""], [7, "(", false, 65, 66, [4, 11], [4, 12], ""], [7, ")", false, 66, 67, [4, 12], [4, 13], ""], [5, ".", false, 67, 68, [4, 13], [4, 14], ""], [5, "identifier", true, 68, 69, [4, 14], [4, 15], ""], [4, "value_arguments", true, 69, 71, [4, 15], [4, 17], ""], [5, "(", false, 69, 70, [4, 15], [4, 16], ""], [5, ")", false, 70, 71, [4, 16], [4, 17], ""]]}
{"bytes": 27, "case": "cr_only", "has_error": false, "node_count": 17, "parse_errors": 0, "sexp": "(source_file (class_declaration name: (identifier) (class_body (function_declaration name: (identifier) (function_value_parameters) (function_body (block))))))"}
{"case": "cr_only", "nodes": [[0, "source_file", true, 0, 27, [0, 0], [0, 27], ""], [1, "class_declaration", true, 0, 26, [0, 0], [0, 26], ""], [2, "class", false, 0, 5, [0, 0], [0, 5], ""], [2, "identifier", true, 6, 7, [0, 6], [0, 7], ""], [2, "class_body", true, 8, 26, [0, 8], [0, 26], ""], [3, "{", false, 8, 9, [0, 8], [0, 9], ""], [3, "function_declaration", true, 14, 24, [0, 14], [0, 24], ""], [4, "fun", false, 14, 17, [0, 14], [0, 17], ""], [4, "identifier", true, 18, 19, [0, 18], [0, 19], ""], [4, "function_value_parameters", true, 19, 21, [0, 19], [0, 21], ""], [5, "(", false, 19, 20, [0, 19], [0, 20], ""], [5, ")", false, 20, 21, [0, 20], [0, 21], ""], [4, "function_body", true, 22, 24, [0, 22], [0, 24], ""], [5, "block", true, 22, 24, [0, 22], [0, 24], ""], [6, "{", false, 22, 23, [0, 22], [0, 23], ""], [6, "}", false, 23, 24, [0, 23], [0, 24], ""], [3, "}", false, 25, 26, [0, 25], [0, 26], ""]]}
{"bytes": 102, "case": "bom_and_non_ascii", "has_error": true, "node_count": 29, "parse_errors": 1, "sexp": "(source_file (line_comment) (ERROR (identifier) (primary_constructor (class_parameters (class_parameter (identifier) (user_type (identifier))))) (function_declaration name: (identifier) (function_value_parameters) (function_body (string_literal (string_content))))))"}
{"case": "bom_and_non_ascii", "nodes": [[0, "source_file", true, 3, 102, [0, 3], [3, 0], "H"], [1, "line_comment", true, 3, 19, [0, 3], [0, 19], ""], [1, "ERROR", true, 20, 102, [1, 0], [3, 0], "EH"], [2, "class", false, 20, 25, [1, 0], [1, 5], ""], [2, "identifier", true, 26, 31, [1, 6], [1, 11], ""], [2, "primary_constructor", true, 31, 46, [1, 11], [1, 26], ""], [3, "class_parameters", true, 31, 46, [1, 11], [1, 26], ""], [4, "(", false, 31, 32, [1, 11], [1, 12], ""], [4, "class_parameter", true, 32, 45, [1, 12], [1, 25], ""], [5, "val", false, 32, 35, [1, 12], [1, 15], ""], [5, "identifier", true, 36, 38, [1, 16], [1, 18], ""], [5, ":", false, 38, 39, [1, 18], [1, 19], ""], [5, "user_type", true, 40, 45, [1, 20], [1, 25], ""], [6, "identifier", true, 40, 45, [1, 20], [1, 25], ""], [4, ")", false, 45, 46, [1, 25], [1, 26], ""], [2, "{", false, 47, 48, [1, 27], [1, 28], ""], [2, "function_declaration", true, 49, 69, [1, 29], [1, 49], ""], [3, "fun", false, 49, 52, [1, 29], [1, 32], ""], [3, "identifier", true, 53, 60, [1, 33], [1, 40], ""], [3, "function_value_parameters", true, 60, 62, [1, 40], [1, 42], ""], [4, "(", false, 60, 61, [1, 40], [1, 41], ""], [4, ")", false, 61, 62, [1, 41], [1, 42], ""], [3, "function_body", true, 63, 69, [1, 43], [1, 49], ""], [4, "=", false, 63, 64, [1, 43], [1, 44], ""], [4, "string_literal", true, 65, 69, [1, 45], [1, 49], ""], [5, "\"", false, 65, 66, [1, 45], [1, 46], ""], [5, "string_content", true, 66, 68, [1, 46], [1, 48], ""], [5, "\"", false, 68, 69, [1, 48], [1, 49], ""], [2, "}", false, 70, 71, [1, 50], [1, 51], ""]]}
{"bytes": 92, "case": "java_not_kotlin", "has_error": true, "node_count": 14, "parse_errors": 1, "sexp": "(source_file (ERROR (modifiers (visibility_modifier)) (identifier) (enum_entry (modifiers (visibility_modifier)) (identifier)) (identifier)))"}
{"case": "java_not_kotlin", "nodes": [[0, "source_file", true, 0, 92, [0, 0], [3, 0], "H"], [1, "ERROR", true, 0, 92, [0, 0], [3, 0], "EH"], [2, "modifiers", true, 0, 6, [0, 0], [0, 6], ""], [3, "visibility_modifier", true, 0, 6, [0, 0], [0, 6], ""], [4, "public", false, 0, 6, [0, 0], [0, 6], ""], [2, "class", false, 7, 12, [0, 7], [0, 12], ""], [2, "identifier", true, 13, 17, [0, 13], [0, 17], ""], [2, "{", false, 18, 19, [0, 18], [0, 19], ""], [2, "enum_entry", true, 24, 37, [1, 4], [1, 17], ""], [3, "modifiers", true, 24, 30, [1, 4], [1, 10], ""], [4, "visibility_modifier", true, 24, 30, [1, 4], [1, 10], ""], [5, "public", false, 24, 30, [1, 4], [1, 10], ""], [3, "identifier", true, 31, 37, [1, 11], [1, 17], ""], [2, "identifier", true, 38, 42, [1, 18], [1, 22], ""]]}
{"bytes": 40, "case": "invalid_utf8", "has_error": false, "node_count": 27, "parse_errors": 0, "sexp": "(source_file (property_declaration (variable_declaration (identifier)) (number_literal)) (line_comment) (property_declaration (variable_declaration (identifier)) (string_literal (string_content))) (function_declaration name: (identifier) (function_value_parameters) (function_body (block))))"}
{"case": "invalid_utf8", "nodes": [[0, "source_file", true, 0, 40, [0, 0], [3, 0], ""], [1, "property_declaration", true, 0, 9, [0, 0], [0, 9], ""], [2, "val", false, 0, 3, [0, 0], [0, 3], ""], [2, "variable_declaration", true, 4, 5, [0, 4], [0, 5], ""], [3, "identifier", true, 4, 5, [0, 4], [0, 5], ""], [2, "=", false, 6, 7, [0, 6], [0, 7], ""], [2, "number_literal", true, 8, 9, [0, 8], [0, 9], ""], [1, "line_comment", true, 10, 15, [0, 10], [0, 15], ""], [1, "property_declaration", true, 16, 28, [1, 0], [1, 12], ""], [2, "val", false, 16, 19, [1, 0], [1, 3], ""], [2, "variable_declaration", true, 20, 21, [1, 4], [1, 5], ""], [3, "identifier", true, 20, 21, [1, 4], [1, 5], ""], [2, "=", false, 22, 23, [1, 6], [1, 7], ""], [2, "string_literal", true, 24, 28, [1, 8], [1, 12], ""], [3, "\"", false, 24, 25, [1, 8], [1, 9], ""], [3, "string_content", true, 25, 27, [1, 9], [1, 11], ""], [3, "\"", false, 27, 28, [1, 11], [1, 12], ""], [1, "function_declaration", true, 29, 39, [2, 0], [2, 10], ""], [2, "fun", false, 29, 32, [2, 0], [2, 3], ""], [2, "identifier", true, 33, 34, [2, 4], [2, 5], ""], [2, "function_value_parameters", true, 34, 36, [2, 5], [2, 7], ""], [3, "(", false, 34, 35, [2, 5], [2, 6], ""], [3, ")", false, 35, 36, [2, 6], [2, 7], ""], [2, "function_body", true, 37, 39, [2, 8], [2, 10], ""], [3, "block", true, 37, 39, [2, 8], [2, 10], ""], [4, "{", false, 37, 38, [2, 8], [2, 9], ""], [4, "}", false, 38, 39, [2, 9], [2, 10], ""]]}
{"bytes": 19, "case": "nul_byte", "has_error": false, "node_count": 7, "parse_errors": 0, "sexp": "(source_file (property_declaration (variable_declaration (identifier)) (number_literal)))"}
{"case": "nul_byte", "nodes": [[0, "source_file", true, 0, 19, [0, 0], [2, 0], ""], [1, "property_declaration", true, 0, 9, [0, 0], [0, 9], ""], [2, "val", false, 0, 3, [0, 0], [0, 3], ""], [2, "variable_declaration", true, 4, 5, [0, 4], [0, 5], ""], [3, "identifier", true, 4, 5, [0, 4], [0, 5], ""], [2, "=", false, 6, 7, [0, 6], [0, 7], ""], [2, "number_literal", true, 8, 9, [0, 8], [0, 9], ""]]}
"#;
