//! Probe tests of the facade `codewiki::deps::ts_scala` (the Python package `tree_sitter_scala`
//! 0.23.4). Each test is one probe recorded on the Python package `tree-sitter-scala`, translated to the facade's
//! API (with the `ts` facade to parse); its expected value is the probe's output recorded on the real
//! library (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_scala;
use serde_json::{json, Value};

fn kind_id(language: &Language, kind: &str, named: bool) -> Value {
    let id = language.id_for_node_kind(kind, named);
    if id == 0 {
        Value::Null
    } else {
        json!(id)
    }
}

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

/// Every node, parents first, children in order: kind, named or not, place, marks, its field in the parent.
fn walk_rows(language: &Language, root: Node<'_>) -> Vec<Value> {
    visits(language, root)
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
                flags(&n),
                v.field
            ])
        })
        .collect()
}

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: &[&str] = &[
    "compilation_unit",
    "class_definition",
    "trait_definition",
    "object_definition",
    "package_object",
    "enum_definition",
    "function_definition",
    "function_declaration",
    "class_parameter",
    "class_parameters",
    "parameter",
    "parameters",
    "val_definition",
    "var_definition",
    "instance_expression",
    "call_expression",
    "field_expression",
    "identifier",
    "type_identifier",
    "generic_type",
    "stable_identifier",
    "block",
    "block_comment",
    "comment",
    "indented_block",
    "template_body",
    "extends_clause",
    "stable_type_identifier",
    "val_declaration",
    "var_declaration",
    "given_definition",
    "extension_definition",
    "enum_case_definitions",
    "operator_identifier",
    "ERROR",
    "no_such_kind",
];
const P1_ANONYMOUS: &[&str] = &[
    "class",
    "trait",
    "object",
    "enum",
    "def",
    "val",
    "var",
    "extends",
    "with",
    "new",
    "case",
    "this",
    "no_such_token",
];
const P1_FIELDS: &[&str] = &[
    "name",
    "extend",
    "parameters",
    "class_parameters",
    "body",
    "type",
    "pattern",
    "value",
    "function",
    "field",
    "return_type",
    "arguments",
    "no_such_field",
];

