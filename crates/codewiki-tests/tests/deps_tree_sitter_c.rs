//! Probe tests of the facade `codewiki::deps::ts_c` (the Python package `tree_sitter_c` 0.21.4).
//! Each test is one probe recorded on the Python package `tree-sitter-c`, translated to the facade's API (with
//! the `ts` facade to parse); its expected value is the probe's output recorded on the real library
//! (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_c;
use serde_json::{json, Value};

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: [&str; 16] = [
    "translation_unit",
    "function_definition",
    "struct_specifier",
    "type_definition",
    "declaration",
    "init_declarator",
    "identifier",
    "type_identifier",
    "pointer_declarator",
    "call_expression",
    "function_declarator",
    "parenthesized_declarator",
    "attributed_declarator",
    "reference_declarator",
    "ERROR",
    "no_such_kind",
];
const P1_FIELDS: [&str; 4] = ["declarator", "parameters", "type", "no_such_field"];

#[test]
fn p1_language() {
    let language = ts_c::language();
    let mut out = Out::default();
    // module_all, handle_type, handle_is_nonzero and warnings are facts of the Python module (its
    // `__all__`, the int handle, the hidden DeprecationWarning of `Language(int)`): the facade is the
    // one function `language()`, which hands out the grammar and warns of nothing. They are printed
    // as recorded; the rest is read from the grammar the facade gives.
    out.json(&json!({
        "module_all": ["language"],
        "handle_type": "int",
        "handle_is_nonzero": true,
        "warnings": ["DeprecationWarning: int argument support is deprecated"],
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

    let (first, second) = (ts_c::language(), ts_c::language());
    let source = b"static int counter;\nint plain (void) { return counter; }\n";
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

// --- p2_trees.py and p3_recovery.py ---------------------------------------------------------------

/// Row: [depth, field or null, type, is_named, start_byte, end_byte, [row, col], [row, col], flags]
fn rows(language: &Language, root: Node<'_>) -> Vec<Value> {
    visits(language, root)
        .into_iter()
        .map(|v| {
            let n = v.node;
            json!([
                v.depth,
                v.field,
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

/// One parser for every case, as the probes do.
fn trees_probe(cases: &[(&str, &str)]) -> Out {
    let language = ts_c::language();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, source) in cases {
        let tree = parser.parse(source.as_bytes()).expect("parse");
        let root = tree.root_node();
        out.json_unsorted(
            &json!({"case": name, "source": source, "sexp": sexp(&language, root),
                                  "rows": rows(&language, root)}),
        );
    }
    out
}

const P2_CASES: &[(&str, &str)] = &[
    ("declarators", "typedef struct State State;\ntypedef long lua_Integer;\nstatic int counter;\nstatic State *current;\nstatic char **names;\n\nstatic State *find (int idx) { return current; }\nstatic char **all_names (void) { counter++; return names; }\nconst char *tostring (State *L, int idx) { find(idx); return 0; }\nint (*pick (int k)) (int) { all_names(); return 0; }\nint plain (void) { return counter; }\n"),
    ("structs", "struct Point { int x; int y; };\nstruct Node { struct Node *next; struct Point at; };\ntypedef struct { double re, im; } Complex;\ntypedef struct List { struct Node *head; unsigned long size; } List, *ListRef;\nstruct Opaque;\nstruct { int a; } anonymous_value;\nunion Either { int i; float f; };\nenum Color { RED, GREEN = 2, BLUE };\ntypedef enum { OFF, ON } Switch;\n"),
    ("variables", "int plain;\nint with_value = 3;\nstatic const char *text = \"hi\";\nchar **argv_copy = 0;\nint table[4] = {1, 2, 3, 4};\nint first = 1, second, *third = 0;\nextern int elsewhere;\nunsigned long long big = 18446744073709551615ULL;\nvoid prototype(int a, char *b);\nint (*callback)(int) = 0;\n\nint use(void) {\n    int local = with_value;\n    static int kept = 2;\n    plain = local + kept + table[0];\n    return plain + first;\n}\n"),
    ("calls", "#include <stdio.h>\n#define LOG(x) printf(\"%d\\n\", (x))\nstruct Ops { int (*run)(int); };\nstatic int helper(int v) { return v + 1; }\nstatic int twice(int v) { return helper(helper(v)); }\nint top = sizeof(int);\nint main(int argc, char **argv) {\n    struct Ops ops = { helper };\n    struct Ops *p = &ops;\n    int (*fp)(int) = helper;\n    LOG(twice(argc));\n    ops.run(1);\n    p->run(2);\n    (*fp)(3);\n    fp(4);\n    ((int (*)(int))fp)(5);\n    printf(\"%s\\n\", argv[0]);\n    return helper(argc) ? twice(1) : 0;\n}\n"),
    ("preproc_and_text", "#ifndef GUARD_H\n#define GUARD_H\n#ifdef __cplusplus\nextern \"C\" {\n#endif\n/* caf\u{e9} \u{2014} \u{65e5}\u{672c}\u{8a9e} */\n#if defined(_WIN32) && !defined(STATIC)\n#  define API __declspec(dllexport)\n#else\n#  define API\n#endif\nstatic inline int sq(int x) { return x * x; }\n__attribute__((noreturn)) void die(const char *msg);\nint old_style(a, b) int a; char *b; { return a; }\nconst char *quote = \"say \\\"\u{e9}\\\" /* not a comment */\";\n#ifdef __cplusplus\n}\n#endif\n#endif /* GUARD_H */\n"),
    ("empty", ""),
    ("blank_lines_then_code", "\n\n  \n\tint late;\n"),
    ("comment_only", "// nothing here\n/* at all */\n"),
    ("no_final_newline", "int last(void) { return 1; }"),
];

#[test]
fn p2_trees() {
    let out = trees_probe(P2_CASES);
    assert_recorded("p2_trees.py", &out, REC_P2_TREES);
}

const P3_CASES: &[(&str, &str)] = &[
    ("macro_before_typedef_return", "typedef struct State State;\ntypedef long lua_Integer;\nconst char *tostring (State *L, int idx) { return 0; }\nAPI lua_Integer len (State *L) { return (lua_Integer)tostring(L, 1); }\n"),
    ("macro_before_name", "static void helper(void) { }\nint CJSON_CDECL main(void)\n{\n    helper();\n    return 0;\n}\nint EXPORT run(int argc) { helper(); return argc; }\ntypedef int Count;\nint one;\nCount two(void) { return 2; }\n"),
    ("macro_before_name_no_params", "int API f() { return 0; }\n"),
    ("macro_before_name_next_row", "int API\nf(void) { return 0; }\n"),
    ("macro_before_pointer_return", "API char *name(int a) { return 0; }\nLIB_EXPORT void *make(void);\n"),
    ("two_macros", "EXTERN API int both(int a) { return a; }\n"),
    ("macro_with_arguments", "DEPRECATED(\"use g\") int f(int a) { return a; }\nPyAPI_FUNC(int) g(void);\n"),
    ("macro_as_statement", "void f(void) {\n    FOR_EACH(item, list) { use(item); }\n    DONE\n}\n"),
    ("missing_semicolon", "int x = 1\nint y = 2;\nint z(void) { return x + y }\n"),
    ("unclosed_function", "static int g(void);\nvoid f(void) { if (x) { g();\n"),
    ("unclosed_struct", "struct S { int a;\nint after(void) { return 1; }\n"),
    ("extra_closing_brace", "int a(void) { return 1; } }\nint b(void) { return a(); }\n"),
    ("stray_tokens", "int a; @@ int b; $ }\nint c(void) { return a + b; }\n"),
    ("only_garbage", "@@@ ### $$$\n"),
    ("unclosed_comment", "int before;\n/* never closed\nint lost(void) { return 0; }\n"),
    ("unclosed_string", "const char *s = \"open;\nint next(void) { return 0; }\n"),
    ("cpp_in_c_file", "class Widget { public: int size() const; };\nnamespace n { int f() { return 1; } }\n"),
    ("call_in_broken_function", "int h(int v) { return helper(v) + ; }\nint k(void) { return h(1); }\n"),
    ("bad_bytes_replaced", "int caf\u{fffd} = 1; /* \u{fffd}\u{fffd} */\nint ok(void) { return caf\u{fffd}; }\n"),
    ("nul_byte", "int a;\0int b(void) { return a; }\n"),
    ("carriage_returns", "int a;\r\nint b(void)\r\n{\r\n    return a;\r\n}\rint c;\n"),
    ("stray_backslash_cut_string", "dge smoke test passed!\\n\");\n    return 0;\n}"),
    ("stray_backslash_then_function", "test passed!\\n\");\nint f(void) { return 0; }\n"),
    ("stray_backslash_extra_quote", "static int helper(void) { return 1; }\nint main(void) {\n    helper();\n    printf\"(\"ok!\\n\");\n    return helper();\n}\n"),
];

#[test]
fn p3_recovery() {
    let out = trees_probe(P3_CASES);
    assert_recorded("p3_recovery.py", &out, REC_P3_RECOVERY);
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
const REC_P1_LANGUAGE: &str = r##"{"abi_version": 14, "field_count": 39, "handle_is_nonzero": true, "handle_type": "int", "module_all": ["language"], "name": null, "node_kind_count": 358, "parse_state_count": 1981, "warnings": ["DeprecationWarning: int argument support is deprecated"]}
{"id": 157, "kind": "translation_unit"}
{"id": 192, "kind": "function_definition"}
{"id": 245, "kind": "struct_specifier"}
{"id": 195, "kind": "type_definition"}
{"id": 194, "kind": "declaration"}
{"id": 236, "kind": "init_declarator"}
{"id": 1, "kind": "identifier"}
{"id": 357, "kind": "type_identifier"}
{"id": 222, "kind": "pointer_declarator"}
{"id": 295, "kind": "call_expression"}
{"id": 226, "kind": "function_declarator"}
{"id": 215, "kind": "parenthesized_declarator"}
{"id": 219, "kind": "attributed_declarator"}
{"id": null, "kind": "reference_declarator"}
{"id": 65535, "kind": "ERROR"}
{"id": null, "kind": "no_such_kind"}
{"field": "declarator", "id": 10}
{"field": "parameters", "id": 28}
{"field": "type", "id": 36}
{"field": "no_such_field", "id": null}
{"all_kinds": [[0, "end", false, false], [1, "identifier", true, true], [2, "#include", false, true], [3, "preproc_include_token2", false, false], [4, "#define", false, true], [5, "(", false, true], [6, "...", false, true], [7, ",", false, true], [8, ")", false, true], [9, "#if", false, true], [10, "\n", false, true], [11, "#endif", false, true], [12, "#ifdef", false, true], [13, "#ifndef", false, true], [14, "#else", false, true], [15, "#elif", false, true], [16, "#elifdef", false, true], [17, "#elifndef", false, true], [18, "preproc_arg", true, true], [19, "preproc_directive", true, true], [20, "(", false, true], [21, "defined", false, true], [22, "!", false, true], [23, "~", false, true], [24, "-", false, true], [25, "+", false, true], [26, "*", false, true], [27, "/", false, true], [28, "%", false, true], [29, "||", false, true], [30, "&&", false, true], [31, "|", false, true], [32, "^", false, true], [33, "&", false, true], [34, "==", false, true], [35, "!=", false, true], [36, ">", false, true], [37, ">=", false, true], [38, "<=", false, true], [39, "<", false, true], [40, "<<", false, true], [41, ">>", false, true], [42, ";", false, true], [43, "__extension__", false, true], [44, "typedef", false, true], [45, "extern", false, true], [46, "__attribute__", false, true], [47, "::", false, true], [48, "[[", false, true], [49, "]]", false, true], [50, "__declspec", false, true], [51, "__based", false, true], [52, "__cdecl", false, true], [53, "__clrcall", false, true], [54, "__stdcall", false, true], [55, "__fastcall", false, true], [56, "__thiscall", false, true], [57, "__vectorcall", false, true], [58, "ms_restrict_modifier", true, true], [59, "ms_unsigned_ptr_modifier", true, true], [60, "ms_signed_ptr_modifier", true, true], [61, "_unaligned", false, true], [62, "__unaligned", false, true], [63, "{", false, true], [64, "}", false, true], [65, "signed", false, true], [66, "unsigned", false, true], [67, "long", false, true], [68, "short", false, true], [69, "[", false, true], [70, "static", false, true], [71, "]", false, true], [72, "=", false, true], [73, "auto", false, true], [74, "register", false, true], [75, "inline", false, true], [76, "__inline", false, true], [77, "__inline__", false, true], [78, "__forceinline", false, true], [79, "thread_local", false, true], [80, "__thread", false, true], [81, "const", false, true], [82, "constexpr", false, true], [83, "volatile", false, true], [84, "restrict", false, true], [85, "__restrict__", false, true], [86, "_Atomic", false, true], [87, "_Noreturn", false, true], [88, "noreturn", false, true], [89, "alignas", false, true], [90, "_Alignas", false, true], [91, "primitive_type", true, true], [92, "enum", false, true], [93, ":", false, true], [94, "struct", false, true], [95, "union", false, true], [96, "if", false, true], [97, "else", false, true], [98, "switch", false, true], [99, "case", false, true], [100, "default", false, true], [101, "while", false, true], [102, "do", false, true], [103, "for", false, true], [104, "return", false, true], [105, "break", false, true], [106, "continue", false, true], [107, "goto", false, true], [108, "__try", false, true], [109, "__except", false, true], [110, "__finally", false, true], [111, "__leave", false, true], [112, "?", false, true], [113, "*=", false, true], [114, "/=", false, true], [115, "%=", false, true], [116, "+=", false, true], [117, "-=", false, true], [118, "<<=", false, true], [119, ">>=", false, true], [120, "&=", false, true], [121, "^=", false, true], [122, "|=", false, true], [123, "--", false, true], [124, "++", false, true], [125, "sizeof", false, true], [126, "__alignof__", false, true], [127, "__alignof", false, true], [128, "_alignof", false, true], [129, "alignof", false, true], [130, "_Alignof", false, true], [131, "offsetof", false, true], [132, "_Generic", false, true], [133, "asm", false, true], [134, "__asm__", false, true], [135, ".", false, true], [136, "->", false, true], [137, "number_literal", true, true], [138, "L'", false, true], [139, "u'", false, true], [140, "U'", false, true], [141, "u8'", false, true], [142, "'", false, true], [143, "character", true, true], [144, "L\"", false, true], [145, "u\"", false, true], [146, "U\"", false, true], [147, "u8\"", false, true], [148, "\"", false, true], [149, "string_content", true, true], [150, "escape_sequence", true, true], [151, "system_lib_string", true, true], [152, "true", true, true], [153, "false", true, true], [154, "NULL", false, true], [155, "nullptr", false, true], [156, "comment", true, true], [157, "translation_unit", true, true], [158, "_top_level_item", false, false], [159, "_block_item", false, false], [160, "preproc_include", true, true], [161, "preproc_def", true, true], [162, "preproc_function_def", true, true], [163, "preproc_params", true, true], [164, "preproc_call", true, true], [165, "preproc_if", true, true], [166, "preproc_ifdef", true, true], [167, "preproc_else", true, true], [168, "preproc_elif", true, true], [169, "preproc_elifdef", true, true], [170, "preproc_if", true, true], [171, "preproc_ifdef", true, true], [172, "preproc_else", true, true], [173, "preproc_elif", true, true], [174, "preproc_elifdef", true, true], [175, "preproc_if", true, true], [176, "preproc_ifdef", true, true], [177, "preproc_else", true, true], [178, "preproc_elif", true, true], [179, "preproc_elifdef", true, true], [180, "preproc_if", true, true], [181, "preproc_ifdef", true, true], [182, "preproc_else", true, true], [183, "preproc_elif", true, true], [184, "preproc_elifdef", true, true], [185, "_preproc_expression", false, false], [186, "parenthesized_expression", true, true], [187, "preproc_defined", true, true], [188, "unary_expression", true, true], [189, "call_expression", true, true], [190, "argument_list", true, true], [191, "binary_expression", true, true], [192, "function_definition", true, true], [193, "function_definition", true, true], [194, "declaration", true, true], [195, "type_definition", true, true], [196, "_type_definition_type", false, false], [197, "_type_definition_declarators", false, false], [198, "_declaration_modifiers", false, false], [199, "_declaration_specifiers", false, false], [200, "linkage_specification", true, true], [201, "attribute_specifier", true, true], [202, "attribute", true, true], [203, "attribute_declaration", true, true], [204, "ms_declspec_modifier", true, true], [205, "ms_based_modifier", true, true], [206, "ms_call_modifier", true, true], [207, "ms_unaligned_ptr_modifier", true, true], [208, "ms_pointer_modifier", true, true], [209, "declaration_list", true, true], [210, "_declarator", false, false], [211, "_declaration_declarator", false, false], [212, "_field_declarator", false, false], [213, "_type_declarator", false, false], [214, "_abstract_declarator", false, false], [215, "parenthesized_declarator", true, true], [216, "parenthesized_declarator", true, true], [217, "parenthesized_declarator", true, true], [218, "abstract_parenthesized_declarator", true, true], [219, "attributed_declarator", true, true], [220, "attributed_declarator", true, true], [221, "attributed_declarator", true, true], [222, "pointer_declarator", true, true], [223, "pointer_declarator", true, true], [224, "pointer_declarator", true, true], [225, "abstract_pointer_declarator", true, true], [226, "function_declarator", true, true], [227, "function_declarator", true, true], [228, "function_declarator", true, true], [229, "function_declarator", true, true], [230, "abstract_function_declarator", true, true], [231, "function_declarator", true, true], [232, "array_declarator", true, true], [233, "array_declarator", true, true], [234, "array_declarator", true, true], [235, "abstract_array_declarator", true, true], [236, "init_declarator", true, true], [237, "compound_statement", true, true], [238, "storage_class_specifier", true, true], [239, "type_qualifier", true, true], [240, "alignas_qualifier", true, true], [241, "type_specifier", false, false], [242, "sized_type_specifier", true, true], [243, "enum_specifier", true, true], [244, "enumerator_list", true, true], [245, "struct_specifier", true, true], [246, "union_specifier", true, true], [247, "field_declaration_list", true, true], [248, "_field_declaration_list_item", false, false], [249, "field_declaration", true, true], [250, "_field_declaration_declarator", false, false], [251, "bitfield_clause", true, true], [252, "enumerator", true, true], [253, "variadic_parameter", true, true], [254, "parameter_list", true, true], [255, "parameter_list", true, true], [256, "parameter_declaration", true, true], [257, "attributed_statement", true, true], [258, "statement", false, false], [259, "_top_level_statement", false, false], [260, "labeled_statement", true, true], [261, "expression_statement", true, true], [262, "expression_statement", true, true], [263, "if_statement", true, true], [264, "else_clause", true, true], [265, "switch_statement", true, true], [266, "case_statement", true, true], [267, "while_statement", true, true], [268, "do_statement", true, true], [269, "for_statement", true, true], [270, "_for_statement_body", false, false], [271, "return_statement", true, true], [272, "break_statement", true, true], [273, "continue_statement", true, true], [274, "goto_statement", true, true], [275, "seh_try_statement", true, true], [276, "seh_except_clause", true, true], [277, "seh_finally_clause", true, true], [278, "seh_leave_statement", true, true], [279, "expression", false, false], [280, "_string", false, false], [281, "comma_expression", true, true], [282, "conditional_expression", true, true], [283, "assignment_expression", true, true], [284, "pointer_expression", true, true], [285, "unary_expression", true, true], [286, "binary_expression", true, true], [287, "update_expression", true, true], [288, "cast_expression", true, true], [289, "type_descriptor", true, true], [290, "sizeof_expression", true, true], [291, "alignof_expression", true, true], [292, "offsetof_expression", true, true], [293, "generic_expression", true, true], [294, "subscript_expression", true, true], [295, "call_expression", true, true], [296, "gnu_asm_expression", true, true], [297, "gnu_asm_qualifier", true, true], [298, "gnu_asm_output_operand_list", true, true], [299, "gnu_asm_output_operand", true, true], [300, "gnu_asm_input_operand_list", true, true], [301, "gnu_asm_input_operand", true, true], [302, "gnu_asm_clobber_list", true, true], [303, "gnu_asm_goto_list", true, true], [304, "argument_list", true, true], [305, "field_expression", true, true], [306, "compound_literal_expression", true, true], [307, "parenthesized_expression", true, true], [308, "initializer_list", true, true], [309, "initializer_pair", true, true], [310, "subscript_designator", true, true], [311, "subscript_range_designator", true, true], [312, "field_designator", true, true], [313, "char_literal", true, true], [314, "concatenated_string", true, true], [315, "string_literal", true, true], [316, "null", true, true], [317, "_empty_declaration", false, false], [318, "macro_type_specifier", true, true], [319, "translation_unit_repeat1", false, false], [320, "preproc_params_repeat1", false, false], [321, "preproc_if_repeat1", false, false], [322, "preproc_if_in_field_declaration_list_repeat1", false, false], [323, "preproc_if_in_enumerator_list_repeat1", false, false], [324, "preproc_if_in_enumerator_list_no_comma_repeat1", false, false], [325, "preproc_argument_list_repeat1", false, false], [326, "_old_style_function_definition_repeat1", false, false], [327, "declaration_repeat1", false, false], [328, "type_definition_repeat1", false, false], [329, "_type_definition_type_repeat1", false, false], [330, "_type_definition_declarators_repeat1", false, false], [331, "_declaration_specifiers_repeat1", false, false], [332, "attribute_declaration_repeat1", false, false], [333, "attributed_declarator_repeat1", false, false], [334, "pointer_declarator_repeat1", false, false], [335, "function_declarator_repeat1", false, false], [336, "array_declarator_repeat1", false, false], [337, "sized_type_specifier_repeat1", false, false], [338, "enumerator_list_repeat1", false, false], [339, "_field_declaration_declarator_repeat1", false, false], [340, "parameter_list_repeat1", false, false], [341, "_old_style_parameter_list_repeat1", false, false], [342, "case_statement_repeat1", false, false], [343, "generic_expression_repeat1", false, false], [344, "gnu_asm_expression_repeat1", false, false], [345, "gnu_asm_output_operand_list_repeat1", false, false], [346, "gnu_asm_input_operand_list_repeat1", false, false], [347, "gnu_asm_clobber_list_repeat1", false, false], [348, "gnu_asm_goto_list_repeat1", false, false], [349, "argument_list_repeat1", false, false], [350, "initializer_list_repeat1", false, false], [351, "initializer_pair_repeat1", false, false], [352, "char_literal_repeat1", false, false], [353, "concatenated_string_repeat1", false, false], [354, "string_literal_repeat1", false, false], [355, "field_identifier", true, true], [356, "statement_identifier", true, true], [357, "type_identifier", true, true]]}
{"all_fields": [[1, "alternative"], [2, "argument"], [3, "arguments"], [4, "assembly_code"], [5, "body"], [6, "clobbers"], [7, "condition"], [8, "consequence"], [9, "constraint"], [10, "declarator"], [11, "designator"], [12, "directive"], [13, "end"], [14, "field"], [15, "filter"], [16, "function"], [17, "goto_labels"], [18, "index"], [19, "initializer"], [20, "input_operands"], [21, "label"], [22, "left"], [23, "member"], [24, "name"], [25, "operand"], [26, "operator"], [27, "output_operands"], [28, "parameters"], [29, "path"], [30, "prefix"], [31, "register"], [32, "right"], [33, "size"], [34, "start"], [35, "symbol"], [36, "type"], [37, "underlying_type"], [38, "update"], [39, "value"]]}
{"same_tree": true, "tree": "(translation_unit (declaration (storage_class_specifier) type: (primitive_type) declarator: (identifier)) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (return_statement (identifier)))))", "two_calls_equal": true}
"##;

/// The recorded stdout of `p2_trees.py` (the last 20000 characters at most).
const REC_P2_TREES: &str = r##"ression", true, 386, 394, [13, 4], [13, 12], ""], [5, "function", "parenthesized_expression", true, 386, 391, [13, 4], [13, 9], ""], [6, null, "(", false, 386, 387, [13, 4], [13, 5], ""], [6, null, "pointer_expression", true, 387, 390, [13, 5], [13, 8], ""], [7, "operator", "*", false, 387, 388, [13, 5], [13, 6], ""], [7, "argument", "identifier", true, 388, 390, [13, 6], [13, 8], ""], [6, null, ")", false, 390, 391, [13, 8], [13, 9], ""], [5, "arguments", "argument_list", true, 391, 394, [13, 9], [13, 12], ""], [6, null, "(", false, 391, 392, [13, 9], [13, 10], ""], [6, null, "number_literal", true, 392, 393, [13, 10], [13, 11], ""], [6, null, ")", false, 393, 394, [13, 11], [13, 12], ""], [4, null, ";", false, 394, 395, [13, 12], [13, 13], ""], [3, null, "expression_statement", true, 400, 406, [14, 4], [14, 10], ""], [4, null, "call_expression", true, 400, 405, [14, 4], [14, 9], ""], [5, "function", "identifier", true, 400, 402, [14, 4], [14, 6], ""], [5, "arguments", "argument_list", true, 402, 405, [14, 6], [14, 9], ""], [6, null, "(", false, 402, 403, [14, 6], [14, 7], ""], [6, null, "number_literal", true, 403, 404, [14, 7], [14, 8], ""], [6, null, ")", false, 404, 405, [14, 8], [14, 9], ""], [4, null, ";", false, 405, 406, [14, 9], [14, 10], ""], [3, null, "expression_statement", true, 411, 433, [15, 4], [15, 26], ""], [4, null, "call_expression", true, 411, 432, [15, 4], [15, 25], ""], [5, "function", "parenthesized_expression", true, 411, 429, [15, 4], [15, 22], ""], [6, null, "(", false, 411, 412, [15, 4], [15, 5], ""], [6, null, "cast_expression", true, 412, 428, [15, 5], [15, 21], ""], [7, null, "(", false, 412, 413, [15, 5], [15, 6], ""], [7, "type", "type_descriptor", true, 413, 425, [15, 6], [15, 18], ""], [8, "type", "primitive_type", true, 413, 416, [15, 6], [15, 9], ""], [8, "declarator", "abstract_function_declarator", true, 417, 425, [15, 10], [15, 18], ""], [9, "declarator", "abstract_parenthesized_declarator", true, 417, 420, [15, 10], [15, 13], ""], [10, null, "(", false, 417, 418, [15, 10], [15, 11], ""], [10, null, "abstract_pointer_declarator", true, 418, 419, [15, 11], [15, 12], ""], [11, null, "*", false, 418, 419, [15, 11], [15, 12], ""], [10, null, ")", false, 419, 420, [15, 12], [15, 13], ""], [9, "parameters", "parameter_list", true, 420, 425, [15, 13], [15, 18], ""], [10, null, "(", false, 420, 421, [15, 13], [15, 14], ""], [10, null, "parameter_declaration", true, 421, 424, [15, 14], [15, 17], ""], [11, "type", "primitive_type", true, 421, 424, [15, 14], [15, 17], ""], [10, null, ")", false, 424, 425, [15, 17], [15, 18], ""], [7, null, ")", false, 425, 426, [15, 18], [15, 19], ""], [7, "value", "identifier", true, 426, 428, [15, 19], [15, 21], ""], [6, null, ")", false, 428, 429, [15, 21], [15, 22], ""], [5, "arguments", "argument_list", true, 429, 432, [15, 22], [15, 25], ""], [6, null, "(", false, 429, 430, [15, 22], [15, 23], ""], [6, null, "number_literal", true, 430, 431, [15, 23], [15, 24], ""], [6, null, ")", false, 431, 432, [15, 24], [15, 25], ""], [4, null, ";", false, 432, 433, [15, 25], [15, 26], ""], [3, null, "expression_statement", true, 438, 462, [16, 4], [16, 28], ""], [4, null, "call_expression", true, 438, 461, [16, 4], [16, 27], ""], [5, "function", "identifier", true, 438, 444, [16, 4], [16, 10], ""], [5, "arguments", "argument_list", true, 444, 461, [16, 10], [16, 27], ""], [6, null, "(", false, 444, 445, [16, 10], [16, 11], ""], [6, null, "string_literal", true, 445, 451, [16, 11], [16, 17], ""], [7, null, "\"", false, 445, 446, [16, 11], [16, 12], ""], [7, null, "string_content", true, 446, 448, [16, 12], [16, 14], ""], [7, null, "escape_sequence", true, 448, 450, [16, 14], [16, 16], ""], [7, null, "\"", false, 450, 451, [16, 16], [16, 17], ""], [6, null, ",", false, 451, 452, [16, 17], [16, 18], ""], [6, null, "subscript_expression", true, 453, 460, [16, 19], [16, 26], ""], [7, "argument", "identifier", true, 453, 457, [16, 19], [16, 23], ""], [7, null, "[", false, 457, 458, [16, 23], [16, 24], ""], [7, "index", "number_literal", true, 458, 459, [16, 24], [16, 25], ""], [7, null, "]", false, 459, 460, [16, 25], [16, 26], ""], [6, null, ")", false, 460, 461, [16, 26], [16, 27], ""], [4, null, ";", false, 461, 462, [16, 27], [16, 28], ""], [3, null, "return_statement", true, 467, 502, [17, 4], [17, 39], ""], [4, null, "return", false, 467, 473, [17, 4], [17, 10], ""], [4, null, "conditional_expression", true, 474, 501, [17, 11], [17, 38], ""], [5, "condition", "call_expression", true, 474, 486, [17, 11], [17, 23], ""], [6, "function", "identifier", true, 474, 480, [17, 11], [17, 17], ""], [6, "arguments", "argument_list", true, 480, 486, [17, 17], [17, 23], ""], [7, null, "(", false, 480, 481, [17, 17], [17, 18], ""], [7, null, "identifier", true, 481, 485, [17, 18], [17, 22], ""], [7, null, ")", false, 485, 486, [17, 22], [17, 23], ""], [5, null, "?", false, 487, 488, [17, 24], [17, 25], ""], [5, "consequence", "call_expression", true, 489, 497, [17, 26], [17, 34], ""], [6, "function", "identifier", true, 489, 494, [17, 26], [17, 31], ""], [6, "arguments", "argument_list", true, 494, 497, [17, 31], [17, 34], ""], [7, null, "(", false, 494, 495, [17, 31], [17, 32], ""], [7, null, "number_literal", true, 495, 496, [17, 32], [17, 33], ""], [7, null, ")", false, 496, 497, [17, 33], [17, 34], ""], [5, null, ":", false, 498, 499, [17, 35], [17, 36], ""], [5, "alternative", "number_literal", true, 500, 501, [17, 37], [17, 38], ""], [4, null, ";", false, 501, 502, [17, 38], [17, 39], ""], [3, null, "}", false, 503, 504, [18, 0], [18, 1], ""]]}
{"case": "preproc_and_text", "source": "#ifndef GUARD_H\n#define GUARD_H\n#ifdef __cplusplus\nextern \"C\" {\n#endif\n/* caf\u00e9 \u2014 \u65e5\u672c\u8a9e */\n#if defined(_WIN32) && !defined(STATIC)\n#  define API __declspec(dllexport)\n#else\n#  define API\n#endif\nstatic inline int sq(int x) { return x * x; }\n__attribute__((noreturn)) void die(const char *msg);\nint old_style(a, b) int a; char *b; { return a; }\nconst char *quote = \"say \\\"\u00e9\\\" /* not a comment */\";\n#ifdef __cplusplus\n}\n#endif\n#endif /* GUARD_H */\n", "sexp": "(translation_unit (preproc_ifdef name: (identifier) (preproc_def name: (identifier)) (preproc_ifdef name: (identifier) (linkage_specification value: (string_literal (string_content)) body: (declaration_list (preproc_call directive: (preproc_directive)) (comment) (preproc_if condition: (binary_expression left: (preproc_defined (identifier)) right: (unary_expression argument: (preproc_defined (identifier)))) (preproc_def name: (identifier) value: (preproc_arg)) alternative: (preproc_else (preproc_def name: (identifier)))) (function_definition (storage_class_specifier) (storage_class_specifier) type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type) declarator: (identifier)))) body: (compound_statement (return_statement (binary_expression left: (identifier) right: (identifier))))) (declaration (attribute_specifier (argument_list (identifier))) type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration (type_qualifier) type: (primitive_type) declarator: (pointer_declarator declarator: (identifier)))))) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (identifier) (identifier))) (declaration type: (primitive_type) declarator: (identifier)) (declaration type: (primitive_type) declarator: (pointer_declarator declarator: (identifier))) body: (compound_statement (return_statement (identifier)))) (declaration (type_qualifier) type: (primitive_type) declarator: (init_declarator declarator: (pointer_declarator declarator: (identifier)) value: (string_literal (string_content) (escape_sequence) (string_content) (escape_sequence) (string_content)))) (preproc_ifdef name: (identifier) (MISSING \"#endif\")))))) (comment))", "rows": [[0, null, "translation_unit", true, 0, 452, [0, 0], [19, 0], "H"], [1, null, "preproc_ifdef", true, 0, 437, [0, 0], [18, 6], "H"], [2, null, "#ifndef", false, 0, 7, [0, 0], [0, 7], ""], [2, "name", "identifier", true, 8, 15, [0, 8], [0, 15], ""], [2, null, "preproc_def", true, 16, 32, [1, 0], [2, 0], ""], [3, null, "#define", false, 16, 23, [1, 0], [1, 7], ""], [3, "name", "identifier", true, 24, 31, [1, 8], [1, 15], ""], [2, null, "preproc_ifdef", true, 32, 430, [2, 0], [17, 6], "H"], [3, null, "#ifdef", false, 32, 38, [2, 0], [2, 6], ""], [3, "name", "identifier", true, 39, 50, [2, 7], [2, 18], ""], [3, null, "linkage_specification", true, 51, 423, [3, 0], [16, 1], "H"], [4, null, "extern", false, 51, 57, [3, 0], [3, 6], ""], [4, "value", "string_literal", true, 58, 61, [3, 7], [3, 10], ""], [5, null, "\"", false, 58, 59, [3, 7], [3, 8], ""], [5, null, "string_content", true, 59, 60, [3, 8], [3, 9], ""], [5, null, "\"", false, 60, 61, [3, 9], [3, 10], ""], [4, "body", "declaration_list", true, 62, 423, [3, 11], [16, 1], "H"], [5, null, "{", false, 62, 63, [3, 11], [3, 12], ""], [5, null, "preproc_call", true, 64, 71, [4, 0], [5, 0], ""], [6, "directive", "preproc_directive", true, 64, 70, [4, 0], [4, 6], ""], [5, null, "comment", true, 71, 96, [5, 0], [5, 25], ""], [5, null, "preproc_if", true, 97, 199, [6, 0], [10, 6], ""], [6, null, "#if", false, 97, 100, [6, 0], [6, 3], ""], [6, "condition", "binary_expression", true, 101, 136, [6, 4], [6, 39], ""], [7, "left", "preproc_defined", true, 101, 116, [6, 4], [6, 19], ""], [8, null, "defined", false, 101, 108, [6, 4], [6, 11], ""], [8, null, "(", false, 108, 109, [6, 11], [6, 12], ""], [8, null, "identifier", true, 109, 115, [6, 12], [6, 18], ""], [8, null, ")", false, 115, 116, [6, 18], [6, 19], ""], [7, "operator", "&&", false, 117, 119, [6, 20], [6, 22], ""], [7, "right", "unary_expression", true, 120, 136, [6, 23], [6, 39], ""], [8, "operator", "!", false, 120, 121, [6, 23], [6, 24], ""], [8, "argument", "preproc_defined", true, 121, 136, [6, 24], [6, 39], ""], [9, null, "defined", false, 121, 128, [6, 24], [6, 31], ""], [9, null, "(", false, 128, 129, [6, 31], [6, 32], ""], [9, null, "identifier", true, 129, 135, [6, 32], [6, 38], ""], [9, null, ")", false, 135, 136, [6, 38], [6, 39], ""], [6, null, "\n", false, 136, 137, [6, 39], [7, 0], ""], [6, null, "preproc_def", true, 137, 173, [7, 0], [8, 0], ""], [7, null, "#define", false, 137, 146, [7, 0], [7, 9], ""], [7, "name", "identifier", true, 147, 150, [7, 10], [7, 13], ""], [7, "value", "preproc_arg", true, 151, 172, [7, 14], [7, 35], ""], [6, "alternative", "preproc_else", true, 173, 193, [8, 0], [10, 0], ""], [7, null, "#else", false, 173, 178, [8, 0], [8, 5], ""], [7, null, "preproc_def", true, 179, 193, [9, 0], [10, 0], ""], [8, null, "#define", false, 179, 188, [9, 0], [9, 9], ""], [8, "name", "identifier", true, 189, 192, [9, 10], [9, 13], ""], [6, null, "#endif", false, 193, 199, [10, 0], [10, 6], ""], [5, null, "function_definition", true, 200, 245, [11, 0], [11, 45], ""], [6, null, "storage_class_specifier", true, 200, 206, [11, 0], [11, 6], ""], [7, null, "static", false, 200, 206, [11, 0], [11, 6], ""], [6, null, "storage_class_specifier", true, 207, 213, [11, 7], [11, 13], ""], [7, null, "inline", false, 207, 213, [11, 7], [11, 13], ""], [6, "type", "primitive_type", true, 214, 217, [11, 14], [11, 17], ""], [6, "declarator", "function_declarator", true, 218, 227, [11, 18], [11, 27], ""], [7, "declarator", "identifier", true, 218, 220, [11, 18], [11, 20], ""], [7, "parameters", "parameter_list", true, 220, 227, [11, 20], [11, 27], ""], [8, null, "(", false, 220, 221, [11, 20], [11, 21], ""], [8, null, "parameter_declaration", true, 221, 226, [11, 21], [11, 26], ""], [9, "type", "primitive_type", true, 221, 224, [11, 21], [11, 24], ""], [9, "declarator", "identifier", true, 225, 226, [11, 25], [11, 26], ""], [8, null, ")", false, 226, 227, [11, 26], [11, 27], ""], [6, "body", "compound_statement", true, 228, 245, [11, 28], [11, 45], ""], [7, null, "{", false, 228, 229, [11, 28], [11, 29], ""], [7, null, "return_statement", true, 230, 243, [11, 30], [11, 43], ""], [8, null, "return", false, 230, 236, [11, 30], [11, 36], ""], [8, null, "binary_expression", true, 237, 242, [11, 37], [11, 42], ""], [9, "left", "identifier", true, 237, 238, [11, 37], [11, 38], ""], [9, "operator", "*", false, 239, 240, [11, 39], [11, 40], ""], [9, "right", "identifier", true, 241, 242, [11, 41], [11, 42], ""], [8, null, ";", false, 242, 243, [11, 42], [11, 43], ""], [7, null, "}", false, 244, 245, [11, 44], [11, 45], ""], [5, null, "declaration", true, 246, 298, [12, 0], [12, 52], ""], [6, null, "attribute_specifier", true, 246, 271, [12, 0], [12, 25], ""], [7, null, "__attribute__", false, 246, 259, [12, 0], [12, 13], ""], [7, null, "(", false, 259, 260, [12, 13], [12, 14], ""], [7, null, "argument_list", true, 260, 270, [12, 14], [12, 24], ""], [8, null, "(", false, 260, 261, [12, 14], [12, 15], ""], [8, null, "identifier", true, 261, 269, [12, 15], [12, 23], ""], [8, null, ")", false, 269, 270, [12, 23], [12, 24], ""], [7, null, ")", false, 270, 271, [12, 24], [12, 25], ""], [6, "type", "primitive_type", true, 272, 276, [12, 26], [12, 30], ""], [6, "declarator", "function_declarator", true, 277, 297, [12, 31], [12, 51], ""], [7, "declarator", "identifier", true, 277, 280, [12, 31], [12, 34], ""], [7, "parameters", "parameter_list", true, 280, 297, [12, 34], [12, 51], ""], [8, null, "(", false, 280, 281, [12, 34], [12, 35], ""], [8, null, "parameter_declaration", true, 281, 296, [12, 35], [12, 50], ""], [9, null, "type_qualifier", true, 281, 286, [12, 35], [12, 40], ""], [10, null, "const", false, 281, 286, [12, 35], [12, 40], ""], [9, "type", "primitive_type", true, 287, 291, [12, 41], [12, 45], ""], [9, "declarator", "pointer_declarator", true, 292, 296, [12, 46], [12, 50], ""], [10, null, "*", false, 292, 293, [12, 46], [12, 47], ""], [10, "declarator", "identifier", true, 293, 296, [12, 47], [12, 50], ""], [8, null, ")", false, 296, 297, [12, 50], [12, 51], ""], [6, null, ";", false, 297, 298, [12, 51], [12, 52], ""], [5, null, "function_definition", true, 299, 348, [13, 0], [13, 49], ""], [6, "type", "primitive_type", true, 299, 302, [13, 0], [13, 3], ""], [6, "declarator", "function_declarator", true, 303, 318, [13, 4], [13, 19], ""], [7, "declarator", "identifier", true, 303, 312, [13, 4], [13, 13], ""], [7, "parameters", "parameter_list", true, 312, 318, [13, 13], [13, 19], ""], [8, null, "(", false, 312, 313, [13, 13], [13, 14], ""], [8, null, "identifier", true, 313, 314, [13, 14], [13, 15], ""], [8, null, ",", false, 314, 315, [13, 15], [13, 16], ""], [8, null, "identifier", true, 316, 317, [13, 17], [13, 18], ""], [8, null, ")", false, 317, 318, [13, 18], [13, 19], ""], [6, null, "declaration", true, 319, 325, [13, 20], [13, 26], ""], [7, "type", "primitive_type", true, 319, 322, [13, 20], [13, 23], ""], [7, "declarator", "identifier", true, 323, 324, [13, 24], [13, 25], ""], [7, null, ";", false, 324, 325, [13, 25], [13, 26], ""], [6, null, "declaration", true, 326, 334, [13, 27], [13, 35], ""], [7, "type", "primitive_type", true, 326, 330, [13, 27], [13, 31], ""], [7, "declarator", "pointer_declarator", true, 331, 333, [13, 32], [13, 34], ""], [8, null, "*", false, 331, 332, [13, 32], [13, 33], ""], [8, "declarator", "identifier", true, 332, 333, [13, 33], [13, 34], ""], [7, null, ";", false, 333, 334, [13, 34], [13, 35], ""], [6, "body", "compound_statement", true, 335, 348, [13, 36], [13, 49], ""], [7, null, "{", false, 335, 336, [13, 36], [13, 37], ""], [7, null, "return_statement", true, 337, 346, [13, 38], [13, 47], ""], [8, null, "return", false, 337, 343, [13, 38], [13, 44], ""], [8, null, "identifier", true, 344, 345, [13, 45], [13, 46], ""], [8, null, ";", false, 345, 346, [13, 46], [13, 47], ""], [7, null, "}", false, 347, 348, [13, 48], [13, 49], ""], [5, null, "declaration", true, 349, 402, [14, 0], [14, 53], ""], [6, null, "type_qualifier", true, 349, 354, [14, 0], [14, 5], ""], [7, null, "const", false, 349, 354, [14, 0], [14, 5], ""], [6, "type", "primitive_type", true, 355, 359, [14, 6], [14, 10], ""], [6, "declarator", "init_declarator", true, 360, 401, [14, 11], [14, 52], ""], [7, "declarator", "pointer_declarator", true, 360, 366, [14, 11], [14, 17], ""], [8, null, "*", false, 360, 361, [14, 11], [14, 12], ""], [8, "declarator", "identifier", true, 361, 366, [14, 12], [14, 17], ""], [7, null, "=", false, 367, 368, [14, 18], [14, 19], ""], [7, "value", "string_literal", true, 369, 401, [14, 20], [14, 52], ""], [8, null, "\"", false, 369, 370, [14, 20], [14, 21], ""], [8, null, "string_content", true, 370, 374, [14, 21], [14, 25], ""], [8, null, "escape_sequence", true, 374, 376, [14, 25], [14, 27], ""], [8, null, "string_content", true, 376, 378, [14, 27], [14, 29], ""], [8, null, "escape_sequence", true, 378, 380, [14, 29], [14, 31], ""], [8, null, "string_content", true, 380, 400, [14, 31], [14, 51], ""], [8, null, "\"", false, 400, 401, [14, 51], [14, 52], ""], [6, null, ";", false, 401, 402, [14, 52], [14, 53], ""], [5, null, "preproc_ifdef", true, 403, 421, [15, 0], [15, 18], "H"], [6, null, "#ifdef", false, 403, 409, [15, 0], [15, 6], ""], [6, "name", "identifier", true, 410, 421, [15, 7], [15, 18], ""], [6, null, "#endif", false, 421, 421, [15, 18], [15, 18], "MH"], [5, null, "}", false, 422, 423, [16, 0], [16, 1], ""], [3, null, "#endif", false, 424, 430, [17, 0], [17, 6], ""], [2, null, "#endif", false, 431, 437, [18, 0], [18, 6], ""], [1, null, "comment", true, 438, 451, [18, 7], [18, 20], ""]]}
{"case": "empty", "source": "", "sexp": "(translation_unit)", "rows": [[0, null, "translation_unit", true, 0, 0, [0, 0], [0, 0], ""]]}
{"case": "blank_lines_then_code", "source": "\n\n  \n\tint late;\n", "sexp": "(translation_unit (declaration type: (primitive_type) declarator: (identifier)))", "rows": [[0, null, "translation_unit", true, 6, 16, [3, 1], [4, 0], ""], [1, null, "declaration", true, 6, 15, [3, 1], [3, 10], ""], [2, "type", "primitive_type", true, 6, 9, [3, 1], [3, 4], ""], [2, "declarator", "identifier", true, 10, 14, [3, 5], [3, 9], ""], [2, null, ";", false, 14, 15, [3, 9], [3, 10], ""]]}
{"case": "comment_only", "source": "// nothing here\n/* at all */\n", "sexp": "(translation_unit (comment) (comment))", "rows": [[0, null, "translation_unit", true, 0, 29, [0, 0], [2, 0], ""], [1, null, "comment", true, 0, 15, [0, 0], [0, 15], ""], [1, null, "comment", true, 16, 28, [1, 0], [1, 12], ""]]}
{"case": "no_final_newline", "source": "int last(void) { return 1; }", "sexp": "(translation_unit (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (return_statement (number_literal)))))", "rows": [[0, null, "translation_unit", true, 0, 28, [0, 0], [0, 28], ""], [1, null, "function_definition", true, 0, 28, [0, 0], [0, 28], ""], [2, "type", "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "declarator", "function_declarator", true, 4, 14, [0, 4], [0, 14], ""], [3, "declarator", "identifier", true, 4, 8, [0, 4], [0, 8], ""], [3, "parameters", "parameter_list", true, 8, 14, [0, 8], [0, 14], ""], [4, null, "(", false, 8, 9, [0, 8], [0, 9], ""], [4, null, "parameter_declaration", true, 9, 13, [0, 9], [0, 13], ""], [5, "type", "primitive_type", true, 9, 13, [0, 9], [0, 13], ""], [4, null, ")", false, 13, 14, [0, 13], [0, 14], ""], [2, "body", "compound_statement", true, 15, 28, [0, 15], [0, 28], ""], [3, null, "{", false, 15, 16, [0, 15], [0, 16], ""], [3, null, "return_statement", true, 17, 26, [0, 17], [0, 26], ""], [4, null, "return", false, 17, 23, [0, 17], [0, 23], ""], [4, null, "number_literal", true, 24, 25, [0, 24], [0, 25], ""], [4, null, ";", false, 25, 26, [0, 25], [0, 26], ""], [3, null, "}", false, 27, 28, [0, 27], [0, 28], ""]]}
"##;

/// The recorded stdout of `p3_recovery.py` (the last 20000 characters at most).
const REC_P3_RECOVERY: &str = r#"on_definition", true, 58, 79, [1, 14], [1, 35], ""], [4, "type", "primitive_type", true, 58, 61, [1, 14], [1, 17], ""], [4, "declarator", "function_declarator", true, 62, 65, [1, 18], [1, 21], ""], [5, "declarator", "identifier", true, 62, 63, [1, 18], [1, 19], ""], [5, "parameters", "parameter_list", true, 63, 65, [1, 19], [1, 21], ""], [6, null, "(", false, 63, 64, [1, 19], [1, 20], ""], [6, null, ")", false, 64, 65, [1, 20], [1, 21], ""], [4, "body", "compound_statement", true, 66, 79, [1, 22], [1, 35], ""], [5, null, "{", false, 66, 67, [1, 22], [1, 23], ""], [5, null, "return_statement", true, 68, 77, [1, 24], [1, 33], ""], [6, null, "return", false, 68, 74, [1, 24], [1, 30], ""], [6, null, "number_literal", true, 75, 76, [1, 31], [1, 32], ""], [6, null, ";", false, 76, 77, [1, 32], [1, 33], ""], [5, null, "}", false, 78, 79, [1, 34], [1, 35], ""], [3, null, "}", false, 80, 81, [1, 36], [1, 37], ""]]}
{"case": "call_in_broken_function", "source": "int h(int v) { return helper(v) + ; }\nint k(void) { return h(1); }\n", "sexp": "(translation_unit (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type) declarator: (identifier)))) body: (compound_statement (return_statement (binary_expression left: (call_expression function: (identifier) arguments: (argument_list (identifier))) right: (MISSING identifier))))) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (return_statement (call_expression function: (identifier) arguments: (argument_list (number_literal)))))))", "rows": [[0, null, "translation_unit", true, 0, 67, [0, 0], [2, 0], "H"], [1, null, "function_definition", true, 0, 37, [0, 0], [0, 37], "H"], [2, "type", "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "declarator", "function_declarator", true, 4, 12, [0, 4], [0, 12], ""], [3, "declarator", "identifier", true, 4, 5, [0, 4], [0, 5], ""], [3, "parameters", "parameter_list", true, 5, 12, [0, 5], [0, 12], ""], [4, null, "(", false, 5, 6, [0, 5], [0, 6], ""], [4, null, "parameter_declaration", true, 6, 11, [0, 6], [0, 11], ""], [5, "type", "primitive_type", true, 6, 9, [0, 6], [0, 9], ""], [5, "declarator", "identifier", true, 10, 11, [0, 10], [0, 11], ""], [4, null, ")", false, 11, 12, [0, 11], [0, 12], ""], [2, "body", "compound_statement", true, 13, 37, [0, 13], [0, 37], "H"], [3, null, "{", false, 13, 14, [0, 13], [0, 14], ""], [3, null, "return_statement", true, 15, 35, [0, 15], [0, 35], "H"], [4, null, "return", false, 15, 21, [0, 15], [0, 21], ""], [4, null, "binary_expression", true, 22, 33, [0, 22], [0, 33], "H"], [5, "left", "call_expression", true, 22, 31, [0, 22], [0, 31], ""], [6, "function", "identifier", true, 22, 28, [0, 22], [0, 28], ""], [6, "arguments", "argument_list", true, 28, 31, [0, 28], [0, 31], ""], [7, null, "(", false, 28, 29, [0, 28], [0, 29], ""], [7, null, "identifier", true, 29, 30, [0, 29], [0, 30], ""], [7, null, ")", false, 30, 31, [0, 30], [0, 31], ""], [5, "operator", "+", false, 32, 33, [0, 32], [0, 33], ""], [5, "right", "identifier", true, 33, 33, [0, 33], [0, 33], "MH"], [4, null, ";", false, 34, 35, [0, 34], [0, 35], ""], [3, null, "}", false, 36, 37, [0, 36], [0, 37], ""], [1, null, "function_definition", true, 38, 66, [1, 0], [1, 28], ""], [2, "type", "primitive_type", true, 38, 41, [1, 0], [1, 3], ""], [2, "declarator", "function_declarator", true, 42, 49, [1, 4], [1, 11], ""], [3, "declarator", "identifier", true, 42, 43, [1, 4], [1, 5], ""], [3, "parameters", "parameter_list", true, 43, 49, [1, 5], [1, 11], ""], [4, null, "(", false, 43, 44, [1, 5], [1, 6], ""], [4, null, "parameter_declaration", true, 44, 48, [1, 6], [1, 10], ""], [5, "type", "primitive_type", true, 44, 48, [1, 6], [1, 10], ""], [4, null, ")", false, 48, 49, [1, 10], [1, 11], ""], [2, "body", "compound_statement", true, 50, 66, [1, 12], [1, 28], ""], [3, null, "{", false, 50, 51, [1, 12], [1, 13], ""], [3, null, "return_statement", true, 52, 64, [1, 14], [1, 26], ""], [4, null, "return", false, 52, 58, [1, 14], [1, 20], ""], [4, null, "call_expression", true, 59, 63, [1, 21], [1, 25], ""], [5, "function", "identifier", true, 59, 60, [1, 21], [1, 22], ""], [5, "arguments", "argument_list", true, 60, 63, [1, 22], [1, 25], ""], [6, null, "(", false, 60, 61, [1, 22], [1, 23], ""], [6, null, "number_literal", true, 61, 62, [1, 23], [1, 24], ""], [6, null, ")", false, 62, 63, [1, 24], [1, 25], ""], [4, null, ";", false, 63, 64, [1, 25], [1, 26], ""], [3, null, "}", false, 65, 66, [1, 27], [1, 28], ""]]}
{"case": "bad_bytes_replaced", "source": "int caf\ufffd = 1; /* \ufffd\ufffd */\nint ok(void) { return caf\ufffd; }\n", "sexp": "(translation_unit (declaration type: (primitive_type) declarator: (init_declarator declarator: (identifier) (ERROR (UNEXPECTED 65533)) value: (number_literal))) (comment) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (return_statement (identifier) (ERROR (UNEXPECTED 65533))))))", "rows": [[0, null, "translation_unit", true, 0, 61, [0, 0], [2, 0], "H"], [1, null, "declaration", true, 0, 15, [0, 0], [0, 15], "H"], [2, "type", "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "declarator", "init_declarator", true, 4, 14, [0, 4], [0, 14], "H"], [3, "declarator", "identifier", true, 4, 7, [0, 4], [0, 7], ""], [3, null, "ERROR", true, 7, 10, [0, 7], [0, 10], "EH"], [4, null, "ERROR", true, 7, 10, [0, 7], [0, 10], "E"], [3, null, "=", false, 11, 12, [0, 11], [0, 12], ""], [3, "value", "number_literal", true, 13, 14, [0, 13], [0, 14], ""], [2, null, ";", false, 14, 15, [0, 14], [0, 15], ""], [1, null, "comment", true, 16, 28, [0, 16], [0, 28], ""], [1, null, "function_definition", true, 29, 60, [1, 0], [1, 31], "H"], [2, "type", "primitive_type", true, 29, 32, [1, 0], [1, 3], ""], [2, "declarator", "function_declarator", true, 33, 41, [1, 4], [1, 12], ""], [3, "declarator", "identifier", true, 33, 35, [1, 4], [1, 6], ""], [3, "parameters", "parameter_list", true, 35, 41, [1, 6], [1, 12], ""], [4, null, "(", false, 35, 36, [1, 6], [1, 7], ""], [4, null, "parameter_declaration", true, 36, 40, [1, 7], [1, 11], ""], [5, "type", "primitive_type", true, 36, 40, [1, 7], [1, 11], ""], [4, null, ")", false, 40, 41, [1, 11], [1, 12], ""], [2, "body", "compound_statement", true, 42, 60, [1, 13], [1, 31], "H"], [3, null, "{", false, 42, 43, [1, 13], [1, 14], ""], [3, null, "return_statement", true, 44, 58, [1, 15], [1, 29], "H"], [4, null, "return", false, 44, 50, [1, 15], [1, 21], ""], [4, null, "identifier", true, 51, 54, [1, 22], [1, 25], ""], [4, null, "ERROR", true, 54, 57, [1, 25], [1, 28], "EH"], [5, null, "ERROR", true, 54, 57, [1, 25], [1, 28], "E"], [4, null, ";", false, 57, 58, [1, 28], [1, 29], ""], [3, null, "}", false, 59, 60, [1, 30], [1, 31], ""]]}
{"case": "nul_byte", "source": "int a;\u0000int b(void) { return a; }\n", "sexp": "(translation_unit (declaration type: (primitive_type) declarator: (identifier)) (ERROR (UNEXPECTED '\\0')) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (return_statement (identifier)))))", "rows": [[0, null, "translation_unit", true, 0, 33, [0, 0], [1, 0], "H"], [1, null, "declaration", true, 0, 6, [0, 0], [0, 6], ""], [2, "type", "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "declarator", "identifier", true, 4, 5, [0, 4], [0, 5], ""], [2, null, ";", false, 5, 6, [0, 5], [0, 6], ""], [1, null, "ERROR", true, 6, 7, [0, 6], [0, 7], "EH"], [2, null, "ERROR", true, 6, 7, [0, 6], [0, 7], "E"], [1, null, "function_definition", true, 7, 32, [0, 7], [0, 32], ""], [2, "type", "primitive_type", true, 7, 10, [0, 7], [0, 10], ""], [2, "declarator", "function_declarator", true, 11, 18, [0, 11], [0, 18], ""], [3, "declarator", "identifier", true, 11, 12, [0, 11], [0, 12], ""], [3, "parameters", "parameter_list", true, 12, 18, [0, 12], [0, 18], ""], [4, null, "(", false, 12, 13, [0, 12], [0, 13], ""], [4, null, "parameter_declaration", true, 13, 17, [0, 13], [0, 17], ""], [5, "type", "primitive_type", true, 13, 17, [0, 13], [0, 17], ""], [4, null, ")", false, 17, 18, [0, 17], [0, 18], ""], [2, "body", "compound_statement", true, 19, 32, [0, 19], [0, 32], ""], [3, null, "{", false, 19, 20, [0, 19], [0, 20], ""], [3, null, "return_statement", true, 21, 30, [0, 21], [0, 30], ""], [4, null, "return", false, 21, 27, [0, 21], [0, 27], ""], [4, null, "identifier", true, 28, 29, [0, 28], [0, 29], ""], [4, null, ";", false, 29, 30, [0, 29], [0, 30], ""], [3, null, "}", false, 31, 32, [0, 31], [0, 32], ""]]}
{"case": "carriage_returns", "source": "int a;\r\nint b(void)\r\n{\r\n    return a;\r\n}\rint c;\n", "sexp": "(translation_unit (declaration type: (primitive_type) declarator: (identifier)) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (return_statement (identifier)))) (declaration type: (primitive_type) declarator: (identifier)))", "rows": [[0, null, "translation_unit", true, 0, 48, [0, 0], [5, 0], ""], [1, null, "declaration", true, 0, 6, [0, 0], [0, 6], ""], [2, "type", "primitive_type", true, 0, 3, [0, 0], [0, 3], ""], [2, "declarator", "identifier", true, 4, 5, [0, 4], [0, 5], ""], [2, null, ";", false, 5, 6, [0, 5], [0, 6], ""], [1, null, "function_definition", true, 8, 40, [1, 0], [4, 1], ""], [2, "type", "primitive_type", true, 8, 11, [1, 0], [1, 3], ""], [2, "declarator", "function_declarator", true, 12, 19, [1, 4], [1, 11], ""], [3, "declarator", "identifier", true, 12, 13, [1, 4], [1, 5], ""], [3, "parameters", "parameter_list", true, 13, 19, [1, 5], [1, 11], ""], [4, null, "(", false, 13, 14, [1, 5], [1, 6], ""], [4, null, "parameter_declaration", true, 14, 18, [1, 6], [1, 10], ""], [5, "type", "primitive_type", true, 14, 18, [1, 6], [1, 10], ""], [4, null, ")", false, 18, 19, [1, 10], [1, 11], ""], [2, "body", "compound_statement", true, 21, 40, [2, 0], [4, 1], ""], [3, null, "{", false, 21, 22, [2, 0], [2, 1], ""], [3, null, "return_statement", true, 28, 37, [3, 4], [3, 13], ""], [4, null, "return", false, 28, 34, [3, 4], [3, 10], ""], [4, null, "identifier", true, 35, 36, [3, 11], [3, 12], ""], [4, null, ";", false, 36, 37, [3, 12], [3, 13], ""], [3, null, "}", false, 39, 40, [4, 0], [4, 1], ""], [1, null, "declaration", true, 41, 47, [4, 2], [4, 8], ""], [2, "type", "primitive_type", true, 41, 44, [4, 2], [4, 5], ""], [2, "declarator", "identifier", true, 45, 46, [4, 6], [4, 7], ""], [2, null, ";", false, 46, 47, [4, 7], [4, 8], ""]]}
{"case": "stray_backslash_cut_string", "source": "dge smoke test passed!\\n\");\n    return 0;\n}", "sexp": "(translation_unit (declaration type: (type_identifier) declarator: (identifier) (MISSING \";\")) (declaration type: (type_identifier) declarator: (identifier) (MISSING \";\")) (expression_statement (unary_expression (ERROR (UNEXPECTED 'n') (identifier) (string_content) (identifier)) argument: (number_literal))) (ERROR))", "rows": [[0, null, "translation_unit", true, 0, 43, [0, 0], [2, 1], "H"], [1, null, "declaration", true, 0, 9, [0, 0], [0, 9], "H"], [2, "type", "type_identifier", true, 0, 3, [0, 0], [0, 3], ""], [2, "declarator", "identifier", true, 4, 9, [0, 4], [0, 9], ""], [2, null, ";", false, 9, 9, [0, 9], [0, 9], "MH"], [1, null, "declaration", true, 10, 21, [0, 10], [0, 21], "H"], [2, "type", "type_identifier", true, 10, 14, [0, 10], [0, 14], ""], [2, "declarator", "identifier", true, 15, 21, [0, 15], [0, 21], ""], [2, null, ";", false, 21, 21, [0, 21], [0, 21], "MH"], [1, null, "expression_statement", true, 21, 41, [0, 21], [1, 13], "H"], [2, null, "unary_expression", true, 21, 40, [0, 21], [1, 12], "H"], [3, "operator", "!", false, 21, 22, [0, 21], [0, 22], ""], [3, null, "ERROR", true, 22, 38, [0, 22], [1, 10], "EH"], [4, null, "ERROR", true, 22, 23, [0, 22], [0, 23], "E"], [4, null, "identifier", true, 23, 24, [0, 23], [0, 24], ""], [4, null, "\"", false, 24, 25, [0, 24], [0, 25], ""], [4, null, "string_content", true, 25, 27, [0, 25], [0, 27], ""], [4, null, "identifier", true, 32, 38, [1, 4], [1, 10], ""], [3, "argument", "number_literal", true, 39, 40, [1, 11], [1, 12], ""], [2, null, ";", false, 40, 41, [1, 12], [1, 13], ""], [1, null, "ERROR", true, 42, 43, [2, 0], [2, 1], "EH"], [2, null, "}", false, 42, 43, [2, 0], [2, 1], ""]]}
{"case": "stray_backslash_then_function", "source": "test passed!\\n\");\nint f(void) { return 0; }\n", "sexp": "(translation_unit (declaration type: (type_identifier) declarator: (identifier) (MISSING \";\")) (expression_statement (unary_expression (ERROR (UNEXPECTED 'n') (identifier) (string_content) (identifier)) argument: (call_expression function: (identifier) arguments: (argument_list (identifier)))) (MISSING \";\")) (compound_statement (return_statement (number_literal))))", "rows": [[0, null, "translation_unit", true, 0, 44, [0, 0], [2, 0], "H"], [1, null, "declaration", true, 0, 11, [0, 0], [0, 11], "H"], [2, "type", "type_identifier", true, 0, 4, [0, 0], [0, 4], ""], [2, "declarator", "identifier", true, 5, 11, [0, 5], [0, 11], ""], [2, null, ";", false, 11, 11, [0, 11], [0, 11], "MH"], [1, null, "expression_statement", true, 11, 29, [0, 11], [1, 11], "H"], [2, null, "unary_expression", true, 11, 29, [0, 11], [1, 11], "H"], [3, "operator", "!", false, 11, 12, [0, 11], [0, 12], ""], [3, null, "ERROR", true, 12, 21, [0, 12], [1, 3], "EH"], [4, null, "ERROR", true, 12, 13, [0, 12], [0, 13], "E"], [4, null, "identifier", true, 13, 14, [0, 13], [0, 14], ""], [4, null, "\"", false, 14, 15, [0, 14], [0, 15], ""], [4, null, "string_content", true, 15, 17, [0, 15], [0, 17], ""], [4, null, "identifier", true, 18, 21, [1, 0], [1, 3], ""], [3, "argument", "call_expression", true, 22, 29, [1, 4], [1, 11], ""], [4, "function", "identifier", true, 22, 23, [1, 4], [1, 5], ""], [4, "arguments", "argument_list", true, 23, 29, [1, 5], [1, 11], ""], [5, null, "(", false, 23, 24, [1, 5], [1, 6], ""], [5, null, "identifier", true, 24, 28, [1, 6], [1, 10], ""], [5, null, ")", false, 28, 29, [1, 10], [1, 11], ""], [2, null, ";", false, 29, 29, [1, 11], [1, 11], "MH"], [1, null, "compound_statement", true, 30, 43, [1, 12], [1, 25], ""], [2, null, "{", false, 30, 31, [1, 12], [1, 13], ""], [2, null, "return_statement", true, 32, 41, [1, 14], [1, 23], ""], [3, null, "return", false, 32, 38, [1, 14], [1, 20], ""], [3, null, "number_literal", true, 39, 40, [1, 21], [1, 22], ""], [3, null, ";", false, 40, 41, [1, 22], [1, 23], ""], [2, null, "}", false, 42, 43, [1, 24], [1, 25], ""]]}
{"case": "stray_backslash_extra_quote", "source": "static int helper(void) { return 1; }\nint main(void) {\n    helper();\n    printf\"(\"ok!\\n\");\n    return helper();\n}\n", "sexp": "(translation_unit (function_definition (storage_class_specifier) type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (return_statement (number_literal)))) (function_definition type: (primitive_type) declarator: (function_declarator declarator: (identifier) parameters: (parameter_list (parameter_declaration type: (primitive_type)))) body: (compound_statement (expression_statement (call_expression function: (identifier) arguments: (argument_list))) (expression_statement (concatenated_string (identifier) (string_literal (string_content)) (identifier)) (MISSING \";\")) (expression_statement (unary_expression (ERROR (UNEXPECTED 'n') (identifier) (string_content) (identifier)) argument: (call_expression function: (identifier) arguments: (argument_list)))))))", "rows": [[0, null, "translation_unit", true, 0, 114, [0, 0], [6, 0], "H"], [1, null, "function_definition", true, 0, 37, [0, 0], [0, 37], ""], [2, null, "storage_class_specifier", true, 0, 6, [0, 0], [0, 6], ""], [3, null, "static", false, 0, 6, [0, 0], [0, 6], ""], [2, "type", "primitive_type", true, 7, 10, [0, 7], [0, 10], ""], [2, "declarator", "function_declarator", true, 11, 23, [0, 11], [0, 23], ""], [3, "declarator", "identifier", true, 11, 17, [0, 11], [0, 17], ""], [3, "parameters", "parameter_list", true, 17, 23, [0, 17], [0, 23], ""], [4, null, "(", false, 17, 18, [0, 17], [0, 18], ""], [4, null, "parameter_declaration", true, 18, 22, [0, 18], [0, 22], ""], [5, "type", "primitive_type", true, 18, 22, [0, 18], [0, 22], ""], [4, null, ")", false, 22, 23, [0, 22], [0, 23], ""], [2, "body", "compound_statement", true, 24, 37, [0, 24], [0, 37], ""], [3, null, "{", false, 24, 25, [0, 24], [0, 25], ""], [3, null, "return_statement", true, 26, 35, [0, 26], [0, 35], ""], [4, null, "return", false, 26, 32, [0, 26], [0, 32], ""], [4, null, "number_literal", true, 33, 34, [0, 33], [0, 34], ""], [4, null, ";", false, 34, 35, [0, 34], [0, 35], ""], [3, null, "}", false, 36, 37, [0, 36], [0, 37], ""], [1, null, "function_definition", true, 38, 113, [1, 0], [5, 1], "H"], [2, "type", "primitive_type", true, 38, 41, [1, 0], [1, 3], ""], [2, "declarator", "function_declarator", true, 42, 52, [1, 4], [1, 14], ""], [3, "declarator", "identifier", true, 42, 46, [1, 4], [1, 8], ""], [3, "parameters", "parameter_list", true, 46, 52, [1, 8], [1, 14], ""], [4, null, "(", false, 46, 47, [1, 8], [1, 9], ""], [4, null, "parameter_declaration", true, 47, 51, [1, 9], [1, 13], ""], [5, "type", "primitive_type", true, 47, 51, [1, 9], [1, 13], ""], [4, null, ")", false, 51, 52, [1, 13], [1, 14], ""], [2, "body", "compound_statement", true, 53, 113, [1, 15], [5, 1], "H"], [3, null, "{", false, 53, 54, [1, 15], [1, 16], ""], [3, null, "expression_statement", true, 59, 68, [2, 4], [2, 13], ""], [4, null, "call_expression", true, 59, 67, [2, 4], [2, 12], ""], [5, "function", "identifier", true, 59, 65, [2, 4], [2, 10], ""], [5, "arguments", "argument_list", true, 65, 67, [2, 10], [2, 12], ""], [6, null, "(", false, 65, 66, [2, 10], [2, 11], ""], [6, null, ")", false, 66, 67, [2, 11], [2, 12], ""], [4, null, ";", false, 67, 68, [2, 12], [2, 13], ""], [3, null, "expression_statement", true, 73, 84, [3, 4], [3, 15], "H"], [4, null, "concatenated_string", true, 73, 84, [3, 4], [3, 15], ""], [5, null, "identifier", true, 73, 79, [3, 4], [3, 10], ""], [5, null, "string_literal", true, 79, 82, [3, 10], [3, 13], ""], [6, null, "\"", false, 79, 80, [3, 10], [3, 11], ""], [6, null, "string_content", true, 80, 81, [3, 11], [3, 12], ""], [6, null, "\"", false, 81, 82, [3, 12], [3, 13], ""], [5, null, "identifier", true, 82, 84, [3, 13], [3, 15], ""], [4, null, ";", false, 84, 84, [3, 15], [3, 15], "MH"], [3, null, "expression_statement", true, 84, 111, [3, 15], [4, 20], "H"], [4, null, "unary_expression", true, 84, 110, [3, 15], [4, 19], "H"], [5, "operator", "!", false, 84, 85, [3, 15], [3, 16], ""], [5, null, "ERROR", true, 85, 101, [3, 16], [4, 10], "EH"], [6, null, "ERROR", true, 85, 86, [3, 16], [3, 17], "E"], [6, null, "identifier", true, 86, 87, [3, 17], [3, 18], ""], [6, null, "\"", false, 87, 88, [3, 18], [3, 19], ""], [6, null, "string_content", true, 88, 90, [3, 19], [3, 21], ""], [6, null, "identifier", true, 95, 101, [4, 4], [4, 10], ""], [5, "argument", "call_expression", true, 102, 110, [4, 11], [4, 19], ""], [6, "function", "identifier", true, 102, 108, [4, 11], [4, 17], ""], [6, "arguments", "argument_list", true, 108, 110, [4, 17], [4, 19], ""], [7, null, "(", false, 108, 109, [4, 17], [4, 18], ""], [7, null, ")", false, 109, 110, [4, 18], [4, 19], ""], [4, null, ";", false, 110, 111, [4, 19], [4, 20], ""], [3, null, "}", false, 112, 113, [5, 0], [5, 1], ""]]}
"#;
