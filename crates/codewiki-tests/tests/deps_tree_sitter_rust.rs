//! Probe tests of the facade `codewiki::deps::ts_rust` (the Python package `tree_sitter_rust`).
//! Each test is one probe recorded on the Python package `tree-sitter-rust`, translated to the facade's API (with
//! the `ts` facade to parse); its expected value is the probe's output recorded on the real library
//! (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_rust;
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

/// `node.text.decode() if node is not None else None`.
fn text_of(node: Option<Node<'_>>) -> Value {
    node.map(|n| json!(text(&n))).unwrap_or(Value::Null)
}

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: &[&str] = &[
    "source_file",
    "struct_item",
    "union_item",
    "enum_item",
    "trait_item",
    "impl_item",
    "mod_item",
    "function_item",
    "function_signature_item",
    "attribute_item",
    "inner_attribute_item",
    "line_comment",
    "block_comment",
    "parameter",
    "self_parameter",
    "variadic_parameter",
    "field_declaration",
    "ordered_field_declaration_list",
    "struct_expression",
    "call_expression",
    "type_identifier",
    "generic_type",
    "reference_type",
    "pointer_type",
    "scoped_type_identifier",
    "scoped_identifier",
    "tuple_type",
    "array_type",
    "generic_function",
    "identifier",
    "field_expression",
    "self",
    "block",
    "let_declaration",
    "try_expression",
    "await_expression",
    "constrained_type_parameter",
    "optional_type_parameter",
    "const_parameter",
    "lifetime",
    "type_parameter",
    "lifetime_parameter",
    "ERROR",
    "no_such_kind",
];
const P1_ANONYMOUS: &[&str] = &["self", "fn", "impl", "mod", "::", "(", ";", "no_such_token"];
const P1_FIELDS: &[&str] = &[
    "name",
    "type",
    "trait",
    "parameters",
    "type_arguments",
    "type_parameters",
    "path",
    "function",
    "value",
    "field",
    "body",
    "pattern",
    "left",
    "no_such_field",
];