#[test]
fn p1_language() {
    let language = ts_scala::language();
    let mut out = Out::default();
    // module_all, handle_type, handle_is_true and warnings are facts of the Python module (its
    // `__all__`, the PyCapsule handle, no warning): the facade is the one function `language()`. They
    // are printed as recorded; the rest is read from the facade's grammar.
    out.json(&json!({
        "module_all": ["HIGHLIGHTS_QUERY", "LOCALS_QUERY", "language"],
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

    let (first, second) = (ts_scala::language(), ts_scala::language());
    let source = b"class Curried {\n  def add(x: Int)(y: Int): Int = x + y\n}\n";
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

// --- p2_parse_scala.py --------------------------------------------------------------------------

const P2_CASES: &[(&str, &str)] = &[
    ("test_sample", "package pipeline\n\n/** Base contract for buffers that can be flushed. */\ntrait Flushable {\n  def flush(): Unit\n}\n\n/** Structured logger used by buffers. */\nclass Logger {\n  def warn(message: String): Unit = ()\n}\n\n/** Buffers events before flushing them downstream. */\nclass Buffer(capacity: Int, logger: Logger) extends BaseBuffer with Flushable {\n\n  def push(item: Int): Unit = {\n    validate(item)\n    logger.warn(\"pushed\")\n    ExternalService.ping()\n  }\n\n  def validate(item: Int): Unit = {\n    require(item >= 0)\n  }\n\n  def flush(): Unit = {\n    println(\"flushing\")\n  }\n}\n\n/** Companion object for Buffer. */\nobject Buffer {\n  def apply(capacity: Int): Buffer = new Buffer(capacity, new Logger())\n}\n\ndef standaloneHelper(value: Int): Int = value + 1\n"),
    ("test_scala3_sample", "package shapes\n\nenum Color:\n  case Red, Green, Blue\n\ntrait Shape:\n  def area: Double\n\ncase class Circle(radius: Double) extends Shape:\n  def area: Double = Math.PI * radius * radius\n"),
    ("test_curried", "class Curried {\n  def add(x: Int)(y: Int): Int = x + y\n}\n"),
    ("test_parameterized_trait", "class Logger {\n  def warn(message: String): Unit = ()\n}\n\ntrait Parameterized(logger: Logger) {\n  def use(): Unit = logger.warn(\"x\")\n}\n"),
    ("test_worker", "class Worker {\n  def run(param: Unknown): Unit = {\n    doWork()\n    param.process()\n    val x = compute()\n    x.finish()\n  }\n}\n"),
    ("test_script_sc", "object Hello {\n  def greet(): String = \"hi\"\n}\n"),
    ("test_base_buffer", "package pipeline\n\nclass BaseBuffer {\n  def flush(): Unit = ()\n}\n"),
    ("type_kinds", "package com.example.shapes\n\nimport scala.collection.mutable\nimport java.util.{List => JList, _}\nimport com.example.util.*\n\nclass Plain\nabstract class Shape(val id: Long) { def area: Double }\nfinal class Sealed private (x: Int)\nsealed trait Event\nsealed abstract class Result[+A]\ncase class Point(x: Double, y: Double)\ncase object Origin extends Point(0, 0)\ntrait Drawable { def draw(): Unit }\nobject Registry { val items = mutable.ListBuffer[Shape]() }\npackage object util { def helper(): Unit = () }\nimplicit class RichInt(val n: Int) extends AnyVal { def twice: Int = n * 2 }\nprivate[shapes] class Hidden\nclass Box[T <: Shape, +U](val v: T)(implicit ord: Ordering[T])\nenum Color { case Red, Green }\nenum Planet(mass: Double) extends Body { case Earth extends Planet(5.9) }\nopaque type Meters = Double\ntype Handler = Event => Unit\n"),
    ("inheritance", "class Circle(r: Double) extends Shape(1L) with Drawable with Comparable[Circle]\nclass Impl extends com.example.Base with java.io.Serializable\nclass Qualified extends pkg.Outer.Inner[Int]\nclass Generic[T] extends Container[T] with Map[String, T]\nobject Singleton extends Service[String](new Repo()) with Runnable\ntrait Child extends Parent with Other[Int]\ntrait Mixed extends A, B, C\nclass Early extends { val x = 1 } with Base\nclass Structural extends Base { self: Dep => }\ncase class Leaf(v: Int) extends Tree derives Eq, Show\nclass Anon { val r = new Runnable with Marker { def run(): Unit = go() } }\nobject Prim extends App\nclass P extends AnyRef with Serializable with Product\n"),
    ("members", "class Outer(private val repo: Repository, name: Option[String], var count: Int = 0)(implicit ec: Context) {\n  val logger: Logger = new Logger(\"outer\")\n  private var cache: Cache = null\n  lazy val engine: Engine = new Engine(repo)\n  val inferred = new Builder()\n  val generic: List[Item] = Nil\n  val qualified: pkg.Deep.Thing = null\n  val (a, b) = pair()\n  var x, y: Coord = origin\n  val fn: Int => Res = null\n  val tuple: (A, B) = null\n  val declared: Decl\n  var declaredVar: DeclVar\n  protected[this] val scoped: Scoped = null\n\n  def this(repo: Repository) = this(repo, None)\n  def this() = { this(new Repository()); setup() }\n\n  def load(id: Long): Option[Item] = repo.find(id)\n  def refresh(): Unit = { cache = new Cache(); cache.clear() }\n  override def toString: String = s\"Outer($count)\"\n  private def wrap[T](item: T): Box[T] = new Box(item)\n  def +(other: Outer): Outer = new Outer(repo)\n  def `with spaces`(): Int = 1\n  def abstractOne(x: Int): Unit\n  def proc() { legacy() }\n  def byName(f: => Thunk, rest: Item*): Unit = f\n  def implicitly2(a: A)(implicit b: B, c: C): Unit = ()\n  def using3(a: A)(using b: B): Unit = ()\n\n  class Inner { def peek(): Int = count }\n  object Helper { def help(): Unit = () }\n  trait Listener { def onEvent(e: Event): Unit }\n  case class Rec(v: Value)\n}\nobject Outer {\n  def apply(): Outer = new Outer()\n  def unapply(o: Outer): Option[Int] = Some(o.count)\n}\n"),
    ("calls", "class Caller(svc: Service, log: Logger) {\n  val helper: Helper = new Helper()\n  var field: FieldType = _\n  def run(req: Request, opt: Options)(extra: Extra): Unit = {\n    val local: Worker = new Worker()\n    val made = new Builder()\n    val madeGeneric = new Pool[Conn]()\n    val madeQualified = new pkg.Tool()\n    val plain = build()\n    helper.help()\n    svc.call(req)\n    log.info(\"x\")\n    extra.more()\n    field.touch()\n    req.body.read()\n    local.work()\n    made.build().send()\n    madeGeneric.take()\n    madeQualified.use()\n    plain.go()\n    later.push(1)\n    val later: Queue = null\n    Registry.register(this)\n    Caller.make()\n    this.run(req, opt)(extra)\n    this.missing()\n    super.toString()\n    unknown.thing()\n    println(\"done\")\n    Foo(1)\n    foo(1)\n    run2 { nested() }\n    List(1, 2).map(_ * 2).foreach(emit)\n    items.map(i => convert(i)).filter(_.ok).customOp()\n    String.valueOf(1)\n    Option(x).getOrElse(y)\n    a.b.c.d()\n    svc.asInstanceOf[Other].go()\n    items(0).use()\n    generic[Int](1)\n    obj.generic[Int](2)\n    curried(1)(2)\n    obj call arg\n    obj.prop\n    noParens\n    if (c) { deep.inner() } else { for (i <- 1 to 3) { loop.step(i) } }\n    x match { case Some(v) => v.handle() case _ => fallback() }\n    try { risky() } catch { case e: IOException => e.report() } finally { cleanup() }\n    new Thread(() => work()).start()\n    new Anon { def f(): Unit = inside() }\n  }\n  val init: Init = Init.create(Dep())\n  private val computed = compute(helper)\n}\nobject Caller { def make(): Caller = new Caller(new Service(), null) }\nval topLevel = Factory.create()\ndef free(p: Param): Unit = { p.go(); new Thing().start(); helperFn() }\ndef helperFn(): Unit = ()\n"),
    ("comments", "// line comment before a class\nclass First\n\n/** Scaladoc of the\n  * second class. */\nclass Second {\n  // before a method\n  def a(): Unit = ()\n  /* block */ def b(): Unit = ()\n  def c(): Unit = () // trailing\n  def d(): Unit = ()\n}\n\n/* outer /* nested */ still a comment */\n@deprecated(\"old\", \"1.0\")\ndef annotated(): Unit = ()\n\n// first\n\n// second, after a blank line\ndef spaced(): Unit = ()\n\n/** doc */\n@main def entry(args: String*): Unit = ()\n/** doc of a case class */\nfinal case class Third(x: Int)\n#!/usr/bin/env scala\n//> using scala 3\nclass Fourth\n"),
    ("scala3_indentation", "package app\n\nimport scala.util.*\n\nobject Main:\n  val greeting: Greeter = Greeter()\n  def run(s: Service, n: Int): Unit =\n    val r = s.call()\n    val w: Worker = Worker()\n    w.work()\n    if n > 0 then\n      s.again(n - 1)\n    else\n      stop()\n    for i <- 1 to n do step(i)\n    r match\n      case Ok(v) => v.done()\n      case _ => ()\n  end run\n\n  def braces(s: Service): Unit = {\n    val w: Worker = new Worker\n    w.work()\n  }\nend Main\n\nclass Service(using log: Logger) extends Base, Mixin:\n  def call(): Result = Result.make()\n  def again(n: Int): Unit = log.info(s\"again $n ${n.toString}\")\n\ntrait Mixin:\n  def mix: Unit\n\nenum Shape(val sides: Int) extends Figure:\n  case Tri extends Shape(3)\n  case Sq extends Shape(4)\n  def describe: String = sides.toString\n\nextension (s: String)\n  def shout: String = s.toUpperCase + \"!\"\n\ngiven intOrd: Ordering[Int] with\n  def compare(a: Int, b: Int): Int = a - b\n\ngiven Conversion[Int, Meters] = Meters(_)\n\ndef top(x: Int)(using c: Ctx): Int =\n  helper(x)\n\ninline def inl(inline v: Int): Int = v\ntransparent inline def ti: Any = 1\ntype Elem[X] = X match\n  case String => Char\nexport Main.run\n"),
    ("scanner_strings_and_lines", "val a = \"plain\"\nval b = s\"tpl $name and ${user.name()} and $$escaped\"\nval c = \"\"\"raw \"quotes\" and\n  lines\"\"\"\nval d = f\"$x%2.2f ${y}%s\"\nval e = raw\"a\\nb\"\nval f = s\"\"\"multi ${call()}\n  |margin\"\"\".stripMargin\nval g = 'c'; val h = '\\n'; val i = '\\u0041'\nval j = 1_000L + 0x1F + 1.5e3f + 2.0d\nval k = a\n  .trim()\n  .length\nval l = b +\n  c\ndef m() = a; def n() = b\nval o = List(1,\n  2)\nval p = 'sym\nval q = <xml attr=\"1\">{inner()}</xml>\nval r = if (a) b else c\nval t = x: @unchecked\n"),
    ("kinds_scala_py_does_not_match", "class K(dep: pkg.Dep, f: A => B, o: Option[Inner.Type]) {\n  val t: outer.Inner = null\n  val u: Outer#Proj = null\n  val v: A with B = null\n  val w: A | B = null\n  val s: this.type = this\n  def one(p: Dep) = p.go()\n  def two(p: Dep): Unit = p.go()\n  def three(p: Dep): Unit = { { val q: Late = null; q.use() } }\n  def four(p: => ByName): Unit = p.go()\n  def five(p: Rep*): Unit = p.go()\n  def six(): Unit = { val z = new pkg.Qual(); z.use() }\n  def seven(): Unit = { val (m, n) = pair; m.use() }\n  def eight(): Unit = this.one(null)\n  def nine(): Unit = super.one(null)\n  def ten(): Unit = K.this.one(null)\n}\n"),
    ("unclosed", "package a\nclass B { def f(): Unit = { g(); \n"),
    ("unclosed_string", "class S {\n  val t = \"open\n  def f(): Unit = ()\n}\n"),
    ("stray_tokens", "val a = 1 @@ val b = 2 $ }\nclass { ;\ndef (x: ) = \n"),
    ("type_without_name", "class extends Base { def f(): Unit = () }\nobject { def g(): Unit = () }\ndef (): Unit = ()\n"),
    ("broken_scala3_indent", "object M:\n    def a =\n  b()\n      def c = 1\n class D:\n"),
    ("empty", ""),
    ("blank", " \n\t\n"),
    ("only_comment", "// nothing else"),
    ("crlf", "class A {\r\n  def f(): Unit = ()\r\n  val x: Foo = new Foo()\r\n}\r\nobject B:\r\n  def g() = A().f()\r\n"),
    ("cr_only", "class A {\r  def f(): Unit = ()\r}\r"),
    ("tabs_indent", "object T:\n\tdef a(): Unit =\n\t\tb()\n\tdef c = 1\n"),
    ("bom_and_non_ascii", "\u{feff}// h\u{e9}llo \u{4e16}\u{754c}\nclass Caf\u{e9}(val \u{fc}: \u{dc}ber) { def gr\u{fc}\u{df}e() = \"\u{e4}\" }\ndef \u{4e16}\u{754c}() = new Caf\u{e9}(new \u{dc}ber())\n"),
    ("java_not_scala", "public class Main {\n    public static void main(String[] args) { System.out.println(1); }\n}\n"),
    ("sbt_build", "name := \"demo\"\nscalaVersion := \"3.3.1\"\nlibraryDependencies += \"org.x\" %% \"y\" % \"1.0\"\nlazy val root = (project in file(\".\")).settings(name := \"r\")\n"),
];
const P2_RAW_CASES: &[(&str, &[u8])] = &[
    (
        "invalid_utf8",
        b"val a = 1 // \xff\xfe\nval s = \"\xc3(\"\ndef f(): Unit = ()\n",
    ),
    ("nul_byte", b"val a = 1\x00\nclass B\n"),
];

#[test]
fn p2_parse_scala() {
    let language = ts_scala::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut all: Vec<(&str, &[u8])> = P2_CASES.iter().map(|(n, s)| (*n, s.as_bytes())).collect();
    all.extend(P2_RAW_CASES.iter().copied());
    let mut out = Out::default();
    for (name, source) in all {
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        let nodes = walk_rows(&language, root);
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
    assert_recorded("p2_parse_scala.py", &out, REC_P2_PARSE_SCALA);
}

// --- p3_broken_recovery.py ----------------------------------------------------------------------

const P3_CASES: &[(&str, &str)] = &[
    ("class_two_names", "class Wrong Right&"),
    ("def_two_names", "def first. >second."),
    ("stray_bracket", "[p*/s"),
    (
        "class_two_names_with_body",
        "class Wrong Right& {\n  def m(): Unit = go()\n}\n",
    ),
    (
        "def_two_names_in_object",
        "object O {\n  def first. >second.\n  def ok(): Unit = ()\n}\n",
    ),
    (
        "trait_and_object_two_names",
        "trait Wrong Right&\nobject Wrong Right&\n",
    ),
];

const DEFINITIONS: [&str; 7] = [
    "class_definition",
    "trait_definition",
    "object_definition",
    "package_object",
    "enum_definition",
    "function_definition",
    "function_declaration",
];

/// What scala.py reads of each definition: its kind, the text of its `name` field, its rows.
fn definitions(root: Node<'_>) -> Vec<Value> {
    walk(root)
        .into_iter()
        .map(|(n, _)| n)
        .filter(|n| DEFINITIONS.contains(&n.kind()))
        .map(|n| {
            json!([
                n.kind(),
                n.child_by_field_name("name").map(|m| text(&m)),
                n.start_point().row + 1,
                n.end_point().row + 1
            ])
        })
        .collect()
}

#[test]
fn p3_broken_recovery() {
    let language = ts_scala::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, src) in P3_CASES {
        let tree = parser.parse(src.as_bytes()).expect("parse");
        let root = tree.root_node();
        out.json(&json!({
            "case": name,
            "source": src,
            "has_error": root.has_error(),
            "definitions": definitions(root),
            "sexp": sexp(&language, root),
            "nodes": walk_rows(&language, root),
        }));
    }
    assert_recorded("p3_broken_recovery.py", &out, REC_P3_BROKEN_RECOVERY);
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
        // An ERROR leaf of the lexer (no child at all: `has_error` is false on it) shows as UNEXPECTED;
        // an ERROR whose children are all hidden has `has_error` and shows as `(ERROR)`.
        if node.is_error()
            && children.is_empty()
            && !node.has_error()
            && node.end_byte() > node.start_byte()
        {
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
    py_dumps_ex(value, sort, true)
}

/// `json.dumps(value, sort_keys=sort, ensure_ascii=ascii)`.
fn py_dumps_ex(value: &Value, sort: bool, ascii: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, value, sort, ascii, false);
    out
}

/// `json.dumps(value, ensure_ascii=True, separators=(",", ":"))`.
#[allow(dead_code)]
fn py_dumps_compact(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, false, true, true);
    out
}

/// `json.dumps(value, sort_keys=True)`.
fn dumps(value: &Value) -> String {
    py_dumps(value, true)
}

fn write_value(out: &mut String, value: &Value, sort: bool, ascii: bool, compact: bool) {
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
        Value::String(s) => write_str(out, s, ascii),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(if compact { "," } else { ", " });
                }
                write_value(out, item, sort, ascii, compact);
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
                    out.push_str(if compact { "," } else { ", " });
                }
                write_str(out, key, ascii);
                out.push_str(if compact { ":" } else { ": " });
                write_value(out, &map[key.as_str()], sort, ascii, compact);
            }
            out.push('}');
        }
    }
}

