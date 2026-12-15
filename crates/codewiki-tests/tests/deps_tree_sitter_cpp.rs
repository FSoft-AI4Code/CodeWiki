//! Probe tests of the facade `codewiki::deps::ts_cpp` (the Python package `tree_sitter_cpp` 0.23.4).
//! Each test is one probe recorded on the Python package `tree-sitter-cpp`, translated to the facade's API (with
//! the `ts` facade to parse); its expected value is the probe's output recorded on the real library
//! (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_cpp;
use serde_json::{json, Value};

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: &[&str] = &[
    "translation_unit",
    "class_specifier",
    "struct_specifier",
    "function_definition",
    "declaration",
    "alias_declaration",
    "type_definition",
    "namespace_definition",
    "init_declarator",
    "identifier",
    "type_identifier",
    "field_identifier",
    "namespace_identifier",
    "qualified_identifier",
    "primitive_type",
    "template_type",
    "generic_type",
    "call_expression",
    "field_expression",
    "base_class_clause",
    "new_expression",
    "compound_statement",
    "field_declaration_list",
    "parameter_declaration",
    "template_declaration",
    "template_parameter_list",
    "function_declarator",
    "pointer_declarator",
    "reference_declarator",
    "parenthesized_declarator",
    "attributed_declarator",
    "array_declarator",
    "ERROR",
    "no_such_kind",
];
const P1_ANONYMOUS: &[&str] = &[
    "namespace",
    "class",
    "struct",
    "(",
    ";",
    "::",
    "no_such_token",
];
const P1_FIELDS: &[&str] = &["declarator", "parameters", "type", "no_such_field"];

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
    let language = ts_cpp::language();
    let mut out = Out::default();
    // module_all, handle_type, handle_is_true and warnings are facts of the Python module (its
    // `__all__`, the PyCapsule handle, no warning): the facade is the one function `language()`. They
    // are printed as the Python package 0.23.4 has them; the rest is read from the facade's grammar.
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

    let (first, second) = (ts_cpp::language(), ts_cpp::language());
    let source =
        b"class Node {\npublic:\n    Node &parent();\n};\nNode &Node::parent() { return *this; }\n";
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

// --- p2_parse_cpp.py ----------------------------------------------------------------------------

const P2_CASES: &[(&str, &str)] = &[
    ("declarators_sample", "class Node {\npublic:\n    Node &parent();\n    const char *name() const;\n};\n\nNode &Node::parent() { return *this; }\nconst char *Node::name() const { parent(); return \"n\"; }\nstatic Node **roots(int n) { return 0; }\nAPI size_t count(Node *n) { roots(1); return 0; }\n"),
    ("class_members", "#include <string>\n#include \"shape.h\"\n\nclass Circle : public Shape, private detail::Counter {\npublic:\n    explicit Circle(double r) : radius_(r) {}\n    ~Circle() override;\n    double area() const override { return 3.14 * radius_ * radius_; }\n    static Circle *make(double r) { return new Circle(r); }\n    bool operator==(const Circle &o) const { return radius_ == o.radius_; }\nprivate:\n    double radius_ = 0.0;\n    std::string label_;\n};\n\nCircle::~Circle() {}\n"),
    ("struct_typedef_alias", "struct Point { int x; int y; };\ntypedef struct Point Point_t;\ntypedef unsigned long long u64;\nusing Id = unsigned int;\nusing Table = std::map<std::string, std::vector<int>>;\nenum class Color { Red, Green };\nunion Value { int i; float f; };\n"),
    ("namespaces_globals", "namespace app {\nnamespace detail { int hidden = 1; }\nnamespace { int local; }\nint counter = 0;\nconst char *kName = \"app\";\nextern int shared;\nstatic std::vector<int> items;\nConfig g_config;\nint table[4] = {1, 2, 3, 4};\n}\nnamespace a::b::c { void f(); }\ninline namespace v1 { void g() {} }\n"),
    ("calls_and_new", "void run(Engine *engine, Config cfg) {\n    Logger log;\n    log.info(\"start\");\n    engine->start(cfg.threads());\n    auto *w = new Worker(cfg);\n    Widget *v = new ui::Widget();\n    w->pool.submit([&]() { helper(1); });\n    std::sort(items.begin(), items.end());\n    this_thread::yield();\n    obj.inner.method();\n    ptr->next->value();\n    delete w;\n    Base::run();\n    T::create<int>(3);\n}\n"),
    ("templates", "template <typename T, class U = int, int N = 3>\nclass Box {\npublic:\n    T value;\n    template <typename V> V as() const { return static_cast<V>(value); }\n};\n\ntemplate <typename T>\nT maxOf(T a, T b) { return a > b ? a : b; }\n\ntemplate <>\nint maxOf<int>(int a, int b) { return a; }\n\ntemplate <typename... Args>\nvoid log(Args &&...args) { (print(args), ...); }\n\nstd::vector<Box<int, long>> boxes;\n"),
    ("macro_class_export", "class LIB_API logger {\npublic:\n    EXPORT_API void write(const char *msg);\n    VISIBILITY(\"default\") int level() const;\n};\nstruct MY_EXPORT Options { int depth; };\n"),
    ("macro_class_export_normalized", "class logger {\npublic:\n     void write(const char *msg);\n     int level() const;\n};\nstruct Options { int depth; };"),
    ("macro_standalone_lines", "LIB_BEGIN_NAMESPACE\nCONSTEXPR auto bar() { return 1; }\nFORCE_INLINE(always) static int baz(int x) { return bar() + x; }\nLIB_END_NAMESPACE\n"),
    ("macro_standalone_lines_normalized", "\n auto bar() { return 1; }\n static int baz(int x) { return bar() + x; }\n"),
    ("macro_win32_types", "HANDLE open_file(LPCSTR path, DWORD flags);\nDWORD WINAPI worker(LPVOID arg) { return 0; }\nBOOL ok = TRUE;\n"),
    ("macro_win32_types_normalized", " open_file(LPCSTR path,  flags);\n  worker(LPVOID arg) { return 0; }\n ok = TRUE;"),
    ("raw_strings_scanner", "const char *a = R\"(plain \"quotes\" )\";\nconst char *b = R\"sql(select \")\" from t)sql\";\nauto c = u8R\"xy(line1\nline2)xy\";\nconst wchar_t *d = LR\"(w)\";\nchar e = '\\n'; auto f = \"a\" \"b\"; auto g = 0x1Fu + 1'000'000 + 1.5e-3f;\n"),
    ("preprocessor", "#pragma once\n#ifndef GUARD_H\n#define GUARD_H\n#define MAX(a, b) ((a) > (b) ? (a) : (b))\n#if defined(_WIN32) && !defined(NO_EXPORT)\n#  define API __declspec(dllexport)\n#else\n#  define API\n#endif\n#ifdef DEBUG\nvoid trace(const char *fmt, ...);\n#else\ninline void trace(const char *, ...) {}\n#endif\n#endif  // GUARD_H\n"),
    ("modern_cpp", "template <typename T>\nconcept Number = std::integral<T> || std::floating_point<T>;\n\ntemplate <Number T>\nconstexpr T twice(T v) noexcept requires (sizeof(T) > 1) { return v * 2; }\n\ntask<int> fetch() { auto r = co_await get(); co_return r; }\n\nauto [x, y] = pair();\nauto fn = [=, &z](auto &&v) mutable -> decltype(auto) { return v; };\n[[nodiscard]] int must() { if (auto p = find(); p != nullptr) [[likely]] { return 1; } return 0; }\nstruct S { int a : 3; S() = default; S(const S &) = delete; auto operator<=>(const S &) const = default; };\nexport module hello;\nimport std;\n"),
    ("extern_c_and_function_pointers", "extern \"C\" {\nint c_api(int (*cb)(void *, int), void *ctx);\n}\nint (*pick(int k))(int) { return 0; }\nvoid (*handler)(int) = nullptr;\ntypedef void (*callback_t)(const char *, ...);\nint &ref(int &v) { return v; }\nint &&moved(int &&v);\n"),
    ("unclosed", "namespace a { class B { void f() { g(); \n"),
    ("stray_tokens", "int a; @@ int b; $ }\nclass { ;\n"),
    ("empty", ""),
    ("blank", " \n\t\n"),
    ("crlf", "class A {\r\npublic:\r\n    void f();\r\n};\r\nvoid A::f() {}\r\n"),
    ("bom_and_non_ascii", "\u{feff}// h\u{e9}llo \u{4e16}\u{754c}\nint caf\u{e9} = 1; const char *s = \"\u{fc}\";\nvoid f\u{fc}() {}\n"),
];

