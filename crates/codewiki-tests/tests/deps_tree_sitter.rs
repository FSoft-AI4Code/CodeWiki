//! Probe tests of the facade `codewiki::deps::ts` (the Python package `tree_sitter` 0.26.0).
//! Each test is one probe recorded on the Python package `tree-sitter`, translated to the facade's API; its
//! expected value is the probe's output recorded on the real library (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::{ts_c, ts_cpp, ts_rust, ts_scala};
use serde_json::{json, Value};

fn parse_with(language: &Language, source: &[u8]) -> Tree {
    let mut parser = Parser::new(language).expect("Parser(language)");
    parser.parse(source).expect("parser.parse(bytes)")
}

fn kind(node: Option<Node<'_>>) -> Value {
    match node {
        Some(n) => json!(n.kind()),
        None => Value::Null,
    }
}

fn types(nodes: &[Node<'_>]) -> Value {
    Value::Array(nodes.iter().map(|n| json!(n.kind())).collect())
}

fn point(p: Point) -> Value {
    json!([p.row, p.column])
}

/// `node.text.decode()`.
fn text(node: &Node<'_>) -> String {
    node.decode().expect("node.text.decode()")
}

/// The pre-order walk of the probes: a stack, children pushed reversed.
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

fn all_nodes<'t>(root: Node<'t>) -> Vec<Node<'t>> {
    walk(root).into_iter().map(|(n, _)| n).collect()
}

// --- p1_parse_walk.py ---------------------------------------------------------------------------

const P1_C_SOURCE: &str = "#include <stdio.h>

typedef struct Point { int x; int y; } Point;
static int counter = 0;
char *name = \"tak\";

int add(int a, int b) {
    return a + b;
}

void bump(Point *p) {
    counter = add(counter, p->x);
    printf(\"%d\\n\", counter);
}
";

const P1_CPP_SOURCE: &str = "namespace geo {
class Shape {
public:
    virtual double area() const = 0;
};
template <typename T> T twice(T v) { return v + v; }
}
";

const P1_RUST_SOURCE: &str = "use std::fmt;

pub struct Meter(pub f64);

impl fmt::Display for Meter {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, \"{}m\", self.0)
    }
}
";

fn p1_run(out: &mut Out, name: &str, language: Language, source: &str) {
    let tree = parse_with(&language, source.as_bytes());
    let root = tree.root_node();
    let nodes = walk(root);
    out.json(&json!({"case": name, "source": source, "node_count": nodes.len()}));
    for (node, depth) in nodes {
        let children = node.children();
        let raw = node.text();
        let shown = if raw.len() <= 40 {
            text(&node)
        } else {
            format!(
                "{}...",
                std::str::from_utf8(&raw[..40]).expect("text[:40].decode()")
            )
        };
        out.json(&json!({
            "depth": depth,
            "type": node.kind(),
            "start_byte": node.start_byte(),
            "end_byte": node.end_byte(),
            "start_point": point(node.start_point()),
            "end_point": point(node.end_point()),
            "text": shown,
            "children": types(&children),
            "named_children": types(&node.named_children()),
            "named_child_count": node.named_child_count(),
            "parent": kind(node.parent()),
            "prev_sibling": kind(node.prev_sibling()),
            "prev_named_sibling": kind(node.prev_named_sibling()),
            "is_error": node.is_error(),
            "is_missing": node.is_missing(),
            "has_error": node.has_error(),
        }));
    }
}

#[test]
fn p1_parse_walk() {
    let mut out = Out::default();
    p1_run(&mut out, "c", ts_c::language(), P1_C_SOURCE);
    p1_run(&mut out, "cpp", ts_cpp::language(), P1_CPP_SOURCE);
    p1_run(&mut out, "rust", ts_rust::language(), P1_RUST_SOURCE);
    assert_recorded("p1_parse_walk.py", &out, REC_P1_PARSE_WALK);
}

// --- p2_fields.py -------------------------------------------------------------------------------

const P2_FIELDS: [&str; 14] = [
    "name",
    "type",
    "parameters",
    "body",
    "declarator",
    "value",
    "function",
    "arguments",
    "trait",
    "left",
    "right",
    "return_type",
    "no_such_field",
    "",
];

fn p2_short(node: Option<Node<'_>>) -> Value {
    match node {
        None => Value::Null,
        Some(n) => json!({"type": n.kind(), "start_byte": n.start_byte(), "end_byte": n.end_byte(),
                          "text": text(&n)}),
    }
}

#[test]
fn p2_fields() {
    let cases: Vec<(&str, Language, String)> = vec![
        ("c", ts_c::language(), "int add(int a, int b) { return twice(a) + b; }\nint (*pick(void))(int);\n".to_string()),
        (
            "rust",
            ts_rust::language(),
            concat!(
                "impl Shape for Circle { fn area(&self, k: f64) -> f64 { k * self.r } }\n",
                "struct Pair { left: Left, right: Right }\n",
                "struct Tuple(Left, pub Right, Vec<Left>);\n",
                "fn make() -> Pair where Left: Clone { todo!() }\n"
            )
            .to_string(),
        ),
        (
            "scala",
            ts_scala::language(),
            concat!(
                "object M {\n  def add(x: Int)(y: Int)(implicit z: Ctx): Int = x + y\n  def one(a: String): Unit = ()\n",
                "  def none: Int = 1\n}\n"
            )
            .to_string(),
        ),
    ];
    let mut out = Out::default();
    for (name, language, source) in &cases {
        let tree = parse_with(language, source.as_bytes());
        let root = tree.root_node();
        out.json(&json!({"case": name, "source": source}));
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let mut found = serde_json::Map::new();
            for field in P2_FIELDS {
                let first = node.child_by_field_name(field);
                let every = node.children_by_field_name(field);
                if first.is_some() || !every.is_empty() {
                    let children: Vec<Value> = every.iter().map(|c| p2_short(Some(*c))).collect();
                    found.insert(
                        field.to_string(),
                        json!({"child": p2_short(first), "children": children}),
                    );
                }
            }
            if !found.is_empty() {
                out.json(&json!({"node": node.kind(), "start_byte": node.start_byte(), "end_byte": node.end_byte(),
                                 "fields": Value::Object(found)}));
            }
            for c in node.children().into_iter().rev() {
                stack.push(c);
            }
        }
        let mut leaf = root;
        while let Some(first) = leaf.children().first().copied() {
            leaf = first;
        }
        out.json(&json!({
            "leaf": leaf.kind(),
            "child": p2_short(leaf.child_by_field_name("name")),
            "children": types(&leaf.children_by_field_name("name")),
            "root_unknown_child": p2_short(root.child_by_field_name("no_such_field")),
            "root_unknown_children": types(&root.children_by_field_name("no_such_field")),
        }));
    }
    assert_recorded("p2_fields.py", &out, REC_P2_FIELDS);
}

// --- p3_errors.py -------------------------------------------------------------------------------

/// cpp.py `_count_parse_errors`.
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
fn p3_errors() {
    let c = ts_c::language;
    let cpp = ts_cpp::language;
    let rust = ts_rust::language;
    let cases: [(&str, fn() -> Language, &str); 14] = [
        ("c_clean", c, "int f(void) { return 0; }\n"),
        ("c_macro_typed_name", c, "API T name(int a) { return a; }\n"),
        ("c_split_macro_name", c, "int API f(void) { return 0; }\n"),
        (
            "c_macro_with_params",
            c,
            "int API g(int a, int b) { return a + b; }\n",
        ),
        ("c_missing_semicolon", c, "int x = 1\nint y = 2;\n"),
        ("c_unclosed", c, "void f(void) { if (x) { g();\n"),
        ("c_stray", c, "int a; @@ int b; $ }\n"),
        (
            "cpp_export_macro",
            cpp,
            "class MY_EXPORT Widget : public Base {\npublic:\n    MY_API void draw() const;\n};\n",
        ),
        (
            "cpp_macro_normalized",
            cpp,
            "class Widget : public Base {\npublic:\n    void draw() const;\n};\n",
        ),
        ("cpp_unclosed", cpp, "namespace a { int f() { return 1; }\n"),
        ("rust_stray", rust, "fn f() { let a = ; }\nfn g( {}\n"),
        ("c_only_garbage", c, "@@@ ### $$$\n"),
        ("c_empty", c, ""),
        ("c_blank", c, " \n\t\n"),
    ];
    let mut out = Out::default();
    for (name, language_fn, source) in cases {
        let tree = parse_with(&language_fn(), source.as_bytes());
        let root = tree.root_node();
        let mut flagged = Vec::new();
        let mut with_error = Vec::new();
        for (node, depth) in walk(root) {
            if node.has_error() {
                with_error.push(json!([depth, node.kind()]));
            }
            if node.is_error() || node.is_missing() {
                let parent = node.parent();
                let last_child_of_parent = match parent {
                    None => false,
                    Some(p) => {
                        let last = *p.children().last().expect("parent.children[-1]");
                        last.end_byte() == node.end_byte() && last.kind() == node.kind()
                    }
                };
                flagged.push(json!({
                    "depth": depth, "type": node.kind(), "text": text(&node),
                    "start_byte": node.start_byte(), "end_byte": node.end_byte(),
                    "start_point": point(node.start_point()), "end_point": point(node.end_point()),
                    "is_error": node.is_error(), "is_missing": node.is_missing(), "has_error": node.has_error(),
                    "children": types(&node.children()),
                    "named_children": types(&node.named_children()),
                    "parent": kind(parent),
                    "last_child_of_parent": last_child_of_parent,
                }));
            }
        }
        out.json(&json!({
            "case": name, "source": source,
            "root": {"type": root.kind(), "has_error": root.has_error(), "is_error": root.is_error(),
                     "is_missing": root.is_missing(), "start_byte": root.start_byte(), "end_byte": root.end_byte(),
                     "end_point": point(root.end_point()), "children": types(&root.children())},
            "count_parse_errors": count_parse_errors(root),
            "flagged": flagged,
            "has_error_nodes": with_error,
        }));
    }
    assert_recorded("p3_errors.py", &out, REC_P3_ERRORS);
}

// --- p4_positions_text.py -----------------------------------------------------------------------

/// Python's `str.splitlines()` (no keepends).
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