#[test]
fn p1_language() {
    let language = ts_rust::language();
    let mut out = Out::default();
    // module_all, handle_type, handle_is_true and warnings are facts of the Python module (its
    // `__all__`, the PyCapsule handle, no warning): the facade is the one function `language()`. They
    // are printed as recorded; the rest is read from the facade's grammar.
    out.json(&json!({
        "module_all": ["HIGHLIGHTS_QUERY", "INJECTIONS_QUERY", "TAGS_QUERY", "language"],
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
    let all_fields: Vec<Value> = (1..=language.field_count() as u16)
        .map(|i| json!([i, language.field_name_for_id(i)]))
        .collect();
    out.json_unsorted(&json!({"all_fields": all_fields}));

    let (first, second) = (ts_rust::language(), ts_rust::language());
    let source = b"/// A store.\npub struct Store<T> { items: Vec<T> }\n\nimpl<T> Store<T> {\n    pub fn new() -> Self { Self { items: Vec::new() } }\n}\n";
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

// --- p2_kinds.py --------------------------------------------------------------------------------

/// Python's `repr(str)`.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[test]
fn p2_kinds() {
    let language = ts_rust::language();
    let mut out = Out::default();
    out.print(&language.node_kind_count().to_string());
    for i in 0..language.node_kind_count() as u16 {
        let mut fl = String::new();
        if language.node_kind_is_named(i) {
            fl.push('n');
        }
        if language.node_kind_is_visible(i) {
            fl.push('v');
        }
        let name = language
            .node_kind_for_id(i)
            .map(py_repr)
            .unwrap_or_else(|| "None".to_string());
        out.print(&format!("{i} {name} {fl}"));
    }
    assert_recorded("p2_kinds.py", &out, REC_P2_KINDS);
}

// --- p3_sample.py -------------------------------------------------------------------------------

const P3_SAMPLE: &str = "use std::collections::HashMap;\n\n/// Base contract for buffers that can be flushed.\npub trait Flushable {\n    fn flush(&mut self);\n}\n\n/// Structured logger used by buffers.\npub struct Logger;\n\nimpl Logger {\n    pub fn new() -> Self {\n        Logger\n    }\n\n    pub fn warn(&self, message: &str) {}\n}\n\npub struct Event {\n    pub id: u64,\n}\n\npub enum Signal {\n    Stop,\n    Emit(Event),\n}\n\n/// Buffers events before flushing them downstream.\n#[derive(Debug, Clone)]\npub struct Buffer<T> {\n    capacity: usize,\n    logger: Logger,\n    items: Vec<T>,\n    index: HashMap<u64, Event>,\n}\n\nimpl<T> Buffer<T> {\n    pub fn new(capacity: usize) -> Self {\n        Self::with_logger(capacity, Logger::new())\n    }\n\n    fn with_logger(capacity: usize, logger: Logger) -> Self {\n        Buffer { capacity, logger, items: Vec::new(), index: HashMap::new() }\n    }\n\n    pub fn push(&mut self, item: T) {\n        self.validate();\n        self.logger.warn(\"pushed\");\n        let local = Logger::new();\n        local.warn(\"local\");\n        let event = Event { id: 1 };\n        record(&event);\n        external_service::ping();\n        self.items.push(item);\n        std::mem::drop(event);\n    }\n\n    fn validate(&self) -> bool {\n        self.items.len().checked_add(1).unwrap() <= self.capacity\n    }\n}\n\nimpl<T> Flushable for Buffer<T> {\n    fn flush(&mut self) {\n        self.items.clear();\n    }\n}\n\npub fn record(event: &Event) {}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn pushes() {\n        let mut buffer: Buffer<u8> = Buffer::new(4);\n        buffer.push(1);\n    }\n}\n";

const P3_KINDS: [&str; 12] = [
    "struct_item",
    "union_item",
    "enum_item",
    "trait_item",
    "impl_item",
    "mod_item",
    "function_item",
    "function_signature_item",
    "field_declaration",
    "ordered_field_declaration_list",
    "struct_expression",
    "call_expression",
];

/// The kinds of the siblings before a node, nearest first, as far as attributes and comments go.
fn above(node: Node<'_>) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    let mut sibling = node.prev_sibling();
    while let Some(s) = sibling {
        if !["attribute_item", "line_comment", "block_comment"].contains(&s.kind()) {
            break;
        }
        kinds.push(s.kind());
        sibling = s.prev_sibling();
    }
    kinds
}

#[test]
fn p3_sample() {
    let language = ts_rust::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let source = P3_SAMPLE.as_bytes();
    let tree = parser.parse(source).expect("parse");
    let root = tree.root_node();
    let mut count = 0;
    let mut rows = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        count += 1;
        if P3_KINDS.contains(&node.kind()) {
            let mut row = json!({
                "kind": node.kind(),
                "rows": [node.start_point().row, node.end_point().row],
                "bytes": [node.start_byte(), node.end_byte()],
                "parent": node.parent().expect("parent").kind(),
                "above": above(node),
            });
            for field in ["name", "trait", "function"] {
                if let Some(child) = node.child_by_field_name(field) {
                    row[field] = json!([child.kind(), text(&child)]);
                }
            }
            if node.kind() == "impl_item" {
                let t = node.child_by_field_name("type").expect("type");
                row["type"] = json!([t.kind(), text(&t)]);
            }
            if node.kind() == "function_item" || node.kind() == "function_signature_item" {
                let params = node.child_by_field_name("parameters").expect("parameters");
                row["params"] = json!(params
                    .children()
                    .iter()
                    .map(|c| json!([c.kind(), text(c)]))
                    .collect::<Vec<_>>());
            }
            rows.push(row);
        }
        for c in node.children().into_iter().rev() {
            stack.push(c);
        }
    }
    let mut out = Out::default();
    out.json(&json!({"bytes": source.len(), "has_error": root.has_error(), "node_count": count,
                     "root": [root.kind(), root.start_byte(), root.end_byte(), point(root.start_point()),
                              point(root.end_point())]}));
    out.print(&sexp(&language, root));
    for row in rows {
        out.json(&row);
    }
    assert_recorded("p3_sample.py", &out, REC_P3_SAMPLE);
}

// --- p4_items.py --------------------------------------------------------------------------------

const P4_CASES: &[(&str, &str)] = &[
    ("impl_headers", "impl Logger {}\nimpl<T> Buffer<T> {}\nimpl<T: Clone> Flushable for Buffer<T> {}\nimpl fmt::Display for a::b::Event {}\nimpl std::fmt::Debug for Event {}\nimpl<'a> From<&'a str> for &'a Name {}\nimpl<T> Trait<T> for *const Raw {}\nimpl !Send for Token {}\nunsafe impl Sync for Token {}\nimpl<T> Iterator for Wrapper<T> where T: Iterator { type Item = T::Item; fn next(&mut self) -> Option<T::Item> { None } }\nimpl Trait for (A, B) {}\nimpl Trait for [u8; 4] {}\nimpl dyn Any {}\n"),
    ("type_parameters", "struct Plain<T, U> { a: T, b: U }\nstruct Bounded<T: Clone, 'a, U: 'a + Send> { a: T, b: &'a U }\nstruct Defaulted<T = Event, const N: usize = 4> { a: [T; N] }\nenum Either<L, R> { Left(L), Right(R) }\ntrait Source<T>: Base + Send where T: Sized { type Out; const K: usize; fn get<V: Into<T>>(&self, v: V) -> T; }\nfn pick<'a, T: Ord + ?Sized, const N: usize>(items: &'a [T; N]) -> &'a T { &items[0] }\n"),
    ("functions", "pub(crate) async fn fetch(url: &str, mut retries: u32, (a, b): (i32, Pair), _: Event) -> Result<Body, Error> { todo!() }\npub const unsafe extern \"C\" fn raw(ptr: *mut Node, len: usize) {}\nfn generic<T>(value: impl Into<T>, f: &dyn Fn(T) -> Out, #[allow(unused)] extra: Option<Box<Store>>) where T: Clone {}\nextern \"C\" {\n    fn printf(format: *const c_char, ...) -> c_int;\n    pub fn abort() -> !;\n    static errno: c_int;\n}\ntrait Shape {\n    fn area(&self) -> f64;\n    fn name(self: &Arc<Self>) -> String { String::new() }\n    fn consume(mut self, other: Self);\n    fn boxed<'a>(&'a mut self) -> Box<dyn Shape + 'a>;\n}\n"),
    ("fields", "pub struct Unit;\npub struct Pair(pub Event, Vec<Logger>, &'static str, [Point; 2]);\nstruct Named { pub(crate) logger: Arc<Mutex<Logger>>, items: Vec<(Event, Option<Box<Store>>)>, f: fn(Event) -> Out, r: &'static mut Cache, p: *const Raw, d: Box<dyn Handler>, q: a::b::Deep, s: std::sync::Arc<Shared>, t: (), n: !, m: <T as Trait>::Out }\nunion Bits { int: u32, float: f32, ptr: *mut Node }\nenum Signal { Stop, Emit(Event, Vec<Logger>), Move { from: Point, to: Point }, Code = 7 }\n"),
    ("test_modules", "#[cfg(test)]\nmod tests { fn a() {} }\n\n#[cfg(all(test, feature = \"x\"))]\n// a comment between\n#[allow(dead_code)]\nmod more_tests { fn b() {} }\n\n#[cfg(not(test))]\nmod real { fn c() {} }\n\n#[cfg( test )] mod spaced { fn d() {} }\n\nmod inner {\n    #![cfg(test)]\n    fn e() {}\n}\n\n#[cfg(feature = \"latest\")]\npub mod outer { pub mod nested { pub struct Deep; impl Deep { pub fn go(&self) {} } } }\n\n#[cfg(test)]\nmod declared;\nmod plain;\n"),
];

#[test]
fn p4_items() {
    let language = ts_rust::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, src) in P4_CASES {
        let source = src.as_bytes();
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        out.json(
            &json!({"case": name, "bytes": source.len(), "has_error": root.has_error(),
                         "parse_errors": count_parse_errors(root), "sexp": sexp(&language, root)}),
        );
    }
    let tree = parser.parse(P4_CASES[1].1.as_bytes()).expect("parse");
    for (node, _) in walk(tree.root_node()) {
        if node.kind() == "type_parameters" {
            let params: Vec<Value> = node
                .named_children()
                .iter()
                .map(|p| {
                    json!([
                        p.kind(),
                        text(p),
                        text_of(p.child_by_field_name("name")),
                        text_of(p.child_by_field_name("left"))
                    ])
                })
                .collect();
            out.json_unsorted(
                &json!({"type_parameters_of": node.parent().expect("parent").kind(),
                                      "row": node.start_point().row, "params": params}),
            );
        }
    }
    let tree = parser.parse(P4_CASES[3].1.as_bytes()).expect("parse");
    for (node, _) in walk(tree.root_node()) {
        if node.kind() == "field_declaration" || node.kind() == "ordered_field_declaration_list" {
            let types: Vec<Value> = node
                .children_by_field_name("type")
                .iter()
                .map(|t| json!([t.kind(), text(t)]))
                .collect();
            out.json_unsorted(&json!({"field_node": node.kind(), "row": node.start_point().row,
                                      "first_type": node.child_by_field_name("type").expect("type").kind(),
                                      "types": types}));
        }
    }
    assert_recorded("p4_items.py", &out, REC_P4_ITEMS);
}

// --- p5_exprs.py --------------------------------------------------------------------------------

const P5_SOURCE: &str = "impl Engine {\n    fn run(&mut self, cfg: &Config, store: Arc<Store>, n: usize) -> Result<(), Error> {\n        helper();\n        util::helper(1);\n        crate::util::deep::helper();\n        super::other();\n        Store::new(cfg);\n        Self::build(n);\n        a::b::Store::open(\"x\");\n        std::mem::drop(store);\n        Vec::<Event>::new();\n        Vec::<Event>::with_capacity(4);\n        <Event as Default>::default();\n        <Self>::build(1);\n        parse::<u8>(\"1\");\n        self.step();\n        self.logger.warn(\"w\");\n        self.inner.logger.warn(\"w\");\n        self.items.iter().map(|e| e.id).collect::<Vec<_>>();\n        cfg.validate();\n        store.get::<Event>(1);\n        make()(2);\n        (self.callback)(3);\n        handlers[0](4);\n        Engine :: build (5);\n        util\n            ::spaced();\n        println!(\"{}\", render(self));\n        vec![Event::new(), make()];\n        let a: Logger = Logger::new();\n        let b = Store::open(\"y\")?;\n        let c = fetch(cfg).await?;\n        let d = Event { id: 1 };\n        let e = Self { n };\n        let f = a::b::Event { id: 2, ..Default::default() };\n        let g = Wrapper::<u8> { v: 1 };\n        let (h, i) = pair();\n        let mut j: Vec<Event> = Vec::new();\n        let k = &Store::new(cfg);\n        let l = Box::new(Store::new(cfg));\n        let m = cfg.clone();\n        let Some(o) = maybe() else { return Ok(()) };\n        let p;\n        a.warn(\"a\"); b.close(); c.len(); d.id.to_string(); j.push(d); l.flush(); t.0.run(); x.await.go();\n        if let Some(q) = self.find(n) { q.touch(); }\n        unsafe { raw(1) };\n        async move { later().await };\n        Ok(())\n    }\n}\nconst LIMIT: usize = compute(4);\nstatic TABLE: Table = Table { rows: build_rows() };\n";

fn field(node: Node<'_>, name: &str) -> Value {
    match node.child_by_field_name(name) {
        Some(child) => json!([child.kind(), text(&child)]),
        None => Value::Null,
    }
}

#[test]
fn p5_exprs() {
    let language = ts_rust::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let source = P5_SOURCE.as_bytes();
    let tree = parser.parse(source).expect("parse");
    let root = tree.root_node();
    let mut out = Out::default();
    out.json_unsorted(&json!({"bytes": source.len(), "has_error": root.has_error()}));
    for (node, _) in walk(root) {
        let mut row: Option<Value> = None;
        if node.kind() == "call_expression" {
            let mut func = node.child_by_field_name("function").expect("function");
            let mut r = json!({"call": field(node, "function")});
            if func.kind() == "generic_function" {
                r["generic_inner"] = field(func, "function");
                func = func.child_by_field_name("function").expect("function");
            }
            if func.kind() == "scoped_identifier" {
                r["path"] = field(func, "path");
                r["name"] = field(func, "name");
            } else if func.kind() == "field_expression" {
                r["value"] = field(func, "value");
                r["field"] = field(func, "field");
                if r["value"][0] == "field_expression" {
                    let inner = func.child_by_field_name("value").expect("value");
                    r["value_of_value"] = field(inner, "value");
                    r["field_of_value"] = field(inner, "field");
                }
            }
            row = Some(r);
        } else if node.kind() == "struct_expression" {
            let mut r = json!({"struct": field(node, "name")});
            let name = node.child_by_field_name("name").expect("name");
            if name.kind() != "type_identifier" {
                r["name_fields"] = json!([
                    field(name, "path"),
                    field(name, "name"),
                    field(name, "type")
                ]);
            }
            row = Some(r);
        } else if node.kind() == "let_declaration" {
            let value = node.child_by_field_name("value");
            let mut r = json!({"let": field(node, "pattern"), "type": field(node, "type"),
                               "value": value.map(|v| v.kind())});
            let mut peeled = value;
            while let Some(p) = peeled {
                if p.kind() != "try_expression" && p.kind() != "await_expression" {
                    break;
                }
                peeled = p.named_children().first().copied();
            }
            if peeled != value {
                r["peeled"] = json!(peeled.map(|p| p.kind()));
            }
            row = Some(r);
        } else if ["macro_invocation", "const_item", "static_item"].contains(&node.kind()) {
            let kinds: Vec<&str> = node.children().iter().map(|c| c.kind()).collect();
            row = Some(json!({"other": node.kind(), "children": kinds}));
        }
        if let Some(mut r) = row {
            r["row"] = json!(node.start_point().row);
            out.json(&r);
        }
    }
    assert_recorded("p5_exprs.py", &out, REC_P5_EXPRS);
}

// --- p6_comments.py and p7_positions.py ---------------------------------------------------------

/// [depth, field, type, start_byte, end_byte, start row, start column, end row, end column, marks,
/// text of a leaf].
fn walk_fields(language: &Language, root: Node<'_>) -> Vec<Value> {
    visits(language, root)
        .into_iter()
        .map(|v| {
            let n = v.node;
            let mut row = vec![
                json!(v.depth),
                json!(v.field),
                json!(n.kind()),
                json!(n.start_byte()),
                json!(n.end_byte()),
                json!(n.start_point().row),
                json!(n.start_point().column),
                json!(n.end_point().row),
                json!(n.end_point().column),
                json!(flags(&n)),
            ];
            if n.children().is_empty() {
                row.push(json!(text(&n)));
            }
            Value::Array(row)
        })
        .collect()
}

fn comments_probe(cases: &[(&str, &str)]) -> Out {
    let language = ts_rust::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, src) in cases {
        let source = src.as_bytes();
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        out.json(
            &json!({"case": name, "bytes": source.len(), "has_error": root.has_error(),
                         "sexp": sexp(&language, root)}),
        );
        for row in walk_fields(&language, root) {
            out.json_unsorted(&row);
        }
        for child in root.children() {
            if ["function_item", "struct_item", "impl_item"].contains(&child.kind()) {
                let mut above = Vec::new();
                let mut sibling = child.prev_sibling();
                while let Some(s) = sibling {
                    if !["attribute_item", "line_comment", "block_comment"].contains(&s.kind()) {
                        break;
                    }
                    above.push(json!([s.kind(), text(&s)]));
                    sibling = s.prev_sibling();
                }
                out.json_unsorted(&json!({"item": child.kind(), "rows": [child.start_point().row, child.end_point().row],
                                          "above": above, "stopped_at": sibling.map(|s| s.kind())}));
            }
        }
    }
    out
}

const P6_CASES: &[(&str, &str)] = &[
    ("doc_comment_kinds", "/// outer line\n//! inner line\n/** outer block */\n/*! inner block */\n// plain line\n/* plain block */\n//// four slashes\n/*** three stars */\n///\nfn documented() {}\n"),
    ("doc_then_attributes", "/// First line.\n/// Second line.\n#[derive(Debug)]\n// plain comment between\n#[repr(C)]\npub struct Point { x: i32 }\n\n/** Block doc. */\n#[inline]\nfn after_block() {}\n\n#![allow(dead_code)]\n/// Doc after an inner attribute.\nfn after_inner() {}\n\nfn plain() {} // trailing comment\n/// Doc on the line after a trailing comment.\nfn next() {}\n"),
];

#[test]
fn p6_comments() {
    let out = comments_probe(P6_CASES);
    assert_recorded("p6_comments.py", &out, REC_P6_COMMENTS);
}

const P7_CASES: &[(&str, &str)] = &[
    ("crlf", "/// Doc.\r\n#[derive(Debug)]\r\npub struct A;\r\n\r\nimpl A {\r\n    fn f(&self) {}\r\n}\r\n"),
    ("leading_blank_and_bom", "\n\n  \n\u{feff}/// Doc.\nfn f() {}\n"),
    ("bom_first", "\u{feff}fn f() {}\n"),
    ("non_ascii", "/// h\u{e9}llo \u{4e16}\u{754c}\nfn caf\u{e9}(\u{fc}: \u{dc}) -> &'static str { \"\u{fc}\" }\n"),
    ("no_final_newline", "/// Doc.\nfn f() {}"),
    ("doc_at_end_of_file", "fn f() {}\n/// dangling"),
];

#[test]
fn p7_positions() {
    let out = comments_probe(P7_CASES);
    assert_recorded("p7_positions.py", &out, REC_P7_POSITIONS);
}

// --- p8_scanner_errors.py -----------------------------------------------------------------------

const P8_CASES: &[(&str, &str)] = &[
    ("scanner_raw_strings", "fn f() { let a = r\"plain \\ \"; let b = r#\"a \"quoted\" b\"#; let c = r##\"x \"# y\"##; let d = br#\"bytes\"#; let e = b'x'; let g = '\\n'; let h = \"esc \\\" \\u{1F600}\"; }\n"),
    ("scanner_comments_floats", "fn f() { /* a /* nested */ b */ let x = 1.0; let y = t.0.1; let r = 0..2; let z = 1.; let e = 2e3; let m = 1.max(2); let l: &'static str = \"s\"; }\n"),
    ("newer_syntax", "struct Grid<const N: usize = 4> { cells: [Cell; N] }\nfn f() { let s = c\"text\"; let p = &raw const x; let g = gen { yield 1; }; }\nunsafe extern \"C\" { pub safe fn sqrt(x: f64) -> f64; }\nfn g() { if let Some(a) = x && let Some(b) = y { use_both(a, b); } let h = async |v| { go(v).await }; }\n"),
    ("test_broken", "fn broken( {{{ struct"),
    ("unclosed", "mod a { impl B { fn f(&self) { g(); \n"),
    ("stray_tokens", "struct A; @@ struct B; $ }\nimpl { ;\nfn ok() { helper(); }\n"),
    ("half_impl", "pub struct Store { items: Vec<Item>, }\n\nimpl Store {\n    pub fn open(path: &str) -> Self {\n        let s = Store { items: load(path)\n    }\n    pub fn close(&self) { self.flush(); }\n}\nfn after() { Store::open(\"x\"); }\n"),
    ("macro_items", "macro_rules! make { ($name:ident) => { struct $name; impl $name { fn new() -> Self { $name } } }; }\nmake!(Widget);\nlazy_static! { static ref TABLE: Table = Table::new(); }\n#[derive(Debug)] struct After;\n"),
    ("empty", ""),
    ("blank", " \n\t\n"),
    ("comment_only", "// nothing here\n/* at all */\n"),
];
const P8_RAW_CASES: &[(&str, &[u8])] = &[
    (
        "invalid_utf8",
        b"fn a() {} // \xff\xfe\nconst S: &str = \"\xc3(\";\nfn b() {}\n",
    ),
    ("nul_byte", b"fn a() {}\x00fn b() {}\n"),
];

const P8_KINDS: [&str; 14] = [
    "struct_item",
    "union_item",
    "enum_item",
    "trait_item",
    "impl_item",
    "mod_item",
    "function_item",
    "function_signature_item",
    "field_declaration",
    "ordered_field_declaration_list",
    "struct_expression",
    "call_expression",
    "macro_invocation",
    "macro_definition",
];

#[test]
fn p8_scanner_errors() {
    let language = ts_rust::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut all: Vec<(&str, &[u8])> = P8_CASES.iter().map(|(n, s)| (*n, s.as_bytes())).collect();
    all.extend(P8_RAW_CASES.iter().copied());
    let mut out = Out::default();
    for (name, source) in all {
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        let (mut rows, mut count, mut errors) = (Vec::new(), 0, 0);
        for (node, depth) in walk(root) {
            count += 1;
            if node.is_error() || node.is_missing() {
                errors += 1;
            }
            if node.is_error() || node.is_missing() || P8_KINDS.contains(&node.kind()) {
                rows.push(json!([
                    depth,
                    node.kind(),
                    node.start_byte(),
                    node.end_byte(),
                    node.start_point().row,
                    node.end_point().row,
                    flags(&node)
                ]));
            }
        }
        out.json(&json!({
            "case": name,
            "bytes": source.len(),
            "root": [root.kind(), root.start_byte(), root.end_byte(), point(root.start_point()), point(root.end_point())],
            "has_error": root.has_error(),
            "parse_errors": errors,
            "node_count": count,
            "child_count": root.children().len(),
            "sexp": sexp(&language, root),
        }));
        out.json_unsorted(&json!({"case": name, "nodes": rows}));
    }
    assert_recorded("p8_scanner_errors.py", &out, REC_P8_SCANNER_ERRORS);
}

// --- p9_runtime_recovery.py ---------------------------------------------------------------------

const P9_CASES: &[(&str, &str)] = &[
    ("two_words_backtick", "an Hir`."),
    ("between_items", "struct S;\na b`\nfn f() {}\n"),
    ("before_function", "fn f() {}\nan Hir`.\nfn g() { h(); }\n"),
    ("in_block", "fn f() { a b` }\n"),
    (
        "after_stray_brace",
        "impl S { fn f(&self) {} }\n} a b`. fn g() {}\n",
    ),
    ("same_one_word", "x`."),
    ("same_in_mod", "mod m { fn f() {} a b` fn g() {} }\n"),
];

#[test]
fn p9_runtime_recovery() {
    let language = ts_rust::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, src) in P9_CASES {
        let source = src.as_bytes();
        let tree = parser.parse(source).expect("parse");
        let root = tree.root_node();
        let mut errors = 0;
        let mut rows = Vec::new();
        for v in visits(&language, root) {
            let node = v.node;
            if node.is_error() || node.is_missing() {
                errors += 1;
            }
            rows.push(json!([
                v.depth,
                node.kind(),
                v.named,
                node.start_byte(),
                node.end_byte(),
                node.start_point().row,
                node.start_point().column,
                node.end_point().row,
                node.end_point().column,
                flags(&node)
            ]));
        }
        out.json(&json!({"case": name, "bytes": source.len(), "has_error": root.has_error(), "parse_errors": errors,
                         "node_count": rows.len(), "sexp": sexp(&language, root)}));
        out.json_unsorted(&json!({"case": name, "nodes": rows}));
    }
    assert_recorded("p9_runtime_recovery.py", &out, REC_P9_RUNTIME_RECOVERY);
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
const REC_P1_LANGUAGE: &str = r#"{"abi_version": 14, "field_count": 31, "handle_is_true": true, "handle_type": "PyCapsule", "module_all": ["HIGHLIGHTS_QUERY", "INJECTIONS_QUERY", "TAGS_QUERY", "language"], "name": null, "node_kind_count": 350, "parse_state_count": 3649, "warnings": []}
{"id": 155, "kind": "source_file", "named": true}
{"id": 174, "kind": "struct_item", "named": true}
{"id": 175, "kind": "union_item", "named": true}
{"id": 176, "kind": "enum_item", "named": true}
{"id": 192, "kind": "trait_item", "named": true}
{"id": 191, "kind": "impl_item", "named": true}
{"id": 171, "kind": "mod_item", "named": true}
{"id": 186, "kind": "function_item", "named": true}
{"id": 187, "kind": "function_signature_item", "named": true}
{"id": 168, "kind": "attribute_item", "named": true}
{"id": 169, "kind": "inner_attribute_item", "named": true}
{"id": 310, "kind": "line_comment", "named": true}
{"id": 314, "kind": "block_comment", "named": true}
{"id": 211, "kind": "parameter", "named": true}
{"id": 209, "kind": "self_parameter", "named": true}
{"id": 210, "kind": "variadic_parameter", "named": true}
{"id": 180, "kind": "field_declaration", "named": true}
{"id": 181, "kind": "ordered_field_declaration_list", "named": true}
{"id": 259, "kind": "struct_expression", "named": true}
{"id": 253, "kind": "call_expression", "named": true}
{"id": 349, "kind": "type_identifier", "named": true}
{"id": 224, "kind": "generic_type", "named": true}
{"id": 229, "kind": "reference_type", "named": true}
{"id": 230, "kind": "pointer_type", "named": true}
{"id": 242, "kind": "scoped_type_identifier", "named": true}
{"id": 240, "kind": "scoped_identifier", "named": true}
{"id": 221, "kind": "tuple_type", "named": true}
{"id": 218, "kind": "array_type", "named": true}
{"id": 223, "kind": "generic_function", "named": true}
{"id": 1, "kind": "identifier", "named": true}
{"id": 285, "kind": "field_expression", "named": true}
{"id": 141, "kind": "self", "named": true}
{"id": 290, "kind": "block", "named": true}
{"id": 201, "kind": "let_declaration", "named": true}
{"id": 245, "kind": "try_expression", "named": true}
{"id": 284, "kind": "await_expression", "named": true}
{"id": 199, "kind": "constrained_type_parameter", "named": true}
{"id": 200, "kind": "optional_type_parameter", "named": true}
{"id": 198, "kind": "const_parameter", "named": true}
{"id": 217, "kind": "lifetime", "named": true}
{"id": null, "kind": "type_parameter", "named": true}
{"id": null, "kind": "lifetime_parameter", "named": true}
{"id": 65535, "kind": "ERROR", "named": true}
{"id": null, "kind": "no_such_kind", "named": true}
{"id": null, "kind": "self", "named": false}
{"id": 94, "kind": "fn", "named": false}
{"id": 98, "kind": "impl", "named": false}
{"id": 102, "kind": "mod", "named": false}
{"id": 82, "kind": "::", "named": false}
{"id": 4, "kind": "(", "named": false}
{"id": 2, "kind": ";", "named": false}
{"id": null, "kind": "no_such_token", "named": false}
{"field": "name", "id": 19}
{"field": "type", "id": 28}
{"field": "trait", "id": 27}
{"field": "parameters", "id": 22}
{"field": "type_arguments", "id": 29}
{"field": "type_parameters", "id": 30}
{"field": "path", "id": 23}
{"field": "function", "id": 13}
{"field": "value", "id": 31}
{"field": "field", "id": 12}
{"field": "body", "id": 5}
{"field": "pattern", "id": 24}
{"field": "left", "id": 15}
{"field": "no_such_field", "id": null}
{"all_fields": [[1, "alias"], [2, "alternative"], [3, "argument"], [4, "arguments"], [5, "body"], [6, "bounds"], [7, "condition"], [8, "consequence"], [9, "default_type"], [10, "doc"], [11, "element"], [12, "field"], [13, "function"], [14, "inner"], [15, "left"], [16, "length"], [17, "list"], [18, "macro"], [19, "name"], [20, "operator"], [21, "outer"], [22, "parameters"], [23, "path"], [24, "pattern"], [25, "return_type"], [26, "right"], [27, "trait"], [28, "type"], [29, "type_arguments"], [30, "type_parameters"], [31, "value"]]}
{"same_tree": true, "tree": "(source_file (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (struct_item (visibility_modifier) name: (type_identifier) type_parameters: (type_parameters (type_identifier)) body: (field_declaration_list (field_declaration name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier)))))) (impl_item type_parameters: (type_parameters (type_identifier)) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) body: (declaration_list (function_item (visibility_modifier) name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (block (struct_expression name: (type_identifier) body: (field_initializer_list (field_initializer field: (field_identifier) value: (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments))))))))))", "two_calls_equal": true}
"#;

/// The recorded stdout of `p2_kinds.py` (the last 20000 characters at most).
const REC_P2_KINDS: &str = r#"350
0 'end' 
1 'identifier' nv
2 ';' v
3 'macro_rules!' v
4 '(' v
5 ')' v
6 '[' v
7 ']' v
8 '{' v
9 '}' v
10 '=>' v
11 ':' v
12 '$' v
13 'token_repetition_pattern_token1' 
14 '+' v
15 '*' v
16 '?' v
17 'block' v
18 'expr' v
19 'ident' v
20 'item' v
21 'lifetime' v
22 'literal' v
23 'meta' v
24 'pat' v
25 'path' v
26 'stmt' v
27 'tt' v
28 'ty' v
29 'vis' v
30 'primitive_type' nv
31 'primitive_type' nv
32 'primitive_type' nv
33 'primitive_type' nv
34 'primitive_type' nv
35 'primitive_type' nv
36 'primitive_type' nv
37 'primitive_type' nv
38 'primitive_type' nv
39 'primitive_type' nv
40 'primitive_type' nv
41 'primitive_type' nv
42 'primitive_type' nv
43 'primitive_type' nv
44 'primitive_type' nv
45 'primitive_type' nv
46 'primitive_type' nv
47 '-' v
48 '/' v
49 '%' v
50 '^' v
51 '!' v
52 '&' v
53 '|' v
54 '&&' v
55 '||' v
56 '<<' v
57 '>>' v
58 '+=' v
59 '-=' v
60 '*=' v
61 '/=' v
62 '%=' v
63 '^=' v
64 '&=' v
65 '|=' v
66 '<<=' v
67 '>>=' v
68 '=' v
69 '==' v
70 '!=' v
71 '>' v
72 '<' v
73 '>=' v
74 '<=' v
75 '@' v
76 '_' v
77 '.' v
78 '..' v
79 '...' v
80 '..=' v
81 ',' v
82 '::' v
83 '->' v
84 '#' v
85 "'" v
86 'as' v
87 'async' v
88 'await' v
89 'break' v
90 'const' v
91 'continue' v
92 'default' v
93 'enum' v
94 'fn' v
95 'for' v
96 'gen' v
97 'if' v
98 'impl' v
99 'let' v
100 'loop' v
101 'match' v
102 'mod' v
103 'pub' v
104 'return' v
105 'static' v
106 'struct' v
107 'trait' v
108 'type' v
109 'union' v
110 'unsafe' v
111 'use' v
112 'where' v
113 'while' v
114 'extern' v
115 'ref' v
116 'else' v
117 'in' v
118 '<' v
119 'dyn' v
120 'mutable_specifier' nv
121 'raw' v
122 'yield' v
123 'move' v
124 'try' v
125 'integer_literal' nv
126 '"' v
127 '"' v
128 'char_literal' nv
129 'escape_sequence' nv
130 'true' v
131 'false' v
132 '//' v
133 'line_comment_token1' 
134 'line_comment_token2' 
135 'line_comment_token3' 
136 '!' v
137 '/' v
138 '/*' v
139 '*/' v
140 'shebang' nv
141 'self' nv
142 'super' nv
143 'crate' nv
144 'metavariable' nv
145 'string_content' nv
146 '_raw_string_literal_start' 
147 'string_content' nv
148 '_raw_string_literal_end' 
149 'float_literal' nv
150 'outer_doc_comment_marker' nv
151 'inner_doc_comment_marker' nv
152 '_block_comment_content' 
153 'doc_comment' nv
154 '_error_sentinel' 
155 'source_file' nv
156 '_statement' 
157 'empty_statement' nv
158 'expression_statement' nv
159 'macro_definition' nv
160 'macro_rule' nv
161 '_token_pattern' 
162 'token_tree_pattern' nv
163 'token_binding_pattern' nv
164 'token_repetition_pattern' nv
165 'fragment_specifier' nv
166 'token_tree' nv
167 'token_repetition' nv
168 'attribute_item' nv
169 'inner_attribute_item' nv
170 'attribute' nv
171 'mod_item' nv
172 'foreign_mod_item' nv
173 'declaration_list' nv
174 'struct_item' nv
175 'union_item' nv
176 'enum_item' nv
177 'enum_variant_list' nv
178 'enum_variant' nv
179 'field_declaration_list' nv
180 'field_declaration' nv
181 'ordered_field_declaration_list' nv
182 'extern_crate_declaration' nv
183 'const_item' nv
184 'static_item' nv
185 'type_item' nv
186 'function_item' nv
187 'function_signature_item' nv
188 'function_modifiers' nv
189 'where_clause' nv
190 'where_predicate' nv
191 'impl_item' nv
192 'trait_item' nv
193 'associated_type' nv
194 'trait_bounds' nv
195 'higher_ranked_trait_bound' nv
196 'removed_trait_bound' nv
197 'type_parameters' nv
198 'const_parameter' nv
199 'constrained_type_parameter' nv
200 'optional_type_parameter' nv
201 'let_declaration' nv
202 'use_declaration' nv
203 '_use_clause' 
204 'scoped_use_list' nv
205 'use_list' nv
206 'use_as_clause' nv
207 'use_wildcard' nv
208 'parameters' nv
209 'self_parameter' nv
210 'variadic_parameter' nv
211 'parameter' nv
212 'extern_modifier' nv
213 'visibility_modifier' nv
214 '_type' 
215 'bracketed_type' nv
216 'qualified_type' nv
217 'lifetime' nv
218 'array_type' nv
219 'for_lifetimes' nv
220 'function_type' nv
221 'tuple_type' nv
222 'unit_type' nv
223 'generic_function' nv
224 'generic_type' nv
225 'generic_type_with_turbofish' nv
226 'bounded_type' nv
227 'type_arguments' nv
228 'type_binding' nv
229 'reference_type' nv
230 'pointer_type' nv
231 'never_type' nv
232 'abstract_type' nv
233 'dynamic_type' nv
234 '_expression_except_range' 
235 '_expression' 
236 'macro_invocation' nv
237 'token_tree' nv
238 '_delim_tokens' 
239 '_non_delim_token' 
240 'scoped_identifier' nv
241 'scoped_type_identifier' nv
242 'scoped_type_identifier' nv
243 'range_expression' nv
244 'unary_expression' nv
245 'try_expression' nv
246 'reference_expression' nv
247 'binary_expression' nv
248 'assignment_expression' nv
249 'compound_assignment_expr' nv
250 'type_cast_expression' nv
251 'return_expression' nv
252 'yield_expression' nv
253 'call_expression' nv
254 'arguments' nv
255 'array_expression' nv
256 'parenthesized_expression' nv
257 'tuple_expression' nv
258 'unit_expression' nv
259 'struct_expression' nv
260 'field_initializer_list' nv
261 'shorthand_field_initializer' nv
262 'field_initializer' nv
263 'base_field_initializer' nv
264 'if_expression' nv
265 'let_condition' nv
266 '_let_chain' 
267 '_condition' 
268 'else_clause' nv
269 'match_expression' nv
270 'match_block' nv
271 'match_arm' nv
272 'match_arm' nv
273 'match_pattern' nv
274 'while_expression' nv
275 'loop_expression' nv
276 'for_expression' nv
277 'const_block' nv
278 'closure_expression' nv
279 'closure_parameters' nv
280 'label' nv
281 'break_expression' nv
282 'continue_expression' nv
283 'index_expression' nv
284 'await_expression' nv
285 'field_expression' nv
286 'unsafe_block' nv
287 'async_block' nv
288 'gen_block' nv
289 'try_block' nv
290 'block' nv
291 '_pattern' 
292 'tuple_pattern' nv
293 'slice_pattern' nv
294 'tuple_struct_pattern' nv
295 'struct_pattern' nv
296 'field_pattern' nv
297 'remaining_field_pattern' nv
298 'mut_pattern' nv
299 'range_pattern' nv
300 'ref_pattern' nv
301 'captured_pattern' nv
302 'reference_pattern' nv
303 'or_pattern' nv
304 '_literal' 
305 '_literal_pattern' 
306 'negative_literal' nv
307 'string_literal' nv
308 'raw_string_literal' nv
309 'boolean_literal' nv
310 'line_comment' nv
311 '_line_doc_comment_marker' 
312 'inner_doc_comment_marker' nv
313 'outer_doc_comment_marker' nv
314 'block_comment' nv
315 '_block_doc_comment_marker' 
316 'source_file_repeat1' 
317 'macro_definition_repeat1' 
318 'token_tree_pattern_repeat1' 
319 'token_tree_repeat1' 
320 '_non_special_token_repeat1' 
321 'declaration_list_repeat1' 
322 'enum_variant_list_repeat1' 
323 'enum_variant_list_repeat2' 
324 'field_declaration_list_repeat1' 
325 'ordered_field_declaration_list_repeat1' 
326 'function_modifiers_repeat1' 
327 'where_clause_repeat1' 
328 'trait_bounds_repeat1' 
329 'type_parameters_repeat1' 
330 'use_list_repeat1' 
331 'parameters_repeat1' 
332 'for_lifetimes_repeat1' 
333 'tuple_type_repeat1' 
334 'type_arguments_repeat1' 
335 'delim_token_tree_repeat1' 
336 'arguments_repeat1' 
337 'tuple_expression_repeat1' 
338 'field_initializer_list_repeat1' 
339 'match_block_repeat1' 
340 'match_arm_repeat1' 
341 'closure_parameters_repeat1' 
342 'tuple_pattern_repeat1' 
343 'slice_pattern_repeat1' 
344 'struct_pattern_repeat1' 
345 'string_literal_repeat1' 
346 'field_identifier' nv
347 'let_chain' nv
348 'shorthand_field_identifier' nv
349 'type_identifier' nv
"#;

/// The recorded stdout of `p3_sample.py` (the last 20000 characters at most).
const REC_P3_SAMPLE: &str = r#"{"bytes": 1571, "has_error": false, "node_count": 598, "root": ["source_file", 0, 1571, [0, 0], [80, 0]]}
(source_file (use_declaration argument: (scoped_identifier path: (scoped_identifier path: (identifier) name: (identifier)) name: (identifier))) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (trait_item (visibility_modifier) name: (type_identifier) body: (declaration_list (function_signature_item name: (identifier) parameters: (parameters (self_parameter (mutable_specifier) (self)))))) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (struct_item (visibility_modifier) name: (type_identifier)) (impl_item type: (type_identifier) body: (declaration_list (function_item (visibility_modifier) name: (identifier) parameters: (parameters) return_type: (type_identifier) body: (block (identifier))) (function_item (visibility_modifier) name: (identifier) parameters: (parameters (self_parameter (self)) (parameter pattern: (identifier) type: (reference_type type: (primitive_type)))) body: (block)))) (struct_item (visibility_modifier) name: (type_identifier) body: (field_declaration_list (field_declaration (visibility_modifier) name: (field_identifier) type: (primitive_type)))) (enum_item (visibility_modifier) name: (type_identifier) body: (enum_variant_list (enum_variant name: (identifier)) (enum_variant name: (identifier) body: (ordered_field_declaration_list type: (type_identifier))))) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (attribute_item (attribute (identifier) arguments: (token_tree (identifier) (identifier)))) (struct_item (visibility_modifier) name: (type_identifier) type_parameters: (type_parameters (type_identifier)) body: (field_declaration_list (field_declaration name: (field_identifier) type: (primitive_type)) (field_declaration name: (field_identifier) type: (type_identifier)) (field_declaration name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier)))) (field_declaration name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (primitive_type) (type_identifier)))))) (impl_item type_parameters: (type_parameters (type_identifier)) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) body: (declaration_list (function_item (visibility_modifier) name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (primitive_type))) return_type: (type_identifier) body: (block (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments (identifier) (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments)))))) (function_item name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (primitive_type)) (parameter pattern: (identifier) type: (type_identifier))) return_type: (type_identifier) body: (block (struct_expression name: (type_identifier) body: (field_initializer_list (shorthand_field_initializer (identifier)) (shorthand_field_initializer (identifier)) (field_initializer field: (field_identifier) value: (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments))) (field_initializer field: (field_identifier) value: (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments))))))) (function_item (visibility_modifier) name: (identifier) parameters: (parameters (self_parameter (mutable_specifier) (self)) (parameter pattern: (identifier) type: (type_identifier))) body: (block (expression_statement (call_expression function: (field_expression value: (self) field: (field_identifier)) arguments: (arguments))) (expression_statement (call_expression function: (field_expression value: (field_expression value: (self) field: (field_identifier)) field: (field_identifier)) arguments: (arguments (string_literal (string_content))))) (let_declaration pattern: (identifier) value: (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments))) (expression_statement (call_expression function: (field_expression value: (identifier) field: (field_identifier)) arguments: (arguments (string_literal (string_content))))) (let_declaration pattern: (identifier) value: (struct_expression name: (type_identifier) body: (field_initializer_list (field_initializer field: (field_identifier) value: (integer_literal))))) (expression_statement (call_expression function: (identifier) arguments: (arguments (reference_expression value: (identifier))))) (expression_statement (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments))) (expression_statement (call_expression function: (field_expression value: (field_expression value: (self) field: (field_identifier)) field: (field_identifier)) arguments: (arguments (identifier)))) (expression_statement (call_expression function: (scoped_identifier path: (scoped_identifier path: (identifier) name: (identifier)) name: (identifier)) arguments: (arguments (identifier)))))) (function_item name: (identifier) parameters: (parameters (self_parameter (self))) return_type: (primitive_type) body: (block (binary_expression left: (call_expression function: (field_expression value: (call_expression function: (field_expression value: (call_expression function: (field_expression value: (field_expression value: (self) field: (field_identifier)) field: (field_identifier)) arguments: (arguments)) field: (field_identifier)) arguments: (arguments (integer_literal))) field: (field_identifier)) arguments: (arguments)) right: (field_expression value: (self) field: (field_identifier))))))) (impl_item type_parameters: (type_parameters (type_identifier)) trait: (type_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) body: (declaration_list (function_item name: (identifier) parameters: (parameters (self_parameter (mutable_specifier) (self))) body: (block (expression_statement (call_expression function: (field_expression value: (field_expression value: (self) field: (field_identifier)) field: (field_identifier)) arguments: (arguments))))))) (function_item (visibility_modifier) name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (reference_type type: (type_identifier)))) body: (block)) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (mod_item name: (identifier) body: (declaration_list (use_declaration argument: (use_wildcard (super))) (attribute_item (attribute (identifier))) (function_item name: (identifier) parameters: (parameters) body: (block (let_declaration (mutable_specifier) pattern: (identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (primitive_type))) value: (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments (integer_literal)))) (expression_statement (call_expression function: (field_expression value: (identifier) field: (field_identifier)) arguments: (arguments (integer_literal)))))))))
{"above": ["line_comment"], "bytes": [83, 131], "kind": "trait_item", "name": ["type_identifier", "Flushable"], "parent": "source_file", "rows": [3, 5]}
{"above": [], "bytes": [109, 129], "kind": "function_signature_item", "name": ["identifier", "flush"], "params": [["(", "("], ["self_parameter", "&mut self"], [")", ")"]], "parent": "declaration_list", "rows": [4, 4]}
{"above": ["line_comment"], "bytes": [172, 190], "kind": "struct_item", "name": ["type_identifier", "Logger"], "parent": "source_file", "rows": [8, 8]}
{"above": [], "bytes": [192, 297], "kind": "impl_item", "parent": "source_file", "rows": [10, 16], "type": ["type_identifier", "Logger"]}
{"above": [], "bytes": [210, 253], "kind": "function_item", "name": ["identifier", "new"], "params": [["(", "("], [")", ")"]], "parent": "declaration_list", "rows": [11, 13]}
{"above": [], "bytes": [259, 295], "kind": "function_item", "name": ["identifier", "warn"], "params": [["(", "("], ["self_parameter", "&self"], [",", ","], ["parameter", "message: &str"], [")", ")"]], "parent": "declaration_list", "rows": [15, 15]}
{"above": [], "bytes": [299, 336], "kind": "struct_item", "name": ["type_identifier", "Event"], "parent": "source_file", "rows": [18, 20]}
{"above": [], "bytes": [322, 333], "kind": "field_declaration", "name": ["field_identifier", "id"], "parent": "field_declaration_list", "rows": [19, 19]}
{"above": [], "bytes": [338, 384], "kind": "enum_item", "name": ["type_identifier", "Signal"], "parent": "source_file", "rows": [22, 25]}
{"above": [], "bytes": [374, 381], "kind": "ordered_field_declaration_list", "parent": "enum_variant", "rows": [24, 24]}
{"above": ["attribute_item", "line_comment"], "bytes": [462, 578], "kind": "struct_item", "name": ["type_identifier", "Buffer"], "parent": "source_file", "rows": [29, 34]}
{"above": [], "bytes": [489, 504], "kind": "field_declaration", "name": ["field_identifier", "capacity"], "parent": "field_declaration_list", "rows": [30, 30]}
{"above": [], "bytes": [510, 524], "kind": "field_declaration", "name": ["field_identifier", "logger"], "parent": "field_declaration_list", "rows": [31, 31]}
{"above": [], "bytes": [530, 543], "kind": "field_declaration", "name": ["field_identifier", "items"], "parent": "field_declaration_list", "rows": [32, 32]}
{"above": [], "bytes": [549, 575], "kind": "field_declaration", "name": ["field_identifier", "index"], "parent": "field_declaration_list", "rows": [33, 33]}
{"above": [], "bytes": [580, 1280], "kind": "impl_item", "parent": "source_file", "rows": [36, 60], "type": ["generic_type", "Buffer<T>"]}
{"above": [], "bytes": [604, 698], "kind": "function_item", "name": ["identifier", "new"], "params": [["(", "("], ["parameter", "capacity: usize"], [")", ")"]], "parent": "declaration_list", "rows": [37, 39]}
{"above": [], "bytes": [650, 692], "function": ["scoped_identifier", "Self::with_logger"], "kind": "call_expression", "parent": "block", "rows": [38, 38]}
{"above": [], "bytes": [678, 691], "function": ["scoped_identifier", "Logger::new"], "kind": "call_expression", "parent": "arguments", "rows": [38, 38]}
{"above": [], "bytes": [704, 845], "kind": "function_item", "name": ["identifier", "with_logger"], "params": [["(", "("], ["parameter", "capacity: usize"], [",", ","], ["parameter", "logger: Logger"], [")", ")"]], "parent": "declaration_list", "rows": [41, 43]}
{"above": [], "bytes": [770, 839], "kind": "struct_expression", "name": ["type_identifier", "Buffer"], "parent": "block", "rows": [42, 42]}
{"above": [], "bytes": [804, 814], "function": ["scoped_identifier", "Vec::new"], "kind": "call_expression", "parent": "field_initializer", "rows": [42, 42]}
{"above": [], "bytes": [823, 837], "function": ["scoped_identifier", "HashMap::new"], "kind": "call_expression", "parent": "field_initializer", "rows": [42, 42]}
{"above": [], "bytes": [851, 1172], "kind": "function_item", "name": ["identifier", "push"], "params": [["(", "("], ["self_parameter", "&mut self"], [",", ","], ["parameter", "item: T"], [")", ")"]], "parent": "declaration_list", "rows": [45, 55]}
{"above": [], "bytes": [893, 908], "function": ["field_expression", "self.validate"], "kind": "call_expression", "parent": "expression_statement", "rows": [46, 46]}
{"above": [], "bytes": [918, 944], "function": ["field_expression", "self.logger.warn"], "kind": "call_expression", "parent": "expression_statement", "rows": [47, 47]}
{"above": [], "bytes": [966, 979], "function": ["scoped_identifier", "Logger::new"], "kind": "call_expression", "parent": "let_declaration", "rows": [48, 48]}
{"above": [], "bytes": [989, 1008], "function": ["field_expression", "local.warn"], "kind": "call_expression", "parent": "expression_statement", "rows": [49, 49]}
{"above": [], "bytes": [1030, 1045], "kind": "struct_expression", "name": ["type_identifier", "Event"], "parent": "let_declaration", "rows": [50, 50]}
{"above": [], "bytes": [1055, 1069], "function": ["identifier", "record"], "kind": "call_expression", "parent": "expression_statement", "rows": [51, 51]}
{"above": [], "bytes": [1079, 1103], "function": ["scoped_identifier", "external_service::ping"], "kind": "call_expression", "parent": "expression_statement", "rows": [52, 52]}
{"above": [], "bytes": [1113, 1134], "function": ["field_expression", "self.items.push"], "kind": "call_expression", "parent": "expression_statement", "rows": [53, 53]}
{"above": [], "bytes": [1144, 1165], "function": ["scoped_identifier", "std::mem::drop"], "kind": "call_expression", "parent": "expression_statement", "rows": [54, 54]}
{"above": [], "bytes": [1178, 1278], "kind": "function_item", "name": ["identifier", "validate"], "params": [["(", "("], ["self_parameter", "&self"], [")", ")"]], "parent": "declaration_list", "rows": [57, 59]}
{"above": [], "bytes": [1215, 1255], "function": ["field_expression", "self.items.len().checked_add(1).unwrap"], "kind": "call_expression", "parent": "binary_expression", "rows": [58, 58]}
{"above": [], "bytes": [1215, 1246], "function": ["field_expression", "self.items.len().checked_add"], "kind": "call_expression", "parent": "field_expression", "rows": [58, 58]}
{"above": [], "bytes": [1215, 1231], "function": ["field_expression", "self.items.len"], "kind": "call_expression", "parent": "field_expression", "rows": [58, 58]}
{"above": [], "bytes": [1282, 1377], "kind": "impl_item", "parent": "source_file", "rows": [62, 66], "trait": ["type_identifier", "Flushable"], "type": ["generic_type", "Buffer<T>"]}
{"above": [], "bytes": [1320, 1375], "kind": "function_item", "name": ["identifier", "flush"], "params": [["(", "("], ["self_parameter", "&mut self"], [")", ")"]], "parent": "declaration_list", "rows": [63, 65]}
{"above": [], "bytes": [1350, 1368], "function": ["field_expression", "self.items.clear"], "kind": "call_expression", "parent": "expression_statement", "rows": [64, 64]}
{"above": [], "bytes": [1379, 1410], "kind": "function_item", "name": ["identifier", "record"], "params": [["(", "("], ["parameter", "event: &Event"], [")", ")"]], "parent": "source_file", "rows": [68, 68]}
{"above": ["attribute_item"], "bytes": [1425, 1570], "kind": "mod_item", "name": ["identifier", "tests"], "parent": "source_file", "rows": [71, 79]}
{"above": ["attribute_item"], "bytes": [1472, 1568], "kind": "function_item", "name": ["identifier", "pushes"], "params": [["(", "("], [")", ")"]], "parent": "declaration_list", "rows": [75, 78]}
{"above": [], "bytes": [1523, 1537], "function": ["scoped_identifier", "Buffer::new"], "kind": "call_expression", "parent": "let_declaration", "rows": [76, 76]}
{"above": [], "bytes": [1547, 1561], "function": ["field_expression", "buffer.push"], "kind": "call_expression", "parent": "expression_statement", "rows": [77, 77]}
"#;