/// Bytes that are no text (RAW_CASES).
const P2_RAW_CASES: &[(&str, &[u8])] = &[
    (
        "invalid_utf8",
        b"int a = 1; // \xff\xfe\nchar *s = \"\xc3\x28\";\nvoid f() {}\n",
    ),
    ("nul_byte", b"int a;\x00int b;\n"),
];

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
fn p2_parse_cpp() {
    let language = ts_cpp::language();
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
    assert_recorded("p2_parse_cpp.py", &out, REC_P2_PARSE_CPP);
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
    out
}

// --- recorded output of the probes ---

/// The recorded stdout of `p1_language.py` (the last 20000 characters at most).
const REC_P1_LANGUAGE: &str = r#", "}", false, true], [67, "signed", false, true], [68, "unsigned", false, true], [69, "long", false, true], [70, "short", false, true], [71, "[", false, true], [72, "static", false, true], [73, "]", false, true], [74, "=", false, true], [75, "register", false, true], [76, "inline", false, true], [77, "__inline", false, true], [78, "__inline__", false, true], [79, "__forceinline", false, true], [80, "thread_local", false, true], [81, "__thread", false, true], [82, "const", false, true], [83, "constexpr", false, true], [84, "volatile", false, true], [85, "restrict", false, true], [86, "__restrict__", false, true], [87, "_Atomic", false, true], [88, "_Noreturn", false, true], [89, "noreturn", false, true], [90, "_Nonnull", false, true], [91, "mutable", false, true], [92, "constinit", false, true], [93, "consteval", false, true], [94, "alignas", false, true], [95, "_Alignas", false, true], [96, "primitive_type", true, true], [97, "enum", false, true], [98, "class", false, true], [99, "struct", false, true], [100, "union", false, true], [101, ":", false, true], [102, "if", false, true], [103, "else", false, true], [104, "switch", false, true], [105, "case", false, true], [106, "default", false, true], [107, "while", false, true], [108, "do", false, true], [109, "for", false, true], [110, "return", false, true], [111, "break", false, true], [112, "continue", false, true], [113, "goto", false, true], [114, "__try", false, true], [115, "__except", false, true], [116, "__finally", false, true], [117, "__leave", false, true], [118, "?", false, true], [119, "*=", false, true], [120, "/=", false, true], [121, "%=", false, true], [122, "+=", false, true], [123, "-=", false, true], [124, "<<=", false, true], [125, ">>=", false, true], [126, "&=", false, true], [127, "^=", false, true], [128, "|=", false, true], [129, "and_eq", false, true], [130, "or_eq", false, true], [131, "xor_eq", false, true], [132, "not", false, true], [133, "compl", false, true], [134, "<=>", false, true], [135, "or", false, true], [136, "and", false, true], [137, "bitor", false, true], [138, "xor", false, true], [139, "bitand", false, true], [140, "not_eq", false, true], [141, "--", false, true], [142, "++", false, true], [143, "sizeof", false, true], [144, "__alignof__", false, true], [145, "__alignof", false, true], [146, "_alignof", false, true], [147, "alignof", false, true], [148, "_Alignof", false, true], [149, "offsetof", false, true], [150, "_Generic", false, true], [151, "asm", false, true], [152, "__asm__", false, true], [153, "__asm", false, true], [154, "__volatile__", false, true], [155, ".", false, true], [156, ".*", false, true], [157, "->", false, true], [158, "number_literal", true, true], [159, "L'", false, true], [160, "u'", false, true], [161, "U'", false, true], [162, "u8'", false, true], [163, "'", false, true], [164, "character", true, true], [165, "L\"", false, true], [166, "u\"", false, true], [167, "U\"", false, true], [168, "u8\"", false, true], [169, "\"", false, true], [170, "string_content", true, true], [171, "escape_sequence", true, true], [172, "system_lib_string", true, true], [173, "true", true, true], [174, "false", true, true], [175, "NULL", false, true], [176, "nullptr", false, true], [177, "comment", true, true], [178, "auto", true, true], [179, "decltype", false, true], [180, "final", false, true], [181, "override", false, true], [182, "explicit", false, true], [183, "typename", false, true], [184, "template", false, true], [185, ">", false, true], [186, "operator", false, true], [187, "try", false, true], [188, "delete", false, true], [189, "pure_virtual_clause_token1", false, false], [190, "friend", false, true], [191, "public", false, true], [192, "private", false, true], [193, "protected", false, true], [194, "noexcept", false, true], [195, "throw", false, true], [196, "namespace", false, true], [197, "using", false, true], [198, "static_assert", false, true], [199, "concept", false, true], [200, "co_return", false, true], [201, "co_yield", false, true], [202, "catch", false, true], [203, "R\"", false, true], [204, "LR\"", false, true], [205, "uR\"", false, true], [206, "UR\"", false, true], [207, "u8R\"", false, true], [208, "co_await", false, true], [209, "new", false, true], [210, "requires", false, true], [211, "->*", false, true], [212, "()", false, true], [213, "[]", false, true], [214, "\"\"", false, true], [215, "this", true, true], [216, "literal_suffix", true, true], [217, "raw_string_delimiter", true, true], [218, "raw_string_content", true, true], [219, "translation_unit", true, true], [220, "_top_level_item", false, false], [221, "_block_item", false, false], [222, "preproc_include", true, true], [223, "preproc_def", true, true], [224, "preproc_function_def", true, true], [225, "preproc_params", true, true], [226, "preproc_call", true, true], [227, "preproc_if", true, true], [228, "preproc_ifdef", true, true], [229, "preproc_else", true, true], [230, "preproc_elif", true, true], [231, "preproc_elifdef", true, true], [232, "preproc_if", true, true], [233, "preproc_ifdef", true, true], [234, "preproc_else", true, true], [235, "preproc_elif", true, true], [236, "preproc_elifdef", true, true], [237, "preproc_if", true, true], [238, "preproc_ifdef", true, true], [239, "preproc_else", true, true], [240, "preproc_elif", true, true], [241, "preproc_elifdef", true, true], [242, "preproc_if", true, true], [243, "preproc_ifdef", true, true], [244, "preproc_else", true, true], [245, "preproc_elif", true, true], [246, "preproc_elifdef", true, true], [247, "_preproc_expression", false, false], [248, "parenthesized_expression", true, true], [249, "preproc_defined", true, true], [250, "unary_expression", true, true], [251, "call_expression", true, true], [252, "argument_list", true, true], [253, "binary_expression", true, true], [254, "function_definition", true, true], [255, "declaration", true, true], [256, "type_definition", true, true], [257, "_type_definition_type", false, false], [258, "_type_definition_declarators", false, false], [259, "_declaration_modifiers", false, false], [260, "_declaration_specifiers", false, false], [261, "linkage_specification", true, true], [262, "attribute_specifier", true, true], [263, "attribute", true, true], [264, "attribute_declaration", true, true], [265, "ms_declspec_modifier", true, true], [266, "ms_based_modifier", true, true], [267, "ms_call_modifier", true, true], [268, "ms_unaligned_ptr_modifier", true, true], [269, "ms_pointer_modifier", true, true], [270, "declaration_list", true, true], [271, "_declarator", false, false], [272, "_field_declarator", false, false], [273, "_type_declarator", false, false], [274, "_abstract_declarator", false, false], [275, "parenthesized_declarator", true, true], [276, "parenthesized_declarator", true, true], [277, "parenthesized_declarator", true, true], [278, "abstract_parenthesized_declarator", true, true], [279, "attributed_declarator", true, true], [280, "attributed_declarator", true, true], [281, "attributed_declarator", true, true], [282, "pointer_declarator", true, true], [283, "pointer_declarator", true, true], [284, "pointer_type_declarator", true, true], [285, "abstract_pointer_declarator", true, true], [286, "function_declarator", true, true], [287, "function_declarator", true, true], [288, "function_declarator", true, true], [289, "abstract_function_declarator", true, true], [290, "array_declarator", true, true], [291, "array_declarator", true, true], [292, "array_declarator", true, true], [293, "abstract_array_declarator", true, true], [294, "init_declarator", true, true], [295, "compound_statement", true, true], [296, "storage_class_specifier", true, true], [297, "type_qualifier", true, true], [298, "alignas_qualifier", true, true], [299, "type_specifier", false, false], [300, "sized_type_specifier", true, true], [301, "enum_specifier", true, true], [302, "enumerator_list", true, true], [303, "struct_specifier", true, true], [304, "union_specifier", true, true], [305, "field_declaration_list", true, true], [306, "_field_declaration_list_item", false, false], [307, "field_declaration", true, true], [308, "bitfield_clause", true, true], [309, "enumerator", true, true], [310, "parameter_list", true, true], [311, "parameter_declaration", true, true], [312, "attributed_statement", true, true], [313, "statement", false, false], [314, "_top_level_statement", false, false], [315, "labeled_statement", true, true], [316, "expression_statement", true, true], [317, "expression_statement", true, true], [318, "if_statement", true, true], [319, "else_clause", true, true], [320, "switch_statement", true, true], [321, "case_statement", true, true], [322, "while_statement", true, true], [323, "do_statement", true, true], [324, "for_statement", true, true], [325, "_for_statement_body", false, false], [326, "return_statement", true, true], [327, "break_statement", true, true], [328, "continue_statement", true, true], [329, "goto_statement", true, true], [330, "seh_try_statement", true, true], [331, "seh_except_clause", true, true], [332, "seh_finally_clause", true, true], [333, "seh_leave_statement", true, true], [334, "expression", false, false], [335, "_string", false, false], [336, "comma_expression", true, true], [337, "conditional_expression", true, true], [338, "assignment_expression", true, true], [339, "pointer_expression", true, true], [340, "unary_expression", true, true], [341, "binary_expression", true, true], [342, "update_expression", true, true], [343, "cast_expression", true, true], [344, "type_descriptor", true, true], [345, "sizeof_expression", true, true], [346, "alignof_expression", true, true], [347, "offsetof_expression", true, true], [348, "generic_expression", true, true], [349, "subscript_expression", true, true], [350, "call_expression", true, true], [351, "gnu_asm_expression", true, true], [352, "gnu_asm_qualifier", true, true], [353, "gnu_asm_output_operand_list", true, true], [354, "gnu_asm_output_operand", true, true], [355, "gnu_asm_input_operand_list", true, true], [356, "gnu_asm_input_operand", true, true], [357, "gnu_asm_clobber_list", true, true], [358, "gnu_asm_goto_list", true, true], [359, "extension_expression", true, true], [360, "argument_list", true, true], [361, "field_expression", true, true], [362, "compound_literal_expression", true, true], [363, "parenthesized_expression", true, true], [364, "initializer_list", true, true], [365, "initializer_pair", true, true], [366, "subscript_designator", true, true], [367, "subscript_range_designator", true, true], [368, "field_designator", true, true], [369, "char_literal", true, true], [370, "concatenated_string", true, true], [371, "string_literal", true, true], [372, "null", true, true], [373, "_empty_declaration", false, false], [374, "placeholder_type_specifier", true, true], [375, "decltype", true, true], [376, "decltype", true, true], [377, "_class_declaration", false, false], [378, "_class_declaration_item", false, false], [379, "class_specifier", true, true], [380, "_class_name", false, false], [381, "virtual_specifier", true, true], [382, "explicit_function_specifier", true, true], [383, "base_class_clause", true, true], [384, "_enum_base_clause", false, false], [385, "dependent_type", true, true], [386, "template_declaration", true, true], [387, "template_instantiation", true, true], [388, "template_parameter_list", true, true], [389, "type_parameter_declaration", true, true], [390, "variadic_type_parameter_declaration", true, true], [391, "optional_type_parameter_declaration", true, true], [392, "template_template_parameter_declaration", true, true], [393, "optional_parameter_declaration", true, true], [394, "variadic_parameter_declaration", true, true], [395, "variadic_declarator", true, true], [396, "reference_declarator", true, true], [397, "operator_cast", true, true], [398, "field_initializer_list", true, true], [399, "field_initializer", true, true], [400, "function_definition", true, true], [401, "_constructor_specifiers", false, false], [402, "function_definition", true, true], [403, "declaration", true, true], [404, "try_statement", true, true], [405, "function_definition", true, true], [406, "declaration", true, true], [407, "default_method_clause", true, true], [408, "delete_method_clause", true, true], [409, "pure_virtual_clause", true, true], [410, "friend_declaration", true, true], [411, "access_specifier", true, true], [412, "reference_declarator", true, true], [413, "reference_declarator", true, true], [414, "reference_declarator", true, true], [415, "abstract_reference_declarator", true, true], [416, "structured_binding_declarator", true, true], [417, "ref_qualifier", true, true], [418, "_function_declarator_seq", false, false], [419, "_function_attributes_start", false, false], [420, "_function_exception_specification", false, false], [421, "_function_attributes_end", false, false], [422, "_function_postfix", false, false], [423, "trailing_return_type", true, true], [424, "noexcept", true, true], [425, "throw_specifier", true, true], [426, "template_type", true, true], [427, "template_method", true, true], [428, "template_function", true, true], [429, "template_argument_list", true, true], [430, "namespace_definition", true, true], [431, "namespace_alias_definition", true, true], [432, "_namespace_specifier", false, false], [433, "nested_namespace_specifier", true, true], [434, "using_declaration", true, true], [435, "alias_declaration", true, true], [436, "static_assert_declaration", true, true], [437, "concept_definition", true, true], [438, "for_range_loop", true, true], [439, "_for_range_loop_body", false, false], [440, "init_statement", true, true], [441, "condition_clause", true, true], [442, "declaration", true, true], [443, "co_return_statement", true, true], [444, "co_yield_statement", true, true], [445, "throw_statement", true, true], [446, "try_statement", true, true], [447, "catch_clause", true, true], [448, "raw_string_literal", true, true], [449, "subscript_argument_list", true, true], [450, "co_await_expression", true, true], [451, "new_expression", true, true], [452, "new_declarator", true, true], [453, "delete_expression", true, true], [454, "type_requirement", true, true], [455, "compound_requirement", true, true], [456, "_requirement", false, false], [457, "requirement_seq", true, true], [458, "constraint_conjunction", true, true], [459, "constraint_disjunction", true, true], [460, "_requirement_clause_constraint", false, false], [461, "requires_clause", true, true], [462, "parameter_list", true, true], [463, "requires_expression", true, true], [464, "lambda_expression", true, true], [465, "lambda_capture_specifier", true, true], [466, "lambda_default_capture", true, true], [467, "_lambda_capture_identifier", false, false], [468, "lambda_capture_initializer", true, true], [469, "_lambda_capture", false, false], [470, "_fold_operator", false, false], [471, "_binary_fold_operator", false, false], [472, "_unary_left_fold", false, false], [473, "_unary_right_fold", false, false], [474, "_binary_fold", false, false], [475, "fold_expression", true, true], [476, "parameter_pack_expansion", true, true], [477, "parameter_pack_expansion", true, true], [478, "parameter_pack_expansion", true, true], [479, "destructor_name", true, true], [480, "dependent_name", true, true], [481, "dependent_name", true, true], [482, "dependent_name", true, true], [483, "_scope_resolution", false, false], [484, "qualified_identifier", true, true], [485, "qualified_identifier", true, true], [486, "qualified_identifier", true, true], [487, "qualified_identifier", true, true], [488, "assignment_expression", true, true], [489, "operator_name", true, true], [490, "user_defined_literal", true, true], [491, "translation_unit_repeat1", false, false], [492, "preproc_params_repeat1", false, false], [493, "preproc_if_repeat1", false, false], [494, "preproc_if_in_field_declaration_list_repeat1", false, false], [495, "preproc_if_in_enumerator_list_repeat1", false, false], [496, "preproc_if_in_enumerator_list_no_comma_repeat1", false, false], [497, "preproc_argument_list_repeat1", false, false], [498, "declaration_repeat1", false, false], [499, "type_definition_repeat1", false, false], [500, "_type_definition_type_repeat1", false, false], [501, "_type_definition_declarators_repeat1", false, false], [502, "_declaration_specifiers_repeat1", false, false], [503, "attribute_declaration_repeat1", false, false], [504, "attributed_declarator_repeat1", false, false], [505, "pointer_declarator_repeat1", false, false], [506, "array_declarator_repeat1", false, false], [507, "sized_type_specifier_repeat1", false, false], [508, "enumerator_list_repeat1", false, false], [509, "field_declaration_repeat1", false, false], [510, "parameter_list_repeat1", false, false], [511, "case_statement_repeat1", false, false], [512, "generic_expression_repeat1", false, false], [513, "gnu_asm_expression_repeat1", false, false], [514, "gnu_asm_output_operand_list_repeat1", false, false], [515, "gnu_asm_input_operand_list_repeat1", false, false], [516, "gnu_asm_clobber_list_repeat1", false, false], [517, "gnu_asm_goto_list_repeat1", false, false], [518, "argument_list_repeat1", false, false], [519, "initializer_list_repeat1", false, false], [520, "initializer_pair_repeat1", false, false], [521, "char_literal_repeat1", false, false], [522, "concatenated_string_repeat1", false, false], [523, "string_literal_repeat1", false, false], [524, "_class_declaration_repeat1", false, false], [525, "base_class_clause_repeat1", false, false], [526, "template_parameter_list_repeat1", false, false], [527, "field_initializer_list_repeat1", false, false], [528, "operator_cast_definition_repeat1", false, false], [529, "constructor_try_statement_repeat1", false, false], [530, "structured_binding_declarator_repeat1", false, false], [531, "_function_postfix_repeat1", false, false], [532, "throw_specifier_repeat1", false, false], [533, "template_argument_list_repeat1", false, false], [534, "subscript_argument_list_repeat1", false, false], [535, "requirement_seq_repeat1", false, false], [536, "requires_parameter_list_repeat1", false, false], [537, "lambda_capture_specifier_repeat1", false, false], [538, "field_identifier", true, true], [539, "namespace_identifier", true, true], [540, "simple_requirement", true, true], [541, "statement_identifier", true, true], [542, "type_identifier", true, true]]}
{"all_fields": [[1, "alternative"], [2, "argument"], [3, "arguments"], [4, "assembly_code"], [5, "base"], [6, "body"], [7, "captures"], [8, "clobbers"], [9, "condition"], [10, "consequence"], [11, "constraint"], [12, "declarator"], [13, "default_type"], [14, "default_value"], [15, "delimiter"], [16, "designator"], [17, "directive"], [18, "end"], [19, "field"], [20, "filter"], [21, "function"], [22, "goto_labels"], [23, "indices"], [24, "initializer"], [25, "input_operands"], [26, "label"], [27, "left"], [28, "length"], [29, "member"], [30, "message"], [31, "name"], [32, "operand"], [33, "operator"], [34, "output_operands"], [35, "parameters"], [36, "path"], [37, "pattern"], [38, "placement"], [39, "prefix"], [40, "register"], [41, "requirements"], [42, "right"], [43, "scope"], [44, "size"], [45, "start"], [46, "symbol"], [47, "template_parameters"], [48, "type"], [49, "update"], [50, "value"]]}
{"same_tree": true, "tree": "(translation_unit (class_specifier name: (type_identifier) body: (field_declaration_list (access_specifier) (field_declaration type: (type_identifier) declarator: (reference_declarator (function_declarator declarator: (field_identifier) parameters: (parameter_list)))))) (function_definition type: (type_identifier) declarator: (reference_declarator (function_declarator declarator: (qualified_identifier scope: (namespace_identifier) name: (identifier)) parameters: (parameter_list))) body: (compound_statement (return_statement (pointer_expression argument: (this))))))", "two_calls_equal": true}
"#;

