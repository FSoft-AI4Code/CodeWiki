//! Probe tests of the facade `codewiki::deps::ts_ruby` (the Python package `tree_sitter_ruby`).
//! Each test is one probe recorded on the Python package `tree-sitter-ruby`, translated to the facade's API (with
//! the `ts` facade to parse); its expected value is the probe's output recorded on the real library
//! (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_ruby;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// SHA-256 of the compact JSON text (ASCII only, separators "," and ":").
fn digest(rows: &Value) -> String {
    let hash = Sha256::digest(py_dumps_compact(rows).as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Every node, parents first, children in order: depth, kind, named or not, place, marks.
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
                flags(&n)
            ])
        })
        .collect()
}

/// `text.decode()[:cut]`: the first `cut` characters.
fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// A node as ruby.py sees it: its kind and its text (the start of it). None when there is no node.
fn brief(node: Option<Node<'_>>, n: usize) -> Value {
    match node {
        None => Value::Null,
        Some(node) => json!([node.kind(), cut(&text(&node), n)]),
    }
}

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: &[&str] = &[
    "program",
    "class",
    "module",
    "singleton_class",
    "method",
    "singleton_method",
    "call",
    "body_statement",
    "comment",
    "constant",
    "scope_resolution",
    "identifier",
    "self",
    "assignment",
    "string",
    "string_content",
    "optional_parameter",
    "keyword_parameter",
    "splat_parameter",
    "hash_splat_parameter",
    "block_parameter",
    "method_parameters",
    "argument_list",
    "superclass",
    "destructured_parameter",
    "forward_parameter",
    "hash_splat_nil",
    "ERROR",
    "no_such_kind",
];
const P1_ANONYMOUS: &[&str] = &[
    "class",
    "module",
    "self",
    "def",
    "end",
    "<",
    "::",
    ".",
    "&.",
    "(",
    "no_such_token",
];
const P1_FIELDS: &[&str] = &[
    "name",
    "body",
    "superclass",
    "object",
    "parameters",
    "method",
    "receiver",
    "arguments",
    "left",
    "right",
    "no_such_field",
];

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
    let language = ts_ruby::language();
    let mut out = Out::default();
    // module_all, handle_type, handle_is_true and warnings are facts of the Python module (its
    // `__all__`, the PyCapsule handle, no warning): the facade is the one function `language()`. They
    // are printed as recorded; the rest is read from the facade's grammar.
    out.json(&json!({
        "module_all": ["HIGHLIGHTS_QUERY", "LOCALS_QUERY", "TAGS_QUERY", "language"],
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
    let all_fields: Vec<Value> = (1..=language.field_count() as u16)
        .map(|i| json!([i, language.field_name_for_id(i)]))
        .collect();
    out.json_unsorted(
        &json!({"all_kinds_sha256": digest(&json!(all_kinds)), "first_kinds": all_kinds[..12],
                              "last_kinds": all_kinds[all_kinds.len() - 6..]}),
    );
    out.json_unsorted(
        &json!({"all_fields_sha256": digest(&json!(all_fields)), "all_fields": all_fields}),
    );

    let (first, second) = (ts_ruby::language(), ts_ruby::language());
    let source =
        b"# A stack.\nclass Stack < Base\n  def push(item)\n    @items << item\n  end\nend\n";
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

// --- p2_classes.py and p3_methods.py ------------------------------------------------------------

const DEF_KINDS: [&str; 5] = [
    "class",
    "module",
    "singleton_class",
    "method",
    "singleton_method",
];

/// What ruby.py reads on a class, module, singleton_class, method or singleton_method node.
fn definition(node: Node<'_>) -> Value {
    let parent = node.parent();
    let params = node.child_by_field_name("parameters");
    let superclass = node.child_by_field_name("superclass");
    let body = node.child_by_field_name("body");
    let prev = node.prev_sibling();
    let full = |n: Node<'_>| json!([n.kind(), text(&n)]);
    json!({
        "type": node.kind(),
        "rows": [node.start_point().row, node.end_point().row],
        "name": node.child_by_field_name("name").map(full),
        "object": node.child_by_field_name("object").map(full),
        "superclass_children": superclass.map(|s| s.children().into_iter().map(full).collect::<Vec<_>>()),
        "body": body.map(|b| json!([b.kind(), b.children().len()])),
        "parameters": params.map(|p| p.children().into_iter().map(full).collect::<Vec<_>>()),
        "prev_sibling": prev.map(|p| json!([p.kind(), cut(&text(&p), 40)])),
        "parent": parent.map(|p| p.kind()),
        "parent_prev_sibling": parent.and_then(|p| p.prev_sibling()).map(|p| p.kind()),
    })
}

fn definitions_probe(cases: &[(&str, &str)]) -> Out {
    let language = ts_ruby::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, src) in cases {
        let source = src.as_bytes();
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        let nodes = walk_rows(&language, root);
        out.json(&json!({"case": name, "bytes": source.len(), "has_error": root.has_error(), "node_count": nodes.len(),
                         "walk_sha256": digest(&json!(nodes)), "sexp": sexp(&language, root)}));
        for v in visits(&language, root) {
            let node = v.node;
            // the keyword tokens `class` and `module` have the kinds' names too
            if DEF_KINDS.contains(&node.kind()) && !v.named {
                out.json(&json!({"type": node.kind(), "named": false, "row": node.start_point().row,
                                 "name": node.child_by_field_name("name").map(|n| json!([n.kind(), text(&n)])),
                                 "children": node.children().len()}));
            } else if DEF_KINDS.contains(&node.kind()) {
                out.json(&definition(node));
            }
        }
    }
    out
}

const P2_CASES: &[(&str, &str)] = &[
    ("class_with_superclass", "# A stack of items.\nclass Stack < Base\n  # Adds one item.\n  def push(item)\n    @items << item\n  end\n\n  def pop; @items.pop; end\nend\n"),
    ("module_nested_scope", "module Outer\n  # Inner doc.\n  module Inner\n    class Deep::Leaf < ::Top::Root\n      def run; end\n    end\n  end\n  class Plain; end\n  class Sub < Outer::Inner::Thing; end\n  class Dyn < Struct.new(:a, :b); end\nend\n"),
    ("singleton_forms", "class Tool\n  class << self\n    # Builds one.\n    def build(*args); new(*args); end\n  end\n  def self.create(name) new(name) end\n  def Tool.make; end\n  def Other::Place.find(id); end\n  def obj.helper; end\nend\ndef top_level(a, b = 1); end\ndef self.on_main; end\n"),
    ("comments", "# file header\n\n# detached\n\n# attached to A\nclass A\n  # first in body\n  def one; end\n  # second\n  # third\n  def two; end\n\n  def three; end # trailing\n  def four; end\nend\n=begin\nblock comment\n=end\nclass B; end\nx = 1 # not a doc\ndef after_code; end\n"),
];

#[test]
fn p2_classes() {
    let out = definitions_probe(P2_CASES);
    assert_recorded("p2_classes.py", &out, REC_P2_CLASSES);
}

const P3_CASES: &[(&str, &str)] = &[
    ("parameters", "def all_kinds(a, b = 2, *rest, key:, opt: 3, **extra, &blk); end\ndef no_parens a, b\nend\ndef empty_parens(); end\ndef none; end\ndef destructured((a, b), c); end\ndef forward(...) = target(...)\ndef no_kwargs(**nil); end\ndef anonymous(*, **, &); end\n"),
    ("method_names", "class Ops\n  def ==(other); end\n  def [](i); end\n  def []=(i, v); end\n  def +(o); end\n  def -@; end\n  def value=(v); end\n  def empty?; end\n  def save!; end\n  def Const; end\n  def `(cmd); end\n  def endless(x) = x * 2\n  private def hidden; end\n  define_method(:dyn) { 1 }\n  attr_reader :items\n  alias other_name value=\nend\n"),
];

#[test]
fn p3_methods() {
    let out = definitions_probe(P3_CASES);
    assert_recorded("p3_methods.py", &out, REC_P3_METHODS);
}

// --- p4_calls.py and p5_mixins_assignments.py ---------------------------------------------------

/// ruby.py `_string_argument`.
fn string_argument(call: Node<'_>) -> Option<String> {
    let args = call.child_by_field_name("arguments")?;
    for arg in args.children() {
        if arg.kind() == "string" {
            for part in arg.children() {
                if part.kind() == "string_content" {
                    return Some(text(&part));
                }
            }
        }
    }
    None
}

/// ruby.py `_receiver_class`, the walk up.
fn enclosing_method(node: Node<'_>) -> Value {
    let mut scope = node.parent();
    while let Some(s) = scope {
        if s.kind() == "method" || s.kind() == "singleton_method" {
            break;
        }
        scope = s.parent();
    }
    match scope {
        None => Value::Null,
        Some(s) => json!([
            s.kind(),
            text(&s.child_by_field_name("name").expect("name"))
        ]),
    }
}

fn calls_probe(cases: &[(&str, &str)]) -> Out {
    let language = ts_ruby::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, src) in cases {
        let source = src.as_bytes();
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        let nodes = walk_rows(&language, root);
        out.json(&json!({"case": name, "bytes": source.len(), "has_error": root.has_error(), "node_count": nodes.len(),
                         "walk_sha256": digest(&json!(nodes)), "sexp": sexp(&language, root)}));
        for v in visits(&language, root) {
            let node = v.node;
            if node.kind() == "call" {
                let args = node.child_by_field_name("arguments");
                out.json(&json!({
                    "call": cut(&text(&node), 30),
                    "row": node.start_point().row,
                    "method": brief(node.child_by_field_name("method"), 30),
                    "receiver": brief(node.child_by_field_name("receiver"), 30),
                    "arguments": args.map(|a| a.children().iter().map(|c| c.kind()).collect::<Vec<_>>()),
                    "string_argument": string_argument(node),
                    "in": enclosing_method(node),
                }));
            } else if node.kind() == "assignment" {
                out.json(&json!({
                    "assignment": cut(&text(&node), 30),
                    "row": node.start_point().row,
                    "left": brief(node.child_by_field_name("left"), 30),
                    "right": brief(node.child_by_field_name("right"), 30),
                }));
            }
        }
    }
    out
}

const P4_CASES: &[(&str, &str)] = &[
    ("receivers", "class Runner\n  def run(job)\n    helper\n    helper()\n    helper 1\n    self.prepare\n    self.class.setup\n    Worker.new(job)\n    Jobs::Queue.push(job)\n    ::Top.call\n    job.perform\n    job&.cancel\n    @store.save(job)\n    list.map(&:name).compact.each { |n| log(n) }\n    \"text\".upcase\n    Foo::bar\n    Foo::Bar\n    obj.()\n    obj::Const.go\n  end\nend\n"),
    ("call_shapes", "class Shapes\n  def go(x)\n    super\n    super(x)\n    yield x\n    puts x\n    x + 1\n    !x\n    x[0]\n    x.y = 2\n    foo.bar.baz(1)\n    foo x do |v| v.inner end\n    a = b.c { |d| d.e }\n    return done(x) if x.nil?\n    -> { lam(1) }.call\n    Foo.new.start\n    Kernel.puts \"k\"\n    %w[a b].each(&method(:puts))\n    obj.method_missing(:m)\n    not_a_call\n    Const\n    CONST_CALL()\n    CapCall 1\n  end\nend\n"),
];

#[test]
fn p4_calls() {
    let out = calls_probe(P4_CASES);
    assert_recorded("p4_calls.py", &out, REC_P4_CALLS);
}

const P5_CASES: &[(&str, &str)] = &[
    ("mixins_and_requires", "require \"json\"\nrequire_relative \"lib/helpers/util\"\nrequire_relative 'single'\nrequire_relative \"a#{b}c\"\nrequire_relative File.join(\"x\", \"y\")\nrequire_relative(\"paren/path.rb\")\nclass Model\n  include Comparable\n  include Validations, Concerns::Auditable\n  extend ::Forwardable\n  prepend Patch\n  include mod_var\n  self.include Foo\n  def load\n    require_relative \"inner\"\n    include Late\n  end\nend\n"),
    ("assignments", "def build\n  w = Worker.new\n  q = Jobs::Queue.new(1)\n  n = compute\n  s = w.other\n  a, b = Pair.new, 2\n  w ||= Other.new\n  @iv = Thing.new\n  c = Thing.new do |t| t.go end\n  w.start\n  q.push(n)\n  s.done\n  if (z = Zed.new)\n    z.go\n  end\nend\n"),
];

#[test]
fn p5_mixins_assignments() {
    let out = calls_probe(P5_CASES);
    assert_recorded("p5_mixins_assignments.py", &out, REC_P5_MIXINS_ASSIGNMENTS);
}

// --- p6_scanner_and_broken.py -------------------------------------------------------------------

const P6_CASES: &[(&str, &str)] = &[
    ("heredocs", "class Report\n  def text(name)\n    a = <<~EOS\n      def not_a_method; end\n      class NotAClass; end\n      Hello #{name.upcase}\n    EOS\n    b = <<-'RAW'.strip\n      #{not_code}\n      RAW\n    two(<<ONE, <<TWO)\nfirst\nONE\nsecond\nTWO\n    a + b\n  end\nend\n"),
    ("literals", "def lits\n  a = %w[x y] + %i[p q]\n  b = /re#{x}gex/i =~ %r{a/b}\n  c = \"s#{call_in_string(1)}t\" 'adjacent'\n  d = :sym, :\"quoted sym\", `ls #{dir}`\n  e = ?a, 1_000, 2.5e3, 3r, 4i\n  f = {key: 1, \"str\": 2, :old => 3, **rest}\n  g = cond ? yes : no\n  h = x / 2 / y\nend\n"),
    ("begin_end_and_data", "=begin\ndef hidden_in_comment; end\n=end\nBEGIN { setup }\ndef visible; end\n__END__\ndef after_end; end\nclass AfterEnd; end\n"),
    ("unclosed", "module A\n  class B < C\n    def f(x)\n      g(x)\n"),
    ("stray_tokens", "class A\n  def f; end }\n  def g) ; end\nend\n@@ $ ]\ndef h; end\n"),
    ("missing_end_then_more", "class A\n  def f\n    if x\n      y\n  end\nend\nclass B\n  def k; end\nend\n"),
    ("erb_not_ruby", "<% if user %>\n  <p><%= user.name %></p>\n<% end %>\n"),
    ("empty", ""),
    ("blank", " \n\t\n"),
    ("comment_only", "# frozen_string_literal: true\n"),
    ("no_final_newline", "class A; def f; end; end"),
    ("crlf", "class A\r\n  # doc\r\n  def f(a)\r\n    g a\r\n  end\r\nend\r\n"),
    ("bom_and_non_ascii", "\u{feff}# h\u{e9}llo \u{4e16}\u{754c}\nclass Caf\u{e9}\n  def na\u{ef}ve(\u{3b1}); \u{fc}ber(\u{3b1}); end\nend\n"),
    ("tabs_and_form_feed", "class A\n\tdef f\n\t\tg()\n\tend\n\u{c}\n  def h; end\nend\n"),
];
const P6_RAW_CASES: &[(&str, &[u8])] = &[
    ("invalid_utf8", b"# \xff\xfe\nclass A\n  def f; \"\xc3(\"; end\nend\n"),
    ("nul_byte", b"def a; end\x00def b; end\n"),
    ("deep_nesting", b"def deep\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nx.each do |y|\nleaf(1)\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\nend\n"),
];

/// [kind, text of the `name` field, first row, last row] of each named definition node, in text order.
fn definitions(language: &Language, root: Node<'_>) -> Vec<Value> {
    visits(language, root)
        .into_iter()
        .filter(|v| v.named && DEF_KINDS.contains(&v.node.kind()))
        .map(|v| {
            let n = v.node;
            json!([
                n.kind(),
                n.child_by_field_name("name").map(|m| m.decode_replace()),
                n.start_point().row,
                n.end_point().row
            ])
        })
        .collect()
}

#[test]
fn p6_scanner_and_broken() {
    let language = ts_ruby::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut all: Vec<(&str, &[u8])> = P6_CASES.iter().map(|(n, s)| (*n, s.as_bytes())).collect();
    all.extend(P6_RAW_CASES.iter().copied());
    let mut out = Out::default();
    for (name, source) in all {
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        let nodes = walk_rows(&language, root);
        let s = sexp(&language, root);
        let marks = |n: &Value, m: &str| n[7].as_str().unwrap_or("").contains(m);
        out.json(&json!({
            "case": name,
            "bytes": source.len(),
            "root": [root.kind(), root.start_byte(), root.end_byte(), point(root.start_point()), point(root.end_point())],
            "has_error": root.has_error(),
            "error_nodes": nodes.iter().filter(|n| marks(n, "E")).count(),
            "missing_nodes": nodes.iter().filter(|n| marks(n, "M")).count(),
            "node_count": nodes.len(),
            "max_depth": nodes.iter().map(|n| n[0].as_u64().unwrap_or(0)).max(),
            "walk_sha256": digest(&json!(nodes)),
            "sexp_length": s.chars().count(),
            "sexp": cut(&s, 1500),
            "definitions": definitions(&language, root),
        }));
    }
    assert_recorded("p6_scanner_and_broken.py", &out, REC_P6_SCANNER_AND_BROKEN);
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
const REC_P1_LANGUAGE: &str = r#"{"abi_version": 14, "field_count": 32, "handle_is_true": true, "handle_type": "PyCapsule", "module_all": ["HIGHLIGHTS_QUERY", "LOCALS_QUERY", "TAGS_QUERY", "language"], "name": null, "node_kind_count": 351, "parse_state_count": 5989, "warnings": []}
{"id": 157, "kind": "program", "named": true}
{"id": 181, "kind": "class", "named": true}
{"id": 184, "kind": "module", "named": true}
{"id": 183, "kind": "singleton_class", "named": true}
{"id": 163, "kind": "method", "named": true}
{"id": 164, "kind": "singleton_method", "named": true}
{"id": 265, "kind": "call", "named": true}
{"id": 249, "kind": "body_statement", "named": true}
{"id": 107, "kind": "comment", "named": true}
{"id": 117, "kind": "constant", "named": true}
{"id": 260, "kind": "scope_resolution", "named": true}
{"id": 1, "kind": "identifier", "named": true}
{"id": 114, "kind": "self", "named": true}
{"id": 276, "kind": "assignment", "named": true}
{"id": 314, "kind": "string", "named": true}
{"id": 138, "kind": "string_content", "named": true}
{"id": 180, "kind": "optional_parameter", "named": true}
{"id": 179, "kind": "keyword_parameter", "named": true}
{"id": 175, "kind": "splat_parameter", "named": true}
{"id": 176, "kind": "hash_splat_parameter", "named": true}
{"id": 178, "kind": "block_parameter", "named": true}
{"id": 169, "kind": "method_parameters", "named": true}
{"id": 267, "kind": "argument_list", "named": true}
{"id": 182, "kind": "superclass", "named": true}
{"id": 349, "kind": "destructured_parameter", "named": true}
{"id": 174, "kind": "forward_parameter", "named": true}
{"id": 177, "kind": "hash_splat_nil", "named": true}
{"id": 65535, "kind": "ERROR", "named": true}
{"id": null, "kind": "no_such_kind", "named": true}
{"id": 25, "kind": "class", "named": false}
{"id": 27, "kind": "module", "named": false}
{"id": null, "kind": "self", "named": false}
{"id": 8, "kind": "def", "named": false}
{"id": 13, "kind": "end", "named": false}
{"id": 26, "kind": "<", "named": false}
{"id": 12, "kind": "::", "named": false}
{"id": 11, "kind": ".", "named": false}
{"id": 59, "kind": "&.", "named": false}
{"id": 9, "kind": "(", "named": false}
{"id": null, "kind": "no_such_token", "named": false}
{"field": "name", "id": 21}
{"field": "body", "id": 7}
{"field": "superclass", "id": 30}
{"field": "object", "id": 22}
{"field": "parameters", "id": 25}
{"field": "method", "id": 20}
{"field": "receiver", "id": 27}
{"field": "arguments", "id": 4}
{"field": "left", "id": 18}
{"field": "right", "id": 28}
{"field": "no_such_field", "id": null}
{"all_kinds_sha256": "5db408415542d24f6b9346497660942c308bf7338cd6ab92c2770f97d98b3152", "first_kinds": [[0, "end", false, false], [1, "identifier", true, true], [2, "program_token1", false, false], [3, "uninterpreted", true, true], [4, "BEGIN", false, true], [5, "{", false, true], [6, "}", false, true], [7, "END", false, true], [8, "def", false, true], [9, "(", false, true], [10, ")", false, true], [11, ".", false, true]], "last_kinds": [[345, "heredoc_body_repeat1", false, false], [346, "hash_repeat1", false, false], [347, "bare_string", true, true], [348, "bare_symbol", true, true], [349, "destructured_parameter", true, true], [350, "lambda_parameters", true, true]]}
{"all_fields_sha256": "4079abdf9a7818a1e5619324d2b284626aeb5a83016e6663d26bc1449560b60a", "all_fields": [[1, "alias"], [2, "alternative"], [3, "alternatives"], [4, "arguments"], [5, "begin"], [6, "block"], [7, "body"], [8, "class"], [9, "clauses"], [10, "condition"], [11, "consequence"], [12, "else"], [13, "end"], [14, "exceptions"], [15, "guard"], [16, "handler"], [17, "key"], [18, "left"], [19, "locals"], [20, "method"], [21, "name"], [22, "object"], [23, "operand"], [24, "operator"], [25, "parameters"], [26, "pattern"], [27, "receiver"], [28, "right"], [29, "scope"], [30, "superclass"], [31, "value"], [32, "variable"]]}
{"same_tree": true, "tree": "(program (comment) (class name: (constant) superclass: (superclass (constant)) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (binary left: (instance_variable) right: (identifier)))))))", "two_calls_equal": true}
"#;

/// The recorded stdout of `p2_classes.py` (the last 20000 characters at most).
const REC_P2_CLASSES: &str = r##"{"bytes": 132, "case": "class_with_superclass", "has_error": false, "node_count": 35, "sexp": "(program (comment) (class name: (constant) superclass: (superclass (constant)) (comment) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (binary left: (instance_variable) right: (identifier)))) (method name: (identifier) body: (body_statement (call receiver: (instance_variable) method: (identifier)))))))", "walk_sha256": "2d62a485493d5a31f550e20af26c4f22b682ecf3490834ea461b00a534c1adf0"}
{"body": ["body_statement", 2], "name": ["constant", "Stack"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["comment", "# A stack of items."], "rows": [1, 8], "superclass_children": [["<", "<"], ["constant", "Base"]], "type": "class"}
{"children": 0, "name": null, "named": false, "row": 1, "type": "class"}
{"body": ["body_statement", 1], "name": ["identifier", "push"], "object": null, "parameters": [["(", "("], ["identifier", "item"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": null, "rows": [3, 5], "superclass_children": null, "type": "method"}
{"body": ["body_statement", 2], "name": ["identifier", "pop"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": ["method", "def push(item)\n    @items << item\n  end"], "rows": [7, 7], "superclass_children": null, "type": "method"}
{"bytes": 211, "case": "module_nested_scope", "has_error": false, "node_count": 69, "sexp": "(program (module name: (constant) (comment) body: (body_statement (module name: (constant) body: (body_statement (class name: (scope_resolution scope: (constant) name: (constant)) superclass: (superclass (scope_resolution scope: (scope_resolution name: (constant)) name: (constant))) body: (body_statement (method name: (identifier)))))) (class name: (constant)) (class name: (constant) superclass: (superclass (scope_resolution scope: (scope_resolution scope: (constant) name: (constant)) name: (constant)))) (class name: (constant) superclass: (superclass (call receiver: (constant) method: (identifier) arguments: (argument_list (simple_symbol) (simple_symbol))))))))", "walk_sha256": "633b6804fc2cfa009e24af0b2fe8989e177b528cfd2b412f183afbefb2155e0f"}
{"body": ["body_statement", 4], "name": ["constant", "Outer"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": null, "rows": [0, 10], "superclass_children": null, "type": "module"}
{"children": 0, "name": null, "named": false, "row": 0, "type": "module"}
{"body": ["body_statement", 1], "name": ["constant", "Inner"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": null, "rows": [2, 6], "superclass_children": null, "type": "module"}
{"children": 0, "name": null, "named": false, "row": 2, "type": "module"}
{"body": ["body_statement", 1], "name": ["scope_resolution", "Deep::Leaf"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": null, "rows": [3, 5], "superclass_children": [["<", "<"], ["scope_resolution", "::Top::Root"]], "type": "class"}
{"children": 0, "name": null, "named": false, "row": 3, "type": "class"}
{"body": null, "name": ["identifier", "run"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "superclass", "prev_sibling": null, "rows": [4, 4], "superclass_children": null, "type": "method"}
{"body": null, "name": ["constant", "Plain"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": ["module", "module Inner\n    class Deep::Leaf < ::To"], "rows": [7, 7], "superclass_children": null, "type": "class"}
{"children": 0, "name": null, "named": false, "row": 7, "type": "class"}
{"body": null, "name": ["constant", "Sub"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": ["class", "class Plain; end"], "rows": [8, 8], "superclass_children": [["<", "<"], ["scope_resolution", "Outer::Inner::Thing"]], "type": "class"}
{"children": 0, "name": null, "named": false, "row": 8, "type": "class"}
{"body": null, "name": ["constant", "Dyn"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": ["class", "class Sub < Outer::Inner::Thing; end"], "rows": [9, 9], "superclass_children": [["<", "<"], ["call", "Struct.new(:a, :b)"]], "type": "class"}
{"children": 0, "name": null, "named": false, "row": 9, "type": "class"}
{"bytes": 258, "case": "singleton_forms", "has_error": true, "node_count": 100, "sexp": "(program (class name: (constant) body: (body_statement (singleton_class value: (self) (comment) body: (body_statement (method name: (identifier) parameters: (method_parameters (splat_parameter name: (identifier))) body: (body_statement (call method: (identifier) arguments: (argument_list (splat_argument (identifier)))))))) (singleton_method object: (self) name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (call method: (identifier) arguments: (argument_list (identifier))))) (singleton_method object: (constant) name: (identifier)) (singleton_method object: (constant) (ERROR (constant)) name: (identifier) parameters: (method_parameters (identifier))) (singleton_method object: (identifier) name: (identifier)))) (method name: (identifier) parameters: (method_parameters (identifier) (optional_parameter name: (identifier) value: (integer)))) (singleton_method object: (self) name: (identifier)))", "walk_sha256": "af417ebdc1571a42d4c85b7d5ffd065a00066ea2200fbc7a887e0b8306e0caf3"}
{"body": ["body_statement", 5], "name": ["constant", "Tool"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": null, "rows": [0, 9], "superclass_children": null, "type": "class"}
{"children": 0, "name": null, "named": false, "row": 0, "type": "class"}
{"body": ["body_statement", 1], "name": null, "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": null, "rows": [1, 4], "superclass_children": null, "type": "singleton_class"}
{"children": 0, "name": null, "named": false, "row": 1, "type": "class"}
{"body": ["body_statement", 2], "name": ["identifier", "build"], "object": null, "parameters": [["(", "("], ["splat_parameter", "*args"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": null, "rows": [3, 3], "superclass_children": null, "type": "method"}
{"body": ["body_statement", 1], "name": ["identifier", "create"], "object": ["self", "self"], "parameters": [["(", "("], ["identifier", "name"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["singleton_class", "class << self\n    # Builds one.\n    def "], "rows": [5, 5], "superclass_children": null, "type": "singleton_method"}
{"body": null, "name": ["identifier", "make"], "object": ["constant", "Tool"], "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["singleton_method", "def self.create(name) new(name) end"], "rows": [6, 6], "superclass_children": null, "type": "singleton_method"}
{"body": null, "name": ["identifier", "find"], "object": ["constant", "Other"], "parameters": [["(", "("], ["identifier", "id"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["singleton_method", "def Tool.make; end"], "rows": [7, 7], "superclass_children": null, "type": "singleton_method"}
{"body": null, "name": ["identifier", "helper"], "object": ["identifier", "obj"], "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["singleton_method", "def Other::Place.find(id); end"], "rows": [8, 8], "superclass_children": null, "type": "singleton_method"}
{"body": null, "name": ["identifier", "top_level"], "object": null, "parameters": [["(", "("], ["identifier", "a"], [",", ","], ["optional_parameter", "b = 1"], [")", ")"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["class", "class Tool\n  class << self\n    # Builds "], "rows": [10, 10], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "on_main"], "object": ["self", "self"], "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def top_level(a, b = 1); end"], "rows": [11, 11], "superclass_children": null, "type": "singleton_method"}
{"bytes": 246, "case": "comments", "has_error": false, "node_count": 49, "sexp": "(program (comment) (comment) (comment) (class name: (constant) (comment) body: (body_statement (method name: (identifier)) (comment) (comment) (method name: (identifier)) (method name: (identifier)) (comment) (method name: (identifier)))) (comment) (class name: (constant)) (assignment left: (identifier) right: (integer)) (comment) (method name: (identifier)))", "walk_sha256": "69283cbcae8342bb8af20cb3c8fd102cf2199cf465b2cc094c2c96ce3f710097"}
{"body": ["body_statement", 7], "name": ["constant", "A"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["comment", "# attached to A"], "rows": [5, 14], "superclass_children": null, "type": "class"}
{"children": 0, "name": null, "named": false, "row": 5, "type": "class"}
{"body": null, "name": ["identifier", "one"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": null, "rows": [7, 7], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "two"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": ["comment", "# third"], "rows": [10, 10], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "three"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": ["method", "def two; end"], "rows": [12, 12], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "four"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "comment", "prev_sibling": ["comment", "# trailing"], "rows": [13, 13], "superclass_children": null, "type": "method"}
{"body": null, "name": ["constant", "B"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["comment", "=begin\nblock comment\n=end"], "rows": [18, 18], "superclass_children": null, "type": "class"}
{"children": 0, "name": null, "named": false, "row": 18, "type": "class"}
{"body": null, "name": ["identifier", "after_code"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["comment", "# not a doc"], "rows": [20, 20], "superclass_children": null, "type": "method"}
"##;

/// The recorded stdout of `p3_methods.py` (the last 20000 characters at most).
const REC_P3_METHODS: &str = r#"{"bytes": 245, "case": "parameters", "has_error": false, "node_count": 116, "sexp": "(program (method name: (identifier) parameters: (method_parameters (identifier) (optional_parameter name: (identifier) value: (integer)) (splat_parameter name: (identifier)) (keyword_parameter name: (identifier)) (keyword_parameter name: (identifier) value: (integer)) (hash_splat_parameter name: (identifier)) (block_parameter name: (identifier)))) (method name: (identifier) parameters: (method_parameters (identifier) (identifier))) (method name: (identifier) parameters: (method_parameters)) (method name: (identifier)) (method name: (identifier) parameters: (method_parameters (destructured_parameter (identifier) (identifier)) (identifier))) (method name: (identifier) parameters: (method_parameters (forward_parameter)) body: (call method: (identifier) arguments: (argument_list (forward_argument)))) (method name: (identifier) parameters: (method_parameters (hash_splat_nil))) (method name: (identifier) parameters: (method_parameters (splat_parameter) (hash_splat_parameter) (block_parameter))))", "walk_sha256": "3796603e1b05488806574966fe9fc52c75b85c69b976ff3b327db6b821cfe0eb"}
{"body": null, "name": ["identifier", "all_kinds"], "object": null, "parameters": [["(", "("], ["identifier", "a"], [",", ","], ["optional_parameter", "b = 2"], [",", ","], ["splat_parameter", "*rest"], [",", ","], ["keyword_parameter", "key:"], [",", ","], ["keyword_parameter", "opt: 3"], [",", ","], ["hash_splat_parameter", "**extra"], [",", ","], ["block_parameter", "&blk"], [")", ")"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": null, "rows": [0, 0], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "no_parens"], "object": null, "parameters": [["identifier", "a"], [",", ","], ["identifier", "b"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def all_kinds(a, b = 2, *rest, key:, opt"], "rows": [1, 2], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "empty_parens"], "object": null, "parameters": [["(", "("], [")", ")"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def no_parens a, b\nend"], "rows": [3, 3], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "none"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def empty_parens(); end"], "rows": [4, 4], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "destructured"], "object": null, "parameters": [["(", "("], ["destructured_parameter", "(a, b)"], [",", ","], ["identifier", "c"], [")", ")"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def none; end"], "rows": [5, 5], "superclass_children": null, "type": "method"}
{"body": ["call", 2], "name": ["identifier", "forward"], "object": null, "parameters": [["(", "("], ["forward_parameter", "..."], [")", ")"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def destructured((a, b), c); end"], "rows": [6, 6], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "no_kwargs"], "object": null, "parameters": [["(", "("], ["hash_splat_nil", "**nil"], [")", ")"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def forward(...) = target(...)"], "rows": [7, 7], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "anonymous"], "object": null, "parameters": [["(", "("], ["splat_parameter", "*"], [",", ","], ["hash_splat_parameter", "**"], [",", ","], ["block_parameter", "&"], [")", ")"]], "parent": "program", "parent_prev_sibling": null, "prev_sibling": ["method", "def no_kwargs(**nil); end"], "rows": [8, 8], "superclass_children": null, "type": "method"}
{"bytes": 320, "case": "method_names", "has_error": false, "node_count": 131, "sexp": "(program (class name: (constant) body: (body_statement (method name: (operator) parameters: (method_parameters (identifier))) (method name: (operator) parameters: (method_parameters (identifier))) (method name: (operator) parameters: (method_parameters (identifier) (identifier))) (method name: (operator) parameters: (method_parameters (identifier))) (method name: (operator)) (method name: (setter name: (identifier)) parameters: (method_parameters (identifier))) (method name: (identifier)) (method name: (identifier)) (method name: (constant)) (method name: (operator) parameters: (method_parameters (identifier))) (method name: (identifier) parameters: (method_parameters (identifier)) body: (binary left: (identifier) right: (integer))) (call method: (identifier) arguments: (argument_list (method name: (identifier)))) (call method: (identifier) arguments: (argument_list (simple_symbol)) block: (block body: (block_body (integer)))) (call method: (identifier) arguments: (argument_list (simple_symbol))) (alias name: (identifier) alias: (setter name: (identifier))))))", "walk_sha256": "910a0d425207c528eabff52f6e3686746e7137fadaabc4d80d74adbf439a315c"}
{"body": ["body_statement", 15], "name": ["constant", "Ops"], "object": null, "parameters": null, "parent": "program", "parent_prev_sibling": null, "prev_sibling": null, "rows": [0, 16], "superclass_children": null, "type": "class"}
{"children": 0, "name": null, "named": false, "row": 0, "type": "class"}
{"body": null, "name": ["operator", "=="], "object": null, "parameters": [["(", "("], ["identifier", "other"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": null, "rows": [1, 1], "superclass_children": null, "type": "method"}
{"body": null, "name": ["operator", "[]"], "object": null, "parameters": [["(", "("], ["identifier", "i"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def ==(other); end"], "rows": [2, 2], "superclass_children": null, "type": "method"}
{"body": null, "name": ["operator", "[]="], "object": null, "parameters": [["(", "("], ["identifier", "i"], [",", ","], ["identifier", "v"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def [](i); end"], "rows": [3, 3], "superclass_children": null, "type": "method"}
{"body": null, "name": ["operator", "+"], "object": null, "parameters": [["(", "("], ["identifier", "o"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def []=(i, v); end"], "rows": [4, 4], "superclass_children": null, "type": "method"}
{"body": null, "name": ["operator", "-@"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def +(o); end"], "rows": [5, 5], "superclass_children": null, "type": "method"}
{"body": null, "name": ["setter", "value="], "object": null, "parameters": [["(", "("], ["identifier", "v"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def -@; end"], "rows": [6, 6], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "empty?"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def value=(v); end"], "rows": [7, 7], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "save!"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def empty?; end"], "rows": [8, 8], "superclass_children": null, "type": "method"}
{"body": null, "name": ["constant", "Const"], "object": null, "parameters": null, "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def save!; end"], "rows": [9, 9], "superclass_children": null, "type": "method"}
{"body": null, "name": ["operator", "`"], "object": null, "parameters": [["(", "("], ["identifier", "cmd"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def Const; end"], "rows": [10, 10], "superclass_children": null, "type": "method"}
{"body": ["binary", 3], "name": ["identifier", "endless"], "object": null, "parameters": [["(", "("], ["identifier", "x"], [")", ")"]], "parent": "body_statement", "parent_prev_sibling": "constant", "prev_sibling": ["method", "def `(cmd); end"], "rows": [11, 11], "superclass_children": null, "type": "method"}
{"body": null, "name": ["identifier", "hidden"], "object": null, "parameters": null, "parent": "argument_list", "parent_prev_sibling": "identifier", "prev_sibling": null, "rows": [12, 12], "superclass_children": null, "type": "method"}
"#;

/// The recorded stdout of `p4_calls.py` (the last 20000 characters at most).
const REC_P4_CALLS: &str = r#"{"bytes": 349, "case": "receivers", "has_error": false, "node_count": 135, "sexp": "(program (class name: (constant) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (identifier) (call method: (identifier) arguments: (argument_list)) (call method: (identifier) arguments: (argument_list (integer))) (call receiver: (self) method: (identifier)) (call receiver: (call receiver: (self) method: (identifier)) method: (identifier)) (call receiver: (constant) method: (identifier) arguments: (argument_list (identifier))) (call receiver: (scope_resolution scope: (constant) name: (constant)) method: (identifier) arguments: (argument_list (identifier))) (call receiver: (scope_resolution name: (constant)) method: (identifier)) (call receiver: (identifier) method: (identifier)) (call receiver: (identifier) method: (identifier)) (call receiver: (instance_variable) method: (identifier) arguments: (argument_list (identifier))) (call receiver: (call receiver: (call receiver: (identifier) method: (identifier) arguments: (argument_list (block_argument (simple_symbol)))) method: (identifier)) method: (identifier) block: (block parameters: (block_parameters (identifier)) body: (block_body (call method: (identifier) arguments: (argument_list (identifier)))))) (call receiver: (string (string_content)) method: (identifier)) (call receiver: (constant) method: (identifier)) (scope_resolution scope: (constant) name: (constant)) (call receiver: (identifier) arguments: (argument_list)) (call receiver: (scope_resolution scope: (identifier) name: (constant)) method: (identifier)))))))", "walk_sha256": "a792ac687b10d6322de505abbf025e57f7dcd5fb8f882ac2e9bd3da2b4ec4272"}
{"arguments": ["(", ")"], "call": "helper()", "in": ["method", "run"], "method": ["identifier", "helper"], "receiver": null, "row": 3, "string_argument": null}
{"arguments": ["integer"], "call": "helper 1", "in": ["method", "run"], "method": ["identifier", "helper"], "receiver": null, "row": 4, "string_argument": null}
{"arguments": null, "call": "self.prepare", "in": ["method", "run"], "method": ["identifier", "prepare"], "receiver": ["self", "self"], "row": 5, "string_argument": null}
{"arguments": null, "call": "self.class.setup", "in": ["method", "run"], "method": ["identifier", "setup"], "receiver": ["call", "self.class"], "row": 6, "string_argument": null}
{"arguments": null, "call": "self.class", "in": ["method", "run"], "method": ["identifier", "class"], "receiver": ["self", "self"], "row": 6, "string_argument": null}
{"arguments": ["(", "identifier", ")"], "call": "Worker.new(job)", "in": ["method", "run"], "method": ["identifier", "new"], "receiver": ["constant", "Worker"], "row": 7, "string_argument": null}
{"arguments": ["(", "identifier", ")"], "call": "Jobs::Queue.push(job)", "in": ["method", "run"], "method": ["identifier", "push"], "receiver": ["scope_resolution", "Jobs::Queue"], "row": 8, "string_argument": null}
{"arguments": null, "call": "::Top.call", "in": ["method", "run"], "method": ["identifier", "call"], "receiver": ["scope_resolution", "::Top"], "row": 9, "string_argument": null}
{"arguments": null, "call": "job.perform", "in": ["method", "run"], "method": ["identifier", "perform"], "receiver": ["identifier", "job"], "row": 10, "string_argument": null}
{"arguments": null, "call": "job&.cancel", "in": ["method", "run"], "method": ["identifier", "cancel"], "receiver": ["identifier", "job"], "row": 11, "string_argument": null}
{"arguments": ["(", "identifier", ")"], "call": "@store.save(job)", "in": ["method", "run"], "method": ["identifier", "save"], "receiver": ["instance_variable", "@store"], "row": 12, "string_argument": null}
{"arguments": null, "call": "list.map(&:name).compact.each ", "in": ["method", "run"], "method": ["identifier", "each"], "receiver": ["call", "list.map(&:name).compact"], "row": 13, "string_argument": null}
{"arguments": null, "call": "list.map(&:name).compact", "in": ["method", "run"], "method": ["identifier", "compact"], "receiver": ["call", "list.map(&:name)"], "row": 13, "string_argument": null}
{"arguments": ["(", "block_argument", ")"], "call": "list.map(&:name)", "in": ["method", "run"], "method": ["identifier", "map"], "receiver": ["identifier", "list"], "row": 13, "string_argument": null}
{"arguments": ["(", "identifier", ")"], "call": "log(n)", "in": ["method", "run"], "method": ["identifier", "log"], "receiver": null, "row": 13, "string_argument": null}
{"arguments": null, "call": "\"text\".upcase", "in": ["method", "run"], "method": ["identifier", "upcase"], "receiver": ["string", "\"text\""], "row": 14, "string_argument": null}
{"arguments": null, "call": "Foo::bar", "in": ["method", "run"], "method": ["identifier", "bar"], "receiver": ["constant", "Foo"], "row": 15, "string_argument": null}
{"arguments": ["(", ")"], "call": "obj.()", "in": ["method", "run"], "method": null, "receiver": ["identifier", "obj"], "row": 17, "string_argument": null}
{"arguments": null, "call": "obj::Const.go", "in": ["method", "run"], "method": ["identifier", "go"], "receiver": ["scope_resolution", "obj::Const"], "row": 18, "string_argument": null}
{"bytes": 397, "case": "call_shapes", "has_error": false, "node_count": 181, "sexp": "(program (class name: (constant) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (super) (call method: (super) arguments: (argument_list (identifier))) (yield (argument_list (identifier))) (call method: (identifier) arguments: (argument_list (identifier))) (binary left: (identifier) right: (integer)) (unary operand: (identifier)) (element_reference object: (identifier) (integer)) (assignment left: (call receiver: (identifier) method: (identifier)) right: (integer)) (call receiver: (call receiver: (identifier) method: (identifier)) method: (identifier) arguments: (argument_list (integer))) (call method: (identifier) arguments: (argument_list (identifier)) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier))))) (assignment left: (identifier) right: (call receiver: (identifier) method: (identifier) block: (block parameters: (block_parameters (identifier)) body: (block_body (call receiver: (identifier) method: (identifier)))))) (if_modifier body: (return (argument_list (call method: (identifier) arguments: (argument_list (identifier))))) condition: (call receiver: (identifier) method: (identifier))) (call receiver: (lambda body: (block body: (block_body (call method: (identifier) arguments: (argument_list (integer)))))) method: (identifier)) (call receiver: (call receiver: (constant) method: (identifier)) method: (identifier)) (call receiver: (constant) method: (identifier) arguments: (argument_list (string (string_content)))) (call receiver: (string_array (bare_string (string_content)) (bare_string (string_content))) method: (identifier) arguments: (argument_list (block_argument (call method: (identifier) arguments: (argument_list (simple_symbol)))))) (call receiver: (identifier) method: (identifier) arguments: (argument_list (simple_symbol))) (identifier) (constant) (call method: (constant) arguments: (argument_list)) (call method: (constant) arguments: (argument_list (integer))))))))", "walk_sha256": "9ef612c3925893ad7941157b78f4ffa1ace7525acec910285e3638203019fd9f"}
{"arguments": ["(", "identifier", ")"], "call": "super(x)", "in": ["method", "go"], "method": ["super", "super"], "receiver": null, "row": 3, "string_argument": null}
{"arguments": ["identifier"], "call": "puts x", "in": ["method", "go"], "method": ["identifier", "puts"], "receiver": null, "row": 5, "string_argument": null}
{"assignment": "x.y = 2", "left": ["call", "x.y"], "right": ["integer", "2"], "row": 9}
{"arguments": null, "call": "x.y", "in": ["method", "go"], "method": ["identifier", "y"], "receiver": ["identifier", "x"], "row": 9, "string_argument": null}
{"arguments": ["(", "integer", ")"], "call": "foo.bar.baz(1)", "in": ["method", "go"], "method": ["identifier", "baz"], "receiver": ["call", "foo.bar"], "row": 10, "string_argument": null}
{"arguments": null, "call": "foo.bar", "in": ["method", "go"], "method": ["identifier", "bar"], "receiver": ["identifier", "foo"], "row": 10, "string_argument": null}
{"arguments": ["identifier"], "call": "foo x do |v| v.inner end", "in": ["method", "go"], "method": ["identifier", "foo"], "receiver": null, "row": 11, "string_argument": null}
{"arguments": null, "call": "v.inner", "in": ["method", "go"], "method": ["identifier", "inner"], "receiver": ["identifier", "v"], "row": 11, "string_argument": null}
{"assignment": "a = b.c { |d| d.e }", "left": ["identifier", "a"], "right": ["call", "b.c { |d| d.e }"], "row": 12}
{"arguments": null, "call": "b.c { |d| d.e }", "in": ["method", "go"], "method": ["identifier", "c"], "receiver": ["identifier", "b"], "row": 12, "string_argument": null}
{"arguments": null, "call": "d.e", "in": ["method", "go"], "method": ["identifier", "e"], "receiver": ["identifier", "d"], "row": 12, "string_argument": null}
{"arguments": ["(", "identifier", ")"], "call": "done(x)", "in": ["method", "go"], "method": ["identifier", "done"], "receiver": null, "row": 13, "string_argument": null}
{"arguments": null, "call": "x.nil?", "in": ["method", "go"], "method": ["identifier", "nil?"], "receiver": ["identifier", "x"], "row": 13, "string_argument": null}
{"arguments": null, "call": "-> { lam(1) }.call", "in": ["method", "go"], "method": ["identifier", "call"], "receiver": ["lambda", "-> { lam(1) }"], "row": 14, "string_argument": null}
{"arguments": ["(", "integer", ")"], "call": "lam(1)", "in": ["method", "go"], "method": ["identifier", "lam"], "receiver": null, "row": 14, "string_argument": null}
{"arguments": null, "call": "Foo.new.start", "in": ["method", "go"], "method": ["identifier", "start"], "receiver": ["call", "Foo.new"], "row": 15, "string_argument": null}
{"arguments": null, "call": "Foo.new", "in": ["method", "go"], "method": ["identifier", "new"], "receiver": ["constant", "Foo"], "row": 15, "string_argument": null}
{"arguments": ["string"], "call": "Kernel.puts \"k\"", "in": ["method", "go"], "method": ["identifier", "puts"], "receiver": ["constant", "Kernel"], "row": 16, "string_argument": "k"}
{"arguments": ["(", "block_argument", ")"], "call": "%w[a b].each(&method(:puts))", "in": ["method", "go"], "method": ["identifier", "each"], "receiver": ["string_array", "%w[a b]"], "row": 17, "string_argument": null}
{"arguments": ["(", "simple_symbol", ")"], "call": "method(:puts)", "in": ["method", "go"], "method": ["identifier", "method"], "receiver": null, "row": 17, "string_argument": null}
{"arguments": ["(", "simple_symbol", ")"], "call": "obj.method_missing(:m)", "in": ["method", "go"], "method": ["identifier", "method_missing"], "receiver": ["identifier", "obj"], "row": 18, "string_argument": null}
{"arguments": ["(", ")"], "call": "CONST_CALL()", "in": ["method", "go"], "method": ["constant", "CONST_CALL"], "receiver": null, "row": 21, "string_argument": null}
{"arguments": ["integer"], "call": "CapCall 1", "in": ["method", "go"], "method": ["constant", "CapCall"], "receiver": null, "row": 22, "string_argument": null}
"#;

/// The recorded stdout of `p5_mixins_assignments.py` (the last 20000 characters at most).
const REC_P5_MIXINS_ASSIGNMENTS: &str = r#"{"bytes": 393, "case": "mixins_and_requires", "has_error": false, "node_count": 116, "sexp": "(program (call method: (identifier) arguments: (argument_list (string (string_content)))) (call method: (identifier) arguments: (argument_list (string (string_content)))) (call method: (identifier) arguments: (argument_list (string (string_content)))) (call method: (identifier) arguments: (argument_list (string (string_content) (interpolation (identifier)) (string_content)))) (call method: (identifier) arguments: (argument_list (call receiver: (constant) method: (identifier) arguments: (argument_list (string (string_content)) (string (string_content)))))) (call method: (identifier) arguments: (argument_list (string (string_content)))) (class name: (constant) body: (body_statement (call method: (identifier) arguments: (argument_list (constant))) (call method: (identifier) arguments: (argument_list (constant) (scope_resolution scope: (constant) name: (constant)))) (call method: (identifier) arguments: (argument_list (scope_resolution name: (constant)))) (call method: (identifier) arguments: (argument_list (constant))) (call method: (identifier) arguments: (argument_list (identifier))) (call receiver: (self) method: (identifier) arguments: (argument_list (constant))) (method name: (identifier) body: (body_statement (call method: (identifier) arguments: (argument_list (string (string_content)))) (call method: (identifier) arguments: (argument_list (constant))))))))", "walk_sha256": "3b29e077d183d6f81da6b3d1162a52b9da69f2b1ad8828d3fca3e5cd3f444b78"}
{"arguments": ["string"], "call": "require \"json\"", "in": null, "method": ["identifier", "require"], "receiver": null, "row": 0, "string_argument": "json"}
{"arguments": ["string"], "call": "require_relative \"lib/helpers/", "in": null, "method": ["identifier", "require_relative"], "receiver": null, "row": 1, "string_argument": "lib/helpers/util"}
{"arguments": ["string"], "call": "require_relative 'single'", "in": null, "method": ["identifier", "require_relative"], "receiver": null, "row": 2, "string_argument": "single"}
{"arguments": ["string"], "call": "require_relative \"a#{b}c\"", "in": null, "method": ["identifier", "require_relative"], "receiver": null, "row": 3, "string_argument": "a"}
{"arguments": ["call"], "call": "require_relative File.join(\"x\"", "in": null, "method": ["identifier", "require_relative"], "receiver": null, "row": 4, "string_argument": null}
{"arguments": ["(", "string", ",", "string", ")"], "call": "File.join(\"x\", \"y\")", "in": null, "method": ["identifier", "join"], "receiver": ["constant", "File"], "row": 4, "string_argument": "x"}
{"arguments": ["(", "string", ")"], "call": "require_relative(\"paren/path.r", "in": null, "method": ["identifier", "require_relative"], "receiver": null, "row": 5, "string_argument": "paren/path.rb"}
{"arguments": ["constant"], "call": "include Comparable", "in": null, "method": ["identifier", "include"], "receiver": null, "row": 7, "string_argument": null}
{"arguments": ["constant", ",", "scope_resolution"], "call": "include Validations, Concerns:", "in": null, "method": ["identifier", "include"], "receiver": null, "row": 8, "string_argument": null}
{"arguments": ["scope_resolution"], "call": "extend ::Forwardable", "in": null, "method": ["identifier", "extend"], "receiver": null, "row": 9, "string_argument": null}
{"arguments": ["constant"], "call": "prepend Patch", "in": null, "method": ["identifier", "prepend"], "receiver": null, "row": 10, "string_argument": null}
{"arguments": ["identifier"], "call": "include mod_var", "in": null, "method": ["identifier", "include"], "receiver": null, "row": 11, "string_argument": null}
{"arguments": ["constant"], "call": "self.include Foo", "in": null, "method": ["identifier", "include"], "receiver": ["self", "self"], "row": 12, "string_argument": null}
{"arguments": ["string"], "call": "require_relative \"inner\"", "in": ["method", "load"], "method": ["identifier", "require_relative"], "receiver": null, "row": 14, "string_argument": "inner"}
{"arguments": ["constant"], "call": "include Late", "in": ["method", "load"], "method": ["identifier", "include"], "receiver": null, "row": 15, "string_argument": null}
{"bytes": 238, "case": "assignments", "has_error": false, "node_count": 118, "sexp": "(program (method name: (identifier) body: (body_statement (assignment left: (identifier) right: (call receiver: (constant) method: (identifier))) (assignment left: (identifier) right: (call receiver: (scope_resolution scope: (constant) name: (constant)) method: (identifier) arguments: (argument_list (integer)))) (assignment left: (identifier) right: (identifier)) (assignment left: (identifier) right: (call receiver: (identifier) method: (identifier))) (assignment left: (left_assignment_list (identifier) (identifier)) right: (right_assignment_list (call receiver: (constant) method: (identifier)) (integer))) (operator_assignment left: (identifier) right: (call receiver: (constant) method: (identifier))) (assignment left: (instance_variable) right: (call receiver: (constant) method: (identifier))) (assignment left: (identifier) right: (call receiver: (constant) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier)))))) (call receiver: (identifier) method: (identifier)) (call receiver: (identifier) method: (identifier) arguments: (argument_list (identifier))) (call receiver: (identifier) method: (identifier)) (if condition: (parenthesized_statements (assignment left: (identifier) right: (call receiver: (constant) method: (identifier)))) consequence: (then (call receiver: (identifier) method: (identifier)))))))", "walk_sha256": "cf762f2721d463847daf977e13ede87bdbed47c4c0d144b92abbfc9d81fe6ab1"}
{"assignment": "w = Worker.new", "left": ["identifier", "w"], "right": ["call", "Worker.new"], "row": 1}
{"arguments": null, "call": "Worker.new", "in": ["method", "build"], "method": ["identifier", "new"], "receiver": ["constant", "Worker"], "row": 1, "string_argument": null}
{"assignment": "q = Jobs::Queue.new(1)", "left": ["identifier", "q"], "right": ["call", "Jobs::Queue.new(1)"], "row": 2}
{"arguments": ["(", "integer", ")"], "call": "Jobs::Queue.new(1)", "in": ["method", "build"], "method": ["identifier", "new"], "receiver": ["scope_resolution", "Jobs::Queue"], "row": 2, "string_argument": null}
{"assignment": "n = compute", "left": ["identifier", "n"], "right": ["identifier", "compute"], "row": 3}
{"assignment": "s = w.other", "left": ["identifier", "s"], "right": ["call", "w.other"], "row": 4}
{"arguments": null, "call": "w.other", "in": ["method", "build"], "method": ["identifier", "other"], "receiver": ["identifier", "w"], "row": 4, "string_argument": null}
{"assignment": "a, b = Pair.new, 2", "left": ["left_assignment_list", "a, b"], "right": ["right_assignment_list", "Pair.new, 2"], "row": 5}
{"arguments": null, "call": "Pair.new", "in": ["method", "build"], "method": ["identifier", "new"], "receiver": ["constant", "Pair"], "row": 5, "string_argument": null}
{"arguments": null, "call": "Other.new", "in": ["method", "build"], "method": ["identifier", "new"], "receiver": ["constant", "Other"], "row": 6, "string_argument": null}
{"assignment": "@iv = Thing.new", "left": ["instance_variable", "@iv"], "right": ["call", "Thing.new"], "row": 7}
{"arguments": null, "call": "Thing.new", "in": ["method", "build"], "method": ["identifier", "new"], "receiver": ["constant", "Thing"], "row": 7, "string_argument": null}
{"assignment": "c = Thing.new do |t| t.go end", "left": ["identifier", "c"], "right": ["call", "Thing.new do |t| t.go end"], "row": 8}
{"arguments": null, "call": "Thing.new do |t| t.go end", "in": ["method", "build"], "method": ["identifier", "new"], "receiver": ["constant", "Thing"], "row": 8, "string_argument": null}
{"arguments": null, "call": "t.go", "in": ["method", "build"], "method": ["identifier", "go"], "receiver": ["identifier", "t"], "row": 8, "string_argument": null}
{"arguments": null, "call": "w.start", "in": ["method", "build"], "method": ["identifier", "start"], "receiver": ["identifier", "w"], "row": 9, "string_argument": null}
{"arguments": ["(", "identifier", ")"], "call": "q.push(n)", "in": ["method", "build"], "method": ["identifier", "push"], "receiver": ["identifier", "q"], "row": 10, "string_argument": null}
{"arguments": null, "call": "s.done", "in": ["method", "build"], "method": ["identifier", "done"], "receiver": ["identifier", "s"], "row": 11, "string_argument": null}
{"assignment": "z = Zed.new", "left": ["identifier", "z"], "right": ["call", "Zed.new"], "row": 12}
{"arguments": null, "call": "Zed.new", "in": ["method", "build"], "method": ["identifier", "new"], "receiver": ["constant", "Zed"], "row": 12, "string_argument": null}
{"arguments": null, "call": "z.go", "in": ["method", "build"], "method": ["identifier", "go"], "receiver": ["identifier", "z"], "row": 13, "string_argument": null}
"#;

/// The recorded stdout of `p6_scanner_and_broken.py` (the last 20000 characters at most).
const REC_P6_SCANNER_AND_BROKEN: &str = r#"{"bytes": 249, "case": "heredocs", "definitions": [["class", "Report", 0, 17], ["method", "text", 1, 16]], "error_nodes": 0, "has_error": false, "max_depth": 8, "missing_nodes": 0, "node_count": 58, "root": ["program", 0, 249, [0, 0], [18, 0]], "sexp": "(program (class name: (constant) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (assignment left: (identifier) right: (heredoc_beginning)) (heredoc_body (heredoc_content) (interpolation (call receiver: (identifier) method: (identifier))) (heredoc_content) (heredoc_end)) (assignment left: (identifier) right: (call receiver: (heredoc_beginning) method: (identifier))) (heredoc_body (heredoc_content) (heredoc_end)) (call method: (identifier) arguments: (argument_list (heredoc_beginning) (heredoc_beginning))) (heredoc_body (heredoc_content) (heredoc_end)) (heredoc_body (heredoc_content) (heredoc_end)) (binary left: (identifier) right: (identifier)))))))", "sexp_length": 725, "walk_sha256": "15789b6575bf36b7b217764b747501ad0afab875e206458cd566d63d59363d6d"}
{"bytes": 261, "case": "literals", "definitions": [["method", "lits", 0, 9]], "error_nodes": 0, "has_error": false, "max_depth": 9, "missing_nodes": 0, "node_count": 147, "root": ["program", 0, 261, [0, 0], [10, 0]], "sexp": "(program (method name: (identifier) body: (body_statement (assignment left: (identifier) right: (binary left: (string_array (bare_string (string_content)) (bare_string (string_content))) right: (symbol_array (bare_symbol (string_content)) (bare_symbol (string_content))))) (assignment left: (identifier) right: (binary left: (regex (string_content) (interpolation (identifier)) (string_content)) right: (regex (string_content)))) (assignment left: (identifier) right: (chained_string (string (string_content) (interpolation (call method: (identifier) arguments: (argument_list (integer)))) (string_content)) (string (string_content)))) (assignment left: (identifier) right: (right_assignment_list (simple_symbol) (delimited_symbol (string_content)) (subshell (string_content) (interpolation (identifier))))) (assignment left: (identifier) right: (right_assignment_list (character) (integer) (float) (rational (integer)) (complex (integer)))) (assignment left: (identifier) right: (hash (pair key: (hash_key_symbol) value: (integer)) (pair key: (string (string_content)) value: (integer)) (pair key: (simple_symbol) value: (integer)) (hash_splat_argument (identifier)))) (assignment left: (identifier) right: (conditional condition: (identifier) consequence: (identifier) alternative: (identifier))) (assignment left: (identifier) right: (binary left: (binary left: (identifier) right: (integer)) right: (identifier))))))", "sexp_length": 1420, "walk_sha256": "ad073a6236da21814e34f408eb6341c8d24f710f59abe9ed7427e05d0fae374b"}
{"bytes": 119, "case": "begin_end_and_data", "definitions": [["method", "visible", 4, 4]], "error_nodes": 0, "has_error": false, "max_depth": 2, "missing_nodes": 0, "node_count": 13, "root": ["program", 0, 119, [0, 0], [8, 0]], "sexp": "(program (comment) (begin_block (identifier)) (method name: (identifier)) (uninterpreted))", "sexp_length": 90, "walk_sha256": "d6824d9898c3fb75cf349f031699c034c8910ee8661c10deb55ec7a374d748df"}
{"bytes": 47, "case": "unclosed", "definitions": [], "error_nodes": 1, "has_error": true, "max_depth": 3, "missing_nodes": 0, "node_count": 20, "root": ["ERROR", 0, 47, [0, 0], [4, 0]], "sexp": "(ERROR (constant) (constant) (superclass (constant)) (identifier) (method_parameters (identifier)) (call method: (identifier) arguments: (argument_list (identifier))))", "sexp_length": 167, "walk_sha256": "3a175c19fd8b31be8733f44bca639a3158abf69c96b27ec1e177c29cc24fb82a"}
{"bytes": 60, "case": "stray_tokens", "definitions": [["class", "A", 0, 3], ["method", "f", 1, 1], ["method", "g", 2, 2], ["method", "h", 5, 5]], "error_nodes": 4, "has_error": true, "max_depth": 5, "missing_nodes": 0, "node_count": 28, "root": ["program", 0, 60, [0, 0], [6, 0]], "sexp": "(program (class name: (constant) (ERROR (method name: (identifier))) body: (body_statement (method name: (identifier) (ERROR)))) (ERROR (UNEXPECTED ' ')) (method name: (identifier)))", "sexp_length": 182, "walk_sha256": "db85af6827804bca3ff5a4526a85079e303a435bda7a69741fb843a2e0286cb2"}
{"bytes": 68, "case": "missing_end_then_more", "definitions": [["method", "f", 1, 5], ["class", "B", 6, 8], ["method", "k", 7, 7]], "error_nodes": 1, "has_error": true, "max_depth": 6, "missing_nodes": 0, "node_count": 25, "root": ["ERROR", 0, 68, [0, 0], [9, 0]], "sexp": "(ERROR (constant) (body_statement (method name: (identifier) body: (body_statement (if condition: (identifier) consequence: (then (identifier))))) (class name: (constant) body: (body_statement (method name: (identifier))))))", "sexp_length": 224, "walk_sha256": "4e32914cb5123273e379a8632074c5749508ae257d3acc30c40607f20c2eeff1"}
{"bytes": 50, "case": "erb_not_ruby", "definitions": [], "error_nodes": 2, "has_error": true, "max_depth": 6, "missing_nodes": 2, "node_count": 33, "root": ["program", 0, 50, [0, 0], [3, 0]], "sexp": "(program (ERROR) (if condition: (operator_assignment left: (identifier) (ERROR (string (string_content))) right: (call receiver: (identifier) method: (identifier) arguments: (argument_list (string (string_content))))) consequence: (then (binary left: (MISSING identifier) right: (string (string_content)))) (MISSING \"end\")))", "sexp_length": 324, "walk_sha256": "1a349fde15d0dd958c96203957b03a6464282dba157e15e08b0552d65c6b0e4b"}
{"bytes": 0, "case": "empty", "definitions": [], "error_nodes": 0, "has_error": false, "max_depth": 0, "missing_nodes": 0, "node_count": 1, "root": ["program", 0, 0, [0, 0], [0, 0]], "sexp": "(program)", "sexp_length": 9, "walk_sha256": "4ec8a9fdd0fd667f21be86db9358b2691208e7a889bc16c9c91648cf25a22fd8"}
{"bytes": 4, "case": "blank", "definitions": [], "error_nodes": 0, "has_error": false, "max_depth": 0, "missing_nodes": 0, "node_count": 1, "root": ["program", 4, 4, [2, 0], [2, 0]], "sexp": "(program)", "sexp_length": 9, "walk_sha256": "01f9543cce73895c7796c7faa0c6d2858253c48e58e5e47f635863503ff4a3ee"}
{"bytes": 30, "case": "comment_only", "definitions": [], "error_nodes": 0, "has_error": false, "max_depth": 1, "missing_nodes": 0, "node_count": 2, "root": ["program", 0, 30, [0, 0], [1, 0]], "sexp": "(program (comment))", "sexp_length": 19, "walk_sha256": "e4ee19730be89f9c648d86894a5e083cd0d5bcd2fc05daf8cf2644bb72f65871"}
{"bytes": 24, "case": "no_final_newline", "definitions": [["class", "A", 0, 0], ["method", "f", 0, 0]], "error_nodes": 0, "has_error": false, "max_depth": 4, "missing_nodes": 0, "node_count": 13, "root": ["program", 0, 24, [0, 0], [0, 24]], "sexp": "(program (class name: (constant) body: (body_statement (method name: (identifier)))))", "sexp_length": 85, "walk_sha256": "21042396c9a399e6b142255f06d34879ccaa819a9b907c2a6b0f570b4341a108"}
{"bytes": 51, "case": "crlf", "definitions": [["class", "A", 0, 5], ["method", "f", 2, 4]], "error_nodes": 0, "has_error": false, "max_depth": 7, "missing_nodes": 0, "node_count": 20, "root": ["program", 0, 51, [0, 0], [6, 0]], "sexp": "(program (class name: (constant) (comment) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (call method: (identifier) arguments: (argument_list (identifier))))))))", "sexp_length": 231, "walk_sha256": "7d855fcd2e2f96012032fbf5cbc81c83c03c29d535cc20f29a482912cd1c9a6b"}
{"bytes": 68, "case": "bom_and_non_ascii", "definitions": [["class", "Caf\u00e9", 1, 3], ["method", "na\u00efve", 2, 2]], "error_nodes": 0, "has_error": false, "max_depth": 7, "missing_nodes": 0, "node_count": 24, "root": ["program", 3, 68, [0, 3], [4, 0]], "sexp": "(program (comment) (class name: (constant) body: (body_statement (method name: (identifier) parameters: (method_parameters (identifier)) body: (body_statement (call method: (identifier) arguments: (argument_list (identifier))))))))", "sexp_length": 231, "walk_sha256": "7b9d76e58aa14f7b8519ad491970bd8d12b2aaa3623b559b81aac58229e6f29c"}
{"bytes": 45, "case": "tabs_and_form_feed", "definitions": [["class", "A", 0, 6], ["method", "f", 1, 3], ["method", "h", 5, 5]], "error_nodes": 0, "has_error": false, "max_depth": 7, "missing_nodes": 0, "node_count": 21, "root": ["program", 0, 45, [0, 0], [7, 0]], "sexp": "(program (class name: (constant) body: (body_statement (method name: (identifier) body: (body_statement (call method: (identifier) arguments: (argument_list)))) (method name: (identifier)))))", "sexp_length": 191, "walk_sha256": "46d53bfec7701183256acd8e3f3246622e1797ea6b30e22d141bf64e2a2d7925"}
{"bytes": 36, "case": "invalid_utf8", "definitions": [["class", "A", 1, 3], ["method", "f", 2, 2]], "error_nodes": 0, "has_error": false, "max_depth": 6, "missing_nodes": 0, "node_count": 18, "root": ["program", 0, 36, [0, 0], [4, 0]], "sexp": "(program (comment) (class name: (constant) body: (body_statement (method name: (identifier) body: (body_statement (string (string_content)))))))", "sexp_length": 144, "walk_sha256": "40b8474e481d74f5e570af5e6042f10cac03ad87d13464d94eeab08803de529a"}
{"bytes": 22, "case": "nul_byte", "definitions": [["method", "a", 0, 0]], "error_nodes": 2, "has_error": true, "max_depth": 3, "missing_nodes": 0, "node_count": 13, "root": ["program", 0, 22, [0, 0], [1, 0]], "sexp": "(program (method name: (identifier) (ERROR (UNEXPECTED '\\0')) body: (body_statement (identifier))))", "sexp_length": 99, "walk_sha256": "362f750c5959d747306d6e68b6acfd71d9f3b28feb9c2ab6bb331fec8f32bb11"}
{"bytes": 1101, "case": "deep_nesting", "definitions": [["method", "deep", 0, 122]], "error_nodes": 0, "has_error": false, "max_depth": 185, "missing_nodes": 0, "node_count": 732, "root": ["program", 0, 1101, [0, 0], [123, 0]], "sexp": "(program (method name: (identifier) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) body: (body_statement (call receiver: (identifier) method: (identifier) block: (do_block parameters: (block_parameters (identifier)) b", "sexp_length": 8285, "walk_sha256": "2f6c699ad089db886d6f6650aa8a1112be8be34e8759e50d82f7eb66bcf942c2"}
"#;