/// The recorded stdout of `p4_items.py` (the last 20000 characters at most).
const REC_P4_ITEMS: &str = r#"{"bytes": 466, "case": "impl_headers", "has_error": false, "parse_errors": 0, "sexp": "(source_file (impl_item type: (type_identifier) body: (declaration_list)) (impl_item type_parameters: (type_parameters (type_identifier)) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) body: (declaration_list)) (impl_item type_parameters: (type_parameters (constrained_type_parameter left: (type_identifier) bounds: (trait_bounds (type_identifier)))) trait: (type_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) body: (declaration_list)) (impl_item trait: (scoped_type_identifier path: (identifier) name: (type_identifier)) type: (scoped_type_identifier path: (scoped_identifier path: (identifier) name: (identifier)) name: (type_identifier)) body: (declaration_list)) (impl_item trait: (scoped_type_identifier path: (scoped_identifier path: (identifier) name: (identifier)) name: (type_identifier)) type: (type_identifier) body: (declaration_list)) (impl_item type_parameters: (type_parameters (lifetime (identifier))) trait: (generic_type type: (type_identifier) type_arguments: (type_arguments (reference_type (lifetime (identifier)) type: (primitive_type)))) type: (reference_type (lifetime (identifier)) type: (type_identifier)) body: (declaration_list)) (impl_item type_parameters: (type_parameters (type_identifier)) trait: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) type: (pointer_type type: (type_identifier)) body: (declaration_list)) (impl_item trait: (type_identifier) type: (type_identifier) body: (declaration_list)) (impl_item trait: (type_identifier) type: (type_identifier) body: (declaration_list)) (impl_item type_parameters: (type_parameters (type_identifier)) trait: (type_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) (where_clause (where_predicate left: (type_identifier) bounds: (trait_bounds (type_identifier)))) body: (declaration_list (type_item name: (type_identifier) type: (scoped_type_identifier path: (identifier) name: (type_identifier))) (function_item name: (identifier) parameters: (parameters (self_parameter (mutable_specifier) (self))) return_type: (generic_type type: (type_identifier) type_arguments: (type_arguments (scoped_type_identifier path: (identifier) name: (type_identifier)))) body: (block (identifier))))) (impl_item trait: (type_identifier) type: (tuple_type (type_identifier) (type_identifier)) body: (declaration_list)) (impl_item trait: (type_identifier) type: (array_type element: (primitive_type) length: (integer_literal)) body: (declaration_list)) (impl_item type: (dynamic_type trait: (type_identifier)) body: (declaration_list)))"}
{"bytes": 397, "case": "type_parameters", "has_error": true, "parse_errors": 1, "sexp": "(source_file (struct_item name: (type_identifier) type_parameters: (type_parameters (type_identifier) (type_identifier)) body: (field_declaration_list (field_declaration name: (field_identifier) type: (type_identifier)) (field_declaration name: (field_identifier) type: (type_identifier)))) (struct_item name: (type_identifier) type_parameters: (type_parameters (constrained_type_parameter left: (type_identifier) bounds: (trait_bounds (type_identifier))) (lifetime (identifier)) (constrained_type_parameter left: (type_identifier) bounds: (trait_bounds (lifetime (identifier)) (type_identifier)))) body: (field_declaration_list (field_declaration name: (field_identifier) type: (type_identifier)) (field_declaration name: (field_identifier) type: (reference_type (lifetime (identifier)) type: (type_identifier))))) (struct_item name: (type_identifier) type_parameters: (type_parameters (optional_type_parameter name: (type_identifier) default_type: (type_identifier)) (const_parameter name: (identifier) type: (primitive_type)) (ERROR (integer_literal))) body: (field_declaration_list (field_declaration name: (field_identifier) type: (array_type element: (type_identifier) length: (identifier))))) (enum_item name: (type_identifier) type_parameters: (type_parameters (type_identifier) (type_identifier)) body: (enum_variant_list (enum_variant name: (identifier) body: (ordered_field_declaration_list type: (type_identifier))) (enum_variant name: (identifier) body: (ordered_field_declaration_list type: (type_identifier))))) (trait_item name: (type_identifier) type_parameters: (type_parameters (type_identifier)) bounds: (trait_bounds (type_identifier) (type_identifier)) (where_clause (where_predicate left: (type_identifier) bounds: (trait_bounds (type_identifier)))) body: (declaration_list (associated_type name: (type_identifier)) (const_item name: (identifier) type: (primitive_type)) (function_signature_item name: (identifier) type_parameters: (type_parameters (constrained_type_parameter left: (type_identifier) bounds: (trait_bounds (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier)))))) parameters: (parameters (self_parameter (self)) (parameter pattern: (identifier) type: (type_identifier))) return_type: (type_identifier)))) (function_item name: (identifier) type_parameters: (type_parameters (lifetime (identifier)) (constrained_type_parameter left: (type_identifier) bounds: (trait_bounds (type_identifier) (removed_trait_bound (type_identifier)))) (const_parameter name: (identifier) type: (primitive_type))) parameters: (parameters (parameter pattern: (identifier) type: (reference_type (lifetime (identifier)) type: (array_type element: (type_identifier) length: (identifier))))) return_type: (reference_type (lifetime (identifier)) type: (type_identifier)) body: (block (reference_expression value: (index_expression (identifier) (integer_literal))))))"}
{"bytes": 618, "case": "functions", "has_error": false, "parse_errors": 0, "sexp": "(source_file (function_item (visibility_modifier (crate)) (function_modifiers) name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (reference_type type: (primitive_type))) (parameter (mutable_specifier) pattern: (identifier) type: (primitive_type)) (parameter pattern: (tuple_pattern (identifier) (identifier)) type: (tuple_type (primitive_type) (type_identifier))) (parameter type: (type_identifier))) return_type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier) (type_identifier))) body: (block (macro_invocation macro: (identifier) (token_tree)))) (function_item (visibility_modifier) (function_modifiers (extern_modifier (string_literal (string_content)))) name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (pointer_type (mutable_specifier) type: (type_identifier))) (parameter pattern: (identifier) type: (primitive_type))) body: (block)) (function_item name: (identifier) type_parameters: (type_parameters (type_identifier)) parameters: (parameters (parameter pattern: (identifier) type: (abstract_type trait: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))))) (parameter pattern: (identifier) type: (reference_type type: (dynamic_type trait: (function_type trait: (type_identifier) parameters: (parameters (type_identifier)) return_type: (type_identifier))))) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (parameter pattern: (identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))))))) (where_clause (where_predicate left: (type_identifier) bounds: (trait_bounds (type_identifier)))) body: (block)) (foreign_mod_item (extern_modifier (string_literal (string_content))) body: (declaration_list (function_signature_item name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (pointer_type type: (type_identifier))) (variadic_parameter)) return_type: (type_identifier)) (function_signature_item (visibility_modifier) name: (identifier) parameters: (parameters) return_type: (never_type)) (static_item name: (identifier) type: (type_identifier)))) (trait_item name: (type_identifier) body: (declaration_list (function_signature_item name: (identifier) parameters: (parameters (self_parameter (self))) return_type: (primitive_type)) (function_item name: (identifier) parameters: (parameters (parameter pattern: (self) type: (reference_type type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier)))))) return_type: (type_identifier) body: (block (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments)))) (function_signature_item name: (identifier) parameters: (parameters (self_parameter (mutable_specifier) (self)) (parameter pattern: (identifier) type: (type_identifier)))) (function_signature_item name: (identifier) type_parameters: (type_parameters (lifetime (identifier))) parameters: (parameters (self_parameter (lifetime (identifier)) (mutable_specifier) (self))) return_type: (generic_type type: (type_identifier) type_arguments: (type_arguments (bounded_type (dynamic_type trait: (type_identifier)) (lifetime (identifier)))))))))"}
{"bytes": 479, "case": "fields", "has_error": false, "parse_errors": 0, "sexp": "(source_file (struct_item (visibility_modifier) name: (type_identifier)) (struct_item (visibility_modifier) name: (type_identifier) body: (ordered_field_declaration_list (visibility_modifier) type: (type_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))) type: (reference_type (lifetime (identifier)) type: (primitive_type)) type: (array_type element: (type_identifier) length: (integer_literal)))) (struct_item name: (type_identifier) body: (field_declaration_list (field_declaration (visibility_modifier (crate)) name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier)))))) (field_declaration name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (tuple_type (type_identifier) (generic_type type: (type_identifier) type_arguments: (type_arguments (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))))))))) (field_declaration name: (field_identifier) type: (function_type parameters: (parameters (type_identifier)) return_type: (type_identifier))) (field_declaration name: (field_identifier) type: (reference_type (lifetime (identifier)) (mutable_specifier) type: (type_identifier))) (field_declaration name: (field_identifier) type: (pointer_type type: (type_identifier))) (field_declaration name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (dynamic_type trait: (type_identifier))))) (field_declaration name: (field_identifier) type: (scoped_type_identifier path: (scoped_identifier path: (identifier) name: (identifier)) name: (type_identifier))) (field_declaration name: (field_identifier) type: (generic_type type: (scoped_type_identifier path: (scoped_identifier path: (identifier) name: (identifier)) name: (type_identifier)) type_arguments: (type_arguments (type_identifier)))) (field_declaration name: (field_identifier) type: (unit_type)) (field_declaration name: (field_identifier) type: (never_type)) (field_declaration name: (field_identifier) type: (scoped_type_identifier path: (bracketed_type (qualified_type type: (type_identifier) alias: (type_identifier))) name: (type_identifier))))) (union_item name: (type_identifier) body: (field_declaration_list (field_declaration name: (field_identifier) type: (primitive_type)) (field_declaration name: (field_identifier) type: (primitive_type)) (field_declaration name: (field_identifier) type: (pointer_type (mutable_specifier) type: (type_identifier))))) (enum_item name: (type_identifier) body: (enum_variant_list (enum_variant name: (identifier)) (enum_variant name: (identifier) body: (ordered_field_declaration_list type: (type_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier))))) (enum_variant name: (identifier) body: (field_declaration_list (field_declaration name: (field_identifier) type: (type_identifier)) (field_declaration name: (field_identifier) type: (type_identifier)))) (enum_variant name: (identifier) value: (integer_literal)))))"}
{"bytes": 426, "case": "test_modules", "has_error": false, "parse_errors": 0, "sexp": "(source_file (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (mod_item name: (identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters) body: (block)))) (attribute_item (attribute (identifier) arguments: (token_tree (identifier) (token_tree (identifier) (identifier) (string_literal (string_content)))))) (line_comment) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (mod_item name: (identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters) body: (block)))) (attribute_item (attribute (identifier) arguments: (token_tree (identifier) (token_tree (identifier))))) (mod_item name: (identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters) body: (block)))) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (mod_item name: (identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters) body: (block)))) (mod_item name: (identifier) body: (declaration_list (inner_attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (function_item name: (identifier) parameters: (parameters) body: (block)))) (attribute_item (attribute (identifier) arguments: (token_tree (identifier) (string_literal (string_content))))) (mod_item (visibility_modifier) name: (identifier) body: (declaration_list (mod_item (visibility_modifier) name: (identifier) body: (declaration_list (struct_item (visibility_modifier) name: (type_identifier)) (impl_item type: (type_identifier) body: (declaration_list (function_item (visibility_modifier) name: (identifier) parameters: (parameters (self_parameter (self))) body: (block)))))))) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (mod_item name: (identifier)) (mod_item name: (identifier)))"}
{"type_parameters_of": "struct_item", "row": 0, "params": [["type_identifier", "T", null, null], ["type_identifier", "U", null, null]]}
{"type_parameters_of": "struct_item", "row": 1, "params": [["constrained_type_parameter", "T: Clone", null, "T"], ["lifetime", "'a", null, null], ["constrained_type_parameter", "U: 'a + Send", null, "U"]]}
{"type_parameters_of": "struct_item", "row": 2, "params": [["optional_type_parameter", "T = Event", "T", null], ["const_parameter", "const N: usize", "N", null], ["ERROR", "= 4", null, null]]}
{"type_parameters_of": "enum_item", "row": 3, "params": [["type_identifier", "L", null, null], ["type_identifier", "R", null, null]]}
{"type_parameters_of": "trait_item", "row": 4, "params": [["type_identifier", "T", null, null]]}
{"type_parameters_of": "function_signature_item", "row": 4, "params": [["constrained_type_parameter", "V: Into<T>", null, "V"]]}
{"type_parameters_of": "function_item", "row": 5, "params": [["lifetime", "'a", null, null], ["constrained_type_parameter", "T: Ord + ?Sized", null, "T"], ["const_parameter", "const N: usize", "N", null]]}
{"field_node": "ordered_field_declaration_list", "row": 1, "first_type": "type_identifier", "types": [["type_identifier", "Event"], ["generic_type", "Vec<Logger>"], ["reference_type", "&'static str"], ["array_type", "[Point; 2]"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "generic_type", "types": [["generic_type", "Arc<Mutex<Logger>>"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "generic_type", "types": [["generic_type", "Vec<(Event, Option<Box<Store>>)>"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "function_type", "types": [["function_type", "fn(Event) -> Out"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "reference_type", "types": [["reference_type", "&'static mut Cache"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "pointer_type", "types": [["pointer_type", "*const Raw"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "generic_type", "types": [["generic_type", "Box<dyn Handler>"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "scoped_type_identifier", "types": [["scoped_type_identifier", "a::b::Deep"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "generic_type", "types": [["generic_type", "std::sync::Arc<Shared>"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "unit_type", "types": [["unit_type", "()"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "never_type", "types": [["never_type", "!"]]}
{"field_node": "field_declaration", "row": 2, "first_type": "scoped_type_identifier", "types": [["scoped_type_identifier", "<T as Trait>::Out"]]}
{"field_node": "field_declaration", "row": 3, "first_type": "primitive_type", "types": [["primitive_type", "u32"]]}
{"field_node": "field_declaration", "row": 3, "first_type": "primitive_type", "types": [["primitive_type", "f32"]]}
{"field_node": "field_declaration", "row": 3, "first_type": "pointer_type", "types": [["pointer_type", "*mut Node"]]}
{"field_node": "ordered_field_declaration_list", "row": 4, "first_type": "type_identifier", "types": [["type_identifier", "Event"], ["generic_type", "Vec<Logger>"]]}
{"field_node": "field_declaration", "row": 4, "first_type": "type_identifier", "types": [["type_identifier", "Point"]]}
{"field_node": "field_declaration", "row": 4, "first_type": "type_identifier", "types": [["type_identifier", "Point"]]}
"#;

/// The recorded stdout of `p5_exprs.py` (the last 20000 characters at most).
const REC_P5_EXPRS: &str = r#"{"bytes": 1745, "has_error": false}
{"call": ["identifier", "helper"], "row": 2}
{"call": ["scoped_identifier", "util::helper"], "name": ["identifier", "helper"], "path": ["identifier", "util"], "row": 3}
{"call": ["scoped_identifier", "crate::util::deep::helper"], "name": ["identifier", "helper"], "path": ["scoped_identifier", "crate::util::deep"], "row": 4}
{"call": ["scoped_identifier", "super::other"], "name": ["identifier", "other"], "path": ["super", "super"], "row": 5}
{"call": ["scoped_identifier", "Store::new"], "name": ["identifier", "new"], "path": ["identifier", "Store"], "row": 6}
{"call": ["scoped_identifier", "Self::build"], "name": ["identifier", "build"], "path": ["identifier", "Self"], "row": 7}
{"call": ["scoped_identifier", "a::b::Store::open"], "name": ["identifier", "open"], "path": ["scoped_identifier", "a::b::Store"], "row": 8}
{"call": ["scoped_identifier", "std::mem::drop"], "name": ["identifier", "drop"], "path": ["scoped_identifier", "std::mem"], "row": 9}
{"call": ["scoped_identifier", "Vec::<Event>::new"], "name": ["identifier", "new"], "path": ["generic_type", "Vec::<Event>"], "row": 10}
{"call": ["scoped_identifier", "Vec::<Event>::with_capacity"], "name": ["identifier", "with_capacity"], "path": ["generic_type", "Vec::<Event>"], "row": 11}
{"call": ["scoped_identifier", "<Event as Default>::default"], "name": ["identifier", "default"], "path": ["bracketed_type", "<Event as Default>"], "row": 12}
{"call": ["scoped_identifier", "<Self>::build"], "name": ["identifier", "build"], "path": ["bracketed_type", "<Self>"], "row": 13}
{"call": ["generic_function", "parse::<u8>"], "generic_inner": ["identifier", "parse"], "row": 14}
{"call": ["field_expression", "self.step"], "field": ["field_identifier", "step"], "row": 15, "value": ["self", "self"]}
{"call": ["field_expression", "self.logger.warn"], "field": ["field_identifier", "warn"], "field_of_value": ["field_identifier", "logger"], "row": 16, "value": ["field_expression", "self.logger"], "value_of_value": ["self", "self"]}
{"call": ["field_expression", "self.inner.logger.warn"], "field": ["field_identifier", "warn"], "field_of_value": ["field_identifier", "logger"], "row": 17, "value": ["field_expression", "self.inner.logger"], "value_of_value": ["field_expression", "self.inner"]}
{"call": ["generic_function", "self.items.iter().map(|e| e.id).collect::<Vec<_>>"], "field": ["field_identifier", "collect"], "generic_inner": ["field_expression", "self.items.iter().map(|e| e.id).collect"], "row": 18, "value": ["call_expression", "self.items.iter().map(|e| e.id)"]}
{"call": ["field_expression", "self.items.iter().map"], "field": ["field_identifier", "map"], "row": 18, "value": ["call_expression", "self.items.iter()"]}
{"call": ["field_expression", "self.items.iter"], "field": ["field_identifier", "iter"], "field_of_value": ["field_identifier", "items"], "row": 18, "value": ["field_expression", "self.items"], "value_of_value": ["self", "self"]}
{"call": ["field_expression", "cfg.validate"], "field": ["field_identifier", "validate"], "row": 19, "value": ["identifier", "cfg"]}
{"call": ["generic_function", "store.get::<Event>"], "field": ["field_identifier", "get"], "generic_inner": ["field_expression", "store.get"], "row": 20, "value": ["identifier", "store"]}
{"call": ["call_expression", "make()"], "row": 21}
{"call": ["identifier", "make"], "row": 21}
{"call": ["parenthesized_expression", "(self.callback)"], "row": 22}
{"call": ["index_expression", "handlers[0]"], "row": 23}
{"call": ["scoped_identifier", "Engine :: build"], "name": ["identifier", "build"], "path": ["identifier", "Engine"], "row": 24}
{"call": ["scoped_identifier", "util\n            ::spaced"], "name": ["identifier", "spaced"], "path": ["identifier", "util"], "row": 25}
{"children": ["identifier", "!", "token_tree"], "other": "macro_invocation", "row": 27}
{"children": ["identifier", "!", "token_tree"], "other": "macro_invocation", "row": 28}
{"let": ["identifier", "a"], "row": 29, "type": ["type_identifier", "Logger"], "value": "call_expression"}
{"call": ["scoped_identifier", "Logger::new"], "name": ["identifier", "new"], "path": ["identifier", "Logger"], "row": 29}
{"let": ["identifier", "b"], "peeled": "call_expression", "row": 30, "type": null, "value": "try_expression"}
{"call": ["scoped_identifier", "Store::open"], "name": ["identifier", "open"], "path": ["identifier", "Store"], "row": 30}
{"let": ["identifier", "c"], "peeled": "call_expression", "row": 31, "type": null, "value": "try_expression"}
{"call": ["identifier", "fetch"], "row": 31}
{"let": ["identifier", "d"], "row": 32, "type": null, "value": "struct_expression"}
{"row": 32, "struct": ["type_identifier", "Event"]}
{"let": ["identifier", "e"], "row": 33, "type": null, "value": "struct_expression"}
{"row": 33, "struct": ["type_identifier", "Self"]}
{"let": ["identifier", "f"], "row": 34, "type": null, "value": "struct_expression"}
{"name_fields": [["scoped_identifier", "a::b"], ["type_identifier", "Event"], null], "row": 34, "struct": ["scoped_type_identifier", "a::b::Event"]}
{"call": ["scoped_identifier", "Default::default"], "name": ["identifier", "default"], "path": ["identifier", "Default"], "row": 34}
{"let": ["identifier", "g"], "row": 35, "type": null, "value": "struct_expression"}
{"name_fields": [null, null, ["type_identifier", "Wrapper"]], "row": 35, "struct": ["generic_type_with_turbofish", "Wrapper::<u8>"]}
{"let": ["tuple_pattern", "(h, i)"], "row": 36, "type": null, "value": "call_expression"}
{"call": ["identifier", "pair"], "row": 36}
{"let": ["identifier", "j"], "row": 37, "type": ["generic_type", "Vec<Event>"], "value": "call_expression"}
{"call": ["scoped_identifier", "Vec::new"], "name": ["identifier", "new"], "path": ["identifier", "Vec"], "row": 37}
{"let": ["identifier", "k"], "row": 38, "type": null, "value": "reference_expression"}
{"call": ["scoped_identifier", "Store::new"], "name": ["identifier", "new"], "path": ["identifier", "Store"], "row": 38}
{"let": ["identifier", "l"], "row": 39, "type": null, "value": "call_expression"}
{"call": ["scoped_identifier", "Box::new"], "name": ["identifier", "new"], "path": ["identifier", "Box"], "row": 39}
{"call": ["scoped_identifier", "Store::new"], "name": ["identifier", "new"], "path": ["identifier", "Store"], "row": 39}
{"let": ["identifier", "m"], "row": 40, "type": null, "value": "call_expression"}
{"call": ["field_expression", "cfg.clone"], "field": ["field_identifier", "clone"], "row": 40, "value": ["identifier", "cfg"]}
{"let": ["tuple_struct_pattern", "Some(o)"], "row": 41, "type": null, "value": "call_expression"}
{"call": ["identifier", "maybe"], "row": 41}
{"call": ["identifier", "Ok"], "row": 41}
{"let": ["identifier", "p"], "row": 42, "type": null, "value": null}
{"call": ["field_expression", "a.warn"], "field": ["field_identifier", "warn"], "row": 43, "value": ["identifier", "a"]}
{"call": ["field_expression", "b.close"], "field": ["field_identifier", "close"], "row": 43, "value": ["identifier", "b"]}
{"call": ["field_expression", "c.len"], "field": ["field_identifier", "len"], "row": 43, "value": ["identifier", "c"]}
{"call": ["field_expression", "d.id.to_string"], "field": ["field_identifier", "to_string"], "field_of_value": ["field_identifier", "id"], "row": 43, "value": ["field_expression", "d.id"], "value_of_value": ["identifier", "d"]}
{"call": ["field_expression", "j.push"], "field": ["field_identifier", "push"], "row": 43, "value": ["identifier", "j"]}
{"call": ["field_expression", "l.flush"], "field": ["field_identifier", "flush"], "row": 43, "value": ["identifier", "l"]}
{"call": ["field_expression", "t.0.run"], "field": ["field_identifier", "run"], "field_of_value": ["integer_literal", "0"], "row": 43, "value": ["field_expression", "t.0"], "value_of_value": ["identifier", "t"]}
{"call": ["field_expression", "x.await.go"], "field": ["field_identifier", "go"], "row": 43, "value": ["await_expression", "x.await"]}
{"call": ["field_expression", "self.find"], "field": ["field_identifier", "find"], "row": 44, "value": ["self", "self"]}
{"call": ["field_expression", "q.touch"], "field": ["field_identifier", "touch"], "row": 44, "value": ["identifier", "q"]}
{"call": ["identifier", "raw"], "row": 45}
{"call": ["identifier", "later"], "row": 46}
{"call": ["identifier", "Ok"], "row": 47}
{"children": ["const", "identifier", ":", "primitive_type", "=", "call_expression", ";"], "other": "const_item", "row": 50}
{"call": ["identifier", "compute"], "row": 50}
{"children": ["static", "identifier", ":", "type_identifier", "=", "struct_expression", ";"], "other": "static_item", "row": 51}
{"row": 51, "struct": ["type_identifier", "Table"]}
{"call": ["identifier", "build_rows"], "row": 51}
"#;

/// The recorded stdout of `p6_comments.py` (the last 20000 characters at most).
const REC_P6_COMMENTS: &str = r##"{"bytes": 161, "case": "doc_comment_kinds", "has_error": false, "sexp": "(source_file (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (line_comment inner: (inner_doc_comment_marker) doc: (doc_comment)) (block_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (block_comment inner: (inner_doc_comment_marker) doc: (doc_comment)) (line_comment) (block_comment) (line_comment) (block_comment) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (function_item name: (identifier) parameters: (parameters) body: (block)))"}
[0, null, "source_file", 0, 161, 0, 0, 10, 0, ""]
[1, null, "line_comment", 0, 15, 0, 0, 1, 0, ""]
[2, null, "//", 0, 2, 0, 0, 0, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 2, 3, 0, 2, 0, 3, ""]
[3, null, "/", 2, 3, 0, 2, 0, 3, "", "/"]
[2, "doc", "doc_comment", 3, 15, 0, 3, 1, 0, "", " outer line\n"]
[1, null, "line_comment", 15, 30, 1, 0, 2, 0, ""]
[2, null, "//", 15, 17, 1, 0, 1, 2, "", "//"]
[2, "inner", "inner_doc_comment_marker", 17, 18, 1, 2, 1, 3, ""]
[3, null, "!", 17, 18, 1, 2, 1, 3, "", "!"]
[2, "doc", "doc_comment", 18, 30, 1, 3, 2, 0, "", " inner line\n"]
[1, null, "block_comment", 30, 48, 2, 0, 2, 18, ""]
[2, null, "/*", 30, 32, 2, 0, 2, 2, "", "/*"]
[2, "outer", "outer_doc_comment_marker", 32, 33, 2, 2, 2, 3, "", "*"]
[2, "doc", "doc_comment", 33, 46, 2, 3, 2, 16, "", " outer block "]
[2, null, "*/", 46, 48, 2, 16, 2, 18, "", "*/"]
[1, null, "block_comment", 49, 67, 3, 0, 3, 18, ""]
[2, null, "/*", 49, 51, 3, 0, 3, 2, "", "/*"]
[2, "inner", "inner_doc_comment_marker", 51, 52, 3, 2, 3, 3, "", "!"]
[2, "doc", "doc_comment", 52, 65, 3, 3, 3, 16, "", " inner block "]
[2, null, "*/", 65, 67, 3, 16, 3, 18, "", "*/"]
[1, null, "line_comment", 68, 81, 4, 0, 4, 13, ""]
[2, null, "//", 68, 70, 4, 0, 4, 2, "", "//"]
[1, null, "block_comment", 82, 99, 5, 0, 5, 17, ""]
[2, null, "/*", 82, 84, 5, 0, 5, 2, "", "/*"]
[2, null, "*/", 97, 99, 5, 15, 5, 17, "", "*/"]
[1, null, "line_comment", 100, 117, 6, 0, 6, 17, ""]
[2, null, "//", 100, 102, 6, 0, 6, 2, "", "//"]
[1, null, "block_comment", 118, 137, 7, 0, 7, 19, ""]
[2, null, "/*", 118, 120, 7, 0, 7, 2, "", "/*"]
[2, null, "*/", 135, 137, 7, 17, 7, 19, "", "*/"]
[1, null, "line_comment", 138, 142, 8, 0, 9, 0, ""]
[2, null, "//", 138, 140, 8, 0, 8, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 140, 141, 8, 2, 8, 3, ""]
[3, null, "/", 140, 141, 8, 2, 8, 3, "", "/"]
[2, "doc", "doc_comment", 141, 142, 8, 3, 9, 0, "", "\n"]
[1, null, "function_item", 142, 160, 9, 0, 9, 18, ""]
[2, null, "fn", 142, 144, 9, 0, 9, 2, "", "fn"]
[2, "name", "identifier", 145, 155, 9, 3, 9, 13, "", "documented"]
[2, "parameters", "parameters", 155, 157, 9, 13, 9, 15, ""]
[3, null, "(", 155, 156, 9, 13, 9, 14, "", "("]
[3, null, ")", 156, 157, 9, 14, 9, 15, "", ")"]
[2, "body", "block", 158, 160, 9, 16, 9, 18, ""]
[3, null, "{", 158, 159, 9, 16, 9, 17, "", "{"]
[3, null, "}", 159, 160, 9, 17, 9, 18, "", "}"]
{"item": "function_item", "rows": [9, 9], "above": [["line_comment", "///\n"], ["block_comment", "/*** three stars */"], ["line_comment", "//// four slashes"], ["block_comment", "/* plain block */"], ["line_comment", "// plain line"], ["block_comment", "/*! inner block */"], ["block_comment", "/** outer block */"], ["line_comment", "//! inner line\n"], ["line_comment", "/// outer line\n"]], "stopped_at": null}
{"bytes": 333, "case": "doc_then_attributes", "has_error": false, "sexp": "(source_file (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (line_comment) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (struct_item (visibility_modifier) name: (type_identifier) body: (field_declaration_list (field_declaration name: (field_identifier) type: (primitive_type)))) (block_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (attribute_item (attribute (identifier))) (function_item name: (identifier) parameters: (parameters) body: (block)) (inner_attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (function_item name: (identifier) parameters: (parameters) body: (block)) (function_item name: (identifier) parameters: (parameters) body: (block)) (line_comment) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (function_item name: (identifier) parameters: (parameters) body: (block)))"}
[0, null, "source_file", 0, 333, 0, 0, 18, 0, ""]
[1, null, "line_comment", 0, 16, 0, 0, 1, 0, ""]
[2, null, "//", 0, 2, 0, 0, 0, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 2, 3, 0, 2, 0, 3, ""]
[3, null, "/", 2, 3, 0, 2, 0, 3, "", "/"]
[2, "doc", "doc_comment", 3, 16, 0, 3, 1, 0, "", " First line.\n"]
[1, null, "line_comment", 16, 33, 1, 0, 2, 0, ""]
[2, null, "//", 16, 18, 1, 0, 1, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 18, 19, 1, 2, 1, 3, ""]
[3, null, "/", 18, 19, 1, 2, 1, 3, "", "/"]
[2, "doc", "doc_comment", 19, 33, 1, 3, 2, 0, "", " Second line.\n"]
[1, null, "attribute_item", 33, 49, 2, 0, 2, 16, ""]
[2, null, "#", 33, 34, 2, 0, 2, 1, "", "#"]
[2, null, "[", 34, 35, 2, 1, 2, 2, "", "["]
[2, null, "attribute", 35, 48, 2, 2, 2, 15, ""]
[3, null, "identifier", 35, 41, 2, 2, 2, 8, "", "derive"]
[3, "arguments", "token_tree", 41, 48, 2, 8, 2, 15, ""]
[4, null, "(", 41, 42, 2, 8, 2, 9, "", "("]
[4, null, "identifier", 42, 47, 2, 9, 2, 14, "", "Debug"]
[4, null, ")", 47, 48, 2, 14, 2, 15, "", ")"]
[2, null, "]", 48, 49, 2, 15, 2, 16, "", "]"]
[1, null, "line_comment", 50, 74, 3, 0, 3, 24, ""]
[2, null, "//", 50, 52, 3, 0, 3, 2, "", "//"]
[1, null, "attribute_item", 75, 85, 4, 0, 4, 10, ""]
[2, null, "#", 75, 76, 4, 0, 4, 1, "", "#"]
[2, null, "[", 76, 77, 4, 1, 4, 2, "", "["]
[2, null, "attribute", 77, 84, 4, 2, 4, 9, ""]
[3, null, "identifier", 77, 81, 4, 2, 4, 6, "", "repr"]
[3, "arguments", "token_tree", 81, 84, 4, 6, 4, 9, ""]
[4, null, "(", 81, 82, 4, 6, 4, 7, "", "("]
[4, null, "identifier", 82, 83, 4, 7, 4, 8, "", "C"]
[4, null, ")", 83, 84, 4, 8, 4, 9, "", ")"]
[2, null, "]", 84, 85, 4, 9, 4, 10, "", "]"]
[1, null, "struct_item", 86, 113, 5, 0, 5, 27, ""]
[2, null, "visibility_modifier", 86, 89, 5, 0, 5, 3, ""]
[3, null, "pub", 86, 89, 5, 0, 5, 3, "", "pub"]
[2, null, "struct", 90, 96, 5, 4, 5, 10, "", "struct"]
[2, "name", "type_identifier", 97, 102, 5, 11, 5, 16, "", "Point"]
[2, "body", "field_declaration_list", 103, 113, 5, 17, 5, 27, ""]
[3, null, "{", 103, 104, 5, 17, 5, 18, "", "{"]
[3, null, "field_declaration", 105, 111, 5, 19, 5, 25, ""]
[4, "name", "field_identifier", 105, 106, 5, 19, 5, 20, "", "x"]
[4, null, ":", 106, 107, 5, 20, 5, 21, "", ":"]
[4, "type", "primitive_type", 108, 111, 5, 22, 5, 25, "", "i32"]
[3, null, "}", 112, 113, 5, 26, 5, 27, "", "}"]
[1, null, "block_comment", 115, 132, 7, 0, 7, 17, ""]
[2, null, "/*", 115, 117, 7, 0, 7, 2, "", "/*"]
[2, "outer", "outer_doc_comment_marker", 117, 118, 7, 2, 7, 3, "", "*"]
[2, "doc", "doc_comment", 118, 130, 7, 3, 7, 15, "", " Block doc. "]
[2, null, "*/", 130, 132, 7, 15, 7, 17, "", "*/"]
[1, null, "attribute_item", 133, 142, 8, 0, 8, 9, ""]
[2, null, "#", 133, 134, 8, 0, 8, 1, "", "#"]
[2, null, "[", 134, 135, 8, 1, 8, 2, "", "["]
[2, null, "attribute", 135, 141, 8, 2, 8, 8, ""]
[3, null, "identifier", 135, 141, 8, 2, 8, 8, "", "inline"]
[2, null, "]", 141, 142, 8, 8, 8, 9, "", "]"]
[1, null, "function_item", 143, 162, 9, 0, 9, 19, ""]
[2, null, "fn", 143, 145, 9, 0, 9, 2, "", "fn"]
[2, "name", "identifier", 146, 157, 9, 3, 9, 14, "", "after_block"]
[2, "parameters", "parameters", 157, 159, 9, 14, 9, 16, ""]
[3, null, "(", 157, 158, 9, 14, 9, 15, "", "("]
[3, null, ")", 158, 159, 9, 15, 9, 16, "", ")"]
[2, "body", "block", 160, 162, 9, 17, 9, 19, ""]
[3, null, "{", 160, 161, 9, 17, 9, 18, "", "{"]
[3, null, "}", 161, 162, 9, 18, 9, 19, "", "}"]
[1, null, "inner_attribute_item", 164, 184, 11, 0, 11, 20, ""]
[2, null, "#", 164, 165, 11, 0, 11, 1, "", "#"]
[2, null, "!", 165, 166, 11, 1, 11, 2, "", "!"]
[2, null, "[", 166, 167, 11, 2, 11, 3, "", "["]
[2, null, "attribute", 167, 183, 11, 3, 11, 19, ""]
[3, null, "identifier", 167, 172, 11, 3, 11, 8, "", "allow"]
[3, "arguments", "token_tree", 172, 183, 11, 8, 11, 19, ""]
[4, null, "(", 172, 173, 11, 8, 11, 9, "", "("]
[4, null, "identifier", 173, 182, 11, 9, 11, 18, "", "dead_code"]
[4, null, ")", 182, 183, 11, 18, 11, 19, "", ")"]
[2, null, "]", 183, 184, 11, 19, 11, 20, "", "]"]
[1, null, "line_comment", 185, 219, 12, 0, 13, 0, ""]
[2, null, "//", 185, 187, 12, 0, 12, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 187, 188, 12, 2, 12, 3, ""]
[3, null, "/", 187, 188, 12, 2, 12, 3, "", "/"]
[2, "doc", "doc_comment", 188, 219, 12, 3, 13, 0, "", " Doc after an inner attribute.\n"]
[1, null, "function_item", 219, 238, 13, 0, 13, 19, ""]
[2, null, "fn", 219, 221, 13, 0, 13, 2, "", "fn"]
[2, "name", "identifier", 222, 233, 13, 3, 13, 14, "", "after_inner"]
[2, "parameters", "parameters", 233, 235, 13, 14, 13, 16, ""]
[3, null, "(", 233, 234, 13, 14, 13, 15, "", "("]
[3, null, ")", 234, 235, 13, 15, 13, 16, "", ")"]
[2, "body", "block", 236, 238, 13, 17, 13, 19, ""]
[3, null, "{", 236, 237, 13, 17, 13, 18, "", "{"]
[3, null, "}", 237, 238, 13, 18, 13, 19, "", "}"]
[1, null, "function_item", 240, 253, 15, 0, 15, 13, ""]
[2, null, "fn", 240, 242, 15, 0, 15, 2, "", "fn"]
[2, "name", "identifier", 243, 248, 15, 3, 15, 8, "", "plain"]
[2, "parameters", "parameters", 248, 250, 15, 8, 15, 10, ""]
[3, null, "(", 248, 249, 15, 8, 15, 9, "", "("]
[3, null, ")", 249, 250, 15, 9, 15, 10, "", ")"]
[2, "body", "block", 251, 253, 15, 11, 15, 13, ""]
[3, null, "{", 251, 252, 15, 11, 15, 12, "", "{"]
[3, null, "}", 252, 253, 15, 12, 15, 13, "", "}"]
[1, null, "line_comment", 254, 273, 15, 14, 15, 33, ""]
[2, null, "//", 254, 256, 15, 14, 15, 16, "", "//"]
[1, null, "line_comment", 274, 320, 16, 0, 17, 0, ""]
[2, null, "//", 274, 276, 16, 0, 16, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 276, 277, 16, 2, 16, 3, ""]
[3, null, "/", 276, 277, 16, 2, 16, 3, "", "/"]
[2, "doc", "doc_comment", 277, 320, 16, 3, 17, 0, "", " Doc on the line after a trailing comment.\n"]
[1, null, "function_item", 320, 332, 17, 0, 17, 12, ""]
[2, null, "fn", 320, 322, 17, 0, 17, 2, "", "fn"]
[2, "name", "identifier", 323, 327, 17, 3, 17, 7, "", "next"]
[2, "parameters", "parameters", 327, 329, 17, 7, 17, 9, ""]
[3, null, "(", 327, 328, 17, 7, 17, 8, "", "("]
[3, null, ")", 328, 329, 17, 8, 17, 9, "", ")"]
[2, "body", "block", 330, 332, 17, 10, 17, 12, ""]
[3, null, "{", 330, 331, 17, 10, 17, 11, "", "{"]
[3, null, "}", 331, 332, 17, 11, 17, 12, "", "}"]
{"item": "struct_item", "rows": [5, 5], "above": [["attribute_item", "#[repr(C)]"], ["line_comment", "// plain comment between"], ["attribute_item", "#[derive(Debug)]"], ["line_comment", "/// Second line.\n"], ["line_comment", "/// First line.\n"]], "stopped_at": null}
{"item": "function_item", "rows": [9, 9], "above": [["attribute_item", "#[inline]"], ["block_comment", "/** Block doc. */"]], "stopped_at": "struct_item"}
{"item": "function_item", "rows": [13, 13], "above": [["line_comment", "/// Doc after an inner attribute.\n"]], "stopped_at": "inner_attribute_item"}
{"item": "function_item", "rows": [15, 15], "above": [], "stopped_at": "function_item"}
{"item": "function_item", "rows": [17, 17], "above": [["line_comment", "/// Doc on the line after a trailing comment.\n"], ["line_comment", "// trailing comment"]], "stopped_at": "function_item"}
"##;

/// The recorded stdout of `p7_positions.py` (the last 20000 characters at most).
const REC_P7_POSITIONS: &str = r##"{"bytes": 78, "case": "crlf", "has_error": false, "sexp": "(source_file (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (struct_item (visibility_modifier) name: (type_identifier)) (impl_item type: (type_identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters (self_parameter (self))) body: (block)))))"}
[0, null, "source_file", 0, 78, 0, 0, 7, 0, ""]
[1, null, "line_comment", 0, 10, 0, 0, 1, 0, ""]
[2, null, "//", 0, 2, 0, 0, 0, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 2, 3, 0, 2, 0, 3, ""]
[3, null, "/", 2, 3, 0, 2, 0, 3, "", "/"]
[2, "doc", "doc_comment", 3, 10, 0, 3, 1, 0, "", " Doc.\r\n"]
[1, null, "attribute_item", 10, 26, 1, 0, 1, 16, ""]
[2, null, "#", 10, 11, 1, 0, 1, 1, "", "#"]
[2, null, "[", 11, 12, 1, 1, 1, 2, "", "["]
[2, null, "attribute", 12, 25, 1, 2, 1, 15, ""]
[3, null, "identifier", 12, 18, 1, 2, 1, 8, "", "derive"]
[3, "arguments", "token_tree", 18, 25, 1, 8, 1, 15, ""]
[4, null, "(", 18, 19, 1, 8, 1, 9, "", "("]
[4, null, "identifier", 19, 24, 1, 9, 1, 14, "", "Debug"]
[4, null, ")", 24, 25, 1, 14, 1, 15, "", ")"]
[2, null, "]", 25, 26, 1, 15, 1, 16, "", "]"]
[1, null, "struct_item", 28, 41, 2, 0, 2, 13, ""]
[2, null, "visibility_modifier", 28, 31, 2, 0, 2, 3, ""]
[3, null, "pub", 28, 31, 2, 0, 2, 3, "", "pub"]
[2, null, "struct", 32, 38, 2, 4, 2, 10, "", "struct"]
[2, "name", "type_identifier", 39, 40, 2, 11, 2, 12, "", "A"]
[2, null, ";", 40, 41, 2, 12, 2, 13, "", ";"]
[1, null, "impl_item", 45, 76, 4, 0, 6, 1, ""]
[2, null, "impl", 45, 49, 4, 0, 4, 4, "", "impl"]
[2, "type", "type_identifier", 50, 51, 4, 5, 4, 6, "", "A"]
[2, "body", "declaration_list", 52, 76, 4, 7, 6, 1, ""]
[3, null, "{", 52, 53, 4, 7, 4, 8, "", "{"]
[3, null, "function_item", 59, 73, 5, 4, 5, 18, ""]
[4, null, "fn", 59, 61, 5, 4, 5, 6, "", "fn"]
[4, "name", "identifier", 62, 63, 5, 7, 5, 8, "", "f"]
[4, "parameters", "parameters", 63, 70, 5, 8, 5, 15, ""]
[5, null, "(", 63, 64, 5, 8, 5, 9, "", "("]
[5, null, "self_parameter", 64, 69, 5, 9, 5, 14, ""]
[6, null, "&", 64, 65, 5, 9, 5, 10, "", "&"]
[6, null, "self", 65, 69, 5, 10, 5, 14, "", "self"]
[5, null, ")", 69, 70, 5, 14, 5, 15, "", ")"]
[4, "body", "block", 71, 73, 5, 16, 5, 18, ""]
[5, null, "{", 71, 72, 5, 16, 5, 17, "", "{"]
[5, null, "}", 72, 73, 5, 17, 5, 18, "", "}"]
[3, null, "}", 75, 76, 6, 0, 6, 1, "", "}"]
{"item": "struct_item", "rows": [2, 2], "above": [["attribute_item", "#[derive(Debug)]"], ["line_comment", "/// Doc.\r\n"]], "stopped_at": null}
{"item": "impl_item", "rows": [4, 6], "above": [], "stopped_at": "struct_item"}
{"bytes": 27, "case": "leading_blank_and_bom", "has_error": true, "sexp": "(source_file (ERROR (UNEXPECTED 65279) (call_expression function: (field_expression value: (identifier) field: (field_identifier)) (ERROR (identifier)) arguments: (arguments))) (expression_statement (block)))"}
[0, null, "source_file", 5, 27, 3, 0, 5, 0, "H"]
[1, null, "ERROR", 5, 23, 3, 0, 4, 6, "EH"]
[2, null, "ERROR", 5, 8, 3, 0, 3, 3, "E", "\ufeff"]
[2, null, "/", 8, 9, 3, 3, 3, 4, "", "/"]
[2, null, "/", 9, 10, 3, 4, 3, 5, "", "/"]
[2, null, "/", 10, 11, 3, 5, 3, 6, "", "/"]
[2, null, "call_expression", 12, 23, 3, 7, 4, 6, "H"]
[3, "function", "field_expression", 12, 19, 3, 7, 4, 2, ""]
[4, "value", "identifier", 12, 15, 3, 7, 3, 10, "", "Doc"]
[4, null, ".", 15, 16, 3, 10, 3, 11, "", "."]
[4, "field", "field_identifier", 17, 19, 4, 0, 4, 2, "", "fn"]
[3, null, "ERROR", 20, 21, 4, 3, 4, 4, "EH"]
[4, null, "identifier", 20, 21, 4, 3, 4, 4, "", "f"]
[3, "arguments", "arguments", 21, 23, 4, 4, 4, 6, ""]
[4, null, "(", 21, 22, 4, 4, 4, 5, "", "("]
[4, null, ")", 22, 23, 4, 5, 4, 6, "", ")"]
[1, null, "expression_statement", 24, 26, 4, 7, 4, 9, ""]
[2, null, "block", 24, 26, 4, 7, 4, 9, ""]
[3, null, "{", 24, 25, 4, 7, 4, 8, "", "{"]
[3, null, "}", 25, 26, 4, 8, 4, 9, "", "}"]
{"bytes": 13, "case": "bom_first", "has_error": false, "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)))"}
[0, null, "source_file", 3, 13, 0, 3, 1, 0, ""]
[1, null, "function_item", 3, 12, 0, 3, 0, 12, ""]
[2, null, "fn", 3, 5, 0, 3, 0, 5, "", "fn"]
[2, "name", "identifier", 6, 7, 0, 6, 0, 7, "", "f"]
[2, "parameters", "parameters", 7, 9, 0, 7, 0, 9, ""]
[3, null, "(", 7, 8, 0, 7, 0, 8, "", "("]
[3, null, ")", 8, 9, 0, 8, 0, 9, "", ")"]
[2, "body", "block", 10, 12, 0, 10, 0, 12, ""]
[3, null, "{", 10, 11, 0, 10, 0, 11, "", "{"]
[3, null, "}", 11, 12, 0, 11, 0, 12, "", "}"]
{"item": "function_item", "rows": [0, 0], "above": [], "stopped_at": null}
{"bytes": 60, "case": "non_ascii", "has_error": false, "sexp": "(source_file (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (function_item name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (type_identifier))) return_type: (reference_type (lifetime (identifier)) type: (primitive_type)) body: (block (string_literal (string_content)))))"}
[0, null, "source_file", 0, 60, 0, 0, 2, 0, ""]
[1, null, "line_comment", 0, 18, 0, 0, 1, 0, ""]
[2, null, "//", 0, 2, 0, 0, 0, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 2, 3, 0, 2, 0, 3, ""]
[3, null, "/", 2, 3, 0, 2, 0, 3, "", "/"]
[2, "doc", "doc_comment", 3, 18, 0, 3, 1, 0, "", " h\u00e9llo \u4e16\u754c\n"]
[1, null, "function_item", 18, 59, 1, 0, 1, 41, ""]
[2, null, "fn", 18, 20, 1, 0, 1, 2, "", "fn"]
[2, "name", "identifier", 21, 26, 1, 3, 1, 8, "", "caf\u00e9"]
[2, "parameters", "parameters", 26, 34, 1, 8, 1, 16, ""]
[3, null, "(", 26, 27, 1, 8, 1, 9, "", "("]
[3, null, "parameter", 27, 33, 1, 9, 1, 15, ""]
[4, "pattern", "identifier", 27, 29, 1, 9, 1, 11, "", "\u00fc"]
[4, null, ":", 29, 30, 1, 11, 1, 12, "", ":"]
[4, "type", "type_identifier", 31, 33, 1, 13, 1, 15, "", "\u00dc"]
[3, null, ")", 33, 34, 1, 15, 1, 16, "", ")"]
[2, null, "->", 35, 37, 1, 17, 1, 19, "", "->"]
[2, "return_type", "reference_type", 38, 50, 1, 20, 1, 32, ""]
[3, null, "&", 38, 39, 1, 20, 1, 21, "", "&"]
[3, null, "lifetime", 39, 46, 1, 21, 1, 28, ""]
[4, null, "'", 39, 40, 1, 21, 1, 22, "", "'"]
[4, null, "identifier", 40, 46, 1, 22, 1, 28, "", "static"]
[3, "type", "primitive_type", 47, 50, 1, 29, 1, 32, "", "str"]
[2, "body", "block", 51, 59, 1, 33, 1, 41, ""]
[3, null, "{", 51, 52, 1, 33, 1, 34, "", "{"]
[3, null, "string_literal", 53, 57, 1, 35, 1, 39, ""]
[4, null, "\"", 53, 54, 1, 35, 1, 36, "", "\""]
[4, null, "string_content", 54, 56, 1, 36, 1, 38, "", "\u00fc"]
[4, null, "\"", 56, 57, 1, 38, 1, 39, "", "\""]
[3, null, "}", 58, 59, 1, 40, 1, 41, "", "}"]
{"item": "function_item", "rows": [1, 1], "above": [["line_comment", "/// h\u00e9llo \u4e16\u754c\n"]], "stopped_at": null}
{"bytes": 18, "case": "no_final_newline", "has_error": false, "sexp": "(source_file (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)) (function_item name: (identifier) parameters: (parameters) body: (block)))"}
[0, null, "source_file", 0, 18, 0, 0, 1, 9, ""]
[1, null, "line_comment", 0, 9, 0, 0, 1, 0, ""]
[2, null, "//", 0, 2, 0, 0, 0, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 2, 3, 0, 2, 0, 3, ""]
[3, null, "/", 2, 3, 0, 2, 0, 3, "", "/"]
[2, "doc", "doc_comment", 3, 9, 0, 3, 1, 0, "", " Doc.\n"]
[1, null, "function_item", 9, 18, 1, 0, 1, 9, ""]
[2, null, "fn", 9, 11, 1, 0, 1, 2, "", "fn"]
[2, "name", "identifier", 12, 13, 1, 3, 1, 4, "", "f"]
[2, "parameters", "parameters", 13, 15, 1, 4, 1, 6, ""]
[3, null, "(", 13, 14, 1, 4, 1, 5, "", "("]
[3, null, ")", 14, 15, 1, 5, 1, 6, "", ")"]
[2, "body", "block", 16, 18, 1, 7, 1, 9, ""]
[3, null, "{", 16, 17, 1, 7, 1, 8, "", "{"]
[3, null, "}", 17, 18, 1, 8, 1, 9, "", "}"]
{"item": "function_item", "rows": [1, 1], "above": [["line_comment", "/// Doc.\n"]], "stopped_at": null}
{"bytes": 22, "case": "doc_at_end_of_file", "has_error": false, "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)) (line_comment outer: (outer_doc_comment_marker) doc: (doc_comment)))"}
[0, null, "source_file", 0, 22, 0, 0, 1, 12, ""]
[1, null, "function_item", 0, 9, 0, 0, 0, 9, ""]
[2, null, "fn", 0, 2, 0, 0, 0, 2, "", "fn"]
[2, "name", "identifier", 3, 4, 0, 3, 0, 4, "", "f"]
[2, "parameters", "parameters", 4, 6, 0, 4, 0, 6, ""]
[3, null, "(", 4, 5, 0, 4, 0, 5, "", "("]
[3, null, ")", 5, 6, 0, 5, 0, 6, "", ")"]
[2, "body", "block", 7, 9, 0, 7, 0, 9, ""]
[3, null, "{", 7, 8, 0, 7, 0, 8, "", "{"]
[3, null, "}", 8, 9, 0, 8, 0, 9, "", "}"]
[1, null, "line_comment", 10, 22, 1, 0, 1, 12, ""]
[2, null, "//", 10, 12, 1, 0, 1, 2, "", "//"]
[2, "outer", "outer_doc_comment_marker", 12, 13, 1, 2, 1, 3, ""]
[3, null, "/", 12, 13, 1, 2, 1, 3, "", "/"]
[2, "doc", "doc_comment", 13, 22, 1, 3, 1, 12, "", " dangling"]
{"item": "function_item", "rows": [0, 0], "above": [], "stopped_at": null}
"##;

/// The recorded stdout of `p8_scanner_errors.py` (the last 20000 characters at most).
const REC_P8_SCANNER_ERRORS: &str = r#"{"bytes": 159, "case": "scanner_raw_strings", "child_count": 1, "has_error": false, "node_count": 62, "parse_errors": 0, "root": ["source_file", 0, 159, [0, 0], [1, 0]], "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block (let_declaration pattern: (identifier) value: (raw_string_literal (string_content))) (let_declaration pattern: (identifier) value: (raw_string_literal (string_content))) (let_declaration pattern: (identifier) value: (raw_string_literal (string_content))) (let_declaration pattern: (identifier) value: (raw_string_literal (string_content))) (let_declaration pattern: (identifier) value: (char_literal)) (let_declaration pattern: (identifier) value: (char_literal)) (let_declaration pattern: (identifier) value: (string_literal (string_content) (escape_sequence) (string_content) (escape_sequence))))))"}
{"case": "scanner_raw_strings", "nodes": [[1, "function_item", 0, 158, 0, 0, ""]]}
{"bytes": 146, "case": "scanner_comments_floats", "child_count": 1, "has_error": false, "node_count": 82, "parse_errors": 0, "root": ["source_file", 0, 146, [0, 0], [1, 0]], "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block (block_comment) (let_declaration pattern: (identifier) value: (float_literal)) (let_declaration pattern: (identifier) value: (field_expression value: (field_expression value: (identifier) field: (integer_literal)) field: (integer_literal))) (let_declaration pattern: (identifier) value: (range_expression (integer_literal) (integer_literal))) (let_declaration pattern: (identifier) value: (float_literal)) (let_declaration pattern: (identifier) value: (float_literal)) (let_declaration pattern: (identifier) value: (call_expression function: (field_expression value: (integer_literal) field: (field_identifier)) arguments: (arguments (integer_literal)))) (let_declaration pattern: (identifier) type: (reference_type (lifetime (identifier)) type: (primitive_type)) value: (string_literal (string_content))))))"}
{"case": "scanner_comments_floats", "nodes": [[1, "function_item", 0, 145, 0, 0, ""], [4, "call_expression", 107, 115, 0, 0, ""]]}
{"bytes": 288, "case": "newer_syntax", "child_count": 5, "has_error": true, "node_count": 166, "parse_errors": 4, "root": ["source_file", 0, 288, [0, 0], [4, 0]], "sexp": "(source_file (struct_item name: (type_identifier) type_parameters: (type_parameters (const_parameter name: (identifier) type: (primitive_type)) (ERROR (integer_literal))) body: (field_declaration_list (field_declaration name: (field_identifier) type: (array_type element: (type_identifier) length: (identifier))))) (function_item name: (identifier) parameters: (parameters) body: (block (let_declaration pattern: (identifier) value: (string_literal (string_content))) (let_declaration pattern: (identifier) value: (reference_expression value: (identifier))) (let_declaration pattern: (identifier) value: (gen_block (block (expression_statement (yield_expression (integer_literal)))))))) (function_signature_item (function_modifiers (extern_modifier (string_literal (string_content)))) (ERROR (identifier)) name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (primitive_type))) return_type: (primitive_type)) (ERROR) (function_item name: (identifier) parameters: (parameters) body: (block (expression_statement (if_expression condition: (let_chain (let_condition pattern: (tuple_struct_pattern type: (identifier) (identifier)) value: (identifier)) (let_condition pattern: (tuple_struct_pattern type: (identifier) (identifier)) value: (identifier))) consequence: (block (expression_statement (call_expression function: (identifier) arguments: (arguments (identifier) (identifier))))))) (let_declaration pattern: (identifier) (ERROR) value: (closure_expression parameters: (closure_parameters (identifier)) body: (block (await_expression (call_expression function: (identifier) arguments: (arguments (identifier))))))))))"}
{"case": "newer_syntax", "nodes": [[1, "struct_item", 0, 52, 0, 0, "H"], [3, "ERROR", 27, 30, 0, 0, "EH"], [3, "field_declaration", 34, 50, 0, 0, ""], [1, "function_item", 53, 128, 1, 1, ""], [1, "function_signature_item", 129, 181, 2, 2, "H"], [2, "ERROR", 147, 157, 2, 2, "EH"], [1, "ERROR", 182, 183, 2, 2, "EH"], [1, "function_item", 184, 287, 3, 3, "H"], [7, "call_expression", 233, 247, 3, 3, ""], [4, "ERROR", 259, 264, 3, 3, "EH"], [7, "call_expression", 271, 276, 3, 3, ""]]}
{"bytes": 21, "case": "test_broken", "child_count": 1, "has_error": true, "node_count": 11, "parse_errors": 2, "root": ["source_file", 0, 21, [0, 0], [0, 21]], "sexp": "(source_file (ERROR (identifier) (parameters (MISSING \")\"))))"}
{"case": "test_broken", "nodes": [[1, "ERROR", 0, 21, 0, 0, "EH"], [3, ")", 10, 10, 0, 0, "MH"]]}
{"bytes": 37, "case": "unclosed", "child_count": 11, "has_error": true, "node_count": 23, "parse_errors": 1, "root": ["ERROR", 0, 37, [0, 0], [1, 0]], "sexp": "(ERROR (identifier) (type_identifier) (identifier) (parameters (self_parameter (self))) (expression_statement (call_expression function: (identifier) arguments: (arguments))))"}
{"case": "unclosed", "nodes": [[0, "ERROR", 0, 37, 0, 1, "EH"], [2, "call_expression", 31, 34, 0, 0, ""]]}
{"bytes": 58, "case": "stray_tokens", "child_count": 4, "has_error": true, "node_count": 35, "parse_errors": 2, "root": ["source_file", 0, 58, [0, 0], [3, 0]], "sexp": "(source_file (struct_item name: (type_identifier)) (ERROR) (struct_item name: (type_identifier)) (ERROR (empty_statement) (function_item name: (identifier) parameters: (parameters) body: (block (expression_statement (call_expression function: (identifier) arguments: (arguments)))))))"}
{"case": "stray_tokens", "nodes": [[1, "struct_item", 0, 9, 0, 0, ""], [1, "ERROR", 10, 12, 0, 0, "EH"], [1, "struct_item", 13, 22, 0, 0, ""], [1, "ERROR", 23, 57, 0, 2, "EH"], [2, "function_item", 36, 57, 2, 2, ""], [5, "call_expression", 46, 54, 2, 2, ""]]}
{"bytes": 216, "case": "half_impl", "child_count": 2, "has_error": true, "node_count": 110, "parse_errors": 2, "root": ["source_file", 0, 216, [0, 0], [9, 0]], "sexp": "(source_file (struct_item (visibility_modifier) name: (type_identifier) body: (field_declaration_list (field_declaration name: (field_identifier) type: (generic_type type: (type_identifier) type_arguments: (type_arguments (type_identifier)))))) (impl_item type: (type_identifier) body: (declaration_list (function_item (visibility_modifier) name: (identifier) parameters: (parameters (parameter pattern: (identifier) type: (reference_type type: (primitive_type)))) return_type: (type_identifier) body: (block (let_declaration pattern: (identifier) value: (struct_expression name: (type_identifier) body: (field_initializer_list (field_initializer field: (field_identifier) value: (call_expression function: (identifier) arguments: (arguments (identifier)))))) (MISSING \";\")) (function_item (visibility_modifier) name: (identifier) parameters: (parameters (self_parameter (self))) body: (block (expression_statement (call_expression function: (field_expression value: (self) field: (field_identifier)) arguments: (arguments))))))) (function_item name: (identifier) parameters: (parameters) body: (block (expression_statement (call_expression function: (scoped_identifier path: (identifier) name: (identifier)) arguments: (arguments (string_literal (string_content))))))) (MISSING \"}\"))))"}
{"case": "half_impl", "nodes": [[1, "struct_item", 0, 38, 0, 0, ""], [3, "field_declaration", 19, 35, 0, 0, ""], [1, "impl_item", 40, 215, 2, 8, "H"], [3, "function_item", 57, 182, 3, 7, "H"], [6, "struct_expression", 107, 138, 4, 5, ""], [9, "call_expression", 122, 132, 4, 4, ""], [6, ";", 138, 138, 5, 5, "MH"], [5, "function_item", 143, 180, 6, 6, ""], [8, "call_expression", 165, 177, 6, 6, ""], [3, "function_item", 183, 215, 8, 8, ""], [6, "call_expression", 196, 212, 8, 8, ""], [3, "}", 215, 215, 8, 8, "MH"]]}
{"bytes": 203, "case": "macro_items", "child_count": 5, "has_error": false, "node_count": 81, "parse_errors": 0, "root": ["source_file", 0, 203, [0, 0], [4, 0]], "sexp": "(source_file (macro_definition name: (identifier) (macro_rule left: (token_tree_pattern (token_binding_pattern name: (metavariable) type: (fragment_specifier))) right: (token_tree (metavariable) (metavariable) (token_tree (identifier) (token_tree) (identifier) (token_tree (metavariable)))))) (expression_statement (macro_invocation macro: (identifier) (token_tree (identifier)))) (macro_invocation macro: (identifier) (token_tree (identifier) (identifier) (identifier) (identifier) (identifier) (token_tree))) (attribute_item (attribute (identifier) arguments: (token_tree (identifier)))) (struct_item name: (type_identifier)))"}
{"case": "macro_items", "nodes": [[1, "macro_definition", 0, 99, 0, 0, ""], [2, "macro_invocation", 100, 113, 1, 1, ""], [1, "macro_invocation", 115, 171, 2, 2, ""], [1, "struct_item", 189, 202, 3, 3, ""]]}
{"bytes": 0, "case": "empty", "child_count": 0, "has_error": false, "node_count": 1, "parse_errors": 0, "root": ["source_file", 0, 0, [0, 0], [0, 0]], "sexp": "(source_file)"}
{"case": "empty", "nodes": []}
{"bytes": 4, "case": "blank", "child_count": 0, "has_error": false, "node_count": 1, "parse_errors": 0, "root": ["source_file", 4, 4, [2, 0], [2, 0]], "sexp": "(source_file)"}
{"case": "blank", "nodes": []}
{"bytes": 29, "case": "comment_only", "child_count": 2, "has_error": false, "node_count": 6, "parse_errors": 0, "root": ["source_file", 0, 29, [0, 0], [2, 0]], "sexp": "(source_file (line_comment) (block_comment))"}
{"case": "comment_only", "nodes": []}
{"bytes": 48, "case": "invalid_utf8", "child_count": 4, "has_error": false, "node_count": 34, "parse_errors": 0, "root": ["source_file", 0, 48, [0, 0], [3, 0]], "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)) (line_comment) (const_item name: (identifier) type: (reference_type type: (primitive_type)) value: (string_literal (string_content))) (function_item name: (identifier) parameters: (parameters) body: (block)))"}
{"case": "invalid_utf8", "nodes": [[1, "function_item", 0, 9, 0, 0, ""], [1, "function_item", 38, 47, 2, 2, ""]]}
{"bytes": 20, "case": "nul_byte", "child_count": 3, "has_error": true, "node_count": 21, "parse_errors": 2, "root": ["source_file", 0, 20, [0, 0], [1, 0]], "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)) (ERROR (UNEXPECTED '\\0')) (function_item name: (identifier) parameters: (parameters) body: (block)))"}
{"case": "nul_byte", "nodes": [[1, "function_item", 0, 9, 0, 0, ""], [1, "ERROR", 9, 10, 0, 0, "EH"], [2, "ERROR", 9, 10, 0, 0, "E"], [1, "function_item", 10, 19, 0, 0, ""]]}
"#;

/// The recorded stdout of `p9_runtime_recovery.py` (the last 20000 characters at most).
const REC_P9_RUNTIME_RECOVERY: &str = r#"{"bytes": 8, "case": "two_words_backtick", "has_error": true, "node_count": 7, "parse_errors": 3, "sexp": "(source_file (ERROR (identifier) (identifier) (ERROR (UNEXPECTED '`'))))"}
{"case": "two_words_backtick", "nodes": [[0, "source_file", true, 0, 8, 0, 0, 0, 8, "H"], [1, "ERROR", true, 0, 8, 0, 0, 0, 8, "EH"], [2, "identifier", true, 0, 2, 0, 0, 0, 2, ""], [2, "identifier", true, 3, 6, 0, 3, 0, 6, ""], [2, "ERROR", true, 6, 7, 0, 6, 0, 7, "EH"], [3, "ERROR", true, 6, 7, 0, 6, 0, 7, "E"], [2, ".", false, 7, 8, 0, 7, 0, 8, ""]]}
{"bytes": 25, "case": "between_items", "has_error": true, "node_count": 20, "parse_errors": 3, "sexp": "(source_file (struct_item name: (type_identifier)) (expression_statement (identifier) (MISSING \";\")) (ERROR (identifier) (UNEXPECTED '`')) (function_item name: (identifier) parameters: (parameters) body: (block)))"}
{"case": "between_items", "nodes": [[0, "source_file", true, 0, 25, 0, 0, 3, 0, "H"], [1, "struct_item", true, 0, 9, 0, 0, 0, 9, ""], [2, "struct", false, 0, 6, 0, 0, 0, 6, ""], [2, "type_identifier", true, 7, 8, 0, 7, 0, 8, ""], [2, ";", false, 8, 9, 0, 8, 0, 9, ""], [1, "expression_statement", true, 10, 11, 1, 0, 1, 1, "H"], [2, "identifier", true, 10, 11, 1, 0, 1, 1, ""], [2, ";", false, 11, 11, 1, 1, 1, 1, "MH"], [1, "ERROR", true, 12, 14, 1, 2, 1, 4, "EH"], [2, "identifier", true, 12, 13, 1, 2, 1, 3, ""], [2, "ERROR", true, 13, 14, 1, 3, 1, 4, "E"], [1, "function_item", true, 15, 24, 2, 0, 2, 9, ""], [2, "fn", false, 15, 17, 2, 0, 2, 2, ""], [2, "identifier", true, 18, 19, 2, 3, 2, 4, ""], [2, "parameters", true, 19, 21, 2, 4, 2, 6, ""], [3, "(", false, 19, 20, 2, 4, 2, 5, ""], [3, ")", false, 20, 21, 2, 5, 2, 6, ""], [2, "block", true, 22, 24, 2, 7, 2, 9, ""], [3, "{", false, 22, 23, 2, 7, 2, 8, ""], [3, "}", false, 23, 24, 2, 8, 2, 9, ""]]}
{"bytes": 35, "case": "before_function", "has_error": true, "node_count": 38, "parse_errors": 5, "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)) (expression_statement (identifier) (MISSING \";\")) (expression_statement (call_expression function: (field_expression value: (identifier) (ERROR (UNEXPECTED '`')) field: (field_identifier)) (ERROR (identifier)) arguments: (arguments)) (MISSING \";\")) (expression_statement (block (expression_statement (call_expression function: (identifier) arguments: (arguments))))))"}
{"case": "before_function", "nodes": [[0, "source_file", true, 0, 35, 0, 0, 3, 0, "H"], [1, "function_item", true, 0, 9, 0, 0, 0, 9, ""], [2, "fn", false, 0, 2, 0, 0, 0, 2, ""], [2, "identifier", true, 3, 4, 0, 3, 0, 4, ""], [2, "parameters", true, 4, 6, 0, 4, 0, 6, ""], [3, "(", false, 4, 5, 0, 4, 0, 5, ""], [3, ")", false, 5, 6, 0, 5, 0, 6, ""], [2, "block", true, 7, 9, 0, 7, 0, 9, ""], [3, "{", false, 7, 8, 0, 7, 0, 8, ""], [3, "}", false, 8, 9, 0, 8, 0, 9, ""], [1, "expression_statement", true, 10, 12, 1, 0, 1, 2, "H"], [2, "identifier", true, 10, 12, 1, 0, 1, 2, ""], [2, ";", false, 12, 12, 1, 2, 1, 2, "MH"], [1, "expression_statement", true, 13, 25, 1, 3, 2, 6, "H"], [2, "call_expression", true, 13, 25, 1, 3, 2, 6, "H"], [3, "field_expression", true, 13, 21, 1, 3, 2, 2, "H"], [4, "identifier", true, 13, 16, 1, 3, 1, 6, ""], [4, "ERROR", true, 16, 17, 1, 6, 1, 7, "EH"], [5, "ERROR", true, 16, 17, 1, 6, 1, 7, "E"], [4, ".", false, 17, 18, 1, 7, 1, 8, ""], [4, "field_identifier", true, 19, 21, 2, 0, 2, 2, ""], [3, "ERROR", true, 22, 23, 2, 3, 2, 4, "EH"], [4, "identifier", true, 22, 23, 2, 3, 2, 4, ""], [3, "arguments", true, 23, 25, 2, 4, 2, 6, ""], [4, "(", false, 23, 24, 2, 4, 2, 5, ""], [4, ")", false, 24, 25, 2, 5, 2, 6, ""], [2, ";", false, 25, 25, 2, 6, 2, 6, "MH"], [1, "expression_statement", true, 26, 34, 2, 7, 2, 15, ""], [2, "block", true, 26, 34, 2, 7, 2, 15, ""], [3, "{", false, 26, 27, 2, 7, 2, 8, ""], [3, "expression_statement", true, 28, 32, 2, 9, 2, 13, ""], [4, "call_expression", true, 28, 31, 2, 9, 2, 12, ""], [5, "identifier", true, 28, 29, 2, 9, 2, 10, ""], [5, "arguments", true, 29, 31, 2, 10, 2, 12, ""], [6, "(", false, 29, 30, 2, 10, 2, 11, ""], [6, ")", false, 30, 31, 2, 11, 2, 12, ""], [4, ";", false, 31, 32, 2, 12, 2, 13, ""], [3, "}", false, 33, 34, 2, 14, 2, 15, ""]]}
{"bytes": 16, "case": "in_block", "has_error": true, "node_count": 15, "parse_errors": 3, "sexp": "(source_file (function_item name: (identifier) parameters: (parameters) body: (block (ERROR (identifier)) (identifier) (ERROR (UNEXPECTED '`')))))"}
{"case": "in_block", "nodes": [[0, "source_file", true, 0, 16, 0, 0, 1, 0, "H"], [1, "function_item", true, 0, 15, 0, 0, 0, 15, "H"], [2, "fn", false, 0, 2, 0, 0, 0, 2, ""], [2, "identifier", true, 3, 4, 0, 3, 0, 4, ""], [2, "parameters", true, 4, 6, 0, 4, 0, 6, ""], [3, "(", false, 4, 5, 0, 4, 0, 5, ""], [3, ")", false, 5, 6, 0, 5, 0, 6, ""], [2, "block", true, 7, 15, 0, 7, 0, 15, "H"], [3, "{", false, 7, 8, 0, 7, 0, 8, ""], [3, "ERROR", true, 9, 10, 0, 9, 0, 10, "EH"], [4, "identifier", true, 9, 10, 0, 9, 0, 10, ""], [3, "identifier", true, 11, 12, 0, 11, 0, 12, ""], [3, "ERROR", true, 12, 13, 0, 12, 0, 13, "EH"], [4, "ERROR", true, 12, 13, 0, 12, 0, 13, "E"], [3, "}", false, 14, 15, 0, 14, 0, 15, ""]]}
{"bytes": 44, "case": "after_stray_brace", "has_error": true, "node_count": 42, "parse_errors": 6, "sexp": "(source_file (impl_item type: (type_identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters (self_parameter (self))) body: (block)))) (ERROR) (expression_statement (identifier) (MISSING \";\")) (expression_statement (call_expression function: (field_expression value: (identifier) (ERROR (UNEXPECTED '`')) field: (field_identifier)) (ERROR (identifier)) arguments: (arguments)) (MISSING \";\")) (expression_statement (block)))"}
{"case": "after_stray_brace", "nodes": [[0, "source_file", true, 0, 44, 0, 0, 2, 0, "H"], [1, "impl_item", true, 0, 25, 0, 0, 0, 25, ""], [2, "impl", false, 0, 4, 0, 0, 0, 4, ""], [2, "type_identifier", true, 5, 6, 0, 5, 0, 6, ""], [2, "declaration_list", true, 7, 25, 0, 7, 0, 25, ""], [3, "{", false, 7, 8, 0, 7, 0, 8, ""], [3, "function_item", true, 9, 23, 0, 9, 0, 23, ""], [4, "fn", false, 9, 11, 0, 9, 0, 11, ""], [4, "identifier", true, 12, 13, 0, 12, 0, 13, ""], [4, "parameters", true, 13, 20, 0, 13, 0, 20, ""], [5, "(", false, 13, 14, 0, 13, 0, 14, ""], [5, "self_parameter", true, 14, 19, 0, 14, 0, 19, ""], [6, "&", false, 14, 15, 0, 14, 0, 15, ""], [6, "self", true, 15, 19, 0, 15, 0, 19, ""], [5, ")", false, 19, 20, 0, 19, 0, 20, ""], [4, "block", true, 21, 23, 0, 21, 0, 23, ""], [5, "{", false, 21, 22, 0, 21, 0, 22, ""], [5, "}", false, 22, 23, 0, 22, 0, 23, ""], [3, "}", false, 24, 25, 0, 24, 0, 25, ""], [1, "ERROR", true, 26, 27, 1, 0, 1, 1, "EH"], [2, "}", false, 26, 27, 1, 0, 1, 1, ""], [1, "expression_statement", true, 28, 29, 1, 2, 1, 3, "H"], [2, "identifier", true, 28, 29, 1, 2, 1, 3, ""], [2, ";", false, 29, 29, 1, 3, 1, 3, "MH"], [1, "expression_statement", true, 30, 40, 1, 4, 1, 14, "H"], [2, "call_expression", true, 30, 40, 1, 4, 1, 14, "H"], [3, "field_expression", true, 30, 36, 1, 4, 1, 10, "H"], [4, "identifier", true, 30, 31, 1, 4, 1, 5, ""], [4, "ERROR", true, 31, 32, 1, 5, 1, 6, "EH"], [5, "ERROR", true, 31, 32, 1, 5, 1, 6, "E"], [4, ".", false, 32, 33, 1, 6, 1, 7, ""], [4, "field_identifier", true, 34, 36, 1, 8, 1, 10, ""], [3, "ERROR", true, 37, 38, 1, 11, 1, 12, "EH"], [4, "identifier", true, 37, 38, 1, 11, 1, 12, ""], [3, "arguments", true, 38, 40, 1, 12, 1, 14, ""], [4, "(", false, 38, 39, 1, 12, 1, 13, ""], [4, ")", false, 39, 40, 1, 13, 1, 14, ""], [2, ";", false, 40, 40, 1, 14, 1, 14, "MH"], [1, "expression_statement", true, 41, 43, 1, 15, 1, 17, ""], [2, "block", true, 41, 43, 1, 15, 1, 17, ""], [3, "{", false, 41, 42, 1, 15, 1, 16, ""], [3, "}", false, 42, 43, 1, 16, 1, 17, ""]]}
{"bytes": 3, "case": "same_one_word", "has_error": true, "node_count": 6, "parse_errors": 3, "sexp": "(source_file (ERROR (identifier) (ERROR (UNEXPECTED '`'))))"}
{"case": "same_one_word", "nodes": [[0, "source_file", true, 0, 3, 0, 0, 0, 3, "H"], [1, "ERROR", true, 0, 3, 0, 0, 0, 3, "EH"], [2, "identifier", true, 0, 1, 0, 0, 0, 1, ""], [2, "ERROR", true, 1, 2, 0, 1, 0, 2, "EH"], [3, "ERROR", true, 1, 2, 0, 1, 0, 2, "E"], [2, ".", false, 2, 3, 0, 2, 0, 3, ""]]}
{"bytes": 35, "case": "same_in_mod", "has_error": true, "node_count": 29, "parse_errors": 2, "sexp": "(source_file (mod_item name: (identifier) body: (declaration_list (function_item name: (identifier) parameters: (parameters) body: (block)) (ERROR (identifier) (identifier) (UNEXPECTED '`')) (function_item name: (identifier) parameters: (parameters) body: (block)))))"}
{"case": "same_in_mod", "nodes": [[0, "source_file", true, 0, 35, 0, 0, 1, 0, "H"], [1, "mod_item", true, 0, 34, 0, 0, 0, 34, "H"], [2, "mod", false, 0, 3, 0, 0, 0, 3, ""], [2, "identifier", true, 4, 5, 0, 4, 0, 5, ""], [2, "declaration_list", true, 6, 34, 0, 6, 0, 34, "H"], [3, "{", false, 6, 7, 0, 6, 0, 7, ""], [3, "function_item", true, 8, 17, 0, 8, 0, 17, ""], [4, "fn", false, 8, 10, 0, 8, 0, 10, ""], [4, "identifier", true, 11, 12, 0, 11, 0, 12, ""], [4, "parameters", true, 12, 14, 0, 12, 0, 14, ""], [5, "(", false, 12, 13, 0, 12, 0, 13, ""], [5, ")", false, 13, 14, 0, 13, 0, 14, ""], [4, "block", true, 15, 17, 0, 15, 0, 17, ""], [5, "{", false, 15, 16, 0, 15, 0, 16, ""], [5, "}", false, 16, 17, 0, 16, 0, 17, ""], [3, "ERROR", true, 18, 22, 0, 18, 0, 22, "EH"], [4, "identifier", true, 18, 19, 0, 18, 0, 19, ""], [4, "identifier", true, 20, 21, 0, 20, 0, 21, ""], [4, "ERROR", true, 21, 22, 0, 21, 0, 22, "E"], [3, "function_item", true, 23, 32, 0, 23, 0, 32, ""], [4, "fn", false, 23, 25, 0, 23, 0, 25, ""], [4, "identifier", true, 26, 27, 0, 26, 0, 27, ""], [4, "parameters", true, 27, 29, 0, 27, 0, 29, ""], [5, "(", false, 27, 28, 0, 27, 0, 28, ""], [5, ")", false, 28, 29, 0, 28, 0, 29, ""], [4, "block", true, 30, 32, 0, 30, 0, 32, ""], [5, "{", false, 30, 31, 0, 30, 0, 31, ""], [5, "}", false, 31, 32, 0, 31, 0, 32, ""], [3, "}", false, 33, 34, 0, 33, 0, 34, ""]]}
"#;