/// The recorded stdout of `p2_parse_cpp.py` (the last 20000 characters at most).
const REC_P2_PARSE_CPP: &str = r#"(abstract_pointer_declarator))))) (function_definition type: (primitive_type) declarator: (reference_declarator (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type) declarator: (reference_declarator (identifier)))))) body: (compound_statement (return_statement (identifier)))) (declaration type: (primitive_type) declarator: (reference_declarator (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type) declarator: (reference_declarator (identifier))))))))"}
{"case": "extern_c_and_function_pointers", "nodes": [[0, "translation_unit", true, 0, 231, [0, 0], [8, 0], ""], [1, "linkage_specification", true, 0, 60, [0, 0], [2, 1], ""], [2, "extern", false, 0, 6, [0, 0], [0, 6], ""], [2, "string_literal", true, 7, 10, [0, 7], [0, 10], ""], [3, "\"", false, 7, 8, [0, 7], [0, 8], ""], [3, "string_content", true, 8, 9, [0, 8], [0, 9], ""], [3, "\"", false, 9, 10, [0, 9], [0, 10], ""], [2, "declaration_list", true, 11, 60, [0, 11], [2, 1], ""], [3, "{", false, 11, 12, [0, 11], [0, 12], ""], [3, "declaration", true, 13, 58, [1, 0], [1, 45], ""], [4, "primitive_type", true, 13, 16, [1, 0], [1, 3], ""], [4, "function_declarator", true, 17, 57, [1, 4], [1, 44], ""], [5, "identifier", true, 17, 22, [1, 4], [1, 9], ""], [5, "parameter_list", true, 22, 57, [1, 9], [1, 44], ""], [6, "(", false, 22, 23, [1, 9], [1, 10], ""], [6, "parameter_declaration", true, 23, 45, [1, 10], [1, 32], ""], [7, "primitive_type", true, 23, 26, [1, 10], [1, 13], ""], [7, "function_declarator", true, 27, 45, [1, 14], [1, 32], ""], [8, "parenthesized_declarator", true, 27, 32, [1, 14], [1, 19], ""], [9, "(", false, 27, 28, [1, 14], [1, 15], ""], [9, "pointer_declarator", true, 28, 31, [1, 15], [1, 18], ""], [10, "*", false, 28, 29, [1, 15], [1, 16], ""], [10, "identifier", true, 29, 31, [1, 16], [1, 18], ""], [9, ")", false, 31, 32, [1, 18], [1, 19], ""], [8, "parameter_list", true, 32, 45, [1, 19], [1, 32], ""], [9, "(", false, 32, 33, [1, 19], [1, 20], ""], [9, "parameter_declaration", true, 33, 39, [1, 20], [1, 26], ""], [10, "primitive_type", true, 33, 37, [1, 20], [1, 24], ""], [10, "abstract_pointer_declarator", true, 38, 39, [1, 25], [1, 26], ""], [11, "*", false, 38, 39, [1, 25], [1, 26], ""], [9, ",", false, 39, 40, [1, 26], [1, 27], ""], [9, "parameter_declaration", true, 41, 44, [1, 28], [1, 31], ""], [10, "primitive_type", true, 41, 44, [1, 28], [1, 31], ""], [9, ")", false, 44, 45, [1, 31], [1, 32], ""], [6, ",", false, 45, 46, [1, 32], [1, 33], ""], [6, "parameter_declaration", true, 47, 56, [1, 34], [1, 43], ""], [7, "primitive_type", true, 47, 51, [1, 34], [1, 38], ""], [7, "pointer_declarator", true, 52, 56, [1, 39], [1, 43], ""], [8, "*", false, 52, 53, [1, 39], [1, 40], ""], [8, "identifier", true, 53, 56, [1, 40], [1, 43], ""], [6, ")", false, 56, 57, [1, 43], [1, 44], ""], [4, ";", false, 57, 58, [1, 44], [1, 45], ""], [3, "}", false, 59, 60, [2, 0], [2, 1], ""], [1, "function_definition", true, 61, 98, [3, 0], [3, 37], ""], [2, "primitive_type", true, 61, 64, [3, 0], [3, 3], ""], [2, "function_declarator", true, 65, 84, [3, 4], [3, 23], ""], [3, "parenthesized_declarator", true, 65, 79, [3, 4], [3, 18], ""], [4, "(", false, 65, 66, [3, 4], [3, 5], ""], [4, "pointer_declarator", true, 66, 78, [3, 5], [3, 17], ""], [5, "*", false, 66, 67, [3, 5], [3, 6], ""], [5, "function_declarator", true, 67, 78, [3, 6], [3, 17], ""], [6, "identifier", true, 67, 71, [3, 6], [3, 10], ""], [6, "parameter_list", true, 71, 78, [3, 10], [3, 17], ""], [7, "(", false, 71, 72, [3, 10], [3, 11], ""], [7, "parameter_declaration", true, 72, 77, [3, 11], [3, 16], ""], [8, "primitive_type", true, 72, 75, [3, 11], [3, 14], ""], [8, "identifier", true, 76, 77, [3, 15], [3, 16], ""], [7, ")", false, 77, 78, [3, 16], [3, 17], ""], [4, ")", false, 78, 79, [3, 17], [3, 18], ""], [3, "parameter_list", true, 79, 84, [3, 18], [3, 23], ""], [4, "(", false, 79, 80, [3, 18], [3, 19], ""], [4, "parameter_declaration", true, 80, 83, [3, 19], [3, 22], ""], [5, "primitive_type", true, 80, 83, [3, 19], [3, 22], ""], [4, ")", false, 83, 84, [3, 22], [3, 23], ""], [2, "compound_statement", true, 85, 98, [3, 24], [3, 37], ""], [3, "{", false, 85, 86, [3, 24], [3, 25], ""], [3, "return_statement", true, 87, 96, [3, 26], [3, 35], ""], [4, "return", false, 87, 93, [3, 26], [3, 32], ""], [4, "number_literal", true, 94, 95, [3, 33], [3, 34], ""], [4, ";", false, 95, 96, [3, 34], [3, 35], ""], [3, "}", false, 97, 98, [3, 36], [3, 37], ""], [1, "declaration", true, 99, 130, [4, 0], [4, 31], ""], [2, "primitive_type", true, 99, 103, [4, 0], [4, 4], ""], [2, "init_declarator", true, 104, 129, [4, 5], [4, 30], ""], [3, "function_declarator", true, 104, 119, [4, 5], [4, 20], ""], [4, "parenthesized_declarator", true, 104, 114, [4, 5], [4, 15], ""], [5, "(", false, 104, 105, [4, 5], [4, 6], ""], [5, "pointer_declarator", true, 105, 113, [4, 6], [4, 14], ""], [6, "*", false, 105, 106, [4, 6], [4, 7], ""], [6, "identifier", true, 106, 113, [4, 7], [4, 14], ""], [5, ")", false, 113, 114, [4, 14], [4, 15], ""], [4, "parameter_list", true, 114, 119, [4, 15], [4, 20], ""], [5, "(", false, 114, 115, [4, 15], [4, 16], ""], [5, "parameter_declaration", true, 115, 118, [4, 16], [4, 19], ""], [6, "primitive_type", true, 115, 118, [4, 16], [4, 19], ""], [5, ")", false, 118, 119, [4, 19], [4, 20], ""], [3, "=", false, 120, 121, [4, 21], [4, 22], ""], [3, "null", true, 122, 129, [4, 23], [4, 30], ""], [4, "nullptr", false, 122, 129, [4, 23], [4, 30], ""], [2, ";", false, 129, 130, [4, 30], [4, 31], ""], [1, "type_definition", true, 131, 177, [5, 0], [5, 46], ""], [2, "typedef", false, 131, 138, [5, 0], [5, 7], ""], [2, "primitive_type", true, 139, 143, [5, 8], [5, 12], ""], [2, "function_declarator", true, 144, 176, [5, 13], [5, 45], ""], [3, "parenthesized_declarator", true, 144, 157, [5, 13], [5, 26], ""], [4, "(", false, 144, 145, [5, 13], [5, 14], ""], [4, "pointer_declarator", true, 145, 156, [5, 14], [5, 25], ""], [5, "*", false, 145, 146, [5, 14], [5, 15], ""], [5, "type_identifier", true, 146, 156, [5, 15], [5, 25], ""], [4, ")", false, 156, 157, [5, 25], [5, 26], ""], [3, "parameter_list", true, 157, 176, [5, 26], [5, 45], ""], [4, "(", false, 157, 158, [5, 26], [5, 27], ""], [4, "parameter_declaration", true, 158, 170, [5, 27], [5, 39], ""], [5, "type_qualifier", true, 158, 163, [5, 27], [5, 32], ""], [6, "const", false, 158, 163, [5, 27], [5, 32], ""], [5, "primitive_type", true, 164, 168, [5, 33], [5, 37], ""], [5, "abstract_pointer_declarator", true, 169, 170, [5, 38], [5, 39], ""], [6, "*", false, 169, 170, [5, 38], [5, 39], ""], [4, ",", false, 170, 171, [5, 39], [5, 40], ""], [4, "...", false, 172, 175, [5, 41], [5, 44], ""], [4, ")", false, 175, 176, [5, 44], [5, 45], ""], [2, ";", false, 176, 177, [5, 45], [5, 46], ""], [1, "function_definition", true, 178, 208, [6, 0], [6, 30], ""], [2, "primitive_type", true, 178, 181, [6, 0], [6, 3], ""], [2, "reference_declarator", true, 182, 194, [6, 4], [6, 16], ""], [3, "&", false, 182, 183, [6, 4], [6, 5], ""], [3, "function_declarator", true, 183, 194, [6, 5], [6, 16], ""], [4, "identifier", true, 183, 186, [6, 5], [6, 8], ""], [4, "parameter_list", true, 186, 194, [6, 8], [6, 16], ""], [5, "(", false, 186, 187, [6, 8], [6, 9], ""], [5, "parameter_declaration", true, 187, 193, [6, 9], [6, 15], ""], [6, "primitive_type", true, 187, 190, [6, 9], [6, 12], ""], [6, "reference_declarator", true, 191, 193, [6, 13], [6, 15], ""], [7, "&", false, 191, 192, [6, 13], [6, 14], ""], [7, "identifier", true, 192, 193, [6, 14], [6, 15], ""], [5, ")", false, 193, 194, [6, 15], [6, 16], ""], [2, "compound_statement", true, 195, 208, [6, 17], [6, 30], ""], [3, "{", false, 195, 196, [6, 17], [6, 18], ""], [3, "return_statement", true, 197, 206, [6, 19], [6, 28], ""], [4, "return", false, 197, 203, [6, 19], [6, 25], ""], [4, "identifier", true, 204, 205, [6, 26], [6, 27], ""], [4, ";", false, 205, 206, [6, 27], [6, 28], ""], [3, "}", false, 207, 208, [6, 29], [6, 30], ""], [1, "declaration", true, 209, 230, [7, 0], [7, 21], ""], [2, "primitive_type", true, 209, 212, [7, 0], [7, 3], ""], [2, "reference_declarator", true, 213, 229, [7, 4], [7, 20], ""], [3, "&&", false, 213, 215, [7, 4], [7, 6], ""], [3, "function_declarator", true, 215, 229, [7, 6], [7, 20], ""], [4, "identifier", true, 215, 220, [7, 6], [7, 11], ""], [4, "parameter_list", true, 220, 229, [7, 11], [7, 20], ""], [5, "(", false, 220, 221, [7, 11], [7, 12], ""], [5, "parameter_declaration", true, 221, 228, [7, 12], [7, 19], ""], [6, "primitive_type", true, 221, 224, [7, 12], [7, 15], ""], [6, "reference_declarator", true, 225, 228, [7, 16], [7, 19], ""], [7, "&&", false, 225, 227, [7, 16], [7, 18], ""], [7, "identifier", true, 227, 228, [7, 18], [7, 19], ""], [5, ")", false, 228, 229, [7, 19], [7, 20], ""], [2, ";", false, 229, 230, [7, 20], [7, 21], ""]]}
{"bytes": 41, "case": "unclosed", "has_error": true, "node_count": 22, "parse_errors": 1, "sexp": "(translation_unit (ERROR (identifier) (type_identifier) type: (primitive_type) (function_declarator declarator: (field_identifier) parameters: (parameter_list)) (expression_statement (call_expression function: (identifier) arguments: (argument_list)))))"}
{"case": "unclosed", "nodes": [[0, "translation_unit", true, 0, 41, [0, 0], [1, 0], "H"], [1, "ERROR", true, 0, 39, [0, 0], [0, 39], "EH"], [2, "namespace", false, 0, 9, [0, 0], [0, 9], ""], [2, "identifier", true, 10, 11, [0, 10], [0, 11], ""], [2, "{", false, 12, 13, [0, 12], [0, 13], ""], [2, "class", false, 14, 19, [0, 14], [0, 19], ""], [2, "type_identifier", true, 20, 21, [0, 20], [0, 21], ""], [2, "{", false, 22, 23, [0, 22], [0, 23], ""], [2, "primitive_type", true, 24, 28, [0, 24], [0, 28], ""], [2, "function_declarator", true, 29, 32, [0, 29], [0, 32], ""], [3, "field_identifier", true, 29, 30, [0, 29], [0, 30], ""], [3, "parameter_list", true, 30, 32, [0, 30], [0, 32], ""], [4, "(", false, 30, 31, [0, 30], [0, 31], ""], [4, ")", false, 31, 32, [0, 31], [0, 32], ""], [2, "{", false, 33, 34, [0, 33], [0, 34], ""], [2, "expression_statement", true, 35, 39, [0, 35], [0, 39], ""], [3, "call_expression", true, 35, 38, [0, 35], [0, 38], ""], [4, "identifier", true, 35, 36, [0, 35], [0, 36], ""], [4, "argument_list", true, 36, 38, [0, 36], [0, 38], ""], [5, "(", false, 36, 37, [0, 36], [0, 37], ""], [5, ")", false, 37, 38, [0, 37], [0, 38], ""], [3, ";", false, 38, 39, [0, 38], [0, 39], ""]]}
{"bytes": 31, "case": "stray_tokens", "has_error": true, "node_count": 17, "parse_errors": 3, "sexp": "(translation_unit (declaration type: (primitive_type) declarator: (identifier)) (ERROR (UNEXPECTED '@')) (declaration type: (primitive_type) declarator: (identifier)) (ERROR (identifier)))"}
{"case": "stray_tokens", "nodes": [[0, "translation_unit", true, 0, 31, [0, 0], [2, 0], "H"], [1, "declaration", true, 0, 6, [0, 0], [0, 6], ""], [2, "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "identifier", true, 4, 5, [0, 4], [0, 5], ""], [2, ";", false, 5, 6, [0, 5], [0, 6], ""], [1, "ERROR", true, 7, 9, [0, 7], [0, 9], "EH"], [2, "ERROR", true, 7, 9, [0, 7], [0, 9], "E"], [1, "declaration", true, 10, 16, [0, 10], [0, 16], ""], [2, "primitive_type", true, 10, 13, [0, 10], [0, 13], ""], [2, "identifier", true, 14, 15, [0, 14], [0, 15], ""], [2, ";", false, 15, 16, [0, 15], [0, 16], ""], [1, "ERROR", true, 17, 30, [0, 17], [1, 9], "EH"], [2, "identifier", true, 17, 18, [0, 17], [0, 18], ""], [2, "}", false, 19, 20, [0, 19], [0, 20], ""], [2, "class", false, 21, 26, [1, 0], [1, 5], ""], [2, "{", false, 27, 28, [1, 6], [1, 7], ""], [2, ";", false, 29, 30, [1, 8], [1, 9], ""]]}
{"bytes": 0, "case": "empty", "has_error": false, "node_count": 1, "parse_errors": 0, "sexp": "(translation_unit)"}
{"case": "empty", "nodes": [[0, "translation_unit", true, 0, 0, [0, 0], [0, 0], ""]]}
{"bytes": 4, "case": "blank", "has_error": false, "node_count": 1, "parse_errors": 0, "sexp": "(translation_unit)"}
{"case": "blank", "nodes": [[0, "translation_unit", true, 4, 4, [2, 0], [2, 0], ""]]}
{"bytes": 55, "case": "crlf", "has_error": false, "node_count": 32, "parse_errors": 0, "sexp": "(translation_unit (class_specifier name: (type_identifier) body: (field_declaration_list (access_specifier) (field_declaration type: (primitive_type) declarator: (function_declarator declarator: (field_identifier) parameters: (parameter_list))))) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (qualified_identifier scope: (namespace_identifier) name: (identifier)) parameters: (parameter_list)) body: (compound_statement)))"}
{"case": "crlf", "nodes": [[0, "translation_unit", true, 0, 55, [0, 0], [5, 0], ""], [1, "class_specifier", true, 0, 36, [0, 0], [3, 1], ""], [2, "class", false, 0, 5, [0, 0], [0, 5], ""], [2, "type_identifier", true, 6, 7, [0, 6], [0, 7], ""], [2, "field_declaration_list", true, 8, 36, [0, 8], [3, 1], ""], [3, "{", false, 8, 9, [0, 8], [0, 9], ""], [3, "access_specifier", true, 11, 17, [1, 0], [1, 6], ""], [4, "public", false, 11, 17, [1, 0], [1, 6], ""], [3, ":", false, 17, 18, [1, 6], [1, 7], ""], [3, "field_declaration", true, 24, 33, [2, 4], [2, 13], ""], [4, "primitive_type", true, 24, 28, [2, 4], [2, 8], ""], [4, "function_declarator", true, 29, 32, [2, 9], [2, 12], ""], [5, "field_identifier", true, 29, 30, [2, 9], [2, 10], ""], [5, "parameter_list", true, 30, 32, [2, 10], [2, 12], ""], [6, "(", false, 30, 31, [2, 10], [2, 11], ""], [6, ")", false, 31, 32, [2, 11], [2, 12], ""], [4, ";", false, 32, 33, [2, 12], [2, 13], ""], [3, "}", false, 35, 36, [3, 0], [3, 1], ""], [1, ";", false, 36, 37, [3, 1], [3, 2], ""], [1, "function_definition", true, 39, 53, [4, 0], [4, 14], ""], [2, "primitive_type", true, 39, 43, [4, 0], [4, 4], ""], [2, "function_declarator", true, 44, 50, [4, 5], [4, 11], ""], [3, "qualified_identifier", true, 44, 48, [4, 5], [4, 9], ""], [4, "namespace_identifier", true, 44, 45, [4, 5], [4, 6], ""], [4, "::", false, 45, 47, [4, 6], [4, 8], ""], [4, "identifier", true, 47, 48, [4, 8], [4, 9], ""], [3, "parameter_list", true, 48, 50, [4, 9], [4, 11], ""], [4, "(", false, 48, 49, [4, 9], [4, 10], ""], [4, ")", false, 49, 50, [4, 10], [4, 11], ""], [2, "compound_statement", true, 51, 53, [4, 12], [4, 14], ""], [3, "{", false, 51, 52, [4, 12], [4, 13], ""], [3, "}", false, 52, 53, [4, 13], [4, 14], ""]]}
{"bytes": 71, "case": "bom_and_non_ascii", "has_error": false, "node_count": 33, "parse_errors": 0, "sexp": "(translation_unit (comment) (declaration type: (primitive_type) declarator: (init_declarator declarator: (identifier) value: (number_literal))) (declaration (type_qualifier) type: (primitive_type) declarator: (init_declarator declarator: (pointer_declarator declarator: (identifier)) value: (string_literal (string_content)))) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list)) body: (compound_statement)))"}
{"case": "bom_and_non_ascii", "nodes": [[0, "translation_unit", true, 3, 71, [0, 3], [3, 0], ""], [1, "comment", true, 3, 19, [0, 3], [0, 19], ""], [1, "declaration", true, 20, 34, [1, 0], [1, 14], ""], [2, "primitive_type", true, 20, 23, [1, 0], [1, 3], ""], [2, "init_declarator", true, 24, 33, [1, 4], [1, 13], ""], [3, "identifier", true, 24, 29, [1, 4], [1, 9], ""], [3, "=", false, 30, 31, [1, 10], [1, 11], ""], [3, "number_literal", true, 32, 33, [1, 12], [1, 13], ""], [2, ";", false, 33, 34, [1, 13], [1, 14], ""], [1, "declaration", true, 35, 56, [1, 15], [1, 36], ""], [2, "type_qualifier", true, 35, 40, [1, 15], [1, 20], ""], [3, "const", false, 35, 40, [1, 15], [1, 20], ""], [2, "primitive_type", true, 41, 45, [1, 21], [1, 25], ""], [2, "init_declarator", true, 46, 55, [1, 26], [1, 35], ""], [3, "pointer_declarator", true, 46, 48, [1, 26], [1, 28], ""], [4, "*", false, 46, 47, [1, 26], [1, 27], ""], [4, "identifier", true, 47, 48, [1, 27], [1, 28], ""], [3, "=", false, 49, 50, [1, 29], [1, 30], ""], [3, "string_literal", true, 51, 55, [1, 31], [1, 35], ""], [4, "\"", false, 51, 52, [1, 31], [1, 32], ""], [4, "string_content", true, 52, 54, [1, 32], [1, 34], ""], [4, "\"", false, 54, 55, [1, 34], [1, 35], ""], [2, ";", false, 55, 56, [1, 35], [1, 36], ""], [1, "function_definition", true, 57, 70, [2, 0], [2, 13], ""], [2, "primitive_type", true, 57, 61, [2, 0], [2, 4], ""], [2, "function_declarator", true, 62, 67, [2, 5], [2, 10], ""], [3, "identifier", true, 62, 65, [2, 5], [2, 8], ""], [3, "parameter_list", true, 65, 67, [2, 8], [2, 10], ""], [4, "(", false, 65, 66, [2, 8], [2, 9], ""], [4, ")", false, 66, 67, [2, 9], [2, 10], ""], [2, "compound_statement", true, 68, 70, [2, 11], [2, 13], ""], [3, "{", false, 68, 69, [2, 11], [2, 12], ""], [3, "}", false, 69, 70, [2, 12], [2, 13], ""]]}
{"bytes": 45, "case": "invalid_utf8", "has_error": false, "node_count": 31, "parse_errors": 0, "sexp": "(translation_unit (declaration type: (primitive_type) declarator: (init_declarator declarator: (identifier) value: (number_literal))) (comment) (declaration type: (primitive_type) declarator: (init_declarator declarator: (pointer_declarator declarator: (identifier)) value: (string_literal (string_content)))) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list)) body: (compound_statement)))"}
{"case": "invalid_utf8", "nodes": [[0, "translation_unit", true, 0, 45, [0, 0], [3, 0], ""], [1, "declaration", true, 0, 10, [0, 0], [0, 10], ""], [2, "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "init_declarator", true, 4, 9, [0, 4], [0, 9], ""], [3, "identifier", true, 4, 5, [0, 4], [0, 5], ""], [3, "=", false, 6, 7, [0, 6], [0, 7], ""], [3, "number_literal", true, 8, 9, [0, 8], [0, 9], ""], [2, ";", false, 9, 10, [0, 9], [0, 10], ""], [1, "comment", true, 11, 16, [0, 11], [0, 16], ""], [1, "declaration", true, 17, 32, [1, 0], [1, 15], ""], [2, "primitive_type", true, 17, 21, [1, 0], [1, 4], ""], [2, "init_declarator", true, 22, 31, [1, 5], [1, 14], ""], [3, "pointer_declarator", true, 22, 24, [1, 5], [1, 7], ""], [4, "*", false, 22, 23, [1, 5], [1, 6], ""], [4, "identifier", true, 23, 24, [1, 6], [1, 7], ""], [3, "=", false, 25, 26, [1, 8], [1, 9], ""], [3, "string_literal", true, 27, 31, [1, 10], [1, 14], ""], [4, "\"", false, 27, 28, [1, 10], [1, 11], ""], [4, "string_content", true, 28, 30, [1, 11], [1, 13], ""], [4, "\"", false, 30, 31, [1, 13], [1, 14], ""], [2, ";", false, 31, 32, [1, 14], [1, 15], ""], [1, "function_definition", true, 33, 44, [2, 0], [2, 11], ""], [2, "primitive_type", true, 33, 37, [2, 0], [2, 4], ""], [2, "function_declarator", true, 38, 41, [2, 5], [2, 8], ""], [3, "identifier", true, 38, 39, [2, 5], [2, 6], ""], [3, "parameter_list", true, 39, 41, [2, 6], [2, 8], ""], [4, "(", false, 39, 40, [2, 6], [2, 7], ""], [4, ")", false, 40, 41, [2, 7], [2, 8], ""], [2, "compound_statement", true, 42, 44, [2, 9], [2, 11], ""], [3, "{", false, 42, 43, [2, 9], [2, 10], ""], [3, "}", false, 43, 44, [2, 10], [2, 11], ""]]}
{"bytes": 14, "case": "nul_byte", "has_error": true, "node_count": 11, "parse_errors": 2, "sexp": "(translation_unit (declaration type: (primitive_type) declarator: (identifier)) (ERROR (UNEXPECTED '\\0')) (declaration type: (primitive_type) declarator: (identifier)))"}
{"case": "nul_byte", "nodes": [[0, "translation_unit", true, 0, 14, [0, 0], [1, 0], "H"], [1, "declaration", true, 0, 6, [0, 0], [0, 6], ""], [2, "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "identifier", true, 4, 5, [0, 4], [0, 5], ""], [2, ";", false, 5, 6, [0, 5], [0, 6], ""], [1, "ERROR", true, 6, 7, [0, 6], [0, 7], "EH"], [2, "ERROR", true, 6, 7, [0, 6], [0, 7], "E"], [1, "declaration", true, 7, 13, [0, 7], [0, 13], ""], [2, "primitive_type", true, 7, 10, [0, 7], [0, 10], ""], [2, "identifier", true, 11, 12, [0, 11], [0, 12], ""], [2, ";", false, 12, 13, [0, 12], [0, 13], ""]]}
"#;