#[test]
fn p4_positions_text() {
    let c = ts_c::language;
    let rust = ts_rust::language;
    let cases: [(&str, fn() -> Language, &str); 11] = [
        (
            "c_non_ascii",
            c,
            "char *s = \"héllo 世界\"; int café = 1; /* \u{1f600} */ int after;\n",
        ),
        (
            "rust_non_ascii",
            rust,
            "fn grüße() -> &'static str { \"äöü\" } // ✓\nfn next() {}\n",
        ),
        (
            "c_crlf",
            c,
            "int a;\r\nint b;\r\n\r\nint c(void) {\r\n  return 1;\r\n}\r\n",
        ),
        ("c_lone_cr", c, "int a;\rint b;\rint c;\n"),
        (
            "c_form_feed_and_line_separator",
            c,
            "int a;\u{c}int b; /* x\u{2028}y */ int c;\u{b}\nint d;\n",
        ),
        ("c_tabs", c, "\tint\ta;\n\t\tint b;\n"),
        ("c_no_final_newline", c, "int a;\nint b;"),
        ("c_bom", c, "\u{feff}int a;\nint b;\n"),
        (
            "c_replacement_char",
            c,
            "int a\u{fffd};\nchar *s = \"\u{fffd}\u{fffd}\";\n",
        ),
        ("c_nul_byte", c, "int a;\u{0}\nint b;\n"),
        ("c_leading_blank_lines", c, "\n\n  int a;\n"),
    ];
    let mut out = Out::default();
    for (name, language_fn, source) in cases {
        let data = source.as_bytes();
        let tree = parse_with(&language_fn(), data);
        let root = tree.root_node();
        let lines = py_splitlines(source);
        let mut nodes = Vec::new();
        for (node, depth) in walk(root) {
            let raw = node.text();
            assert_eq!(raw, &data[node.start_byte()..node.end_byte()]);
            let (row0, row1) = (node.start_point().row, node.end_point().row);
            let decoded = text(&node);
            let hi = (row1 + 1).min(lines.len());
            let lo = row0.min(hi);
            nodes.push(json!({
                "depth": depth, "type": node.kind(),
                "start_byte": node.start_byte(), "end_byte": node.end_byte(),
                "start_point": point(node.start_point()), "end_point": point(node.end_point()),
                "text": decoded,
                "text_replace": node.decode_replace(),
                "text_len_bytes": raw.len(), "text_len_chars": decoded.chars().count(),
                "is_error": node.is_error(), "is_missing": node.is_missing(),
                "lines_slice": lines[lo..hi].join("\n"),
            }));
        }
        out.json(&json!({"case": name, "source": source, "source_len_bytes": data.len(),
                         "splitlines_count": lines.len(), "newline_count": data.iter().filter(|b| **b == b'\n').count(),
                         "root_has_error": root.has_error(), "nodes": nodes}));
    }
    assert_recorded("p4_positions_text.py", &out, REC_P4_POSITIONS_TEXT);
}

// --- p5_identity_reuse.py -----------------------------------------------------------------------

const P5_SOURCES: [&str; 4] = [
    "int add(int a, int b) { return a + b; }\n",
    "struct P { int x; };\nint broken( {\n",
    "",
    "static int n = 3;\nvoid f(void) { n++; }\n",
];

/// The whole tree as one string, built only from what the analyzers read.
fn sexp(node: Node<'_>) -> String {
    let children = node.children();
    if children.is_empty() {
        return if !node.is_missing() {
            node.kind().to_string()
        } else {
            format!("MISSING {}", node.kind())
        };
    }
    let inner: Vec<String> = children.into_iter().map(sexp).collect();
    format!("({} {})", node.kind(), inner.join(" "))
}

fn p5_root_only(source: &str) -> Tree {
    let mut parser = Parser::new(&ts_c::language()).expect("Parser(language)");
    parser.parse(source.as_bytes()).expect("parse")
}

#[test]
fn p5_identity_reuse() {
    let mut out = Out::default();
    let language = ts_c::language();
    let mut shared = Parser::new(&language).expect("Parser(language)");
    let sexp_of = |p: &mut Parser, s: &[u8]| sexp(p.parse(s).expect("parse").root_node());

    let first: Vec<String> = P5_SOURCES
        .iter()
        .map(|s| sexp_of(&mut shared, s.as_bytes()))
        .collect();
    let mut again: Vec<String> = P5_SOURCES
        .iter()
        .rev()
        .map(|s| sexp_of(&mut shared, s.as_bytes()))
        .collect();
    again.reverse();
    let fresh: Vec<String> = P5_SOURCES
        .iter()
        .map(|s| {
            sexp_of(
                &mut Parser::new(&language).expect("Parser(language)"),
                s.as_bytes(),
            )
        })
        .collect();
    out.json(
        &json!({"case": "parser_reuse", "sources": P5_SOURCES, "trees": first,
                     "same_on_reuse": first == again, "same_as_fresh_parser": first == fresh}),
    );

    let mut rust_parser = Parser::new(&ts_rust::language()).expect("Parser(language)");
    let c_tree = sexp_of(&mut shared, b"int a;\n");
    let rust_tree = sexp_of(&mut rust_parser, b"fn a() {}\n");
    let c_after = sexp_of(&mut shared, b"int a;\n");
    out.json(&json!({"case": "two_languages", "c": c_tree, "rust": rust_tree, "c_after": c_after}));

    // the types parse() and root_node hand back: fixed by the compiler here
    let tree: Tree = shared.parse(P5_SOURCES[0].as_bytes()).expect("parse");
    let root: Node<'_> = tree.root_node();
    let _children: Vec<Node<'_>> = root.children();
    let _named: Vec<Node<'_>> = root.named_children();
    let _text: &[u8] = root.text();
    let _type: &str = root.kind();
    let _id: usize = root.id();
    out.json(&json!({"case": "types", "tree_is_Tree": true, "root_is_Node": true, "children_is_list": true,
                     "named_children_is_list": true, "text_is_bytes": true, "type_is_str": true,
                     "id_is_int": true}));

    for (index, source) in P5_SOURCES.iter().enumerate() {
        let tree = shared.parse(source.as_bytes()).expect("parse");
        let root = tree.root_node();
        let nodes = all_nodes(root);
        let ids: std::collections::HashSet<usize> = nodes.iter().map(|n| n.id()).collect();
        let same_by_children = nodes.iter().all(|n| {
            let ch = n.children();
            ch.iter()
                .enumerate()
                .all(|(i, c)| c.id() == n.children()[i].id())
        });
        let same_by_parent = nodes.iter().all(|n| {
            n.children()
                .iter()
                .all(|c| c.parent().expect("c.parent").id() == n.id())
        });
        let same_by_named = nodes.iter().all(|n| {
            let all: std::collections::HashSet<usize> =
                n.children().iter().map(|k| k.id()).collect();
            n.named_children().iter().all(|c| all.contains(&c.id()))
        });
        let same_by_sibling = nodes.iter().all(|n| {
            let ch = n.children();
            (1..ch.len())
                .all(|i| ch[i].prev_sibling().expect("prev_sibling").id() == ch[i - 1].id())
        });
        let fn_node = root.children().first().copied();
        let field = fn_node.and_then(|f| f.child_by_field_name("declarator"));
        let same_by_field = match (field, fn_node) {
            (None, _) => true,
            (Some(f), Some(func)) => func.children().iter().any(|c| f.id() == c.id()),
            (Some(_), None) => unreachable!(),
        };
        out.json(
            &json!({"case": "node_id", "source_index": index, "node_count": nodes.len(),
                         "distinct_ids": ids.len(), "same_by_children": same_by_children,
                         "same_by_parent": same_by_parent, "same_by_named_children": same_by_named,
                         "same_by_prev_sibling": same_by_sibling, "same_by_field": same_by_field}),
        );
    }

    let tree = shared.parse(b"int x = 1\nint y;\n").expect("parse");
    let root = tree.root_node();
    let nodes = all_nodes(root);
    let missing: Vec<Value> = nodes
        .iter()
        .filter(|n| n.is_missing())
        .map(|n| json!([n.kind(), n.start_byte(), n.end_byte(), true, text(n)]))
        .collect();
    let leaf = *nodes
        .iter()
        .find(|n| n.children().is_empty())
        .expect("a leaf");
    out.json(&json!({"case": "truth", "all_nodes_true": true,
                     "missing_node": missing,
                     "root_parent_is_none": root.parent().is_none(),
                     "root_prev_sibling_is_none": root.prev_sibling().is_none(),
                     "root_prev_named_sibling_is_none": root.prev_named_sibling().is_none(),
                     "first_child_prev_sibling_is_none": root.children()[0].prev_sibling().is_none(),
                     "leaf": leaf.kind(), "leaf_children": types(&leaf.children()),
                     "leaf_named_children": types(&leaf.named_children()),
                     "leaf_named_child_count": leaf.named_child_count(),
                     "empty_children_is_false": leaf.children().is_empty()}));

    let kept_tree = p5_root_only(P5_SOURCES[3]);
    let kept = kept_tree.root_node();
    let names: Vec<String> = all_nodes(kept)
        .iter()
        .filter(|n| n.kind() == "identifier")
        .map(text)
        .collect();
    out.json(
        &json!({"case": "node_outlives_tree", "tree": sexp(kept), "text": text(&kept),
                     "end_point": point(kept.end_point()), "names": names}),
    );
    assert_recorded("p5_identity_reuse.py", &out, REC_P5_IDENTITY_REUSE);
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
    fn json(&mut self, value: &Value) {
        let line = dumps(value);
        self.print(&line);
    }
}

/// The recorder kept the last 20000 characters of a probe's stdout: compare the same tail.
fn assert_recorded(probe: &str, got: &Out, recorded: &str) {
    let chars: Vec<char> = got.0.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(20000)..].iter().collect();
    if tail != recorded {
        let g: Vec<&str> = tail.lines().collect();
        let r: Vec<&str> = recorded.lines().collect();
        for (i, (a, b)) in g.iter().zip(r.iter()).enumerate() {
            if a != b {
                panic!("{probe}: output differs from the recorded one at line {}\n got: {a}\nwant: {b}", i + 1);
            }
        }
        panic!(
            "{probe}: output differs from the recorded one: {} lines, recorded {} lines",
            g.len(),
            r.len()
        );
    }
}

// --- recorded output of the probes ---