fn write_str(out: &mut String, s: &str, ascii: bool) {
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
            c if (c as u32) < 0x20 || (ascii && (c as u32) > 0x7e) => {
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
    /// `print(json.dumps(value, sort_keys=sort, ensure_ascii=False))`.
    #[allow(dead_code)]
    fn json_unicode(&mut self, value: &Value, sort: bool) {
        let line = py_dumps_ex(value, sort, false);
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
const REC_P1_LANGUAGE: &str = r##"{"abi_version": 14, "field_count": 32, "handle_is_true": true, "handle_type": "PyCapsule", "module_all": ["HIGHLIGHTS_QUERY", "LOCALS_QUERY", "language"], "name": null, "node_kind_count": 344, "parse_state_count": 19568, "warnings": []}
{"id": 109, "kind": "compilation_unit", "named": true}
{"id": 131, "kind": "class_definition", "named": true}
{"id": 135, "kind": "trait_definition", "named": true}
{"id": 129, "kind": "object_definition", "named": true}
{"id": 120, "kind": "package_object", "named": true}
{"id": 111, "kind": "enum_definition", "named": true}
{"id": 165, "kind": "function_definition", "named": true}
{"id": 166, "kind": "function_declaration", "named": true}
{"id": 190, "kind": "class_parameter", "named": true}
{"id": 187, "kind": "class_parameters", "named": true}
{"id": 191, "kind": "parameter", "named": true}
{"id": 188, "kind": "parameters", "named": true}
{"id": 157, "kind": "val_definition", "named": true}
{"id": 161, "kind": "var_definition", "named": true}
{"id": 255, "kind": "instance_expression", "named": true}
{"id": 252, "kind": "call_expression", "named": true}
{"id": 254, "kind": "field_expression", "named": true}
{"id": 269, "kind": "identifier", "named": true}
{"id": 343, "kind": "type_identifier", "named": true}
{"id": 213, "kind": "generic_type", "named": true}
{"id": 212, "kind": "stable_identifier", "named": true}
{"id": 195, "kind": "block", "named": true}
{"id": 295, "kind": "block_comment", "named": true}
{"id": 293, "kind": "comment", "named": true}
{"id": 196, "kind": "indented_block", "named": true}
{"id": 146, "kind": "template_body", "named": true}
{"id": 185, "kind": "extends_clause", "named": true}
{"id": 211, "kind": "stable_type_identifier", "named": true}
{"id": 158, "kind": "val_declaration", "named": true}
{"id": 160, "kind": "var_declaration", "named": true}
{"id": 171, "kind": "given_definition", "named": true}
{"id": 170, "kind": "extension_definition", "named": true}
{"id": 114, "kind": "enum_case_definitions", "named": true}
{"id": 77, "kind": "operator_identifier", "named": true}
{"id": 65535, "kind": "ERROR", "named": true}
{"id": null, "kind": "no_such_kind", "named": true}
{"id": 18, "kind": "class", "named": false}
{"id": 19, "kind": "trait", "named": false}
{"id": 10, "kind": "object", "named": false}
{"id": 2, "kind": "enum", "named": false}
{"id": 41, "kind": "def", "named": false}
{"id": 36, "kind": "val", "named": false}
{"id": 39, "kind": "var", "named": false}
{"id": 56, "kind": "extends", "named": false}
{"id": 43, "kind": "with", "named": false}
{"id": 33, "kind": "new", "named": false}
{"id": 6, "kind": "case", "named": false}
{"id": 34, "kind": "this", "named": false}
{"id": null, "kind": "no_such_token", "named": false}
{"field": "name", "id": 20}
{"field": "extend", "id": 13}
{"field": "parameters", "id": 23}
{"field": "class_parameters", "id": 7}
{"field": "body", "id": 5}
{"field": "type", "id": 29}
{"field": "pattern", "id": 25}
{"field": "value", "id": 32}
{"field": "function", "id": 16}
{"field": "field", "id": 15}
{"field": "return_type", "id": 26}
{"field": "arguments", "id": 3}
{"field": "no_such_field", "id": null}
{"all_kinds": [[0, "end", false, false], [1, "_alpha_identifier", false, false], [2, "enum", false, true], [3, ":", false, true], [4, "{", false, true], [5, "}", false, true], [6, "case", false, true], [7, ",", false, true], [8, "package", false, true], [9, ".", false, true], [10, "object", false, true], [11, "import", false, true], [12, "export", false, true], [13, "*", false, true], [14, "_", false, true], [15, "given", false, true], [16, "=>", false, true], [17, "as", false, true], [18, "class", false, true], [19, "trait", false, true], [20, "[", false, true], [21, "]", false, true], [22, "+", false, true], [23, "-", false, true], [24, "<:", false, true], [25, ">:", false, true], [26, "<%", false, true], [27, "end", false, true], [28, "if", false, true], [29, "while", false, true], [30, "for", false, true], [31, "match", false, true], [32, "try", false, true], [33, "new", false, true], [34, "this", false, true], [35, "extension", false, true], [36, "val", false, true], [37, "@", false, true], [38, "=", false, true], [39, "var", false, true], [40, "type", false, true], [41, "def", false, true], [42, "opaque", false, true], [43, "with", false, true], [44, "abstract", false, true], [45, "final", false, true], [46, "sealed", false, true], [47, "implicit", false, true], [48, "lazy", false, true], [49, "override", false, true], [50, "private", false, true], [51, "protected", false, true], [52, "inline", false, true], [53, "infix", false, true], [54, "open", false, true], [55, "transparent", false, true], [56, "extends", false, true], [57, "derives", false, true], [58, "(", false, true], [59, "using", false, true], [60, ")", false, true], [61, ";", false, true], [62, "#", false, true], [63, "?=>", false, true], [64, "=>>", false, true], [65, "|", false, true], [66, "else", false, true], [67, "then", false, true], [68, "catch", false, true], [69, "finally", false, true], [70, "macro", false, true], [71, "!", false, true], [72, "~", false, true], [73, "$", false, true], [74, "'", false, true], [75, "identifier", true, true], [76, "_backquoted_id", false, false], [77, "operator_identifier", true, true], [78, "integer_literal", true, true], [79, "floating_point_literal", true, true], [80, "true", false, true], [81, "false", false, true], [82, "character_literal", true, true], [83, "\"", false, true], [84, "\"\"\"", false, true], [85, "null_literal", true, true], [86, "return", false, true], [87, "throw", false, true], [88, "do", false, true], [89, "yield", false, true], [90, "<-", false, true], [91, "comment", true, true], [92, "//", false, true], [93, "_comment_text", false, false], [94, ">", false, true], [95, "using_directive_key", true, true], [96, "using_directive_value", true, true], [97, "/*", false, true], [98, "block_comment_token1", false, false], [99, "*/", false, true], [100, "_automatic_semicolon", false, false], [101, "_indent", false, false], [102, "_interpolated_string_middle", false, false], [103, "_interpolated_string_end", false, false], [104, "_interpolated_multiline_string_middle", false, false], [105, "_interpolated_multiline_string_end", false, false], [106, "_outdent", false, false], [107, "_simple_multiline_string", false, false], [108, "_simple_string", false, false], [109, "compilation_unit", true, true], [110, "_top_level_definition", false, false], [111, "enum_definition", true, true], [112, "_enum_block", false, false], [113, "enum_body", true, true], [114, "enum_case_definitions", true, true], [115, "simple_enum_case", true, true], [116, "full_enum_case", true, true], [117, "_full_enum_def", false, false], [118, "package_clause", true, true], [119, "package_identifier", true, true], [120, "package_object", true, true], [121, "import_declaration", true, true], [122, "export_declaration", true, true], [123, "_namespace_expression", false, false], [124, "namespace_wildcard", true, true], [125, "_namespace_given_by_type", false, false], [126, "namespace_selectors", true, true], [127, "arrow_renamed_identifier", true, true], [128, "as_renamed_identifier", true, true], [129, "object_definition", true, true], [130, "_object_definition", false, false], [131, "class_definition", true, true], [132, "_class_definition", false, false], [133, "_definition_body", false, false], [134, "_class_constructor", false, false], [135, "trait_definition", true, true], [136, "type_parameters", true, true], [137, "_variant_type_parameter", false, false], [138, "covariant_type_parameter", true, true], [139, "contravariant_type_parameter", true, true], [140, "_type_parameter", false, false], [141, "upper_bound", true, true], [142, "lower_bound", true, true], [143, "view_bound", true, true], [144, "_context_bounds", false, false], [145, "context_bound", true, true], [146, "template_body", true, true], [147, "_indented_template_body", false, false], [148, "_braced_template_body", false, false], [149, "_braced_template_body1", false, false], [150, "_braced_template_body2", false, false], [151, "with_template_body", true, true], [152, "_extension_template_body", false, false], [153, "_end_marker", false, false], [154, "self_type", true, true], [155, "_self_type_ascription", false, false], [156, "annotation", true, true], [157, "val_definition", true, true], [158, "val_declaration", true, true], [159, "_start_val", false, false], [160, "var_declaration", true, true], [161, "var_definition", true, true], [162, "_start_var", false, false], [163, "type_definition", true, true], [164, "_type_constructor", false, false], [165, "function_definition", true, true], [166, "function_declaration", true, true], [167, "_function_declaration", false, false], [168, "_function_constructor", false, false], [169, "opaque_modifier", true, true], [170, "extension_definition", true, true], [171, "given_definition", true, true], [172, "_given_sig", false, false], [173, "_given_conditional", false, false], [174, "_given_constructor", false, false], [175, "_structural_instance", false, false], [176, "_constructor_application", false, false], [177, "_constructor_applications", false, false], [178, "modifiers", true, true], [179, "access_modifier", true, true], [180, "access_qualifier", true, true], [181, "inline_modifier", true, true], [182, "infix_modifier", true, true], [183, "open_modifier", true, true], [184, "transparent_modifier", true, true], [185, "extends_clause", true, true], [186, "derives_clause", true, true], [187, "class_parameters", true, true], [188, "parameters", true, true], [189, "_using_parameters_clause", false, false], [190, "class_parameter", true, true], [191, "parameter", true, true], [192, "name_and_type", true, true], [193, "_block", false, false], [194, "_indentable_expression", false, false], [195, "block", true, true], [196, "indented_block", true, true], [197, "indented_cases", true, true], [198, "_indented_type_cases", false, false], [199, "_type", false, false], [200, "_annotated_type", false, false], [201, "annotated_type", true, true], [202, "_simple_type", false, false], [203, "compound_type", true, true], [204, "_structural_type", false, false], [205, "_refinement", false, false], [206, "_infix_type_choice", false, false], [207, "infix_type", true, true], [208, "tuple_type", true, true], [209, "named_tuple_type", true, true], [210, "singleton_type", true, true], [211, "stable_type_identifier", true, true], [212, "stable_identifier", true, true], [213, "generic_type", true, true], [214, "projected_type", true, true], [215, "match_type", true, true], [216, "type_case_clause", true, true], [217, "function_type", true, true], [218, "_arrow_then_type", false, false], [219, "parameter_types", true, true], [220, "lazy_parameter_type", true, true], [221, "repeated_parameter_type", true, true], [222, "_type_identifier", false, false], [223, "type_lambda", true, true], [224, "case_class_pattern", true, true], [225, "infix_pattern", true, true], [226, "capture_pattern", true, true], [227, "repeat_pattern", true, true], [228, "typed_pattern", true, true], [229, "given_pattern", true, true], [230, "alternative_pattern", true, true], [231, "tuple_pattern", true, true], [232, "named_pattern", true, true], [233, "named_tuple_pattern", true, true], [234, "expression", false, false], [235, "_simple_expression", false, false], [236, "lambda_expression", true, true], [237, "if_expression", true, true], [238, "_if_condition", false, false], [239, "match_expression", true, true], [240, "try_expression", true, true], [241, "catch_clause", true, true], [242, "_expr_case_clause", false, false], [243, "finally_clause", true, true], [244, "binding", true, true], [245, "bindings", true, true], [246, "case_block", true, true], [247, "case_clause", true, true], [248, "_case_pattern", false, false], [249, "guard", true, true], [250, "assignment_expression", true, true], [251, "generic_function", true, true], [252, "call_expression", true, true], [253, "colon_argument", true, true], [254, "field_expression", true, true], [255, "instance_expression", true, true], [256, "ascription_expression", true, true], [257, "infix_expression", true, true], [258, "postfix_expression", true, true], [259, "_postfix_expression_choice", false, false], [260, "macro_body", true, true], [261, "prefix_expression", true, true], [262, "tuple_expression", true, true], [263, "parenthesized_expression", true, true], [264, "type_arguments", true, true], [265, "arguments", true, true], [266, "_exprs_in_parens", false, false], [267, "splice_expression", true, true], [268, "quote_expression", true, true], [269, "identifier", true, true], [270, "_soft_identifier", false, false], [271, "identifiers", true, true], [272, "wildcard", true, true], [273, "_non_null_literal", false, false], [274, "literal_type", true, true], [275, "boolean_literal", true, true], [276, "interpolated_string_expression", true, true], [277, "_interpolated_string_start", false, false], [278, "_interpolated_multiline_string_start", false, false], [279, "_dollar_escape", false, false], [280, "_aliased_interpolation_identifier", false, false], [281, "interpolation", true, true], [282, "interpolated_string", true, true], [283, "string", true, true], [284, "unit", true, true], [285, "return_expression", true, true], [286, "throw_expression", true, true], [287, "while_expression", true, true], [288, "do_while_expression", true, true], [289, "for_expression", true, true], [290, "enumerators", true, true], [291, "enumerator", true, true], [292, "_shebang", false, false], [293, "comment", true, true], [294, "using_directive", true, true], [295, "block_comment", true, true], [296, "compilation_unit_repeat1", false, false], [297, "enum_definition_repeat1", false, false], [298, "_enum_block_repeat1", false, false], [299, "enum_case_definitions_repeat1", false, false], [300, "_full_enum_def_repeat1", false, false], [301, "package_identifier_repeat1", false, false], [302, "import_declaration_repeat1", false, false], [303, "namespace_selectors_repeat1", false, false], [304, "_class_constructor_repeat1", false, false], [305, "type_parameters_repeat1", false, false], [306, "_type_parameter_repeat1", false, false], [307, "_context_bounds_repeat1", false, false], [308, "_context_bounds_repeat2", false, false], [309, "annotation_repeat1", false, false], [310, "val_declaration_repeat1", false, false], [311, "_function_constructor_repeat1", false, false], [312, "extension_definition_repeat1", false, false], [313, "given_definition_repeat1", false, false], [314, "_given_constructor_repeat1", false, false], [315, "_constructor_applications_repeat1", false, false], [316, "_constructor_applications_repeat2", false, false], [317, "modifiers_repeat1", false, false], [318, "derives_clause_repeat1", false, false], [319, "class_parameters_repeat1", false, false], [320, "parameters_repeat1", false, false], [321, "_using_parameters_clause_repeat1", false, false], [322, "_block_repeat1", false, false], [323, "indented_cases_repeat1", false, false], [324, "_indented_type_cases_repeat1", false, false], [325, "compound_type_repeat1", false, false], [326, "tuple_type_repeat1", false, false], [327, "named_tuple_type_repeat1", false, false], [328, "type_lambda_repeat1", false, false], [329, "case_class_pattern_repeat1", false, false], [330, "case_class_pattern_repeat2", false, false], [331, "bindings_repeat1", false, false], [332, "tuple_expression_repeat1", false, false], [333, "identifiers_repeat1", false, false], [334, "interpolated_string_repeat1", false, false], [335, "interpolated_string_repeat2", false, false], [336, "enumerators_repeat1", false, false], [337, "enumerator_repeat1", false, false], [338, "block_comment_repeat1", false, false], [339, "_end_ident", false, true], [340, "given_conditional", true, true], [341, "refinement", true, true], [342, "structural_type", true, true], [343, "type_identifier", true, true]]}
{"all_fields": [[1, "alias"], [2, "alternative"], [3, "arguments"], [4, "base"], [5, "body"], [6, "bound"], [7, "class_parameters"], [8, "condition"], [9, "consequence"], [10, "default_value"], [11, "derive"], [12, "enumerators"], [13, "extend"], [14, "extra"], [15, "field"], [16, "function"], [17, "interpolator"], [18, "lambda_start"], [19, "left"], [20, "name"], [21, "operator"], [22, "parameter_types"], [23, "parameters"], [24, "path"], [25, "pattern"], [26, "return_type"], [27, "right"], [28, "selector"], [29, "type"], [30, "type_arguments"], [31, "type_parameters"], [32, "value"]]}
{"same_tree": true, "tree": "(compilation_unit (class_definition name: (identifier) body: (template_body (function_definition name: (identifier) parameters: (parameters (parameter name: (identifier) type: (type_identifier))) parameters: (parameters (parameter name: (identifier) type: (type_identifier))) return_type: (type_identifier) body: (infix_expression left: (identifier) operator: (operator_identifier) right: (identifier))))))", "two_calls_equal": true}
"##;

/// The recorded stdout of `p2_parse_scala.py` (the last 20000 characters at most).
const REC_P2_PARSE_SCALA: &str = r#"4, "identifier", true, 17, 18, [1, 6], [1, 7], "", "name"], [4, "parameters", true, 18, 20, [1, 7], [1, 9], "", "parameters"], [5, "(", false, 18, 19, [1, 7], [1, 8], "", null], [5, ")", false, 19, 20, [1, 8], [1, 9], "", null], [4, ":", false, 20, 21, [1, 9], [1, 10], "", null], [4, "type_identifier", true, 22, 26, [1, 11], [1, 15], "", "return_type"], [4, "=", false, 27, 28, [1, 16], [1, 17], "", null], [4, "unit", true, 29, 31, [1, 18], [1, 20], "", "body"], [5, "(", false, 29, 30, [1, 18], [1, 19], "", null], [5, ")", false, 30, 31, [1, 19], [1, 20], "", null], [3, "val_definition", true, 35, 57, [2, 2], [2, 24], "", null], [4, "val", false, 35, 38, [2, 2], [2, 5], "", null], [4, "identifier", true, 39, 40, [2, 6], [2, 7], "", "pattern"], [4, ":", false, 40, 41, [2, 7], [2, 8], "", null], [4, "type_identifier", true, 42, 45, [2, 9], [2, 12], "", "type"], [4, "=", false, 46, 47, [2, 13], [2, 14], "", null], [4, "instance_expression", true, 48, 57, [2, 15], [2, 24], "", "value"], [5, "new", false, 48, 51, [2, 15], [2, 18], "", null], [5, "type_identifier", true, 52, 55, [2, 19], [2, 22], "", null], [5, "arguments", true, 55, 57, [2, 22], [2, 24], "", "arguments"], [6, "(", false, 55, 56, [2, 22], [2, 23], "", null], [6, ")", false, 56, 57, [2, 23], [2, 24], "", null], [3, "}", false, 59, 60, [3, 0], [3, 1], "", null], [1, "object_definition", true, 62, 94, [4, 0], [6, 0], "", null], [2, "object", false, 62, 68, [4, 0], [4, 6], "", null], [2, "identifier", true, 69, 70, [4, 7], [4, 8], "", "name"], [2, "template_body", true, 70, 94, [4, 8], [6, 0], "", "body"], [3, ":", false, 70, 71, [4, 8], [4, 9], "", null], [3, "function_definition", true, 75, 92, [5, 2], [5, 19], "", null], [4, "def", false, 75, 78, [5, 2], [5, 5], "", null], [4, "identifier", true, 79, 80, [5, 6], [5, 7], "", "name"], [4, "parameters", true, 80, 82, [5, 7], [5, 9], "", "parameters"], [5, "(", false, 80, 81, [5, 7], [5, 8], "", null], [5, ")", false, 81, 82, [5, 8], [5, 9], "", null], [4, "=", false, 83, 84, [5, 10], [5, 11], "", null], [4, "call_expression", true, 85, 92, [5, 12], [5, 19], "", "body"], [5, "field_expression", true, 85, 90, [5, 12], [5, 17], "", "function"], [6, "call_expression", true, 85, 88, [5, 12], [5, 15], "", "value"], [7, "identifier", true, 85, 86, [5, 12], [5, 13], "", "function"], [7, "arguments", true, 86, 88, [5, 13], [5, 15], "", "arguments"], [8, "(", false, 86, 87, [5, 13], [5, 14], "", null], [8, ")", false, 87, 88, [5, 14], [5, 15], "", null], [6, ".", false, 88, 89, [5, 15], [5, 16], "", null], [6, "identifier", true, 89, 90, [5, 16], [5, 17], "", "field"], [5, "arguments", true, 90, 92, [5, 17], [5, 19], "", "arguments"], [6, "(", false, 90, 91, [5, 17], [5, 18], "", null], [6, ")", false, 91, 92, [5, 18], [5, 19], "", null]]}
{"bytes": 33, "case": "cr_only", "has_error": false, "node_count": 19, "parse_errors": 0, "sexp": "(compilation_unit (class_definition name: (identifier) body: (template_body (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (unit)))))"}
{"case": "cr_only", "nodes": [[0, "compilation_unit", true, 0, 33, [0, 0], [0, 33], "", null], [1, "class_definition", true, 0, 32, [0, 0], [0, 32], "", null], [2, "class", false, 0, 5, [0, 0], [0, 5], "", null], [2, "identifier", true, 6, 7, [0, 6], [0, 7], "", "name"], [2, "template_body", true, 8, 32, [0, 8], [0, 32], "", "body"], [3, "{", false, 8, 9, [0, 8], [0, 9], "", null], [3, "function_definition", true, 12, 30, [0, 12], [0, 30], "", null], [4, "def", false, 12, 15, [0, 12], [0, 15], "", null], [4, "identifier", true, 16, 17, [0, 16], [0, 17], "", "name"], [4, "parameters", true, 17, 19, [0, 17], [0, 19], "", "parameters"], [5, "(", false, 17, 18, [0, 17], [0, 18], "", null], [5, ")", false, 18, 19, [0, 18], [0, 19], "", null], [4, ":", false, 19, 20, [0, 19], [0, 20], "", null], [4, "type_identifier", true, 21, 25, [0, 21], [0, 25], "", "return_type"], [4, "=", false, 26, 27, [0, 26], [0, 27], "", null], [4, "unit", true, 28, 30, [0, 28], [0, 30], "", "body"], [5, "(", false, 28, 29, [0, 28], [0, 29], "", null], [5, ")", false, 29, 30, [0, 29], [0, 30], "", null], [3, "}", false, 31, 32, [0, 31], [0, 32], "", null]]}
{"bytes": 44, "case": "tabs_indent", "has_error": false, "node_count": 26, "parse_errors": 0, "sexp": "(compilation_unit (object_definition name: (identifier) body: (template_body (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (indented_block (call_expression function: (identifier) arguments: (arguments)))) (function_definition name: (identifier) body: (integer_literal)))))"}
{"case": "tabs_indent", "nodes": [[0, "compilation_unit", true, 0, 44, [0, 0], [4, 0], "", null], [1, "object_definition", true, 0, 44, [0, 0], [4, 0], "", null], [2, "object", false, 0, 6, [0, 0], [0, 6], "", null], [2, "identifier", true, 7, 8, [0, 7], [0, 8], "", "name"], [2, "template_body", true, 8, 44, [0, 8], [4, 0], "", "body"], [3, ":", false, 8, 9, [0, 8], [0, 9], "", null], [3, "function_definition", true, 11, 34, [1, 1], [3, 1], "", null], [4, "def", false, 11, 14, [1, 1], [1, 4], "", null], [4, "identifier", true, 15, 16, [1, 5], [1, 6], "", "name"], [4, "parameters", true, 16, 18, [1, 6], [1, 8], "", "parameters"], [5, "(", false, 16, 17, [1, 6], [1, 7], "", null], [5, ")", false, 17, 18, [1, 7], [1, 8], "", null], [4, ":", false, 18, 19, [1, 8], [1, 9], "", null], [4, "type_identifier", true, 20, 24, [1, 10], [1, 14], "", "return_type"], [4, "=", false, 25, 26, [1, 15], [1, 16], "", null], [4, "indented_block", true, 29, 34, [2, 2], [3, 1], "", "body"], [5, "call_expression", true, 29, 32, [2, 2], [2, 5], "", null], [6, "identifier", true, 29, 30, [2, 2], [2, 3], "", "function"], [6, "arguments", true, 30, 32, [2, 3], [2, 5], "", "arguments"], [7, "(", false, 30, 31, [2, 3], [2, 4], "", null], [7, ")", false, 31, 32, [2, 4], [2, 5], "", null], [3, "function_definition", true, 34, 43, [3, 1], [3, 10], "", null], [4, "def", false, 34, 37, [3, 1], [3, 4], "", null], [4, "identifier", true, 38, 39, [3, 5], [3, 6], "", "name"], [4, "=", false, 40, 41, [3, 7], [3, 8], "", null], [4, "integer_literal", true, 42, 43, [3, 9], [3, 10], "", "body"]]}
{"bytes": 110, "case": "bom_and_non_ascii", "has_error": true, "node_count": 45, "parse_errors": 2, "sexp": "(compilation_unit (comment) (class_definition name: (identifier) class_parameters: (class_parameters (class_parameter name: (identifier) type: (type_identifier))) body: (template_body (function_definition name: (identifier) parameters: (parameters) body: (string)))) (ERROR (UNEXPECTED 19990)) (assignment_expression left: (unit) right: (instance_expression (type_identifier) arguments: (arguments (instance_expression (type_identifier) arguments: (arguments))))))"}
{"case": "bom_and_non_ascii", "nodes": [[0, "compilation_unit", true, 3, 110, [0, 3], [3, 0], "H", null], [1, "comment", true, 3, 19, [0, 3], [0, 19], "", null], [2, "//", false, 3, 5, [0, 3], [0, 5], "", null], [1, "class_definition", true, 20, 71, [1, 0], [1, 51], "", null], [2, "class", false, 20, 25, [1, 0], [1, 5], "", null], [2, "identifier", true, 26, 31, [1, 6], [1, 11], "", "name"], [2, "class_parameters", true, 31, 46, [1, 11], [1, 26], "", "class_parameters"], [3, "(", false, 31, 32, [1, 11], [1, 12], "", null], [3, "class_parameter", true, 32, 45, [1, 12], [1, 25], "", null], [4, "val", false, 32, 35, [1, 12], [1, 15], "", null], [4, "identifier", true, 36, 38, [1, 16], [1, 18], "", "name"], [4, ":", false, 38, 39, [1, 18], [1, 19], "", null], [4, "type_identifier", true, 40, 45, [1, 20], [1, 25], "", "type"], [3, ")", false, 45, 46, [1, 25], [1, 26], "", null], [2, "template_body", true, 47, 71, [1, 27], [1, 51], "", "body"], [3, "{", false, 47, 48, [1, 27], [1, 28], "", null], [3, "function_definition", true, 49, 69, [1, 29], [1, 49], "", null], [4, "def", false, 49, 52, [1, 29], [1, 32], "", null], [4, "identifier", true, 53, 60, [1, 33], [1, 40], "", "name"], [4, "parameters", true, 60, 62, [1, 40], [1, 42], "", "parameters"], [5, "(", false, 60, 61, [1, 40], [1, 41], "", null], [5, ")", false, 61, 62, [1, 41], [1, 42], "", null], [4, "=", false, 63, 64, [1, 43], [1, 44], "", null], [4, "string", true, 65, 69, [1, 45], [1, 49], "", "body"], [3, "}", false, 70, 71, [1, 50], [1, 51], "", null], [1, "ERROR", true, 72, 82, [2, 0], [2, 10], "EH", null], [2, "def", false, 72, 75, [2, 0], [2, 3], "", null], [2, "ERROR", true, 76, 82, [2, 4], [2, 10], "E", null], [1, "assignment_expression", true, 82, 109, [2, 10], [2, 37], "", null], [2, "unit", true, 82, 84, [2, 10], [2, 12], "", "left"], [3, "(", false, 82, 83, [2, 10], [2, 11], "", null], [3, ")", false, 83, 84, [2, 11], [2, 12], "", null], [2, "=", false, 85, 86, [2, 13], [2, 14], "", null], [2, "instance_expression", true, 87, 109, [2, 15], [2, 37], "", "right"], [3, "new", false, 87, 90, [2, 15], [2, 18], "", null], [3, "type_identifier", true, 91, 96, [2, 19], [2, 24], "", null], [3, "arguments", true, 96, 109, [2, 24], [2, 37], "", "arguments"], [4, "(", false, 96, 97, [2, 24], [2, 25], "", null], [4, "instance_expression", true, 97, 108, [2, 25], [2, 36], "", null], [5, "new", false, 97, 100, [2, 25], [2, 28], "", null], [5, "type_identifier", true, 101, 106, [2, 29], [2, 34], "", null], [5, "arguments", true, 106, 108, [2, 34], [2, 36], "", "arguments"], [6, "(", false, 106, 107, [2, 34], [2, 35], "", null], [6, ")", false, 107, 108, [2, 35], [2, 36], "", null], [4, ")", false, 108, 109, [2, 36], [2, 37], "", null]]}
{"bytes": 92, "case": "java_not_scala", "has_error": true, "node_count": 43, "parse_errors": 0, "sexp": "(compilation_unit (infix_expression left: (identifier) operator: (identifier) right: (call_expression function: (identifier) arguments: (block (infix_expression left: (infix_expression left: (identifier) operator: (identifier) right: (identifier)) operator: (identifier) right: (call_expression function: (parenthesized_expression (postfix_expression (generic_function function: (identifier) type_arguments: (type_arguments (type_identifier (MISSING _alpha_identifier)))) (identifier))) arguments: (block (call_expression function: (field_expression value: (field_expression value: (identifier) field: (identifier)) field: (identifier)) arguments: (arguments (integer_literal))))))))))"}
{"case": "java_not_scala", "nodes": [[0, "compilation_unit", true, 0, 92, [0, 0], [3, 0], "H", null], [1, "infix_expression", true, 0, 91, [0, 0], [2, 1], "H", null], [2, "identifier", true, 0, 6, [0, 0], [0, 6], "", "left"], [2, "identifier", true, 7, 12, [0, 7], [0, 12], "", "operator"], [2, "call_expression", true, 13, 91, [0, 13], [2, 1], "H", "right"], [3, "identifier", true, 13, 17, [0, 13], [0, 17], "", "function"], [3, "block", true, 18, 91, [0, 18], [2, 1], "H", "arguments"], [4, "{", false, 18, 19, [0, 18], [0, 19], "", null], [4, "infix_expression", true, 24, 89, [1, 4], [1, 69], "H", null], [5, "infix_expression", true, 24, 42, [1, 4], [1, 22], "", "left"], [6, "identifier", true, 24, 30, [1, 4], [1, 10], "", "left"], [6, "identifier", true, 31, 37, [1, 11], [1, 17], "", "operator"], [6, "identifier", true, 38, 42, [1, 18], [1, 22], "", "right"], [5, "identifier", true, 43, 47, [1, 23], [1, 27], "", "operator"], [5, "call_expression", true, 47, 89, [1, 27], [1, 69], "H", "right"], [6, "parenthesized_expression", true, 47, 62, [1, 27], [1, 42], "H", "function"], [7, "(", false, 47, 48, [1, 27], [1, 28], "", null], [7, "postfix_expression", true, 48, 61, [1, 28], [1, 41], "H", null], [8, "generic_function", true, 48, 56, [1, 28], [1, 36], "H", null], [9, "identifier", true, 48, 54, [1, 28], [1, 34], "", "function"], [9, "type_arguments", true, 54, 56, [1, 34], [1, 36], "H", "type_arguments"], [10, "[", false, 54, 55, [1, 34], [1, 35], "", null], [10, "type_identifier", true, 55, 55, [1, 35], [1, 35], "H", null], [10, "]", false, 55, 56, [1, 35], [1, 36], "", null], [8, "identifier", true, 57, 61, [1, 37], [1, 41], "", null], [7, ")", false, 61, 62, [1, 41], [1, 42], "", null], [6, "block", true, 63, 89, [1, 43], [1, 69], "", "arguments"], [7, "{", false, 63, 64, [1, 43], [1, 44], "", null], [7, "call_expression", true, 65, 86, [1, 45], [1, 66], "", null], [8, "field_expression", true, 65, 83, [1, 45], [1, 63], "", "function"], [9, "field_expression", true, 65, 75, [1, 45], [1, 55], "", "value"], [10, "identifier", true, 65, 71, [1, 45], [1, 51], "", "value"], [10, ".", false, 71, 72, [1, 51], [1, 52], "", null], [10, "identifier", true, 72, 75, [1, 52], [1, 55], "", "field"], [9, ".", false, 75, 76, [1, 55], [1, 56], "", null], [9, "identifier", true, 76, 83, [1, 56], [1, 63], "", "field"], [8, "arguments", true, 83, 86, [1, 63], [1, 66], "", "arguments"], [9, "(", false, 83, 84, [1, 63], [1, 64], "", null], [9, "integer_literal", true, 84, 85, [1, 64], [1, 65], "", null], [9, ")", false, 85, 86, [1, 65], [1, 66], "", null], [7, ";", false, 86, 87, [1, 66], [1, 67], "", null], [7, "}", false, 88, 89, [1, 68], [1, 69], "", null], [4, "}", false, 90, 91, [2, 0], [2, 1], "", null]]}
{"bytes": 146, "case": "sbt_build", "has_error": false, "node_count": 48, "parse_errors": 0, "sexp": "(compilation_unit (infix_expression left: (identifier) operator: (operator_identifier) right: (string)) (infix_expression left: (identifier) operator: (operator_identifier) right: (string)) (infix_expression left: (infix_expression left: (infix_expression left: (identifier) operator: (operator_identifier) right: (string)) operator: (operator_identifier) right: (string)) operator: (operator_identifier) right: (string)) (val_definition (modifiers) pattern: (identifier) value: (call_expression function: (field_expression value: (parenthesized_expression (infix_expression left: (identifier) operator: (identifier) right: (call_expression function: (identifier) arguments: (arguments (string))))) field: (identifier)) arguments: (arguments (infix_expression left: (identifier) operator: (operator_identifier) right: (string))))))"}
{"case": "sbt_build", "nodes": [[0, "compilation_unit", true, 0, 146, [0, 0], [4, 0], "", null], [1, "infix_expression", true, 0, 14, [0, 0], [0, 14], "", null], [2, "identifier", true, 0, 4, [0, 0], [0, 4], "", "left"], [2, "operator_identifier", true, 5, 7, [0, 5], [0, 7], "", "operator"], [2, "string", true, 8, 14, [0, 8], [0, 14], "", "right"], [1, "infix_expression", true, 15, 38, [1, 0], [1, 23], "", null], [2, "identifier", true, 15, 27, [1, 0], [1, 12], "", "left"], [2, "operator_identifier", true, 28, 30, [1, 13], [1, 15], "", "operator"], [2, "string", true, 31, 38, [1, 16], [1, 23], "", "right"], [1, "infix_expression", true, 39, 84, [2, 0], [2, 45], "", null], [2, "infix_expression", true, 39, 76, [2, 0], [2, 37], "", "left"], [3, "infix_expression", true, 39, 69, [2, 0], [2, 30], "", "left"], [4, "identifier", true, 39, 58, [2, 0], [2, 19], "", "left"], [4, "operator_identifier", true, 59, 61, [2, 20], [2, 22], "", "operator"], [4, "string", true, 62, 69, [2, 23], [2, 30], "", "right"], [3, "operator_identifier", true, 70, 72, [2, 31], [2, 33], "", "operator"], [3, "string", true, 73, 76, [2, 34], [2, 37], "", "right"], [2, "operator_identifier", true, 77, 78, [2, 38], [2, 39], "", "operator"], [2, "string", true, 79, 84, [2, 40], [2, 45], "", "right"], [1, "val_definition", true, 85, 145, [3, 0], [3, 60], "", null], [2, "modifiers", true, 85, 89, [3, 0], [3, 4], "", null], [3, "lazy", false, 85, 89, [3, 0], [3, 4], "", null], [2, "val", false, 90, 93, [3, 5], [3, 8], "", null], [2, "identifier", true, 94, 98, [3, 9], [3, 13], "", "pattern"], [2, "=", false, 99, 100, [3, 14], [3, 15], "", null], [2, "call_expression", true, 101, 145, [3, 16], [3, 60], "", "value"], [3, "field_expression", true, 101, 132, [3, 16], [3, 47], "", "function"], [4, "parenthesized_expression", true, 101, 123, [3, 16], [3, 38], "", "value"], [5, "(", false, 101, 102, [3, 16], [3, 17], "", null], [5, "infix_expression", true, 102, 122, [3, 17], [3, 37], "", null], [6, "identifier", true, 102, 109, [3, 17], [3, 24], "", "left"], [6, "identifier", true, 110, 112, [3, 25], [3, 27], "", "operator"], [6, "call_expression", true, 113, 122, [3, 28], [3, 37], "", "right"], [7, "identifier", true, 113, 117, [3, 28], [3, 32], "", "function"], [7, "arguments", true, 117, 122, [3, 32], [3, 37], "", "arguments"], [8, "(", false, 117, 118, [3, 32], [3, 33], "", null], [8, "string", true, 118, 121, [3, 33], [3, 36], "", null], [8, ")", false, 121, 122, [3, 36], [3, 37], "", null], [5, ")", false, 122, 123, [3, 37], [3, 38], "", null], [4, ".", false, 123, 124, [3, 38], [3, 39], "", null], [4, "identifier", true, 124, 132, [3, 39], [3, 47], "", "field"], [3, "arguments", true, 132, 145, [3, 47], [3, 60], "", "arguments"], [4, "(", false, 132, 133, [3, 47], [3, 48], "", null], [4, "infix_expression", true, 133, 144, [3, 48], [3, 59], "", null], [5, "identifier", true, 133, 137, [3, 48], [3, 52], "", "left"], [5, "operator_identifier", true, 138, 140, [3, 53], [3, 55], "", "operator"], [5, "string", true, 141, 144, [3, 56], [3, 59], "", "right"], [4, ")", false, 144, 145, [3, 59], [3, 60], "", null]]}
{"bytes": 48, "case": "invalid_utf8", "has_error": false, "node_count": 25, "parse_errors": 0, "sexp": "(compilation_unit (val_definition pattern: (identifier) value: (integer_literal)) (comment) (val_definition pattern: (identifier) value: (string)) (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (unit)))"}
{"case": "invalid_utf8", "nodes": [[0, "compilation_unit", true, 0, 48, [0, 0], [3, 0], "", null], [1, "val_definition", true, 0, 9, [0, 0], [0, 9], "", null], [2, "val", false, 0, 3, [0, 0], [0, 3], "", null], [2, "identifier", true, 4, 5, [0, 4], [0, 5], "", "pattern"], [2, "=", false, 6, 7, [0, 6], [0, 7], "", null], [2, "integer_literal", true, 8, 9, [0, 8], [0, 9], "", "value"], [1, "comment", true, 10, 15, [0, 10], [0, 15], "", null], [2, "//", false, 10, 12, [0, 10], [0, 12], "", null], [1, "val_definition", true, 16, 28, [1, 0], [1, 12], "", null], [2, "val", false, 16, 19, [1, 0], [1, 3], "", null], [2, "identifier", true, 20, 21, [1, 4], [1, 5], "", "pattern"], [2, "=", false, 22, 23, [1, 6], [1, 7], "", null], [2, "string", true, 24, 28, [1, 8], [1, 12], "", "value"], [1, "function_definition", true, 29, 47, [2, 0], [2, 18], "", null], [2, "def", false, 29, 32, [2, 0], [2, 3], "", null], [2, "identifier", true, 33, 34, [2, 4], [2, 5], "", "name"], [2, "parameters", true, 34, 36, [2, 5], [2, 7], "", "parameters"], [3, "(", false, 34, 35, [2, 5], [2, 6], "", null], [3, ")", false, 35, 36, [2, 6], [2, 7], "", null], [2, ":", false, 36, 37, [2, 7], [2, 8], "", null], [2, "type_identifier", true, 38, 42, [2, 9], [2, 13], "", "return_type"], [2, "=", false, 43, 44, [2, 14], [2, 15], "", null], [2, "unit", true, 45, 47, [2, 16], [2, 18], "", "body"], [3, "(", false, 45, 46, [2, 16], [2, 17], "", null], [3, ")", false, 46, 47, [2, 17], [2, 18], "", null]]}
{"bytes": 19, "case": "nul_byte", "has_error": true, "node_count": 12, "parse_errors": 2, "sexp": "(compilation_unit (val_definition pattern: (identifier) (ERROR (integer_literal) (UNEXPECTED '\\0')) value: (indented_block (class_definition name: (identifier)))))"}
{"case": "nul_byte", "nodes": [[0, "compilation_unit", true, 0, 19, [0, 0], [2, 0], "H", null], [1, "val_definition", true, 0, 19, [0, 0], [2, 0], "H", null], [2, "val", false, 0, 3, [0, 0], [0, 3], "", null], [2, "identifier", true, 4, 5, [0, 4], [0, 5], "", "pattern"], [2, "=", false, 6, 7, [0, 6], [0, 7], "", null], [2, "ERROR", true, 8, 10, [0, 8], [0, 10], "EH", null], [3, "integer_literal", true, 8, 9, [0, 8], [0, 9], "", null], [3, "ERROR", true, 9, 10, [0, 9], [0, 10], "E", null], [2, "indented_block", true, 11, 19, [1, 0], [2, 0], "", "value"], [3, "class_definition", true, 11, 18, [1, 0], [1, 7], "", null], [4, "class", false, 11, 16, [1, 0], [1, 5], "", null], [4, "identifier", true, 17, 18, [1, 6], [1, 7], "", "name"]]}
"#;

/// The recorded stdout of `p3_broken_recovery.py` (the last 20000 characters at most).
const REC_P3_BROKEN_RECOVERY: &str = r#"{"case": "class_two_names", "definitions": [["class_definition", "Right", 1, 1]], "has_error": true, "nodes": [[0, "compilation_unit", true, 0, 18, [0, 0], [0, 18], "H", null], [1, "class_definition", true, 0, 17, [0, 0], [0, 17], "H", null], [2, "class", false, 0, 5, [0, 0], [0, 5], "", null], [2, "ERROR", true, 6, 11, [0, 6], [0, 11], "EH", null], [2, "identifier", true, 12, 17, [0, 12], [0, 17], "", "name"], [1, "ERROR", true, 17, 18, [0, 17], [0, 18], "EH", null], [2, "ERROR", true, 17, 18, [0, 17], [0, 18], "E", null]], "sexp": "(compilation_unit (class_definition (ERROR) name: (identifier)) (ERROR (UNEXPECTED '&')))", "source": "class Wrong Right&"}
{"case": "def_two_names", "definitions": [["function_declaration", "second", 1, 1]], "has_error": true, "nodes": [[0, "compilation_unit", true, 0, 19, [0, 0], [0, 19], "H", null], [1, "function_declaration", true, 0, 18, [0, 0], [0, 18], "H", null], [2, "def", false, 0, 3, [0, 0], [0, 3], "", null], [2, "ERROR", true, 4, 12, [0, 4], [0, 12], "EH", null], [3, "identifier", true, 4, 9, [0, 4], [0, 9], "", null], [3, ".", false, 9, 10, [0, 9], [0, 10], "", null], [3, "ERROR", true, 11, 12, [0, 11], [0, 12], "E", null], [2, "identifier", true, 12, 18, [0, 12], [0, 18], "", "name"], [1, "ERROR", true, 18, 19, [0, 18], [0, 19], "EH", null], [2, ".", false, 18, 19, [0, 18], [0, 19], "", null]], "sexp": "(compilation_unit (function_declaration (ERROR (identifier) (UNEXPECTED 's')) name: (identifier)) (ERROR))", "source": "def first. >second."}
{"case": "stray_bracket", "definitions": [], "has_error": true, "nodes": [[0, "compilation_unit", true, 0, 5, [0, 0], [0, 5], "H", null], [1, "ERROR", true, 0, 5, [0, 0], [0, 5], "EH", null], [2, "[", false, 0, 1, [0, 0], [0, 1], "", null], [2, "ERROR", true, 1, 4, [0, 1], [0, 4], "EH", null], [3, "*", false, 2, 3, [0, 2], [0, 3], "", null], [3, "ERROR", true, 3, 4, [0, 3], [0, 4], "E", null]], "sexp": "(compilation_unit (ERROR (ERROR (UNEXPECTED 's'))))", "source": "[p*/s"}
{"case": "class_two_names_with_body", "definitions": [["class_definition", "Right", 1, 3], ["function_definition", "m", 2, 2]], "has_error": true, "nodes": [[0, "compilation_unit", true, 0, 46, [0, 0], [3, 0], "H", null], [1, "class_definition", true, 0, 45, [0, 0], [2, 1], "H", null], [2, "class", false, 0, 5, [0, 0], [0, 5], "", null], [2, "ERROR", true, 6, 11, [0, 6], [0, 11], "EH", null], [2, "identifier", true, 12, 17, [0, 12], [0, 17], "", "name"], [2, "ERROR", true, 17, 18, [0, 17], [0, 18], "EH", null], [3, "ERROR", true, 17, 18, [0, 17], [0, 18], "E", null], [2, "template_body", true, 19, 45, [0, 19], [2, 1], "", "body"], [3, "{", false, 19, 20, [0, 19], [0, 20], "", null], [3, "function_definition", true, 23, 43, [1, 2], [1, 22], "", null], [4, "def", false, 23, 26, [1, 2], [1, 5], "", null], [4, "identifier", true, 27, 28, [1, 6], [1, 7], "", "name"], [4, "parameters", true, 28, 30, [1, 7], [1, 9], "", "parameters"], [5, "(", false, 28, 29, [1, 7], [1, 8], "", null], [5, ")", false, 29, 30, [1, 8], [1, 9], "", null], [4, ":", false, 30, 31, [1, 9], [1, 10], "", null], [4, "type_identifier", true, 32, 36, [1, 11], [1, 15], "", "return_type"], [4, "=", false, 37, 38, [1, 16], [1, 17], "", null], [4, "call_expression", true, 39, 43, [1, 18], [1, 22], "", "body"], [5, "identifier", true, 39, 41, [1, 18], [1, 20], "", "function"], [5, "arguments", true, 41, 43, [1, 20], [1, 22], "", "arguments"], [6, "(", false, 41, 42, [1, 20], [1, 21], "", null], [6, ")", false, 42, 43, [1, 21], [1, 22], "", null], [3, "}", false, 44, 45, [2, 0], [2, 1], "", null]], "sexp": "(compilation_unit (class_definition (ERROR) name: (identifier) (ERROR (UNEXPECTED '&')) body: (template_body (function_definition name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (call_expression function: (identifier) arguments: (arguments))))))", "source": "class Wrong Right& {\n  def m(): Unit = go()\n}\n"}
{"case": "def_two_names_in_object", "definitions": [["object_definition", "O", 1, 4], ["function_definition", "ok", 2, 3]], "has_error": true, "nodes": [[0, "compilation_unit", true, 0, 57, [0, 0], [4, 0], "H", null], [1, "object_definition", true, 0, 56, [0, 0], [3, 1], "H", null], [2, "object", false, 0, 6, [0, 0], [0, 6], "", null], [2, "identifier", true, 7, 8, [0, 7], [0, 8], "", "name"], [2, "template_body", true, 9, 56, [0, 9], [3, 1], "H", "body"], [3, "{", false, 9, 10, [0, 9], [0, 10], "", null], [3, "function_definition", true, 13, 54, [1, 2], [2, 21], "H", null], [4, "def", false, 13, 16, [1, 2], [1, 5], "", null], [4, "ERROR", true, 17, 38, [1, 6], [2, 5], "EH", null], [5, "identifier", true, 17, 22, [1, 6], [1, 11], "", null], [5, ".", false, 22, 23, [1, 11], [1, 12], "", null], [5, "ERROR", true, 24, 25, [1, 13], [1, 14], "E", null], [5, "identifier", true, 25, 31, [1, 14], [1, 20], "", "name"], [5, "ERROR", true, 31, 32, [1, 20], [1, 21], "EH", null], [6, ".", false, 31, 32, [1, 20], [1, 21], "", null], [4, "identifier", true, 39, 41, [2, 6], [2, 8], "", "name"], [4, "parameters", true, 41, 43, [2, 8], [2, 10], "", "parameters"], [5, "(", false, 41, 42, [2, 8], [2, 9], "", null], [5, ")", false, 42, 43, [2, 9], [2, 10], "", null], [4, ":", false, 43, 44, [2, 10], [2, 11], "", null], [4, "type_identifier", true, 45, 49, [2, 12], [2, 16], "", "return_type"], [4, "=", false, 50, 51, [2, 17], [2, 18], "", null], [4, "unit", true, 52, 54, [2, 19], [2, 21], "", "body"], [5, "(", false, 52, 53, [2, 19], [2, 20], "", null], [5, ")", false, 53, 54, [2, 20], [2, 21], "", null], [3, "}", false, 55, 56, [3, 0], [3, 1], "", null]], "sexp": "(compilation_unit (object_definition name: (identifier) body: (template_body (function_definition (ERROR (identifier) (UNEXPECTED 's') name: (identifier) (ERROR)) name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (unit)))))", "source": "object O {\n  def first. >second.\n  def ok(): Unit = ()\n}\n"}
{"case": "trait_and_object_two_names", "definitions": [["trait_definition", "Right", 1, 2]], "has_error": true, "nodes": [[0, "compilation_unit", true, 0, 39, [0, 0], [2, 0], "H", null], [1, "trait_definition", true, 0, 37, [0, 0], [1, 18], "H", null], [2, "trait", false, 0, 5, [0, 0], [0, 5], "", null], [2, "ERROR", true, 6, 31, [0, 6], [1, 12], "EH", null], [3, "ERROR", true, 17, 18, [0, 17], [0, 18], "E", null], [3, "object", false, 19, 25, [1, 0], [1, 6], "", null], [2, "identifier", true, 32, 37, [1, 13], [1, 18], "", "name"], [1, "ERROR", true, 37, 39, [1, 18], [2, 0], "EH", null], [2, "ERROR", true, 37, 38, [1, 18], [1, 19], "E", null]], "sexp": "(compilation_unit (trait_definition (ERROR (UNEXPECTED '&')) name: (identifier)) (ERROR (UNEXPECTED '&')))", "source": "trait Wrong Right&\nobject Wrong Right&\n"}
"#;