/// The recorded stdout of `p1_parse_walk.py` (the last 20000 characters at most).
const REC_P1_PARSE_WALK: &str = r#"prev_sibling": "ordered_field_declaration_list", "start_byte": 40, "start_point": [2, 25], "text": ";", "type": ";"}
{"children": ["impl", "scoped_type_identifier", "for", "type_identifier", "declaration_list"], "depth": 1, "end_byte": 172, "end_point": [8, 1], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 3, "named_children": ["scoped_type_identifier", "type_identifier", "declaration_list"], "parent": "source_file", "prev_named_sibling": "struct_item", "prev_sibling": "struct_item", "start_byte": 43, "start_point": [4, 0], "text": "impl fmt::Display for Meter {\n    fn fmt...", "type": "impl_item"}
{"children": [], "depth": 2, "end_byte": 47, "end_point": [4, 4], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "impl_item", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 43, "start_point": [4, 0], "text": "impl", "type": "impl"}
{"children": ["identifier", "::", "type_identifier"], "depth": 2, "end_byte": 60, "end_point": [4, 17], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 2, "named_children": ["identifier", "type_identifier"], "parent": "impl_item", "prev_named_sibling": null, "prev_sibling": "impl", "start_byte": 48, "start_point": [4, 5], "text": "fmt::Display", "type": "scoped_type_identifier"}
{"children": [], "depth": 3, "end_byte": 51, "end_point": [4, 8], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 48, "start_point": [4, 5], "text": "fmt", "type": "identifier"}
{"children": [], "depth": 3, "end_byte": 53, "end_point": [4, 10], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": "identifier", "prev_sibling": "identifier", "start_byte": 51, "start_point": [4, 8], "text": "::", "type": "::"}
{"children": [], "depth": 3, "end_byte": 60, "end_point": [4, 17], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": "identifier", "prev_sibling": "::", "start_byte": 53, "start_point": [4, 10], "text": "Display", "type": "type_identifier"}
{"children": [], "depth": 2, "end_byte": 64, "end_point": [4, 21], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "impl_item", "prev_named_sibling": "scoped_type_identifier", "prev_sibling": "scoped_type_identifier", "start_byte": 61, "start_point": [4, 18], "text": "for", "type": "for"}
{"children": [], "depth": 2, "end_byte": 70, "end_point": [4, 27], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "impl_item", "prev_named_sibling": "scoped_type_identifier", "prev_sibling": "for", "start_byte": 65, "start_point": [4, 22], "text": "Meter", "type": "type_identifier"}
{"children": ["{", "function_item", "}"], "depth": 2, "end_byte": 172, "end_point": [8, 1], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 1, "named_children": ["function_item"], "parent": "impl_item", "prev_named_sibling": "type_identifier", "prev_sibling": "type_identifier", "start_byte": 71, "start_point": [4, 28], "text": "{\n    fn fmt(&self, f: &mut fmt::Formatt...", "type": "declaration_list"}
{"children": [], "depth": 3, "end_byte": 72, "end_point": [4, 29], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "declaration_list", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 71, "start_point": [4, 28], "text": "{", "type": "{"}
{"children": ["fn", "identifier", "parameters", "->", "scoped_type_identifier", "block"], "depth": 3, "end_byte": 170, "end_point": [7, 5], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 4, "named_children": ["identifier", "parameters", "scoped_type_identifier", "block"], "parent": "declaration_list", "prev_named_sibling": null, "prev_sibling": "{", "start_byte": 77, "start_point": [5, 4], "text": "fn fmt(&self, f: &mut fmt::Formatter) ->...", "type": "function_item"}
{"children": [], "depth": 4, "end_byte": 79, "end_point": [5, 6], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "function_item", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 77, "start_point": [5, 4], "text": "fn", "type": "fn"}
{"children": [], "depth": 4, "end_byte": 83, "end_point": [5, 10], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "function_item", "prev_named_sibling": null, "prev_sibling": "fn", "start_byte": 80, "start_point": [5, 7], "text": "fmt", "type": "identifier"}
{"children": ["(", "self_parameter", ",", "parameter", ")"], "depth": 4, "end_byte": 114, "end_point": [5, 41], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 2, "named_children": ["self_parameter", "parameter"], "parent": "function_item", "prev_named_sibling": "identifier", "prev_sibling": "identifier", "start_byte": 83, "start_point": [5, 10], "text": "(&self, f: &mut fmt::Formatter)", "type": "parameters"}
{"children": [], "depth": 5, "end_byte": 84, "end_point": [5, 11], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "parameters", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 83, "start_point": [5, 10], "text": "(", "type": "("}
{"children": ["&", "self"], "depth": 5, "end_byte": 89, "end_point": [5, 16], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 1, "named_children": ["self"], "parent": "parameters", "prev_named_sibling": null, "prev_sibling": "(", "start_byte": 84, "start_point": [5, 11], "text": "&self", "type": "self_parameter"}
{"children": [], "depth": 6, "end_byte": 85, "end_point": [5, 12], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "self_parameter", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 84, "start_point": [5, 11], "text": "&", "type": "&"}
{"children": [], "depth": 6, "end_byte": 89, "end_point": [5, 16], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "self_parameter", "prev_named_sibling": null, "prev_sibling": "&", "start_byte": 85, "start_point": [5, 12], "text": "self", "type": "self"}
{"children": [], "depth": 5, "end_byte": 90, "end_point": [5, 17], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "parameters", "prev_named_sibling": "self_parameter", "prev_sibling": "self_parameter", "start_byte": 89, "start_point": [5, 16], "text": ",", "type": ","}
{"children": ["identifier", ":", "reference_type"], "depth": 5, "end_byte": 113, "end_point": [5, 40], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 2, "named_children": ["identifier", "reference_type"], "parent": "parameters", "prev_named_sibling": "self_parameter", "prev_sibling": ",", "start_byte": 91, "start_point": [5, 18], "text": "f: &mut fmt::Formatter", "type": "parameter"}
{"children": [], "depth": 6, "end_byte": 92, "end_point": [5, 19], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "parameter", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 91, "start_point": [5, 18], "text": "f", "type": "identifier"}
{"children": [], "depth": 6, "end_byte": 93, "end_point": [5, 20], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "parameter", "prev_named_sibling": "identifier", "prev_sibling": "identifier", "start_byte": 92, "start_point": [5, 19], "text": ":", "type": ":"}
{"children": ["&", "mutable_specifier", "scoped_type_identifier"], "depth": 6, "end_byte": 113, "end_point": [5, 40], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 2, "named_children": ["mutable_specifier", "scoped_type_identifier"], "parent": "parameter", "prev_named_sibling": "identifier", "prev_sibling": ":", "start_byte": 94, "start_point": [5, 21], "text": "&mut fmt::Formatter", "type": "reference_type"}
{"children": [], "depth": 7, "end_byte": 95, "end_point": [5, 22], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "reference_type", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 94, "start_point": [5, 21], "text": "&", "type": "&"}
{"children": [], "depth": 7, "end_byte": 98, "end_point": [5, 25], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "reference_type", "prev_named_sibling": null, "prev_sibling": "&", "start_byte": 95, "start_point": [5, 22], "text": "mut", "type": "mutable_specifier"}
{"children": ["identifier", "::", "type_identifier"], "depth": 7, "end_byte": 113, "end_point": [5, 40], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 2, "named_children": ["identifier", "type_identifier"], "parent": "reference_type", "prev_named_sibling": "mutable_specifier", "prev_sibling": "mutable_specifier", "start_byte": 99, "start_point": [5, 26], "text": "fmt::Formatter", "type": "scoped_type_identifier"}
{"children": [], "depth": 8, "end_byte": 102, "end_point": [5, 29], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 99, "start_point": [5, 26], "text": "fmt", "type": "identifier"}
{"children": [], "depth": 8, "end_byte": 104, "end_point": [5, 31], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": "identifier", "prev_sibling": "identifier", "start_byte": 102, "start_point": [5, 29], "text": "::", "type": "::"}
{"children": [], "depth": 8, "end_byte": 113, "end_point": [5, 40], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": "identifier", "prev_sibling": "::", "start_byte": 104, "start_point": [5, 31], "text": "Formatter", "type": "type_identifier"}
{"children": [], "depth": 5, "end_byte": 114, "end_point": [5, 41], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "parameters", "prev_named_sibling": "parameter", "prev_sibling": "parameter", "start_byte": 113, "start_point": [5, 40], "text": ")", "type": ")"}
{"children": [], "depth": 4, "end_byte": 117, "end_point": [5, 44], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "function_item", "prev_named_sibling": "parameters", "prev_sibling": "parameters", "start_byte": 115, "start_point": [5, 42], "text": "->", "type": "->"}
{"children": ["identifier", "::", "type_identifier"], "depth": 4, "end_byte": 129, "end_point": [5, 56], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 2, "named_children": ["identifier", "type_identifier"], "parent": "function_item", "prev_named_sibling": "parameters", "prev_sibling": "->", "start_byte": 118, "start_point": [5, 45], "text": "fmt::Result", "type": "scoped_type_identifier"}
{"children": [], "depth": 5, "end_byte": 121, "end_point": [5, 48], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 118, "start_point": [5, 45], "text": "fmt", "type": "identifier"}
{"children": [], "depth": 5, "end_byte": 123, "end_point": [5, 50], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": "identifier", "prev_sibling": "identifier", "start_byte": 121, "start_point": [5, 48], "text": "::", "type": "::"}
{"children": [], "depth": 5, "end_byte": 129, "end_point": [5, 56], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "scoped_type_identifier", "prev_named_sibling": "identifier", "prev_sibling": "::", "start_byte": 123, "start_point": [5, 50], "text": "Result", "type": "type_identifier"}
{"children": ["{", "macro_invocation", "}"], "depth": 4, "end_byte": 170, "end_point": [7, 5], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 1, "named_children": ["macro_invocation"], "parent": "function_item", "prev_named_sibling": "scoped_type_identifier", "prev_sibling": "scoped_type_identifier", "start_byte": 130, "start_point": [5, 57], "text": "{\n        write!(f, \"{}m\", self.0)\n    }", "type": "block"}
{"children": [], "depth": 5, "end_byte": 131, "end_point": [5, 58], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "block", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 130, "start_point": [5, 57], "text": "{", "type": "{"}
{"children": ["identifier", "!", "token_tree"], "depth": 5, "end_byte": 164, "end_point": [6, 32], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 2, "named_children": ["identifier", "token_tree"], "parent": "block", "prev_named_sibling": null, "prev_sibling": "{", "start_byte": 140, "start_point": [6, 8], "text": "write!(f, \"{}m\", self.0)", "type": "macro_invocation"}
{"children": [], "depth": 6, "end_byte": 145, "end_point": [6, 13], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "macro_invocation", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 140, "start_point": [6, 8], "text": "write", "type": "identifier"}
{"children": [], "depth": 6, "end_byte": 146, "end_point": [6, 14], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "macro_invocation", "prev_named_sibling": "identifier", "prev_sibling": "identifier", "start_byte": 145, "start_point": [6, 13], "text": "!", "type": "!"}
{"children": ["(", "identifier", ",", "string_literal", ",", "self", ".", "integer_literal", ")"], "depth": 6, "end_byte": 164, "end_point": [6, 32], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 4, "named_children": ["identifier", "string_literal", "self", "integer_literal"], "parent": "macro_invocation", "prev_named_sibling": "identifier", "prev_sibling": "!", "start_byte": 146, "start_point": [6, 14], "text": "(f, \"{}m\", self.0)", "type": "token_tree"}
{"children": [], "depth": 7, "end_byte": 147, "end_point": [6, 15], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 146, "start_point": [6, 14], "text": "(", "type": "("}
{"children": [], "depth": 7, "end_byte": 148, "end_point": [6, 16], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": null, "prev_sibling": "(", "start_byte": 147, "start_point": [6, 15], "text": "f", "type": "identifier"}
{"children": [], "depth": 7, "end_byte": 149, "end_point": [6, 17], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": "identifier", "prev_sibling": "identifier", "start_byte": 148, "start_point": [6, 16], "text": ",", "type": ","}
{"children": ["\"", "string_content", "\""], "depth": 7, "end_byte": 155, "end_point": [6, 23], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 1, "named_children": ["string_content"], "parent": "token_tree", "prev_named_sibling": "identifier", "prev_sibling": ",", "start_byte": 150, "start_point": [6, 18], "text": "\"{}m\"", "type": "string_literal"}
{"children": [], "depth": 8, "end_byte": 151, "end_point": [6, 19], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "string_literal", "prev_named_sibling": null, "prev_sibling": null, "start_byte": 150, "start_point": [6, 18], "text": "\"", "type": "\""}
{"children": [], "depth": 8, "end_byte": 154, "end_point": [6, 22], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "string_literal", "prev_named_sibling": null, "prev_sibling": "\"", "start_byte": 151, "start_point": [6, 19], "text": "{}m", "type": "string_content"}
{"children": [], "depth": 8, "end_byte": 155, "end_point": [6, 23], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "string_literal", "prev_named_sibling": "string_content", "prev_sibling": "string_content", "start_byte": 154, "start_point": [6, 22], "text": "\"", "type": "\""}
{"children": [], "depth": 7, "end_byte": 156, "end_point": [6, 24], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": "string_literal", "prev_sibling": "string_literal", "start_byte": 155, "start_point": [6, 23], "text": ",", "type": ","}
{"children": [], "depth": 7, "end_byte": 161, "end_point": [6, 29], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": "string_literal", "prev_sibling": ",", "start_byte": 157, "start_point": [6, 25], "text": "self", "type": "self"}
{"children": [], "depth": 7, "end_byte": 162, "end_point": [6, 30], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": "self", "prev_sibling": "self", "start_byte": 161, "start_point": [6, 29], "text": ".", "type": "."}
{"children": [], "depth": 7, "end_byte": 163, "end_point": [6, 31], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": "self", "prev_sibling": ".", "start_byte": 162, "start_point": [6, 30], "text": "0", "type": "integer_literal"}
{"children": [], "depth": 7, "end_byte": 164, "end_point": [6, 32], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "token_tree", "prev_named_sibling": "integer_literal", "prev_sibling": "integer_literal", "start_byte": 163, "start_point": [6, 31], "text": ")", "type": ")"}
{"children": [], "depth": 5, "end_byte": 170, "end_point": [7, 5], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "block", "prev_named_sibling": "macro_invocation", "prev_sibling": "macro_invocation", "start_byte": 169, "start_point": [7, 4], "text": "}", "type": "}"}
{"children": [], "depth": 3, "end_byte": 172, "end_point": [8, 1], "has_error": false, "is_error": false, "is_missing": false, "named_child_count": 0, "named_children": [], "parent": "declaration_list", "prev_named_sibling": "function_item", "prev_sibling": "function_item", "start_byte": 171, "start_point": [8, 0], "text": "}", "type": "}"}
"#;

/// The recorded stdout of `p2_fields.py` (the last 20000 characters at most).
const REC_P2_FIELDS: &str = r#"{"case": "c", "source": "int add(int a, int b) { return twice(a) + b; }\nint (*pick(void))(int);\n"}
{"end_byte": 46, "fields": {"body": {"child": {"end_byte": 46, "start_byte": 22, "text": "{ return twice(a) + b; }", "type": "compound_statement"}, "children": [{"end_byte": 46, "start_byte": 22, "text": "{ return twice(a) + b; }", "type": "compound_statement"}]}, "declarator": {"child": {"end_byte": 21, "start_byte": 4, "text": "add(int a, int b)", "type": "function_declarator"}, "children": [{"end_byte": 21, "start_byte": 4, "text": "add(int a, int b)", "type": "function_declarator"}]}, "type": {"child": {"end_byte": 3, "start_byte": 0, "text": "int", "type": "primitive_type"}, "children": [{"end_byte": 3, "start_byte": 0, "text": "int", "type": "primitive_type"}]}}, "node": "function_definition", "start_byte": 0}
{"end_byte": 21, "fields": {"declarator": {"child": {"end_byte": 7, "start_byte": 4, "text": "add", "type": "identifier"}, "children": [{"end_byte": 7, "start_byte": 4, "text": "add", "type": "identifier"}]}, "parameters": {"child": {"end_byte": 21, "start_byte": 7, "text": "(int a, int b)", "type": "parameter_list"}, "children": [{"end_byte": 21, "start_byte": 7, "text": "(int a, int b)", "type": "parameter_list"}]}}, "node": "function_declarator", "start_byte": 4}
{"end_byte": 13, "fields": {"declarator": {"child": {"end_byte": 13, "start_byte": 12, "text": "a", "type": "identifier"}, "children": [{"end_byte": 13, "start_byte": 12, "text": "a", "type": "identifier"}]}, "type": {"child": {"end_byte": 11, "start_byte": 8, "text": "int", "type": "primitive_type"}, "children": [{"end_byte": 11, "start_byte": 8, "text": "int", "type": "primitive_type"}]}}, "node": "parameter_declaration", "start_byte": 8}
{"end_byte": 20, "fields": {"declarator": {"child": {"end_byte": 20, "start_byte": 19, "text": "b", "type": "identifier"}, "children": [{"end_byte": 20, "start_byte": 19, "text": "b", "type": "identifier"}]}, "type": {"child": {"end_byte": 18, "start_byte": 15, "text": "int", "type": "primitive_type"}, "children": [{"end_byte": 18, "start_byte": 15, "text": "int", "type": "primitive_type"}]}}, "node": "parameter_declaration", "start_byte": 15}
{"end_byte": 43, "fields": {"left": {"child": {"end_byte": 39, "start_byte": 31, "text": "twice(a)", "type": "call_expression"}, "children": [{"end_byte": 39, "start_byte": 31, "text": "twice(a)", "type": "call_expression"}]}, "right": {"child": {"end_byte": 43, "start_byte": 42, "text": "b", "type": "identifier"}, "children": [{"end_byte": 43, "start_byte": 42, "text": "b", "type": "identifier"}]}}, "node": "binary_expression", "start_byte": 31}
{"end_byte": 39, "fields": {"arguments": {"child": {"end_byte": 39, "start_byte": 36, "text": "(a)", "type": "argument_list"}, "children": [{"end_byte": 39, "start_byte": 36, "text": "(a)", "type": "argument_list"}]}, "function": {"child": {"end_byte": 36, "start_byte": 31, "text": "twice", "type": "identifier"}, "children": [{"end_byte": 36, "start_byte": 31, "text": "twice", "type": "identifier"}]}}, "node": "call_expression", "start_byte": 31}
{"end_byte": 70, "fields": {"declarator": {"child": {"end_byte": 69, "start_byte": 51, "text": "(*pick(void))(int)", "type": "function_declarator"}, "children": [{"end_byte": 69, "start_byte": 51, "text": "(*pick(void))(int)", "type": "function_declarator"}]}, "type": {"child": {"end_byte": 50, "start_byte": 47, "text": "int", "type": "primitive_type"}, "children": [{"end_byte": 50, "start_byte": 47, "text": "int", "type": "primitive_type"}]}}, "node": "declaration", "start_byte": 47}
{"end_byte": 69, "fields": {"declarator": {"child": {"end_byte": 64, "start_byte": 51, "text": "(*pick(void))", "type": "parenthesized_declarator"}, "children": [{"end_byte": 64, "start_byte": 51, "text": "(*pick(void))", "type": "parenthesized_declarator"}]}, "parameters": {"child": {"end_byte": 69, "start_byte": 64, "text": "(int)", "type": "parameter_list"}, "children": [{"end_byte": 69, "start_byte": 64, "text": "(int)", "type": "parameter_list"}]}}, "node": "function_declarator", "start_byte": 51}
{"end_byte": 63, "fields": {"declarator": {"child": {"end_byte": 63, "start_byte": 53, "text": "pick(void)", "type": "function_declarator"}, "children": [{"end_byte": 63, "start_byte": 53, "text": "pick(void)", "type": "function_declarator"}]}}, "node": "pointer_declarator", "start_byte": 52}
{"end_byte": 63, "fields": {"declarator": {"child": {"end_byte": 57, "start_byte": 53, "text": "pick", "type": "identifier"}, "children": [{"end_byte": 57, "start_byte": 53, "text": "pick", "type": "identifier"}]}, "parameters": {"child": {"end_byte": 63, "start_byte": 57, "text": "(void)", "type": "parameter_list"}, "children": [{"end_byte": 63, "start_byte": 57, "text": "(void)", "type": "parameter_list"}]}}, "node": "function_declarator", "start_byte": 53}
{"end_byte": 62, "fields": {"type": {"child": {"end_byte": 62, "start_byte": 58, "text": "void", "type": "primitive_type"}, "children": [{"end_byte": 62, "start_byte": 58, "text": "void", "type": "primitive_type"}]}}, "node": "parameter_declaration", "start_byte": 58}
{"end_byte": 68, "fields": {"type": {"child": {"end_byte": 68, "start_byte": 65, "text": "int", "type": "primitive_type"}, "children": [{"end_byte": 68, "start_byte": 65, "text": "int", "type": "primitive_type"}]}}, "node": "parameter_declaration", "start_byte": 65}
{"child": null, "children": [], "leaf": "primitive_type", "root_unknown_child": null, "root_unknown_children": []}
{"case": "rust", "source": "impl Shape for Circle { fn area(&self, k: f64) -> f64 { k * self.r } }\nstruct Pair { left: Left, right: Right }\nstruct Tuple(Left, pub Right, Vec<Left>);\nfn make() -> Pair where Left: Clone { todo!() }\n"}
{"end_byte": 70, "fields": {"body": {"child": {"end_byte": 70, "start_byte": 22, "text": "{ fn area(&self, k: f64) -> f64 { k * self.r } }", "type": "declaration_list"}, "children": [{"end_byte": 70, "start_byte": 22, "text": "{ fn area(&self, k: f64) -> f64 { k * self.r } }", "type": "declaration_list"}]}, "trait": {"child": {"end_byte": 10, "start_byte": 5, "text": "Shape", "type": "type_identifier"}, "children": [{"end_byte": 10, "start_byte": 5, "text": "Shape", "type": "type_identifier"}]}, "type": {"child": {"end_byte": 21, "start_byte": 15, "text": "Circle", "type": "type_identifier"}, "children": [{"end_byte": 21, "start_byte": 15, "text": "Circle", "type": "type_identifier"}]}}, "node": "impl_item", "start_byte": 0}
{"end_byte": 68, "fields": {"body": {"child": {"end_byte": 68, "start_byte": 54, "text": "{ k * self.r }", "type": "block"}, "children": [{"end_byte": 68, "start_byte": 54, "text": "{ k * self.r }", "type": "block"}]}, "name": {"child": {"end_byte": 31, "start_byte": 27, "text": "area", "type": "identifier"}, "children": [{"end_byte": 31, "start_byte": 27, "text": "area", "type": "identifier"}]}, "parameters": {"child": {"end_byte": 46, "start_byte": 31, "text": "(&self, k: f64)", "type": "parameters"}, "children": [{"end_byte": 46, "start_byte": 31, "text": "(&self, k: f64)", "type": "parameters"}]}, "return_type": {"child": {"end_byte": 53, "start_byte": 50, "text": "f64", "type": "primitive_type"}, "children": [{"end_byte": 53, "start_byte": 50, "text": "f64", "type": "primitive_type"}]}}, "node": "function_item", "start_byte": 24}
{"end_byte": 45, "fields": {"type": {"child": {"end_byte": 45, "start_byte": 42, "text": "f64", "type": "primitive_type"}, "children": [{"end_byte": 45, "start_byte": 42, "text": "f64", "type": "primitive_type"}]}}, "node": "parameter", "start_byte": 39}
{"end_byte": 66, "fields": {"left": {"child": {"end_byte": 57, "start_byte": 56, "text": "k", "type": "identifier"}, "children": [{"end_byte": 57, "start_byte": 56, "text": "k", "type": "identifier"}]}, "right": {"child": {"end_byte": 66, "start_byte": 60, "text": "self.r", "type": "field_expression"}, "children": [{"end_byte": 66, "start_byte": 60, "text": "self.r", "type": "field_expression"}]}}, "node": "binary_expression", "start_byte": 56}
{"end_byte": 66, "fields": {"value": {"child": {"end_byte": 64, "start_byte": 60, "text": "self", "type": "self"}, "children": [{"end_byte": 64, "start_byte": 60, "text": "self", "type": "self"}]}}, "node": "field_expression", "start_byte": 60}
{"end_byte": 111, "fields": {"body": {"child": {"end_byte": 111, "start_byte": 83, "text": "{ left: Left, right: Right }", "type": "field_declaration_list"}, "children": [{"end_byte": 111, "start_byte": 83, "text": "{ left: Left, right: Right }", "type": "field_declaration_list"}]}, "name": {"child": {"end_byte": 82, "start_byte": 78, "text": "Pair", "type": "type_identifier"}, "children": [{"end_byte": 82, "start_byte": 78, "text": "Pair", "type": "type_identifier"}]}}, "node": "struct_item", "start_byte": 71}
{"end_byte": 95, "fields": {"name": {"child": {"end_byte": 89, "start_byte": 85, "text": "left", "type": "field_identifier"}, "children": [{"end_byte": 89, "start_byte": 85, "text": "left", "type": "field_identifier"}]}, "type": {"child": {"end_byte": 95, "start_byte": 91, "text": "Left", "type": "type_identifier"}, "children": [{"end_byte": 95, "start_byte": 91, "text": "Left", "type": "type_identifier"}]}}, "node": "field_declaration", "start_byte": 85}
{"end_byte": 109, "fields": {"name": {"child": {"end_byte": 102, "start_byte": 97, "text": "right", "type": "field_identifier"}, "children": [{"end_byte": 102, "start_byte": 97, "text": "right", "type": "field_identifier"}]}, "type": {"child": {"end_byte": 109, "start_byte": 104, "text": "Right", "type": "type_identifier"}, "children": [{"end_byte": 109, "start_byte": 104, "text": "Right", "type": "type_identifier"}]}}, "node": "field_declaration", "start_byte": 97}
{"end_byte": 153, "fields": {"body": {"child": {"end_byte": 152, "start_byte": 124, "text": "(Left, pub Right, Vec<Left>)", "type": "ordered_field_declaration_list"}, "children": [{"end_byte": 152, "start_byte": 124, "text": "(Left, pub Right, Vec<Left>)", "type": "ordered_field_declaration_list"}]}, "name": {"child": {"end_byte": 124, "start_byte": 119, "text": "Tuple", "type": "type_identifier"}, "children": [{"end_byte": 124, "start_byte": 119, "text": "Tuple", "type": "type_identifier"}]}}, "node": "struct_item", "start_byte": 112}
{"end_byte": 152, "fields": {"type": {"child": {"end_byte": 129, "start_byte": 125, "text": "Left", "type": "type_identifier"}, "children": [{"end_byte": 129, "start_byte": 125, "text": "Left", "type": "type_identifier"}, {"end_byte": 140, "start_byte": 135, "text": "Right", "type": "type_identifier"}, {"end_byte": 151, "start_byte": 142, "text": "Vec<Left>", "type": "generic_type"}]}}, "node": "ordered_field_declaration_list", "start_byte": 124}
{"end_byte": 151, "fields": {"type": {"child": {"end_byte": 145, "start_byte": 142, "text": "Vec", "type": "type_identifier"}, "children": [{"end_byte": 145, "start_byte": 142, "text": "Vec", "type": "type_identifier"}]}}, "node": "generic_type", "start_byte": 142}
{"end_byte": 201, "fields": {"body": {"child": {"end_byte": 201, "start_byte": 190, "text": "{ todo!() }", "type": "block"}, "children": [{"end_byte": 201, "start_byte": 190, "text": "{ todo!() }", "type": "block"}]}, "name": {"child": {"end_byte": 161, "start_byte": 157, "text": "make", "type": "identifier"}, "children": [{"end_byte": 161, "start_byte": 157, "text": "make", "type": "identifier"}]}, "parameters": {"child": {"end_byte": 163, "start_byte": 161, "text": "()", "type": "parameters"}, "children": [{"end_byte": 163, "start_byte": 161, "text": "()", "type": "parameters"}]}, "return_type": {"child": {"end_byte": 171, "start_byte": 167, "text": "Pair", "type": "type_identifier"}, "children": [{"end_byte": 171, "start_byte": 167, "text": "Pair", "type": "type_identifier"}]}}, "node": "function_item", "start_byte": 154}
{"end_byte": 189, "fields": {"left": {"child": {"end_byte": 182, "start_byte": 178, "text": "Left", "type": "type_identifier"}, "children": [{"end_byte": 182, "start_byte": 178, "text": "Left", "type": "type_identifier"}]}}, "node": "where_predicate", "start_byte": 178}
{"child": null, "children": [], "leaf": "impl", "root_unknown_child": null, "root_unknown_children": []}
{"case": "scala", "source": "object M {\n  def add(x: Int)(y: Int)(implicit z: Ctx): Int = x + y\n  def one(a: String): Unit = ()\n  def none: Int = 1\n}\n"}
{"end_byte": 120, "fields": {"body": {"child": {"end_byte": 120, "start_byte": 9, "text": "{\n  def add(x: Int)(y: Int)(implicit z: Ctx): Int = x + y\n  def one(a: String): Unit = ()\n  def none: Int = 1\n}", "type": "template_body"}, "children": [{"end_byte": 120, "start_byte": 9, "text": "{\n  def add(x: Int)(y: Int)(implicit z: Ctx): Int = x + y\n  def one(a: String): Unit = ()\n  def none: Int = 1\n}", "type": "template_body"}]}, "name": {"child": {"end_byte": 8, "start_byte": 7, "text": "M", "type": "identifier"}, "children": [{"end_byte": 8, "start_byte": 7, "text": "M", "type": "identifier"}]}}, "node": "object_definition", "start_byte": 0}
{"end_byte": 66, "fields": {"body": {"child": {"end_byte": 66, "start_byte": 61, "text": "x + y", "type": "infix_expression"}, "children": [{"end_byte": 66, "start_byte": 61, "text": "x + y", "type": "infix_expression"}]}, "name": {"child": {"end_byte": 20, "start_byte": 17, "text": "add", "type": "identifier"}, "children": [{"end_byte": 20, "start_byte": 17, "text": "add", "type": "identifier"}]}, "parameters": {"child": {"end_byte": 28, "start_byte": 20, "text": "(x: Int)", "type": "parameters"}, "children": [{"end_byte": 28, "start_byte": 20, "text": "(x: Int)", "type": "parameters"}, {"end_byte": 36, "start_byte": 28, "text": "(y: Int)", "type": "parameters"}, {"end_byte": 53, "start_byte": 36, "text": "(implicit z: Ctx)", "type": "parameters"}]}, "return_type": {"child": {"end_byte": 58, "start_byte": 55, "text": "Int", "type": "type_identifier"}, "children": [{"end_byte": 58, "start_byte": 55, "text": "Int", "type": "type_identifier"}]}}, "node": "function_definition", "start_byte": 13}
{"end_byte": 27, "fields": {"name": {"child": {"end_byte": 22, "start_byte": 21, "text": "x", "type": "identifier"}, "children": [{"end_byte": 22, "start_byte": 21, "text": "x", "type": "identifier"}]}, "type": {"child": {"end_byte": 27, "start_byte": 24, "text": "Int", "type": "type_identifier"}, "children": [{"end_byte": 27, "start_byte": 24, "text": "Int", "type": "type_identifier"}]}}, "node": "parameter", "start_byte": 21}
{"end_byte": 35, "fields": {"name": {"child": {"end_byte": 30, "start_byte": 29, "text": "y", "type": "identifier"}, "children": [{"end_byte": 30, "start_byte": 29, "text": "y", "type": "identifier"}]}, "type": {"child": {"end_byte": 35, "start_byte": 32, "text": "Int", "type": "type_identifier"}, "children": [{"end_byte": 35, "start_byte": 32, "text": "Int", "type": "type_identifier"}]}}, "node": "parameter", "start_byte": 29}
{"end_byte": 52, "fields": {"name": {"child": {"end_byte": 47, "start_byte": 46, "text": "z", "type": "identifier"}, "children": [{"end_byte": 47, "start_byte": 46, "text": "z", "type": "identifier"}]}, "type": {"child": {"end_byte": 52, "start_byte": 49, "text": "Ctx", "type": "type_identifier"}, "children": [{"end_byte": 52, "start_byte": 49, "text": "Ctx", "type": "type_identifier"}]}}, "node": "parameter", "start_byte": 46}
{"end_byte": 66, "fields": {"left": {"child": {"end_byte": 62, "start_byte": 61, "text": "x", "type": "identifier"}, "children": [{"end_byte": 62, "start_byte": 61, "text": "x", "type": "identifier"}]}, "right": {"child": {"end_byte": 66, "start_byte": 65, "text": "y", "type": "identifier"}, "children": [{"end_byte": 66, "start_byte": 65, "text": "y", "type": "identifier"}]}}, "node": "infix_expression", "start_byte": 61}
{"end_byte": 98, "fields": {"body": {"child": {"end_byte": 98, "start_byte": 96, "text": "()", "type": "unit"}, "children": [{"end_byte": 98, "start_byte": 96, "text": "()", "type": "unit"}]}, "name": {"child": {"end_byte": 76, "start_byte": 73, "text": "one", "type": "identifier"}, "children": [{"end_byte": 76, "start_byte": 73, "text": "one", "type": "identifier"}]}, "parameters": {"child": {"end_byte": 87, "start_byte": 76, "text": "(a: String)", "type": "parameters"}, "children": [{"end_byte": 87, "start_byte": 76, "text": "(a: String)", "type": "parameters"}]}, "return_type": {"child": {"end_byte": 93, "start_byte": 89, "text": "Unit", "type": "type_identifier"}, "children": [{"end_byte": 93, "start_byte": 89, "text": "Unit", "type": "type_identifier"}]}}, "node": "function_definition", "start_byte": 69}
{"end_byte": 86, "fields": {"name": {"child": {"end_byte": 78, "start_byte": 77, "text": "a", "type": "identifier"}, "children": [{"end_byte": 78, "start_byte": 77, "text": "a", "type": "identifier"}]}, "type": {"child": {"end_byte": 86, "start_byte": 80, "text": "String", "type": "type_identifier"}, "children": [{"end_byte": 86, "start_byte": 80, "text": "String", "type": "type_identifier"}]}}, "node": "parameter", "start_byte": 77}
{"end_byte": 118, "fields": {"body": {"child": {"end_byte": 118, "start_byte": 117, "text": "1", "type": "integer_literal"}, "children": [{"end_byte": 118, "start_byte": 117, "text": "1", "type": "integer_literal"}]}, "name": {"child": {"end_byte": 109, "start_byte": 105, "text": "none", "type": "identifier"}, "children": [{"end_byte": 109, "start_byte": 105, "text": "none", "type": "identifier"}]}, "return_type": {"child": {"end_byte": 114, "start_byte": 111, "text": "Int", "type": "type_identifier"}, "children": [{"end_byte": 114, "start_byte": 111, "text": "Int", "type": "type_identifier"}]}}, "node": "function_definition", "start_byte": 101}
{"child": null, "children": [], "leaf": "object", "root_unknown_child": null, "root_unknown_children": []}
"#;

/// The recorded stdout of `p3_errors.py` (the last 20000 characters at most).
const REC_P3_ERRORS: &str = r#"{"case": "c_clean", "count_parse_errors": 0, "flagged": [], "has_error_nodes": [], "root": {"children": ["function_definition"], "end_byte": 26, "end_point": [1, 0], "has_error": false, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "int f(void) { return 0; }\n"}
{"case": "c_macro_typed_name", "count_parse_errors": 1, "flagged": [{"children": ["identifier"], "depth": 2, "end_byte": 5, "end_point": [0, 5], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": ["identifier"], "parent": "function_definition", "start_byte": 4, "start_point": [0, 4], "text": "T", "type": "ERROR"}], "has_error_nodes": [[0, "translation_unit"], [1, "function_definition"], [2, "ERROR"]], "root": {"children": ["function_definition"], "end_byte": 32, "end_point": [1, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "API T name(int a) { return a; }\n"}
{"case": "c_split_macro_name", "count_parse_errors": 1, "flagged": [{"children": ["identifier"], "depth": 2, "end_byte": 7, "end_point": [0, 7], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": ["identifier"], "parent": "function_definition", "start_byte": 4, "start_point": [0, 4], "text": "API", "type": "ERROR"}], "has_error_nodes": [[0, "translation_unit"], [1, "function_definition"], [2, "ERROR"]], "root": {"children": ["function_definition"], "end_byte": 30, "end_point": [1, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "int API f(void) { return 0; }\n"}
{"case": "c_macro_with_params", "count_parse_errors": 1, "flagged": [{"children": ["identifier"], "depth": 2, "end_byte": 7, "end_point": [0, 7], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": ["identifier"], "parent": "function_definition", "start_byte": 4, "start_point": [0, 4], "text": "API", "type": "ERROR"}], "has_error_nodes": [[0, "translation_unit"], [1, "function_definition"], [2, "ERROR"]], "root": {"children": ["function_definition"], "end_byte": 42, "end_point": [1, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "int API g(int a, int b) { return a + b; }\n"}
{"case": "c_missing_semicolon", "count_parse_errors": 1, "flagged": [{"children": [], "depth": 2, "end_byte": 9, "end_point": [0, 9], "has_error": true, "is_error": false, "is_missing": true, "last_child_of_parent": true, "named_children": [], "parent": "declaration", "start_byte": 9, "start_point": [0, 9], "text": "", "type": ";"}], "has_error_nodes": [[0, "translation_unit"], [1, "declaration"], [2, ";"]], "root": {"children": ["declaration", "declaration"], "end_byte": 21, "end_point": [2, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "int x = 1\nint y = 2;\n"}
{"case": "c_unclosed", "count_parse_errors": 1, "flagged": [{"children": ["primitive_type", "function_declarator", "{", "if", "parenthesized_expression", "{", "expression_statement"], "depth": 1, "end_byte": 28, "end_point": [0, 28], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": true, "named_children": ["primitive_type", "function_declarator", "parenthesized_expression", "expression_statement"], "parent": "translation_unit", "start_byte": 0, "start_point": [0, 0], "text": "void f(void) { if (x) { g();", "type": "ERROR"}], "has_error_nodes": [[0, "translation_unit"], [1, "ERROR"]], "root": {"children": ["ERROR"], "end_byte": 29, "end_point": [1, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "void f(void) { if (x) { g();\n"}
{"case": "c_stray", "count_parse_errors": 3, "flagged": [{"children": ["ERROR"], "depth": 1, "end_byte": 9, "end_point": [0, 9], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": ["ERROR"], "parent": "translation_unit", "start_byte": 7, "start_point": [0, 7], "text": "@@", "type": "ERROR"}, {"children": [], "depth": 2, "end_byte": 9, "end_point": [0, 9], "has_error": false, "is_error": true, "is_missing": false, "last_child_of_parent": true, "named_children": [], "parent": "ERROR", "start_byte": 7, "start_point": [0, 7], "text": "@@", "type": "ERROR"}, {"children": ["identifier", "}"], "depth": 1, "end_byte": 20, "end_point": [0, 20], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": true, "named_children": ["identifier"], "parent": "translation_unit", "start_byte": 17, "start_point": [0, 17], "text": "$ }", "type": "ERROR"}], "has_error_nodes": [[0, "translation_unit"], [1, "ERROR"], [1, "ERROR"]], "root": {"children": ["declaration", "ERROR", "declaration", "ERROR"], "end_byte": 21, "end_point": [1, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "int a; @@ int b; $ }\n"}
{"case": "cpp_export_macro", "count_parse_errors": 2, "flagged": [{"children": [":", "public", "identifier"], "depth": 2, "end_byte": 36, "end_point": [0, 36], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": ["identifier"], "parent": "function_definition", "start_byte": 23, "start_point": [0, 23], "text": ": public Base", "type": "ERROR"}, {"children": ["identifier"], "depth": 5, "end_byte": 62, "end_point": [2, 15], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": ["identifier"], "parent": "declaration", "start_byte": 58, "start_point": [2, 11], "text": "void", "type": "ERROR"}], "has_error_nodes": [[0, "translation_unit"], [1, "function_definition"], [2, "ERROR"], [2, "compound_statement"], [3, "labeled_statement"], [4, "declaration"], [5, "ERROR"]], "root": {"children": ["function_definition", "expression_statement"], "end_byte": 80, "end_point": [4, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "class MY_EXPORT Widget : public Base {\npublic:\n    MY_API void draw() const;\n};\n"}
{"case": "cpp_macro_normalized", "count_parse_errors": 0, "flagged": [], "has_error_nodes": [], "root": {"children": ["class_specifier", ";"], "end_byte": 63, "end_point": [4, 0], "has_error": false, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "class Widget : public Base {\npublic:\n    void draw() const;\n};\n"}
{"case": "cpp_unclosed", "count_parse_errors": 1, "flagged": [{"children": [], "depth": 3, "end_byte": 35, "end_point": [0, 35], "has_error": true, "is_error": false, "is_missing": true, "last_child_of_parent": true, "named_children": [], "parent": "declaration_list", "start_byte": 35, "start_point": [0, 35], "text": "", "type": "}"}], "has_error_nodes": [[0, "translation_unit"], [1, "namespace_definition"], [2, "declaration_list"], [3, "}"]], "root": {"children": ["namespace_definition"], "end_byte": 36, "end_point": [1, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "namespace a { int f() { return 1; }\n"}
{"case": "rust_stray", "count_parse_errors": 2, "flagged": [{"children": ["="], "depth": 4, "end_byte": 16, "end_point": [0, 16], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": [], "parent": "let_declaration", "start_byte": 15, "start_point": [0, 15], "text": "=", "type": "ERROR"}, {"children": [], "depth": 3, "end_byte": 26, "end_point": [1, 5], "has_error": true, "is_error": false, "is_missing": true, "last_child_of_parent": true, "named_children": [], "parent": "parameters", "start_byte": 26, "start_point": [1, 5], "text": "", "type": ")"}], "has_error_nodes": [[0, "source_file"], [1, "function_item"], [2, "block"], [3, "let_declaration"], [4, "ERROR"], [1, "function_item"], [2, "parameters"], [3, ")"]], "root": {"children": ["function_item", "function_item"], "end_byte": 30, "end_point": [2, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "source_file"}, "source": "fn f() { let a = ; }\nfn g( {}\n"}
{"case": "c_only_garbage", "count_parse_errors": 2, "flagged": [{"children": ["ERROR", "identifier"], "depth": 1, "end_byte": 11, "end_point": [0, 11], "has_error": true, "is_error": true, "is_missing": false, "last_child_of_parent": true, "named_children": ["ERROR", "identifier"], "parent": "translation_unit", "start_byte": 0, "start_point": [0, 0], "text": "@@@ ### $$$", "type": "ERROR"}, {"children": [], "depth": 2, "end_byte": 8, "end_point": [0, 8], "has_error": false, "is_error": true, "is_missing": false, "last_child_of_parent": false, "named_children": [], "parent": "ERROR", "start_byte": 0, "start_point": [0, 0], "text": "@@@ ### ", "type": "ERROR"}], "has_error_nodes": [[0, "translation_unit"], [1, "ERROR"]], "root": {"children": ["ERROR"], "end_byte": 12, "end_point": [1, 0], "has_error": true, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": "@@@ ### $$$\n"}
{"case": "c_empty", "count_parse_errors": 0, "flagged": [], "has_error_nodes": [], "root": {"children": [], "end_byte": 0, "end_point": [0, 0], "has_error": false, "is_error": false, "is_missing": false, "start_byte": 0, "type": "translation_unit"}, "source": ""}
{"case": "c_blank", "count_parse_errors": 0, "flagged": [], "has_error_nodes": [], "root": {"children": [], "end_byte": 4, "end_point": [2, 0], "has_error": false, "is_error": false, "is_missing": false, "start_byte": 4, "type": "translation_unit"}, "source": " \n\t\n"}
"#;

/// The recorded stdout of `p4_positions_text.py` (the last 20000 characters at most).
const REC_P4_POSITIONS_TEXT: &str = r#"th": 1, "end_byte": 32, "end_point": [0, 32], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 26, "start_point": [0, 26], "text": "int c;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int c;", "type": "declaration"}, {"depth": 2, "end_byte": 29, "end_point": [0, 29], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 26, "start_point": [0, 26], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 31, "end_point": [0, 31], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 30, "start_point": [0, 30], "text": "c", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "c", "type": "identifier"}, {"depth": 2, "end_byte": 32, "end_point": [0, 32], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 31, "start_point": [0, 31], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}, {"depth": 1, "end_byte": 40, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b; /* x", "start_byte": 34, "start_point": [1, 0], "text": "int d;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int d;", "type": "declaration"}, {"depth": 2, "end_byte": 37, "end_point": [1, 3], "is_error": false, "is_missing": false, "lines_slice": "int b; /* x", "start_byte": 34, "start_point": [1, 0], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 39, "end_point": [1, 5], "is_error": false, "is_missing": false, "lines_slice": "int b; /* x", "start_byte": 38, "start_point": [1, 4], "text": "d", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "d", "type": "identifier"}, {"depth": 2, "end_byte": 40, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b; /* x", "start_byte": 39, "start_point": [1, 5], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}], "root_has_error": false, "source": "int a;\fint b; /* x\u2028y */ int c;\u000b\nint d;\n", "source_len_bytes": 41, "splitlines_count": 5}
{"case": "c_tabs", "newline_count": 2, "nodes": [{"depth": 0, "end_byte": 17, "end_point": [2, 0], "is_error": false, "is_missing": false, "lines_slice": "\tint\ta;\n\t\tint b;", "start_byte": 1, "start_point": [0, 1], "text": "int\ta;\n\t\tint b;\n", "text_len_bytes": 16, "text_len_chars": 16, "text_replace": "int\ta;\n\t\tint b;\n", "type": "translation_unit"}, {"depth": 1, "end_byte": 7, "end_point": [0, 7], "is_error": false, "is_missing": false, "lines_slice": "\tint\ta;", "start_byte": 1, "start_point": [0, 1], "text": "int\ta;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int\ta;", "type": "declaration"}, {"depth": 2, "end_byte": 4, "end_point": [0, 4], "is_error": false, "is_missing": false, "lines_slice": "\tint\ta;", "start_byte": 1, "start_point": [0, 1], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 6, "end_point": [0, 6], "is_error": false, "is_missing": false, "lines_slice": "\tint\ta;", "start_byte": 5, "start_point": [0, 5], "text": "a", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "a", "type": "identifier"}, {"depth": 2, "end_byte": 7, "end_point": [0, 7], "is_error": false, "is_missing": false, "lines_slice": "\tint\ta;", "start_byte": 6, "start_point": [0, 6], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}, {"depth": 1, "end_byte": 16, "end_point": [1, 8], "is_error": false, "is_missing": false, "lines_slice": "\t\tint b;", "start_byte": 10, "start_point": [1, 2], "text": "int b;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int b;", "type": "declaration"}, {"depth": 2, "end_byte": 13, "end_point": [1, 5], "is_error": false, "is_missing": false, "lines_slice": "\t\tint b;", "start_byte": 10, "start_point": [1, 2], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 15, "end_point": [1, 7], "is_error": false, "is_missing": false, "lines_slice": "\t\tint b;", "start_byte": 14, "start_point": [1, 6], "text": "b", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "b", "type": "identifier"}, {"depth": 2, "end_byte": 16, "end_point": [1, 8], "is_error": false, "is_missing": false, "lines_slice": "\t\tint b;", "start_byte": 15, "start_point": [1, 7], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}], "root_has_error": false, "source": "\tint\ta;\n\t\tint b;\n", "source_len_bytes": 17, "splitlines_count": 2}
{"case": "c_no_final_newline", "newline_count": 1, "nodes": [{"depth": 0, "end_byte": 13, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int a;\nint b;", "start_byte": 0, "start_point": [0, 0], "text": "int a;\nint b;", "text_len_bytes": 13, "text_len_chars": 13, "text_replace": "int a;\nint b;", "type": "translation_unit"}, {"depth": 1, "end_byte": 6, "end_point": [0, 6], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 0, "start_point": [0, 0], "text": "int a;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int a;", "type": "declaration"}, {"depth": 2, "end_byte": 3, "end_point": [0, 3], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 0, "start_point": [0, 0], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 5, "end_point": [0, 5], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 4, "start_point": [0, 4], "text": "a", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "a", "type": "identifier"}, {"depth": 2, "end_byte": 6, "end_point": [0, 6], "is_error": false, "is_missing": false, "lines_slice": "int a;", "start_byte": 5, "start_point": [0, 5], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}, {"depth": 1, "end_byte": 13, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 7, "start_point": [1, 0], "text": "int b;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int b;", "type": "declaration"}, {"depth": 2, "end_byte": 10, "end_point": [1, 3], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 7, "start_point": [1, 0], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 12, "end_point": [1, 5], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 11, "start_point": [1, 4], "text": "b", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "b", "type": "identifier"}, {"depth": 2, "end_byte": 13, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 12, "start_point": [1, 5], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}], "root_has_error": false, "source": "int a;\nint b;", "source_len_bytes": 13, "splitlines_count": 2}
{"case": "c_bom", "newline_count": 2, "nodes": [{"depth": 0, "end_byte": 17, "end_point": [2, 0], "is_error": false, "is_missing": false, "lines_slice": "\ufeffint a;\nint b;", "start_byte": 3, "start_point": [0, 3], "text": "int a;\nint b;\n", "text_len_bytes": 14, "text_len_chars": 14, "text_replace": "int a;\nint b;\n", "type": "translation_unit"}, {"depth": 1, "end_byte": 9, "end_point": [0, 9], "is_error": false, "is_missing": false, "lines_slice": "\ufeffint a;", "start_byte": 3, "start_point": [0, 3], "text": "int a;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int a;", "type": "declaration"}, {"depth": 2, "end_byte": 6, "end_point": [0, 6], "is_error": false, "is_missing": false, "lines_slice": "\ufeffint a;", "start_byte": 3, "start_point": [0, 3], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 8, "end_point": [0, 8], "is_error": false, "is_missing": false, "lines_slice": "\ufeffint a;", "start_byte": 7, "start_point": [0, 7], "text": "a", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "a", "type": "identifier"}, {"depth": 2, "end_byte": 9, "end_point": [0, 9], "is_error": false, "is_missing": false, "lines_slice": "\ufeffint a;", "start_byte": 8, "start_point": [0, 8], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}, {"depth": 1, "end_byte": 16, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 10, "start_point": [1, 0], "text": "int b;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int b;", "type": "declaration"}, {"depth": 2, "end_byte": 13, "end_point": [1, 3], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 10, "start_point": [1, 0], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 15, "end_point": [1, 5], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 14, "start_point": [1, 4], "text": "b", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "b", "type": "identifier"}, {"depth": 2, "end_byte": 16, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 15, "start_point": [1, 5], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}], "root_has_error": false, "source": "\ufeffint a;\nint b;\n", "source_len_bytes": 17, "splitlines_count": 2}
{"case": "c_replacement_char", "newline_count": 2, "nodes": [{"depth": 0, "end_byte": 30, "end_point": [2, 0], "is_error": false, "is_missing": false, "lines_slice": "int a\ufffd;\nchar *s = \"\ufffd\ufffd\";", "start_byte": 0, "start_point": [0, 0], "text": "int a\ufffd;\nchar *s = \"\ufffd\ufffd\";\n", "text_len_bytes": 30, "text_len_chars": 24, "text_replace": "int a\ufffd;\nchar *s = \"\ufffd\ufffd\";\n", "type": "translation_unit"}, {"depth": 1, "end_byte": 9, "end_point": [0, 9], "is_error": false, "is_missing": false, "lines_slice": "int a\ufffd;", "start_byte": 0, "start_point": [0, 0], "text": "int a\ufffd;", "text_len_bytes": 9, "text_len_chars": 7, "text_replace": "int a\ufffd;", "type": "declaration"}, {"depth": 2, "end_byte": 3, "end_point": [0, 3], "is_error": false, "is_missing": false, "lines_slice": "int a\ufffd;", "start_byte": 0, "start_point": [0, 0], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 5, "end_point": [0, 5], "is_error": false, "is_missing": false, "lines_slice": "int a\ufffd;", "start_byte": 4, "start_point": [0, 4], "text": "a", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "a", "type": "identifier"}, {"depth": 2, "end_byte": 8, "end_point": [0, 8], "is_error": true, "is_missing": false, "lines_slice": "int a\ufffd;", "start_byte": 5, "start_point": [0, 5], "text": "\ufffd", "text_len_bytes": 3, "text_len_chars": 1, "text_replace": "\ufffd", "type": "ERROR"}, {"depth": 3, "end_byte": 8, "end_point": [0, 8], "is_error": true, "is_missing": false, "lines_slice": "int a\ufffd;", "start_byte": 5, "start_point": [0, 5], "text": "\ufffd", "text_len_bytes": 3, "text_len_chars": 1, "text_replace": "\ufffd", "type": "ERROR"}, {"depth": 2, "end_byte": 9, "end_point": [0, 9], "is_error": false, "is_missing": false, "lines_slice": "int a\ufffd;", "start_byte": 8, "start_point": [0, 8], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}, {"depth": 1, "end_byte": 29, "end_point": [1, 19], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 10, "start_point": [1, 0], "text": "char *s = \"\ufffd\ufffd\";", "text_len_bytes": 19, "text_len_chars": 15, "text_replace": "char *s = \"\ufffd\ufffd\";", "type": "declaration"}, {"depth": 2, "end_byte": 14, "end_point": [1, 4], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 10, "start_point": [1, 0], "text": "char", "text_len_bytes": 4, "text_len_chars": 4, "text_replace": "char", "type": "primitive_type"}, {"depth": 2, "end_byte": 28, "end_point": [1, 18], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 15, "start_point": [1, 5], "text": "*s = \"\ufffd\ufffd\"", "text_len_bytes": 13, "text_len_chars": 9, "text_replace": "*s = \"\ufffd\ufffd\"", "type": "init_declarator"}, {"depth": 3, "end_byte": 17, "end_point": [1, 7], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 15, "start_point": [1, 5], "text": "*s", "text_len_bytes": 2, "text_len_chars": 2, "text_replace": "*s", "type": "pointer_declarator"}, {"depth": 4, "end_byte": 16, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 15, "start_point": [1, 5], "text": "*", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "*", "type": "*"}, {"depth": 4, "end_byte": 17, "end_point": [1, 7], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 16, "start_point": [1, 6], "text": "s", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "s", "type": "identifier"}, {"depth": 3, "end_byte": 19, "end_point": [1, 9], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 18, "start_point": [1, 8], "text": "=", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "=", "type": "="}, {"depth": 3, "end_byte": 28, "end_point": [1, 18], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 20, "start_point": [1, 10], "text": "\"\ufffd\ufffd\"", "text_len_bytes": 8, "text_len_chars": 4, "text_replace": "\"\ufffd\ufffd\"", "type": "string_literal"}, {"depth": 4, "end_byte": 21, "end_point": [1, 11], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 20, "start_point": [1, 10], "text": "\"", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "\"", "type": "\""}, {"depth": 4, "end_byte": 27, "end_point": [1, 17], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 21, "start_point": [1, 11], "text": "\ufffd\ufffd", "text_len_bytes": 6, "text_len_chars": 2, "text_replace": "\ufffd\ufffd", "type": "string_content"}, {"depth": 4, "end_byte": 28, "end_point": [1, 18], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 27, "start_point": [1, 17], "text": "\"", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "\"", "type": "\""}, {"depth": 2, "end_byte": 29, "end_point": [1, 19], "is_error": false, "is_missing": false, "lines_slice": "char *s = \"\ufffd\ufffd\";", "start_byte": 28, "start_point": [1, 18], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}], "root_has_error": true, "source": "int a\ufffd;\nchar *s = \"\ufffd\ufffd\";\n", "source_len_bytes": 30, "splitlines_count": 2}
{"case": "c_nul_byte", "newline_count": 2, "nodes": [{"depth": 0, "end_byte": 15, "end_point": [2, 0], "is_error": false, "is_missing": false, "lines_slice": "int a;\u0000\nint b;", "start_byte": 0, "start_point": [0, 0], "text": "int a;\u0000\nint b;\n", "text_len_bytes": 15, "text_len_chars": 15, "text_replace": "int a;\u0000\nint b;\n", "type": "translation_unit"}, {"depth": 1, "end_byte": 6, "end_point": [0, 6], "is_error": false, "is_missing": false, "lines_slice": "int a;\u0000", "start_byte": 0, "start_point": [0, 0], "text": "int a;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int a;", "type": "declaration"}, {"depth": 2, "end_byte": 3, "end_point": [0, 3], "is_error": false, "is_missing": false, "lines_slice": "int a;\u0000", "start_byte": 0, "start_point": [0, 0], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 5, "end_point": [0, 5], "is_error": false, "is_missing": false, "lines_slice": "int a;\u0000", "start_byte": 4, "start_point": [0, 4], "text": "a", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "a", "type": "identifier"}, {"depth": 2, "end_byte": 6, "end_point": [0, 6], "is_error": false, "is_missing": false, "lines_slice": "int a;\u0000", "start_byte": 5, "start_point": [0, 5], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}, {"depth": 1, "end_byte": 7, "end_point": [0, 7], "is_error": true, "is_missing": false, "lines_slice": "int a;\u0000", "start_byte": 6, "start_point": [0, 6], "text": "\u0000", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "\u0000", "type": "ERROR"}, {"depth": 2, "end_byte": 7, "end_point": [0, 7], "is_error": true, "is_missing": false, "lines_slice": "int a;\u0000", "start_byte": 6, "start_point": [0, 6], "text": "\u0000", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "\u0000", "type": "ERROR"}, {"depth": 1, "end_byte": 14, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 8, "start_point": [1, 0], "text": "int b;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int b;", "type": "declaration"}, {"depth": 2, "end_byte": 11, "end_point": [1, 3], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 8, "start_point": [1, 0], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 13, "end_point": [1, 5], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 12, "start_point": [1, 4], "text": "b", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "b", "type": "identifier"}, {"depth": 2, "end_byte": 14, "end_point": [1, 6], "is_error": false, "is_missing": false, "lines_slice": "int b;", "start_byte": 13, "start_point": [1, 5], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}], "root_has_error": true, "source": "int a;\u0000\nint b;\n", "source_len_bytes": 15, "splitlines_count": 2}
{"case": "c_leading_blank_lines", "newline_count": 3, "nodes": [{"depth": 0, "end_byte": 11, "end_point": [3, 0], "is_error": false, "is_missing": false, "lines_slice": "  int a;", "start_byte": 4, "start_point": [2, 2], "text": "int a;\n", "text_len_bytes": 7, "text_len_chars": 7, "text_replace": "int a;\n", "type": "translation_unit"}, {"depth": 1, "end_byte": 10, "end_point": [2, 8], "is_error": false, "is_missing": false, "lines_slice": "  int a;", "start_byte": 4, "start_point": [2, 2], "text": "int a;", "text_len_bytes": 6, "text_len_chars": 6, "text_replace": "int a;", "type": "declaration"}, {"depth": 2, "end_byte": 7, "end_point": [2, 5], "is_error": false, "is_missing": false, "lines_slice": "  int a;", "start_byte": 4, "start_point": [2, 2], "text": "int", "text_len_bytes": 3, "text_len_chars": 3, "text_replace": "int", "type": "primitive_type"}, {"depth": 2, "end_byte": 9, "end_point": [2, 7], "is_error": false, "is_missing": false, "lines_slice": "  int a;", "start_byte": 8, "start_point": [2, 6], "text": "a", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": "a", "type": "identifier"}, {"depth": 2, "end_byte": 10, "end_point": [2, 8], "is_error": false, "is_missing": false, "lines_slice": "  int a;", "start_byte": 9, "start_point": [2, 7], "text": ";", "text_len_bytes": 1, "text_len_chars": 1, "text_replace": ";", "type": ";"}], "root_has_error": false, "source": "\n\n  int a;\n", "source_len_bytes": 11, "splitlines_count": 3}
"#;

/// The recorded stdout of `p5_identity_reuse.py` (the last 20000 characters at most).
const REC_P5_IDENTITY_REUSE: &str = r#"{"case": "parser_reuse", "same_as_fresh_parser": true, "same_on_reuse": true, "sources": ["int add(int a, int b) { return a + b; }\n", "struct P { int x; };\nint broken( {\n", "", "static int n = 3;\nvoid f(void) { n++; }\n"], "trees": ["(translation_unit (function_definition primitive_type (function_declarator identifier (parameter_list ( (parameter_declaration primitive_type identifier) , (parameter_declaration primitive_type identifier) ))) (compound_statement { (return_statement return (binary_expression identifier + identifier) ;) })))", "(translation_unit (struct_specifier struct type_identifier (field_declaration_list { (field_declaration primitive_type field_identifier ;) })) ; (ERROR primitive_type identifier ( {))", "translation_unit", "(translation_unit (declaration (storage_class_specifier static) primitive_type (init_declarator identifier = number_literal) ;) (function_definition primitive_type (function_declarator identifier (parameter_list ( (parameter_declaration primitive_type) ))) (compound_statement { (expression_statement (update_expression identifier ++) ;) })))"]}
{"c": "(translation_unit (declaration primitive_type identifier ;))", "c_after": "(translation_unit (declaration primitive_type identifier ;))", "case": "two_languages", "rust": "(source_file (function_item fn identifier (parameters ( )) (block { })))"}
{"case": "types", "children_is_list": true, "id_is_int": true, "named_children_is_list": true, "root_is_Node": true, "text_is_bytes": true, "tree_is_Tree": true, "type_is_str": true}
{"case": "node_id", "distinct_ids": 25, "node_count": 25, "same_by_children": true, "same_by_field": true, "same_by_named_children": true, "same_by_parent": true, "same_by_prev_sibling": true, "source_index": 0}
{"case": "node_id", "distinct_ids": 17, "node_count": 17, "same_by_children": true, "same_by_field": true, "same_by_named_children": true, "same_by_parent": true, "same_by_prev_sibling": true, "source_index": 1}
{"case": "node_id", "distinct_ids": 1, "node_count": 1, "same_by_children": true, "same_by_field": true, "same_by_named_children": true, "same_by_parent": true, "same_by_prev_sibling": true, "source_index": 2}
{"case": "node_id", "distinct_ids": 27, "node_count": 27, "same_by_children": true, "same_by_field": true, "same_by_named_children": true, "same_by_parent": true, "same_by_prev_sibling": true, "source_index": 3}
{"all_nodes_true": true, "case": "truth", "empty_children_is_false": true, "first_child_prev_sibling_is_none": true, "leaf": "primitive_type", "leaf_children": [], "leaf_named_child_count": 0, "leaf_named_children": [], "missing_node": [[";", 9, 9, true, ""]], "root_parent_is_none": true, "root_prev_named_sibling_is_none": true, "root_prev_sibling_is_none": true}
{"case": "node_outlives_tree", "end_point": [2, 0], "names": ["n", "f", "n"], "text": "static int n = 3;\nvoid f(void) { n++; }\n", "tree": "(translation_unit (declaration (storage_class_specifier static) primitive_type (init_declarator identifier = number_literal) ;) (function_definition primitive_type (function_declarator identifier (parameter_list ( (parameter_declaration primitive_type) ))) (compound_statement { (expression_statement (update_expression identifier ++) ;) })))"}
"#;
